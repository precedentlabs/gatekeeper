//! Programs that send the requests of a scenario through their tunnels.

use std::{
    convert::Infallible,
    fs,
    io::{self, Write as _},
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Context as _;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::{StreamExt as _, future::try_join_all, stream};
use gk_client::tunnel::{Tunnel, TunnelState};
use rand::{Rng as _, RngExt as _, SeedableRng as _, rngs::StdRng, seq::IndexedRandom as _};
use reqwest::{StatusCode, header::CONTENT_TYPE};
use russh::keys::PrivateKey;
use serde_json::json;
use tokio::time::timeout;

use crate::{Content, Scenario};

pub const USERS: usize = 4;

const WORDS: [&str; 48] = [
    "the", "function", "returns", "value", "error", "when", "input", "list", "empty", "user",
    "model", "request", "server", "token", "stream", "buffer", "parse", "index", "while",
    "reading", "file", "path", "result", "option", "string", "loop", "thread", "memory", "timeout",
    "policy", "limit", "budget", "group", "answer", "question", "explain", "compile", "borrow",
    "trait", "match", "pattern", "closure", "vector", "slice", "future", "runtime", "channel",
    "select",
];

/// Text that compresses about as well as what people write.
pub fn words(rng: &mut StdRng, size: usize) -> String {
    let mut text = String::with_capacity(size + 16);
    while text.len() < size {
        text.push_str(WORDS.choose(rng).unwrap_or(&""));
        if rng.random_ratio(1, 9) {
            text.push_str(&rng.random_range(0..100_000).to_string());
        }
        text.push(' ');
    }
    text.truncate(size);
    text
}

/// Prints the median and the 99th percentile of the time to the first byte, the same of the whole
/// time, all in milliseconds, and the requests per second.
pub async fn run(dir: &Path, scenario: &Scenario) -> anyhow::Result<()> {
    let users = if scenario.parallel == 1 { 1 } else { USERS };
    let tunnels = try_join_all((0..users).map(|user| connect(dir, user))).await?;
    let client = reqwest::Client::builder().no_proxy();
    let load = Load {
        client: client.pool_max_idle_per_host(scenario.parallel).build()?,
        body: body(scenario),
        chunked: scenario.chunked,
        warm_up: scenario.warm_up(),
        requests: scenario.requests,
        next: AtomicU32::new(0),
        start: OnceLock::new(),
    };
    let urls = tunnels.iter().map(|tunnel| {
        let address = tunnel.local_addr().context("the tunnel has no address")?;
        Ok(format!("http://{address}/v1/chat/completions"))
    });
    let urls = urls.collect::<anyhow::Result<Vec<_>>>()?;
    let load = Arc::new(load);
    let programs = (0..scenario.parallel).map(|index| {
        let (load, url) = (Arc::clone(&load), urls[index % users].clone());
        tokio::spawn(async move { load.send(&url).await })
    });
    let mut times = Vec::new();
    for program in try_join_all(programs).await? {
        times.extend(program?);
    }
    let elapsed = load.start.get().context("nothing was sent")?.elapsed();

    let (mut first, mut whole): (Vec<_>, Vec<_>) = times.into_iter().unzip();
    let per_second = f64::from(scenario.requests) / elapsed.as_secs_f64();
    let [first_half, first_99] = percentiles(&mut first);
    let [half, last_99] = percentiles(&mut whole);
    writeln!(
        io::stdout(),
        "{first_half} {first_99} {half} {last_99} {per_second}"
    )?;
    for tunnel in tunnels {
        tunnel.stop().await;
    }
    Ok(())
}

fn percentiles(times: &mut [Duration]) -> [f64; 2] {
    times.sort_unstable();
    [50, 99].map(|percent| times[(times.len() * percent).div_ceil(100) - 1].as_secs_f64() * 1e3)
}

fn body(scenario: &Scenario) -> Bytes {
    let mut rng = StdRng::seed_from_u64(11);
    let mut base64_image = || {
        let mut image = vec![0; scenario.size / 4 * 3];
        rng.fill_bytes(&mut image);
        STANDARD.encode(image)
    };
    let content = match scenario.content {
        Content::Text => json!(words(&mut rng, scenario.size)),
        Content::Image => {
            let url = format!("data:image/png;base64,{}", base64_image());
            json!([{ "type": "image_url", "image_url": { "url": url } }])
        }
        Content::PlainImage => {
            let data = base64_image();
            json!([{
                "type": "image",
                "source": { "type": "base64", "media_type": "image/png", "data": data }
            }])
        }
    };
    let (model, stream) = (scenario.model(), scenario.answer.is_stream());
    let messages = json!([{ "role": "user", "content": content }]);
    // By hand, because the model server looks for the model at the start.
    format!(r#"{{"model":"{model}","stream":{stream},"messages":{messages}}}"#).into()
}

#[expect(
    clippy::disallowed_methods,
    reason = "nothing else runs while a file is read"
)]
async fn connect(dir: &Path, user: usize) -> anyhow::Result<Tunnel> {
    let profile = fs::read(dir.join(format!("profile{user}")))?;
    let key = PrivateKey::from_openssh(fs::read(dir.join(format!("key{user}")))?)?;
    let tunnel = Tunnel::start(serde_json::from_slice(&profile)?, Arc::new(key));
    let mut state = tunnel.state();
    let is_up = state.wait_for(|state| matches!(state, TunnelState::Connected));
    let is_up = timeout(Duration::from_secs(10), is_up).await;
    drop(is_up.context("the tunnel does not connect")??);
    Ok(tunnel)
}

/// What the programs share.
struct Load {
    client: reqwest::Client,
    body: Bytes,
    chunked: bool,
    warm_up: u32,
    requests: u32,
    next: AtomicU32,
    start: OnceLock<Instant>,
}

impl Load {
    /// One request after the other until all are sent. Returns the time to the first byte and the
    /// whole time of each.
    async fn send(&self, url: &str) -> anyhow::Result<Vec<(Duration, Duration)>> {
        let mut times = Vec::new();
        loop {
            let index = self.next.fetch_add(1, Ordering::Relaxed);
            if index >= self.warm_up + self.requests {
                return Ok(times);
            }
            if index >= self.warm_up {
                self.start.get_or_init(Instant::now);
            }
            let start = Instant::now();
            let request = self
                .client
                .post(url)
                .body(request_body(&self.body, self.chunked));
            let request = request.header(CONTENT_TYPE, "application/json");
            let response = request.send().await?;
            let status = response.status();
            if status != StatusCode::OK {
                anyhow::bail!("{status}: {}", response.text().await?);
            }
            let mut pieces = response.bytes_stream();
            let mut first = None;
            while let Some(piece) = pieces.next().await {
                piece?;
                first.get_or_insert_with(|| start.elapsed());
            }
            if index >= self.warm_up {
                times.push((first.context("an empty answer")?, start.elapsed()));
            }
        }
    }
}

fn request_body(body: &Bytes, chunked: bool) -> reqwest::Body {
    const CHUNK_SIZE: usize = 64 << 10;
    let body = body.clone();
    if !chunked {
        return body.into();
    }
    let chunks = (0..body.len()).step_by(CHUNK_SIZE).map(move |start| {
        let end = (start + CHUNK_SIZE).min(body.len());
        Ok::<_, Infallible>(body.slice(start..end))
    });
    reqwest::Body::wrap_stream(stream::iter(chunks))
}
