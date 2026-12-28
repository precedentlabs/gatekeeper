//! `gatekeeper invite`.

use std::{io::Write, path::PathBuf};

use anyhow::Context as _;
use gk_proto::crypto;
use jiff::Timestamp;

use crate::{
    audit::Actor,
    config::Config,
    server,
    store::{
        invites::{self, Created, NewInvite},
        users,
    },
};

/// Create an invite on the server host, also while the server runs.
#[derive(clap::Args)]
pub(super) struct Args {
    /// The user to invite.
    username: String,
    /// Register an admin key.
    #[arg(long)]
    admin: bool,
    #[arg(long, default_value = "gatekeeper.toml")]
    config: PathBuf,
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let config = Config::load(&self.config)?;
        let host_fingerprint = crypto::fingerprint(server::host_key(&config)?.public_key());
        let db = server::database(&config)?;
        let created = db.write(move |transaction| {
            let user = users::by_username(transaction, &self.username)
                .with_context(|| format!("looking up the user {:?}", self.username))?;
            let new = NewInvite {
                user_id: user.id,
                is_admin: self.admin,
                config: &config,
                host_fingerprint,
            };
            anyhow::Ok(invites::create(
                transaction,
                Timestamp::now(),
                Actor::default(),
                &new,
            )?)
        });
        print(out, &created.await?)
    }
}

/// The invite is on a line of its own.
pub(super) fn print(out: &mut impl Write, created: &Created) -> anyhow::Result<()> {
    let Created { invite, expires_at } = created;
    let kind = if invite.is_admin { "Admin" } else { "Everyday" };
    writeln!(
        out,
        "{kind} invite for {}, valid once until {expires_at:.0}:\n{}\n",
        invite.username,
        invite.encode()
    )
    .context("printing the invite")
}
