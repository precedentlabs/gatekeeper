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
        let running = server::start(Config::load(&self.config)?).await?;
        writeln!(out, "Listening on {}", running.address())
            .and_then(|()| out.flush())
            .context("printing the address")?;
        stop_requested().await.context("waiting for a signal")?;
        tracing::info!("shutting down");
        running.shutdown().await
    }
}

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
