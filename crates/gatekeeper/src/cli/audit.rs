//! `gatekeeper audit`.

use std::{io::Write, path::PathBuf};

use anyhow::Context as _;

use crate::{audit, config::Config, db::Db, files, realm::Realm, store::tenants};

/// Check the audit logs on the server host, also while the server runs.
#[derive(clap::Args)]
pub(super) struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Check that no entry was changed or removed, of the service and of every organization. Fails
    /// and names the first broken entry if one was.
    Verify {
        #[arg(long, default_value = "gatekeeper.toml")]
        config: PathBuf,
    },
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let Command::Verify { config } = self.command;
        let config = Config::load(&config)?;
        let service_db = files::database(&config, Realm::Service)?;
        let tenants = service_db.read(tenants::list).await?;
        verify(out, "the service", &service_db).await?;
        for (id, standing) in tenants {
            let db = files::database(&config, Realm::Tenant(id))?;
            verify(out, &standing.slug, &db).await?;
        }
        Ok(())
    }
}

async fn verify(out: &mut impl Write, whose: &str, db: &Db) -> anyhow::Result<()> {
    let checked = db.read(audit::verify).await;
    let checked = checked.with_context(|| format!("reading the audit log of {whose}"))?;
    let checked = checked.with_context(|| format!("the audit log of {whose} is broken"))?;
    writeln!(
        out,
        "The audit log of {whose} is intact: {checked} entries checked."
    )
    .context("printing the result")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser as _;

    use crate::{cli::Cli, files, realm::Realm, server, store::testing::add_entries};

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
        let db = files::database(&config, Realm::Tenant(1)).expect("opens");
        add_entries(&db, 0..5).await;
        let out = verify(&path).await.expect("intact");
        assert_eq!(
            out,
            "The audit log of the service is intact: 1 entries checked.\n\
             The audit log of acme is intact: 5 entries checked.\n"
        );

        let edit = "UPDATE audit_event SET username = 'eve' WHERE id = 4";
        db.write(|transaction| transaction.execute(edit, []))
            .await
            .expect("an entry");
        let error = verify(&path).await.expect_err("edited");
        let error = format!("{error:#}");
        assert!(
            error.contains("of acme") && error.contains("entry 4 "),
            "{error}"
        );

        let service = files::database(&config, Realm::Service).expect("opens");
        let edit = "UPDATE audit_event SET username = 'eve' WHERE id = 1";
        service
            .write(|transaction| transaction.execute(edit, []))
            .await
            .expect("an entry");
        let error = verify(&path).await.expect_err("edited");
        let error = format!("{error:#}");
        assert!(
            error.contains("of the service") && error.contains("entry 1 "),
            "{error}"
        );
    }
}
