//! Engines: finds the programs that serve models, and counts their tokens.
//!
//! llama.cpp adds to its `/metrics` counters only when a request ends, so a long answer would read as
//! 0 tok/s and then as a spike. Its `/slots` list counts while it writes, so that one is asked first.
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    time::{Duration, Instant},
};

#[derive(Serialize, Clone, Default, Debug)]
pub struct Engine {
    pub url: String,
    pub kind: String,
    pub model: String,
    pub pid: Option<u32>,
    /// PCI addresses of the cards this program has open; empty when that cannot be read
    pub cards: Vec<String>,
    /// tokens written per second since the last reading
    pub tok_s: Option<f64>,
    /// prompt tokens read per second since the last reading
    pub prompt_tok_s: Option<f64>,
    pub running: Option<f64>,
    pub waiting: Option<f64>,
    pub tokens_total: Option<f64>,
}

#[derive(Default)]
struct Last {
    at: Option<Instant>,
    slots: HashMap<i64, (i64, f64)>,
    out: Option<f64>,
    prompt: Option<f64>,
    model: Option<String>,
}

pub struct Engines {
    agent: ureq::Agent,
    extra: Vec<String>,
    key: Option<String>,
    last: HashMap<String, Last>,
    found: Vec<(u32, u16, Vec<String>)>,
    found_at: Option<Instant>,
}

/// Value of a Prometheus counter, summed over its labels.
pub fn prom(text: &str, name: &str) -> Option<f64> {
    let v: Vec<f64> = text
        .lines()
        .filter_map(|l| l.strip_prefix(name))
        .filter(|r| r.starts_with([' ', '{']))
        .filter_map(|r| r.rsplit_once(' ').and_then(|(_, n)| n.parse().ok()))
        .collect();
    (!v.is_empty()).then(|| v.iter().sum())
}

const WROTE: [&str; 4] = ["llamacpp:tokens_predicted_total", "vllm:generation_tokens_total", "sglang:generation_tokens_total", "tgi_request_generated_tokens_sum"];
const READ: [&str; 4] = ["llamacpp:prompt_tokens_total", "vllm:prompt_tokens_total", "sglang:prompt_tokens_total", "tgi_request_input_length_sum"];
const RUN: [&str; 4] = ["llamacpp:requests_processing", "vllm:num_requests_running", "sglang:num_running_reqs", "tgi_batch_current_size"];
const WAIT: [&str; 4] = ["llamacpp:requests_deferred", "vllm:num_requests_waiting", "sglang:num_queue_reqs", "tgi_queue_size"];

fn first(text: &str, names: &[&str]) -> Option<f64> {
    names.iter().find_map(|n| prom(text, n))
}

/// Tokens written so far per slot: (slot, request, count). Two shapes exist in llama.cpp versions.
pub fn slot_counts(v: &Value) -> Vec<(i64, i64, f64)> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let nt = &s["next_token"];
            let nt = if nt.is_array() { &nt[0] } else { nt };
            let n = nt["n_decoded"].as_f64().or_else(|| s["n_decoded"].as_f64())?;
            Some((s["id"].as_i64()?, s["id_task"].as_i64().unwrap_or(-1), n))
        })
        .collect()
}

/// Inode -> port of everything that listens on TCP.
fn listeners() -> HashMap<u64, u16> {
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|p| fs::read_to_string(p).ok())
        .flat_map(|t| {
            t.lines()
                .skip(1)
                .filter_map(|l| {
                    let f: Vec<&str> = l.split_whitespace().collect();
                    (f.get(3) == Some(&"0A")).then_some(())?;
                    Some((f.get(9)?.parse().ok()?, u16::from_str_radix(f[1].rsplit(':').next()?, 16).ok()?))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Card index of a device node: /dev/nvidia0, /dev/nvidia-rs-rmapi-gpu0 -> 0.
pub fn node_index(path: &str) -> Option<usize> {
    let r = path.strip_prefix("/dev/nvidia")?;
    r.strip_prefix("-rs-rmapi-gpu").or_else(|| r.strip_prefix("-rs-gpu")).unwrap_or(r).parse().ok()
}

fn port_arg(args: &[String]) -> Option<u16> {
    args.iter().enumerate().find_map(|(i, a)| a.strip_prefix("--port=").map(str::to_string).or_else(|| (a == "--port").then(|| args.get(i + 1).cloned()).flatten())).and_then(|p| p.parse().ok())
}

/// Programs that hold a card (or are a known server by name) and listen on a port.
fn discover(card_of: &dyn Fn(usize, bool) -> Option<String>) -> Vec<(u32, u16, Vec<String>)> {
    let ports = listeners();
    let mut out = vec![];
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let args: Vec<String> = fs::read(e.path().join("cmdline")).map(|b| String::from_utf8_lossy(&b).split('\0').map(str::to_string).collect()).unwrap_or_default();
        let known = args.iter().take(4).any(|a| ["llama-server", "vllm", "sglang", "text-generation", "lemonade-burn-server", "koboldcpp"].iter().any(|k| a.contains(k)));
        let (mut cards, mut lis) = (HashSet::new(), HashSet::new());
        for fd in fs::read_dir(e.path().join("fd")).into_iter().flatten().flatten() {
            let Ok(t) = fs::read_link(fd.path()) else { continue };
            let t = t.to_string_lossy();
            if let Some(i) = node_index(&t) {
                cards.extend(card_of(i, t.contains("-rs-")));
            } else if let Some(p) = t.strip_prefix("socket:[").and_then(|r| r.trim_end_matches(']').parse().ok()).and_then(|i: u64| ports.get(&i)) {
                lis.insert(*p);
            }
        }
        if lis.is_empty() && known {
            lis.extend(port_arg(&args));
        }
        if known || !cards.is_empty() {
            let mut c: Vec<String> = cards.into_iter().collect();
            c.sort();
            out.extend(lis.into_iter().map(|p| (pid, p, c.clone())));
        }
    }
    out.sort();
    out
}

impl Engines {
    pub fn new(extra: Vec<String>, key: Option<String>) -> Self {
        Self { agent: ureq::AgentBuilder::new().timeout(Duration::from_millis(1200)).build(), extra, key, last: HashMap::new(), found: vec![], found_at: None }
    }

    fn get(&self, url: &str) -> Option<String> {
        let mut r = self.agent.get(url);
        if let Some(k) = &self.key {
            r = r.set("Authorization", &format!("Bearer {k}"));
        }
        let mut s = String::new();
        r.call().ok()?.into_reader().take(4 << 20).read_to_string(&mut s).ok()?;
        Some(s)
    }

    pub fn sample(&mut self, card_of: &dyn Fn(usize, bool) -> Option<String>) -> Vec<Engine> {
        if self.found_at.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
            self.found = discover(card_of);
            self.found_at = Some(Instant::now());
        }
        let mut todo: Vec<(String, Option<u32>, Vec<String>)> = self.found.iter().map(|(p, port, c)| (format!("http://127.0.0.1:{port}"), Some(*p), c.clone())).collect();
        for u in &self.extra {
            let u = u.trim_end_matches('/').trim_end_matches("/v1").to_string();
            if !todo.iter().any(|t| t.0 == u) {
                todo.push((u, None, vec![]));
            }
        }
        let mut out = vec![];
        for (url, pid, cards) in todo {
            let slots = self.get(&format!("{url}/slots")).and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(|v| v.as_array().is_some_and(|a| !a.is_empty()));
            let text = self.get(&format!("{url}/metrics")).unwrap_or_default();
            let (wrote, read) = (first(&text, &WROTE), first(&text, &READ));
            if slots.is_none() && wrote.is_none() {
                // An engine without a token counter is still listed, with its rates left empty; `bench` can time it.
                let health = self.get(&format!("{url}/health")).and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_default();
                if let (Some(kind), Some(model)) = (health["runtime"].as_str(), health["model_loaded"].as_str()) {
                    out.push(Engine { url, kind: kind.into(), model: model.into(), pid, cards, ..Default::default() });
                }
                continue;
            }
            let mut last = self.last.remove(&url).unwrap_or_default();
            let now = Instant::now();
            let dt = last.at.map(|t| (now - t).as_secs_f64()).filter(|d| *d > 0.05);
            // a counter that went down means the engine restarted: no rate for this reading
            let rate = |new: Option<f64>, old: Option<f64>| Some(new? - old?).filter(|d| *d >= 0.0).zip(dt).map(|(d, t)| d / t);
            let mut e = Engine {
                kind: if slots.is_some() || text.contains("llamacpp:") { "llama.cpp" } else if text.contains("vllm:") { "vLLM" } else if text.contains("sglang:") { "SGLang" } else { "TGI" }.into(),
                running: first(&text, &RUN),
                waiting: first(&text, &WAIT),
                tokens_total: wrote,
                tok_s: rate(wrote, last.out),
                prompt_tok_s: rate(read, last.prompt),
                url: url.clone(),
                pid,
                cards,
                ..Default::default()
            };
            if let Some(s) = &slots {
                let c = slot_counts(s);
                if !c.is_empty() {
                    let new: f64 = c.iter().map(|(id, task, n)| last.slots.get(id).filter(|(t, m)| t == task && m <= n).map_or(if last.at.is_some() { *n } else { 0.0 }, |(_, m)| n - m)).sum();
                    e.tok_s = dt.map(|d| new / d);
                    last.slots = c.into_iter().map(|(i, t, n)| (i, (t, n))).collect();
                }
                e.running = e.running.or(Some(s.as_array().map_or(0, |a| a.iter().filter(|x| x["is_processing"] == json!(true)).count()) as f64));
            }
            if last.model.is_none() {
                last.model = self.get(&format!("{url}/v1/models")).and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["data"][0]["id"].as_str().map(|s| s.rsplit('/').next().unwrap_or(s).to_string()));
            }
            e.model = last.model.clone().unwrap_or_default();
            (last.out, last.prompt, last.at) = (wrote, read, Some(now));
            self.last.insert(url, last);
            out.push(e);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counters() {
        let t = "# HELP x\nvllm:prompt_tokens_total{m=\"a\"} 10\nvllm:prompt_tokens_total{m=\"b c\"} 5.5\nvllm:prompt_tokens_total_x 9\n";
        assert_eq!(prom(t, "vllm:prompt_tokens_total"), Some(15.5));
        assert_eq!(prom(t, "nothing"), None);
    }
    #[test]
    fn both_slot_shapes() {
        let v = json!([{"id":0,"id_task":7,"next_token":[{"n_decoded":12}]},{"id":1,"id_task":8,"next_token":{"n_decoded":3}},{"id":2}]);
        assert_eq!(slot_counts(&v), vec![(0, 7, 12.0), (1, 8, 3.0)]);
    }
    #[test]
    fn device_nodes() {
        assert_eq!(node_index("/dev/nvidia1"), Some(1));
        assert_eq!(node_index("/dev/nvidia-rs-rmapi-gpu0"), Some(0));
        assert_eq!(node_index("/dev/nvidiactl"), None);
        assert_eq!(node_index("/dev/nvidia-uvm"), None);
    }
    #[test]
    fn ports() {
        let a = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert_eq!(port_arg(&a("x --port 8001")), Some(8001));
        assert_eq!(port_arg(&a("x --port=8002")), Some(8002));
        assert_eq!(port_arg(&a("x --port")), None);
    }
}
