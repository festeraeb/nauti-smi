//! Moves a card between the stock driver and nvidia_rs. It shows the exact commands first and only runs
//! them with `--yes`; it stops at the first one that fails.
use crate::cards::{driver_of, read, Card};
use anyhow::{bail, Result};
use std::{fs, process::Command};

pub struct Step {
    pub what: String,
    pub cmd: String,
}

pub struct Opts {
    pub module: String,
    pub firmware: Option<String>,
    pub params: Vec<String>,
}

fn write(v: &str, path: String) -> String {
    format!("printf '%s\\n' '{v}' | timeout 120 tee {path} > /dev/null")
}

fn sane(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_-./=:,*".contains(c))
}

/// `loaded`: nvidia_rs is in the kernel now. `others`: other cards on the driver this card leaves.
pub fn plan(to_rust: bool, bdf: &str, driver: &str, loaded: bool, others: usize, o: &Opts) -> Result<Vec<Step>> {
    let mut v = vec![];
    let mut add = |what: &str, cmd: String| v.push(Step { what: what.into(), cmd });
    let dev = format!("/sys/bus/pci/devices/{bdf}");
    if let Some(bad) = o.params.iter().chain([&o.module]).chain(&o.firmware).find(|p| !sane(p)) {
        bail!("not allowed in a module option or path: {bad}");
    }
    if to_rust {
        if driver == "nvidia_rs" {
            bail!("{bdf} is on nvidia_rs already");
        }
        add("reserve the card for nvidia_rs", write("nvidia_rs", format!("{dev}/driver_override")));
        if driver != "none" {
            add(&format!("take the card from {driver}"), write(bdf, format!("/sys/bus/pci/drivers/{driver}/unbind")));
        }
        if driver == "nvidia" && others == 0 {
            // otherwise its /proc/driver/nvidia stays and nvidia_rs cannot put its own there
            add("unload the stock driver, no other card uses it", "for m in nvidia_drm nvidia_modeset nvidia_uvm nvidia_peermem nvidia; do test ! -d /sys/module/$m || timeout 60 rmmod $m; done".into());
        }
        if loaded {
            if !o.params.is_empty() {
                bail!("nvidia_rs is loaded, so --param has no effect; use `set` for live settings");
            }
            add("give the card to nvidia_rs", write(bdf, "/sys/bus/pci/drivers/nvidia_rs/bind".into()));
        } else {
            if let Some(f) = &o.firmware {
                add("firmware folder", format!("printf '%s' '{f}' > /sys/module/firmware_class/parameters/path"));
            }
            let load = if o.module.contains('/') { "insmod" } else { "modprobe" };
            if load == "insmod" {
                add("load what the module needs", format!("for d in $(modinfo -F depends {} | tr , ' '); do modprobe $d; done", o.module));
            }
            if load == "insmod" {
                add("remember the file, for the explanations of its settings", format!("realpath {} > {}", o.module, crate::knobs::MODULE_NOTE));
            } else {
                add("forget an older module file", format!("rm -f {}", crate::knobs::MODULE_NOTE));
            }
            let p = o.params.iter().map(|p| format!(" {p}")).collect::<String>();
            add("load nvidia_rs", format!("timeout 300 {load} {} pci_target={bdf} runtime_engines=1{p}", o.module));
        }
        add("check", format!("sleep 3; test \"$(basename $(readlink {dev}/driver))\" = nvidia_rs"));
    } else {
        if driver == "nvidia" {
            bail!("{bdf} is on the stock driver already");
        }
        if driver != "none" {
            add(&format!("take the card from {driver}"), write(bdf, format!("/sys/bus/pci/drivers/{driver}/unbind")));
        }
        if loaded && others == 0 {
            add("unload nvidia_rs", "timeout 180 rmmod nvidia_rs".into());
        }
        add("free the card for any driver", write("", format!("{dev}/driver_override")));
        add("stock driver", "modprobe nvidia".into());
        add("let the kernel bind the card", format!("test -e {dev}/driver || {}", write(bdf, "/sys/bus/pci/drivers_probe".into())));
        add("check", format!("sleep 3; test \"$(basename $(readlink {dev}/driver))\" = nvidia"));
    }
    Ok(v)
}

/// Why the card must not be moved now. `holders` are programs with a device node of any NVIDIA card open.
pub fn blockers(bdf: &str) -> Vec<String> {
    let mut v = vec![];
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        if pid == std::process::id() {
            continue;
        }
        let holds = fs::read_dir(e.path().join("fd")).into_iter().flatten().flatten().any(|f| fs::read_link(f.path()).is_ok_and(|t| t.to_string_lossy().starts_with("/dev/nvidia")));
        if holds {
            v.push(format!("program {} (pid {pid}) has an NVIDIA device open", read(e.path().join("comm")).unwrap_or_default()));
        }
    }
    for d in fs::read_dir(format!("/sys/bus/pci/devices/{bdf}/drm")).into_iter().flatten().flatten() {
        for c in fs::read_dir(d.path()).into_iter().flatten().flatten() {
            if read(c.path().join("status")).as_deref() == Some("connected") {
                v.push(format!("a screen is connected at {}", c.file_name().to_string_lossy()));
            }
        }
    }
    v
}

pub fn run(card: &Card, to_rust: bool, o: &Opts, yes: bool, force: bool) -> Result<()> {
    if !crate::cards::nvidia_bdfs().contains(&card.bdf) {
        bail!("{} ({}) is not an NVIDIA card; there is nothing to switch it to", card.name, card.bdf);
    }
    let others = crate::cards::nvidia_bdfs().iter().filter(|b| **b != card.bdf && driver_of(b) == card.driver).count();
    let steps = plan(to_rust, &card.bdf, &card.driver, fs::metadata("/sys/module/nvidia_rs").is_ok(), others, o)?;
    println!("{} ({}) from {} to {}:", card.name, card.bdf, card.driver, if to_rust { "nvidia_rs" } else { "the stock driver" });
    for (i, s) in steps.iter().enumerate() {
        println!("  {}. {}\n       {}", i + 1, s.what, s.cmd);
    }
    let b = blockers(&card.bdf);
    b.iter().for_each(|x| println!("  STOP: {x}"));
    if !yes {
        println!("Nothing was changed. Add --yes to run it (as root).");
        return Ok(());
    }
    if !b.is_empty() && !force {
        bail!("close these first, or add --force");
    }
    for s in &steps {
        println!("-> {}", s.what);
        if !Command::new("sh").args(["-c", &format!("set -e; {}", s.cmd)]).status()?.success() {
            bail!("stopped at: {}. Card is on: {}. See dmesg; way back: nauti-smi switch {} {} --yes", s.what, driver_of(&card.bdf), if to_rust { "stock" } else { "rust" }, card.bdf);
        }
    }
    println!("done: {} is on {}", card.bdf, driver_of(&card.bdf));
    if to_rust {
        println!("Its sensors can stay empty until the first program opens the card. Programs that expect /dev/nvidia*: tools/bind_dev_nodes.sh of nvdriver.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn o(p: &[&str]) -> Opts {
        Opts { module: "nvidia_rs".into(), firmware: None, params: p.iter().map(|s| s.to_string()).collect() }
    }
    const B: &str = "0000:01:00.0";
    #[test]
    fn to_rust_and_back() {
        let v = plan(true, B, "nvidia", false, 0, &o(&["gp10x_boost3=1"])).unwrap();
        assert!(v[1].cmd.contains("/drivers/nvidia/unbind"));
        assert!(v[2].cmd.contains("rmmod"));
        assert!(v[4].cmd.contains("modprobe nvidia_rs pci_target=0000:01:00.0 runtime_engines=1 gp10x_boost3=1"));
        let v = plan(false, B, "nvidia_rs", true, 0, &o(&[])).unwrap();
        assert!(v.iter().any(|s| s.cmd.contains("rmmod")));
        let v = plan(false, B, "nvidia_rs", true, 1, &o(&[])).unwrap();
        assert!(!v.iter().any(|s| s.cmd.contains("rmmod")), "another card still needs the module");
    }
    #[test]
    fn only_nvidia_cards_move() {
        let c = Card { bdf: "ffff:00:00.0".into(), name: "Radeon".into(), driver: "amdgpu".into(), ..Default::default() };
        assert!(run(&c, true, &Opts { module: "nvidia_rs".into(), firmware: None, params: vec![] }, true, true).unwrap_err().to_string().contains("not an NVIDIA card"));
    }
    #[test]
    fn stock_stays_for_other_cards() {
        let v = plan(true, B, "nvidia", false, 1, &o(&[])).unwrap();
        assert!(!v.iter().any(|s| s.cmd.contains("rmmod")));
    }
    #[test]
    fn refusals() {
        assert!(plan(true, B, "nvidia_rs", true, 0, &o(&[])).is_err());
        assert!(plan(false, B, "nvidia", false, 0, &o(&[])).is_err());
        assert!(plan(true, B, "nvidia", true, 1, &o(&["a=1"])).is_err());
        assert!(plan(true, B, "nvidia", false, 0, &o(&["a=1; reboot"])).is_err());
        assert!(plan(true, B, "nvidia", false, 0, &o(&["a='1"])).is_err());
    }
}
