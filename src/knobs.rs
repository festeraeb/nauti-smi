//! Knobs: every setting of the loaded driver, read from the kernel itself, so a new driver build brings
//! its new knobs with it. Profiles are plain JSON files.
use crate::cards::read;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

/// Where `switch` notes the file it loaded: the kernel keeps the settings but not their explanations.
pub const MODULE_NOTE: &str = "/run/nauti-smi.module";
const DIR: &str = "/sys/module/nvidia_rs/parameters";

#[derive(Serialize, Clone, Debug)]
pub struct Knob {
    pub name: String,
    pub value: String,
    /// can be changed while the driver runs; the others only when it is loaded
    pub live: bool,
    pub about: String,
}

/// Knobs that can damage results or hang a card: they need `--force`.
const CAREFUL: [&str; 4] = ["inject_fault", "gddr5x_timing", "hbm_ndiv", "volt_uv"];
pub fn careful(name: &str) -> bool {
    CAREFUL.iter().any(|c| name.contains(c))
}

/// `parm:  name:text (type)` lines of modinfo.
pub fn parse_modinfo(t: &str) -> BTreeMap<String, String> {
    t.split('\0')
        .flat_map(str::lines)
        .filter_map(|l| l.trim().strip_prefix("parm:").unwrap_or(l).trim().split_once(':'))
        .map(|(n, d)| (n.trim().to_string(), d.trim().to_string()))
        .collect()
}

pub fn list() -> Vec<Knob> {
    let about = Command::new("modinfo").args(["-0", "-p", read(MODULE_NOTE).as_deref().unwrap_or("nvidia_rs")]).output().ok().filter(|o| o.status.success()).map(|o| parse_modinfo(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default();
    let mut v: Vec<Knob> = fs::read_dir(DIR)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            Knob {
                value: read(e.path()).unwrap_or_default(),
                live: e.metadata().is_ok_and(|m| m.permissions().mode() & 0o200 != 0),
                about: about.get(&name).cloned().unwrap_or_default(),
                name,
            }
        })
        .collect();
    v.sort_by(|a, b| b.live.cmp(&a.live).then(a.name.cmp(&b.name)));
    v
}

/// Sets one knob and reads it back. The driver may refuse a value or hold it inside the card's own range.
pub fn set(name: &str, value: &str, force: bool) -> Result<String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("not a setting name: {name}");
    }
    let p = PathBuf::from(DIR).join(name);
    let Ok(m) = fs::metadata(&p) else { bail!("the loaded driver has no setting {name} (is nvidia_rs loaded?)") };
    if m.permissions().mode() & 0o200 == 0 {
        bail!("{name} is fixed when the driver is loaded; use: nauti-smi switch rust CARD --param {name}={value}");
    }
    if careful(name) && !force {
        bail!("{name} can corrupt memory or hang the card; add --force if you mean it");
    }
    let old = read(&p).unwrap_or_default();
    fs::write(&p, value).with_context(|| format!("writing {name} (root needed; the driver also refuses values out of range)"))?;
    let new = read(&p).unwrap_or_default();
    Ok(format!("{name}: {old} -> {new}"))
}

fn profile_path(name: &str) -> Result<PathBuf> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        bail!("profile names: letters, digits, - and _");
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))).context("no home folder")?;
    Ok(base.join("nauti-smi").join(format!("{name}.json")))
}

pub fn save(name: &str) -> Result<String> {
    let p = profile_path(name)?;
    let m: BTreeMap<String, String> = list().into_iter().filter(|k| k.live && !careful(&k.name)).map(|k| (k.name, k.value)).collect();
    if m.is_empty() {
        bail!("nothing to save: nvidia_rs is not loaded");
    }
    fs::create_dir_all(p.parent().unwrap())?;
    fs::write(&p, serde_json::to_string_pretty(&m)?)?;
    Ok(format!("{} settings saved in {}", m.len(), p.display()))
}

pub fn apply(name: &str) -> Result<Vec<String>> {
    let p = profile_path(name)?;
    let m: BTreeMap<String, String> = serde_json::from_str(&fs::read_to_string(&p).with_context(|| format!("no profile {}", p.display()))?)?;
    let now: BTreeMap<String, String> = list().into_iter().map(|k| (k.name, k.value)).collect();
    m.into_iter().filter(|(k, v)| now.get(k) != Some(v)).map(|(k, v)| set(&k, &v, false)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modinfo_text() {
        let m = parse_modinfo("gp10x_boost3_power_w:Power limit in W (0=rated: see VBIOS) (uint)\0pci_target:cards (charp)\0");
        assert_eq!(m["gp10x_boost3_power_w"], "Power limit in W (0=rated: see VBIOS) (uint)");
        assert_eq!(m.len(), 2);
    }
    #[test]
    fn names_are_checked() {
        assert!(set("../x", "1", true).is_err());
        assert!(profile_path("../x").is_err() && profile_path("").is_err());
        assert!(careful("v100_hbm_ndiv_map") && !careful("gp10x_boost3_power_w"));
    }
}
