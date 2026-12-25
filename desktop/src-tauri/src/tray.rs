//! The icon in the tray (menu bar on macOS) and its menu. Everything in it is in the window too:
//! some Linux desktops show no tray at all.

use std::panic::{AssertUnwindSafe, catch_unwind};

use sellerclaw_desktop_core::view::{Action, Screen};
use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Manager};

use crate::meaning::{self, Power};
use crate::shell::{self, Shell};
use crate::texts::Texts;
use crate::window;

const CHAT: &str = "chat";
const START: &str = "start";
const STOP: &str = "stop";
const OPEN: &str = "open";
pub const QUIT: &str = "quit";
pub const ICON: &str = "main";

pub struct Tray {
    icon: TrayIcon,
    shown: Option<Look>,
}

/// What of a screen is seen in the tray.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Look {
    here: bool,
    status: &'static str,
    items: Vec<Item>,
}

/// An entry of the menu: its id and the key of its text.
type Item = (&'static str, &'static str);

fn look(screen: &Screen, here: bool) -> Look {
    let mut items = vec![(CHAT, "tray.chat")];
    items.extend(meaning::power(screen).map(|power| match power {
        Power::Start => (START, "tray.start"),
        Power::Stop => (STOP, "tray.stop"),
    }));
    items.extend([(OPEN, "tray.open"), (QUIT, "tray.quit")]);
    Look { here, status: meaning::status(screen), items }
}

/// `None` where the desktop has no tray: the program is complete without it.
pub fn create(app: &AppHandle) -> Option<Tray> {
    // Without its system library the tray panics instead of failing.
    match catch_unwind(AssertUnwindSafe(|| build(app))) {
        Ok(Ok(icon)) => Some(Tray { icon, shown: None }),
        Ok(Err(error)) => {
            tracing::warn!(%error, "no tray");
            None
        }
        Err(_) => {
            tracing::warn!("no tray");
            None
        }
    }
}

fn build(app: &AppHandle) -> tauri::Result<TrayIcon> {
    let tray = TrayIconBuilder::with_id(ICON);
    let tray = if cfg!(target_os = "macos") {
        // Painted by the system to fit a light or a dark menu bar.
        tray.icon_templated(tauri::include_image!("icons/tray-mac.png"))
    } else {
        tray.icon(tauri::include_image!("icons/tray.png"))
    };
    let tray = tray
        // Windows opens the program with the left button and its menu with the right one.
        .show_menu_on_left_click(!cfg!(windows))
        .on_tray_icon_event(|tray, event| {
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
            let left = matches!(
                event,
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
            );
            if cfg!(windows) && left {
                window::show(tray.app_handle());
            }
        })
        .build(app)?;
    tray.set_visible(false)?;
    Ok(tray)
}

impl Tray {
    /// `here`: an agent is on this computer, so the program goes on without its window.
    pub fn show(&mut self, app: &AppHandle, texts: &Texts, screen: &Screen, here: bool) {
        let look = look(screen, here);
        if self.shown.as_ref() == Some(&look) {
            return;
        }
        if let Err(error) = self.draw(app, texts, &look) {
            tracing::warn!(%error, "the tray was not changed");
        }
        self.shown = Some(look);
    }

    fn draw(&self, app: &AppHandle, texts: &Texts, look: &Look) -> tauri::Result<()> {
        let status = texts.get(look.status);
        self.icon.set_menu(Some(menu(app, texts, status, &look.items)?))?;
        self.icon.set_tooltip(Some(status))?;
        self.icon.set_visible(look.here)
    }
}

fn menu(app: &AppHandle, texts: &Texts, status: &str, items: &[Item]) -> tauri::Result<Menu<tauri::Wry>> {
    let mut menu =
        MenuBuilder::new(app).item(&MenuItemBuilder::new(status).enabled(false).build(app)?).separator();
    for (id, text) in items {
        if *id == QUIT {
            menu = menu.separator();
        }
        menu = menu.text(*id, texts.get(text));
    }
    menu.build()
}

/// An entry of this menu, or Quit of the macOS menu bar.
pub fn pressed(app: &AppHandle, id: &str) {
    let act = |action| app.state::<Shell>().act(action);
    match id {
        CHAT => act(Action::Chat),
        START => act(Action::Start),
        STOP => act(Action::Stop),
        OPEN => window::show(app),
        QUIT => shell::quit(app),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use sellerclaw_desktop_core::view::{Phase, Plan};

    use super::*;

    fn ids(screen: &Screen) -> Vec<&'static str> {
        look(screen, true).items.iter().map(|(id, _)| *id).collect()
    }

    #[test]
    fn the_menu_follows_the_screen() {
        let home = Screen::Home {
            plan: Plan::Credits,
            plan_signed_out: false,
            autostart: true,
            keep_awake: true,
            updating: false,
            needs_bytes: None,
            doing: None,
        };
        assert_eq!(ids(&home), [CHAT, STOP, OPEN, QUIT]);
        assert_eq!(ids(&Screen::Stopped), [CHAT, START, OPEN, QUIT]);
        assert_eq!(ids(&Screen::Stopping), [CHAT, OPEN, QUIT]);
        assert_eq!(look(&home, true).status, "tray.working");
        assert_eq!(look(&Screen::SignedOut, true).status, "tray.attention");
    }

    #[test]
    fn a_running_download_does_not_touch_the_menu() {
        let at =
            |percent| Screen::Installing { phase: Phase::Download, done_bytes: 1, total_bytes: 2, percent };
        assert_eq!(look(&at(10), true), look(&at(11), true));
    }
}
