//! `best`: which driver and settings suit this machine's cards, by measurement. Each setup is a pair of commands
//! (on, off) in a file only root can write. A setup is used only when it was measured on the running kernel and beats
//! the fallback; one that fails its check, or takes the machine down, is not tried again until it is tested again.
use crate::{bench, cards::driver_of};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io::Write, os::unix::fs::MetadataExt, path::Path, process::Command, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

const DAY: u64 = 86_400;
/// So many times may the machine go down while a setup runs, within a week, before it is set aside.
const CRASHES: usize = 2;

#[derive(Deserialize)]
pub struct Config {
    /// engine that answers the test requests, and its model
    pub url: String,
    pub model: Option<String>,
    /// the setup the machine starts with by itself
    pub fallback: String,
    /// how much faster than the fallback a setup must be, 0.02 = 2 %
    #[serde(default = "margin")]
    pub margin: f64,
    /// how long the engine may take after a switch until it answers
    #[serde(default = "ready")]
    pub ready_s: u64,
    pub setups: BTreeMap<String, Setup>,
}
fn ready() -> u64 {
    180
}
fn margin() -> f64 {
    0.02
}

#[derive(Deserialize)]
pub struct Setup {
    #[serde(default)]
    pub about: String,
    /// commands to reach the setup from the fallback, and to go back; the fallback has none
    pub on: Option<String>,
    pub off: Option<String>,
    /// PCI address -> driver: how to see that the setup is on
    pub cards: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Score {
    pub reads: f64,
    pub writes: f64,
    pub kernel: String,
    pub at: u64,
}
impl Score {
    /// Seconds for a usual request: 1000 tokens read, 250 written.
    pub fn seconds(&self) -> f64 {
        1000.0 / self.reads + 250.0 / self.writes
    }
}

#[derive(Serialize, Deserialize, Default, Debug)]
#[serde(default)]
pub struct State {
    pub scores: BTreeMap<String, Score>,
    /// setup -> why it is set aside
    pub failed: BTreeMap<String, String>,
    /// written before a switch, taken away after the check: still there after a restart = the switch took the machine down
    pub trying: Option<Mark>,
    /// in use since; taken away on an orderly shutdown
    pub running: Option<Mark>,
    pub crashes: Vec<(String, u64)>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Mark {
    pub setup: String,
    pub boot: String,
}

/// The setup to use, and why.
pub fn choose(c: &Config, s: &State, kernel: &str) -> (String, String) {
    let fall = |why: String| (c.fallback.clone(), why);
    let good = |n: &str| s.scores.get(n).filter(|x| x.kernel == kernel);
    let Some(base) = good(&c.fallback) else { return fall(format!("{} was not measured on this kernel, so nothing can be compared", c.fallback)) };
    let best = c.setups.keys().filter(|n| **n != c.fallback && !s.failed.contains_key(*n)).filter_map(|n| Some((n, good(n)?.seconds()))).min_by(|a, b| a.1.total_cmp(&b.1));
    match best {
        Some((n, t)) if t < base.seconds() * (1.0 - c.margin) => (n.clone(), format!("{:.1} % less time for a usual request than {}", 100.0 * (1.0 - t / base.seconds()), c.fallback)),
        Some((n, _)) => fall(format!("{n} is not more than {:.0} % faster", c.margin * 100.0)),
        None => fall("no other setup is measured on this kernel and in good order".into()),
    }
}

/// Reads the marks of an earlier boot. Returns what it found, for the log.
pub fn look_back(s: &mut State, boot: &str, now: u64) -> Vec<String> {
    let mut v = vec![];
    if let Some(m) = s.trying.take_if(|m| m.boot != boot) {
        v.push(format!("the machine went down while switching to {}: set aside", m.setup));
        s.failed.insert(m.setup, "the machine went down during the switch".into());
        s.running = None;
    }
    if let Some(m) = s.running.take_if(|m| m.boot != boot) {
        s.crashes.retain(|c| c.1 + 7 * DAY > now);
        s.crashes.push((m.setup.clone(), now));
        let n = s.crashes.iter().filter(|c| c.0 == m.setup).count();
        v.push(format!("the machine did not shut down in order while {} was in use ({n} in 7 days)", m.setup));
        if n >= CRASHES {
            s.failed.insert(m.setup, format!("the machine went down {n} times in 7 days"));
        }
    }
    v
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
fn sys(p: &str) -> String {
    crate::cards::read(p).unwrap_or_default()
}
fn boot() -> String {
    sys("/proc/sys/kernel/random/boot_id")
}
fn kernel() -> String {
    sys("/proc/sys/kernel/osrelease")
}

pub fn load_config(p: &Path) -> Result<Config> {
    let m = fs::metadata(p).with_context(|| format!("no setups file {}", p.display()))?;
    if m.uid() != 0 || m.mode() & 0o022 != 0 {
        bail!("{} holds commands that run as root: it must belong to root and be writable by root only", p.display());
    }
    let c: Config = serde_json::from_str(&fs::read_to_string(p)?).with_context(|| format!("reading {}", p.display()))?;
    if !c.setups.contains_key(&c.fallback) {
        bail!("the fallback {} is not one of the setups", c.fallback);
    }
    if let Some((n, _)) = c.setups.iter().find(|(n, s)| **n != c.fallback && (s.on.is_none() || s.off.is_none() || s.cards.is_empty())) {
        bail!("setup {n} needs on, off and cards");
    }
    Ok(c)
}

pub struct Best {
    pub config: Config,
    pub state: State,
    file: std::path::PathBuf,
    key: Option<String>,
}

impl Best {
    pub fn open(config: &Path, state: &Path, key: Option<String>) -> Result<Self> {
        let state_now = match fs::read_to_string(state) {
            Ok(t) => serde_json::from_str(&t).with_context(|| format!("reading {}", state.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e).context(format!("reading {}", state.display())),
        };
        Ok(Self { config: load_config(config)?, state: state_now, file: state.into(), key })
    }

    /// On the disk before the next step, because that step can take the machine down.
    fn save(&self) -> Result<()> {
        let dir = self.file.parent().context("state file without a folder")?;
        fs::create_dir_all(dir)?;
        let tmp = self.file.with_extension("new");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(serde_json::to_string_pretty(&self.state)?.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, &self.file)?;
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    fn is_on(&self, n: &str) -> bool {
        self.config.setups.get(n).is_some_and(|s| !s.cards.is_empty() && s.cards.iter().all(|(b, d)| driver_of(b) == *d))
    }
    pub fn active(&self) -> Option<String> {
        self.config.setups.keys().find(|n| self.is_on(n)).cloned()
    }

    fn sh(cmd: &str) -> Result<()> {
        println!("-> {cmd}");
        if !Command::new("sh").args(["-c", cmd]).status()?.success() {
            bail!("failed: {cmd}");
        }
        Ok(())
    }

    /// One short question, asked again until it is answered: after a switch the engine is still starting.
    fn answers(&self) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(self.config.ready_s);
        loop {
            match bench::run(&self.config.url, self.config.model.clone(), 8, 20, vec![], self.key.clone()) {
                Ok(_) => return Ok(()),
                Err(e) if Instant::now() >= end => return Err(e.context(format!("no answer in {} s", self.config.ready_s))),
                Err(_) => std::thread::sleep(Duration::from_secs(3)),
            }
        }
    }

    /// Three real requests; the middle one counts. One before them may load the model and is not counted.
    fn measure(&self) -> Result<Score> {
        let ask = |tokens, words| bench::run(&self.config.url, self.config.model.clone(), tokens, words, vec![], self.key.clone());
        self.answers()?;
        let (mut r, mut w) = (vec![], vec![]);
        for _ in 0..3 {
            let x = ask(250, 400)?;
            r.push(x.prompt_tok_s.context("the engine does not say how fast it reads")?);
            w.push(x.tok_s);
        }
        r.sort_by(f64::total_cmp);
        w.sort_by(f64::total_cmp);
        Ok(Score { reads: r[1], writes: w[1], kernel: kernel(), at: now() })
    }

    fn to_fallback(&mut self) -> Result<()> {
        let fall = self.config.fallback.clone();
        if let Some(a) = self.active().filter(|a| *a != fall) {
            Self::sh(self.config.setups[&a].off.as_deref().unwrap_or("false"))?;
        } else if !self.is_on(&fall) {
            // half way: every way back is tried
            for s in self.config.setups.values().filter_map(|s| s.off.as_deref()) {
                let _ = Self::sh(s);
            }
        }
        if !self.is_on(&fall) {
            bail!("the cards are not back on {fall}");
        }
        self.state.trying = None;
        self.state.running = None;
        self.save()
    }

    /// Switches, then asks the engine one question. Whatever fails, the cards go back to the fallback.
    fn go(&mut self, n: &str) -> Result<()> {
        if self.is_on(n) {
            self.state.trying = None; // a run that was cut off after its switch leaves its mark
            return self.save();
        }
        self.to_fallback()?;
        if n == self.config.fallback {
            return Ok(());
        }
        let mark = Mark { setup: n.into(), boot: boot() };
        self.state.trying = Some(mark.clone());
        self.save()?;
        let on = self.config.setups[n].on.clone().unwrap_or_default();
        let r = Self::sh(&on).and_then(|()| if self.is_on(n) { Ok(()) } else { bail!("the cards are not on {n}") }).and_then(|()| self.answers());
        if let Err(e) = r {
            if self.is_on(&self.config.fallback) {
                // refused before anything changed (a program had the cards): that says nothing about the setup
                self.state.trying = None;
                self.save()?;
                bail!("{n} was not switched on ({e:#}); the cards stayed on {}", self.config.fallback);
            }
            self.state.failed.insert(n.into(), format!("{e:#}"));
            self.save()?;
            self.to_fallback().with_context(|| format!("{n} failed ({e:#}), and so did the way back"))?;
            bail!("{n} failed ({e:#}); the cards are back on {}", self.config.fallback);
        }
        self.state.trying = None;
        self.state.running = Some(mark);
        self.save()
    }

    pub fn show(&self) {
        let on = self.active();
        for (n, s) in &self.config.setups {
            let score = self.state.scores.get(n).map_or("not measured".into(), |x| format!("reads {:.0} tok/s, writes {:.1} tok/s, usual request {:.2} s{}", x.reads, x.writes, x.seconds(), if x.kernel == kernel() { "" } else { " (on another kernel: does not count)" }));
            println!("{} {n}: {score}{}\n    {}", if on.as_ref() == Some(n) { "*" } else { " " }, self.state.failed.get(n).map_or(String::new(), |w| format!("; SET ASIDE: {w}")), s.about);
        }
        let (n, why) = choose(&self.config, &self.state, &kernel());
        println!("best: {n} ({why})");
    }

    /// Measures the setups named, or the one that is on now when none is named.
    pub fn test(&mut self, names: Vec<String>) -> Result<()> {
        let was = self.active().context("the cards are on none of the setups")?;
        let names = if names.is_empty() { vec![was.clone()] } else { names };
        if let Some(n) = names.iter().find(|n| !self.config.setups.contains_key(*n)) {
            bail!("no setup {n}");
        }
        let mut bad = vec![];
        for n in &names {
            match self.go(n).and_then(|()| self.measure()) {
                Ok(s) => {
                    println!("{n}: reads {:.0} tok/s, writes {:.1} tok/s", s.reads, s.writes);
                    self.state.scores.insert(n.clone(), s);
                    self.state.failed.remove(n);
                    self.state.crashes.retain(|c| c.0 != *n);
                    self.save()?;
                }
                Err(e) => bad.push(format!("{n}: {e:#}")),
            }
        }
        if !self.state.failed.contains_key(&was) {
            self.go(&was)?;
        }
        if bad.is_empty() { Ok(()) } else { bail!("{}", bad.join("\n")) }
    }

    pub fn apply(&mut self) -> Result<()> {
        look_back(&mut self.state, &boot(), now()).iter().for_each(|l| println!("{l}"));
        self.save()?;
        let (n, why) = choose(&self.config, &self.state, &kernel());
        println!("best: {n} ({why})");
        self.go(&n)?;
        if n != self.config.fallback && self.state.running.is_none() {
            self.state.running = Some(Mark { setup: n.clone(), boot: boot() });
            self.save()?;
        }
        println!("in use: {}", self.active().unwrap_or_else(|| "none of the setups".into()));
        Ok(())
    }

    /// For an orderly shutdown: what runs now did not take the machine down.
    pub fn leave(&mut self) -> Result<()> {
        self.state.running = None;
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cfg() -> Config {
        serde_json::from_str(r#"{"url":"http://x","fallback":"stock","setups":{
            "stock":{"cards":{"a":"nvidia"}},
            "rust":{"on":"true","off":"true","cards":{"a":"nvidia_rs"}},
            "fast":{"on":"true","off":"true","cards":{"a":"nvidia_rs"}}}}"#).unwrap()
    }
    fn st(v: &[(&str, f64, f64, &str)]) -> State {
        State { scores: v.iter().map(|(n, r, w, k)| (n.to_string(), Score { reads: *r, writes: *w, kernel: k.to_string(), at: 0 })).collect(), ..Default::default() }
    }
    #[test]
    fn the_fastest_measured_setup_wins() {
        let s = st(&[("stock", 586.0, 49.0, "k"), ("rust", 579.0, 49.6, "k"), ("fast", 589.0, 52.0, "k")]);
        assert_eq!(choose(&cfg(), &s, "k").0, "fast");
    }
    #[test]
    fn a_draw_stays_on_the_fallback() {
        let s = st(&[("stock", 586.0, 49.0, "k"), ("rust", 579.0, 49.6, "k")]);
        assert_eq!(choose(&cfg(), &s, "k").0, "stock");
    }
    #[test]
    fn another_kernel_or_no_comparison_means_fallback() {
        assert_eq!(choose(&cfg(), &st(&[("stock", 500.0, 50.0, "k2"), ("fast", 900.0, 90.0, "k")]), "k2").0, "stock");
        assert_eq!(choose(&cfg(), &st(&[("fast", 900.0, 90.0, "k")]), "k").0, "stock");
    }
    #[test]
    fn a_switch_that_took_the_machine_down_is_not_repeated() {
        let mut s = st(&[("stock", 500.0, 50.0, "k"), ("fast", 900.0, 90.0, "k")]);
        s.trying = Some(Mark { setup: "fast".into(), boot: "old".into() });
        assert_eq!(look_back(&mut s, "new", 10).len(), 1);
        assert_eq!(choose(&cfg(), &s, "k").0, "stock");
        assert!(s.trying.is_none());
    }
    #[test]
    fn two_crashes_in_a_week_set_it_aside_one_does_not() {
        let mut s = st(&[("stock", 500.0, 50.0, "k"), ("fast", 900.0, 90.0, "k")]);
        let run = |s: &mut State, boot: &str| s.running = Some(Mark { setup: "fast".into(), boot: boot.into() });
        run(&mut s, "1");
        look_back(&mut s, "2", DAY);
        assert_eq!(choose(&cfg(), &s, "k").0, "fast");
        run(&mut s, "2");
        look_back(&mut s, "3", 20 * DAY); // the first one is long ago
        assert_eq!(choose(&cfg(), &s, "k").0, "fast");
        run(&mut s, "3");
        look_back(&mut s, "4", 21 * DAY);
        assert_eq!(choose(&cfg(), &s, "k").0, "stock");
    }
    #[test]
    fn a_refused_switch_is_no_failure_a_broken_one_is() {
        // no such cards here: driver_of says "none" for both, so the drivers in the test are "none" and "x"
        let dir = std::env::temp_dir().join(format!("nauti-best-{}", std::process::id()));
        let open = |fallback_driver: &str| Best {
            config: serde_json::from_str(&format!(r#"{{"url":"http://127.0.0.1:1","ready_s":0,"fallback":"stock","setups":{{
                "stock":{{"cards":{{"no-card":"{fallback_driver}"}}}},"rust":{{"on":"false","off":"true","cards":{{"no-card":"x"}}}}}}}}"#)).unwrap(),
            state: State::default(), file: dir.join("s.json"), key: None };
        let mut b = open(&driver_of("no-card"));
        assert!(b.go("rust").is_err() && b.state.failed.is_empty() && b.state.trying.is_none());
        let mut b = open("other"); // the cards are on neither: the way back is tried and reported
        assert!(b.go("rust").is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn the_same_boot_is_no_crash() {
        let mut s = State { running: Some(Mark { setup: "fast".into(), boot: "b".into() }), ..Default::default() };
        assert!(look_back(&mut s, "b", 5).is_empty() && s.running.is_some());
    }
}
