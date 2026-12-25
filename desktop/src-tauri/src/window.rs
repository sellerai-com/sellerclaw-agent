//! The one window. Closed, it is only hidden: a sign-in at Claude goes on in it. Started with the
//! computer, the program has no window until it is asked for: that saves half of its memory.

use std::sync::atomic::{AtomicBool, Ordering};

use sellerclaw_desktop_core::view::{Action, Screen};
use tauri::async_runtime::spawn;
use tauri::webview::PageLoadEvent;
use tauri::window::Color;
use tauri::{AppHandle, Manager, Theme, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window};

use crate::shell::Shell;

const LABEL: &str = "main";
const WIDTH: f64 = 440.0;
const HEIGHT: f64 = 640.0;

/// `--bg` of `ui/app.css`: what is seen before the page is drawn.
fn background(theme: Theme) -> Color {
    match theme {
        Theme::Light => Color(255, 255, 255, 255),
        _ => Color(19, 22, 25, 255),
    }
}

/// Shows itself once the page is drawn.
pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let to_show = AtomicBool::new(true);
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::default())
        .title("SellerClaw")
        .inner_size(WIDTH, HEIGHT)
        .resizable(false)
        .maximizable(false)
        .prevent_overflow()
        .center()
        .visible(false)
        .on_navigation(ours)
        .on_page_load(move |window, load| {
            if load.event() == PageLoadEvent::Finished && to_show.swap(false, Ordering::Relaxed) {
                show(window.app_handle());
            }
        })
        .build()?;
    window.set_background_color(Some(background(window.theme()?)))
}

/// The page never leaves for another one; links open in the browser.
fn ours(url: &Url) -> bool {
    url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost")
}

fn get(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(LABEL)
}

pub fn show(app: &AppHandle) {
    let Some(window) = get(app) else {
        let app = app.clone();
        // Windows cannot make a window in the middle of an event.
        spawn(async move {
            if let Err(error) = create(&app) {
                tracing::error!(%error, "no window");
            }
        });
        return;
    };
    in_dock(app, true);
    if let Err(error) = window.show().and_then(|()| window.unminimize()).and_then(|()| window.set_focus()) {
        tracing::warn!(%error, "the window did not open");
    }
}

pub fn hide(app: &AppHandle) {
    let Some(window) = get(app) else { return };
    if let Err(error) = window.hide() {
        tracing::warn!(%error, "the window did not close");
    }
    in_dock(app, false);
    // Nobody reads the details any more, so the agent is not asked for them either.
    let shell = app.state::<Shell>();
    if matches!(shell.view().screen, Screen::Details { .. }) {
        shell.act(Action::Back);
    }
}

/// Whether the owner has it before the eyes. A minimized window is visible to Windows and to Linux.
pub fn is_open(app: &AppHandle) -> bool {
    get(app).is_some_and(|window| {
        window.is_visible().unwrap_or(false)
            && !window.is_minimized().unwrap_or(false)
            // Wayland does not tell a program that its window was minimized, only that it is not the
            // one in use.
            && (cfg!(not(target_os = "linux")) || window.is_focused().unwrap_or(true))
    })
}

/// The computer changed between light and dark.
pub fn paint(window: &Window, theme: Theme) {
    if let Err(error) = window.set_background_color(Some(background(theme))) {
        tracing::warn!(%error, "the window kept its background");
    }
}

/// Without a window the program is only in the menu bar, like others that work unseen.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn in_dock(app: &AppHandle, on: bool) {
    #[cfg(target_os = "macos")]
    {
        use tauri::ActivationPolicy::{Accessory, Regular};
        if let Err(error) = app.set_activation_policy(if on { Regular } else { Accessory }) {
            tracing::warn!(%error, "the Dock icon");
        }
    }
}
