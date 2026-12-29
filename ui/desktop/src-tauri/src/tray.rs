//! The tray icon and its menu, which follow the connections.

use gk_client::tunnel::TunnelState;
use tauri::{
    AppHandle, Manager as _, Wry,
    image::Image,
    include_image,
    menu::{Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::{TrayIcon, TrayIconBuilder},
};

use crate::{
    commands::{self, Address},
    connections::{Connection, Connections, Status, is_active},
    error::AppError,
    window,
};

const SETTINGS: &str = "settings";
const QUIT: &str = "quit";

pub struct Tray {
    icon: TrayIcon,
    shown: Content,
}

/// All that the tray shows, so that an open menu is only replaced when it has changed.
#[derive(Default, PartialEq, Eq)]
struct Content {
    look: Look,
    entries: Vec<Entry>,
}

#[derive(PartialEq, Eq)]
struct Entry {
    id: String,
    title: String,
    is_active: bool,
}

/// The states of the icon; of several connections, the greatest shows.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Look {
    #[default]
    Idle,
    Connected,
    Connecting,
    Error,
}

impl Look {
    fn most_urgent<'a>(states: impl Iterator<Item = &'a TunnelState>) -> Self {
        states.map(Self::of).max().unwrap_or_default()
    }

    const fn of(state: &TunnelState) -> Self {
        match state {
            TunnelState::Disconnected => Self::Idle,
            TunnelState::Connected => Self::Connected,
            TunnelState::Connecting | TunnelState::Reconnecting { .. } => Self::Connecting,
            TunnelState::Failed { .. } => Self::Error,
        }
    }

    const fn icon(self) -> Image<'static> {
        match self {
            Self::Idle => include_image!("icons/tray-idle.png"),
            Self::Connected => include_image!("icons/tray-connected.png"),
            Self::Connecting => include_image!("icons/tray-connecting.png"),
            Self::Error => include_image!("icons/tray-error.png"),
        }
    }

    const fn tooltip(self) -> &'static str {
        match self {
            Self::Idle => "GateKeeper: not connected",
            Self::Connected => "GateKeeper: connected",
            Self::Connecting => "GateKeeper: connecting",
            Self::Error => "GateKeeper: a connection has failed",
        }
    }
}

impl Content {
    fn of(connections: &[Connection]) -> Self {
        let states = connections.iter().map(|c| &c.status.state);
        Self {
            look: Look::most_urgent(states),
            entries: connections.iter().map(Entry::of).collect(),
        }
    }
}

impl Entry {
    fn of(connection: &Connection) -> Self {
        // A single `&` would underline the next letter instead.
        let name = connection.profile.name.replace('&', "&&");
        Self {
            id: connection.profile.id.clone(),
            title: format!("{name}: {}", describe(&connection.status)),
            is_active: is_active(&connection.status.state),
        }
    }
}

const fn describe(status: &Status) -> &'static str {
    match status.state {
        _ if status.passphrase_needed => "passphrase needed",
        TunnelState::Disconnected => "not connected",
        TunnelState::Connecting => "connecting",
        TunnelState::Connected => "connected",
        TunnelState::Reconnecting { .. } => "reconnecting",
        TunnelState::Failed { .. } => "failed",
    }
}

impl Tray {
    pub fn new(app: &AppHandle) -> tauri::Result<Self> {
        let shown = Content::default();
        let icon = TrayIconBuilder::new()
            .icon(shown.look.icon())
            .tooltip(shown.look.tooltip())
            .menu(&menu(app, &shown.entries)?)
            .on_menu_event(|app, event| on_menu_event(app, event.id().as_ref()))
            .build(app)?;
        Ok(Self { icon, shown })
    }

    pub fn show(&mut self, connections: &[Connection]) -> tauri::Result<()> {
        let content = Content::of(connections);
        if content == self.shown {
            return Ok(());
        }
        let menu = menu(self.icon.app_handle(), &content.entries)?;
        self.icon.set_menu(Some(menu))?;
        self.icon.set_icon(Some(content.look.icon()))?;
        self.icon.set_tooltip(Some(content.look.tooltip()))?;
        self.shown = content;
        Ok(())
    }
}

fn menu(app: &AppHandle, entries: &[Entry]) -> tauri::Result<Menu<Wry>> {
    let item = |id: &str, text: &str| MenuItem::with_id(app, id, text, true, None::<&str>);
    let menu = Menu::new(app)?;
    for Entry {
        id,
        title,
        is_active,
    } in entries
    {
        let toggle = if *is_active {
            item(&format!("disconnect:{id}"), "Disconnect")?
        } else {
            item(&format!("connect:{id}"), "Connect")?
        };
        menu.append(&Submenu::with_items(
            app,
            title,
            true,
            &[
                &toggle,
                &item(&format!("copy:{id}"), "Copy URL")?,
                &item(&format!("skill:{id}"), "Copy agent skill URL")?,
                &item(&format!("open:{id}"), "Open dashboard")?,
            ],
        )?)?;
    }
    if !entries.is_empty() {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }
    menu.append_items(&[
        &item(SETTINGS, "Settings")?,
        &item(QUIT, "Quit GateKeeper")?,
    ])?;
    Ok(menu)
}

fn on_menu_event(app: &AppHandle, action: &str) {
    match action {
        SETTINGS => window::show(app),
        QUIT => app.exit(0),
        _ => {
            let Some((action, id)) = action.split_once(':') else {
                return;
            };
            let (app, action, id) = (app.clone(), action.to_owned(), id.to_owned());
            // Detached: it ends by itself. Problems of a tunnel are the status of its connection;
            // for others, such as an unreadable client.toml, the window comes up.
            tauri::async_runtime::spawn(async move {
                if let Err(error) = run(&app, &action, id).await {
                    tracing::warn!(%error, action, "a tray command failed");
                    window::show(&app);
                }
            });
        }
    }
}

async fn run(app: &AppHandle, action: &str, id: String) -> Result<(), AppError> {
    let connections = app.state::<Connections>();
    match action {
        "connect" => connections.connect(&id, None, false).await.map(drop),
        "disconnect" => {
            connections.disconnect(&id).await;
            Ok(())
        }
        "copy" => commands::copy_url(app.clone(), id, Address::Api).await,
        "skill" => commands::copy_url(app.clone(), id, Address::Skill).await,
        _ => commands::open_dashboard(app.clone(), id).await,
    }
}

#[cfg(test)]
mod tests {
    use gk_client::tunnel::Failure;

    use super::*;

    #[test]
    fn the_icon_shows_the_state_that_needs_attention_most() {
        let failed = TunnelState::Failed {
            cause: Failure::LoginRejected,
            reason: String::new(),
        };
        let reconnecting = TunnelState::Reconnecting {
            attempt: 1,
            next_in_ms: 1000,
        };
        let (off, on) = (TunnelState::Disconnected, TunnelState::Connected);
        for (states, expected) in [
            (vec![], Look::Idle),
            (vec![&off, &off], Look::Idle),
            (vec![&on, &off], Look::Connected),
            (vec![&on, &reconnecting, &off], Look::Connecting),
            (vec![&TunnelState::Connecting], Look::Connecting),
            (vec![&failed, &reconnecting, &on], Look::Error),
        ] {
            assert_eq!(
                Look::most_urgent(states.iter().copied()),
                expected,
                "{states:?}"
            );
        }
    }
}
