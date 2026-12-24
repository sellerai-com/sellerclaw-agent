//! The window and the tray of SellerClaw for Mac, Windows and Linux. What happens is decided in the
//! core (`sellerclaw_desktop_core::flow`); here it is shown, and presses are passed on.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;
use std::time::Duration;

use sellerclaw_desktop_core::config::Config;
use sellerclaw_desktop_core::engine::wsl::elevated_main;
use sellerclaw_desktop_core::{flow, real};
use tauri::{Env, Manager, RunEvent, WindowEvent, async_runtime};
use tokio::time::timeout;

mod commands;
mod journal;
mod meaning;
#[cfg(target_os = "macos")]
mod menu_bar;
mod notices;
mod shell;
mod texts;
mod tray;
#[cfg(any(windows, target_os = "macos"))]
mod updates;
mod window;

/// Given by autostart: the agent works, nobody asked for the window.
const BACKGROUND: &str = "--background";
/// Given by the uninstaller on Windows, after it closed the running program.
const UNINSTALL: &str = "--uninstall";
/// With [`UNINSTALL`]: the owner wants everything gone, not only the program.
const DELETE_DATA: &str = "--delete-data";
/// The uninstaller waits for as long as this program runs.
const UNINSTALL_WITHIN: Duration = Duration::from_secs(3 * 60);

fn main() -> ExitCode {
    // Windows started this copy as administrator: it installs and does nothing else. 3010, its word
    // for a restart, does not fit into an `ExitCode`.
    if let Some(code) = elevated_main() {
        std::process::exit(code);
    }

    // WebKitGTK shows an empty window with some graphics drivers (NVIDIA's above all) when it draws
    // through DMA-BUF. This window has nothing to draw fast.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        // SAFETY: the first thing the program does, no other thread exists yet.
        unsafe { std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1") };
    }

    let context = tauri::generate_context!();
    let mut config = Config::from_env();
    journal::open(&config.home);
    if config.resources.is_none() {
        config.resources = tauri::utils::platform::resource_dir(context.package_info(), &Env::default()).ok();
    }
    let given = |option: &str| std::env::args_os().any(|arg| arg == option);
    if given(UNINSTALL) {
        return uninstall(config, &context.package_info().version.to_string(), given(DELETE_DATA));
    }
    let hidden = given(BACKGROUND);
    #[cfg(any(windows, target_os = "macos"))]
    let hidden = updates::just_done(&config.home) || hidden;

    let app = tauri::Builder::default()
        // First: a second start ends inside it, before anything else of it begins.
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == BACKGROUND) {
                window::show(app);
            }
        }))
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![
            commands::view,
            commands::act,
            commands::copy,
            commands::open_link
        ])
        .on_menu_event(|app, event| tray::pressed(app, event.id().as_ref()))
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                shell::close(window.app_handle());
            }
            WindowEvent::ThemeChanged(theme) => window::paint(window, *theme),
            _ => {}
        })
        .setup(move |app| shell::start(app, config, hidden))
        .build(context);
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            tracing::error!(%error, "the program did not start");
            return ExitCode::FAILURE;
        }
    };
    app.run(|app, event| match event {
        // The window was taken away, not closed: leave properly.
        RunEvent::ExitRequested { code: None, api, .. } => {
            api.prevent_exit();
            shell::quit(app);
        }
        RunEvent::Exit => shell::ending(app),
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => window::show(app),
        _ => {}
    });
    ExitCode::SUCCESS
}

/// Without a window: the uninstaller has asked the owner already. It reads the exit code, and only 0
/// lets it go on by itself.
fn uninstall(config: Config, version: &str, data: bool) -> ExitCode {
    tracing::info!(data, "the uninstaller");
    let work = async { timeout(UNINSTALL_WITHIN, flow::uninstall(real::parts(config, version), data)).await };
    match async_runtime::block_on(work) {
        Ok(true) => ExitCode::SUCCESS,
        done => {
            tracing::error!(data, in_time = done.is_ok(), "the agent was not taken off this computer");
            ExitCode::FAILURE
        }
    }
}
