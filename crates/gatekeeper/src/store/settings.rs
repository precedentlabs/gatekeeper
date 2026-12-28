//! Settings that an admin changes in the web UI. They win over `gatekeeper.toml`.

use rusqlite::{Connection, OptionalExtension as _, types::Type};

use crate::config::{Config, PublicAddress};

const PUBLIC_ADDRESS: &str = "public_address";

/// The address that invites tell clients to connect to. Read it in the transaction that creates
/// the invite.
pub fn public_address(conn: &Connection, config: &Config) -> rusqlite::Result<PublicAddress> {
    let stored = conn
        .prepare_cached("SELECT value FROM setting WHERE key = ?1")?
        .query_row([PUBLIC_ADDRESS], |row| row.get::<_, String>(0))
        .optional()?;
    let Some(stored) = stored else {
        return Ok(config.public_address.clone());
    };
    serde_json::from_str(&stored).map_err(|error| {
        let error = format!("the setting {PUBLIC_ADDRESS} is not valid: {error}");
        rusqlite::Error::FromSqlConversionFailure(0, Type::Text, error.into())
    })
}
