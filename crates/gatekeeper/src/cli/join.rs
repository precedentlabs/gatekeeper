//! `gatekeeper join`.

use std::{
    io::{self, IsTerminal as _, Write},
    net::Ipv4Addr,
    path::PathBuf,
};

use anyhow::Context as _;
use gethostname::gethostname;
use gk_client::{
    join::{NewProfile, join},
    profile::{Profiles, default_dir},
};
use gk_proto::{
    invite::{Invite, InviteFor},
    login,
};
use tokio::task::spawn_blocking;

/// Redeem an invite: create a key, register it with the server and save the connection.
///
/// Asks for a passphrase that protects the key; an admin key needs one. Without a terminal it is
/// one line of standard input.
#[derive(clap::Args)]
pub(super) struct Args {
    /// The invite from the server's admin; it starts with gk2_.
    // Neither parsed nor counted by clap, which would print a damaged or wrapped one, and it
    // contains the code.
    #[arg(required = true)]
    invite: Vec<String>,
    /// A name for the connection. By default the server's host, with `-admin` for an admin key.
    #[arg(long)]
    profile: Option<String>,
    /// The folder of the saved connections. By default `gatekeeper` in your configuration folder.
    #[arg(long)]
    dir: Option<PathBuf>,
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let invite = Invite::decode(&self.invite.concat())?;
        let InviteFor::Person { username, is_admin } = &invite.kind;
        let is_admin = *is_admin;
        let name = self.profile.unwrap_or_else(|| {
            let suffix = if is_admin { "-admin" } else { "" };
            format!("{}{suffix}", invite.host)
        });
        let is_dir_given = self.dir.is_some();
        let dir = folder(self.dir)?;
        // Before the invite is used up.
        let mut profiles = Profiles::open(&dir)?;
        anyhow::ensure!(
            profiles.list().iter().all(|profile| profile.name != name),
            "there is a connection {name:?} already, choose another name with --profile"
        );

        let passphrase = new_passphrase(is_admin).await?;
        let computer = gethostname();
        let new = NewProfile {
            dir: &dir,
            name: &name,
            key_name: &computer.to_string_lossy(),
            bind_addr: Ipv4Addr::LOCALHOST.into(),
            bind_port: profiles.free_port(is_admin),
        };
        let profile = Box::pin(join(&invite, new, Some(&passphrase))).await?;
        profiles.save(profile).context(
            "the invite is used up and the key is registered, but the connection could not be \
             saved; ask for a new invite",
        )?;
        let dir_argument = if is_dir_given {
            format!(" --dir \"{}\"", dir.display())
        } else {
            String::new()
        };
        writeln!(
            out,
            "Joined as {}. Connect with: gatekeeper connect --profile {name:?}{dir_argument}",
            login::format(&invite.tenant, username)
        )
        .context("printing the connection")
    }
}

/// The folder given on the command line or the default one, as an absolute path: a saved
/// connection names its key by it.
pub(super) fn folder(dir: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let dir = dir
        .or_else(default_dir)
        .context("you have no home folder, choose a folder with --dir")?;
    let absolute =
        std::path::absolute(&dir).with_context(|| format!("the folder {}", dir.display()))?;
    // Without a last separator: `\"` at the end of a printed command would not close the quote.
    Ok(absolute.components().collect())
}

async fn new_passphrase(is_admin: bool) -> anyhow::Result<String> {
    let passphrase = ask_passphrase(if is_admin {
        "New passphrase for the key: "
    } else {
        "New passphrase for the key, or nothing for none: "
    })
    .await?;
    if io::stdin().is_terminal() && !passphrase.is_empty() {
        let repeated = ask_passphrase("The same passphrase again: ").await?;
        anyhow::ensure!(passphrase == repeated, "the passphrases differ");
    }
    Ok(passphrase)
}

/// Asks on the terminal. Without one it reads a line from standard input, and does not ask.
pub(super) async fn ask_passphrase(prompt: &'static str) -> anyhow::Result<String> {
    spawn_blocking(move || {
        if io::stdin().is_terminal() {
            return rpassword::prompt_password(prompt);
        }
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        line.truncate(line.trim_end_matches(['\r', '\n']).len());
        Ok(line)
    })
    .await?
    .context("reading the passphrase")
}
