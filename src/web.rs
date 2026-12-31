//! The web page, the JSON API and the Prometheus text. Changing a setting needs `--control` and the token
//! printed at the start, so neither another user nor another web page can turn a knob.
use crate::{knobs, sample::{History, Snapshot}};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::{io::Read, sync::{Arc, Mutex}};
use tiny_http::{Header, Method, Request, Response, Server};

pub fn prometheus(s: &Snapshot) -> String {
    let esc = |t: &str| t.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ");
    let mut o = String::new();
    let mut metric = |name: &str, help: &str, rows: Vec<(String, Option<f64>)>| {
        let rows: Vec<_> = rows.into_iter().filter_map(|(l, v)| v.map(|v| (l, v))).collect();
        if !rows.is_empty() {
            o += &format!("# HELP nauti_{name} {help}\n# TYPE nauti_{name} gauge\n");
            rows.iter().for_each(|(l, v)| o += &format!("nauti_{name}{{{l}}} {v}\n"));
        }
    };
    type Get = fn(&crate::cards::Card) -> Option<f64>;
    let per_card: [(&str, &str, Get); 12] = [
        ("temperature_celsius", "Core temperature", |c| c.temp_c),
        ("power_watts", "Board power", |c| c.power_w),
        ("power_limit_watts", "Power limit", |c| c.power_limit_w),
        ("core_clock_mhz", "Core clock", |c| c.core_mhz),
        ("memory_clock_mhz", "Memory clock", |c| c.mem_mhz),
        ("utilization_percent", "Core load", |c| c.util_pct),
        ("memory_utilization_percent", "Memory bus load", |c| c.mem_util_pct),
        ("memory_used_megabytes", "Memory in use", |c| c.vram_used_mb),
        ("memory_total_megabytes", "Memory size", |c| c.vram_total_mb),
        ("core_voltage_millivolts", "Core voltage", |c| c.volt_mv),
        ("fan_percent", "Fan", |c| c.fan_pct),
        ("card_tokens_per_second", "Tokens written per second by engines that use only this card", |c| c.tok_s),
    ];
    for (n, h, get) in per_card {
        metric(n, h, s.cards.iter().map(|c| (format!("card=\"{}\",name=\"{}\",driver=\"{}\"", esc(&c.bdf), esc(&c.name), esc(&c.driver)), get(c))).collect());
    }
    type GetE = fn(&crate::sample::EngineRow) -> Option<f64>;
    let per_engine: [(&str, &str, GetE); 5] = [
        ("engine_tokens_per_second", "Tokens written per second", |e| e.engine.tok_s),
        ("engine_prompt_tokens_per_second", "Prompt tokens read per second", |e| e.engine.prompt_tok_s),
        ("engine_tokens_per_joule", "Tokens written per joule of its cards", |e| e.tok_per_joule),
        ("engine_requests_running", "Requests in work", |e| e.engine.running),
        ("engine_requests_waiting", "Requests waiting", |e| e.engine.waiting),
    ];
    for (n, h, get) in per_engine {
        metric(n, h, s.engines.iter().map(|e| (format!("url=\"{}\",model=\"{}\",kind=\"{}\"", esc(&e.engine.url), esc(e.engine.name()), esc(&e.engine.kind)), get(e))).collect());
    }
    o
}

fn token() -> Result<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn head<'a>(rq: &'a Request, name: &'static str) -> Option<&'a str> {
    rq.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
}

pub fn serve(listen: &str, control: bool, hist: Arc<Mutex<History>>) -> Result<()> {
    let srv = Arc::new(Server::http(listen).map_err(|e| anyhow!("cannot listen on {listen}: {e}"))?);
    let tok = if control { Some(token()?) } else { None };
    match &tok {
        Some(t) => println!("http://{listen}/#{t}\nThe part after # lets this page change settings. Do not share it."),
        None => println!("http://{listen}/  (view only; --control adds the switches)"),
    }
    let hands: Vec<_> = (0..4)
        .map(|_| {
            let (srv, hist, tok) = (srv.clone(), hist.clone(), tok.clone());
            std::thread::spawn(move || {
                while let Ok(rq) = srv.recv() {
                    handle(rq, &hist, tok.as_deref());
                }
            })
        })
        .collect();
    hands.into_iter().for_each(|h| h.join().unwrap_or(()));
    Ok(())
}

fn handle(mut rq: Request, hist: &Mutex<History>, tok: Option<&str>) {
    let path = rq.url().split('?').next().unwrap_or("").to_string();
    if path == "/logo.png" {
        let r = Response::from_data(&include_bytes!("../assets/logo.png")[..]);
        let _ = rq.respond(r.with_header("Content-Type: image/png".parse::<Header>().expect("fixed text")));
        return;
    }
    let json_t = "application/json";
    let (code, kind, body): (u16, &str, String) = match (rq.method(), path.as_str()) {
        (Method::Get, "/") => (200, "text/html; charset=utf-8", include_str!("page.html").into()),
        (Method::Get, "/themes.css") => (200, "text/css; charset=utf-8", include_str!("themes.css").into()),
        (Method::Get, "/api/now") => (200, json_t, serde_json::to_string(&hist.lock().unwrap().0.back()).unwrap_or_default()),
        (Method::Get, "/api/history") => (200, json_t, serde_json::to_string(&hist.lock().unwrap().0).unwrap_or_default()),
        (Method::Get, "/api/settings") => (200, json_t, json!({"control": tok.is_some(), "settings": knobs::list()}).to_string()),
        (Method::Get, "/metrics") => (200, "text/plain; version=0.0.4", hist.lock().unwrap().0.back().map(prometheus).unwrap_or_default()),
        (Method::Post, "/api/set") => match tok {
            Some(t) if head(&rq, "X-Nauti-Token") == Some(t) => {
                let mut s = String::new();
                let _ = rq.as_reader().take(4096).read_to_string(&mut s);
                let v: Value = serde_json::from_str(&s).unwrap_or_default();
                match knobs::set(v["name"].as_str().unwrap_or(""), v["value"].as_str().unwrap_or(""), false) {
                    Ok(m) => (200, json_t, json!({"done": m}).to_string()),
                    Err(e) => (400, json_t, json!({"error": format!("{e:#}")}).to_string()),
                }
            }
            _ => (403, json_t, json!({"error": "open the full address that nauti-smi web --control printed"}).to_string()),
        },
        _ => (404, json_t, json!({"error": "not here"}).to_string()),
    };
    let mut r = Response::from_string(body).with_status_code(code);
    for h in [format!("Content-Type: {kind}"), "Cache-Control: no-store".into(), "X-Frame-Options: DENY".into(), "X-Content-Type-Options: nosniff".into(), "Referrer-Policy: no-referrer".into()] {
        if let Ok(h) = h.parse::<Header>() {
            r.add_header(h);
        }
    }
    let _ = rq.respond(r);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::Card;
    #[test]
    fn unknown_readings_are_left_out() {
        let s = Snapshot { cards: vec![Card { bdf: "a".into(), name: "x \"y\"".into(), temp_c: Some(50.0), ..Default::default() }], ..Default::default() };
        let t = prometheus(&s);
        assert!(t.contains("nauti_temperature_celsius{card=\"a\",name=\"x \\\"y\\\"\",driver=\"\"} 50"));
        assert!(!t.contains("power_watts"));
    }
}
