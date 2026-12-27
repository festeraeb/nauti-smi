//! Cards: `nvidia_rs` from sysfs (works without libnvidia-ml), every other card through the all-smi library.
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
    let mut v: Vec<String> = fs::read_dir("/sys/bus/pci/devices")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let p = e.path();
            read(p.join("vendor")).as_deref() == Some("0x10de") && read(p.join("class")).is_some_and(|c| c.starts_with("0x03"))
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Marketing name from the system's pci.ids.
fn pci_name(bdf: &str) -> Option<String> {
    let id = read(format!("/sys/bus/pci/devices/{bdf}/device"))?.trim_start_matches("0x").to_lowercase();
    let db = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"].iter().find_map(|p| fs::read(p).ok())?;
    let db = String::from_utf8_lossy(&db);
    let line = db.lines().skip_while(|l| !l.starts_with("10de")).skip(1).take_while(|l| l.starts_with(['\t', '#'])).find_map(|l| l.strip_prefix(&format!("\t{id}  ")))?;
    // "GP104 [GeForce GTX 1070]" -> "GeForce GTX 1070"
    Some(line.split_once('[').and_then(|(_, r)| r.split_once(']')).map_or(line, |(n, _)| n).to_string())
}

fn hwmon(bdf: &str) -> Option<std::path::PathBuf> {
    fs::read_dir(format!("/sys/bus/pci/devices/{bdf}/hwmon")).ok()?.flatten().next().map(|e| e.path())
}

fn pcie(bdf: &str) -> Option<String> {
    let d = format!("/sys/bus/pci/devices/{bdf}");
    let gen = match read(format!("{d}/current_link_speed"))?.split(' ').next()? {
        "2.5" => 1,
        "5.0" => 2,
        "8.0" => 3,
        "16.0" => 4,
        "32.0" => 5,
        "64.0" => 6,
        _ => return None,
    };
    Some(format!("{gen}x{}", read(format!("{d}/current_link_width"))?))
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
