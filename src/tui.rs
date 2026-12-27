//! The terminal view. Keys: arrows pick a card, Tab changes the page, q ends.
//! On the settings page: arrows pick, + and - change a number, Enter types a value.
use crate::{knobs::{self, Knob}, sample::{History, Snapshot}};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{prelude::*, widgets::*};
use std::{sync::{Arc, Mutex}, time::Duration};

pub fn f(v: Option<f64>, digits: usize, unit: &str) -> String {
    v.map_or("-".into(), |v| format!("{v:.digits$}{unit}"))
}

fn heat(t: Option<f64>) -> Style {
    match t {
        Some(t) if t >= 85.0 => Style::new().fg(Color::Red).bold(),
        Some(t) if t >= 75.0 => Style::new().fg(Color::Yellow),
        _ => Style::new(),
    }
}

/// Next value for + and -: a sensible step for the kind of setting.
pub fn step(name: &str, value: &str, up: bool) -> Option<String> {
    if let Some(on) = match value { "Y" => Some(true), "N" => Some(false), _ => None } {
        return (on != up).then(|| if up { "1".into() } else { "0".into() });
    }
    let v: i64 = value.parse().ok()?;
    let s = if name.ends_with("_w") { 5 } else if name.ends_with("_mv") { 25 } else if name.ends_with("_ms") { 100 } else if name.ends_with("_khz") { 13_500 } else { 1 };
    Some((if up { v + s } else { (v - s).max(0) }).to_string())
}

struct App {
    page: usize,
    card: usize,
    knob: usize,
    typing: Option<String>,
    say: String,
    knobs: Vec<Knob>,
}

pub fn run(hist: Arc<Mutex<History>>) -> Result<()> {
    let mut term = ratatui::try_init()?;
    let mut a = App { page: 0, card: 0, knob: 0, typing: None, say: String::new(), knobs: vec![] };
    let r = (|| -> Result<()> {
        loop {
            let (now, past) = {
                let h = hist.lock().unwrap();
                (h.0.back().cloned().unwrap_or_default(), h.0.iter().rev().take(240).rev().cloned().collect::<Vec<_>>())
            };
            a.card = a.card.min(now.cards.len().saturating_sub(1));
            if a.page == 1 {
                a.knobs = knobs::list().into_iter().filter(|k| k.live).collect();
                a.knob = a.knob.min(a.knobs.len().saturating_sub(1));
            }
            term.draw(|fr| draw(fr, &a, &now, &past))?;
            if !event::poll(Duration::from_millis(250))? {
                continue;
            }
            let Event::Key(k) = event::read()? else { continue };
            if k.kind == KeyEventKind::Release {
                continue;
            }
            let set = |a: &mut App, v: String| {
                if let Some(k) = a.knobs.get(a.knob) {
                    a.say = knobs::set(&k.name, &v, false).unwrap_or_else(|e| format!("not changed: {e:#}"));
                }
            };
            if let Some(mut t) = a.typing.take() {
                match k.code {
                    KeyCode::Enter => set(&mut a, t),
                    KeyCode::Esc => {}
                    KeyCode::Backspace => { t.pop(); a.typing = Some(t); }
                    KeyCode::Char(c) => { t.push(c); a.typing = Some(t); }
                    _ => a.typing = Some(t),
                }
                continue;
            }
            match k.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
                KeyCode::Tab => a.page = 1 - a.page,
                KeyCode::Up if a.page == 0 => a.card = a.card.saturating_sub(1),
                KeyCode::Down if a.page == 0 => a.card += 1,
                KeyCode::Up => a.knob = a.knob.saturating_sub(1),
                KeyCode::Down => a.knob += 1,
                KeyCode::Char(c @ ('+' | '=' | '-')) if a.page == 1 => {
                    match a.knobs.get(a.knob).and_then(|k| step(&k.name, &k.value, c != '-')) {
                        Some(v) => set(&mut a, v),
                        None => a.say = "press Enter and type a value".into(),
                    }
                }
                KeyCode::Enter if a.page == 1 && !a.knobs.is_empty() => a.typing = Some(String::new()),
                _ => {}
            }
        }
    })();
    ratatui::restore();
    r
}

fn draw(fr: &mut Frame, a: &App, now: &Snapshot, past: &[Snapshot]) {
    let [top, body, foot] = Layout::vertical([Constraint::Length(1), Constraint::Min(5), Constraint::Length(1)]).areas(fr.area());
    let tab = |n: usize, t: &str| if a.page == n { Span::from(format!(" {t} ")).reversed() } else { Span::from(format!(" {t} ")) };
    fr.render_widget(Line::from(vec![Span::from("nauti-smi ").bold(), tab(0, "cards"), tab(1, "settings")]), top);
    if a.page == 0 { overview(fr, body, a, now, past) } else { settings(fr, body, a) }
    let keys = if a.page == 0 { "up/down card   Tab settings   q quit" } else { "up/down pick   + - change   Enter type   Tab cards   q quit" };
    let foot_text = match &a.typing { Some(t) => format!("new value: {t}_   (Enter sets, Esc leaves it)"), None if a.say.is_empty() => keys.into(), None => format!("{}   |   {keys}", a.say) };
    fr.render_widget(Line::from(foot_text).dim(), foot);
}

fn overview(fr: &mut Frame, area: Rect, a: &App, now: &Snapshot, past: &[Snapshot]) {
    let rows = now.cards.iter().enumerate().map(|(i, c)| {
        let vram = c.vram_used_mb.zip(c.vram_total_mb).map_or("-".into(), |(u, t)| format!("{:.1}/{:.0}G", u / 1024.0, t / 1024.0));
        let power = match c.power_limit_w { Some(l) => format!("{}/{l:.0}W", f(c.power_w, 0, "")), None => f(c.power_w, 0, "W") };
        Row::new(vec![
            Cell::from(c.index.to_string()), Cell::from(c.name.clone()), Cell::from(c.driver.clone()).style(if c.driver == "nvidia_rs" { Style::new().fg(Color::Green) } else { Style::new() }),
            Cell::from(f(c.temp_c, 0, "C")).style(heat(c.temp_c)), Cell::from(power), Cell::from(f(c.core_mhz, 0, "")), Cell::from(f(c.mem_mhz, 0, "")), Cell::from(f(c.util_pct, 0, "%")), Cell::from(vram),
            Cell::from(c.pstate.clone().unwrap_or("-".into())), Cell::from(c.pcie.clone().unwrap_or("-".into())), Cell::from(f(c.tok_s, 1, "")).bold(), Cell::from(f(c.tok_per_joule, 2, "")),
        ]).style(if i == a.card { Style::new().bg(Color::Indexed(236)) } else { Style::new() })
    });
    let w = [2, 22, 10, 5, 10, 5, 5, 5, 11, 4, 6, 7, 6].map(Constraint::Length);
    let [t, e, g] = Layout::vertical([Constraint::Length(now.cards.len() as u16 + 3), Constraint::Length(now.engines.len().max(1) as u16 + 3), Constraint::Min(4)]).areas(area);
    fr.render_widget(Table::new(rows, w).header(Row::new(["#", "card", "driver", "temp", "power", "core", "mem", "load", "memory", "P", "PCIe", "tok/s", "tok/J"]).dim()).block(Block::bordered().title(" cards ")), t);
    let er = now.engines.iter().map(|r| {
        let e = &r.engine;
        Row::new(vec![e.model.clone(), e.kind.clone(), e.url.trim_start_matches("http://").into(), f(e.tok_s, 1, ""), f(e.prompt_tok_s, 0, ""), f(r.tok_per_joule, 2, ""), f(e.running, 0, ""), f(e.waiting, 0, "")])
    });
    let ew = [30, 10, 20, 8, 8, 7, 5, 5].map(Constraint::Length);
    let title = if now.engines.is_empty() { " engines: none found (try --engine URL, or run as root) " } else { " engines " };
    fr.render_widget(Table::new(er, ew).header(Row::new(["model", "engine", "address", "writes/s", "reads/s", "tok/J", "busy", "wait"]).dim()).block(Block::bordered().title(title)), e);
    let Some(c) = now.cards.get(a.card) else { return };
    let boxes = Layout::horizontal([Constraint::Ratio(1, 4); 4]).split(g);
    let mut spark = |i: usize, name: &str, unit: &str, digits: usize, max: Option<f64>, get: &dyn Fn(&crate::cards::Card) -> Option<f64>| {
        let v: Vec<Option<f64>> = past.iter().map(|s| s.cards.iter().find(|x| x.bdf == c.bdf).and_then(get)).collect();
        let data: Vec<Option<u64>> = v.iter().rev().take(boxes[i].width.saturating_sub(2) as usize).rev().map(|v| v.map(|v| (v * 10.0) as u64)).collect();
        let mut s = Sparkline::default().data(data).style(Style::new().fg(Color::Blue)).block(Block::bordered().title(format!(" {name} {} ", f(get(c), digits, unit))));
        if let Some(m) = max { s = s.max((m * 10.0) as u64) }
        fr.render_widget(s, boxes[i]);
    };
    spark(0, "tok/s", "", 1, None, &|c| c.tok_s);
    spark(1, "power", "W", 0, c.power_limit_w, &|c| c.power_w);
    spark(2, "temp", "C", 0, Some(100.0), &|c| c.temp_c);
    spark(3, "load", "%", 0, Some(100.0), &|c| c.util_pct);
}

fn settings(fr: &mut Frame, area: Rect, a: &App) {
    if a.knobs.is_empty() {
        fr.render_widget(Paragraph::new("nvidia_rs is not loaded, so there are no live settings.\nTo move a card: nauti-smi switch rust CARD   (shows the plan first)").block(Block::bordered()), area);
        return;
    }
    let [l, r] = Layout::vertical([Constraint::Min(5), Constraint::Length(6)]).areas(area);
    let rows = a.knobs.iter().map(|k| Row::new(vec![k.name.clone(), k.value.clone(), if knobs::careful(&k.name) { "careful: command line with --force".into() } else { String::new() }]));
    let mut st = TableState::default().with_selected(a.knob);
    fr.render_stateful_widget(Table::new(rows, [Constraint::Length(30), Constraint::Length(24), Constraint::Min(10)]).row_highlight_style(Style::new().reversed()).block(Block::bordered().title(" live settings of nvidia_rs ")), l, &mut st);
    fr.render_widget(Paragraph::new(a.knobs[a.knob].about.clone()).wrap(Wrap { trim: true }).block(Block::bordered().title(" what it does ")), r);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn steps() {
        assert_eq!(step("gp10x_boost3_power_w", "150", true).as_deref(), Some("155"));
        assert_eq!(step("gp10x_boost3_max_mv", "0", false).as_deref(), Some("0"));
        assert_eq!(step("idle_pstate", "N", true).as_deref(), Some("1"));
        assert_eq!(step("idle_pstate", "Y", true), None);
        assert_eq!(step("some_map", "0000:01:00.0=1", true), None);
    }
    #[test]
    fn draws_with_missing_readings() {
        let mut t = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        let s = Snapshot { cards: vec![crate::cards::Card { name: "GTX 1070".into(), driver: "nvidia_rs".into(), ..Default::default() }], ..Default::default() };
        for page in [0, 1] {
            let a = App { page, card: 0, knob: 0, typing: None, say: String::new(), knobs: vec![] };
            t.draw(|f| draw(f, &a, &s, std::slice::from_ref(&s))).unwrap();
        }
    }
}
