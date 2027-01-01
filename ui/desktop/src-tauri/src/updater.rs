//! In-app update checks and installs over `tauri-plugin-updater`.
//!
//! All network I/O, signature verification, downloads and installs stay in Rust; the web view
//! only receives [`UpdaterSnapshot`] and `Progress` events and never passes a download or
//! release URL across IPC. Only bundles that can be replaced in place self-install;
//! `.deb`/`.rpm` and unbundled builds are notify-only.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter as _, Manager as _, Url,
    utils::{config::BundleType, platform::bundle_type},
};
use tauri_plugin_updater::{Update, UpdaterExt as _};
use tokio::{
    sync::{Notify, watch},
    task::spawn_blocking,
    time::Instant,
};

use crate::{error::AppError, json_file};

pub(crate) const STATE_EVENT: &str = "update-state";
const PROGRESS_EVENT: &str = "update-progress";
pub const OPEN_DIALOG_EVENT: &str = "open-update-dialog";

const FILE_NAME: &str = "updater.json";
const RELEASES_URL: &str = "https://github.com/precedentlabs/gatekeeper/releases";
const STARTUP_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_hours(6);
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Upper bound on an installer download so a tampered manifest or server cannot grow memory
/// without limit.
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
/// Minimum bytes between progress events so chunk callbacks do not flood IPC.
const PROGRESS_STEP: u64 = 256 * 1024;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Prefs {
    #[serde(default = "default_true")]
    auto_check: bool,
    #[serde(default)]
    skipped_version: Option<String>,
}

const fn default_true() -> bool {
    true
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            auto_check: true,
            skipped_version: None,
        }
    }
}

/// Lifecycle of the update slot. Generic so unit tests can drive every transition without
/// constructing a `tauri_plugin_updater::Update`. Holds [`UpdateInfo`] directly so slot presence
/// and metadata cannot diverge.
enum Slot<U = Update> {
    Empty,
    // Boxed: `Update` is several hundred bytes while the other variants carry none.
    Parked { update: Box<U>, info: UpdateInfo },
    Installing(UpdateInfo),
}

impl<U> Slot<U> {
    const fn info(&self) -> Option<&UpdateInfo> {
        match self {
            Self::Empty => None,
            Self::Parked { info, .. } | Self::Installing(info) => Some(info),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    Available,
    UpToDate,
    Error,
    Downloading,
    Restarting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateInfo {
    version: String,
    notes: Option<String>,
    date: Option<String>,
    can_install: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdaterSnapshot {
    current_version: &'static str,
    phase: Phase,
    update: Option<UpdateInfo>,
    error: Option<String>,
    auto_check: bool,
    skipped_version: Option<String>,
}

impl UpdaterSnapshot {
    /// Available version to announce in the tray, or `None` when none is pending or it was skipped.
    pub fn tray_version(&self) -> Option<&str> {
        let version = self.update.as_ref()?.version.as_str();
        (self.skipped_version.as_deref() != Some(version)).then_some(version)
    }
}

#[derive(Clone, Serialize)]
struct Progress {
    downloaded: u64,
    total: Option<u64>,
}

#[derive(Clone, Serialize)]
pub struct OpenDialog {
    pub check: bool,
}

struct Inner<U = Update> {
    slot: Slot<U>,
    phase: Phase,
    error: Option<String>,
    check_manual: bool,
    prefs: Prefs,
}

impl<U> Default for Inner<U> {
    fn default() -> Self {
        Self {
            slot: Slot::Empty,
            phase: Phase::Idle,
            error: None,
            check_manual: false,
            prefs: Prefs::default(),
        }
    }
}

impl<U> Inner<U> {
    fn snapshot(&self) -> UpdaterSnapshot {
        UpdaterSnapshot {
            current_version: env!("CARGO_PKG_VERSION"),
            phase: self.phase,
            update: self.slot.info().cloned(),
            error: self.error.clone(),
            auto_check: self.prefs.auto_check,
            skipped_version: self.prefs.skipped_version.clone(),
        }
    }

    /// Returns `true` when this call started a new check, `false` when one is already running.
    fn begin_check(&mut self, manual: bool) -> Result<bool, AppError> {
        if matches!(self.slot, Slot::Installing(_)) {
            return Err(AppError::UpdateBusy);
        }
        if self.phase == Phase::Checking {
            self.check_manual |= manual;
            return Ok(false);
        }
        self.phase = Phase::Checking;
        self.error = None;
        self.check_manual = manual;
        Ok(true)
    }

    /// Commits a check outcome. Returns `Ok(Some(message))` when a suppressed background error
    /// should be logged by the caller, or `Ok(None)` otherwise.
    fn finish_check(
        &mut self,
        result: Result<Option<(U, UpdateInfo)>, String>,
    ) -> Result<Option<String>, AppError> {
        if matches!(self.slot, Slot::Installing(_)) {
            return Err(AppError::UpdateBusy);
        }
        let manual = std::mem::take(&mut self.check_manual);
        match result {
            Ok(Some((update, info))) => {
                self.slot = Slot::Parked {
                    update: Box::new(update),
                    info,
                };
                self.phase = Phase::Available;
                self.error = None;
                Ok(None)
            }
            Ok(None) => {
                self.slot = Slot::Empty;
                self.phase = Phase::UpToDate;
                self.error = None;
                Ok(None)
            }
            Err(message) => {
                self.phase = match (self.slot.info().is_some(), manual) {
                    (true, _) => Phase::Available,
                    (false, true) => Phase::Error,
                    (false, false) => Phase::Idle,
                };
                if manual {
                    self.error = Some(message);
                    Ok(None)
                } else {
                    self.error = None;
                    Ok(Some(message))
                }
            }
        }
    }

    fn claim_for_install(&mut self) -> Result<Box<U>, AppError> {
        match std::mem::replace(&mut self.slot, Slot::Empty) {
            Slot::Parked { update, info } => {
                self.slot = Slot::Installing(info);
                self.phase = Phase::Downloading;
                self.error = None;
                Ok(update)
            }
            Slot::Installing(info) => {
                self.slot = Slot::Installing(info);
                Err(AppError::UpdateBusy)
            }
            Slot::Empty => Err(AppError::NoUpdatePending),
        }
    }

    fn restore_after_install_error(&mut self, unused: Option<Box<U>>, message: String) {
        let taken = std::mem::replace(&mut self.slot, Slot::Empty);
        if let (Some(update), Slot::Installing(info)) = (unused, taken) {
            self.slot = Slot::Parked { update, info };
            self.phase = Phase::Available;
        } else {
            self.phase = Phase::Error;
        }
        self.error = Some(message);
    }

    fn auto_check_prefs(&self, enabled: bool) -> Option<Prefs> {
        (self.prefs.auto_check != enabled).then(|| Prefs {
            auto_check: enabled,
            skipped_version: self.prefs.skipped_version.clone(),
        })
    }

    fn skip_update_prefs(&self) -> Option<Prefs> {
        let version = self.slot.info()?.version.as_str();
        (self.prefs.skipped_version.as_deref() != Some(version)).then(|| Prefs {
            auto_check: self.prefs.auto_check,
            skipped_version: Some(version.to_owned()),
        })
    }

    fn clear_skipped_prefs(&self) -> Option<Prefs> {
        self.prefs.skipped_version.as_ref()?;
        Some(Prefs {
            auto_check: self.prefs.auto_check,
            skipped_version: None,
        })
    }
}

#[expect(
    clippy::disallowed_types,
    reason = "serialises updater.json writes across spawn_blocking"
)]
type PrefsLock = tokio::sync::Mutex<()>;

pub struct Updater {
    inner: Mutex<Inner>,
    prefs_lock: PrefsLock,
    path: PathBuf,
    state_tx: watch::Sender<UpdaterSnapshot>,
    wake: Notify,
}

impl Updater {
    /// Reads `<dir>/updater.json` once at startup (blocks).
    pub fn new(dir: &Path) -> (Self, watch::Receiver<UpdaterSnapshot>) {
        let path = dir.join(FILE_NAME);
        let prefs: Prefs = json_file::read(&path, "the saved update settings are lost");
        let inner = Inner {
            prefs,
            ..Inner::default()
        };
        let (state_tx, state_rx) = watch::channel(inner.snapshot());
        let updater = Self {
            inner: Mutex::new(inner),
            prefs_lock: PrefsLock::default(),
            path,
            state_tx,
            wake: Notify::new(),
        };
        (updater, state_rx)
    }

    pub fn snapshot(&self) -> UpdaterSnapshot {
        self.inner.lock().snapshot()
    }

    fn auto_check(&self) -> bool {
        self.inner.lock().prefs.auto_check
    }

    /// Runs `f` under `self.inner`, then publishes the snapshot watch channel before releasing the
    /// lock so concurrent transitions can never arrive out of order (`watch::Sender::send_if_modified`
    /// is pure in-memory work, no I/O).
    fn mutate_and_publish<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> (UpdaterSnapshot, R) {
        let mut inner = self.inner.lock();
        let out = f(&mut inner);
        let snapshot = inner.snapshot();
        self.state_tx.send_if_modified(|current| {
            if *current == snapshot {
                return false;
            }
            current.clone_from(&snapshot);
            true
        });
        drop(inner);
        (snapshot, out)
    }

    pub async fn check(&self, app: &AppHandle, manual: bool) -> Result<UpdaterSnapshot, AppError> {
        let (snapshot, started) = self.mutate_and_publish(|inner| inner.begin_check(manual));
        if !started? {
            return Ok(snapshot);
        }

        // Boxed: tauri-plugin-updater's check future exceeds clippy's future-size threshold.
        let mapped = match Box::pin(fetch_update(app)).await {
            Ok(Some(update)) => {
                let info = info_for(&update, self_installable());
                Ok(Some((update, info)))
            }
            Ok(None) => Ok(None),
            Err(error) => Err(error.to_string()),
        };
        let (snapshot, finished) = self.mutate_and_publish(|inner| inner.finish_check(mapped));
        if let Some(error) = finished? {
            tracing::warn!(%error, "background update check failed");
        }
        Ok(snapshot)
    }

    /// Downloads, verifies and installs the parked update, then stops tunnels and restarts.
    /// On Windows NSIS the plugin exits after launching the installer and never returns here.
    pub async fn install(&self, app: &AppHandle) -> Result<(), AppError> {
        if !self_installable() {
            return Err(AppError::UpdateUnsupported);
        }
        let (_, claimed) = self.mutate_and_publish(Inner::claim_for_install);
        let update = claimed?;

        let (unused, result) = download_and_install(app, update).await;
        match result {
            Ok(()) => {
                let (snapshot, ()) = self.mutate_and_publish(|inner| {
                    inner.phase = Phase::Restarting;
                });
                // Emit directly as well so the UI sees `restarting` before shutdown/restart
                // preempts the background `follow` loop.
                let _ = app.emit(STATE_EVENT, &snapshot);
                crate::shutdown(app).await;
                app.request_restart();
                Ok(())
            }
            Err(error) => {
                let message = error.to_string();
                self.mutate_and_publish(|inner| {
                    inner.restore_after_install_error(unused, message);
                });
                Err(error)
            }
        }
    }

    pub fn release_page_url(&self) -> String {
        let inner = self.inner.lock();
        release_url(inner.slot.info().map(|info| info.version.as_str()))
    }

    pub async fn set_auto_check(&self, enabled: bool) -> Result<UpdaterSnapshot, AppError> {
        self.update_prefs(true, |inner| inner.auto_check_prefs(enabled))
            .await
    }

    pub async fn skip_update(&self) -> Result<UpdaterSnapshot, AppError> {
        self.update_prefs(false, Inner::skip_update_prefs).await
    }

    pub async fn clear_skipped_version(&self) -> Result<UpdaterSnapshot, AppError> {
        self.update_prefs(false, Inner::clear_skipped_prefs).await
    }

    async fn update_prefs(
        &self,
        wake: bool,
        edit: impl FnOnce(&Inner) -> Option<Prefs>,
    ) -> Result<UpdaterSnapshot, AppError> {
        let _guard = self.prefs_lock.lock().await;
        let next = {
            let inner = self.inner.lock();
            match edit(&inner) {
                Some(next) => next,
                None => return Ok(inner.snapshot()),
            }
        };
        let path = self.path.clone();
        let written = spawn_blocking(move || json_file::write(&path, &next).map(|()| next))
            .await?
            .map_err(AppError::Preferences)?;
        let (snapshot, ()) = self.mutate_and_publish(|inner| {
            inner.prefs = written;
        });
        if wake {
            self.wake.notify_one();
        }
        Ok(snapshot)
    }
}

/// Checks for updates periodically until the app exits.
pub async fn background_loop(app: AppHandle) {
    let updater = app.state::<Updater>();
    let mut checked = false;
    loop {
        if !updater.auto_check() {
            updater.wake.notified().await;
            continue;
        }
        let delay = if checked {
            CHECK_INTERVAL
        } else {
            STARTUP_DELAY
        };
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = updater.wake.notified() => continue,
        }
        if !updater.auto_check() {
            continue;
        }
        checked = true;
        // Check failures are already logged and reflected in state inside check().
        let _ = updater.check(&app, false).await;
    }
}

/// Whether this build can replace itself in place.
///
/// Package-manager installs (`.deb`/`.rpm`) and unbundled dev builds are notify-only. On macOS,
/// `tauri-utils` reports `App` for unpatched dev binaries too, so `exe` must sit inside
/// `<name>.app/Contents/MacOS`.
fn can_self_install(bundle: Option<&BundleType>, exe: Option<&Path>) -> bool {
    match bundle {
        Some(BundleType::AppImage | BundleType::Msi | BundleType::Nsis) => true,
        Some(BundleType::App | BundleType::Dmg) => exe.is_some_and(in_app_bundle),
        _ => false,
    }
}

fn in_app_bundle(exe: &Path) -> bool {
    exe.parent().is_some_and(|dir| {
        dir.ends_with("Contents/MacOS")
            && dir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::extension)
                .is_some_and(|ext| ext == "app")
    })
}

fn self_installable() -> bool {
    can_self_install(
        bundle_type().as_ref(),
        std::env::current_exe().ok().as_deref(),
    )
}

/// Returns `{RELEASES_URL}/tag/v{version}` when `version` contains only safe semver tag
/// characters (`[0-9A-Za-z.+-]`), else `{RELEASES_URL}/latest`.
fn release_url(version: Option<&str>) -> String {
    let safe = version.filter(|v| {
        !v.is_empty()
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
    });
    safe.map_or_else(
        || format!("{RELEASES_URL}/latest"),
        |v| format!("{RELEASES_URL}/tag/v{v}"),
    )
}

fn validate_download_url(url: &Url) -> Result<(), tauri_plugin_updater::Error> {
    if url.scheme() != "https" {
        return Err(tauri_plugin_updater::Error::InsecureTransportProtocol);
    }
    Ok(())
}

const fn exceeds_download_limit(downloaded: u64, total: Option<u64>) -> bool {
    if downloaded > MAX_DOWNLOAD_BYTES {
        return true;
    }
    matches!(total, Some(t) if t > MAX_DOWNLOAD_BYTES)
}

/// Completes when `last_chunk_ms` (elapsed milliseconds since `start`) has not advanced for
/// `limit`. Uses one pinned timer reset only when a deadline expires, avoiding per-chunk timer
/// churn while data flows.
async fn wait_idle_timeout(start: Instant, last_chunk_ms: &AtomicU64, limit: Duration) {
    let sleep = tokio::time::sleep_until(start + limit);
    tokio::pin!(sleep);
    loop {
        sleep.as_mut().await;
        let last = start + Duration::from_millis(last_chunk_ms.load(Ordering::Relaxed));
        let deadline = last + limit;
        if Instant::now() >= deadline {
            return;
        }
        sleep.as_mut().reset(deadline);
    }
}

fn record_chunk_activity(start: Instant, last_chunk_ms: &AtomicU64) {
    let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    last_chunk_ms.store(elapsed, Ordering::Relaxed);
}

/// Emits when `PROGRESS_STEP` bytes have passed since `last_emitted`, or when reaching `total`.
const fn should_emit(last_emitted: u64, downloaded: u64, total: Option<u64>) -> bool {
    if let Some(total) = total
        && downloaded >= total
    {
        return true;
    }
    downloaded.saturating_sub(last_emitted) >= PROGRESS_STEP
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value.filter(|s| !s.is_empty()).map(str::to_owned)
}

fn info_for(update: &Update, can_install: bool) -> UpdateInfo {
    UpdateInfo {
        version: update.version.clone(),
        notes: non_empty(update.body.as_deref()),
        date: non_empty(
            update
                .raw_json
                .get("pub_date")
                .and_then(serde_json::Value::as_str),
        ),
        can_install,
    }
}

async fn fetch_update(app: &AppHandle) -> Result<Option<Update>, tauri_plugin_updater::Error> {
    app.updater_builder()
        .timeout(CHECK_TIMEOUT)
        .build()?
        .check()
        .await
}

async fn download_and_install(
    app: &AppHandle,
    update: Box<Update>,
) -> (Option<Box<Update>>, Result<(), AppError>) {
    if let Err(error) = validate_download_url(&update.download_url) {
        return (Some(update), Err(error.into()));
    }
    let start = Instant::now();
    let last_chunk_ms = AtomicU64::new(0);
    let oversize = Notify::new();
    let mut downloaded: u64 = 0;
    let mut last_emitted: u64 = 0;
    let download = update.download(
        |chunk, total| {
            downloaded = downloaded.saturating_add(chunk as u64);
            if exceeds_download_limit(downloaded, total) {
                oversize.notify_one();
                return;
            }
            record_chunk_activity(start, &last_chunk_ms);
            if should_emit(last_emitted, downloaded, total) {
                last_emitted = downloaded;
                // Progress is cosmetic; a dropped event must not fail the download.
                let _ = app.emit(PROGRESS_EVENT, Progress { downloaded, total });
            }
        },
        || {},
    );
    let bytes = tokio::select! {
        res = download => match res {
            Ok(bytes) => bytes,
            Err(error) => return (Some(update), Err(error.into())),
        },
        () = oversize.notified() => {
            return (
                Some(update),
                Err(tauri_plugin_updater::Error::Network(
                    "update package exceeds the maximum allowed size".to_owned(),
                )
                .into()),
            );
        }
        () = wait_idle_timeout(start, &last_chunk_ms, DOWNLOAD_IDLE_TIMEOUT) => {
            return (
                Some(update),
                Err(tauri_plugin_updater::Error::Network(
                    "update download timed out".to_owned(),
                )
                .into()),
            );
        }
    };
    let installed = spawn_blocking(move || match update.install(bytes) {
        Ok(()) => (None, Ok(())),
        Err(error) => (Some(update), Err(error.into())),
    })
    .await;
    // Only a panic in the blocking task lands here; the update went with it.
    installed.unwrap_or_else(|error| (None, Err(error.into())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(version: &str) -> UpdateInfo {
        UpdateInfo {
            version: version.to_owned(),
            notes: None,
            date: None,
            can_install: true,
        }
    }

    #[test]
    fn only_bundles_replaceable_in_place_self_install() {
        let exe = Path::new("/opt/gatekeeper/gatekeeper-desktop");
        for bundle in [BundleType::AppImage, BundleType::Msi, BundleType::Nsis] {
            assert!(
                can_self_install(Some(&bundle), Some(exe)),
                "{bundle:?} should self-install"
            );
        }
        for bundle in [BundleType::Deb, BundleType::Rpm] {
            assert!(
                !can_self_install(Some(&bundle), Some(exe)),
                "{bundle:?} must be notify-only"
            );
        }
        assert!(
            !can_self_install(None, Some(exe)),
            "an unbundled build must be notify-only"
        );
    }

    #[test]
    fn macos_self_installs_only_from_inside_an_app_bundle() {
        let bundled = Path::new("/Applications/GateKeeper.app/Contents/MacOS/gatekeeper-desktop");
        for bundle in [BundleType::App, BundleType::Dmg] {
            assert!(can_self_install(Some(&bundle), Some(bundled)), "{bundle:?}");
            for exe in [
                "/Users/dev/gatekeeper/target/debug/gatekeeper-desktop",
                "/Users/dev/build/Contents/MacOS/gatekeeper-desktop",
            ] {
                assert!(
                    !can_self_install(Some(&bundle), Some(Path::new(exe))),
                    "{bundle:?} from {exe} must be notify-only"
                );
            }
            assert!(!can_self_install(Some(&bundle), None), "{bundle:?}");
        }
    }

    #[test]
    fn release_url_validates_version_tag_characters() {
        for (version, suffix) in [
            (Some("0.4.0"), "/tag/v0.4.0"),
            (Some("0.4.0-rc.1+build.2"), "/tag/v0.4.0-rc.1+build.2"),
            (None, "/latest"),
            (Some(""), "/latest"),
            (Some("../evil"), "/latest"),
            (Some("0.4.0?x=1"), "/latest"),
            (Some("0.4.0#frag"), "/latest"),
            (Some("0.4.0/sub"), "/latest"),
            (Some("0.4.0 "), "/latest"),
        ] {
            assert_eq!(
                release_url(version),
                format!("{RELEASES_URL}{suffix}"),
                "{version:?}"
            );
        }
    }

    #[test]
    fn download_url_and_size_bounds_reject_unsafe_inputs() {
        for (raw, ok) in [
            (
                "https://github.com/precedentlabs/gatekeeper/releases/download/v0.4.0/a.exe",
                true,
            ),
            (
                "http://github.com/precedentlabs/gatekeeper/releases/download/v0.4.0/a.exe",
                false,
            ),
            ("file:///tmp/a.exe", false),
        ] {
            let url: Url = raw.parse().expect("valid url");
            assert_eq!(validate_download_url(&url).is_ok(), ok, "{raw}");
        }
        for (case, downloaded, total, expected) in [
            (
                "at limit",
                MAX_DOWNLOAD_BYTES,
                Some(MAX_DOWNLOAD_BYTES),
                false,
            ),
            ("downloaded over limit", MAX_DOWNLOAD_BYTES + 1, None, true),
            (
                "declared total over limit",
                1,
                Some(MAX_DOWNLOAD_BYTES + 1),
                true,
            ),
        ] {
            assert_eq!(
                exceeds_download_limit(downloaded, total),
                expected,
                "{case}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_timeout_resets_on_chunks_and_fires_when_stalled() {
        async fn poll_once(mut fut: std::pin::Pin<&mut impl Future<Output = ()>>) -> bool {
            std::future::poll_fn(|cx| std::task::Poll::Ready(fut.as_mut().poll(cx).is_ready()))
                .await
        }

        let start = Instant::now();
        let last_chunk_ms = AtomicU64::new(0);
        let waiter = wait_idle_timeout(start, &last_chunk_ms, DOWNLOAD_IDLE_TIMEOUT);
        tokio::pin!(waiter);

        assert!(!poll_once(waiter.as_mut()).await, "must not fire initially");
        tokio::time::advance(Duration::from_secs(40)).await;
        assert!(
            !poll_once(waiter.as_mut()).await,
            "must not fire before idle limit"
        );

        record_chunk_activity(start, &last_chunk_ms);
        assert!(
            !poll_once(waiter.as_mut()).await,
            "chunk activity must reset, not fire"
        );

        // Cumulative 80 s > 60 s DOWNLOAD_IDLE_TIMEOUT: only passes if chunk activity reset the deadline.
        tokio::time::advance(Duration::from_secs(40)).await;
        assert!(
            !poll_once(waiter.as_mut()).await,
            "chunk must have reset the idle deadline"
        );

        tokio::time::advance(Duration::from_secs(19)).await;
        assert!(
            !poll_once(waiter.as_mut()).await,
            "must not fire 1 s before reset deadline"
        );

        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(
            poll_once(waiter.as_mut()).await,
            "stalled download must time out after idle limit"
        );
    }

    #[test]
    fn progress_is_throttled_but_always_reports_completion() {
        for (case, last, downloaded, total, expected) in [
            (
                "small chunk stays quiet",
                0,
                16 * 1024,
                Some(10 * 1024 * 1024),
                false,
            ),
            (
                "full step emits",
                0,
                PROGRESS_STEP,
                Some(10 * 1024 * 1024),
                true,
            ),
            (
                "one byte after step stays quiet",
                PROGRESS_STEP,
                PROGRESS_STEP + 1,
                Some(10 * 1024 * 1024),
                false,
            ),
            (
                "final chunk emits below step",
                9_999_000,
                10_000_000,
                Some(10_000_000),
                true,
            ),
            (
                "unknown length below step stays quiet",
                0,
                1024,
                None,
                false,
            ),
            ("unknown length at step emits", 0, PROGRESS_STEP, None, true),
        ] {
            assert_eq!(should_emit(last, downloaded, total), expected, "{case}");
        }
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "test without a runtime")]
    fn prefs_round_trip_and_default_auto_check_to_true() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(FILE_NAME);
        let default_prefs = Prefs::default();
        assert_eq!(
            json_file::read::<Prefs>(&path, "lost"),
            default_prefs,
            "missing file"
        );
        for raw in [
            "{}",
            "",
            "{",
            r#"{"auto_check":"yes"}"#,
            r#"{"skipped_version":123}"#,
        ] {
            std::fs::write(&path, raw).expect("write");
            assert_eq!(
                json_file::read::<Prefs>(&path, "lost"),
                default_prefs,
                "{raw:?}"
            );
        }

        std::fs::write(&path, r#"{"skipped_version":"0.4.0"}"#).expect("write");
        assert_eq!(
            json_file::read::<Prefs>(&path, "lost"),
            Prefs {
                auto_check: true,
                skipped_version: Some("0.4.0".to_owned()),
            },
            "partial JSON keeps auto_check default"
        );

        let saved = Prefs {
            auto_check: false,
            skipped_version: Some("0.5.0".to_owned()),
        };
        json_file::write(&path, &saved).expect("write");
        assert_eq!(json_file::read::<Prefs>(&path, "lost"), saved, "round-trip");
    }

    #[test]
    fn installing_slot_is_exclusive_and_empty_claim_does_not_wedge() {
        let mut inner = Inner::<()>::default();
        assert!(matches!(
            inner.claim_for_install(),
            Err(AppError::NoUpdatePending)
        ));
        assert!(matches!(inner.slot, Slot::Empty));

        assert_eq!(
            inner
                .finish_check(Ok(Some(((), info("0.4.0")))))
                .expect("parked"),
            None
        );
        assert_eq!(inner.snapshot().phase, Phase::Available);
        assert_eq!(inner.snapshot().tray_version(), Some("0.4.0"));

        let () = *inner.claim_for_install().expect("claimed");
        assert_eq!(inner.phase, Phase::Downloading);
        assert!(matches!(inner.begin_check(true), Err(AppError::UpdateBusy)));
        assert!(matches!(
            inner.claim_for_install(),
            Err(AppError::UpdateBusy)
        ));
        assert!(matches!(
            inner.finish_check(Ok(Some(((), info("0.5.0"))))),
            Err(AppError::UpdateBusy)
        ));
        assert!(matches!(
            inner.finish_check(Ok(None)),
            Err(AppError::UpdateBusy)
        ));
        assert!(matches!(
            inner.finish_check(Err("boom".to_owned())),
            Err(AppError::UpdateBusy)
        ));

        inner.restore_after_install_error(Some(Box::new(())), "net".to_owned());
        assert_eq!(inner.phase, Phase::Available);
        assert_eq!(inner.error.as_deref(), Some("net"));
        assert_eq!(inner.snapshot().tray_version(), Some("0.4.0"));

        let _ = inner.claim_for_install().expect("re-claimed");
        inner.restore_after_install_error(None, "panicked".to_owned());
        assert_eq!(inner.phase, Phase::Error);
        assert_eq!(inner.slot.info(), None);
        assert_eq!(inner.error.as_deref(), Some("panicked"));
        assert_eq!(inner.snapshot().tray_version(), None);
        assert!(matches!(inner.slot, Slot::Empty));
    }

    #[test]
    fn check_errors_and_up_to_date_follow_manual_vs_background_rules() {
        let mut inner = Inner::<()>::default();
        // Background check promoted to manual when user triggers check_for_update mid-flight.
        assert!(matches!(inner.begin_check(false), Ok(true)));
        assert!(matches!(inner.begin_check(true), Ok(false)));
        assert_eq!(
            inner.finish_check(Err("offline".to_owned())).expect("ok"),
            None,
            "manual join must promote background check instead of suppressing its error"
        );
        let promoted_err = inner.snapshot();
        assert_eq!(promoted_err.phase, Phase::Error);
        assert_eq!(promoted_err.error.as_deref(), Some("offline"));

        // Starting a new check clears the previous error.
        assert!(matches!(inner.begin_check(false), Ok(true)));
        assert_eq!(inner.phase, Phase::Checking);
        assert_eq!(inner.error, None);

        assert_eq!(
            inner
                .finish_check(Err("offline".to_owned()))
                .expect("ok")
                .as_deref(),
            Some("offline")
        );
        let bg_err = inner.snapshot();
        assert_eq!(bg_err.phase, Phase::Idle);
        assert_eq!(bg_err.error, None);
        assert_eq!(bg_err.tray_version(), None);

        assert_eq!(
            inner
                .finish_check(Ok(Some(((), info("0.4.0")))))
                .expect("ok"),
            None
        );
        let available = inner.snapshot();
        assert_eq!(available.phase, Phase::Available);
        assert_eq!(available.error, None);
        assert_eq!(available.tray_version(), Some("0.4.0"));

        assert!(matches!(inner.begin_check(true), Ok(true)));
        assert_eq!(
            inner.finish_check(Err("timeout".to_owned())).expect("ok"),
            None
        );
        let manual_recheck_err = inner.snapshot();
        assert_eq!(manual_recheck_err.phase, Phase::Available);
        assert_eq!(
            manual_recheck_err
                .update
                .as_ref()
                .map(|u| u.version.as_str()),
            Some("0.4.0")
        );
        assert_eq!(manual_recheck_err.error.as_deref(), Some("timeout"));
        assert_eq!(manual_recheck_err.tray_version(), Some("0.4.0"));

        assert!(matches!(inner.begin_check(false), Ok(true)));
        assert_eq!(
            inner
                .finish_check(Err("blip".to_owned()))
                .expect("ok")
                .as_deref(),
            Some("blip")
        );
        let bg_recheck_err = inner.snapshot();
        assert_eq!(bg_recheck_err.phase, Phase::Available);
        assert_eq!(bg_recheck_err.error, None);
        assert_eq!(bg_recheck_err.tray_version(), Some("0.4.0"));

        assert_eq!(inner.finish_check(Ok(None)).expect("ok"), None);
        let up_to_date = inner.snapshot();
        assert_eq!(up_to_date.phase, Phase::UpToDate);
        assert_eq!(up_to_date.update, None);
        assert_eq!(up_to_date.error, None);
        assert_eq!(up_to_date.tray_version(), None);
        assert!(matches!(inner.slot, Slot::Empty));
    }

    #[test]
    fn prefs_transitions_preserve_sibling_fields_and_update_tray_badge() {
        let mut inner = Inner::<()>::default();
        assert_eq!(inner.auto_check_prefs(true), None);
        assert_eq!(inner.skip_update_prefs(), None);
        assert_eq!(inner.clear_skipped_prefs(), None);

        let _ = inner
            .finish_check(Ok(Some(((), info("0.4.0")))))
            .expect("parked");
        assert_eq!(inner.snapshot().tray_version(), Some("0.4.0"));

        inner.prefs = inner.auto_check_prefs(false).expect("disable auto_check");
        assert!(!inner.prefs.auto_check);
        assert_eq!(inner.prefs.skipped_version, None);

        inner.prefs = inner
            .skip_update_prefs()
            .expect("skip preserves auto_check");
        assert!(!inner.prefs.auto_check);
        assert_eq!(inner.snapshot().tray_version(), None);
        assert_eq!(inner.skip_update_prefs(), None);

        inner.prefs = inner
            .auto_check_prefs(true)
            .expect("enable preserves skipped_version");
        assert!(inner.prefs.auto_check);
        assert_eq!(inner.prefs.skipped_version.as_deref(), Some("0.4.0"));

        inner.prefs = inner.auto_check_prefs(false).expect("disable again");
        let _ = inner
            .finish_check(Ok(Some(((), info("0.4.1")))))
            .expect("newer");
        assert_eq!(inner.snapshot().tray_version(), Some("0.4.1"));

        inner.prefs = inner
            .clear_skipped_prefs()
            .expect("clear preserves auto_check");
        assert!(!inner.prefs.auto_check);
        assert_eq!(inner.prefs.skipped_version, None);
        assert_eq!(inner.snapshot().tray_version(), Some("0.4.1"));
        assert_eq!(inner.clear_skipped_prefs(), None);
    }

    #[test]
    fn phase_serializes_with_expected_lowercase_names() {
        for (phase, expected) in [
            (Phase::Idle, "\"idle\""),
            (Phase::Checking, "\"checking\""),
            (Phase::Available, "\"available\""),
            (Phase::UpToDate, "\"uptodate\""),
            (Phase::Error, "\"error\""),
            (Phase::Downloading, "\"downloading\""),
            (Phase::Restarting, "\"restarting\""),
        ] {
            assert_eq!(serde_json::to_string(&phase).expect("json"), expected);
        }
    }
}
