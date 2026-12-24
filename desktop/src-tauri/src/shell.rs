//! Between the core and the window: starts the work, shows what it says, and ends the program.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use sellerclaw_desktop_core::config::Config;
use sellerclaw_desktop_core::saved::Stage;
use sellerclaw_desktop_core::system::System;
use sellerclaw_desktop_core::view::{Action, Screen, View};
use sellerclaw_desktop_core::{flow, real};
use tauri::async_runtime::spawn;
use tauri::{App, AppHandle, Emitter, Manager, Url};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};

use crate::meaning;
use crate::notices::{self, Notices};
use crate::texts::Texts;
use crate::tray::{self, Tray};
use crate::window;

/// A download reports itself far more often than anyone can see.
const PACE: Duration = Duration::from_millis(100);
/// The agent has half a minute to say goodbye, its engine takes a little more.
const LEAVE_WITHIN: Duration = Duration::from_secs(75);
/// The core looks for a quiet moment of the agent, then stops it and its engine: three minutes at the
/// most. After that the agent is busy.
const MAKES_WAY_WITHIN: Duration = Duration::from_secs(5 * 60);

pub struct Shell {
    actions: mpsc::UnboundedSender<Action>,
    view: watch::Receiver<View>,
    system: Arc<dyn System>,
    /// An agent is on this computer or on its way here.
    here: AtomicBool,
    leaving: AtomicBool,
    /// Turns to `true` when the core has done everything, the last of it being to stop the agent.
    ended: watch::Receiver<bool>,
}

impl Shell {
    pub fn view(&self) -> View {
        self.view.borrow().clone()
    }

    pub fn act(&self, action: Action) {
        // Nobody listens any more: the program is on its way out.
        let _ = self.actions.send(action);
    }

    pub fn open(&self, url: &Url) -> std::io::Result<()> {
        self.system.open_url(url.as_str())
    }

    /// Asks the core to stop the agent for the program's own update. `false`: the agent has work, it
    /// goes on as if nothing was asked.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    pub async fn make_way(&self) -> bool {
        make_way(&self.actions, self.view.clone()).await
    }

    /// Whether an agent is here now, by the screen that is shown now.
    fn here(&self) -> bool {
        if let Some(here) = meaning::here(&self.view.borrow().screen) {
            self.here.store(here, Ordering::Relaxed);
        }
        self.here.load(Ordering::Relaxed)
    }
}

pub fn start(app: &App, config: Config, hidden: bool) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(any(windows, target_os = "macos"))]
    let home = config.home.clone();
    let parts = real::parts(config, &app.package_info().version.to_string());
    let here = parts.store.load().stage == Stage::Installed;
    let system = parts.system.clone();
    let (program, work) = flow::program(parts);
    let (end, ended) = watch::channel(false);

    let app = app.handle();
    app.manage(Shell {
        actions: program.actions,
        view: program.view.clone(),
        system,
        here: AtomicBool::new(here),
        leaving: AtomicBool::new(false),
        ended,
    });
    let texts = Texts::load(app);
    #[cfg(target_os = "macos")]
    app.set_menu(crate::menu_bar::build(app, &texts)?)?;
    window::in_dock(app, !hidden);
    if !hidden {
        window::create(app)?;
    }
    let opener = app.clone();
    app.notification().on_action(move |_| window::show(&opener))?;

    #[cfg(unix)]
    match signals() {
        Ok(signal) => {
            let app = app.clone();
            spawn(async move {
                signal.await;
                quit(&app);
            });
        }
        Err(error) => tracing::warn!(%error, "a signal will end the program under the agent"),
    }
    spawn(show(app.clone(), texts, tray::create(app), program.view));
    spawn(pane(app.clone(), program.pane.subscribe()));
    #[cfg(any(windows, target_os = "macos"))]
    spawn(crate::updates::run(app.clone(), home));

    let app = app.clone();
    spawn(async move {
        let done = spawn(work).await;
        if let Err(error) = &done {
            tracing::error!(%error, "the program broke");
        }
        end.send_replace(true);
        app.exit(i32::from(done.is_err()));
    });
    Ok(())
}

/// The package manager ends the program this way before it removes it, a terminal with Ctrl+C.
#[cfg(unix)]
fn signals() -> std::io::Result<impl Future<Output = ()> + Send> {
    use tokio::signal::unix::{SignalKind, signal};

    // They are heard from here on, not only once somebody waits for them.
    let _runtime = tauri::async_runtime::handle().inner().enter();
    let (mut terminate, mut interrupt) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        tracing::info!("told to leave by a signal");
    })
}

/// The core answers with [`Screen::Updating`] as soon as the agent is stopped.
async fn make_way(actions: &mpsc::UnboundedSender<Action>, mut view: watch::Receiver<View>) -> bool {
    let _ = actions.send(Action::MakeWay);
    let stopped = view.wait_for(|view| view.screen == Screen::Updating);
    matches!(timeout(MAKES_WAY_WITHIN, stopped).await, Ok(Ok(_)))
}

/// Every new screen: to the window, to the tray and, when the window is closed, to a notification.
async fn show(app: AppHandle, texts: Texts, mut tray: Option<Tray>, view: watch::Receiver<View>) {
    let mut notices = Notices::default();
    paced(view, |view| {
        if let Err(error) = app.emit("view", view) {
            tracing::warn!(%error, "the window did not get a screen");
        }
        let here = app.state::<Shell>().here();
        if let Some(tray) = &mut tray {
            tray.show(&app, &texts, &view.screen, here);
        }
        if let Some(about) = notices.next(&view.screen, window::is_open(&app)) {
            notices::show(&app, &texts, about);
        }
    })
    .await;
}

/// Shows the first value and then the changes, at most one per [`PACE`]. The last one is never lost.
async fn paced<T: Clone + Send + Sync>(mut values: watch::Receiver<T>, mut show: impl FnMut(&T)) {
    values.mark_changed();
    while values.changed().await.is_ok() {
        let value = values.borrow_and_update().clone();
        show(&value);
        sleep(PACE).await;
    }
}

/// Claude Code's own window, byte for byte. What goes through here is never logged.
async fn pane(app: AppHandle, mut bytes: broadcast::Receiver<Vec<u8>>) {
    loop {
        match bytes.recv().await {
            Ok(bytes) => {
                if let Err(error) = app.emit("pane", BASE64_STANDARD.encode(bytes)) {
                    tracing::warn!(%error, "the window did not get a part of the pane");
                }
            }
            Err(RecvError::Lagged(missed)) => tracing::warn!(missed, "the pane is behind"),
            Err(RecvError::Closed) => return,
        }
    }
}

/// The owner closed the window: the agent works on without it, and without an agent there is
/// nothing left to do.
pub fn close(app: &AppHandle) {
    if app.state::<Shell>().here() {
        window::hide(app);
    } else {
        quit(app);
    }
}

/// From here on the program may end without stopping the agent. `false`: it is ending already.
pub fn leave(app: &AppHandle) -> bool {
    !app.state::<Shell>().leaving.swap(true, Ordering::Relaxed)
}

/// Stops the agent and leaves. The window is gone at once, the tray says what is still going on.
pub fn quit(app: &AppHandle) {
    if !leave(app) {
        return;
    }
    window::hide(app);
    app.state::<Shell>().act(Action::Quit);
    let app = app.clone();
    spawn(async move {
        sleep(LEAVE_WITHIN).await;
        tracing::warn!("the agent did not stop in time");
        app.exit(0);
    });
}

/// The system ends the program without asking (Quit in the Dock, a logout): the agent is stopped
/// before this returns.
pub fn ending(app: &AppHandle) {
    if !leave(app) {
        return;
    }
    window::hide(app);
    let shell = app.state::<Shell>();
    shell.act(Action::Quit);
    let mut ended = shell.ended.clone();
    let stopped = async move { timeout(LEAVE_WITHIN, ended.wait_for(|ended| *ended)).await.is_ok() };
    if !tauri::async_runtime::block_on(stopped) {
        tracing::warn!("the agent did not stop in time");
    }
}

#[cfg(test)]
mod tests {
    use sellerclaw_desktop_core::view::Os;
    use tokio::time::Instant;

    use super::*;

    /// A signal nobody hears would end the tests here.
    #[cfg(unix)]
    #[test]
    fn a_signal_is_heard_and_does_not_end_the_program() {
        for name in ["-TERM", "-INT"] {
            let signal = signals().unwrap();
            let me = std::process::id().to_string();
            assert!(std::process::Command::new("kill").args([name, &me]).status().unwrap().success());
            let heard = async { timeout(Duration::from_secs(5), signal).await };
            assert!(tauri::async_runtime::block_on(heard).is_ok(), "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_core_makes_way_or_the_agent_is_busy() {
        let view = |screen| View { os: Os::HERE, version: String::new(), screen };
        let (actions, mut core) = mpsc::unbounded_channel();
        let (shown, seen) = watch::channel(view(Screen::Offline));
        let busy = async {
            let asked = Instant::now();
            assert!(!make_way(&actions, seen.clone()).await);
            asked.elapsed()
        };
        assert_eq!(busy.await, MAKES_WAY_WITHIN);
        assert_eq!(core.try_recv().unwrap(), Action::MakeWay);

        let stop = async {
            assert_eq!(core.recv().await, Some(Action::MakeWay));
            sleep(Duration::from_secs(100)).await;
            shown.send(view(Screen::Updating)).unwrap();
        };
        let (free, ()) = tokio::join!(make_way(&actions, seen.clone()), stop);
        assert!(free);
        shown.send(view(Screen::Offline)).unwrap();
        drop(shown);
        assert!(!make_way(&actions, seen).await, "the core has left");
    }

    #[tokio::test(start_paused = true)]
    async fn a_flood_of_screens_is_thinned_and_the_last_one_arrives() {
        let (sender, values) = watch::channel(0_u32);
        let began = Instant::now();
        let feed = async move {
            for value in 1..=100 {
                sender.send(value).unwrap();
                sleep(Duration::from_millis(3)).await;
            }
            // The last change waits for its turn and is still shown.
            sleep(PACE).await;
        };
        let mut seen = Vec::new();
        tokio::join!(feed, paced(values, |value| seen.push((began.elapsed().as_millis(), *value))));
        assert_eq!(seen.first().unwrap().1, 1);
        assert_eq!(seen.last().unwrap().1, 100);
        assert!(seen.len() <= 5, "{seen:?}");
    }
}
