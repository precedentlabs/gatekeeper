//! `gatekeeper invite`.

use std::{io::Write, path::PathBuf};

use anyhow::Context as _;
use gk_proto::{crypto, invite::InviteFor, login};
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
    /// The user to invite as organization/name, or a service admin as service/name, who is created
    /// when there is none.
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
        let realm = if realm_name == login::SERVICE {
            Realm::Service
        } else {
            let id = service_db.read_blocking(|conn| tenants::by_slug(conn, realm_name));
            let id = id.with_context(|| format!("looking up the organization {realm_name:?}"))?;
            Realm::Tenant(id)
        };
        let db = match realm {
            Realm::Service => service_db,
            Realm::Tenant(_) => files::database(&config, realm)?,
        };
        let (tenant, username) = (realm_name.to_owned(), username.to_owned());
        let created = db.write(move |transaction| {
            let (now, actor) = (Timestamp::now(), Actor::default());
            let is_service = realm == Realm::Service;
            let user_id = match users::by_username(transaction, &username) {
                Err(ApiError::NotFound) if is_service => {
                    users::create(transaction, now, actor, (&username, &username, None), None)
                }
                user => user.map(|user| user.id),
            };
            let new = NewInvite {
                user_id: user_id.with_context(|| format!("looking up the user {username:?}"))?,
                // Service admins have no other keys.
                is_admin: self.admin || is_service,
                tenant: &tenant,
                address: &address,
                host_fingerprint,
            };
            anyhow::Ok(invites::create(transaction, now, actor, &new)?)
        });
        print(out, &created.await?)
    }
}

/// The invite is on a line of its own.
pub(super) fn print(out: &mut impl Write, created: &Created) -> anyhow::Result<()> {
    let Created { invite, expires_at } = created;
    let InviteFor::Person { username, is_admin } = &invite.kind;
    let kind = if *is_admin { "Admin" } else { "Everyday" };
    writeln!(
        out,
        "{kind} invite for {}, valid once until {expires_at:.0}:\n{}\n",
        login::format(&invite.tenant, username),
        invite.encode()
    )
    .context("printing the invite")
}
