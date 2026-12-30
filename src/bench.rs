//! `bench`: one real request to an engine, timed, with the power of its cards measured meanwhile.
use crate::sample::Sampler;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    sync::{atomic::{AtomicBool, Ordering}, Arc},
    time::{Duration, Instant},
};

#[derive(Serialize)]
pub struct Report {
    pub model: String,
    pub prompt_tokens: Option<f64>,
    pub prompt_tok_s: Option<f64>,
    pub tokens: f64,
    /// engine: its own clock, writing only. wall: whole request, reading the prompt included.
    pub timed_by: &'static str,
    pub tok_s: f64,
    pub avg_power_w: Option<f64>,
    pub tok_per_joule: Option<f64>,
    pub max_temp_c: Option<f64>,
    pub seconds: f64,
}

/// (prompt tokens, prompt tok/s, tokens, tok/s, timed by)
pub fn figures(v: &Value, wall: f64) -> Option<(Option<f64>, Option<f64>, f64, f64, &'static str)> {
    let t = &v["timings"];
    if let (Some(n), Some(s)) = (t["predicted_n"].as_f64(), t["predicted_per_second"].as_f64()) {
        return Some((t["prompt_n"].as_f64(), t["prompt_per_second"].as_f64(), n, s, "engine"));
    }
    let n = v["usage"]["completion_tokens"].as_f64()?;
    Some((v["usage"]["prompt_tokens"].as_f64(), None, n, n / wall, "wall"))
}

pub fn run(url: &str, model: Option<String>, tokens: u32, prompt_words: usize, bdfs: Vec<String>, key: Option<String>) -> Result<Report> {
    let base = url.trim_end_matches('/').trim_end_matches("/v1").to_string();
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(600)).build();
    let auth = |r: ureq::Request| match &key {
        Some(k) => r.set("Authorization", &format!("Bearer {k}")),
        None => r,
    };
    let model = match model {
        Some(m) => m,
        None => {
            let t = auth(agent.get(&format!("{base}/v1/models"))).call().context("asking for the model name")?.into_string()?;
            serde_json::from_str::<Value>(&t)?["data"][0]["id"].as_str().context("no model is loaded")?.to_string()
        }
    };
    // numbered lines, and a time stamp first, so that no cache has the prompt already
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let filler: String = (0..prompt_words / 5).map(|i| format!("Line {i} says number {}. ", i * 7919 % 1000)).collect();
    let body = json!({"model": model, "max_tokens": tokens, "temperature": 0, "stream": false,
        "messages": [{"role": "user", "content": format!("[{stamp}] {filler}\nWrite a long story about a lighthouse keeper.")}]});

    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let meter = std::thread::spawn(move || {
        if bdfs.is_empty() {
            return (vec![], 0.0); // reading the cards opens them, and this program would keep its own `best` from switching
        }
        let s = Sampler::new(vec![], None);
        let (mut w, mut t) = (vec![], 0f64);
        while !s2.load(Ordering::Relaxed) {
            let c: Vec<_> = s.cards().into_iter().filter(|c| bdfs.contains(&c.bdf)).collect();
            if !c.is_empty() {
                w.extend(c.iter().map(|c| c.power_w).sum::<Option<f64>>());
                t = c.iter().filter_map(|c| c.temp_c).fold(t, f64::max);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        (w, t)
    });
    let t0 = Instant::now();
    let r = auth(agent.post(&format!("{base}/v1/chat/completions")).set("Content-Type", "application/json")).send_string(&body.to_string());
    let seconds = t0.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    let (w, temp) = meter.join().unwrap_or_default();
    let v: Value = match r {
        Ok(r) => serde_json::from_str(&r.into_string()?)?,
        Err(ureq::Error::Status(c, r)) => bail!("the engine answered {c}: {}", r.into_string().unwrap_or_default().chars().take(300).collect::<String>()),
        Err(e) => bail!("{e}"),
    };
    let (prompt_tokens, prompt_tok_s, n, tok_s, timed_by) = figures(&v, seconds).context("the answer has no token count")?;
    if n < 1.0 {
        bail!("the engine wrote no tokens");
    }
    let avg = (!w.is_empty()).then(|| w.iter().sum::<f64>() / w.len() as f64);
    let model = model.rsplit('/').next().unwrap_or(&model).to_string();
    Ok(Report { model, prompt_tokens, prompt_tok_s, tokens: n, timed_by, tok_s, avg_power_w: avg, tok_per_joule: avg.map(|w| n / (w * seconds)), max_temp_c: (temp > 0.0).then_some(temp), seconds })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn engine_clock_first_then_wall() {
        let v = json!({"timings":{"predicted_n":100,"predicted_per_second":50.0,"prompt_n":10,"prompt_per_second":200.0},"usage":{"completion_tokens":100}});
        assert_eq!(figures(&v, 4.0).unwrap(), (Some(10.0), Some(200.0), 100.0, 50.0, "engine"));
        assert_eq!(figures(&json!({"usage":{"completion_tokens":100,"prompt_tokens":7}}), 4.0).unwrap(), (Some(7.0), None, 100.0, 25.0, "wall"));
        assert!(figures(&json!({}), 1.0).is_none());
    }
}
