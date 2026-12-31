//! Engines: finds the programs that serve models, and counts their tokens.
//!
//! llama.cpp adds to its `/metrics` counters only when a request ends, so a long answer would read as
//! 0 tok/s and then as a spike. Its `/slots` list counts while it writes, so that one is asked first.
//!
//! Lemonade starts engines and passes requests on to them. It is asked which models it has loaded and at which
//! address each engine is, so an engine's row can carry the name that people ask Lemonade for.
use crate::cards::norm_bdf;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

/// A model that a Lemonade server has loaded, as it tells itself.
#[derive(Serialize, Clone, Default, Debug, PartialEq)]
pub struct Lemonade {
    /// address of the Lemonade server
    pub url: String,
    /// the name to ask Lemonade for
    pub model: String,
    /// how Lemonade runs it: llamacpp, flm, ...
    pub recipe: String,
    /// llm, embedding, ...
    pub kind: String,
    /// cpu, gpu, npu
    pub device: String,
    pub busy: Option<bool>,
    #[serde(skip)]
    pub backend: String,
}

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
    /// set when a Lemonade server runs this engine
    pub lemonade: Option<Lemonade>,
}

impl Engine {
    /// The name people use: Lemonade's when it serves the model, else the engine's own.
    pub fn name(&self) -> &str {
        self.lemonade.as_ref().map_or(&self.model, |l| &l.model)
    }
    pub fn label(&self) -> String {
        if self.lemonade.is_some() { format!("{} via Lemonade", self.kind) } else { self.kind.clone() }
    }
    /// Requests in work; Lemonade tells only whether there are any.
    pub fn busy(&self) -> String {
        match (self.running, self.lemonade.as_ref().and_then(|l| l.busy)) {
            (Some(n), _) => format!("{n:.0}"),
            (None, Some(b)) => if b { "yes" } else { "no" }.into(),
            _ => "-".into(),
        }
    }
}

/// A program found on this machine.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Found {
    pid: u32,
    url: String,
    cards: Vec<String>,
    lemonade: bool,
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
    found: Vec<Found>,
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

/// Where to reach a program that listens on this address of /proc/net/tcp or tcp6, such as "0100007F:1F41".
fn listen_addr(hex: &str) -> Option<String> {
    let (a, port) = hex.rsplit_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    // the kernel prints each group of four bytes as a number in the machine's own order
    let b: Vec<u8> = (0..a.len() / 8).filter_map(|i| u32::from_str_radix(a.get(i * 8..i * 8 + 8)?, 16).ok()).flat_map(u32::to_ne_bytes).collect();
    let ip: IpAddr = match b.len() {
        4 => <[u8; 4]>::try_from(b).ok()?.into(),
        16 => IpAddr::from(<[u8; 16]>::try_from(b).ok()?).to_canonical(),
        _ => return None,
    };
    Some(if ip.is_unspecified() { format!("127.0.0.1:{port}") } else { SocketAddr::new(ip, port).to_string() })
}

/// Inode -> address of everything that listens on TCP.
fn listeners() -> HashMap<u64, String> {
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|p| fs::read_to_string(p).ok())
        .flat_map(|t| {
            t.lines()
                .skip(1)
                .filter_map(|l| {
                    let f: Vec<&str> = l.split_whitespace().collect();
                    (f.get(3) == Some(&"0A")).then_some(())?;
                    Some((f.get(9)?.parse().ok()?, listen_addr(f[1])?))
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

/// Value of `--name VALUE` or `--name=VALUE`.
fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().enumerate().find_map(|(i, a)| match a.strip_prefix(name)? {
        "" => args.get(i + 1).cloned(),
        r => r.strip_prefix('=').map(str::to_string),
    })
}

/// Address from the command line, for a program whose sockets this user may not see.
fn addr_arg(args: &[String], port: Option<u16>) -> Option<String> {
    let port = arg(args, "--port").and_then(|p| p.parse().ok()).or(port)?;
    let host = arg(args, "--host").filter(|h| !["0.0.0.0", "::", "localhost", "*", ""].contains(&h.as_str())).unwrap_or("127.0.0.1".into());
    Some(if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") })
}

fn is_lemonade(args: &[String]) -> bool {
    args.first().and_then(|a| a.rsplit('/').next()).is_some_and(|n| ["lemond", "lemonade-server", "lemonade-router"].contains(&n))
}

/// AMD card and its memory in KiB that an open file of /dev/dri uses, from the file's fdinfo.
fn amd_use(fdinfo: &str) -> Option<(String, u64)> {
    let get = |k: &str| fdinfo.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(':').map(str::trim));
    if get("drm-driver")? != "amdgpu" {
        return None;
    }
    let kib = ["drm-memory-vram", "drm-total-vram"].iter().filter_map(|k| get(k)?.split(' ').next()?.parse().ok()).max();
    Some((norm_bdf(get("drm-pdev")?), kib.unwrap_or(0)))
}

/// ROCm opens every AMD card, also those it leaves alone. When some hold more than 64 MiB, only those count.
fn amd_cards(uses: &[(String, u64)]) -> Vec<String> {
    let big = uses.iter().any(|u| u.1 > 65536);
    uses.iter().filter(|u| !big || u.1 > 65536).map(|u| u.0.clone()).collect()
}

/// Address of a server without the parts that vary: "http://localhost:8001/v1/" -> "http://127.0.0.1:8001".
pub fn base(url: &str) -> String {
    url.trim_end_matches('/').trim_end_matches("/v1").trim_end_matches("/api").replace("//localhost", "//127.0.0.1")
}

/// One address for each port: a program that listens on 127.0.0.1, ::1 and the network is still one engine.
fn one_per_port(addrs: impl IntoIterator<Item = String>) -> Vec<String> {
    let port = |a: &str| a.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()).unwrap_or(0);
    let mut v: Vec<String> = addrs.into_iter().collect();
    v.sort_by_key(|a| (port(a), !a.starts_with("127."), a.starts_with('['), a.clone()));
    v.dedup_by_key(|a| port(a));
    v
}

/// Lemonade can have more ports open, also tunnels to other Lemonade servers. Its own is the one it was told, or 13305.
fn lemonade_addr(addrs: Vec<String>, args: &[String]) -> Option<String> {
    let port = arg(args, "--port").unwrap_or("13305".into());
    let own = addrs.iter().find(|a| a.rsplit(':').next() == Some(&port)).cloned();
    own.or_else(|| addrs.into_iter().next())
}

/// The models in Lemonade's answer to /api/v1/health; None when this is not Lemonade.
/// Cloud models are left out: no card and no engine of ours runs them.
fn lemonade_models(url: &str, v: &Value) -> Option<Vec<Lemonade>> {
    let s = |m: &Value, k: &str| m[k].as_str().unwrap_or("").to_string();
    Some(v["all_models_loaded"].as_array()?.iter().filter(|m| m["recipe"] != "cloud" && m["device"] != "cloud").map(|m| Lemonade { url: url.into(), model: s(m, "model_name"), recipe: s(m, "recipe"), kind: s(m, "type"), device: s(m, "device"), busy: m["is_busy"].as_bool(), backend: base(&s(m, "backend_url")) }).collect())
}

/// Puts Lemonade's names on the engines it runs. A model whose engine is not in the list gets a row of its own.
/// The engine addresses Lemonade gives hold only on its own machine, so for another machine (`local` false) none is matched.
fn attach(out: &mut Vec<Engine>, models: Vec<Lemonade>, local: bool) {
    for m in models {
        match out.iter_mut().find(|e| local && e.lemonade.is_none() && !m.backend.is_empty() && e.url == m.backend) {
            Some(e) => e.lemonade = Some(m),
            None => out.push(Engine { url: m.url.clone(), kind: m.recipe.clone(), lemonade: Some(m), ..Default::default() }),
        }
    }
}

/// Programs that hold a card (or are a known server by name) and listen on a port.
fn discover(card_of: &dyn Fn(usize, bool) -> Option<String>) -> Vec<Found> {
    let ports = listeners();
    let mut out = vec![];
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let args: Vec<String> = fs::read(e.path().join("cmdline")).map(|b| String::from_utf8_lossy(&b).split('\0').map(str::to_string).collect()).unwrap_or_default();
        let lemonade = is_lemonade(&args);
        let known = lemonade || args.iter().take(4).any(|a| ["llama-server", "vllm", "sglang", "text-generation", "lemonade-burn-server", "koboldcpp"].iter().any(|k| a.contains(k)));
        let (mut cards, mut lis, mut amd) = (HashSet::new(), vec![], vec![]);
        for fd in fs::read_dir(e.path().join("fd")).into_iter().flatten().flatten() {
            let Ok(t) = fs::read_link(fd.path()) else { continue };
            let t = t.to_string_lossy();
            if let Some(i) = node_index(&t) {
                cards.extend(card_of(i, t.contains("-rs-")));
            } else if t.starts_with("/dev/dri/") {
                amd.extend(fs::read_to_string(e.path().join("fdinfo").join(fd.file_name())).ok().and_then(|t| amd_use(&t)));
            } else if let Some(p) = t.strip_prefix("socket:[").and_then(|r| r.trim_end_matches(']').parse().ok()).and_then(|i: u64| ports.get(&i)) {
                lis.push(p.clone());
            }
        }
        if lis.is_empty() && known {
            lis.extend(addr_arg(&args, lemonade.then_some(13305)));
        }
        lis = one_per_port(lis);
        if lemonade {
            lis = lemonade_addr(lis, &args).into_iter().collect();
        }
        cards.extend(amd_cards(&amd));
        if known || !cards.is_empty() {
            let mut c: Vec<String> = cards.into_iter().collect();
            c.sort();
            out.extend(lis.into_iter().map(|a| Found { pid, url: format!("http://{a}"), cards: c.clone(), lemonade }));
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

    fn lemonade(&self, url: &str) -> Option<Vec<Lemonade>> {
        lemonade_models(url, &serde_json::from_str(&self.get(&format!("{url}/api/v1/health"))?).ok()?)
    }

    pub fn sample(&mut self, card_of: &dyn Fn(usize, bool) -> Option<String>) -> Vec<Engine> {
        if self.found_at.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
            self.found = discover(card_of);
            self.found_at = Some(Instant::now());
        }
        let mut todo: Vec<(String, Option<u32>, Vec<String>)> = self.found.iter().filter(|f| !f.lemonade).map(|f| (f.url.clone(), Some(f.pid), f.cards.clone())).collect();
        let mut served = vec![];
        for f in self.found.iter().filter(|f| f.lemonade) {
            let Some(models) = self.lemonade(&f.url) else { continue };
            for m in models.iter().filter(|m| m.backend.starts_with("http://")) {
                if !todo.iter().any(|t| t.0 == m.backend) {
                    todo.push((m.backend.clone(), None, vec![]));
                }
            }
            served.push((models, true));
        }
        for u in &self.extra {
            let u = base(u);
            if todo.iter().any(|t| t.0 == u) || self.found.iter().any(|f| f.url == u) {
                continue;
            }
            match self.lemonade(&u) {
                Some(models) => served.push((models, false)),
                None => todo.push((u, None, vec![])),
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
        served.into_iter().for_each(|(m, local)| attach(&mut out, m, local));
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
        let at = |s: &str| addr_arg(&a(s), None);
        assert_eq!(at("x --port 8001").as_deref(), Some("127.0.0.1:8001"));
        assert_eq!(at("x --port=8002 --host 0.0.0.0").as_deref(), Some("127.0.0.1:8002"));
        assert_eq!(at("x --host 192.0.2.7 --port 8002").as_deref(), Some("192.0.2.7:8002"));
        assert_eq!(at("x --port"), None);
        assert_eq!(addr_arg(&a("lemond"), Some(13305)).as_deref(), Some("127.0.0.1:13305"));
    }
    #[cfg(target_endian = "little")]
    #[test]
    fn listening_addresses() {
        assert_eq!(listen_addr("0100007F:1F41").as_deref(), Some("127.0.0.1:8001"));
        assert_eq!(listen_addr("00000000:1F41").as_deref(), Some("127.0.0.1:8001"));
        assert_eq!(listen_addr("070200C0:33F9").as_deref(), Some("192.0.2.7:13305"));
        assert_eq!(listen_addr("00000000000000000000000000000000:1F41").as_deref(), Some("127.0.0.1:8001"));
        assert_eq!(listen_addr("00000000000000000000000001000000:1F41").as_deref(), Some("[::1]:8001"));
        assert_eq!(listen_addr("0000000000000000FFFF0000070200C0:1F41").as_deref(), Some("192.0.2.7:8001"));
        assert_eq!(listen_addr("nonsense"), None);
    }
    #[test]
    fn amd_card_of_a_program() {
        let t = "pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t7\ndrm-pdev:\t0000:3D:00.0\ndrm-memory-vram:\t9259564 KiB\ndrm-total-vram:\t9259564 KiB\n";
        assert_eq!(amd_use(t), Some(("0000:3d:00.0".into(), 9259564)));
        assert_eq!(amd_use(&t.replace("amdgpu", "i915")), None);
        let u = |b: &str, k| (b.to_string(), k);
        assert_eq!(amd_cards(&[u("a", 9_000_000), u("b", 2048)]), ["a"]);
        assert_eq!(amd_cards(&[u("a", 0), u("b", 2048)]), ["a", "b"], "nothing loaded yet: every open card");
    }
    /// A small server that answers fixed paths, for as long as the test runs.
    fn fake(answers: Vec<(&'static str, String)>) -> String {
        let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", s.server_addr());
        std::thread::spawn(move || for r in s.incoming_requests() {
            let hit = answers.iter().find(|a| a.0 == r.url()).map(|a| a.1.clone());
            let code = if hit.is_some() { 200 } else { 404 };
            let _ = r.respond(tiny_http::Response::from_string(hit.unwrap_or_default()).with_status_code(code));
        });
        url
    }
    #[test]
    fn lemonade_names_its_engines() {
        let engine = fake(vec![("/metrics", "llamacpp:tokens_predicted_total 5\n".into()), ("/v1/models", json!({"data":[{"id":"/models/file.gguf"}]}).to_string())]);
        let health = json!({"all_models_loaded": [
            {"model_name": "Chat-Model", "backend_url": format!("{engine}/v1"), "recipe": "llamacpp", "type": "llm", "device": "gpu", "is_busy": false},
            {"model_name": "Embedder", "backend_url": "http://127.0.0.1:1/v1", "recipe": "flm", "type": "embedding", "device": "npu", "is_busy": true}]});
        let lem = fake(vec![("/api/v1/health", health.to_string())]);
        let names = |v: &[Engine]| v.iter().map(|e| (e.name().to_string(), e.label(), e.busy())).collect::<Vec<_>>();
        let row = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());

        // on this machine: the engine is read itself and gets Lemonade's name
        let mut here = Engines::new(vec![lem.clone()], None);
        here.found = vec![Found { pid: 1, url: lem.clone(), cards: vec![], lemonade: true }];
        here.found_at = Some(Instant::now());
        let v = here.sample(&|_, _| None);
        assert_eq!(names(&v), [row("Chat-Model", "llama.cpp via Lemonade", "no"), row("Embedder", "flm via Lemonade", "yes")]);
        assert_eq!((v[0].url.as_str(), v[0].model.as_str(), v[0].tokens_total), (engine.as_str(), "file.gguf", Some(5.0)));

        // on another machine: its engine addresses mean nothing here, so nothing is matched or asked
        let mut far = Engines::new(vec![format!("{lem}/api/v1")], None);
        far.found_at = Some(Instant::now());
        let v = far.sample(&|_, _| None);
        assert_eq!(names(&v), [row("Chat-Model", "llamacpp via Lemonade", "no"), row("Embedder", "flm via Lemonade", "yes")]);
        assert!(v.iter().all(|e| e.url == lem && e.tok_s.is_none() && e.cards.is_empty()));
    }
    #[test]
    fn lemonade_programs() {
        let a = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
        let lis = one_per_port(a("[::1]:13305 192.0.2.7:13305 127.0.0.1:9000 127.0.0.1:13305 192.0.2.7:9001"));
        assert_eq!(lis, ["127.0.0.1:9000", "192.0.2.7:9001", "127.0.0.1:13305"]);
        assert_eq!(lemonade_addr(lis.clone(), &a("lemond")).as_deref(), Some("127.0.0.1:13305"));
        assert_eq!(lemonade_addr(lis.clone(), &a("lemond --port 9001")).as_deref(), Some("192.0.2.7:9001"));
        assert_eq!(lemonade_addr(lis, &a("lemond --port 7")).as_deref(), Some("127.0.0.1:9000"));
        assert_eq!(lemonade_models("u", &json!({"all_models_loaded": [{"model_name": "far", "recipe": "cloud"}]})), Some(vec![]));
        assert!(is_lemonade(&a("/usr/bin/lemond --port 13305")) && !is_lemonade(&a("lemonade-burn-server --port 8001")));
        assert_eq!(lemonade_models("u", &json!({"status": "ok"})), None);
        assert_eq!(lemonade_models("u", &json!({"all_models_loaded": []})), Some(vec![]));
    }
}
