mod bench;
mod best;
mod cards;
mod engines;
mod knobs;
mod sample;
mod switch;
mod tui;
mod web;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use sample::{History, Sampler, Snapshot};
use std::{sync::{Arc, Mutex}, time::Duration};
use tui::f;

#[derive(Parser)]
#[command(version, about = "Monitor for NVIDIA and AMD cards and the engines on them, and switchboard for nvdriver (nvidia_rs).\nWithout a command it opens the terminal view.")]
struct Cli {
    /// Engine or Lemonade server to watch as well, for example http://10.0.0.5:8000 (can be given more than once)
    #[arg(long, global = true)]
    engine: Vec<String>,
    /// Seconds between readings
    #[arg(long, global = true, default_value_t = 1.0)]
    interval: f64,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Driver {
    Rust,
    Stock,
}

#[derive(Subcommand)]
enum Cmd {
    /// Live terminal view (the default)
    Top,
    /// One reading as a table
    Show {
        /// machine-readable
        #[arg(long)]
        json: bool,
    },
    /// Web page with graphs, JSON at /api/now, Prometheus at /metrics
    Web {
        #[arg(long, default_value = "127.0.0.1:9177")]
        listen: String,
        /// let the page change live settings (needs root and the printed address)
        #[arg(long)]
        control: bool,
    },
    /// Time one real request: tokens per second, power and tokens per joule
    Bench {
        /// address of the engine, for example http://127.0.0.1:8001
        url: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, default_value_t = 256)]
        tokens: u32,
        /// words of filler text in the prompt, to test reading
        #[arg(long, default_value_t = 400)]
        prompt_words: usize,
        /// card whose power counts (default: the cards the engine has open)
        #[arg(long)]
        card: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// List the driver's settings and what they do
    Settings {
        /// also those that are fixed when the driver is loaded
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Change a live setting: nauti-smi set gp10x_boost3_power_w 120
    Set {
        name: String,
        value: String,
        /// needed for settings that can corrupt memory or hang a card
        #[arg(long)]
        force: bool,
    },
    /// Save the live settings under a name, or put them back
    Profile {
        #[command(subcommand)]
        what: Profile,
    },
    /// Move a card to nvidia_rs or back to the stock driver; shows the plan unless --yes is given
    Switch {
        to: Driver,
        /// number or PCI address
        card: String,
        /// module name, or the path of a .ko file
        #[arg(long, default_value = "nvidia_rs")]
        module: String,
        /// folder with the firmware files
        #[arg(long)]
        firmware: Option<String>,
        /// driver setting for loading, NAME=VALUE (can be given more than once)
        #[arg(long)]
        param: Vec<String>,
        #[arg(long)]
        yes: bool,
        /// move it even though a program or a screen uses it
        #[arg(long)]
        force: bool,
    },
    /// Measure drivers and settings on this machine and use the best one, with the stock driver as the way back
    Best {
        /// the setups: their commands and cards
        #[arg(long, default_value = "/etc/nauti-smi/setups.json")]
        config: std::path::PathBuf,
        #[arg(long, default_value = "/var/lib/nauti-smi/best.json")]
        state: std::path::PathBuf,
        #[command(subcommand)]
        what: Option<BestCmd>,
    },
}

#[derive(Subcommand)]
enum BestCmd {
    /// What was measured, and what is best (the default)
    Show,
    /// Measure setups with real requests, by name; without a name the one in use. Other setups are switched on and back
    Test { names: Vec<String> },
    /// Switch to the best setup; for the start of the machine
    Apply,
    /// Note an orderly shutdown
    Leave,
}

#[derive(Subcommand)]
enum Profile {
    Save { name: String },
    Apply { name: String },
}

fn table(s: &Snapshot) {
    let w = s.cards.iter().map(|c| c.name.chars().count()).max().unwrap_or(0).clamp(4, 40);
    println!("{:<2} {:<w$} {:<13} {:<10} {:>5} {:>10} {:>6} {:>6} {:>5} {:>12} {:>5} {:>6}", "#", "card", "address", "driver", "temp", "power", "core", "mem", "load", "memory", "PCIe", "tok/s");
    for c in &s.cards {
        let vram = c.vram_used_mb.zip(c.vram_total_mb).map_or("-".into(), |(u, t)| format!("{:.1}/{:.1}G", u / 1024.0, t / 1024.0));
        let power = c.power_limit_w.map_or(f(c.power_w, 0, "W"), |l| format!("{}/{l:.0}W", f(c.power_w, 0, "")));
        println!("{:<2} {:<w$.w$} {:<13} {:<10} {:>5} {:>10} {:>6} {:>6} {:>5} {:>12} {:>5} {:>6}", c.index, c.name, c.bdf, c.driver, f(c.temp_c, 0, "C"), power, f(c.core_mhz, 0, ""), f(c.mem_mhz, 0, ""), f(c.util_pct, 0, "%"), vram, c.pcie.as_deref().unwrap_or("-"), f(c.tok_s, 1, ""));
    }
    for r in &s.engines {
        let e = &r.engine;
        println!("engine {} [{}] {}: writes {} tok/s, reads {} tok/s, {} tok/J, busy {}, waiting {}", e.name(), e.label(), e.url, f(e.tok_s, 1, ""), f(e.prompt_tok_s, 0, ""), f(r.tok_per_joule, 2, ""), e.busy(), f(e.waiting, 0, ""));
    }
}

fn watch(mut s: Sampler, every: f64) -> Arc<Mutex<History>> {
    let h = Arc::new(Mutex::new(History::default()));
    let h2 = h.clone();
    h.lock().unwrap().push(s.sample());
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs_f64(every.clamp(0.2, 3600.0)));
        let n = s.sample();
        h2.lock().unwrap().push(n);
    });
    h
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let key = std::env::var("NAUTI_ENGINE_KEY").ok().filter(|k| !k.is_empty());
    let sampler = || Sampler::new(cli.engine.clone(), key.clone());
    match cli.cmd.unwrap_or(Cmd::Top) {
        Cmd::Top => tui::run(watch(sampler(), cli.interval))?,
        Cmd::Web { listen, control } => web::serve(&listen, control, watch(sampler(), cli.interval))?,
        Cmd::Show { json } => {
            let mut s = sampler();
            s.sample();
            std::thread::sleep(Duration::from_secs_f64(cli.interval.clamp(0.2, 60.0)));
            let n = s.sample(); // rates need two readings
            if json { println!("{}", serde_json::to_string_pretty(&n)?) } else { table(&n) }
        }
        Cmd::Bench { url, model, tokens, prompt_words, card, json } => {
            let mut s = Sampler::new(vec![url.clone()], key.clone());
            let now = s.sample();
            let mut bdfs = card.iter().map(|w| cards::pick(&now.cards, w).map(|c| c.bdf.clone())).collect::<Result<Vec<_>>>()?;
            if bdfs.is_empty() {
                let base = engines::base(&url);
                // through Lemonade: the engine that has the wanted model
                let served = |e: &engines::Engine| e.lemonade.as_ref().is_some_and(|l| l.url == base && Some(&l.model) == model.as_ref());
                bdfs = now.engines.iter().find(|e| e.engine.url == base || served(&e.engine)).map(|e| e.engine.cards.clone()).unwrap_or_default();
            }
            let r = bench::run(&url, model, tokens, prompt_words, bdfs, key)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!("{}\n  writes  {:.1} tok/s ({:.0} tokens, timed by the {})\n  reads   {} tok/s ({} tokens)\n  power   {} average, {} at most\n  energy  {} tokens per joule, whole request ({:.1} s)", r.model, r.tok_s, r.tokens, if r.timed_by == "engine" { "engine" } else { "wall clock, reading included" }, f(r.prompt_tok_s, 0, ""), f(r.prompt_tokens, 0, ""), f(r.avg_power_w, 0, " W"), f(r.max_temp_c, 0, " C"), f(r.tok_per_joule, 3, ""), r.seconds);
                if r.avg_power_w.is_none() {
                    println!("  (no power: run as root so the engine's card can be found, or add --card)");
                }
            }
        }
        Cmd::Settings { all, json } => {
            let v: Vec<_> = knobs::list().into_iter().filter(|k| all || k.live).collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else if v.is_empty() {
                println!("nvidia_rs is not loaded");
            }
            if !json {
                v.iter().for_each(|k| println!("{}{} = {}\n    {}", k.name, if k.live { "" } else { " (when loading)" }, k.value, k.about));
            }
        }
        Cmd::Set { name, value, force } => println!("{}", knobs::set(&name, &value, force)?),
        Cmd::Profile { what: Profile::Save { name } } => println!("{}", knobs::save(&name)?),
        Cmd::Profile { what: Profile::Apply { name } } => {
            let v = knobs::apply(&name)?;
            println!("{}", if v.is_empty() { "all settings are as saved".into() } else { v.join("\n") });
        }
        Cmd::Best { config, state, what } => {
            let mut b = best::Best::open(&config, &state, key)?;
            match what.unwrap_or(BestCmd::Show) {
                BestCmd::Show => b.show(),
                BestCmd::Test { names } => b.test(names)?,
                BestCmd::Apply => b.apply()?,
                BestCmd::Leave => b.leave()?,
            }
        }
        Cmd::Switch { to, card, module, firmware, param, yes, force } => {
            // sysfs only: an open libnvidia-ml would itself keep the card busy
            let all = cards::cards(None, None);
            switch::run(cards::pick(&all, &card)?, matches!(to, Driver::Rust), &switch::Opts { module, firmware, params: param }, yes, force)?;
        }
    }
    Ok(())
}
