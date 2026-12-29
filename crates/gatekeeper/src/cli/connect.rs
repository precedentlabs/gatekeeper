//! `gatekeeper connect`.

use std::{io::Write, path::PathBuf, pin::pin};

use anyhow::Context as _;
use gk_client::{
    ClientError,
    keys::load_key,
    profile::{Profile, Profiles},
    tunnel::{Tunnel, TunnelState},
};

use super::{
    join::{ask_passphrase, folder},
    serve::stop_requested,
};

/// Run the tunnel of a saved connection until Ctrl-C or, on Unix, SIGTERM.
///
/// Asks for the passphrase if the key has one. Without a terminal it is one line of standard
/// input.
#[derive(clap::Args)]
pub(super) struct Args {
    /// The name of the connection. Not needed when there is only one.
    #[arg(long)]
    profile: Option<String>,
    /// The folder of the saved connections. By default `gatekeeper` in your configuration folder.
    #[arg(long)]
    dir: Option<PathBuf>,
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let profiles = Profiles::open(&folder(self.dir)?)?;
        let profile = choose(profiles.list(), self.profile.as_deref())?;
        let key = match load_key(profile, None) {
            Err(ClientError::PassphraseRequired) => {
                let passphrase = ask_passphrase("Passphrase: ").await?;
                // Slow, but nothing else runs yet.
                load_key(profile, Some(&passphrase))
            }
            loaded => loaded,
        }?;

        let tunnel = Tunnel::start(profile.clone(), key);
        if let Some(address) = tunnel.local_addr() {
            let url = profile.base_url(address.port());
            print(out, &format!("Local address: {url}/v1"))?;
        }
        let mut states = tunnel.state();
        let mut stop = pin!(stop_requested());
        loop {
            let state = states.borrow_and_update().clone();
            match state {
                TunnelState::Failed { reason, .. } => anyhow::bail!(reason),
                TunnelState::Disconnected => return Ok(()),
                TunnelState::Connecting => print(out, "Connecting")?,
                TunnelState::Connected => print(out, "Connected")?,
                TunnelState::Reconnecting {
                    attempt,
                    next_in_ms,
                } => {
                    let seconds = next_in_ms.div_ceil(1000);
                    print(
                        out,
                        &format!("Reconnecting in {seconds} s, attempt {attempt}"),
                    )?;
                }
            }
            tokio::select! {
                changed = states.changed() => changed.context("the tunnel has ended")?,
                stopped = &mut stop => {
                    stopped.context("waiting for a signal")?;
                    break;
                }
            }
        }
        tunnel.stop().await;
        Ok(())
    }
}

fn choose<'a>(profiles: &'a [Profile], name: Option<&str>) -> anyhow::Result<&'a Profile> {
    let mut matching = profiles
        .iter()
        .filter(|profile| name.is_none_or(|name| profile.name == name));
    let first = matching
        .next()
        .context("there is no such connection, `gatekeeper join` creates one")?;
    if matching.next().is_some() {
        if let Some(name) = name {
            anyhow::bail!("more than one connection is called {name:?}, rename one of them");
        }
        let names: Vec<_> = profiles.iter().map(|profile| &profile.name).collect();
        anyhow::bail!("choose one connection with --profile: {names:?}");
    }
    Ok(first)
}

fn print(out: &mut impl Write, line: &str) -> anyhow::Result<()> {
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .context("printing the state")
}

#[cfg(test)]
mod tests {
    use russh::keys::ssh_key::Fingerprint;

    use super::*;

    #[test]
    fn a_connection_is_chosen_only_when_it_is_clear_which() {
        const NONE: &str = "there is no such connection, `gatekeeper join` creates one";
        let profile = |(n, name): (usize, &&str)| Profile {
            id: n.to_string(),
            name: (*name).to_owned(),
            server_host: "gate.example".to_owned(),
            server_port: 2222,
            host_fingerprint: Fingerprint::Sha512([0; 64]),
            username: "alice".to_owned(),
            key_path: "unused".into(),
            bind_addr: [127, 0, 0, 1].into(),
            bind_port: 8080,
            is_admin: false,
            connect_on_start: false,
        };
        for (names, asked, expected) in [
            (&[][..], None, Err(NONE)),
            (&["a"], None, Ok("0")),
            (&["a", "b"], Some("b"), Ok("1")),
            (
                &["a", "b"],
                None,
                Err(r#"choose one connection with --profile: ["a", "b"]"#),
            ),
            (&["a"], Some("x"), Err(NONE)),
            (
                &["a", "b", "a"],
                Some("a"),
                Err(r#"more than one connection is called "a", rename one of them"#),
            ),
        ] {
            let profiles: Vec<_> = names.iter().enumerate().map(profile).collect();
            let chosen = choose(&profiles, asked)
                .map(|profile| profile.id.as_str())
                .map_err(|error| error.to_string());
            assert_eq!(
                chosen,
                expected.map_err(str::to_owned),
                "{asked:?} of {names:?}"
            );
        }
    }
}
