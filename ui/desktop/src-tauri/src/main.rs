//! The desktop app: saved connections, their tunnels and the tray icon. The tunnels and
//! keys live here; the web view only shows states and collects input.

// Without this, Windows opens a console beside the window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod commands;
pub mod connections;
pub mod error;
pub mod notices;
pub mod secrets;
pub mod tray;
pub mod window;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Context as _;
use clap::Parser;
use gk_client::profile::default_dir;
use gk_proto::{limits::MonthlyLimit, login};
use tauri::{AppHandle, Emitter as _, Manager as _, RunEvent};
use tauri_plugin_notification::NotificationExt as _;
use tokio::{sync::mpsc, task::block_in_place, time::timeout};
use tracing_subscriber::EnvFilter;

use crate::{
    connections::{Change, Connections},
    error::AppError,
    notices::Notices,
    tray::Tray,
};

/// How long quitting waits for the tunnels; ending the process closes them as well.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// Changes that wait for the window and the tray; connecting pauses when there are more.
const CHANGES: usize = 64;

#[derive(Parser)]
#[command(version, about = "GateKeeper desktop app")]
struct Args {
    /// Start in the tray, without the window; used when it starts on login
    #[arg(long)]
    background: bool,
    /// Folder of client.toml and the keys, instead of the user's own
    #[arg(long, value_name = "DIR", value_parser = |dir: &str| std::path::absolute(dir))]
    config_dir: Option<PathBuf>,
}

/// The arguments for starting on login: in the background, with the same connections.
fn login_args(config_dir: Option<&Path>) -> Vec<String> {
    let mut args = vec!["--background".to_owned()];
    if let Some(dir) = config_dir {
        args.extend(["--config-dir".to_owned(), dir.display().to_string()]);
    }
    args
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("gatekeeper_desktop=info,gk_client=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    let login_args = login_args(args.config_dir.as_deref());
    let dir = args
        .config_dir
        .or_else(default_dir)
        .context("finding the configuration folder: this user has no home folder")?;
    let (changes, changed) = mpsc::channel(CHANGES);
    let notices = Notices::open(&dir);

    let app = tauri::Builder::default()
        // First, so that a second start ends before it does anything.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            window::show(app);
        }))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .args(login_args)
                .build(),
        )
        .plugin(window::navigation_guard())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .manage(Connections::new(dir, changes))
        .invoke_handler(tauri::generate_handler![
            commands::list_profiles,
            commands::preview_invite,
            commands::join,
            commands::save_profile,
            commands::delete_profile,
            commands::passphrase_storage,
            commands::connect,
            commands::disconnect,
            commands::copy_url,
            commands::open_dashboard,
        ])
        .on_window_event(window::on_event)
        .setup(move |app| {
            let tray = Tray::new(app.handle())?;
            // Detached: both run until the app exits.
            tauri::async_runtime::spawn(follow(app.handle().clone(), tray, notices, changed));
            tauri::async_runtime::spawn(start(app.handle().clone()));
            if args.background {
                window::put_away(app.handle());
            } else {
                window::show(app.handle());
            }
            Ok(())
        })
        .build(context())
        .context("starting the app")?;

    app.run(|app, event| match event {
        RunEvent::Exit => {
            let connections = app.state::<Connections>();
            let stopped = async { timeout(STOP_TIMEOUT, connections.stop_all()).await };
            if tauri::async_runtime::block_on(stopped).is_err() {
                tracing::warn!("a tunnel did not stop in time");
            }
        }
        // A click on the dock icon.
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => window::show(app),
        _ => {}
    });
    Ok(())
}

#[expect(clippy::disallowed_types, reason = "the macro writes the maps")]
fn context() -> tauri::Context {
    tauri::generate_context!()
}

async fn start(app: AppHandle) {
    let connections = app.state::<Connections>();
    if let Err(error) = connections.connect_on_start().await {
        tracing::warn!(%error, "the saved connections were not started");
        // It names the file that cannot be read.
        window::show(&app);
    }
}

/// Brings every change to the window and the tray, and what a user must know of monthly limits to
/// the system's notifications.
async fn follow(
    app: AppHandle,
    mut tray: Tray,
    mut notices: Notices,
    mut changed: mpsc::Receiver<Change>,
) {
    let connections = app.state::<Connections>();
    loop {
        match connections.list().await {
            Ok(list) => {
                if let Err(error) = tray.show(&list) {
                    tracing::warn!(%error, "the tray could not be updated");
                }
            }
            Err(error) => tracing::warn!(%error, "the connections could not be read"),
        }
        match changed.recv().await {
            Some(Change::Status(status)) => {
                if let Err(error) = app.emit("tunnel-status", &status) {
                    tracing::warn!(%error, "the window was not told about a change");
                }
                if status.passphrase_needed {
                    window::show(&app);
                }
            }
            Some(Change::Profiles) => {}
            Some(Change::Limits { id, limits }) => {
                if let Err(error) = notify(&app, &mut notices, &id, &limits).await {
                    tracing::warn!(%error, "the monthly limits of a connection were not checked");
                }
            }
            None => break,
        }
    }
}

/// Shows notifications of the `limits` of the connection `id` that are due.
async fn notify(
    app: &AppHandle,
    notices: &mut Notices,
    id: &str,
    limits: &[MonthlyLimit],
) -> Result<(), AppError> {
    let profile = app.state::<Connections>().profile(id).await?;
    let tenant = login::parse(&profile.username).map_or("", |(tenant, _)| tenant);
    let due = block_in_place(|| notices.due(&profile.host_fingerprint, tenant, limits));
    for (title, text) in notices::notifications(&due, tenant) {
        let notification = app.notification().builder().title(title).body(text);
        if let Err(error) = notification.show() {
            tracing::warn!(%error, "a notification could not be shown");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_on_login_opens_the_same_folder() {
        let folder = std::env::current_dir()
            .expect("a folder")
            .join("my connections");
        let folder = folder.to_str().expect("UTF-8");
        for (given, expected) in [
            (&["app"][..], &["--background"][..]),
            (
                &["app", "--config-dir", "my connections"],
                &["--background", "--config-dir", folder],
            ),
            (
                &["app", "--config-dir", folder],
                &["--background", "--config-dir", folder],
            ),
        ] {
            let args = Args::try_parse_from(given).expect("valid");
            assert_eq!(login_args(args.config_dir.as_deref()), expected);
        }
    }
}
