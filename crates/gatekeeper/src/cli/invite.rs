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
        invites::{self, Created, NewInvite},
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
        let Some((realm_name, username)) = login::parse(&self.login) else {
            anyhow::bail!("name the user as organization/name, or a service admin as service/name");
        };
        let config = Config::load(&self.config)?;
        let host_fingerprint = crypto::fingerprint(files::host_key(&config)?.public_key());
        let service_db = files::database(&config, Realm::Service)?;
        let address = service_db.read_blocking(|conn| settings::public_address(conn, &config))?;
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
            Realm::Tenant(_) => files::database(&config, realm)?,
        };
        let (tenant, username) = (realm_name.to_owned(), username.to_owned());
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
                is_admin: self.admin || realm == Realm::Service,
                tenant: &tenant,
                address: &address,
                host_fingerprint,
            };
            Ok::<_, ApiError>((invites::create(transaction, now, actor, &new)?, is_new))
        });
        let created = created.await;
        let (created, is_new) = created.with_context(|| format!("inviting {}", self.login))?;
        if is_new {
            writeln!(out, "Created the user {}.", created.login).context("printing the user")?;
        }
        print(out, &created)
    }
}

/// The invite is on a line of its own.
pub(super) fn print(out: &mut impl Write, created: &Created) -> anyhow::Result<()> {
    let Created {
        invite,
        login,
        is_admin,
        expires_at,
    } = created;
    let kind = if *is_admin { "Admin" } else { "Everyday" };
    writeln!(
        out,
        "{kind} invite for {login}, valid once until {expires_at:.0}:\n{}\n",
        invite.encode()
    )
    .context("printing the invite")
}
