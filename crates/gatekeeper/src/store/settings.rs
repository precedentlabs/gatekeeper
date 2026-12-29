//! Settings that an admin changes in the web UI. They win over `gatekeeper.toml`.

use rusqlite::{Connection, OptionalExtension as _};

use super::column;
use crate::config::{Config, PublicAddress};

const PUBLIC_ADDRESS: &str = "public_address";

/// The address that invites tell clients to connect to. Read it in the transaction that creates
/// the invite.
pub fn public_address(conn: &Connection, config: &Config) -> rusqlite::Result<PublicAddress> {
    let stored = conn
        .prepare_cached("SELECT value FROM setting WHERE key = ?1")?
        .query_row([PUBLIC_ADDRESS], |row| {
            column::parse(row, 0, |text| {
                serde_json::from_str(text)
                    .map_err(|error| format!("the setting {PUBLIC_ADDRESS} is not valid: {error}"))
            })
        })
        .optional()?;
    Ok(stored.unwrap_or_else(|| config.public_address.clone()))
}
