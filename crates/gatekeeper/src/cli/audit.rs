//! `gatekeeper audit`.

use std::{io::Write, path::PathBuf};

use anyhow::Context as _;

use crate::{audit, config::Config, server};

/// Check the audit log on the server host, also while the server runs.
#[derive(clap::Args)]
pub(super) struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Check that no entry was changed or removed. Fails and names the first broken entry if one
    /// was.
    Verify {
        #[arg(long, default_value = "gatekeeper.toml")]
        config: PathBuf,
    },
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let Command::Verify { config } = self.command;
        let db = server::database(&Config::load(&config)?)?;
        let checked = db
            .read(audit::verify)
            .await
            .context("reading the audit log")?;
        let checked = checked.context("the audit log is broken")?;
        writeln!(out, "The audit log is intact: {checked} entries checked.")
            .context("printing the result")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser as _;

    use crate::{
        cli::Cli,
        db::{Db, Schema},
        server,
        store::testing::add_entries,
    };

    async fn verify(config: &Path) -> anyhow::Result<String> {
        let config = config.to_str().expect("a UTF-8 path");
        let mut out = Vec::new();
        Cli::try_parse_from(["gatekeeper", "audit", "verify", "--config", config])?
            .run(&mut out)
            .await?;
        Ok(String::from_utf8(out)?)
    }

    #[tokio::test]
    async fn verify_fails_on_an_edited_log_and_names_the_entry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("gatekeeper.toml");
        let config = server::testing::config(&dir);
        config.save(&path).expect("a new file");
        let db = Db::open(&server::database_path(&config), Schema::Tenant).expect("opens");
        add_entries(&db, 0..5).await;
        let out = verify(&path).await.expect("intact");
        assert_eq!(out, "The audit log is intact: 5 entries checked.\n");

        let edit = "UPDATE audit_event SET username = 'eve' WHERE id = 4";
        db.write(|transaction| transaction.execute(edit, []))
            .await
            .expect("an entry");
        let error = verify(&path).await.expect_err("edited");
        assert!(format!("{error:#}").contains("entry 4 "), "{error:#}");
    }
}
