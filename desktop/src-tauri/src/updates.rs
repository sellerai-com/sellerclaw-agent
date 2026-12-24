//! Updates of the program itself on Windows and macOS. The agent's own updates belong to the core.
//!
//! The core stops the agent first, in a moment when it has nothing to do, and the new program starts
//! it. On Windows the engine ends with this program. On macOS the machine would live on, but a new
//! program may bring a new one, and then the agent would be torn from its work.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sellerclaw_desktop_core::view::{Action, Screen};
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::UpdaterExt;
use tokio::time::sleep;

use crate::meaning;
use crate::shell::{self, Shell};
use crate::{tray, window};

const FIRST: Duration = Duration::from_secs(3 * 60);
const EVERY: Duration = Duration::from_secs(12 * 60 * 60);
const LOOK_EVERY: Duration = Duration::from_secs(30);

/// What `tauri.conf.json` holds until the release has its own key.
const NO_KEY: &str = "REPLACE_WITH_THE_UPDATER_PUBLIC_KEY";

/// Left for the next start: the program was closed by its own update, so the window stays closed.
const DONE: &str = "updated";

pub fn just_done(home: &Path) -> bool {
    fs::remove_file(home.join(DONE)).is_ok()
}

/// Looks for a new version now and then for as long as the program runs.
pub async fn run(app: AppHandle, home: PathBuf) {
    let config = &app.config().plugins.0;
    let key = config.get("updater").and_then(|updater| updater["pubkey"].as_str()).unwrap_or_default();
    if key.is_empty() || key == NO_KEY {
        tracing::info!("no updates: this build has no key for them");
        return;
    }
    if !replaceable() {
        tracing::warn!("no updates: the folder of the program is not ours to change");
        return;
    }
    if let Err(error) = app.plugin(tauri_plugin_updater::Builder::new().build()) {
        tracing::error!(%error, "no updates");
        return;
    }
    let mut wait = FIRST;
    loop {
        sleep(wait).await;
        wait = EVERY;
        if let Err(error) = update(&app, &home).await {
            tracing::warn!(%error, "the program was not updated");
        }
    }
}

async fn update(app: &AppHandle, home: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    unseen(app).await;
    // Windows keeps the icon of a program that is gone. What the plugin does here by itself takes more
    // than the icon, and this program has to work on when the installer does not start.
    let tray = app.clone();
    let updater = app.updater_builder().on_before_exit(move || {
        if let Some(Err(error)) = tray.tray_by_id(tray::ICON).map(|icon| icon.set_visible(false)) {
            tracing::warn!(%error, "the icon stays in the tray");
        }
    });
    let Some(update) = updater.build()?.check().await? else { return Ok(()) };
    tracing::info!(version = %update.version, "a new version of the program");
    let bytes = update.download(|_, _| {}, || {}).await?;
    free(app).await;
    let marked = fs::write(home.join(DONE), "").map_err(tauri_plugin_updater::Error::from);
    // Windows: does not come back, the installer opens the new program.
    if let Err(error) = marked.and_then(|()| update.install(bytes)) {
        just_done(home);
        // The agent was stopped for nothing: the core starts it again.
        app.state::<Shell>().act(Action::Next);
        return Err(error.into());
    }
    shell::leave(app);
    app.restart()
}

/// Waits until this program may be replaced; a busy agent is asked again every few minutes. It is
/// stopped then: on Windows it ends with the program, and on a Mac the new one may bring another engine
/// and would take the old one down under whatever the agent does.
async fn free(app: &AppHandle) {
    loop {
        unseen(app).await;
        if app.state::<Shell>().make_way().await {
            return;
        }
        tracing::info!("the agent is busy, the new version waits");
    }
}

/// Waits until nobody looks at the window and nothing would be broken off.
async fn unseen(app: &AppHandle) {
    loop {
        let screen = app.state::<Shell>().view().screen;
        // `Updating`: the agent was stopped after all, a moment after we gave up waiting for it.
        if screen == Screen::Updating || (!window::is_open(app) && meaning::at_rest(&screen)) {
            return;
        }
        sleep(LOOK_EVERY).await;
    }
}

/// On macOS the system would ask for an administrator's password out of nowhere when the program lies
/// in a folder of somebody else, or was opened right from the downloaded image.
fn replaceable() -> bool {
    if cfg!(windows) {
        return true;
    }
    let Ok(program) = std::env::current_exe() else { return false };
    // SellerClaw.app/Contents/MacOS/sellerclaw-desktop
    let Some(folder) = program.ancestors().nth(4) else { return false };
    let probe = folder.join(format!(".sellerclaw-{}", std::process::id()));
    fs::create_dir(&probe).and_then(|()| fs::remove_dir(&probe)).is_ok()
}
