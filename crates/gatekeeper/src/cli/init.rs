//! `gatekeeper init`.

use std::{io::Write, path::PathBuf};

use anyhow::Context as _;
use gk_proto::{crypto, login, username};
use jiff::Timestamp;

use super::invite;
use crate::{
    audit::Actor,
    config::{Config, PublicAddress},
    error::ApiError,
    files::{self, FirstTenant},
    realm::Realm,
    store::{
        invites::{self, NewInvite},
        tenants, users,
    },
};

/// Create a new server: config, keys, databases, the first service admin and the first
/// organization.
#[derive(clap::Args)]
pub(super) struct Args {
    /// The config file to create.
    #[arg(long, default_value = "gatekeeper.toml")]
    config: PathBuf,
    /// The host:port that clients connect to.
    #[arg(long)]
    public_address: PublicAddress,
    /// The name of the first organization, as people see it.
    #[arg(long, value_parser = parse_organization)]
    organization: String,
    /// The short name of the organization, with which its users log in. By default made from its
    /// name.
    #[arg(long, value_parser = parse_slug)]
    tenant: Option<String>,
    /// Username of the first service admin.
    #[arg(long, value_parser = parse_username)]
    admin: String,
}

fn parse_username(name: &str) -> Result<String, &'static str> {
    if username::is_valid(name) {
        Ok(name.to_owned())
    } else {
        Err(username::RULE)
    }
}

fn parse_slug(slug: &str) -> Result<String, &'static str> {
    if username::is_valid_slug(slug) {
        Ok(slug.to_owned())
    } else {
        Err(tenants::SLUG_RULE)
    }
}

fn parse_organization(name: &str) -> Result<String, ApiError> {
    tenants::valid_name(name).map(str::to_owned)
}

/// A slug from the letters and digits of a name; `None` when they make none.
fn slug_of(name: &str) -> Option<String> {
    let name = name.to_ascii_lowercase();
    let words = name.split(|c: char| !c.is_ascii_alphanumeric());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    let mut slug = words.join("-");
    slug.truncate(32);
    let slug = slug.trim_end_matches('-');
    username::is_valid_slug(slug).then(|| slug.to_owned())
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let slug = self.tenant.or_else(|| slug_of(&self.organization));
        let slug = slug.context(
            "no short name can be made from the name of the organization, choose one with --tenant",
        )?;
        let relative = Config::new(self.public_address);
        let config = relative.clone().resolved(&self.config);
        if let Some(data) = files::existing_data(&config) {
            anyhow::bail!("{} exists already, from another server", data.display());
        }
        relative.save(&self.config)?;
        let first = FirstTenant {
            slug: &slug,
            name: &self.organization,
        };
        files::create(&config, &first)?;

        let host_fingerprint = crypto::fingerprint(files::host_key(&config)?.public_key());
        let db = files::database(&config, Realm::Service)?;
        let created = db.write(move |transaction| {
            let (now, actor) = (Timestamp::now(), Actor::default());
            let names = (&*self.admin, &*self.admin, None);
            let user_id = users::create(transaction, now, actor, names, None)?;
            let new = NewInvite {
                user_id,
                is_admin: true,
                tenant: login::SERVICE,
                address: &config.public_address,
                host_fingerprint,
            };
            invites::create(transaction, now, actor, &new)
        });
        invite::print(out, &created.await?)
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
    use gk_proto::invite::{Invite, InviteFor};

    use super::slug_of;
    use crate::{
        cli::Cli,
        config::Config,
        files,
        realm::Realm,
        server,
        store::testing::{add_user, audit, write},
    };

    async fn output(config: &Path, args: &[&str]) -> anyhow::Result<String> {
        let config = config.to_str().expect("a UTF-8 path");
        let args = std::iter::once(&"gatekeeper").chain(args);
        let mut out = Vec::new();
        Cli::try_parse_from(args.chain(&["--config", config]))?
            .run(&mut out)
            .await?;
        Ok(String::from_utf8(out)?)
    }

    async fn run(config: &Path, args: &[&str]) -> anyhow::Result<Vec<Invite>> {
        let out = output(config, args).await?;
        let invites = out.lines().filter(|line| line.starts_with("gk2_"));
        invites.map(|line| Ok(Invite::decode(line)?)).collect()
    }

    #[tokio::test]
    async fn init_prints_one_invite_and_invite_one_for_each_realm() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = dir.path().join("gatekeeper.toml");
        let init = [
            "init",
            "--public-address",
            "[2001:db8::1]:2222",
            "--organization",
            "Acme GmbH",
            "--admin",
            "root",
        ];
        let mut invites = run(&config, &init).await.expect("a new folder");
        let loaded = Config::load(&config).expect("valid");
        let acme = files::database(&loaded, Realm::Tenant(1)).expect("created");
        add_user(&acme, "alice").await;
        for args in [
            &["invite", "acme-gmbh/alice"][..],
            &["invite", "acme-gmbh/alice", "--admin"],
            // Created when there is none, and always an admin.
            &["invite", "service/anna"],
            &["invite", "service/anna"],
        ] {
            invites.extend(run(&config, args).await.expect("known"));
        }
        for invite in &invites {
            assert_eq!((invite.host.as_str(), invite.port), ("2001:db8::1", 2222));
            assert_eq!(invite.fingerprint, invites[0].fingerprint);
        }
        let whom = invites.iter().map(|invite| match &invite.kind {
            InviteFor::Person { username, is_admin } => (&*invite.tenant, &**username, *is_admin),
            InviteFor::Seat => panic!("for one person"),
        });
        assert_eq!(
            whom.collect::<Vec<_>>(),
            [
                ("service", "root", true),
                ("acme-gmbh", "alice", false),
                ("acme-gmbh", "alice", true),
                ("service", "anna", true),
                ("service", "anna", true),
            ]
        );
        // The setting of the service counts, not the config.
        let service = files::database(&loaded, Realm::Service).expect("created");
        write(&service, |t| {
            let set = "INSERT INTO setting VALUES ('public_address', '\"moved.example:22\"')";
            Ok(t.execute(set, [])?)
        })
        .await
        .expect("a valid statement");
        let moved = run(&config, &["invite", "acme-gmbh/alice"]).await;
        let moved = moved.expect("known").remove(0);
        assert_eq!((moved.host.as_str(), moved.port), ("moved.example", 22));

        for (login, expected) in [
            ("other/alice", "looking up the organization"),
            ("alice", "organization/name"),
        ] {
            let error = run(&config, &["invite", login]).await.err();
            let error = format!("{:#}", error.expect("unknown"));
            assert!(error.contains(expected), "{login}: {error}");
        }
    }

    #[tokio::test]
    async fn invite_creates_a_missing_user_within_the_quota() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("gatekeeper.toml");
        let config = server::testing::config(&dir);
        config.save(&path).expect("a new file");
        let service = files::database(&config, Realm::Service).expect("opens");
        let set = "UPDATE tenant SET max_users = 2";
        let set = write(&service, move |t| Ok(t.execute(set, [])?)).await;
        set.expect("a valid statement");

        for (args, is_new) in [
            (&["invite", "acme/alice", "--admin"][..], true),
            (&["invite", "acme/alice", "--admin"], false),
            (&["invite", "acme/bob"], true),
            (&["invite", "acme/bob"], false),
            // The quota is the organization's.
            (&["invite", "service/anna"], true),
            (&["invite", "service/bert"], true),
            (&["invite", "service/carl"], true),
        ] {
            let out = output(&path, args).await.expect("invited");
            let created = format!("Created the user {}.\n", args[1]);
            assert_eq!(out.contains(&created), is_new, "{args:?}: {out}");
        }
        let error = output(&path, &["invite", "acme/carol"]).await;
        let error = format!("{:#}", error.expect_err("two users are the most"));
        assert!(error.contains("quota of users"), "{error}");

        let acme = files::database(&config, Realm::Tenant(1)).expect("opens");
        let log = audit(&acme).await;
        let is_user = |entry: &&String| entry.contains(r#""object":"user""#);
        let users: Vec<_> = log.iter().filter(is_user).collect();
        assert_eq!(users.len(), 2, "{log:?}");
        for (entry, name) in users.iter().zip(["alice", "bob"]) {
            assert!(entry.contains(name), "{entry}");
        }
    }

    #[test]
    fn a_slug_is_made_from_the_letters_and_digits_of_a_name() {
        let longest = "a".repeat(32);
        for (name, expected) in [
            ("Acme", Some("acme")),
            (" 3M & Co. KG ", Some("3m-co-kg")),
            (&format!("{longest}b"), Some(&*longest)),
            (&format!("{} b", &longest[1..]), Some(&longest[1..])),
            ("株式会社", None),
            ("Service", None),
        ] {
            assert_eq!(slug_of(name).as_deref(), expected, "{name:?}");
        }
    }

    #[tokio::test]
    async fn init_refuses_an_existing_database_and_bad_names() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = dir.path().join("gatekeeper.toml");
        let init_with = |organization, tenant, admin| {
            [
                "init",
                "--public-address",
                "gate.example:2222",
                "--organization",
                organization,
                "--tenant",
                tenant,
                "--admin",
                admin,
            ]
        };
        let init = |admin| init_with("Acme", "acme", admin);
        for args in [
            init("join"),
            init("Root"),
            init_with("Acme", "service", "root"),
            init_with(" ", "acme", "root"),
        ] {
            assert!(run(&config, &args).await.is_err(), "{args:?}");
            assert!(!config.exists(), "{args:?}");
        }
        // The data of a version before tenants, and that of tenants whose service is lost.
        let data = dir.path().join("data");
        for left in ["gatekeeper.db", "tenants/1/tenant.db"] {
            let left = data.join(left);
            fs::create_dir_all(left.parent().expect("a folder")).expect("created");
            fs::write(&left, "data").expect("writable");
            let error = run(&config, &init("root")).await.err().expect("refused");
            assert!(error.to_string().contains("exists already"), "{error}");
            assert_eq!(fs::read(&left).expect("still there"), b"data");
            assert!(!config.exists(), "nothing was created");
            fs::remove_dir_all(&data).expect("removable");
        }
        run(&config, &init("root")).await.expect("a new folder");

        let database = data.join("service.db");
        let before = fs::read(&database).expect("readable");
        fs::remove_file(&config).expect("removable");
        let error = run(&config, &init("root")).await.err().expect("refused");
        assert!(error.to_string().contains("exists already"), "{error}");
        assert_eq!(fs::read(&database).expect("readable"), before);
        assert!(!config.exists(), "nothing was created");
    }
}
