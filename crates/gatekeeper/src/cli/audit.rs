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
    /// if one was and names the first one of each log, or if a log cannot be read.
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
        let mut failures = Vec::new();
        failures.extend(verify(out, "the service", Ok(service_db)).await.err());
        for tenant in tenants {
            let db = files::database(&config, Realm::Tenant(tenant.id));
            failures.extend(verify(out, &tenant.slug, db).await.err());
        }
        let failures: Vec<_> = failures.iter().map(|e| format!("{e:#}")).collect();
        anyhow::ensure!(failures.is_empty(), failures.join("\n"));
        Ok(())
    }
}

async fn verify(out: &mut impl Write, whose: &str, db: anyhow::Result<Db>) -> anyhow::Result<()> {
    let db = db.with_context(|| format!("opening the database of {whose}"))?;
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
    use jiff::Timestamp;
    use rusqlite::Transaction;

    use crate::{
        audit::Actor,
        cli::Cli,
        files,
        realm::Realm,
        server,
        store::{
            tenants::TenantUpdate,
            testing::{add_entries, write},
        },
    };

    /// The output, also of a failure, and the result.
    async fn verify(config: &Path) -> (String, anyhow::Result<()>) {
        let config = config.to_str().expect("a UTF-8 path");
        let args = ["gatekeeper", "audit", "verify", "--config", config];
        let mut out = Vec::new();
        let cli = Cli::try_parse_from(args).expect("valid");
        let result = cli.run(&mut out).await;
        (String::from_utf8(out).expect("UTF-8"), result)
    }

    #[tokio::test]
    async fn verify_fails_on_an_edited_log_and_names_the_entry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("gatekeeper.toml");
        let config = server::testing::config(&dir);
        config.save(&path).expect("a new file");
        let db = files::database(&config, Realm::Tenant(1)).expect("opens");
        add_entries(&db, 0..5).await;
        let (out, result) = verify(&path).await;
        result.expect("intact");
        assert_eq!(
            out,
            "The audit log of the service is intact: 1 entries checked.\n\
             The audit log of acme is intact: 5 entries checked.\n"
        );

        let edit = "UPDATE audit_event SET username = 'eve' WHERE id = 4";
        db.write(|transaction| transaction.execute(edit, []))
            .await
            .expect("an entry");
        let error = verify(&path).await.1.expect_err("edited");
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
        let error = verify(&path).await.1.expect_err("edited");
        let error = format!("{error:#}");
        assert!(
            error.contains("of the service") && error.contains("entry 1 "),
            "{error}"
        );
    }

    #[tokio::test]
    async fn verify_goes_on_after_a_damaged_database_and_fails_at_the_end() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("gatekeeper.toml");
        let config = server::testing::config(&dir);
        config.save(&path).expect("a new file");
        let service = files::database(&config, Realm::Service).expect("opens");
        let of_server = config.clone();
        let add = move |t: &Transaction<'_>, slug| {
            let by = (Timestamp::UNIX_EPOCH, Actor::default());
            files::create_tenant(&of_server, t, by, slug, &TenantUpdate::new(slug, true))
        };
        let added = write(&service, move |t| Ok([add(t, "beta")?, add(t, "gamma")?]));
        assert_eq!(added.await.expect("two new tenants"), [2, 3]);
        let beta = files::database_path(&config, Realm::Tenant(2));
        let damaged = tokio::fs::write(beta, "not a database").await;
        damaged.expect("writable");

        let (out, result) = verify(&path).await;
        let error = format!("{:#}", result.expect_err("beta is damaged"));
        assert_eq!(
            out,
            "The audit log of the service is intact: 3 entries checked.\n\
             The audit log of acme is intact: 0 entries checked.\n\
             The audit log of gamma is intact: 0 entries checked.\n"
        );
        assert!(
            error.contains("the database of beta") && !error.contains("gamma"),
            "{error}"
        );
    }
}
