//! One notification when the owner is needed and the window is not on the screen.

use sellerclaw_desktop_core::view::Screen;
use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;

use crate::meaning;
use crate::texts::Texts;

#[derive(Default)]
pub struct Notices {
    /// What the owner knows already, from a notification or from the window.
    known: Option<&'static str>,
    installing: bool,
}

impl Notices {
    /// The notification for a new screen, by the key of its text, if it is worth one.
    pub fn next(&mut self, screen: &Screen, window_open: bool) -> Option<&'static str> {
        match screen {
            Screen::Installing { .. } => self.installing = true,
            Screen::Home { plan_signed_out, .. } | Screen::Details { plan_signed_out, .. } => {
                let installed = std::mem::take(&mut self.installing);
                if !plan_signed_out {
                    self.known = None;
                    return (installed && !window_open).then_some("notify.installed");
                }
            }
            _ => {}
        }
        // Another screen without a question does not mean the trouble is over: only Home does, when
        // it has none itself.
        let about = meaning::needs_owner(screen)?;
        let news = self.known != Some(about) && !window_open;
        self.known = Some(about);
        news.then_some(about)
    }
}

pub fn show(app: &AppHandle, texts: &Texts, about: &str) {
    if let Err(error) = app.notification().builder().title("SellerClaw").body(texts.get(about)).show() {
        tracing::warn!(%error, about, "no notification");
    }
}

#[cfg(test)]
mod tests {
    use sellerclaw_desktop_core::cloud::Block;
    use sellerclaw_desktop_core::view::{Phase, Plan};

    use super::*;

    const HOME: Screen = Screen::Home {
        plan: Plan::Credits,
        plan_signed_out: false,
        autostart: true,
        keep_awake: true,
        updating: false,
        needs_bytes: None,
        doing: None,
    };
    const PLAN_SIGNED_OUT: Screen = Screen::Home {
        plan: Plan::Chatgpt,
        plan_signed_out: true,
        autostart: true,
        keep_awake: true,
        updating: false,
        needs_bytes: None,
        doing: None,
    };
    const BLOCKED: Screen = Screen::Blocked { reason: Block::NoCredits };

    #[test]
    fn one_notification_per_trouble() {
        let mut notices = Notices::default();
        assert_eq!(notices.next(&Screen::Starting, false), None);
        assert_eq!(notices.next(&BLOCKED, false), Some("notify.blocked"));
        assert_eq!(notices.next(&Screen::Starting, false), None);
        assert_eq!(notices.next(&BLOCKED, false), None);
        assert_eq!(notices.next(&Screen::SignedOut, false), Some("notify.signed_out"));
        assert_eq!(notices.next(&HOME, false), None);
        assert_eq!(notices.next(&BLOCKED, false), Some("notify.blocked"));
    }

    #[test]
    fn a_plan_that_waits_for_a_sign_in_is_told_once() {
        let mut notices = Notices::default();
        assert_eq!(notices.next(&HOME, false), None);
        assert_eq!(notices.next(&PLAN_SIGNED_OUT, false), Some("notify.plan_signed_out"));
        assert_eq!(notices.next(&PLAN_SIGNED_OUT, false), None);
        assert_eq!(notices.next(&Screen::Starting, false), None);
        assert_eq!(notices.next(&PLAN_SIGNED_OUT, false), None);
        // Settled, and some weeks later again.
        assert_eq!(notices.next(&HOME, false), None);
        assert_eq!(notices.next(&PLAN_SIGNED_OUT, false), Some("notify.plan_signed_out"));
    }

    #[test]
    fn what_was_seen_in_the_window_is_not_repeated() {
        let mut notices = Notices::default();
        assert_eq!(notices.next(&BLOCKED, true), None);
        assert_eq!(notices.next(&BLOCKED, false), None);
    }

    #[test]
    fn the_end_of_a_long_installation_is_told_once() {
        let installing =
            Screen::Installing { phase: Phase::Start, done_bytes: 0, total_bytes: 0, percent: 92 };
        let mut notices = Notices::default();
        for (screen, told) in
            [(&installing, None), (&Screen::Moving, None), (&HOME, Some("notify.installed"))]
        {
            assert_eq!(notices.next(screen, false), told);
        }
        assert_eq!(notices.next(&HOME, false), None);

        notices.next(&installing, true);
        assert_eq!(notices.next(&HOME, true), None);
        assert_eq!(notices.next(&HOME, false), None);
    }
}
