//! What a screen means outside the window: in the tray, in a notification, for a window being closed
//! and for an update. Texts are named by their keys in `ui/i18n`.

use sellerclaw_desktop_core::view::{Os, ReportState, Said, Screen};

/// The first line of the menu in the tray.
pub fn status(screen: &Screen) -> &'static str {
    match screen {
        Screen::Home { updating: true, .. } => "home.updating_title",
        // The agent waits until the owner signs in to the plan again.
        Screen::Home { plan_signed_out: true, .. }
        | Screen::Brain { plan_signed_out: true, .. }
        | Screen::Details { online: true, plan_signed_out: true, .. } => "tray.attention",
        Screen::Home { .. }
        | Screen::Details { online: true, .. }
        | Screen::Found
        | Screen::Brain { .. }
        | Screen::Chatgpt { .. }
        | Screen::Claude
        | Screen::PlanFailed { .. } => "tray.working",
        Screen::Looking => "looking.wait",
        Screen::Welcome { .. } | Screen::Installing { .. } => "tray.setting_up",
        Screen::Moving => "moving.title",
        Screen::Offline | Screen::Details { online: false, .. } | Screen::NoInternet { .. } => {
            "offline.title"
        }
        Screen::Starting => "starting.title",
        Screen::Stopping => "stopping.title",
        Screen::Stopped => "tray.stopped",
        Screen::Standby => "tray.cloud",
        Screen::Elsewhere => "elsewhere.title",
        Screen::Web => "web.title",
        Screen::Removing => "removing.title",
        Screen::Removed => "removed.title",
        Screen::Updating => "updating.title",
        Screen::Permission { .. }
        | Screen::Denied
        | Screen::Restart
        | Screen::Signin { .. }
        | Screen::Expired { .. }
        | Screen::Cloud
        | Screen::SignedOut
        | Screen::Blocked { .. }
        | Screen::Virt
        | Screen::Disk { .. }
        | Screen::Memory { .. }
        | Screen::Old
        | Screen::Processor
        | Screen::Account
        | Screen::Download
        | Screen::Applications
        | Screen::Failed { .. }
        | Screen::Remove { .. }
        | Screen::Movefail => "tray.attention",
    }
}

/// Start or Stop in the tray, on the screens where the core listens to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Start,
    Stop,
}

pub fn power(screen: &Screen) -> Option<Power> {
    match screen {
        Screen::Home { updating: false, .. } | Screen::Offline | Screen::Details { .. } => Some(Power::Stop),
        Screen::Stopped => Some(Power::Start),
        _ => None,
    }
}

/// Whether an agent is on this computer or on its way here. `None`: this screen does not tell, it
/// stays as it was.
pub fn here(screen: &Screen) -> Option<bool> {
    match screen {
        Screen::Installing { .. }
        | Screen::Moving
        | Screen::Home { .. }
        | Screen::Offline
        | Screen::Details { .. }
        | Screen::Starting
        | Screen::Stopped => Some(true),
        Screen::Welcome { .. } | Screen::Found | Screen::Removed => Some(false),
        _ => None,
    }
}

/// The notification of a screen nobody gets past without the owner.
pub fn needs_owner(screen: &Screen) -> Option<&'static str> {
    Some(match screen {
        Screen::SignedOut => "notify.signed_out",
        Screen::Blocked { .. } => "notify.blocked",
        Screen::Home { plan_signed_out: true, .. } | Screen::Details { plan_signed_out: true, .. } => {
            "notify.plan_signed_out"
        }
        Screen::Failed { removal: true, .. } => "notify.remove_failed",
        Screen::Failed { .. } => "notify.failed",
        Screen::Movefail => "notify.movefail",
        Screen::Elsewhere => "notify.elsewhere",
        Screen::Disk { .. } => "disk.title_plain",
        Screen::Account => "account.title",
        Screen::Processor => "processor.title",
        Screen::Virt => "virt.title",
        Screen::Applications => "applications.title",
        Screen::Old => match Os::HERE {
            Os::Mac => "old.mac.title",
            Os::Win => "old.win.title",
            Os::Linux => "old.linux.title",
        },
        Screen::Permission { .. } => "permission.title",
        Screen::Restart => "restart.title",
        Screen::Signin { .. } => "signin.title",
        _ => return None,
    })
}

/// Nothing is being done that a restart of the program would break off.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn at_rest(screen: &Screen) -> bool {
    matches!(
        screen,
        Screen::Home { updating: false, .. }
            | Screen::Offline
            | Screen::Stopped
            | Screen::Standby
            | Screen::Elsewhere
            | Screen::SignedOut
            | Screen::Blocked { .. }
            | Screen::Details {
                said: Said::Nothing | Said::Saved | Said::NotSaved | Said::Sent | Said::NotSent,
                ..
            }
            | Screen::Failed { report: ReportState::None | ReportState::Sent | ReportState::NotSent, .. }
    )
}

#[cfg(test)]
mod tests {
    use sellerclaw_desktop_core::cloud::Block;
    use sellerclaw_desktop_core::view::{Newer, Phase, Plan};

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
    const UPDATING: Screen = Screen::Home {
        plan: Plan::Credits,
        plan_signed_out: false,
        autostart: true,
        keep_awake: true,
        updating: true,
        needs_bytes: None,
        doing: None,
    };
    const DETAILS: Screen = Screen::Details {
        online: true,
        plan: Plan::Credits,
        plan_signed_out: false,
        doing: None,
        details: None,
        old: false,
        newer: Newer::Unknown,
        needs_bytes: None,
        said: Said::Nothing,
        folder: None,
    };
    const INSTALLING: Screen =
        Screen::Installing { phase: Phase::Download, done_bytes: 1, total_bytes: 2, percent: 39 };

    #[test]
    fn every_text_is_there() {
        let words: std::collections::HashMap<String, String> =
            serde_json::from_str(include_str!("../../ui/i18n/en.json")).unwrap();
        let blocked = Screen::Blocked { reason: Block::NoPlan };
        let failed = Screen::Failed { removal: false, report: ReportState::None };
        let not_removed = Screen::Failed { removal: true, report: ReportState::None };
        let disk = Screen::Disk { need_bytes: 2, free_bytes: 1 };
        let signin = Screen::Signin { code: None, cancel: false };
        for screen in [
            HOME,
            PLAN_SIGNED_OUT,
            UPDATING,
            INSTALLING,
            Screen::Looking,
            Screen::Moving,
            Screen::Offline,
            Screen::Starting,
            Screen::Stopping,
            Screen::Stopped,
            Screen::Standby,
            Screen::Elsewhere,
            Screen::Web,
            Screen::Remove { freed_bytes: None },
            Screen::Removing,
            Screen::Removed,
            Screen::SignedOut,
            blocked,
            failed,
            not_removed,
            disk,
            signin,
            Screen::Account,
            Screen::Virt,
            Screen::Old,
            Screen::Processor,
            Screen::Permission { stops_others: false },
            Screen::Restart,
            Screen::Applications,
            Screen::Movefail,
            Screen::Updating,
        ] {
            let used = [Some(status(&screen)), needs_owner(&screen)];
            for key in used.into_iter().flatten() {
                let text = words.get(key).unwrap_or_else(|| panic!("{screen:?}: no {key}"));
                assert!(!text.contains('{'), "{key} has a gap to fill: {text}");
            }
        }
        for key in ["tray.chat", "tray.start", "tray.stop", "tray.open", "tray.quit", "notify.installed"] {
            assert!(words.contains_key(key), "no {key}");
        }
    }

    #[test]
    fn start_and_stop_are_offered_where_they_work() {
        assert_eq!(power(&HOME), Some(Power::Stop));
        assert_eq!(power(&PLAN_SIGNED_OUT), Some(Power::Stop));
        assert_eq!(power(&Screen::Offline), Some(Power::Stop));
        assert_eq!(power(&Screen::Stopped), Some(Power::Start));
        for screen in
            [INSTALLING, UPDATING, Screen::Standby, Screen::Stopping, Screen::Claude, Screen::Updating]
        {
            assert_eq!(power(&screen), None, "{screen:?}");
        }
    }

    #[test]
    fn what_waits_for_the_owner_is_told() {
        let not_removed = Screen::Failed { removal: true, report: ReportState::None };
        for (screen, notification) in [
            (PLAN_SIGNED_OUT, "notify.plan_signed_out"),
            (not_removed, "notify.remove_failed"),
            (Screen::Movefail, "notify.movefail"),
            (Screen::Applications, "applications.title"),
        ] {
            assert_eq!(needs_owner(&screen), Some(notification));
            assert_eq!(status(&screen), "tray.attention", "{screen:?}");
        }
        assert_eq!(needs_owner(&HOME), None);
        assert_eq!(needs_owner(&Screen::Updating), None);
        assert_eq!(status(&Screen::Remove { freed_bytes: None }), "tray.attention", "only asked so far");
        assert_eq!(status(&Screen::Brain { plan: Plan::Claude, plan_signed_out: true }), "tray.attention");
    }

    #[test]
    fn a_side_question_does_not_change_what_is_here() {
        for screen in [INSTALLING, HOME, Screen::Stopped] {
            assert_eq!(here(&screen), Some(true), "{screen:?}");
        }
        assert_eq!(here(&Screen::Removed), Some(false));
        for screen in
            [Screen::Account, Screen::Signin { code: None, cancel: false }, Screen::Standby, Screen::Web]
        {
            assert_eq!(here(&screen), None, "{screen:?}");
        }
    }

    /// Whoever looks at the details looks at the same agent.
    #[test]
    fn the_details_mean_what_home_and_offline_mean() {
        let details = |online, plan_signed_out, said| {
            let mut screen = DETAILS;
            let Screen::Details { online: on, plan_signed_out: out, said: last, .. } = &mut screen else {
                unreachable!()
            };
            (*on, *out, *last) = (online, plan_signed_out, said);
            screen
        };
        for (same, screen) in [
            (HOME, details(true, false, Said::Nothing)),
            (PLAN_SIGNED_OUT, details(true, true, Said::Sent)),
            (Screen::Offline, details(false, false, Said::NotSaved)),
        ] {
            assert_eq!(status(&screen), status(&same));
            assert_eq!(power(&screen), power(&same));
            assert_eq!(here(&screen), here(&same));
            assert_eq!(needs_owner(&screen), needs_owner(&same));
            assert!(at_rest(&screen));
        }
        for said in [Said::Saving, Said::Sending] {
            assert!(!at_rest(&details(true, false, said)));
        }
    }

    #[test]
    fn an_update_waits_for_the_work_to_end() {
        assert!(at_rest(&HOME));
        assert!(at_rest(&Screen::Blocked { reason: Block::NoCredits }));
        for screen in [
            INSTALLING,
            UPDATING,
            Screen::Moving,
            Screen::Removing,
            Screen::Claude,
            Screen::Looking,
            Screen::Updating,
        ] {
            assert!(!at_rest(&screen), "{screen:?}");
        }
        assert!(!at_rest(&Screen::Failed { removal: false, report: ReportState::Sending }));
    }
}
