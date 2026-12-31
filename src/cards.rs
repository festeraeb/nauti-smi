//! Cards: `nvidia_rs` and `amdgpu` from sysfs (no vendor library needed), every other card through the all-smi library.
//! A reading the driver does not give stays empty. It is never replaced by a guess or a zero.
use all_smi::AllSmi;
use nvml_wrapper::Nvml;
use serde::Serialize;
use std::{collections::HashMap, fs, path::Path};

#[derive(Serialize, Clone, Default, Debug)]
pub struct Card {
    pub index: usize,
    pub bdf: String,
    pub name: String,
    /// kernel driver that owns the card now: nvidia_rs, nvidia, amdgpu, ...
    pub driver: String,
    pub temp_c: Option<f64>,
    pub power_w: Option<f64>,
    pub power_limit_w: Option<f64>,
    pub core_mhz: Option<f64>,
    pub mem_mhz: Option<f64>,
    pub util_pct: Option<f64>,
    pub mem_util_pct: Option<f64>,
    pub vram_used_mb: Option<f64>,
    pub vram_total_mb: Option<f64>,
    pub volt_mv: Option<f64>,
    pub fan_pct: Option<f64>,
    pub pstate: Option<String>,
    pub pcie: Option<String>,
    /// tokens per second of the engines that use only this card
    pub tok_s: Option<f64>,
    pub tok_per_joule: Option<f64>,
}

pub fn read(p: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}
fn num(p: impl AsRef<Path>) -> Option<f64> {
    read(p)?.parse().ok()
}
pub fn driver_of(bdf: &str) -> String {
    fs::read_link(format!("/sys/bus/pci/devices/{bdf}/driver"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "none".into())
}

/// `00000000:AF:00.0` and `0000:af:00.0` are the same card.
pub fn norm_bdf(s: &str) -> String {
    let s = s.trim().to_lowercase();
    match s.split_once(':') {
        Some((dom, rest)) if rest.contains(':') => {
            format!("{:0>4}:{rest}", dom.trim_start_matches('0'))
        }
        _ => format!("0000:{s}"),
    }
}

/// All NVIDIA display and compute functions on the PCI bus, whatever driver holds them.
pub fn nvidia_bdfs() -> Vec<String> {
    on_bus("0x10de", &["0x03"])
}

/// All AMD cards; Instinct cards without a screen output call themselves "processing accelerator" (0x12).
pub fn amd_bdfs() -> Vec<String> {
    on_bus("0x1002", &["0x03", "0x12"])
}

fn on_bus(vendor: &str, classes: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir("/sys/bus/pci/devices")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let p = e.path();
            read(p.join("vendor")).as_deref() == Some(vendor) && read(p.join("class")).is_some_and(|c| classes.iter().any(|k| c.starts_with(k)))
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Marketing name from the system's pci.ids.
fn pci_name(bdf: &str) -> Option<String> {
    let vendor = read(format!("/sys/bus/pci/devices/{bdf}/vendor"))?.trim_start_matches("0x").to_lowercase();
    let id = read(format!("/sys/bus/pci/devices/{bdf}/device"))?.trim_start_matches("0x").to_lowercase();
    let db = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"].iter().find_map(|p| fs::read(p).ok())?;
    name_in(&String::from_utf8_lossy(&db), &vendor, &id)
}

/// Exact AMD name from libdrm's list, which knows the revision: pci.ids has one line for a whole family.
fn amd_name(bdf: &str) -> Option<String> {
    let id = |f: &str| read(format!("/sys/bus/pci/devices/{bdf}/{f}")).map(|s| s.trim_start_matches("0x").to_uppercase());
    ["/usr/share/libdrm/amdgpu.ids", "/opt/amdgpu/share/libdrm/amdgpu.ids"].iter().find_map(|p| amd_name_in(&fs::read_to_string(p).ok()?, &id("device")?, &id("revision")?))
}

fn amd_name_in(db: &str, device: &str, revision: &str) -> Option<String> {
    db.lines().find_map(|l| {
        let mut f = l.splitn(3, ',').map(str::trim);
        (f.next()?.eq_ignore_ascii_case(device) && f.next()?.eq_ignore_ascii_case(revision)).then_some(())?;
        f.next().map(|n| n.trim_start_matches("AMD ").to_string())
    })
}

fn name_in(db: &str, vendor: &str, id: &str) -> Option<String> {
    let line = db.lines().skip_while(|l| !l.starts_with(vendor)).skip(1).take_while(|l| l.starts_with(['\t', '#'])).find_map(|l| l.strip_prefix(&format!("\t{id}  ")))?;
    // "GP104 [GeForce GTX 1070]" -> "GeForce GTX 1070"; some AMD names have two parts in brackets, the last is the card
    Some(line.rsplit_once('[').and_then(|(_, r)| r.split_once(']')).map_or(line, |(n, _)| n).to_string())
}

fn hwmon(bdf: &str) -> Option<std::path::PathBuf> {
    fs::read_dir(format!("/sys/bus/pci/devices/{bdf}/hwmon")).ok()?.flatten().next().map(|e| e.path())
}

/// Many AMD cards (Vega 10, Navi) carry a PCIe switch. Behind it the chip reports the link inside the card, which can be
/// faster than the slot, so the link is read at the side of the switch that faces the slot.
fn slot_side(bdf: &str) -> std::path::PathBuf {
    let d = Path::new("/sys/bus/pci/devices").join(bdf);
    let is = |p: &Path, ids: [&str; 2]| read(p.join("device")).is_some_and(|i| ids.contains(&i.as_str())) && read(p.join("vendor")).is_some_and(|v| v == "0x1002" || v == "0x1022");
    fs::canonicalize(&d)
        .ok()
        .and_then(|r| {
            let inner = r.parent().filter(|p| is(p, ["0x1471", "0x1479"]))?;
            inner.parent().filter(|p| is(p, ["0x1470", "0x1478"])).map(Path::to_path_buf)
        })
        .unwrap_or(d)
}

fn pcie(bdf: &str) -> Option<String> {
    let d = slot_side(bdf);
    let gen = match read(d.join("current_link_speed"))?.split(' ').next()? {
        "2.5" => 1,
        "5.0" => 2,
        "8.0" => 3,
        "16.0" => 4,
        "32.0" => 5,
        "64.0" => 6,
        _ => return None,
    };
    Some(format!("{gen}x{}", read(d.join("current_link_width"))?))
}

/// Everything `nvidia_rs` tells in sysfs, laid over what is already known of the card.
fn from_nvidia_rs(c: &mut Card) {
    let Some(h) = hwmon(&c.bdf) else { return };
    let set = |slot: &mut Option<f64>, file: &str, div: f64| {
        if let Some(v) = num(h.join(file)) {
            *slot = Some(v / div);
        }
    };
    set(&mut c.temp_c, "temp1_input", 1e3);
    set(&mut c.power_w, "power1_average", 1e6);
    set(&mut c.power_limit_w, "power1_cap", 1e6);
    set(&mut c.volt_mv, "in0_input", 1.0);
    set(&mut c.fan_pct, "pwm1", 2.55);
    set(&mut c.core_mhz, "gpc_clock_mhz", 1.0);
    set(&mut c.mem_mhz, "mem_clock_mhz", 1.0);
    set(&mut c.util_pct, "gpu_util_pct", 1.0);
    set(&mut c.mem_util_pct, "mem_util_pct", 1.0);
    if let Some(p) = read(h.join("pstate")) {
        c.pstate = Some(p);
    }
}

/// What the kernel's `amdgpu` driver tells. `at` gives the number in a file of the card's folder, `mon` in its hwmon folder.
fn from_amdgpu(c: &mut Card, at: &dyn Fn(&str) -> Option<f64>, mon: &dyn Fn(&str) -> Option<f64>) {
    let set = |slot: &mut Option<f64>, v: Option<f64>, div: f64| {
        if let Some(v) = v {
            *slot = Some(v / div);
        }
    };
    // the edge sensor; cards without one have only the hotter junction sensor
    set(&mut c.temp_c, mon("temp1_input").or_else(|| mon("temp2_input")), 1e3);
    // the driver has an average on some cards and a momentary value on others
    set(&mut c.power_w, mon("power1_average").or_else(|| mon("power1_input")), 1e6);
    set(&mut c.power_limit_w, mon("power1_cap"), 1e6);
    set(&mut c.core_mhz, mon("freq1_input"), 1e6);
    set(&mut c.mem_mhz, mon("freq2_input"), 1e6);
    set(&mut c.volt_mv, mon("in0_input"), 1.0);
    set(&mut c.fan_pct, mon("pwm1"), 2.55);
    set(&mut c.util_pct, at("gpu_busy_percent"), 1.0);
    set(&mut c.mem_util_pct, at("mem_busy_percent"), 1.0);
    set(&mut c.vram_used_mb, at("mem_info_vram_used"), 1048576.0);
    set(&mut c.vram_total_mb, at("mem_info_vram_total"), 1048576.0);
}

/// First number in a text such as "250.00 W".
fn lead(s: &str) -> Option<f64> {
    s.trim().split(|c: char| !(c.is_ascii_digit() || c == '.')).next()?.parse().ok()
}

pub fn cards(smi: Option<&AllSmi>, nvml: Option<&Nvml>) -> Vec<Card> {
    let mut by: HashMap<String, Card> = HashMap::new();
    let mut order = vec![];
    for (i, g) in smi.map(|s| s.get_gpu_info()).unwrap_or_default().into_iter().enumerate() {
        let find = |keys: &[&str]| {
            g.detail.iter().find(|(k, _)| keys.iter().any(|x| k.to_lowercase().replace([' ', '-'], "_") == *x)).map(|(_, v)| v.clone())
        };
        let bdf = find(&["pci_bus_id", "pci_bus", "pci_address", "bus_id", "pci_bdf"]).map(|b| norm_bdf(&b)).or_else(|| by_uuid(&g.uuid)).unwrap_or_else(|| format!("card{i}"));
        let mb = |b: u64| (b > 0).then_some(b as f64 / 1048576.0);
        let c = Card {
            driver: driver_of(&bdf),
            name: g.name.clone(),
            temp_c: (g.temperature > 0).then_some(g.temperature as f64),
            power_w: (g.power_consumption > 0.0).then_some(g.power_consumption),
            power_limit_w: find(&["power_limit_current", "power_limit", "power_cap", "power_limit_enforced"]).and_then(|s| lead(&s)),
            core_mhz: (g.frequency > 0).then_some(g.frequency as f64),
            mem_mhz: find(&["clock_memory", "memory_clock", "mem_clock"]).and_then(|s| lead(&s)),
            util_pct: Some(g.utilization),
            vram_total_mb: mb(g.total_memory),
            vram_used_mb: (g.total_memory > 0).then_some(g.used_memory as f64 / 1048576.0),
            fan_pct: find(&["fan_speed", "fan"]).and_then(|s| lead(&s)),
            pstate: g.performance_state.map(|p| format!("P{p}")),
            pcie: pcie(&bdf),
            bdf: bdf.clone(),
            ..Default::default()
        };
        order.push(bdf.clone());
        by.insert(bdf, c);
    }
    for bdf in nvidia_bdfs() {
        let c = by.entry(bdf.clone()).or_insert_with(|| {
            order.push(bdf.clone());
            Card { name: pci_name(&bdf).unwrap_or_else(|| "NVIDIA card".into()), pcie: pcie(&bdf), bdf: bdf.clone(), ..Default::default() }
        });
        c.driver = driver_of(&bdf);
        if c.driver == "nvidia_rs" {
            from_nvidia_rs(c);
        } else if let Some(n) = nvml.filter(|_| c.driver == "nvidia") {
            from_nvml(n, c);
        }
    }
    for bdf in amd_bdfs() {
        let c = by.entry(bdf.clone()).or_insert_with(|| {
            order.push(bdf.clone());
            Card { name: amd_name(&bdf).or_else(|| pci_name(&bdf)).unwrap_or_else(|| "AMD card".into()), pcie: pcie(&bdf), bdf: bdf.clone(), ..Default::default() }
        });
        c.driver = driver_of(&bdf);
        if c.driver == "amdgpu" {
            let (dir, mon) = (Path::new("/sys/bus/pci/devices").join(&bdf), hwmon(&bdf));
            from_amdgpu(c, &|f| num(dir.join(f)), &|f| num(mon.as_ref()?.join(f)));
        }
    }
    order.sort();
    order.dedup();
    order.into_iter().enumerate().filter_map(|(i, b)| by.remove(&b).map(|c| Card { index: i, ..c })).collect()
}

/// UUID -> PCI address, as the stock driver lists its cards.
fn by_uuid(uuid: &str) -> Option<String> {
    nvidia_bdfs().into_iter().find(|b| {
        read(format!("/proc/driver/nvidia/gpus/{b}/information")).is_some_and(|t| t.lines().any(|l| l.strip_prefix("GPU UUID:").is_some_and(|u| u.trim() == uuid)))
    })
}

/// Memory clock, fan and memory load of cards on the stock driver: all-smi does not pass these on.
fn from_nvml(nvml: &Nvml, c: &mut Card) {
    use nvml_wrapper::enum_wrappers::device::Clock;
    let Ok(d) = nvml.device_by_pci_bus_id(c.bdf.as_str()) else { return };
    c.mem_mhz = c.mem_mhz.or(d.clock_info(Clock::Memory).ok().map(f64::from));
    c.fan_pct = c.fan_pct.or(d.fan_speed(0).ok().map(f64::from));
    c.mem_util_pct = c.mem_util_pct.or(d.utilization_rates().ok().map(|u| f64::from(u.memory)));
}

/// Card names people type: an index, a full address or the end of one.
pub fn pick<'a>(cards: &'a [Card], want: &str) -> anyhow::Result<&'a Card> {
    let w = want.to_lowercase();
    let hits: Vec<_> = cards.iter().filter(|c| w.parse::<usize>().is_ok_and(|i| i == c.index) || (w.contains(':') && c.bdf.ends_with(&w))).collect();
    match hits[..] {
        [c] => Ok(c),
        [] => anyhow::bail!("no card {want}; cards: {}", cards.iter().map(|c| format!("{} {}", c.index, c.bdf)).collect::<Vec<_>>().join(", ")),
        _ => anyhow::bail!("{want} fits more than one card; use the full address"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addresses() {
        assert_eq!(norm_bdf("00000000:AF:00.0"), "0000:af:00.0");
        assert_eq!(norm_bdf("0000:01:00.0"), "0000:01:00.0");
        assert_eq!(norm_bdf("00010000:01:00.0"), "10000:01:00.0");
        assert_eq!(norm_bdf("01:00.0"), "0000:01:00.0");
    }
    #[test]
    fn amd_readings() {
        let from = |v: &'static [(&str, f64)]| move |f: &str| v.iter().find(|(n, _)| *n == f).map(|(_, x)| *x);
        let mut c = Card::default();
        from_amdgpu(&mut c, &from(&[("gpu_busy_percent", 0.0), ("mem_info_vram_used", 1073741824.0), ("mem_info_vram_total", 17163091968.0)]),
            &from(&[("temp1_input", 41000.0), ("temp2_input", 55000.0), ("power1_input", 12000000.0), ("power1_cap", 110000000.0), ("freq1_input", 852000000.0), ("freq2_input", 945000000.0), ("in0_input", 762.0)]));
        assert_eq!((c.temp_c, c.power_w, c.power_limit_w, c.util_pct), (Some(41.0), Some(12.0), Some(110.0), Some(0.0)));
        assert_eq!((c.core_mhz, c.mem_mhz, c.volt_mv, c.vram_used_mb, c.vram_total_mb), (Some(852.0), Some(945.0), Some(762.0), Some(1024.0), Some(16368.0)));
        assert_eq!((c.fan_pct, c.mem_util_pct), (None, None), "what the card does not tell stays empty");
        let mut c = Card::default();
        from_amdgpu(&mut c, &|_| None, &from(&[("temp2_input", 60000.0), ("power1_average", 9000000.0)]));
        assert_eq!((c.temp_c, c.power_w, c.vram_total_mb), (Some(60.0), Some(9.0), None));
    }
    #[test]
    fn names() {
        let db = "1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t6860  Vega 10 [Instinct MI25/MI25x2/V340/V320]\n\t\t1002 0c35  Instinct MI25\n\t73df  Navi 22 [Radeon RX 6700/6700 XT]\n10de  NVIDIA Corporation\n\t1b81  GP104 [GeForce GTX 1070]\n\t6860  wrong\n";
        assert_eq!(name_in(db, "1002", "6860").as_deref(), Some("Instinct MI25/MI25x2/V340/V320"));
        assert_eq!(name_in(db, "1002", "73df").as_deref(), Some("Radeon RX 6700/6700 XT"));
        assert_eq!(name_in(db, "10de", "1b81").as_deref(), Some("GeForce GTX 1070"));
        assert_eq!(name_in(db, "1002", "1b81"), None, "another maker's card");
        let db = "# list\n1.0.0\n6860,\t00,\tAMD Radeon Instinct MI25\n73DF,\tC1,\tAMD Radeon RX 6700 XT\n";
        assert_eq!(amd_name_in(db, "73df", "c1").as_deref(), Some("Radeon RX 6700 XT"));
        assert_eq!(amd_name_in(db, "73DF", "00"), None);
    }
    #[test]
    fn picking() {
        let c = |i, b: &str| Card { index: i, bdf: b.into(), ..Default::default() };
        let v = [c(0, "0000:01:00.0"), c(1, "0000:af:00.0")];
        assert_eq!(pick(&v, "1").unwrap().bdf, "0000:af:00.0");
        assert_eq!(pick(&v, "AF:00.0").unwrap().index, 1);
        assert!(pick(&v, ":00.0").is_err() && pick(&v, "7").is_err());
    }
    #[test]
    fn leading_number() {
        assert_eq!(lead("250.00 W"), Some(250.0));
        assert_eq!(lead("N/A"), None);
    }
}
