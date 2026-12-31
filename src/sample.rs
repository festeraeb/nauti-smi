//! One reading of everything, and the history the graphs are drawn from.
use crate::{
    cards::{self, amd_bdfs, driver_of, nvidia_bdfs, read, Card},
    engines::{Engine, Engines},
};
use all_smi::AllSmi;
use nvml_wrapper::Nvml;
use serde::Serialize;
use std::{collections::VecDeque, os::fd::AsRawFd, time::{SystemTime, UNIX_EPOCH}};

#[derive(Serialize, Clone, Default)]
pub struct Snapshot {
    pub at: f64,
    pub cards: Vec<Card>,
    pub engines: Vec<EngineRow>,
}

#[derive(Serialize, Clone, Default)]
pub struct EngineRow {
    #[serde(flatten)]
    pub engine: Engine,
    /// tokens written per second / watts of the cards it uses (whole card, idle power included)
    pub tok_per_joule: Option<f64>,
}

pub struct Sampler {
    smi: Option<AllSmi>,
    nvml: Option<Nvml>,
    engines: Engines,
}

/// all-smi prints that its own AMD part is missing. Our AMD readings come from sysfs, so that line would only mislead.
fn all_smi() -> Option<AllSmi> {
    if amd_bdfs().is_empty() {
        return AllSmi::new().ok();
    }
    let null = std::fs::File::options().write(true).open("/dev/null").ok();
    // SAFETY: plain calls on file descriptors that are open; the copy of stderr is put back and closed below.
    let kept = unsafe { libc::fcntl(2, libc::F_DUPFD_CLOEXEC, 3) };
    if let Some(n) = null.as_ref().filter(|_| kept >= 0) {
        unsafe { libc::dup2(n.as_raw_fd(), 2) };
    }
    let s = AllSmi::new().ok();
    if kept >= 0 {
        unsafe {
            libc::dup2(kept, 2);
            libc::close(kept);
        }
    }
    s
}

/// Device number -> PCI address: the stock driver tells it, nvidia_rs numbers its cards in PCI order.
fn card_of(i: usize, rs_node: bool) -> Option<String> {
    let all = nvidia_bdfs();
    if !rs_node {
        let hit = all.iter().find(|b| {
            read(format!("/proc/driver/nvidia/gpus/{b}/information"))
                .and_then(|t| t.lines().find_map(|l| l.strip_prefix("Device Minor:").and_then(|n| n.trim().parse::<usize>().ok())))
                == Some(i)
        });
        if hit.is_some() {
            return hit.cloned();
        }
    }
    all.into_iter().filter(|b| driver_of(b) == "nvidia_rs").nth(i)
}

pub fn combine(mut cards: Vec<Card>, engines: Vec<Engine>) -> (Vec<Card>, Vec<EngineRow>) {
    for c in &mut cards {
        let own: Vec<f64> = engines.iter().filter(|e| e.cards == [c.bdf.clone()]).filter_map(|e| e.tok_s).collect();
        if !own.is_empty() {
            let t: f64 = own.iter().sum();
            c.tok_s = Some(t);
            c.tok_per_joule = c.power_w.filter(|w| *w > 0.0 && t > 0.0).map(|w| t / w);
        }
    }
    let rows = engines
        .into_iter()
        .map(|e| {
            let w: Option<f64> = e.cards.iter().map(|b| cards.iter().find(|c| c.bdf == *b).and_then(|c| c.power_w)).sum();
            EngineRow { tok_per_joule: e.tok_s.zip(w).filter(|(t, w)| *w > 0.0 && *t > 0.0).map(|(t, w)| t / w), engine: e }
        })
        .collect();
    (cards, rows)
}

impl Sampler {
    pub fn new(extra: Vec<String>, key: Option<String>) -> Self {
        Self { smi: all_smi(), nvml: Nvml::init().ok(), engines: Engines::new(extra, key) }
    }
    pub fn cards(&self) -> Vec<Card> {
        cards::cards(self.smi.as_ref(), self.nvml.as_ref())
    }
    pub fn sample(&mut self) -> Snapshot {
        let e = self.engines.sample(&card_of);
        let (cards, engines) = combine(self.cards(), e);
        Snapshot { at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64(), cards, engines }
    }
}

#[derive(Default)]
pub struct History(pub VecDeque<Snapshot>);
impl History {
    pub const KEEP: usize = 900;
    pub fn push(&mut self, s: Snapshot) {
        self.0.push_back(s);
        while self.0.len() > Self::KEEP {
            self.0.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rates_go_to_the_right_card() {
        let c = |b: &str, w| Card { bdf: b.into(), power_w: Some(w), ..Default::default() };
        let e = |cards: &[&str], t| Engine { cards: cards.iter().map(|s| s.to_string()).collect(), tok_s: Some(t), ..Default::default() };
        let (c, e) = combine(vec![c("a", 100.0), c("b", 50.0)], vec![e(&["a"], 40.0), e(&["a", "b"], 30.0), e(&[], 5.0)]);
        assert_eq!((c[0].tok_s, c[0].tok_per_joule, c[1].tok_s), (Some(40.0), Some(0.4), None));
        assert_eq!((e[1].tok_per_joule, e[2].tok_per_joule), (Some(0.2), None));
    }
}
