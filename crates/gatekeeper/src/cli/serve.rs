//! `gatekeeper serve`.

use std::{
    io::{self, Write},
    path::PathBuf,
};

use anyhow::Context as _;

use crate::{config::Config, server};

/// Run the server until Ctrl-C or, on Unix, SIGTERM.
#[derive(clap::Args)]
pub(super) struct Args {
    #[arg(long, default_value = "gatekeeper.toml")]
    config: PathBuf,
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let config = Config::load(&self.config)?;
        raise_open_files();
        let running = server::start(config).await?;
        writeln!(out, "Listening on {}", running.address())
            .and_then(|()| out.flush())
            .context("printing the address")?;
        stop_requested().await.context("waiting for a signal")?;
        tracing::info!("shutting down");
        running.shutdown().await
    }
}

/// Raises the limit of open files as far as the system lets it: each tenant has up to five open and
/// each connection one more, and the usual limit is 1,024.
#[cfg(unix)]
fn raise_open_files() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

    let limit = getrlimit(Resource::Nofile);
    if limit.current == limit.maximum {
        return;
    }
    // macOS has no maximum but refuses "unlimited"; this is what it accepts everywhere.
    let current = limit.maximum.or_else(|| limit.current.max(Some(10_240)));
    let maximum = limit.maximum;
    if let Err(error) = setrlimit(Resource::Nofile, Rlimit { current, maximum }) {
        let limit = limit.current;
        tracing::warn!(%error, limit, "the limit of open files cannot be raised");
    }
}

#[cfg(not(unix))]
const fn raise_open_files() {}

#[cfg(unix)]
pub(super) async fn stop_requested() -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
pub(super) async fn stop_requested() -> io::Result<()> {
    tokio::signal::ctrl_c().await
}
