//! What happens after what. One task owns the state: it shows a screen, does the work of the step
//! and listens to the owner meanwhile. Every step looks at what is already done before doing it, so
//! a closed program, a restart or a lost connection continue where they stopped.

use std::future::Future;
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::sleep;

use crate::agent::{Agent, AgentError, Thinking};
use crate::cloud::{Cloud, CloudError};
use crate::config::{Config, MORE_DISK_BYTES};
use crate::engine::{Check, Engine, EngineError};
use crate::saved::{Holder, Saved, Store};
use crate::system::System;
use crate::view::{Action, Doing, Os, Phase, Plan, Screen, View};

mod details;
mod everyday;
mod leaving;
mod plans;
mod setup;

pub use leaving::uninstall;

const POLL: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_secs(10);
/// Nobody watches over the agent while a question beside it is open. An owner who said nothing for so
/// long has closed the window.
const ASIDE: Duration = Duration::from_secs(10 * 60);

/// An engine and the agent in it.
#[derive(Clone)]
pub struct Site {
    pub engine: Arc<dyn Engine>,
    pub agent: Arc<dyn Agent>,
}

pub struct Parts {
    pub config: Config,
    pub version: String,
    pub store: Store,
    pub cloud: Arc<dyn Cloud>,
    pub system: Arc<dyn System>,
    pub own: Site,
    /// The owner's Docker, where the command may have installed an agent.
    pub docker: Site,
    /// The command's own file, when it was used on this computer: its agent may be asleep together
    /// with Docker.
    pub by_command: Option<PathBuf>,
}

/// The window's end of the program.
#[derive(Clone)]
pub struct Program {
    pub actions: mpsc::UnboundedSender<Action>,
    pub view: watch::Receiver<View>,
    /// What Claude Code's window shows, byte for byte.
    pub pane: broadcast::Sender<Vec<u8>>,
}

/// The program and the work behind it; the work ends when the program should close.
pub fn program(parts: Parts) -> (Program, impl Future<Output = ()> + Send) {
    let (handle, flow) = Flow::new(parts);
    (handle, flow.run())
}

/// The owner chose to leave.
struct Quit;

type Next = Result<Step, Quit>;

#[derive(Debug, Clone)]
struct Failure {
    step: &'static str,
    error: String,
}

#[derive(Debug, Clone)]
enum Step {
    Look,
    Found,
    Welcome,
    /// Is this computer fit for the agent?
    Check,
    Permission {
        denied: bool,
    },
    /// The owner agreed: the system asks now.
    Permit,
    SignIn,
    /// Where does the agent live now, and may it come here?
    Place,
    Install,
    /// The container runs: sign it in and wait for the cloud to let it in.
    Connect,
    MoveFailed,
    /// A screen about this computer; Next looks again.
    Obstacle(Screen),
    /// A download stopped; the step that needs it goes on by itself.
    Download(Box<Step>),

    /// Start what is installed.
    Start,
    Everyday,
    Stop,
    Stopped,
    Standby,
    SignedOut,
    Failed(Failure),
    /// The owner's Docker is not here any more, and neither is the agent in it.
    Gone,
    /// What is installed does not work: perhaps a newer version does.
    Renew,
    /// The program wants to be replaced: is the agent free?
    MakeWay,
    /// The agent is stopped for it.
    Updating,

    Brain,
    PlanFailed(Plan),
    Chatgpt,
    Claude,

    Web(Box<Step>),
    AskRemove(Box<Step>),
    Remove,
    Removed,
}

struct Flow {
    parts: Parts,
    site: Site,
    saved: Saved,
    inbox: mpsc::UnboundedReceiver<Action>,
    view: Arc<watch::Sender<View>>,
    pane: broadcast::Sender<Vec<u8>>,
    /// The owner asked to move the agent here; do not ask again.
    move_wanted: bool,
    /// The cloud knows about it.
    move_asked: bool,
    thinking: Thinking,
    doing: Option<Doing>,
    /// The owner looks at the details.
    details: Option<details::Open>,
    update: everyday::Update,
    /// Something of the agent may run since this program began.
    awake: bool,
    /// Failures since the agent worked last.
    failures: u32,
    /// The agent that did not answer was started anew, and that is done once before it is a failure.
    restarted: bool,
}

enum Or<T> {
    Done(T),
    Pressed(Action),
}

impl Flow {
    fn new(parts: Parts) -> (Program, Self) {
        let (actions, inbox) = mpsc::unbounded_channel();
        let first = View { os: Os::HERE, version: parts.version.clone(), screen: Screen::Looking };
        let (view, shown) = watch::channel(first);
        let (pane, _) = broadcast::channel(256);
        let handle = Program { actions, view: shown, pane: pane.clone() };
        let saved = parts.store.load();
        let flow = Self {
            site: if saved.holder == Holder::Docker { parts.docker.clone() } else { parts.own.clone() },
            parts,
            saved,
            inbox,
            view: Arc::new(view),
            pane,
            move_wanted: false,
            move_asked: false,
            thinking: Thinking::default(),
            doing: None,
            details: None,
            update: everyday::Update::default(),
            awake: false,
            failures: 0,
            restarted: false,
        };
        (handle, flow)
    }

    async fn run(mut self) {
        if self.saved.autostart_lost {
            self.saved.autostart_lost = false;
            self.save();
            self.set_autostart(self.saved.autostart);
        }
        let mut step = Step::Look;
        loop {
            tracing::info!(?step, "step");
            // They stay open while the program asks whether it may be replaced itself.
            if !matches!(step, Step::Everyday | Step::MakeWay) {
                self.details = None;
            }
            step = match self.take(step).await {
                Ok(next) => next,
                Err(Quit) => break,
            };
        }
        self.show(Screen::Stopping);
        self.halt().await;
    }

    async fn take(&mut self, step: Step) -> Next {
        match step {
            Step::Look => self.look().await,
            Step::Found => self.found().await,
            Step::Welcome => self.welcome().await,
            Step::Check => self.check().await,
            Step::Permission { denied } => self.permission(denied).await,
            Step::Permit => self.permit().await,
            Step::SignIn => self.sign_in().await,
            Step::Place => self.place().await,
            Step::Install => self.install().await,
            Step::Connect => self.connect().await,
            Step::MoveFailed => self.move_failed().await,
            Step::Obstacle(screen) => self.obstacle(screen).await,
            Step::Download(needed_by) => self.download(*needed_by).await,
            Step::Start => self.start().await,
            Step::Everyday => self.everyday().await,
            Step::Stop => self.stop().await,
            Step::Stopped => self.stopped().await,
            Step::Standby => self.standby().await,
            Step::SignedOut => self.signed_out().await,
            Step::Failed(failure) => self.failed(failure).await,
            Step::Gone => self.gone(),
            Step::Renew => self.renew().await,
            Step::MakeWay => self.make_way().await,
            Step::Updating => self.updating().await,
            Step::Brain => self.brain().await,
            Step::PlanFailed(plan) => self.plan_failed(plan).await,
            Step::Chatgpt => self.chatgpt().await,
            Step::Claude => self.claude().await,
            Step::Web(back) => self.web(*back).await,
            Step::AskRemove(back) => self.ask_remove(*back).await,
            Step::Remove => self.remove().await,
            Step::Removed => self.removed().await,
        }
    }

    // ---- the window ----

    fn show(&self, screen: Screen) {
        show(&self.view, screen);
    }

    /// The next press the current step has to answer. Switches and the chat work on every screen.
    async fn pressed(&mut self) -> Result<Action, Quit> {
        loop {
            // The window is gone together with its end of the channel: nobody is left to ask.
            let action = self.inbox.recv().await.ok_or(Quit)?;
            match action {
                Action::Quit => return Err(Quit),
                Action::SetAutostart { on } => {
                    self.saved.autostart = on;
                    self.save();
                    self.set_autostart(on);
                    self.refresh_switches();
                }
                Action::SetKeepAwake { on } => {
                    self.saved.keep_awake = on;
                    self.save();
                    self.parts.system.set_keep_awake(on);
                    self.refresh_switches();
                }
                Action::Chat => self.open("/"),
                Action::OpenMessengers => self.open("/team?setup=channels"),
                other => return Ok(other),
            }
        }
    }

    fn set_autostart(&self, on: bool) {
        if let Err(error) = self.parts.system.set_autostart(on) {
            tracing::warn!(%error, on, "autostart was not changed");
        }
    }

    fn refresh_switches(&self) {
        let (on, awake) = (self.saved.autostart, self.saved.keep_awake);
        self.view.send_if_modified(|view| {
            let Screen::Home { autostart, keep_awake, .. } = &mut view.screen else { return false };
            (*autostart, *keep_awake) = (on, awake);
            true
        });
    }

    /// Work, or the owner's next press, whichever comes first. The work stays alive.
    async fn race<T>(&mut self, mut work: Pin<&mut (impl Future<Output = T> + Send)>) -> Result<Or<T>, Quit> {
        tokio::select! {
            done = &mut work => Ok(Or::Done(done)),
            action = self.pressed() => Ok(Or::Pressed(action?)),
        }
    }

    /// Work during which `press` answers the owner. A press that leads to another step breaks the
    /// work off.
    async fn attend<T>(
        &mut self,
        work: impl Future<Output = T> + Send,
        mut press: impl FnMut(&mut Self, Action) -> Option<Step> + Send,
    ) -> Result<Result<T, Step>, Quit> {
        let mut work = pin!(work);
        loop {
            match self.race(work.as_mut()).await? {
                Or::Done(done) => return Ok(Ok(done)),
                Or::Pressed(action) => {
                    if let Some(step) = press(self, action) {
                        return Ok(Err(step));
                    }
                }
            }
        }
    }

    /// Work during which only Quit is heard. For screens without buttons.
    async fn finish<T>(&mut self, work: impl Future<Output = T> + Send) -> Result<T, Quit> {
        let mut work = pin!(work);
        loop {
            if let Or::Done(done) = self.race(work.as_mut()).await? {
                return Ok(done);
            }
        }
    }

    /// Work that only Quit breaks off, on a screen with buttons: the last press waits for its end.
    async fn unbroken<T>(
        &mut self,
        work: impl Future<Output = T> + Send,
    ) -> Result<(T, Option<Action>), Quit> {
        let (mut work, mut held) = (pin!(work), None);
        loop {
            match self.race(work.as_mut()).await? {
                Or::Done(done) => return Ok((done, held)),
                Or::Pressed(action) => held = Some(action),
            }
        }
    }

    /// The owner's press, or nothing when the time is up.
    async fn pressed_within(&mut self, time: Duration) -> Result<Option<Action>, Quit> {
        let mut time = pin!(sleep(time));
        Ok(match self.race(time.as_mut()).await? {
            Or::Done(()) => None,
            Or::Pressed(action) => Some(action),
        })
    }

    fn open(&self, path: &str) {
        self.open_url(&format!("{}{path}", self.parts.config.web_url));
    }

    fn open_url(&self, url: &str) {
        if let Err(error) = self.parts.system.open_url(url) {
            tracing::warn!(%error, "the browser did not open");
        }
    }

    fn save(&self) {
        if let Err(error) = self.parts.store.save(&self.saved) {
            tracing::error!(%error, "the state was not saved");
        }
    }
}

fn show(view: &watch::Sender<View>, screen: Screen) {
    view.send_if_modified(|view| {
        if view.screen == screen {
            return false;
        }
        view.screen = screen;
        true
    });
}

/// One meter over phases of very different length.
fn installing(phase: Phase, done_bytes: u64, total_bytes: u64) -> Screen {
    let (from, to) = match phase {
        Phase::Permit | Phase::Prepare => (1.0, 8.0),
        Phase::Download => (8.0, 70.0),
        Phase::Unpack => (70.0, 92.0),
        Phase::Start => (92.0, 99.0),
    };
    metered(phase, done_bytes, total_bytes, from, to)
}

fn metered(phase: Phase, done_bytes: u64, total_bytes: u64, from: f64, to: f64) -> Screen {
    #[allow(clippy::cast_precision_loss)]
    let share = if total_bytes == 0 { 0.0 } else { (done_bytes as f64 / total_bytes as f64).min(1.0) };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let percent = (from + (to - from) * share) as u8;
    Screen::Installing { phase, done_bytes, total_bytes, percent }
}

fn not_ready(check: Check) -> Step {
    match check {
        Check::Ready | Check::Prepare => Step::Look,
        Check::Permission => Step::Permission { denied: false },
        Check::Restart => Step::Obstacle(Screen::Restart),
        Check::VirtualizationOff => Step::Obstacle(Screen::Virt),
        Check::SystemTooOld => Step::Obstacle(Screen::Old),
        Check::OtherProcessor => Step::Obstacle(Screen::Processor),
        Check::Account => Step::Obstacle(Screen::Account),
        Check::Misplaced => Step::Obstacle(Screen::Applications),
    }
}

fn failed(step: &'static str, error: impl ToString) -> Step {
    Step::Failed(Failure { step, error: error.to_string() })
}

fn engine_failed(step: &'static str, error: &EngineError) -> Step {
    match error {
        EngineError::Denied => Step::Permission { denied: true },
        EngineError::NotReady(check @ (Check::Ready | Check::Prepare)) => {
            failed(step, format!("{check:?} after the preparation"))
        }
        EngineError::NotReady(check) => not_ready(*check),
        EngineError::Download(error) => {
            tracing::warn!(%error, step, "the download stopped");
            Step::Download(Box::new(Step::Look))
        }
        EngineError::Absent => Step::Gone,
        EngineError::Failed(error) => failed(step, error),
    }
}

fn agent_failed(step: &'static str, error: &AgentError) -> Step {
    match error {
        AgentError::Download(error) => {
            tracing::warn!(%error, step, "the download stopped");
            Step::Download(Box::new(Step::Look))
        }
        AgentError::NoSpace => Step::Obstacle(Screen::Disk { need_bytes: MORE_DISK_BYTES, free_bytes: 0 }),
        other => failed(step, other),
    }
}

fn cloud_failed(step: &'static str, error: &CloudError) -> Step {
    failed(step, error)
}
