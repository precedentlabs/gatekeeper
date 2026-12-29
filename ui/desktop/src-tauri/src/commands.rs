//! What the front end can ask for. Replies carry connections and their states, never a key or a
//! passphrase.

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
};

type Reply<T> = Result<T, AppError>;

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
pub async fn copy_url(app: AppHandle, id: String) -> Reply<()> {
    let url = url(&app, &id).await?;
    Ok(app.clipboard().write_text(format!("{url}/v1"))?)
}

#[tauri::command]
pub async fn open_dashboard(app: AppHandle, id: String) -> Reply<()> {
    let url = url(&app, &id).await?;
    Ok(app
        .opener()
        .open_url(format!("{url}/gatekeeper/"), None::<&str>)?)
}

async fn url(app: &AppHandle, id: &str) -> Reply<String> {
    let profile = app.state::<Connections>().profile(id).await?;
    Ok(profile.base_url(profile.bind_port))
}
