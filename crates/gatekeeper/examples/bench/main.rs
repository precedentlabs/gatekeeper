//! Measures the whole path of a request, with release builds: a program, its tunnel, the server and
//! a made-up model server, each of them on this computer but in a process of its own.
//!
//! ```text
//! cargo build --release -p gatekeeper --example bench --features bench
//! target/release/examples/bench run
//! target/release/examples/bench compare ../base/target/release/examples/bench
//! ```
//!
//! The other build comes from a second worktree, which needs a built web UI too: `git worktree add
//! ../base main`, then copy `ui/web/dist` there and build as above. For a commit before this bench,
//! copy this folder, the feature in `Cargo.toml` and its use in `src/state.rs` as well.
//!
//! `run` prints one row for each scenario. `compare` runs the same with the build of another commit
//! in turns, and prints how this one differs: the other build is the base. Both take `--rounds N`
//! and the names of scenarios, or parts of them. Keep the computer otherwise idle. Where the system
//! puts the threads moves the times of single requests by a fifth: repeat a difference below that
//! with more rounds before you believe it. Linux is steadier than Windows, where a busy HTTP/2
//! connection on the same computer sometimes stalls for 15 ms.
//!
//! The scenarios with `h2` in their name reach the model server over HTTP/2, for which both builds
//! need the feature `bench`, and those with `far` over a line with a round trip of 100 ms.

pub mod compare;
pub mod load;
pub mod server;
pub mod upstream;

use std::{env, path::Path};

use anyhow::Context as _;

/// What a request asks for, which is also the name of the model that gives it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// A short JSON answer.
    Short,
    /// A ~16 KiB JSON answer with bare `error` in prose and top-level `"error": null` (triggering
    /// `Format::Held` + `upstream_error::retell`; `15535ba` uses `Format::Json` on chat
    /// completions).
    ProseError,
    /// 20 events at once.
    Events,
    /// 1,000 events at once.
    Stream,
    /// A JSON answer of 10 MB.
    Large,
}

#[derive(Clone, Copy)]
pub enum Content {
    Text,
    /// A picture in a `data:` URL.
    Image,
    /// A picture as plain base64 under `"data"`.
    PlainImage,
}

pub struct Scenario {
    name: &'static str,
    /// Defaults to `answer.model()` when `None`.
    model: Option<&'static str>,
    answer: Answer,
    content: Content,
    /// Of the message, in bytes.
    size: usize,
    chunked: bool,
    requests: u32,
    /// Requests at once, over as many tunnels as there are users, or one if this is 1.
    parallel: usize,
}

/// Short ones, so that a comparison takes about a minute. A user may send 512 MiB at once and then
/// 64 MiB per second: the large ones stay below that.
const NEAR: [Scenario; 12] = [
    scenario("chat-1k", Answer::Events, 1_000, 1_500, 1),
    scenario("chat-100k", Answer::Events, 100_000, 400, 1),
    Scenario {
        content: Content::Image,
        ..scenario("image-1m", Answer::Short, 1_100_000, 60, 1)
    },
    Scenario {
        content: Content::PlainImage,
        ..scenario("image-plain-1m", Answer::Short, 1_100_000, 60, 1)
    },
    Scenario {
        model: Some("rewrite"),
        ..scenario("rewrite-1m", Answer::Short, 1_100_000, 60, 1)
    },
    Scenario {
        chunked: true,
        ..scenario("chunked-1m", Answer::Short, 1_100_000, 60, 1)
    },
    scenario("global-error-text", Answer::ProseError, 1_000, 400, 1),
    scenario("chat-1k-par128", Answer::Events, 1_000, 10_000, 128),
    scenario("streams-par64", Answer::Stream, 1_000, 400, 64),
    scenario("upload-1m-par32", Answer::Short, 1_100_000, 200, 32),
    scenario("upload-20m", Answer::Short, 20 << 20, 6, 1),
    scenario("answer-10m", Answer::Large, 1_000, 12, 1),
];

/// One after the other, so that the round trips show, and in one round: they hardly vary.
const FAR: [Scenario; 3] = [
    scenario("chat-100k", Answer::Events, 100_000, 4, 1),
    scenario("upload-5m", Answer::Short, 5_000_000, 3, 1),
    scenario("answer-10m", Answer::Large, 1_000, 2, 1),
];

fn scenarios(set: &str) -> &'static [Scenario] {
    if set == "far" { &FAR } else { &NEAR }
}

impl Scenario {
    const fn model(&self) -> &'static str {
        match self.model {
            Some(model) => model,
            None => self.answer.model(),
        }
    }

    /// Requests that open the connections of all programs first and are not timed.
    fn warm_up(&self) -> u32 {
        let programs = u32::try_from(self.parallel).unwrap_or(u32::MAX);
        programs.max(self.requests / 10)
    }
}

impl Answer {
    const ALL: [Self; 5] = [
        Self::Short,
        Self::ProseError,
        Self::Events,
        Self::Stream,
        Self::Large,
    ];

    const fn model(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::ProseError => "prose-error",
            Self::Events => "events",
            Self::Stream => "stream",
            Self::Large => "large",
        }
    }

    const fn is_stream(self) -> bool {
        matches!(self, Self::Events | Self::Stream)
    }
}

const fn scenario(
    name: &'static str,
    answer: Answer,
    size: usize,
    requests: u32,
    parallel: usize,
) -> Scenario {
    Scenario {
        name,
        model: None,
        answer,
        content: Content::Text,
        size,
        chunked: false,
        requests,
        parallel,
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["run", ref rest @ ..] => compare::run(None, rest).await,
        ["compare", base, ref rest @ ..] => compare::run(Some(Path::new(base)), rest).await,
        // The processes that the two above start.
        ["model-server"] => upstream::serve().await,
        ["server", dir, model_server] => server::serve(Path::new(dir), model_server).await,
        ["load", dir, set, name] => {
            let scenario = scenarios(set).iter().find(|known| known.name == name);
            load::run(Path::new(dir), scenario.context("no such scenario")?).await
        }
        _ => anyhow::bail!("use `run` or `compare OTHER_BUILD`, then `--rounds N` and names"),
    }
}
