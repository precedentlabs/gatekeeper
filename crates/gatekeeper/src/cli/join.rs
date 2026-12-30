//! `gatekeeper join`.

use std::{
    io::{self, IsTerminal as _, Write},
    net::Ipv4Addr,
    path::PathBuf,
};

use anyhow::Context as _;
use gethostname::gethostname;
use gk_client::{
    ClientError,
    join::{NewProfile, default_name, join, look_up},
    profile::{Profiles, default_dir},
};
use gk_proto::{
    invite::{Invite, InviteFor},
    join::Person,
    username,
};
use tokio::task::spawn_blocking;

/// Redeem an invite: create a key, register it with the server and save the connection.
///
/// Asks for a passphrase that protects the key; an admin key needs one. Without a terminal it is
/// one line of standard input. With an invite for several people it also asks who you are, or takes
/// `--first-name`, `--last-name` and `--username`; without a terminal it needs them.
#[derive(clap::Args)]
pub(super) struct Args {
    /// The invite from the server's admin; it starts with gk2_.
    // Neither parsed nor counted by clap, which would print a damaged or wrapped one, and it
    // contains the code.
    #[arg(required = true)]
    invite: Vec<String>,
    /// A name for the connection. By default the short name of the organization, with `-admin` for
    /// an admin key, or the server's host with `-service` for a service admin.
    #[arg(long)]
    profile: Option<String>,
    /// The folder of the saved connections. By default `gatekeeper` in your configuration folder.
    #[arg(long)]
    dir: Option<PathBuf>,
    #[command(flatten)]
    who: Who,
}

/// Who joins with an invite for several people.
#[derive(clap::Args)]
struct Who {
    /// Your first name, for an invite for several people.
    #[arg(long)]
    first_name: Option<String>,
    /// Your last name, for an invite for several people.
    #[arg(long)]
    last_name: Option<String>,
    /// The username you want, for an invite for several people.
    #[arg(long)]
    username: Option<String>,
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let invite = Invite::decode(&self.invite.concat())?;
        let is_admin = matches!(invite.kind, InviteFor::Person { is_admin: true, .. });
        let name = self.profile.unwrap_or_else(|| default_name(&invite));
        let is_dir_given = self.dir.is_some();
        let dir = folder(self.dir)?;
        // Before the invite is used up.
        let mut profiles = Profiles::open(&dir)?;
        anyhow::ensure!(
            profiles.list().iter().all(|profile| profile.name != name),
            "there is a connection {name:?} already, choose another name with --profile"
        );

        let preview = Box::pin(look_up(&invite)).await?;
        let organization = preview.organization.as_deref();
        let organization = organization.unwrap_or("the service of this GateKeeper server");
        writeln!(out, "You are joining {organization}").context("printing the organization")?;
        let mut person = match invite.kind {
            InviteFor::Person { .. } => {
                self.who.check_unused()?;
                None
            }
            InviteFor::Seat => Some(self.who.ask(out).await?),
        };

        let passphrase = new_passphrase(is_admin).await?;
        let computer = gethostname();
        let profile = loop {
            let new = NewProfile {
                dir: &dir,
                name: &name,
                key_name: &computer.to_string_lossy(),
                bind_addr: Ipv4Addr::LOCALHOST.into(),
                bind_port: profiles.free_port(is_admin),
            };
            let joined = Box::pin(join(&invite, new, person.clone(), Some(&passphrase))).await;
            match (joined, &mut person) {
                (Err(ClientError::Refused { code, message }), Some(person))
                    if code == "name_taken" && io::stdin().is_terminal() =>
                {
                    writeln!(out, "{message}").context("printing the refusal")?;
                    person.username = ask_username(out).await?;
                }
                (joined, _) => break joined?,
            }
        };
        let login = profile.username.clone();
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
            "Joined as {login}. Connect with: gatekeeper connect --profile {name:?}{dir_argument}",
        )
        .context("printing the connection")
    }
}

impl Who {
    fn check_unused(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.first_name.is_none() && self.last_name.is_none() && self.username.is_none(),
            "this invite is for one person and names the user already, leave --first-name, \
             --last-name and --username out"
        );
        Ok(())
    }

    /// Asks for what is not given.
    async fn ask(self, out: &mut impl Write) -> anyhow::Result<Person> {
        let is_complete =
            self.first_name.is_some() && self.last_name.is_some() && self.username.is_some();
        anyhow::ensure!(
            is_complete || io::stdin().is_terminal(),
            "this invite is for several people: say who you are with --first-name, --last-name \
             and --username"
        );
        let is_valid = self.username.as_deref().is_none_or(username::is_valid);
        anyhow::ensure!(is_valid, username::RULE);
        Ok(Person {
            first_name: match self.first_name {
                Some(name) => name,
                None => ask(out, "First name: ").await?,
            },
            last_name: match self.last_name {
                Some(name) => name,
                None => ask(out, "Last name: ").await?,
            },
            username: match self.username {
                Some(name) => name,
                None => ask_username(out).await?,
            },
        })
    }
}

/// Asks on the terminal until the answer follows the username rule.
async fn ask_username(out: &mut impl Write) -> anyhow::Result<String> {
    loop {
        let name = ask(out, "Login name: ").await?;
        if username::is_valid(&name) {
            return Ok(name);
        }
        writeln!(out, "{}", username::RULE).context("printing the rule")?;
    }
}

/// Asks on the terminal until there is an answer.
async fn ask(out: &mut impl Write, prompt: &str) -> anyhow::Result<String> {
    loop {
        write!(out, "{prompt}")
            .and_then(|()| out.flush())
            .context("asking who you are")?;
        let line = spawn_blocking(read_line).await?.context("reading a name")?;
        let line = line.context("nobody answers")?;
        let answer = line.trim();
        if !answer.is_empty() {
            return Ok(answer.to_owned());
        }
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
        Ok(read_line()?.unwrap_or_default())
    })
    .await?
    .context("reading the passphrase")
}

/// A line of standard input without its end; `None` when there is none.
fn read_line() -> io::Result<Option<String>> {
    let mut line = String::new();
    let is_end = io::stdin().read_line(&mut line)? == 0;
    line.truncate(line.trim_end_matches(['\r', '\n']).len());
    Ok((!is_end).then_some(line))
}
