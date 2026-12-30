//! `gatekeeper invite`.

use std::{io::Write, path::PathBuf};

use anyhow::Context as _;
use gk_proto::{crypto, login};
use jiff::Timestamp;

use crate::{
    audit::Actor,
    config::Config,
    error::ApiError,
    files,
    realm::Realm,
    store::{
        invites::{self, Created, NewInvite, Origin},
        settings, tenants, users,
    },
};

/// Create an invite on the server host, also while the server runs.
#[derive(clap::Args)]
pub(super) struct Args {
    /// The user to invite as organization/name, or a service admin as service/name. One who does not
    /// exist is created.
    #[arg(value_name = "TENANT/NAME")]
    login: String,
    /// Register an admin key, which a service admin always gets.
    #[arg(long)]
    admin: bool,
    #[arg(long, default_value = "gatekeeper.toml")]
    config: PathBuf,
}

impl Args {
    pub(super) async fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let config = Config::load(&self.config)?;
        let (created, is_new) = create(&config, &self.login, self.admin).await?;
        if is_new {
            writeln!(out, "Created the user {}.", self.login).context("printing the user")?;
        }
        print(out, &self.login, &created)
    }
}

/// An invite for the user with this login, and whether the user is new: one who does not exist is
/// created.
pub(super) async fn create(
    config: &Config,
    login: &str,
    is_admin: bool,
) -> anyhow::Result<(Created, bool)> {
    let Some((realm_name, username)) = login::parse(login) else {
        anyhow::bail!("name the user as organization/name, or a service admin as service/name");
    };
    let host_fingerprint = crypto::fingerprint(files::host_key(config)?.public_key());
    let service_db = files::database(config, Realm::Service)?;
    let address = service_db.read_blocking(|conn| settings::public_address(conn, config))?;
    let (realm, max_users) = if realm_name == login::SERVICE {
        (Realm::Service, None)
    } else {
        let tenant = service_db
            .read_blocking(|conn| tenants::get(conn, tenants::by_slug(conn, realm_name)?))
            .with_context(|| format!("looking up the organization {realm_name:?}"))?;
        (Realm::Tenant(tenant.id), tenant.terms.max_users.max())
    };
    let db = match realm {
        Realm::Service => service_db,
        Realm::Tenant(_) => files::database(config, realm)?,
    };
    let origin = Origin {
        tenant: realm_name.to_owned(),
        address,
        host_fingerprint,
    };
    let username = username.to_owned();
    let created = db.write(move |transaction| {
        let (now, actor) = (Timestamp::now(), Actor::default());
        let (user_id, is_new) = match users::by_username(transaction, &username) {
            Err(ApiError::NotFound) => {
                let names = (&*username, &*username, None);
                let id = users::create(transaction, now, actor, names, max_users)?;
                (id, true)
            }
            user => (user?.id, false),
        };
        let new = NewInvite {
            user_id,
            // Service admins have no other keys.
            is_admin: is_admin || realm == Realm::Service,
            origin,
        };
        Ok::<_, ApiError>((invites::create(transaction, now, actor, new)?, is_new))
    });
    created.await.with_context(|| format!("inviting {login}"))
}

/// The invite is on a line of its own.
pub(super) fn print(out: &mut impl Write, login: &str, created: &Created) -> anyhow::Result<()> {
    let Created { invite, expires_at } = created;
    let kind = if invite.is_admin() {
        "Admin"
    } else {
        "Everyday"
    };
    writeln!(
        out,
        "{kind} invite for {login}, valid once until {expires_at:.0}:\n{}\n",
        invite.encode()
    )
    .context("printing the invite")
}
