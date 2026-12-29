//! The main window, which outlives being closed: the tunnels run on without it.

use tauri::{
    AppHandle, Manager as _, Url, Window, WindowEvent, Wry,
    plugin::{self, TauriPlugin},
};

pub fn show(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let shown = window
        .show()
        .and_then(|()| window.unminimize())
        .and_then(|()| window.set_focus());
    if let Err(error) = shown {
        tracing::warn!(%error, "the window could not be shown");
    }
}

/// Leaves the tunnels running with only the tray icon. GNOME shows no tray without an extension,
/// so on Linux the window is minimised and stays reachable.
pub fn put_away(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let put_away = if cfg!(target_os = "linux") {
        // At the start it was never shown, and is in no window list until it is.
        window.show().and_then(|()| window.minimize())
    } else {
        window.hide()
    };
    if let Err(error) = put_away {
        tracing::warn!(%error, "the window could not be put away");
    }
}

/// Closing the window puts it away.
pub fn on_event(window: &Window, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = event {
        api.prevent_close();
        put_away(window.app_handle());
    }
}

/// Keeps the window on the app: a page from elsewhere could imitate the passphrase prompt, and its
/// address could carry data away. A CSP cannot forbid this.
pub fn navigation_guard() -> TauriPlugin<Wry> {
    plugin::Builder::new("navigation-guard")
        .on_navigation(|webview, url| {
            let dev_url = webview.config().build.dev_url.as_ref();
            is_app_page(url, dev_url.filter(|_| tauri::is_dev()))
        })
        .build()
}

/// Whether `url` belongs to the front end: the one in the program, or the one at `dev_url`.
fn is_app_page(url: &Url, dev_url: Option<&Url>) -> bool {
    let app = match dev_url {
        Some(dev_url) => origin(dev_url),
        // How Tauri serves the files in the program.
        None if cfg!(windows) => ("http", Some("tauri.localhost"), Some(80)),
        None => ("tauri", Some("localhost"), None),
    };
    origin(url) == app
}

/// [`Url::origin`] equals nothing for a scheme like `tauri`.
fn origin(url: &Url) -> (&str, Option<&str>, Option<u16>) {
    (url.scheme(), url.host_str(), url.port_or_known_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_opens_only_pages_of_the_app() {
        let app = if cfg!(windows) {
            "http://tauri.localhost"
        } else {
            "tauri://localhost"
        };
        let dev = "http://localhost:1420";
        for (origin, path, dev_url, is_admitted) in [
            (app, "/", None, true),
            (app, "/index.html?a#b", None, true),
            (app, ".evil.example/", None, false),
            (app, ":8080/", None, false),
            (app, "@evil.example/", None, false),
            (dev, "/", None, false),
            ("https://evil.example", "/?text", None, false),
            ("https://tauri.localhost", "/", None, false),
            ("data:text/html,", "hello", None, false),
            ("about:", "blank", None, false),
            (dev, "/", Some(dev), true),
            ("http://localhost", ":1421/", Some(dev), false),
            ("https://evil.example", "/", Some(dev), false),
        ] {
            let url: Url = format!("{origin}{path}").parse().expect("a URL");
            let dev_url = dev_url.map(|url| url.parse().expect("a URL"));
            assert_eq!(
                is_app_page(&url, dev_url.as_ref()),
                is_admitted,
                "{url}, development: {}",
                dev_url.is_some()
            );
        }
    }
}
