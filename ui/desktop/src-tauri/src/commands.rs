//! What the front end can ask for. Replies carry connections and their states, never a key or a
//! passphrase.

use gk_client::profile::Profile;
use serde::Deserialize;
use tauri::{AppHandle, Manager as _, State};
use tauri_plugin_clipboard_manager::ClipboardExt as _;
use tauri_plugin_opener::OpenerExt as _;

use crate::{
    connections::{
        Connection, Connections, InvitePreview, NewConnection, PassphraseChange, PassphraseStorage,
        ProfileEdit,
    },
    error::AppError,
    secrets::Secret,
    updater::{Updater, UpdaterSnapshot},
};

type Reply<T> = Result<T, AppError>;

/// Which address of a connection `copy_url` puts on the clipboard.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Address {
    /// The base URL for client programs.
    Api,
    /// The skill file for coding agents.
    Skill,
}

impl Address {
    fn of(self, profile: &Profile) -> String {
        let path = match self {
            Self::Api => "/v1",
            Self::Skill => "/gatekeeper/skill.md",
        };
        format!("{}{path}", profile.base_url(profile.bind_port))
    }
}

#[tauri::command]
pub async fn list_profiles(connections: State<'_, Connections>) -> Reply<Vec<Connection>> {
    connections.list().await
}

#[tauri::command]
pub async fn preview_invite(
    connections: State<'_, Connections>,
    invite: Secret,
) -> Reply<InvitePreview> {
    connections.preview(&invite).await
}

#[tauri::command]
pub async fn join(connections: State<'_, Connections>, connection: NewConnection) -> Reply<bool> {
    connections.join(connection).await
}

#[tauri::command]
pub async fn save_profile(
    connections: State<'_, Connections>,
    profile: ProfileEdit,
    passphrase: PassphraseChange,
) -> Reply<()> {
    connections.save(profile, passphrase).await
}

#[tauri::command]
pub async fn delete_profile(connections: State<'_, Connections>, id: String) -> Reply<()> {
    connections.delete(id).await
}

#[tauri::command]
pub async fn passphrase_storage(
    connections: State<'_, Connections>,
    id: String,
) -> Reply<PassphraseStorage> {
    connections.passphrase_storage(&id).await
}

#[tauri::command]
pub async fn connect(
    connections: State<'_, Connections>,
    id: String,
    passphrase: Option<Secret>,
    remember: bool,
) -> Reply<bool> {
    connections.connect(&id, passphrase, remember).await
}

#[tauri::command]
pub async fn disconnect(connections: State<'_, Connections>, id: String) -> Reply<()> {
    connections.disconnect(&id).await;
    Ok(())
}

#[tauri::command]
pub async fn copy_url(app: AppHandle, id: String, address: Address) -> Reply<()> {
    let profile = app.state::<Connections>().profile(&id).await?;
    Ok(app.clipboard().write_text(address.of(&profile))?)
}

#[tauri::command]
pub async fn open_dashboard(app: AppHandle, id: String) -> Reply<()> {
    let profile = app.state::<Connections>().profile(&id).await?;
    let url = profile.base_url(profile.bind_port);
    Ok(app
        .opener()
        .open_url(format!("{url}/gatekeeper/"), None::<&str>)?)
}

#[tauri::command]
pub async fn updater_state(updater: State<'_, Updater>) -> Reply<UpdaterSnapshot> {
    Ok(updater.snapshot())
}

#[tauri::command]
pub async fn check_for_update(app: AppHandle) -> Reply<UpdaterSnapshot> {
    app.state::<Updater>().check(&app, true).await
}

#[tauri::command]
pub async fn install_update(app: AppHandle) -> Reply<()> {
    app.state::<Updater>().install(&app).await
}

#[tauri::command]
pub async fn open_release_page(app: AppHandle) -> Reply<()> {
    let url = app.state::<Updater>().release_page_url();
    Ok(app.opener().open_url(url, None::<&str>)?)
}

#[tauri::command]
pub async fn set_auto_check(updater: State<'_, Updater>, enabled: bool) -> Reply<UpdaterSnapshot> {
    updater.set_auto_check(enabled).await
}

#[tauri::command]
pub async fn skip_update(updater: State<'_, Updater>) -> Reply<UpdaterSnapshot> {
    updater.skip_update().await
}

#[tauri::command]
pub async fn clear_skipped_version(updater: State<'_, Updater>) -> Reply<UpdaterSnapshot> {
    updater.clear_skipped_version().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_connection_has_its_own_addresses() {
        for (bind_port, address, expected) in [
            (8080, Address::Api, "http://127.0.0.1:8080/v1"),
            (
                8081,
                Address::Skill,
                "http://127.0.0.1:8081/gatekeeper/skill.md",
            ),
        ] {
            let profile: Profile = serde_json::from_value(serde_json::json!({
                "id": "id", "name": "name", "server_host": "host", "server_port": 2222,
                "host_fingerprint": format!("SHA256:{}", "A".repeat(43)), "username": "alice",
                "key_path": "key", "bind_addr": "127.0.0.1", "bind_port": bind_port,
                "is_admin": false, "connect_on_start": false,
            }))
            .expect("a profile");
            assert_eq!(address.of(&profile), expected);
        }
    }
}
