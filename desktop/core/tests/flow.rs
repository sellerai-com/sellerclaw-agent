//! The order of the steps, with a pretended engine, agent, cloud and computer.
#![allow(clippy::unwrap_used)]

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use sellerclaw_desktop_core::agent::{
    Agent, AgentError, ChatgptEvent, Condition, Here, InstallProgress, Pane, Pause, Thinking,
};
use sellerclaw_desktop_core::cloud::{
    Account, Block, Cloud, CloudError, Move, Place, PlaceKind, Poll, SignIn,
};
use sellerclaw_desktop_core::config::{Config, Profile};
use sellerclaw_desktop_core::engine::{Check, Engine, EngineError, EngineKind, Progress};
use sellerclaw_desktop_core::flow::{Parts, Program, Site, program, uninstall};
use sellerclaw_desktop_core::host::Stream;
use sellerclaw_desktop_core::report::Report;
use sellerclaw_desktop_core::saved::{Holder, Saved, Stage, Store};
use sellerclaw_desktop_core::system::{Facts, System};
use sellerclaw_desktop_core::view::{
    Action, Busy, Details, Doing, Newer, Phase, Plan, ReportState, Said, Screen,
};

macro_rules! sees {
    ($run:expr, $screen:pat) => {
        $run.sees(stringify!($screen), |screen| matches!(screen, $screen)).await
    };
}

/// The pretended world. Tests change it and read the log of what the program did.
struct World {
    log: Vec<String>,
    check: Check,
    permit: Option<Result<Check, EngineError>>,
    here: Here,
    /// Said once each, then `condition` for good.
    conditions: VecDeque<Condition>,
    condition: Condition,
    install: VecDeque<AgentError>,
    places: VecDeque<Result<Place, CloudError>>,
    place: Place,
    moves: VecDeque<Result<Move, CloudError>>,
    polls: VecDeque<Poll>,
    facts: Facts,
    update: bool,
    pauses: VecDeque<Pause>,
    chatgpt: Vec<ChatgptEvent>,
    pane_ends_well: bool,
    plan: Plan,
    docker: Here,
    /// The command's files are there, whether Docker answers or not.
    by_command: bool,
    /// Whether the owner's Docker starts when it is asked to.
    docker_wakes: bool,
    plan_signed_out: bool,
    removal: VecDeque<AgentError>,
    poll_errors: VecDeque<CloudError>,
    /// How long the cloud thinks about a place, and the agent about a pause.
    place_takes: Duration,
    pause_takes: Duration,
    /// The engine is WSL, which ends together with the program.
    wsl: bool,
    stops_others: bool,
    update_takes: Duration,
    /// The owner uninstalled Docker.
    docker_gone: bool,
    /// The owner's Docker runs, whatever is in it.
    docker_awake: bool,
    /// The command took its agent out of it.
    docker_empty: bool,
    /// Said once each when the engine is to start.
    engine_troubles: VecDeque<&'static str>,
    /// How long the next question to the agent takes: the computer sleeps meanwhile.
    asleep: Duration,
    /// The engine is too busy to say how it is.
    engine_silent: bool,
    /// Said once each: when the engine is made or changed, when the agent is restarted or stopped.
    prepare_troubles: VecDeque<&'static str>,
    restart_troubles: VecDeque<&'static str>,
    stop_troubles: VecDeque<&'static str>,
    /// What a restart makes of the agent, and how long it takes.
    restarted: Option<Condition>,
    restart_takes: Duration,
    doing: Option<Doing>,
    /// `None`: an agent older than the screen.
    details: Option<Details>,
    /// How long a look for a newer version takes, and whether bytes come meanwhile.
    fetch_takes: Duration,
    arriving: bool,
    agent_log: String,
    reports: Vec<Report>,
    report_troubles: VecDeque<CloudError>,
}

impl Default for World {
    fn default() -> Self {
        Self {
            log: Vec::new(),
            check: Check::Ready,
            permit: None,
            here: Here::Nothing,
            conditions: VecDeque::new(),
            condition: Condition::Silent,
            install: VecDeque::new(),
            places: VecDeque::new(),
            place: Place { place: PlaceKind::NotChosen, online: false, blocked_by: None },
            moves: VecDeque::new(),
            polls: VecDeque::from([Poll::Waiting, Poll::Approved(account())]),
            facts: Facts {
                free_disk_bytes: 100_000_000_000,
                memory_bytes: 16_000_000_000,
                os_version: "Test 1".into(),
                arch: "x86_64".into(),
            },
            update: false,
            pauses: VecDeque::new(),
            chatgpt: Vec::new(),
            pane_ends_well: true,
            plan: Plan::Credits,
            docker: Here::Nothing,
            by_command: false,
            docker_wakes: true,
            plan_signed_out: false,
            removal: VecDeque::new(),
            poll_errors: VecDeque::new(),
            place_takes: Duration::ZERO,
            pause_takes: Duration::ZERO,
            wsl: false,
            stops_others: false,
            update_takes: Duration::ZERO,
            docker_gone: false,
            docker_awake: false,
            docker_empty: false,
            engine_troubles: VecDeque::new(),
            asleep: Duration::ZERO,
            engine_silent: false,
            prepare_troubles: VecDeque::new(),
            restart_troubles: VecDeque::new(),
            stop_troubles: VecDeque::new(),
            restarted: None,
            restart_takes: Duration::ZERO,
            doing: None,
            details: Some(details()),
            fetch_takes: Duration::ZERO,
            arriving: false,
            agent_log: "log".into(),
            reports: Vec::new(),
            report_troubles: VecDeque::new(),
        }
    }
}

fn details() -> Details {
    serde_json::from_value(serde_json::json!({
        "version": "5.3.0",
        "openclaw_version": "2026.12.17",
        "up_since": "2026-12-25T06:14:00+00:00",
        "events": [{ "at": "2026-12-25T06:14:00+00:00", "kind": "started" }],
        "messengers": [],
        "plan": null,
        "next_task": null,
    }))
    .unwrap()
}

type Shared = Arc<Mutex<World>>;

fn note(world: &Shared, what: impl Into<String>) {
    world.lock().unwrap().log.push(what.into());
}

fn account() -> Account {
    Account {
        agent_token: "sca_test".into(),
        user_id: "7b0c6f3e-0000-4000-8000-000000000001".into(),
        user_email: "owner@example.com".into(),
        user_name: "Owner".into(),
    }
}

struct FakeEngine {
    world: Shared,
    docker: bool,
}

#[async_trait]
impl Engine for FakeEngine {
    fn kind(&self) -> EngineKind {
        match (self.docker, self.world.lock().unwrap().wsl) {
            (true, _) => EngineKind::Docker,
            (_, true) => EngineKind::Wsl,
            _ => EngineKind::Podman,
        }
    }
    async fn check(&self) -> Result<Check, EngineError> {
        if self.world.lock().unwrap().engine_silent {
            tokio::time::sleep(Duration::from_secs(60)).await;
            return Err(EngineError::Failed("podman info took too long".into()));
        }
        if self.docker && self.world.lock().unwrap().docker_gone {
            return Err(EngineError::Absent);
        }
        if self.docker {
            let world = self.world.lock().unwrap();
            let there = world.docker_awake || world.docker != Here::Nothing;
            return Ok(if there { Check::Ready } else { Check::Prepare });
        }
        Ok(self.world.lock().unwrap().check)
    }
    async fn permit_stops_others(&self) -> bool {
        self.world.lock().unwrap().stops_others
    }
    async fn permit(&self, progress: Progress<'_>) -> Result<Check, EngineError> {
        for done in [1, 2] {
            progress(done, 2);
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        note(&self.world, "permit");
        let mut world = self.world.lock().unwrap();
        let answer = world.permit.take().unwrap_or(Ok(Check::Ready));
        if let Ok(check) = &answer {
            world.check = *check;
        }
        answer
    }
    async fn prepare(&self, progress: Progress<'_>) -> Result<(), EngineError> {
        progress(1, 2);
        note(&self.world, "prepare");
        if self.docker {
            return self.start().await;
        }
        let mut world = self.world.lock().unwrap();
        if let Some(trouble) = world.prepare_troubles.pop_front() {
            return Err(EngineError::Failed(trouble.into()));
        }
        world.check = Check::Ready;
        Ok(())
    }
    async fn start(&self) -> Result<(), EngineError> {
        note(&self.world, "engine start");
        let mut world = self.world.lock().unwrap();
        if let Some(trouble) = world.engine_troubles.pop_front() {
            return Err(EngineError::Failed(trouble.into()));
        }
        if self.docker && world.docker == Here::Nothing && !world.docker_awake {
            if !world.docker_wakes {
                return Err(EngineError::Failed("Docker did not start".into()));
            }
            world.docker_awake = true;
            world.docker = if world.docker_empty { Here::Nothing } else { Here::Stopped };
        }
        Ok(())
    }
    async fn stop(&self) -> Result<(), EngineError> {
        note(&self.world, "engine stop");
        Ok(())
    }
    async fn remove(&self) -> Result<(), EngineError> {
        note(&self.world, "engine remove");
        Ok(())
    }
    async fn connect(&self) -> io::Result<Stream> {
        Err(io::Error::other("not in this test"))
    }
}

struct FakeAgent {
    world: Shared,
    docker: bool,
}

struct FakePane {
    world: Shared,
    said: bool,
    typed: bool,
}

#[async_trait]
impl Pane for FakePane {
    async fn read(&mut self) -> Option<Vec<u8>> {
        if !self.said {
            self.said = true;
            return Some(b"Paste the code here".to_vec());
        }
        if self.typed {
            return None;
        }
        std::future::pending().await
    }
    async fn write(&mut self, bytes: &[u8]) -> Result<(), AgentError> {
        note(&self.world, format!("typed {} bytes", bytes.len()));
        self.typed = true;
        Ok(())
    }
    async fn resize(&mut self, cols: u16, rows: u16) -> Result<(), AgentError> {
        note(&self.world, format!("pane {cols}x{rows}"));
        Ok(())
    }
    async fn succeeded(&mut self) -> bool {
        self.world.lock().unwrap().pane_ends_well
    }
}

#[async_trait]
impl Agent for FakeAgent {
    async fn look(&self) -> Result<Here, AgentError> {
        let world = self.world.lock().unwrap();
        Ok(if self.docker { world.docker } else { world.here })
    }
    async fn install(&self, progress: InstallProgress<'_>) -> Result<(), AgentError> {
        progress(Phase::Download, 50, 100);
        note(&self.world, "install");
        let mut world = self.world.lock().unwrap();
        if let Some(error) = world.install.pop_front() {
            return Err(error);
        }
        world.here = Here::Running;
        Ok(())
    }
    async fn start(&self) -> Result<(), AgentError> {
        note(&self.world, "agent start");
        Ok(())
    }
    async fn stop(&self) -> Result<(), AgentError> {
        note(&self.world, "agent stop");
        match self.world.lock().unwrap().stop_troubles.pop_front() {
            Some(trouble) => Err(AgentError::Failed(trouble.into())),
            None => Ok(()),
        }
    }
    async fn restart(&self) -> Result<(), AgentError> {
        note(&self.world, "agent restart");
        let takes = self.world.lock().unwrap().restart_takes;
        tokio::time::sleep(takes).await;
        let mut world = self.world.lock().unwrap();
        if let Some(trouble) = world.restart_troubles.pop_front() {
            // It was stopped, and did not start.
            world.docker = Here::Stopped;
            return Err(AgentError::Failed(trouble.into()));
        }
        if let Some(condition) = world.restarted.clone() {
            world.condition = condition;
        }
        Ok(())
    }
    async fn sign_out(&self) -> Result<(), AgentError> {
        note(&self.world, "agent sign-out");
        Err(AgentError::Failed("the disk is full".into()))
    }
    async fn remove(&self, data: bool) -> Result<(), AgentError> {
        note(&self.world, format!("agent remove data={data}"));
        let mut world = self.world.lock().unwrap();
        if let Some(error) = world.removal.pop_front() {
            return Err(error);
        }
        world.here = Here::Nothing;
        Ok(())
    }
    async fn condition(&self) -> Condition {
        let asleep = std::mem::take(&mut self.world.lock().unwrap().asleep);
        tokio::time::sleep(asleep).await;
        let mut world = self.world.lock().unwrap();
        world.conditions.pop_front().unwrap_or_else(|| world.condition.clone())
    }
    async fn doing(&self) -> Option<Doing> {
        self.world.lock().unwrap().doing.clone()
    }
    async fn details(&self) -> Result<Option<Details>, AgentError> {
        note(&self.world, "details");
        tokio::time::sleep(Duration::from_millis(20)).await;
        Ok(self.world.lock().unwrap().details.clone())
    }
    async fn account(&self) -> Result<Option<Account>, AgentError> {
        Ok((self.world.lock().unwrap().here != Here::Nothing).then(account))
    }
    async fn sign_in(&self, account: &Account) -> Result<(), AgentError> {
        note(&self.world, format!("agent sign-in {}", account.user_name));
        let mut world = self.world.lock().unwrap();
        if world.condition == Condition::SignedOut {
            world.condition = Condition::Working;
        }
        Ok(())
    }
    async fn fetch_update(&self) -> Result<bool, AgentError> {
        note(&self.world, "fetch update");
        let takes = self.world.lock().unwrap().fetch_takes;
        tokio::time::sleep(takes).await;
        Ok(self.world.lock().unwrap().update)
    }
    fn fetching(&self) -> bool {
        self.world.lock().unwrap().arriving
    }
    async fn pause(&self, long_waited: bool) -> Result<Pause, AgentError> {
        note(&self.world, format!("pause long={long_waited}"));
        let takes = self.world.lock().unwrap().pause_takes;
        tokio::time::sleep(takes).await;
        Ok(self.world.lock().unwrap().pauses.pop_front().unwrap_or(Pause::Busy))
    }
    async fn update(&self) -> Result<(), AgentError> {
        note(&self.world, "update");
        let takes = self.world.lock().unwrap().update_takes;
        tokio::time::sleep(takes).await;
        note(&self.world, "updated");
        Ok(())
    }
    async fn renew(&self, _progress: InstallProgress<'_>) -> Result<(), AgentError> {
        note(&self.world, "renew");
        Ok(())
    }
    async fn plan(&self) -> Result<Thinking, AgentError> {
        let world = self.world.lock().unwrap();
        Ok(Thinking { plan: world.plan, signed_out: world.plan_signed_out })
    }
    async fn connect_chatgpt(&self) -> Result<tokio::sync::mpsc::Receiver<ChatgptEvent>, AgentError> {
        let (sender, receiver) = tokio::sync::mpsc::channel(8);
        for event in self.world.lock().unwrap().chatgpt.drain(..) {
            sender.try_send(event).unwrap();
        }
        Ok(receiver)
    }
    async fn claude_pane(&self, _cols: u16, _rows: u16) -> Result<Box<dyn Pane>, AgentError> {
        Ok(Box::new(FakePane { world: self.world.clone(), said: false, typed: false }))
    }
    async fn use_claude(&self) -> Result<(), AgentError> {
        note(&self.world, "use claude");
        self.world.lock().unwrap().plan = Plan::Claude;
        Ok(())
    }
    async fn use_credits(&self) -> Result<(), AgentError> {
        note(&self.world, "use credits");
        self.world.lock().unwrap().plan = Plan::Credits;
        Ok(())
    }
    async fn disk_used(&self) -> Option<u64> {
        Some(6_400_000_000)
    }
    async fn log_tail(&self, _lines: u32) -> String {
        self.world.lock().unwrap().agent_log.clone()
    }
}

struct FakeCloud(Shared);

#[async_trait]
impl Cloud for FakeCloud {
    async fn sign_in(&self) -> Result<SignIn, CloudError> {
        note(&self.0, "ask for a code");
        Ok(SignIn {
            device_code: "secret".into(),
            user_code: "KTRW-93PX".into(),
            url: "https://app.example/auth/device?code=KTRW-93PX&from=desktop".into(),
            expires_in_s: 900,
            interval_s: 5,
        })
    }
    async fn poll(&self, _device_code: &str) -> Result<Poll, CloudError> {
        if let Some(error) = self.0.lock().unwrap().poll_errors.pop_front() {
            return Err(error);
        }
        Ok(self.0.lock().unwrap().polls.pop_front().unwrap_or(Poll::Waiting))
    }
    async fn place(&self, _token: &str) -> Result<Place, CloudError> {
        note(&self.0, "ask place");
        let takes = self.0.lock().unwrap().place_takes;
        tokio::time::sleep(takes).await;
        let mut world = self.0.lock().unwrap();
        world.places.pop_front().unwrap_or_else(|| Ok(world.place.clone()))
    }
    async fn move_here(&self, _token: &str) -> Result<Move, CloudError> {
        note(&self.0, "move here");
        self.0.lock().unwrap().moves.pop_front().unwrap_or(Ok(Move::Moved))
    }
    async fn cancel_move(&self, _token: &str) -> Result<(), CloudError> {
        note(&self.0, "cancel move");
        Ok(())
    }
    async fn send_report(&self, _token: &str, report: &Report) -> Result<(), CloudError> {
        note(&self.0, format!("report {}", report.step));
        let mut world = self.0.lock().unwrap();
        world.reports.push(report.clone());
        world.report_troubles.pop_front().map_or(Ok(()), Err)
    }
}

struct FakeSystem(Shared);

#[async_trait]
impl System for FakeSystem {
    async fn facts(&self) -> Facts {
        self.0.lock().unwrap().facts.clone()
    }
    fn open_url(&self, url: &str) -> io::Result<()> {
        note(&self.0, format!("open {url}"));
        Ok(())
    }
    fn open_system_update(&self) -> io::Result<()> {
        note(&self.0, "open system update");
        Ok(())
    }
    fn set_autostart(&self, on: bool) -> io::Result<()> {
        note(&self.0, format!("autostart {on}"));
        Ok(())
    }
    fn set_keep_awake(&self, on: bool) {
        note(&self.0, format!("awake {on}"));
    }
    fn open_after_restart(&self) -> io::Result<()> {
        note(&self.0, "open after restart");
        Ok(())
    }
    fn restart_computer(&self) -> io::Result<()> {
        note(&self.0, "restart");
        Ok(())
    }
    fn restart_into_firmware(&self) -> io::Result<()> {
        note(&self.0, "restart into firmware");
        Ok(())
    }
}

/// The program's parts over a pretended world, and the folder it keeps its state in.
fn parts(world: &Shared, saved: Option<Saved>) -> (Parts, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    if let Some(saved) = saved {
        store.save(&saved).unwrap();
    }
    let by_command = world.lock().unwrap().by_command.then(|| {
        let command = dir.path().join("sellerclaw-agent");
        std::fs::write(&command, "").unwrap();
        command
    });
    let site = |docker| Site {
        engine: Arc::new(FakeEngine { world: world.clone(), docker }),
        agent: Arc::new(FakeAgent { world: world.clone(), docker }),
    };
    let mut config = Config::new(Profile::Production, dir.path().into());
    config.web_url = "https://app.example".into();
    config.downloads = dir.path().join("Downloads");
    std::fs::create_dir(&config.downloads).unwrap();
    let parts = Parts {
        config,
        version: "1.0.0".into(),
        store,
        cloud: Arc::new(FakeCloud(world.clone())),
        system: Arc::new(FakeSystem(world.clone())),
        own: site(false),
        docker: site(true),
        by_command,
    };
    (parts, dir)
}

struct Run {
    world: Shared,
    program: Program,
    store: Store,
    work: tokio::task::JoinHandle<()>,
    dir: tempfile::TempDir,
}

impl Run {
    fn new(world: World, saved: Option<Saved>) -> Self {
        let world = Arc::new(Mutex::new(world));
        let (parts, dir) = parts(&world, saved);
        let store = parts.store.clone();
        let (program, work) = program(parts);
        Self { world, program, store, work: tokio::spawn(work), dir }
    }

    /// An installed agent at work.
    async fn at_home(world: World) -> Self {
        let world = World { here: Here::Running, condition: Condition::Working, ..world };
        let run = Self::new(world, Some(installed()));
        sees!(run, Screen::Home { .. });
        run
    }

    /// Waits for the screen; the clock of the test runs by itself.
    async fn sees(&self, what: &str, is: impl Fn(&Screen) -> bool) -> Screen {
        let mut view = self.program.view.clone();
        let wait = view.wait_for(|view| is(&view.screen));
        if let Ok(Ok(view)) = tokio::time::timeout(Duration::from_secs(3600), wait).await {
            return view.screen.clone();
        }
        panic!("no {what}: {:?}, log {:?}", self.program.view.borrow().screen, self.log())
    }

    fn press(&self, action: Action) {
        self.program.actions.send(action).unwrap();
    }

    fn log(&self) -> Vec<String> {
        self.world.lock().unwrap().log.clone()
    }

    fn did(&self, what: &str) -> bool {
        self.times(what) > 0
    }

    fn times(&self, what: &str) -> usize {
        self.log().iter().filter(|line| *line == what).count()
    }

    fn screen(&self) -> Screen {
        self.program.view.borrow().screen.clone()
    }

    fn change(&self, change: impl FnOnce(&mut World)) {
        change(&mut self.world.lock().unwrap());
    }
}

fn installed() -> Saved {
    Saved { stage: Stage::Installed, ..Saved::default() }
}

#[tokio::test(start_paused = true)]
async fn a_new_owner_signs_in_first_and_the_download_asks_nothing() {
    let run = Run::new(World { condition: Condition::SignedOut, ..World::default() }, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Signin { code: Some(_), .. });
    sees!(run, Screen::Home { .. });

    let log = run.log();
    let at = |what: &str| {
        log.iter().position(|line| line == what).unwrap_or_else(|| panic!("no {what} in {log:?}"))
    };
    assert!(at("ask for a code") < at("move here"));
    assert!(at("move here") < at("install"));
    assert!(at("install") < at("agent sign-in Owner"));
    assert!(log.contains(&"open https://app.example/auth/device?code=KTRW-93PX&from=desktop".to_owned()));
    let saved = run.store.load();
    assert_eq!((saved.stage, saved.account), (Stage::Installed, None));
    assert!(run.did("autostart true") && run.did("awake true"));
}

#[tokio::test(start_paused = true)]
async fn an_agent_in_the_cloud_moves_only_after_a_yes() {
    let world = World {
        place: Place { place: PlaceKind::Cloud, online: true, blocked_by: None },
        moves: VecDeque::from([Err(CloudError::Busy), Ok(Move::Moving)]),
        conditions: VecDeque::from([Condition::SignedOut, Condition::MovingIn, Condition::Elsewhere]),
        condition: Condition::Working,
        ..World::default()
    };
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Cloud);
    assert!(!run.did("move here") && !run.did("install"));
    run.press(Action::MoveHere);
    sees!(run, Screen::Moving);
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn keeping_the_agent_in_the_cloud_downloads_nothing_and_can_be_changed_later() {
    let place = Place { place: PlaceKind::Cloud, online: true, blocked_by: None };
    let run = Run::new(World { place, condition: Condition::SignedOut, ..World::default() }, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Cloud);
    run.press(Action::StayInCloud);
    sees!(run, Screen::Standby);
    assert!(!run.did("install") && run.store.load().in_cloud);
    run.press(Action::MoveHere);
    sees!(run, Screen::Home { .. });
    assert!(!run.store.load().in_cloud);
}

#[tokio::test(start_paused = true)]
async fn an_account_that_may_not_run_the_agent_learns_it_before_the_download() {
    let blocked = Place { place: PlaceKind::NotChosen, online: false, blocked_by: Some(Block::NoPlan) };
    let world =
        World { places: VecDeque::from([Ok(blocked)]), condition: Condition::SignedOut, ..World::default() };
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Blocked { reason: Block::NoPlan });
    assert!(!run.did("install"));
    // The plan was bought in the browser meanwhile.
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn windows_asks_for_permission_and_a_restart_and_goes_on_after_it() {
    let world = World {
        check: Check::Permission,
        permit: Some(Err(EngineError::Denied)),
        condition: Condition::SignedOut,
        ..World::default()
    };
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Permission { .. });
    run.press(Action::Next);
    sees!(run, Screen::Installing { phase: Phase::Prepare, done_bytes: 1, total_bytes: 2, .. });
    sees!(run, Screen::Installing { phase: Phase::Permit, .. });
    sees!(run, Screen::Denied);
    run.change(|world| world.permit = Some(Ok(Check::Restart)));
    run.press(Action::Next);
    sees!(run, Screen::Restart);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert!(run.did("open after restart") && !run.did("restart"), "the owner may restart without us");
    run.press(Action::Restart);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert!(run.did("restart") && !run.did("ask for a code"));
    assert_eq!(run.store.load().stage, Stage::Setup);

    let saved = run.store.load();
    let after = Run::new(World { condition: Condition::SignedOut, ..World::default() }, Some(saved));
    sees!(after, Screen::Signin { .. });
    sees!(after, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn an_expired_code_is_replaced_by_a_new_one() {
    let polls = VecDeque::from([Poll::Expired, Poll::Approved(account())]);
    let run = Run::new(World { polls, condition: Condition::SignedOut, ..World::default() }, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Expired { .. });
    run.press(Action::Next);
    sees!(run, Screen::Home { .. });
    assert_eq!(run.log().iter().filter(|line| *line == "ask for a code").count(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_stopped_download_goes_on_by_itself_without_a_second_sign_in() {
    let install = VecDeque::from([AgentError::Download("reset".into())]);
    let run = Run::new(World { install, condition: Condition::SignedOut, ..World::default() }, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Download);
    assert!(run.store.load().account.is_some());
    sees!(run, Screen::Home { .. });
    assert_eq!(run.log().iter().filter(|line| *line == "ask for a code").count(), 1);
}

#[tokio::test(start_paused = true)]
async fn little_space_is_said_before_anything_is_asked() {
    let mut world = World::default();
    world.facts.free_disk_bytes = 3_100_000_000;
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    let screen = sees!(run, Screen::Disk { .. });
    assert_eq!(screen, Screen::Disk { need_bytes: 8_000_000_000, free_bytes: 3_100_000_000 });
    assert!(!run.did("ask for a code"));
}

#[tokio::test(start_paused = true)]
async fn an_agent_installed_by_the_command_is_taken_over_without_a_download() {
    let world = World { docker: Here::Running, condition: Condition::Working, ..World::default() };
    let run = Run::new(world, None);
    sees!(run, Screen::Found);
    run.press(Action::Next);
    sees!(run, Screen::Home { .. });
    assert!(!run.did("install") && !run.did("ask for a code"));
    assert_eq!(run.store.load().holder, Holder::Docker);
}

#[tokio::test(start_paused = true)]
async fn an_agent_asleep_together_with_docker_is_found_too() {
    let world = World { by_command: true, condition: Condition::Working, ..World::default() };
    let run = Run::new(world, None);
    sees!(run, Screen::Found);
    run.press(Action::Next);
    sees!(run, Screen::Home { .. });
    assert!(run.did("engine start") && !run.did("ask for a code"));
}

#[tokio::test(start_paused = true)]
async fn stop_lasts_over_a_restart_of_the_program() {
    let world = World { here: Here::Running, condition: Condition::Working, ..World::default() };
    let run = Run::new(world, Some(installed()));
    sees!(run, Screen::Home { .. });
    run.press(Action::Stop);
    sees!(run, Screen::Stopped);
    assert!(run.did("agent stop") && run.did("engine stop") && run.did("awake false"));
    let again = Run::new(
        World { here: Here::Stopped, condition: Condition::Working, ..World::default() },
        Some(run.store.load()),
    );
    sees!(again, Screen::Stopped);
    again.press(Action::Start);
    sees!(again, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn a_short_loss_of_connection_is_not_shown_and_a_long_one_is() {
    let run = Run::new(
        World { here: Here::Running, condition: Condition::Working, ..World::default() },
        Some(installed()),
    );
    sees!(run, Screen::Home { .. });
    run.change(|world| world.condition = Condition::Offline);
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert!(matches!(run.program.view.borrow().screen, Screen::Home { .. }));
    sees!(run, Screen::Offline);
    run.change(|world| world.condition = Condition::Working);
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn an_agent_moved_away_on_the_website_leaves_this_computer_waiting() {
    let run = Run::new(
        World { here: Here::Running, condition: Condition::Working, ..World::default() },
        Some(installed()),
    );
    sees!(run, Screen::Home { .. });
    run.change(|world| world.condition = Condition::InCloud);
    sees!(run, Screen::Standby);
    assert!(run.did("agent stop") && run.did("engine stop"));
}

#[tokio::test(start_paused = true)]
async fn an_idle_agent_without_a_plan_says_why() {
    let place = Place { place: PlaceKind::Computer, online: true, blocked_by: Some(Block::NoCredits) };
    let world = World { here: Here::Running, condition: Condition::Idle, place, ..World::default() };
    let run = Run::new(world, Some(installed()));
    sees!(run, Screen::Blocked { reason: Block::NoCredits });
    run.press(Action::OpenPage);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(run.did("open https://app.example/settings/billing"));
}

// ---- the details ----

impl Run {
    /// The details are open and the agent has answered.
    async fn at_details(world: World) -> Self {
        let run = Self::at_home(world).await;
        run.press(Action::Details);
        sees!(run, Screen::Details { online: true, details: Some(_), .. });
        run
    }

    fn saved_logs(&self) -> Vec<String> {
        let files = std::fs::read_dir(self.dir.path().join("Downloads")).unwrap();
        files.map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap()).collect()
    }
}

#[tokio::test(start_paused = true)]
async fn home_says_what_the_agent_is_busy_with() {
    let chat = Doing { kind: Busy::Chat, name: None, channel: None, since: None, until: None };
    let run = Run::at_home(World { doing: Some(chat.clone()), ..World::default() }).await;
    assert!(matches!(run.screen(), Screen::Home { doing: Some(doing), .. } if doing == chat));
    run.change(|world| world.doing = Some(Doing { kind: Busy::Idle, ..chat }));
    sees!(run, Screen::Home { doing: Some(Doing { kind: Busy::Idle, .. }), .. });
}

#[tokio::test(start_paused = true)]
async fn the_agent_is_asked_for_details_only_while_they_are_open() {
    let run = Run::at_home(World::default()).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(!run.did("details"));

    run.press(Action::Details);
    // At once, before the agent has said a word.
    sees!(run, Screen::Details { details: None, old: false, .. });
    let screen = sees!(run, Screen::Details { details: Some(_), .. });
    assert!(matches!(screen, Screen::Details { details: Some(known), .. } if *known == details()));
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert!(run.times("details") > 5, "it is read again and again");
    assert!(matches!(run.screen(), Screen::Details { .. }));

    run.press(Action::Back);
    sees!(run, Screen::Home { .. });
    let asked = run.times("details");
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(run.times("details") <= asked + 1);
    assert!(matches!(run.screen(), Screen::Home { .. }));
}

#[tokio::test(start_paused = true)]
async fn an_older_agent_has_nothing_to_tell_and_that_is_said() {
    let run = Run::at_home(World { details: None, ..World::default() }).await;
    run.press(Action::Details);
    sees!(run, Screen::Details { details: None, old: true, .. });
}

#[tokio::test(start_paused = true)]
async fn the_details_follow_a_lost_connection_and_leave_by_stop() {
    let run = Run::at_details(World::default()).await;
    run.change(|world| world.condition = Condition::Offline);
    sees!(run, Screen::Details { online: false, .. });
    run.press(Action::Back);
    sees!(run, Screen::Offline);
    run.press(Action::Details);
    sees!(run, Screen::Details { online: false, .. });
    run.change(|world| world.condition = Condition::Working);
    sees!(run, Screen::Details { online: true, .. });

    // From the tray.
    run.press(Action::Stop);
    sees!(run, Screen::Stopped);
    run.press(Action::Start);
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn the_details_stay_open_while_the_program_asks_to_be_replaced() {
    let run = Run::at_details(World::default()).await;
    run.press(Action::MakeWay);
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(run.did("pause long=false"));
    assert!(matches!(run.screen(), Screen::Details { .. }), "{:?}", run.screen());
}

#[tokio::test(start_paused = true)]
async fn whoever_opens_the_details_learns_whether_the_agent_is_the_newest() {
    let world = World { fetch_takes: Duration::from_secs(20), ..World::default() };
    let run = Run::at_home(world).await;
    assert!(!run.did("fetch update"));
    run.press(Action::Details);
    sees!(run, Screen::Details { newer: Newer::Checking, .. });
    run.change(|world| world.arriving = true);
    sees!(run, Screen::Details { newer: Newer::Downloading, .. });
    sees!(run, Screen::Details { newer: Newer::Latest, .. });

    // Not again at every opening.
    run.press(Action::Back);
    sees!(run, Screen::Home { .. });
    run.press(Action::Details);
    sees!(run, Screen::Details { newer: Newer::Latest, details: Some(_), .. });
    assert_eq!(run.times("fetch update"), 1);
    run.press(Action::Back);
    tokio::time::sleep(Duration::from_secs(11 * 60)).await;
    run.press(Action::Details);
    sees!(run, Screen::Details { newer: Newer::Downloading, .. });
    assert_eq!(run.times("fetch update"), 2);
}

#[tokio::test(start_paused = true)]
async fn a_newer_version_comes_when_the_owner_asks_and_the_agent_has_finished() {
    let busy = [Pause::Busy, Pause::Busy, Pause::Busy, Pause::Ready];
    let run = Run::at_details(World { update: true, pauses: busy.into(), ..World::default() }).await;
    sees!(run, Screen::Details { newer: Newer::Ready, .. });
    let asked = tokio::time::Instant::now();
    run.press(Action::UpdateAgent);
    sees!(run, Screen::Details { newer: Newer::Asked, .. });
    // Nobody has to look at the details for it.
    run.press(Action::Back);
    sees!(run, Screen::Home { updating: true, .. });
    assert!(asked.elapsed() < Duration::from_secs(45), "{:?}", asked.elapsed());
    sees!(run, Screen::Home { updating: false, .. });
    assert!(run.did("pause long=true"), "work that is only due soon does not hold it back");
    assert_eq!(run.times("update"), 1);
}

#[tokio::test(start_paused = true)]
async fn the_details_lead_to_the_settings_of_the_messengers() {
    let run = Run::at_details(World::default()).await;
    run.press(Action::OpenMessengers);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(run.did("open https://app.example/team?setup=channels"));
    sees!(run, Screen::Details { .. });
}

#[tokio::test(start_paused = true)]
async fn nothing_is_updated_when_nothing_newer_is_here() {
    let run = Run::at_details(World::default()).await;
    sees!(run, Screen::Details { newer: Newer::Latest, .. });
    run.press(Action::UpdateAgent);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(!run.did("update") && !run.did("pause long=true"));
}

#[tokio::test(start_paused = true)]
async fn the_log_is_saved_for_the_owner_without_secrets() {
    let agent_log = "signed in as someone@example.com\ntoken=abc123secret".into();
    let run = Run::at_details(World { agent_log, ..World::default() }).await;
    run.press(Action::SaveLog);
    sees!(run, Screen::Details { said: Said::Saving, .. });
    let screen = sees!(run, Screen::Details { said: Said::Saved, .. });
    assert!(matches!(screen, Screen::Details { folder: Some(folder), .. } if folder == "Downloads"));
    let [log] = &run.saved_logs()[..] else { panic!("one file") };
    assert!(log.starts_with("program 1.0.0, agent 5.3.0, OpenClaw 2026.12.17\n"), "{log}");
    assert!(log.contains("signed in as [e-mail]") && !log.contains("abc123secret"), "{log}");

    std::fs::remove_dir_all(run.dir.path().join("Downloads")).unwrap();
    run.press(Action::SaveLog);
    sees!(run, Screen::Details { said: Said::NotSaved, folder: None, .. });
}

#[tokio::test(start_paused = true)]
async fn a_problem_is_told_in_the_owners_words() {
    let run = Run::at_details(World {
        report_troubles: [CloudError::Offline("no network".into())].into(),
        ..World::default()
    })
    .await;
    let tell = || Action::Tell { text: " It does not answer since noon. ".into() };
    run.press(tell());
    sees!(run, Screen::Details { said: Said::NotSent, .. });
    run.press(tell());
    sees!(run, Screen::Details { said: Said::Sent, .. });
    let report = run.world.lock().unwrap().reports.pop().unwrap();
    assert_eq!(report.step, "asked");
    assert_eq!(
        report.error,
        "It does not answer since noon.\n\nprogram 1.0.0, agent 5.3.0, OpenClaw 2026.12.17"
    );
    // The answer belongs to this visit.
    run.press(Action::Back);
    sees!(run, Screen::Home { .. });
    run.press(Action::Details);
    sees!(run, Screen::Details { said: Said::Nothing, .. });
}

#[tokio::test(start_paused = true)]
async fn an_update_waits_until_the_agent_has_nothing_to_do() {
    let world = World {
        here: Here::Running,
        condition: Condition::Working,
        update: true,
        pauses: VecDeque::from([Pause::Busy, Pause::Busy, Pause::Ready]),
        ..World::default()
    };
    let run = Run::new(world, Some(installed()));
    sees!(run, Screen::Home { .. });
    assert!(!run.did("fetch update"));
    sees!(run, Screen::Home { updating: true, .. });
    sees!(run, Screen::Home { updating: false, .. });
    assert_eq!(run.log().iter().filter(|line| *line == "update").count(), 1);
}

#[tokio::test(start_paused = true)]
async fn chatgpt_is_connected_with_a_code_on_openai_s_page() {
    let chatgpt = vec![
        ChatgptEvent::Code { code: "GR7K-Q2MX".into(), url: "https://auth.openai.com/codex/device".into() },
        ChatgptEvent::Connected,
    ];
    let world = World { here: Here::Running, condition: Condition::Working, chatgpt, ..World::default() };
    let run = Run::new(world, Some(installed()));
    sees!(run, Screen::Home { .. });
    run.press(Action::ChoosePlan);
    sees!(run, Screen::Brain { plan: Plan::Credits, .. });
    run.change(|world| world.plan = Plan::Chatgpt);
    run.press(Action::UsePlan { plan: Plan::Chatgpt });
    sees!(run, Screen::Home { plan: Plan::Chatgpt, .. });
}

#[tokio::test(start_paused = true)]
async fn the_code_for_claude_goes_to_claude_code_and_nowhere_else() {
    let run = Run::new(
        World { here: Here::Running, condition: Condition::Working, ..World::default() },
        Some(installed()),
    );
    let mut pane = run.program.pane.subscribe();
    sees!(run, Screen::Home { .. });
    run.press(Action::ChoosePlan);
    sees!(run, Screen::Brain { .. });
    run.press(Action::UsePlan { plan: Plan::Claude });
    sees!(run, Screen::Claude);
    assert_eq!(pane.recv().await.unwrap(), b"Paste the code here");
    run.press(Action::PaneInput { text: "code\r".into() });
    sees!(run, Screen::Home { plan: Plan::Claude, .. });
    assert!(run.did("typed 5 bytes") && run.did("use claude"));
}

#[tokio::test(start_paused = true)]
async fn removing_takes_everything_away_and_starts_over() {
    let run = Run::new(
        World { here: Here::Running, condition: Condition::Working, ..World::default() },
        Some(installed()),
    );
    sees!(run, Screen::Home { .. });
    run.press(Action::AskRemove);
    sees!(run, Screen::Remove { freed_bytes: Some(6_400_000_000) });
    run.press(Action::Back);
    sees!(run, Screen::Home { .. });
    run.press(Action::AskRemove);
    sees!(run, Screen::Remove { .. });
    run.press(Action::Remove);
    sees!(run, Screen::Removed);
    assert!(run.did("agent remove data=true") && run.did("engine remove") && run.did("autostart false"));
    assert_eq!(run.store.load(), Saved::default());
}

#[tokio::test(start_paused = true)]
async fn a_failure_can_be_reported_and_tried_again() {
    let world =
        World { here: Here::Running, condition: Condition::Broken("no config".into()), ..World::default() };
    let run = Run::new(world, Some(installed()));
    sees!(run, Screen::Failed { report: ReportState::None, removal: false });
    run.press(Action::SendReport);
    sees!(run, Screen::Failed { report: ReportState::Sent, .. });
    assert!(run.did("report openclaw"));
    run.press(Action::Next);
    sees!(run, Screen::Starting);
    run.change(|world| world.condition = Condition::Working);
    sees!(run, Screen::Home { .. });
    assert!(run.did("renew"), "perhaps a newer version works");
}

#[tokio::test(start_paused = true)]
async fn quit_stops_the_agent_and_the_next_start_brings_it_back() {
    let mut run = Run::new(
        World { here: Here::Running, condition: Condition::Working, ..World::default() },
        Some(installed()),
    );
    sees!(run, Screen::Home { .. });
    run.press(Action::Quit);
    (&mut run.work).await.unwrap();
    assert!(run.did("agent stop") && run.did("engine stop"));
    assert!(!run.store.load().stopped);
}

fn cloud(online: bool) -> Place {
    Place { place: PlaceKind::Cloud, online, blocked_by: None }
}

fn waiting() -> Saved {
    Saved { in_cloud: true, ..installed() }
}

#[tokio::test(start_paused = true)]
async fn move_here_on_a_computer_that_has_the_agent_asks_the_cloud_once() {
    let world = World {
        here: Here::Stopped,
        place: cloud(true),
        moves: VecDeque::from([Ok(Move::Moving)]),
        // Refused, asked for, refused by the old answer, handed over.
        conditions: VecDeque::from([
            Condition::Starting,
            Condition::InCloud,
            Condition::InCloud,
            Condition::InCloud,
            Condition::Offline,
            Condition::MovingIn,
            Condition::Starting,
            Condition::Elsewhere,
        ]),
        condition: Condition::Working,
        ..World::default()
    };
    let run = Run::new(world, Some(waiting()));
    sees!(run, Screen::Standby);
    run.press(Action::MoveHere);
    sees!(run, Screen::Moving);
    sees!(run, Screen::Home { .. });
    assert_eq!(run.times("move here"), 1, "{:?}", run.log());
    assert!(!run.store.load().in_cloud);
}

#[tokio::test(start_paused = true)]
async fn a_move_called_off_on_the_website_is_the_owners_decision_again() {
    let world = World {
        place: cloud(true),
        moves: VecDeque::from([Ok(Move::Moving)]),
        conditions: VecDeque::from([Condition::SignedOut]),
        condition: Condition::InCloud,
        ..World::default()
    };
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Cloud);
    run.press(Action::MoveHere);
    sees!(run, Screen::Installing { .. });
    sees!(run, Screen::Cloud);
    assert_eq!(run.times("move here"), 1);
    run.press(Action::StayInCloud);
    sees!(run, Screen::Standby);
    assert!(run.did("agent stop") && run.did("engine stop"), "it is not needed here now");
}

/// A move that the cloud machine does not finish, after the program has waited long enough.
async fn stuck_move(place: Place) -> Run {
    let world = World {
        place,
        moves: VecDeque::from([Ok(Move::Moving)]),
        conditions: VecDeque::from([Condition::SignedOut, Condition::Starting]),
        condition: Condition::Elsewhere,
        ..World::default()
    };
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Cloud);
    run.press(Action::MoveHere);
    sees!(run, Screen::Moving);
    run
}

#[tokio::test(start_paused = true)]
async fn a_long_move_is_said_to_be_long_and_still_ends_well() {
    let run = stuck_move(cloud(true)).await;
    sees!(run, Screen::Movefail);
    run.change(|world| world.condition = Condition::Working);
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn a_long_move_can_be_taken_back_while_the_agent_is_in_the_cloud() {
    let run = stuck_move(cloud(true)).await;
    sees!(run, Screen::Movefail);
    run.press(Action::StayInCloud);
    sees!(run, Screen::Standby);
    assert!(run.did("cancel move") && run.did("agent stop"));
}

#[tokio::test(start_paused = true)]
async fn a_move_that_the_cloud_finished_is_never_taken_back() {
    let run = stuck_move(cloud(true)).await;
    sees!(run, Screen::Movefail);
    run.change(|world| world.place.place = PlaceKind::Computer);
    run.press(Action::StayInCloud);
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert!(run.did("open https://app.example/team/hosting"));
    assert!(!run.did("agent stop"), "nothing works in the cloud any more");
    run.change(|world| world.condition = Condition::Working);
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn one_bad_answer_of_a_busy_computer_is_no_failure() {
    let run = Run::at_home(World::default()).await;
    run.change(|world| {
        world.conditions =
            [Condition::Broken("timed out".into()), Condition::Broken("timed out".into())].into();
    });
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(matches!(run.screen(), Screen::Home { .. }), "{:?}", run.screen());
    }
    assert!(run.world.lock().unwrap().conditions.is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_comes_back_ends_the_failure_by_itself() {
    let run = Run::at_home(World::default()).await;
    run.change(|world| world.condition = Condition::Silent);
    sees!(run, Screen::Failed { .. });
    run.change(|world| world.condition = Condition::Working);
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn space_taken_by_the_download_itself_does_not_stop_it() {
    let install = VecDeque::from([AgentError::Download("reset".into())]);
    let mut world = World { install, condition: Condition::SignedOut, ..World::default() };
    world.facts.free_disk_bytes = 9_000_000_000;
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Download);
    run.change(|world| world.facts.free_disk_bytes = 5_000_000_000);
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn a_disk_that_fills_up_on_the_way_is_said_with_a_number_that_helps() {
    let install = VecDeque::from([AgentError::NoSpace]);
    let mut world = World { install, condition: Condition::SignedOut, ..World::default() };
    world.facts.free_disk_bytes = 9_000_000_000;
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Signin { code: Some(_), .. });
    run.change(|world| world.facts.free_disk_bytes = 200_000_000);
    let screen = sees!(run, Screen::Disk { .. });
    assert_eq!(screen, Screen::Disk { need_bytes: 4_000_000_000, free_bytes: 200_000_000 });
}

#[tokio::test(start_paused = true)]
async fn the_sign_in_of_the_plan_in_use_can_be_renewed() {
    let run = Run::at_home(World { plan: Plan::Claude, plan_signed_out: true, ..World::default() }).await;
    sees!(run, Screen::Home { plan: Plan::Claude, plan_signed_out: true, .. });
    run.press(Action::ChoosePlan);
    sees!(run, Screen::Brain { plan: Plan::Claude, plan_signed_out: true });
    run.press(Action::UsePlan { plan: Plan::Claude });
    sees!(run, Screen::Claude);
    run.change(|world| world.plan_signed_out = false);
    run.press(Action::PaneInput { text: "code\r".into() });
    sees!(run, Screen::Home { plan: Plan::Claude, plan_signed_out: false, .. });
}

#[tokio::test(start_paused = true)]
async fn presses_are_heard_while_the_cloud_is_asked_why() {
    let world = World {
        here: Here::Running,
        condition: Condition::Idle,
        place: Place { place: PlaceKind::Computer, online: true, blocked_by: Some(Block::NoCredits) },
        place_takes: Duration::from_secs(2),
        ..World::default()
    };
    let run = Run::new(world, Some(installed()));
    sees!(run, Screen::Blocked { reason: Block::NoCredits });
    let asked = run.times("ask place");
    for _ in 0..600 {
        run.press(Action::OpenPage);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(run.times("open https://app.example/settings/billing"), 600);
    let asked = run.times("ask place") - asked;
    assert!((9..=11).contains(&asked), "once a minute, not {asked} times in ten");
    // One lost answer does not change the reason.
    run.change(|world| world.places = [Err(CloudError::Busy)].into());
    tokio::time::sleep(Duration::from_secs(70)).await;
    assert_eq!(run.screen(), Screen::Blocked { reason: Block::NoCredits });
}

#[tokio::test(start_paused = true)]
async fn stop_is_heard_while_an_update_waits_for_a_quiet_moment() {
    let run =
        Run::at_home(World { update: true, pause_takes: Duration::from_secs(100), ..World::default() }).await;
    while !run.did("pause long=false") {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    run.press(Action::Stop);
    sees!(run, Screen::Stopped);
    assert!(run.did("agent stop") && !run.did("update"));
}

#[tokio::test(start_paused = true)]
async fn after_a_day_an_update_no_longer_waits_for_a_quiet_hour() {
    let run = Run::at_home(World { update: true, ..World::default() }).await;
    tokio::time::sleep(Duration::from_secs(23 * 60 * 60)).await;
    assert!(run.did("pause long=false") && !run.did("pause long=true"));
    tokio::time::sleep(Duration::from_secs(2 * 60 * 60)).await;
    assert!(run.did("pause long=true"));
}

#[tokio::test(start_paused = true)]
async fn an_agent_of_the_command_is_updated_right_after_it_was_taken_over() {
    let world = World {
        docker: Here::Running,
        condition: Condition::Working,
        update: true,
        pauses: VecDeque::from([Pause::Ready]),
        ..World::default()
    };
    let run = Run::new(world, None);
    sees!(run, Screen::Found);
    run.press(Action::Next);
    sees!(run, Screen::Home { .. });
    tokio::time::sleep(Duration::from_secs(90)).await;
    assert!(run.did("update"));
}

#[tokio::test(start_paused = true)]
async fn too_often_does_not_make_the_buttons_deaf() {
    let world = World {
        poll_errors: VecDeque::from([CloudError::TooOften]),
        condition: Condition::SignedOut,
        ..World::default()
    };
    let mut run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Signin { code: Some(_), .. });
    tokio::time::sleep(Duration::from_secs(10)).await;
    run.press(Action::OpenPage);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(run.times("open https://app.example/auth/device?code=KTRW-93PX&from=desktop"), 2);
    run.press(Action::Quit);
    tokio::time::timeout(Duration::from_secs(1), &mut run.work).await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_signed_out_computer_does_not_stay_busy_with_nothing() {
    let run = Run::at_home(World::default()).await;
    run.change(|world| world.condition = Condition::SignedOut);
    sees!(run, Screen::SignedOut);
    assert!(run.did("agent stop") && run.did("engine stop") && run.did("awake false"));
    run.press(Action::Next);
    sees!(run, Screen::Home { .. });
    assert!(run.did("agent sign-in Owner"));
}

#[tokio::test(start_paused = true)]
async fn a_program_opened_from_its_disk_image_asks_to_be_moved() {
    let run = Run::new(World { check: Check::Misplaced, ..World::default() }, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Applications);
}

fn in_docker() -> Saved {
    Saved { holder: Holder::Docker, stopped: true, ..installed() }
}

fn in_docker_working() -> Saved {
    Saved { holder: Holder::Docker, ..installed() }
}

#[tokio::test(start_paused = true)]
async fn an_agent_in_a_sleeping_docker_is_removed_after_docker_woke_up() {
    let run = Run::new(World { by_command: true, ..World::default() }, Some(in_docker()));
    sees!(run, Screen::Stopped);
    run.press(Action::AskRemove);
    sees!(run, Screen::Remove { .. });
    run.press(Action::Remove);
    sees!(run, Screen::Removed);
    assert!(run.did("engine start") && run.did("agent remove data=true"));
    assert!(!run.dir.path().join("sellerclaw-agent").exists(), "the next start must not find it again");
}

#[tokio::test(start_paused = true)]
async fn a_removal_that_cannot_be_done_is_never_called_done() {
    let world = World { by_command: true, docker_wakes: false, ..World::default() };
    let run = Run::new(world, Some(in_docker()));
    sees!(run, Screen::Stopped);
    run.press(Action::AskRemove);
    sees!(run, Screen::Remove { .. });
    run.press(Action::Remove);
    sees!(run, Screen::Failed { removal: true, .. });
    assert!(run.store.load().removing && run.dir.path().join("sellerclaw-agent").exists());
    // The owner started Docker.
    run.change(|world| world.docker_wakes = true);
    run.press(Action::Next);
    sees!(run, Screen::Removed);
    assert!(!run.did("agent start"));
}

#[tokio::test(start_paused = true)]
async fn a_failed_removal_can_be_given_up() {
    let removal = VecDeque::from([AgentError::Failed("volume is in use".into())]);
    let run = Run::at_home(World { removal, ..World::default() }).await;
    run.press(Action::AskRemove);
    sees!(run, Screen::Remove { .. });
    run.press(Action::Remove);
    sees!(run, Screen::Failed { removal: true, .. });
    run.press(Action::Back);
    sees!(run, Screen::Home { .. });
    assert!(!run.store.load().removing);
}

#[tokio::test(start_paused = true)]
async fn a_machine_of_our_own_goes_whatever_the_agent_in_it_says() {
    let removal = VecDeque::from([AgentError::Failed("read-only file system".into())]);
    let run = Run::at_home(World { wsl: true, removal, ..World::default() }).await;
    run.press(Action::AskRemove);
    sees!(run, Screen::Remove { .. });
    run.press(Action::Remove);
    sees!(run, Screen::Removed);
    assert!(run.did("agent sign-out") && run.did("engine remove"));

    // The uninstaller has closed the program: nothing is started only to say goodbye.
    let gone = Arc::new(Mutex::new(World { wsl: true, here: Here::Stopped, ..World::default() }));
    let (parts, _dir) = parts(&gone, Some(installed()));
    assert!(uninstall(parts, true).await);
    let log = gone.lock().unwrap().log.clone();
    assert!(log.contains(&"engine remove".into()));
    assert!(!log.iter().any(|line| line.starts_with("agent") || line == "engine start"), "{log:?}");
}

#[tokio::test(start_paused = true)]
async fn whoever_works_in_linux_is_warned_before_windows_updates_it() {
    for stops_others in [true, false] {
        let run = Run::new(World { check: Check::Permission, stops_others, ..World::default() }, None);
        sees!(run, Screen::Welcome { .. });
        run.press(Action::Next);
        let screen = sees!(run, Screen::Permission { .. });
        assert_eq!(screen, Screen::Permission { stops_others });
    }
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_removal_is_finished_by_the_next_start() {
    let run = Run::new(World::default(), Some(Saved { removing: true, ..installed() }));
    sees!(run, Screen::Removed);
    assert!(run.did("engine remove") && !run.did("install"));
    assert_eq!(run.store.load(), Saved::default());
}

#[tokio::test(start_paused = true)]
async fn the_program_is_replaced_only_when_the_agent_is_free() {
    let run = Run::at_home(World { pauses: VecDeque::from([Pause::Busy]), ..World::default() }).await;
    run.press(Action::MakeWay);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(matches!(run.screen(), Screen::Home { .. }) && !run.did("agent stop"));

    run.change(|world| world.pauses = [Pause::Ready].into());
    run.press(Action::MakeWay);
    sees!(run, Screen::Updating);
    assert!(run.did("agent stop") && run.did("engine stop"));
    assert!(!run.store.load().stopped, "the new program starts it again");
    // The installer did not start.
    run.press(Action::Next);
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn a_stopped_agent_stays_stopped_through_an_update_of_the_program() {
    let run = Run::new(World::default(), Some(Saved { stopped: true, ..installed() }));
    sees!(run, Screen::Stopped);
    run.press(Action::MakeWay);
    sees!(run, Screen::Updating);
    run.press(Action::Next);
    sees!(run, Screen::Stopped);
}

#[tokio::test(start_paused = true)]
async fn the_uninstaller_stops_the_agent_or_takes_all_of_it() {
    let world = || Arc::new(Mutex::new(World { here: Here::Running, ..World::default() }));
    let log = |world: &Shared| world.lock().unwrap().log.clone();

    let kept = world();
    let (parts_kept, _dir) = parts(&kept, Some(installed()));
    assert!(uninstall(parts_kept, false).await);
    assert_eq!(log(&kept), ["awake false", "agent stop", "engine stop"]);

    let gone = world();
    let (parts_gone, _dir) = parts(&gone, Some(installed()));
    assert!(uninstall(parts_gone, true).await);
    assert!(log(&gone).contains(&"agent remove data=true".into()));
    assert!(log(&gone).contains(&"engine remove".into()));

    let refused = world();
    refused.lock().unwrap().removal = [AgentError::Failed("volume is in use".into())].into();
    let (parts_refused, _dir) = parts(&refused, Some(installed()));
    assert!(!uninstall(parts_refused, true).await);
}

#[tokio::test(start_paused = true)]
async fn a_broken_download_before_the_question_goes_on_by_itself() {
    let world = World {
        check: Check::Permission,
        permit: Some(Err(EngineError::Download("reset".into()))),
        condition: Condition::SignedOut,
        ..World::default()
    };
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Permission { .. });
    run.press(Action::Next);
    sees!(run, Screen::Download);
    sees!(run, Screen::Home { .. });
    assert_eq!(run.times("permit"), 2);
}

#[tokio::test(start_paused = true)]
async fn a_failure_before_the_sign_in_can_be_reported_too() {
    let world = World {
        check: Check::Permission,
        permit: Some(Err(EngineError::Failed("dism 87".into()))),
        ..World::default()
    };
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Permission { .. });
    run.press(Action::Next);
    sees!(run, Screen::Failed { .. });
    run.press(Action::SendReport);
    sees!(run, Screen::Signin { code: Some(_), .. });
    sees!(run, Screen::Failed { report: ReportState::Sent, removal: false });
    assert!(run.did("report permission"));
}

#[tokio::test(start_paused = true)]
async fn wsl_is_not_started_only_to_be_stopped() {
    for wsl in [true, false] {
        let run = Run::new(World { wsl, ..World::default() }, Some(Saved { stopped: true, ..installed() }));
        sees!(run, Screen::Stopped);
        run.press(Action::Quit);
        run.work.await.unwrap();
        let log = run.world.lock().unwrap().log.clone();
        // What Podman runs outlives the program that started it.
        assert_eq!(log.contains(&"agent stop".to_owned()), !wsl, "{log:?}");
    }

    let run = Run::at_home(World { wsl: true, ..World::default() }).await;
    run.press(Action::Quit);
    run.work.await.unwrap();
    assert!(run.world.lock().unwrap().log.contains(&"agent stop".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn a_press_during_an_update_waits_for_its_end_and_quit_does_not() {
    let updating = || World {
        update: true,
        pauses: VecDeque::from([Pause::Ready]),
        update_takes: Duration::from_secs(120),
        ..World::default()
    };
    let run = Run::at_home(updating()).await;
    sees!(run, Screen::Home { updating: true, .. });
    tokio::time::sleep(Duration::from_secs(1)).await;
    run.press(Action::Stop);
    sees!(run, Screen::Stopped);
    let log = run.log();
    let at = |what: &str| log.iter().position(|line| line == what).unwrap();
    assert!(at("updated") < at("agent stop"), "{log:?}");

    let run = Run::at_home(updating()).await;
    sees!(run, Screen::Home { updating: true, .. });
    tokio::time::sleep(Duration::from_secs(1)).await;
    run.press(Action::Quit);
    tokio::time::timeout(Duration::from_secs(5), run.work).await.unwrap().unwrap();
    let log = run.world.lock().unwrap().log.clone();
    assert!(log.contains(&"agent stop".to_owned()) && !log.contains(&"updated".to_owned()), "{log:?}");
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_never_comes_up_is_a_failure_with_a_way_out() {
    let run = Run::at_home(World::default()).await;
    // It falls and is started again, and the next minute the same.
    let mut round = vec![Condition::Starting; 10];
    round.push(Condition::Broken("exit 1".into()));
    run.change(|world| {
        world.conditions = round.iter().cycle().take(1000).cloned().collect();
        world.condition = Condition::Starting;
    });
    sees!(run, Screen::Starting);
    let began = tokio::time::Instant::now();
    sees!(run, Screen::Failed { removal: false, .. });
    let took = began.elapsed().as_secs();
    assert!((800..1000).contains(&took), "{took}");
    run.change(|world| {
        world.conditions.clear();
        world.condition = Condition::Working;
    });
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn autostart_comes_back_after_the_program_was_removed_and_installed_again() {
    let world: Shared = Arc::new(Mutex::new(World::default()));
    let (parts, dir) = parts(&world, Some(Saved { stopped: true, ..installed() }));
    assert!(uninstall(parts, false).await);
    let saved = Store::new(dir.path()).load();
    assert!(saved.autostart_lost && !world.lock().unwrap().log.contains(&"autostart true".to_owned()));

    let run = Run::new(World::default(), Some(saved));
    sees!(run, Screen::Stopped);
    assert_eq!(run.times("autostart true"), 1);
    assert!(!run.store.load().autostart_lost);

    // Switched off, it stays off.
    let off = Saved { autostart: false, autostart_lost: true, stopped: true, ..installed() };
    let run = Run::new(World::default(), Some(off));
    sees!(run, Screen::Stopped);
    assert!(!run.did("autostart true"));
}

#[tokio::test(start_paused = true)]
async fn a_computer_with_another_processor_is_sent_to_the_cloud() {
    let run = Run::new(World { check: Check::OtherProcessor, ..World::default() }, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Processor);
    assert!(!run.did("ask for a code") && !run.did("prepare"));
    run.press(Action::UseCloud);
    sees!(run, Screen::Web);
    run.press(Action::Back);
    sees!(run, Screen::Processor);
}

/// The last screen of so many hours, and all that were seen.
async fn hours(run: &Run, hours: u64) -> Vec<Screen> {
    let mut view = run.program.view.clone();
    let mut seen = vec![run.screen()];
    let _ = tokio::time::timeout(Duration::from_secs(hours * 3600), async {
        while view.changed().await.is_ok() {
            seen.push(view.borrow().screen.clone());
        }
    })
    .await;
    seen
}

#[tokio::test(start_paused = true)]
async fn a_version_that_loses_the_cloud_again_and_again_waits_for_a_mended_one() {
    let round = [Condition::Stuck, Condition::Silent, Condition::Starting];
    let conditions = round.iter().cloned().cycle().take(30_000).collect();
    let world = World { here: Here::Running, conditions, ..World::default() };
    let run = Run::new(world, Some(installed()));
    let failed = sees!(run, Screen::Failed { .. });
    assert_eq!(failed, Screen::Failed { removal: false, report: ReportState::None });
    hours(&run, 13).await;
    assert_eq!(run.times("renew"), 2, "a newer version is looked for without the owner");
    run.change(|world| {
        world.conditions.clear();
        world.condition = Condition::Working;
    });
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_only_cannot_reach_the_cloud_is_updated_too() {
    let world = World { update: true, pauses: VecDeque::from([Pause::Ready]), ..World::default() };
    let run = Run::at_home(world).await;
    run.change(|world| world.condition = Condition::Offline);
    sees!(run, Screen::Offline);
    hours(&run, 1).await;
    assert!(run.did("updated"));
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_waits_after_the_reason_is_gone_was_not_stopped_by_the_owner() {
    let blocked = |blocked_by| Place { place: PlaceKind::Computer, online: true, blocked_by };
    let world =
        World { condition: Condition::Idle, place: blocked(Some(Block::NoCredits)), ..World::default() };
    let run = Run::new(World { here: Here::Running, ..world }, Some(installed()));
    sees!(run, Screen::Blocked { reason: Block::NoCredits });
    run.change(|world| world.place = blocked(None));
    sees!(run, Screen::Blocked { reason: Block::Other });
}

#[tokio::test(start_paused = true)]
async fn a_question_left_open_does_not_leave_the_agent_alone() {
    for screen in ["brain", "plan failed", "claude", "remove"] {
        let run = Run::at_home(World { pane_ends_well: false, ..World::default() }).await;
        run.press(if screen == "remove" { Action::AskRemove } else { Action::ChoosePlan });
        match screen {
            "remove" => drop(sees!(run, Screen::Remove { freed_bytes: Some(_) })),
            _ => drop(sees!(run, Screen::Brain { .. })),
        }
        if matches!(screen, "plan failed" | "claude") {
            run.press(Action::UsePlan { plan: Plan::Claude });
            sees!(run, Screen::Claude);
        }
        if screen == "plan failed" {
            tokio::time::sleep(Duration::from_secs(1)).await;
            run.press(Action::PaneInput { text: "no".into() });
            sees!(run, Screen::PlanFailed { .. });
        }
        // The window is closed, and at night the agent falls.
        run.change(|world| world.conditions = [Condition::Stuck].into());
        sees!(run, Screen::Home { .. });
        hours(&run, 1).await;
        assert!(run.did("agent restart"), "{screen}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_agent_whose_docker_was_uninstalled_does_not_keep_the_owner_from_a_new_one() {
    // The command's file outlived Docker.
    let run = Run::new(World { by_command: true, docker_gone: true, ..World::default() }, None);
    sees!(run, Screen::Welcome { .. });

    let run = Run::new(World { docker_gone: true, ..World::default() }, Some(in_docker_working()));
    sees!(run, Screen::Welcome { .. });
    assert_eq!(run.store.load().stage, Stage::Fresh);
    run.press(Action::Next);
    sees!(run, Screen::Signin { .. });

    let gone = World { by_command: true, docker_gone: true, ..World::default() };
    let run = Run::new(gone, Some(Saved { removing: true, ..in_docker_working() }));
    sees!(run, Screen::Removed);
    assert!(!run.did("engine start"));
}

#[tokio::test(start_paused = true)]
async fn an_update_does_not_fill_the_last_of_the_disk() {
    let mut world = World { update: true, pauses: VecDeque::from([Pause::Ready]), ..World::default() };
    world.facts.free_disk_bytes = 2_000_000_000;
    let run = Run::at_home(world).await;
    sees!(run, Screen::Home { needs_bytes: Some(6_000_000_000), .. });
    hours(&run, 24).await;
    assert!(!run.did("fetch update"));
    run.change(|world| world.facts.free_disk_bytes = 9_000_000_000);
    sees!(run, Screen::Home { needs_bytes: None, updating: false, .. });
    hours(&run, 1).await;
    assert!(run.did("updated"));
}

#[tokio::test(start_paused = true)]
async fn a_start_that_failed_on_a_busy_computer_is_tried_again_by_itself() {
    let world = World { here: Here::Stopped, condition: Condition::Working, ..World::default() };
    let busy = VecDeque::from(["no answer in time", "no answer in time"]);
    let run = Run::new(World { engine_troubles: busy.clone(), ..world }, Some(installed()));
    sees!(run, Screen::Failed { .. });
    sees!(run, Screen::Home { .. });

    // The owner has quit Docker, and nobody opens it but them.
    let world = World { docker: Here::Nothing, docker_wakes: false, ..World::default() };
    let run = Run::new(World { engine_troubles: busy, ..world }, Some(in_docker_working()));
    sees!(run, Screen::Failed { .. });
    let before = run.times("engine start");
    hours(&run, 24).await;
    assert_eq!(run.times("engine start"), before);
    run.change(|world| (world.docker, world.condition) = (Here::Running, Condition::Working));
    sees!(run, Screen::Home { .. });
}

#[tokio::test(start_paused = true)]
async fn one_missed_answer_does_not_break_a_long_move() {
    let mut conditions = VecDeque::from([Condition::SignedOut]);
    conditions.extend(std::iter::repeat_n(Condition::MovingIn, 90));
    conditions.extend([Condition::Silent, Condition::MovingIn]);
    let world = World {
        place: cloud(true),
        moves: VecDeque::from([Ok(Move::Moving)]),
        conditions,
        condition: Condition::Working,
        ..World::default()
    };
    let run = Run::new(world, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Cloud);
    run.press(Action::MoveHere);
    let seen = sees!(run, Screen::Home { .. } | Screen::Failed { .. });
    assert!(matches!(seen, Screen::Home { .. }), "{seen:?}");
}

#[tokio::test(start_paused = true)]
async fn a_computer_that_slept_all_night_is_not_taken_for_a_broken_agent() {
    let run = Run::at_home(World::default()).await;
    run.change(|world| {
        world.asleep = Duration::from_secs(8 * 3600);
        world.conditions = [Condition::Silent, Condition::Silent].into();
    });
    let seen = hours(&run, 9).await;
    assert!(!seen.iter().any(|screen| matches!(screen, Screen::Failed { .. })), "{seen:?}");
    assert!(matches!(run.screen(), Screen::Home { .. }));
}

#[tokio::test(start_paused = true)]
async fn a_sign_in_for_a_report_can_be_left() {
    let world = World { engine_troubles: ["no answer in time"].into(), ..World::default() };
    // Nothing is in the engine that could tell the account, and nobody approves.
    let run = Run::new(World { polls: [Poll::Expired].into(), ..world }, Some(installed()));
    for leave_at_expired in [false, true] {
        sees!(run, Screen::Failed { .. });
        run.press(Action::SendReport);
        sees!(run, Screen::Signin { code: Some(_), cancel: true });
        if leave_at_expired {
            run.change(|world| world.polls = [Poll::Expired].into());
            sees!(run, Screen::Expired { cancel: true });
        }
        run.press(Action::Back);
        sees!(run, Screen::Failed { removal: false, .. });
    }
}

#[tokio::test(start_paused = true)]
async fn a_sign_in_for_a_report_that_nobody_ends_does_not_leave_the_agent_down() {
    let refused = || CloudError::Refused { status: 403, message: "no".into() };
    for (polls, refusal) in [(vec![], None), (vec![Poll::Expired], None), (vec![], Some(refused()))] {
        let world = World {
            engine_troubles: ["no answer in time"].into(),
            condition: Condition::Working,
            polls: polls.into(),
            poll_errors: refusal.into_iter().collect(),
            ..World::default()
        };
        let run = Run::new(world, Some(installed()));
        sees!(run, Screen::Failed { .. });
        run.press(Action::SendReport);
        sees!(run, Screen::Signin { .. });
        run.change(|world| world.here = Here::Running);
        hours(&run, 2).await;
        assert!(matches!(run.screen(), Screen::Home { .. }), "{:?}", run.screen());
    }
}

#[tokio::test(start_paused = true)]
async fn whatever_failed_on_a_computer_with_an_agent_is_tried_again_by_itself() {
    let broken = || VecDeque::from(["no answer in time"]);
    let world = || World { here: Here::Running, condition: Condition::Working, ..World::default() };

    // The program came with a new engine, and the disk is busy.
    let prepare = World { check: Check::Prepare, prepare_troubles: broken(), ..world() };
    let run = Run::new(prepare, Some(installed()));
    sees!(run, Screen::Failed { .. });
    sees!(run, Screen::Home { .. });

    let install = [AgentError::Failed("no answer in time".into())].into();
    let run = Run::new(World { here: Here::Nothing, install, ..world() }, Some(installed()));
    sees!(run, Screen::Failed { .. });
    sees!(run, Screen::Home { .. });

    // In the owner's Docker, too: our restart stopped it there, and not the owner.
    for saved in [installed(), in_docker_working()] {
        let stuck = World { docker: Here::Running, restart_troubles: broken(), ..world() };
        let run = Run::new(stuck, Some(saved));
        sees!(run, Screen::Home { .. });
        run.change(|world| world.condition = Condition::Stuck);
        sees!(run, Screen::Failed { .. });
        run.change(|world| world.condition = Condition::Silent);
        tokio::time::sleep(Duration::from_secs(90)).await;
        run.change(|world| world.condition = Condition::Working);
        sees!(run, Screen::Home { .. });
        assert!(!run.store.load().stopped);
        assert!(
            run.log().iter().rev().take_while(|line| *line != "agent restart").any(|l| l == "agent start")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_does_not_answer_is_restarted_once_before_it_is_a_failure() {
    let run = Run::at_home(World { restarted: Some(Condition::Working), ..World::default() }).await;
    for times in 1..3 {
        run.change(|world| world.condition = Condition::Silent);
        sees!(run, Screen::Starting);
        sees!(run, Screen::Home { .. });
        assert_eq!(run.times("agent restart"), times);
    }

    let run = Run::at_home(World::default()).await;
    run.change(|world| world.condition = Condition::Silent);
    sees!(run, Screen::Failed { .. });
    assert_eq!(run.times("agent restart"), 1);
    run.press(Action::Next);
    sees!(run, Screen::Starting);
    run.change(|world| world.restarted = Some(Condition::Working));
    sees!(run, Screen::Home { .. });
    assert_eq!(run.times("agent restart"), 2, "a press helps again");

    // Right after the installation, too.
    let run = Run::new(World { restarted: Some(Condition::Working), ..World::default() }, None);
    sees!(run, Screen::Welcome { .. });
    run.press(Action::Next);
    sees!(run, Screen::Home { .. });
    assert_eq!(run.times("agent restart"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_start_after_a_stop_is_the_owners_word_even_when_it_fails() {
    let world = World { here: Here::Stopped, condition: Condition::Working, ..World::default() };
    let world = World { engine_troubles: ["busy", "busy", "busy"].into(), ..world };
    let run = Run::new(world, Some(Saved { stopped: true, ..installed() }));
    sees!(run, Screen::Stopped);
    run.press(Action::Start);
    sees!(run, Screen::Failed { .. });
    assert!(!run.store.load().stopped);
    run.press(Action::Next);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(run.times("engine start"), 2);
    sees!(run, Screen::Home { .. });
    assert_eq!(run.times("engine start"), 4);
}

#[tokio::test(start_paused = true)]
async fn what_the_command_did_to_its_agent_is_not_undone() {
    let world = || World { docker: Here::Running, condition: Condition::Working, ..World::default() };
    // `sellerclaw-agent uninstall`, `sellerclaw-agent stop`
    for here in [Here::Nothing, Here::Stopped] {
        let run = Run::new(World { docker_gone: false, ..world() }, Some(in_docker_working()));
        sees!(run, Screen::Home { .. });
        run.change(|world| {
            (world.docker_awake, world.docker, world.condition) = (true, here, Condition::Silent)
        });
        if here == Here::Stopped {
            sees!(run, Screen::Stopped);
            assert!(run.store.load().stopped);
        } else {
            sees!(run, Screen::Welcome { .. });
        }
        hours(&run, 24).await;
        assert_eq!(run.times("agent start"), 1);
        assert!(!run.did("install") && !run.did("ask for a code") && !run.did("agent restart"));

        // The program was closed at that time.
        let run = Run::new(World { docker_awake: true, docker: here, ..world() }, Some(in_docker_working()));
        if here == Here::Nothing {
            sees!(run, Screen::Welcome { .. });
            hours(&run, 24).await;
            assert!(!run.did("install") && !run.did("ask for a code"));
        }
    }

    // After a restart of the computer Docker still sleeps, and only then it is seen.
    let run = Run::new(World { docker_empty: true, ..World::default() }, Some(in_docker_working()));
    sees!(run, Screen::Welcome { .. });
    assert!(run.did("engine start") && !run.did("install"));
}

#[tokio::test(start_paused = true)]
async fn a_failure_on_the_way_does_not_forget_the_move() {
    let world = World { place: cloud(false), engine_troubles: ["busy"].into(), ..World::default() };
    let world = World { here: Here::Stopped, condition: Condition::InCloud, ..world };
    let run = Run::new(world, Some(Saved { in_cloud: true, ..installed() }));
    sees!(run, Screen::Standby);
    run.press(Action::MoveHere);
    sees!(run, Screen::Failed { .. });
    run.press(Action::Next);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(run.times("move here"), 1);
    assert!(!run.store.load().in_cloud);
}

#[tokio::test(start_paused = true)]
async fn an_update_that_is_here_needs_no_more_space() {
    let world = World { update: true, pauses: vec![Pause::Busy; 5 * 60].into(), ..World::default() };
    let mut world = World { ..world };
    world.facts.free_disk_bytes = 9_000_000_000;
    let run = Run::at_home(world).await;
    hours(&run, 1).await;
    assert_eq!(run.times("fetch update"), 1);
    run.change(|world| world.facts.free_disk_bytes = 5_000_000_000);
    let seen = hours(&run, 7).await;
    assert!(
        !seen.iter().any(|screen| matches!(screen, Screen::Home { needs_bytes: Some(_), .. })),
        "{seen:?}"
    );
    assert!(!run.did("updated") && run.times("fetch update") == 1);
}

#[tokio::test(start_paused = true)]
async fn a_warning_about_the_disk_goes_with_the_update() {
    let mut world = World { update: true, pauses: [Pause::Ready].into(), ..World::default() };
    world.facts.free_disk_bytes = 2_000_000_000;
    let run = Run::at_home(world).await;
    sees!(run, Screen::Home { needs_bytes: Some(_), .. });
    run.change(|world| world.facts.free_disk_bytes = 9_000_000_000);
    sees!(run, Screen::Home { updating: true, needs_bytes: None, .. });
}

#[tokio::test(start_paused = true)]
async fn stop_is_heard_while_the_agent_is_restarted() {
    let run = Run::at_home(World { restart_takes: Duration::from_secs(35), ..World::default() }).await;
    run.change(|world| world.conditions = [Condition::Stuck].into());
    sees!(run, Screen::Starting);
    tokio::time::sleep(Duration::from_secs(5)).await;
    run.press(Action::Stop);
    sees!(run, Screen::Stopped);
    let log = run.log();
    let at = |what: &str| log.iter().position(|line| line == what).unwrap();
    assert!(at("agent restart") < at("agent stop"));
}

#[tokio::test(start_paused = true)]
async fn a_mended_version_is_not_downloaded_onto_a_full_disk() {
    let run = Run::at_home(World::default()).await;
    run.change(|world| {
        world.condition = Condition::Broken("config".into());
        world.facts.free_disk_bytes = 1_000_000_000;
    });
    sees!(run, Screen::Failed { .. });
    hours(&run, 13).await;
    assert!(!run.did("renew"));
    run.change(|world| world.facts.free_disk_bytes = 9_000_000_000);
    hours(&run, 7).await;
    assert_eq!(run.times("renew"), 1);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_works_on_is_not_called_stopped() {
    // The engine does not say how it is, and stops the agent all the same.
    let run = Run::at_home(World::default()).await;
    run.change(|world| world.engine_silent = true);
    run.press(Action::Stop);
    let pressed = tokio::time::Instant::now();
    sees!(run, Screen::Stopped);
    assert!(run.did("agent stop") && run.did("engine stop"));
    assert!(pressed.elapsed() < Duration::from_secs(15), "Quit has only a minute for all of it");

    // One bad answer is not the end of it.
    let run = Run::at_home(World { stop_troubles: ["no answer in time"].into(), ..World::default() }).await;
    run.press(Action::Stop);
    sees!(run, Screen::Stopped);
    assert_eq!(run.times("agent stop"), 2);

    let run = Run::at_home(World { stop_troubles: ["no"; 3].into(), ..World::default() }).await;
    run.press(Action::Stop);
    sees!(run, Screen::Stopping);
    sees!(run, Screen::Home { .. });
    assert!(!run.store.load().stopped);

    let world = World { here: Here::Running, engine_silent: true, ..World::default() };
    let world = Arc::new(Mutex::new(World { stop_troubles: ["no"].into(), ..world }));
    let (parts, _dir) = parts(&world, Some(installed()));
    assert!(!uninstall(parts, false).await, "and the uninstaller says so");
}
