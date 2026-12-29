//! The command line. Commands write their result to `out`; diagnostics go to the log.

mod audit;
mod connect;
mod init;
mod invite;
mod join;
mod serve;

use std::io::Write;

use clap::{Parser, Subcommand};

/// LLM gateway reached only through a post-quantum SSH tunnel.
#[derive(Parser)]
#[command(version)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Init(init::Args),
    Serve(serve::Args),
    Join(join::Args),
    Connect(connect::Args),
    Invite(invite::Args),
    Audit(audit::Args),
}

impl Cli {
    pub async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        match self.command {
            Command::Init(args) => args.run(out).await,
            Command::Serve(args) => args.run(out).await,
            Command::Join(args) => args.run(out).await,
            Command::Connect(args) => args.run(out).await,
            Command::Invite(args) => args.run(out).await,
            Command::Audit(args) => args.run(out).await,
        }
    }
}
