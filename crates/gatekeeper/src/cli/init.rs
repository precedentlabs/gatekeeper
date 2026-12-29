//! `gatekeeper init`.

use std::{io::Write, path::PathBuf};

use gk_proto::{crypto, username};
use jiff::Timestamp;

use super::invite;
use crate::{
    audit::Actor,
    config::{Config, PublicAddress},
    error::ApiError,
    server,
    store::{
        invites::{self, NewInvite},
        users,
    },
};

/// Create a new server: config, keys, database and the first admin.
#[derive(clap::Args)]
pub(super) struct Args {
    /// The config file to create.
    #[arg(long, default_value = "gatekeeper.toml")]
    config: PathBuf,
    /// The host:port that clients connect to.
    #[arg(long)]
    public_address: PublicAddress,
    /// Username of the first admin.
    #[arg(long, value_parser = parse_username)]
    admin: String,
}

fn parse_username(name: &str) -> Result<String, &'static str> {
    if username::is_valid(name) {
        Ok(name.to_owned())
    } else {
        Err(users::USERNAME_RULE)
    }
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let relative = Config::new(self.public_address);
        let config = relative.clone().resolved(&self.config);
        let database = server::database_path(&config);
        anyhow::ensure!(
            !database.exists(),
            "the database {} exists already",
            database.display()
        );
        relative.save(&self.config)?;
        server::create(&config)?;

        let host_fingerprint = crypto::fingerprint(server::host_key(&config)?.public_key());
        let db = server::database(&config)?;
        let invites = db.write(move |transaction| -> Result<_, ApiError> {
            let (now, actor) = (Timestamp::now(), Actor::default());
            let user_id = users::create(transaction, now, actor, &self.admin, &self.admin)?;
            let create = |is_admin| {
                let new = NewInvite {
                    user_id,
                    is_admin,
                    config: &config,
                    host_fingerprint,
                };
                invites::create(transaction, now, actor, &new)
            };
            Ok([create(true)?, create(false)?])
        });
        for created in &invites.await? {
            invite::print(out, created)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "tests read a few small files on their own runtime"
)]
mod tests {
    use std::{fs, path::Path};

    use clap::Parser as _;
    use gk_proto::invite::Invite;

    use crate::cli::Cli;

    async fn run(config: &Path, args: &[&str]) -> anyhow::Result<Vec<Invite>> {
        let config = config.to_str().expect("a UTF-8 path");
        let args = std::iter::once(&"gatekeeper").chain(args);
        let mut out = Vec::new();
        Cli::try_parse_from(args.chain(&["--config", config]))?
            .run(&mut out)
            .await?;
        let out = String::from_utf8(out)?;
        let invites = out.lines().filter(|line| line.starts_with("gk1_"));
        invites.map(|line| Ok(Invite::decode(line)?)).collect()
    }

    #[tokio::test]
    async fn init_and_invite_print_invites() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = dir.path().join("gatekeeper.toml");
        let init = [
            "init",
            "--public-address",
            "[2001:db8::1]:2222",
            "--admin",
            "root",
        ];
        let mut invites = run(&config, &init).await.expect("a new folder");
        invites.extend(run(&config, &["invite", "root"]).await.expect("known"));
        invites.extend(
            run(&config, &["invite", "root", "--admin"])
                .await
                .expect("known"),
        );
        for invite in &invites {
            assert_eq!(
                (invite.host.as_str(), invite.port, invite.username.as_str()),
                ("2001:db8::1", 2222, "root")
            );
            assert_eq!(invite.fingerprint, invites[0].fingerprint);
        }
        let is_admin: Vec<_> = invites.iter().map(|invite| invite.is_admin).collect();
        assert_eq!(is_admin, [true, false, false, true]);
        run(&config, &["invite", "nobody"])
            .await
            .err()
            .expect("an unknown user");
    }

    #[tokio::test]
    async fn init_refuses_an_existing_database_and_bad_names() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = dir.path().join("gatekeeper.toml");
        let init = |admin| {
            [
                "init",
                "--public-address",
                "gate.example:2222",
                "--admin",
                admin,
            ]
        };
        for name in ["join", "Root"] {
            assert!(run(&config, &init(name)).await.is_err(), "{name}");
        }
        run(&config, &init("root")).await.expect("a new folder");

        let database = dir.path().join("data").join("gatekeeper.db");
        let before = fs::read(&database).expect("readable");
        fs::remove_file(&config).expect("removable");
        let error = run(&config, &init("root")).await.err().expect("refused");
        assert!(error.to_string().contains("exists already"), "{error}");
        assert_eq!(fs::read(&database).expect("readable"), before);
        assert!(!config.exists(), "nothing was created");
    }
}
