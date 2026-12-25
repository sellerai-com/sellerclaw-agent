//! The agent is here: watching it, updating it, stopping and starting it.

use std::future::Future;
use std::pin::pin;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use super::{Failure, Flow, Next, Or, POLL, Quit, RETRY, Step};
use super::{agent_failed, engine_failed, failed, installing, not_ready, show};
use crate::agent::{AgentError, Condition, Here, Pause};
use crate::cloud::Block;
use crate::config::{HEALTH_TIMEOUT_S, UPDATE_DISK_BYTES};
use crate::engine::{Check, EngineError, EngineKind};
use crate::report::Report;
use crate::saved::{Holder, Stage};
use crate::view::{Action, ReportState, Screen};

/// A short loss of connection is not worth a word.
const OFFLINE_AFTER: Duration = Duration::from_secs(20);
/// After a power loss the cloud still sees the old session for a minute.
const ELSEWHERE_AFTER: Duration = Duration::from_secs(90);
const IDLE_AFTER: Duration = Duration::from_secs(60);
/// OpenClaw is started again by itself, and a computer that just woke up answers late.
const BROKEN_AFTER: Duration = Duration::from_secs(60);
/// Starting takes a minute or two, on a slow computer a few.
const STARTS_WITHIN: Duration = Duration::from_secs(15 * 60);
/// A question to the agent that takes longer: the computer slept, and on Windows the clock went on.
const ASLEEP: Duration = Duration::from_secs(5 * 60);
/// The code of a sign-in lives for 15 minutes. After that nobody is there, and the agent needs a hand.
const REPORT_SIGN_IN: Duration = Duration::from_secs(60 * 60);
/// Nobody who closes the program waits longer than a minute: most of it belongs to the agent.
const LOOK: Duration = Duration::from_secs(10);
const STOPS: u32 = 3;
const PLAN_EVERY: Duration = Duration::from_secs(30);
const WHY_EVERY: Duration = Duration::from_secs(60);

const UPDATE_FIRST: Duration = Duration::from_secs(10 * 60);
const UPDATE_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const UPDATE_TRY: Duration = Duration::from_secs(60);
/// The owner waits for it.
const UPDATE_ASKED: Duration = Duration::from_secs(10);
/// An agent with a job every few minutes never has a quiet hour ahead.
const UPDATE_LONG: Duration = Duration::from_secs(24 * 60 * 60);

/// After a failure the agent is started again by itself, the last pause over and over.
const AGAIN: [Duration; 3] =
    [Duration::from_secs(60), Duration::from_secs(5 * 60), Duration::from_secs(15 * 60)];

/// Where the next version of the agent stands.
#[derive(Default)]
pub(super) struct Update {
    check_at: Option<Instant>,
    try_at: Option<Instant>,
    /// Since then it is downloaded and waits for a quiet moment.
    pub(super) here_since: Option<Instant>,
    /// The owner does not want to wait for a quiet hour.
    pub(super) asked: bool,
    /// `None`: the disk is too full for it.
    pub(super) fetching: Option<JoinHandle<Result<Option<bool>, AgentError>>>,
    pub(super) short_of_disk: bool,
    /// The last look, at `looked_at`, found nothing newer.
    pub(super) latest: bool,
    looked_at: Option<Instant>,
}

impl Update {
    pub(super) fn after(&mut self, wait: Duration) {
        self.check_at = Some(Instant::now() + wait);
        (self.try_at, self.here_since, self.looked_at) = (None, None, None);
        (self.asked, self.latest) = (false, false);
    }

    /// Looks for a newer version now, unless that was done `lately`.
    pub(super) fn look_soon(&mut self, lately: Duration) {
        if self.looked_at.is_none_or(|at| at.elapsed() > lately) {
            self.check_at = Some(Instant::now());
        }
    }

    /// The downloaded version, at the end of what the agent is doing.
    pub(super) fn ask(&mut self) {
        if self.here_since.is_some() {
            self.asked = true;
            self.try_at = Some(Instant::now());
        }
    }

    /// The agent is new or was just changed.
    pub(super) fn installed(&mut self) {
        self.short_of_disk = false;
        self.after(UPDATE_EVERY);
    }
}

impl Drop for Update {
    fn drop(&mut self) {
        if let Some(task) = &self.fetching {
            task.abort();
        }
    }
}

/// Why the agent does not work, as the cloud said last.
#[derive(Default)]
struct Why {
    reason: Option<Block>,
    ask_at: Option<Instant>,
}

impl Flow {
    pub(super) async fn start(&mut self) -> Next {
        self.show(Screen::Starting);
        self.awake = true;
        let site = self.site.clone();
        let docker = self.saved.holder == Holder::Docker;
        let started = self
            .finish(async move {
                match site.engine.check().await {
                    Ok(Check::Ready) => {}
                    // It sleeps, and what is in it is seen when it is awake.
                    Ok(Check::Prepare) if docker => {}
                    // Something of it is gone: the setup puts it back.
                    Ok(Check::Prepare) => return Err(Step::Check),
                    Ok(other) => return Err(not_ready(other)),
                    Err(error) => return Err(engine_failed("check", &error)),
                }
                site.engine.start().await.map_err(|error| engine_failed("engine", &error))?;
                match site.agent.look().await {
                    // The command took it away, and it does not come back because a program was opened.
                    Ok(Here::Nothing) if docker => Err(Step::Gone),
                    Ok(Here::Nothing) => Err(Step::Check),
                    Ok(_) => site.agent.start().await.map_err(|error| agent_failed("start", &error)),
                    Err(error) => Err(agent_failed("look", &error)),
                }
            })
            .await?;
        if let Err(step) = started {
            return Ok(step);
        }
        if self.update.check_at.is_none() {
            self.update.after(UPDATE_FIRST);
        }
        Ok(Step::Everyday)
    }

    pub(super) async fn everyday(&mut self) -> Next {
        self.parts.system.set_keep_awake(self.saved.keep_awake);
        let mut plan_at = Instant::now();
        let mut why = Why::default();
        let (mut since, mut last) = (Instant::now(), Condition::Silent);
        // An agent that falls again and again never stays in one condition for long.
        let mut up_at = Instant::now();
        let mut looked_at = Instant::now();
        loop {
            let agent = self.site.agent.clone();
            let asked = async move { agent.condition().await };
            let condition = match self.attend(asked, Self::everyday_press).await? {
                Ok(condition) => condition,
                Err(step) => return Ok(step),
            };
            if looked_at.elapsed() > ASLEEP {
                (since, up_at) = (Instant::now(), Instant::now());
            }
            if std::mem::discriminant(&condition) != std::mem::discriminant(&last) {
                tracing::info!(?condition, "the agent");
                since = Instant::now();
                last = condition.clone();
                why = Why::default();
            }
            let lasts = since.elapsed();
            let down = matches!(
                condition,
                Condition::Silent | Condition::Starting | Condition::Broken(_) | Condition::Stuck
            );
            if !down {
                up_at = Instant::now();
            } else if up_at.elapsed() > STARTS_WITHIN {
                return Ok(failed("openclaw", format!("still not up: {condition:?}")));
            }
            match condition {
                Condition::Working => {
                    (self.failures, self.restarted) = (0, false);
                    if Instant::now() >= plan_at {
                        plan_at = Instant::now() + PLAN_EVERY;
                        let agent = self.site.agent.clone();
                        match self.attend(async move { agent.plan().await }, Self::everyday_press).await? {
                            Ok(Ok(thinking)) => self.thinking = thinking,
                            Ok(Err(error)) => tracing::debug!(%error, "the plan is not known"),
                            Err(step) => return Ok(step),
                        }
                    }
                    if let Some(step) = self.show_everyday(true).await? {
                        return Ok(step);
                    }
                    if let Some(step) = self.keep_updated(true).await? {
                        return Ok(step);
                    }
                }
                Condition::Offline if lasts >= OFFLINE_AFTER => {
                    if let Some(step) = self.show_everyday(false).await? {
                        return Ok(step);
                    }
                    // The fault may be its own, and a newer version mends it.
                    if let Some(step) = self.keep_updated(false).await? {
                        return Ok(step);
                    }
                }
                Condition::Elsewhere if lasts >= ELSEWHERE_AFTER => self.show(Screen::Elsewhere),
                Condition::Silent if lasts > Duration::from_secs(HEALTH_TIMEOUT_S) => {
                    let agent = self.site.agent.clone();
                    let here = self.finish(async move { agent.look().await }).await?;
                    if let Some(step) = here.as_ref().ok().and_then(|here| self.by_command(*here)) {
                        return Ok(step);
                    }
                    // Its door may have died while the rest runs: to start what runs changes nothing.
                    if here.is_err() || std::mem::replace(&mut self.restarted, true) {
                        return Ok(failed("everyday", "no answer"));
                    }
                    if let Some(step) = self.restart().await? {
                        return Ok(step);
                    }
                    since = Instant::now();
                }
                Condition::Idle if lasts >= IDLE_AFTER => {
                    if let Some(step) = self.tell_why(&mut why).await? {
                        return Ok(step);
                    }
                }
                Condition::Broken(error) if lasts >= BROKEN_AFTER => return Ok(failed("openclaw", error)),
                Condition::Silent | Condition::Starting => self.show(Screen::Starting),
                // Not long enough to say anything: the screen stays, except the one that says nothing.
                Condition::Offline | Condition::Elsewhere | Condition::Idle | Condition::Broken(_) => {
                    if !matches!(self.view.borrow().screen, Screen::Home { .. } | Screen::Details { .. }) {
                        self.show(Screen::Starting);
                    }
                }
                Condition::MovingIn => self.show(Screen::Moving),
                Condition::SignedOut => return Ok(Step::SignedOut),
                // The owner wants it here, and a failure came before the cloud was asked.
                Condition::InCloud if self.move_wanted && !self.move_asked => return Ok(Step::Place),
                Condition::InCloud => return Ok(self.stay_in_cloud().await),
                Condition::Stuck => {
                    if let Some(step) = self.restart().await? {
                        return Ok(step);
                    }
                }
            }
            looked_at = Instant::now();
            if let Some(action) = self.pressed_within(POLL).await?
                && let Some(step) = self.everyday_press(action)
            {
                return Ok(step);
            }
        }
    }

    async fn restart(&mut self) -> Result<Option<Step>, Quit> {
        self.show(Screen::Starting);
        let agent = self.site.agent.clone();
        let (restarted, held) = self.unbroken(async move { agent.restart().await }).await?;
        if let Err(error) = restarted {
            return Ok(Some(agent_failed("restart", &error)));
        }
        Ok(held.and_then(|action| self.everyday_press(action)))
    }

    /// An agent in the owner's Docker that worked and is not running: the command stopped it or took
    /// it away, and that counts like a button here.
    fn by_command(&mut self, here: Here) -> Option<Step> {
        if self.saved.holder != Holder::Docker {
            return None;
        }
        match here {
            Here::Running => None,
            Here::Nothing => Some(Step::Gone),
            Here::Stopped => {
                self.saved.stopped = true;
                self.save();
                Some(Step::Stopped)
            }
        }
    }

    pub(super) fn home(&self, updating: bool) -> Screen {
        Screen::Home {
            plan: self.thinking.plan,
            plan_signed_out: self.thinking.signed_out,
            autostart: self.saved.autostart,
            keep_awake: self.saved.keep_awake,
            updating,
            needs_bytes: self.update.short_of_disk.then_some(UPDATE_DISK_BYTES),
            doing: self.doing.clone(),
        }
    }

    pub(super) fn everyday_press(&mut self, action: Action) -> Option<Step> {
        if self.details_press(&action) {
            return None;
        }
        match action {
            Action::Stop => Some(Step::Stop),
            Action::ChoosePlan => Some(Step::Brain),
            Action::AskRemove => Some(Step::AskRemove(Box::new(Step::Everyday))),
            Action::MakeWay => Some(Step::MakeWay),
            Action::OpenPage => {
                let hosting = matches!(
                    self.view.borrow().screen,
                    Screen::Blocked { reason: Block::Stopped | Block::Other }
                );
                self.open(if hosting { "/team/hosting" } else { "/settings/billing" });
                None
            }
            _ => None,
        }
    }

    /// Shows why the agent does not work. The cloud is asked now and then: it answers from its
    /// database.
    async fn tell_why(&mut self, why: &mut Why) -> Result<Option<Step>, Quit> {
        let now = Instant::now();
        if why.ask_at.is_none_or(|at| now >= at) {
            why.ask_at = Some(now + WHY_EVERY);
            let (cloud, agent) = (self.parts.cloud.clone(), self.site.agent.clone());
            let ask = async move {
                let account = agent.account().await.ok().flatten()?;
                cloud.place(&account.agent_token).await.ok()
            };
            match self.attend(ask, Self::everyday_press).await? {
                Ok(Some(place)) => why.reason = Some(place.blocked_by.unwrap_or(Block::Other)),
                Ok(None) => {}
                Err(step) => return Ok(Some(step)),
            }
        }
        self.show(Screen::Blocked { reason: why.reason.unwrap_or(Block::Other) });
        Ok(None)
    }

    /// Downloads a new version beside the working agent and changes to it while the agent has
    /// nothing to do.
    async fn keep_updated(&mut self, online: bool) -> Result<Option<Step>, Quit> {
        let now = Instant::now();
        if self.update.fetching.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(task) = self.update.fetching.take()
        {
            let found = task.await;
            self.update.latest = matches!(found, Ok(Ok(Some(false))));
            self.update.looked_at = matches!(found, Ok(Ok(_))).then_some(now);
            match found {
                Ok(Ok(Some(true))) => {
                    self.update.short_of_disk = false;
                    self.update.here_since.get_or_insert(now);
                    self.update.try_at = Some(now);
                }
                Ok(Ok(Some(false))) => self.update.short_of_disk = false,
                Ok(Ok(None)) => {
                    tracing::warn!("no room for an update");
                    self.update.short_of_disk = true;
                    self.update.check_at = Some(now + UPDATE_FIRST);
                }
                Ok(Err(error)) => {
                    self.update.short_of_disk = matches!(error, AgentError::NoSpace);
                    tracing::warn!(%error, "no look at updates");
                }
                Err(error) => tracing::warn!(%error, "no look at updates"),
            }
        }
        let due = self.update.check_at.is_none_or(|at| now >= at);
        // The one that is here already took its space, and waits for a day at most.
        if due && self.update.here_since.is_none() && self.update.fetching.is_none() {
            self.update.check_at = Some(now + UPDATE_EVERY);
            let (agent, system) = (self.site.agent.clone(), self.parts.system.clone());
            self.update.fetching = Some(tokio::spawn(async move {
                // The agent at work and everything else on this computer would meet the full disk.
                if system.facts().await.free_disk_bytes < UPDATE_DISK_BYTES {
                    return Ok(None);
                }
                agent.fetch_update().await.map(Some)
            }));
        }
        if self.details.is_some() {
            self.show(self.everyday_screen(online));
        }
        if self.update.try_at.is_none_or(|at| now < at) {
            return Ok(None);
        }
        let asked = self.update.asked;
        self.update.try_at = Some(now + if asked { UPDATE_ASKED } else { UPDATE_TRY });
        let long_waited = asked || self.update.here_since.is_some_and(|since| since.elapsed() >= UPDATE_LONG);
        let agent = self.site.agent.clone();
        match self.attend(async move { agent.pause(long_waited).await }, Self::everyday_press).await? {
            Ok(Ok(Pause::Ready)) => {}
            Ok(_) => return Ok(None),
            Err(step) => return Ok(Some(step)),
        }
        self.details = None;
        self.show(self.home(true));
        self.update.installed();
        // The new version proves itself for up to two minutes. The next start mends what Quit leaves
        // halfway.
        let agent = self.site.agent.clone();
        let (updated, held) = self.unbroken(async move { agent.update().await }).await?;
        if let Err(error) = updated {
            tracing::error!(%error, "the update failed, the old version works on");
        }
        Ok(held.and_then(|action| self.everyday_press(action)))
    }

    // ---- not working, and that is all right ----

    pub(super) async fn stop(&mut self) -> Next {
        self.show(Screen::Stopping);
        for tries in 1.. {
            if self.halt().await {
                break;
            }
            // It works on, and the screen has to say so.
            if tries == STOPS {
                return Ok(Step::Look);
            }
            self.pressed_within(RETRY).await?;
        }
        self.saved.stopped = true;
        self.save();
        Ok(Step::Stopped)
    }

    /// Stops the agent, then the engine under it. `false` when something may still run.
    pub(super) async fn halt(&mut self) -> bool {
        self.parts.system.set_keep_awake(false);
        self.update = Update::default();
        // WSL ends together with the program, and asking whether something runs in it would start it.
        if !self.awake && self.site.engine.kind() == EngineKind::Wsl {
            return true;
        }
        let ready = match timeout(LOOK, self.site.engine.check()).await {
            Ok(Ok(Check::Ready)) => true,
            // What an earlier version of the program started may still run.
            Ok(Ok(Check::Prepare)) => false,
            Ok(Ok(_) | Err(EngineError::Absent)) => return true,
            // An engine that is too busy to answer still has an agent in it.
            Ok(Err(_)) | Err(_) => self.saved.stage == Stage::Installed,
        };
        let agent = self.site.agent.stop().await;
        if let Err(error) = &agent {
            tracing::warn!(%error, "the agent did not stop");
        }
        let engine = self.site.engine.stop().await;
        if let Err(error) = &engine {
            tracing::warn!(%error, "the engine did not stop");
        }
        let quiet = engine.is_ok() && (agent.is_ok() || !ready);
        self.awake = !quiet;
        quiet
    }

    pub(super) async fn stopped(&mut self) -> Next {
        self.show(Screen::Stopped);
        loop {
            match self.pressed().await? {
                Action::Start | Action::Next => {
                    // Now, and not when it runs: a start that fails is tried again.
                    self.saved.stopped = false;
                    self.save();
                    return Ok(Step::Start);
                }
                Action::AskRemove => return Ok(Step::AskRemove(Box::new(Step::Stopped))),
                Action::MakeWay => return Ok(Step::Updating),
                _ => {}
            }
        }
    }

    pub(super) async fn standby(&mut self) -> Next {
        self.show(Screen::Standby);
        loop {
            match self.pressed().await? {
                Action::MoveHere | Action::Next => {
                    self.move_wanted = true;
                    self.saved.in_cloud = false;
                    self.save();
                    return Ok(Step::Check);
                }
                Action::AskRemove => return Ok(Step::AskRemove(Box::new(Step::Standby))),
                Action::MakeWay => return Ok(Step::Updating),
                _ => {}
            }
        }
    }

    /// Nothing works here until the owner signs in, and after a move to the cloud nothing should.
    pub(super) async fn signed_out(&mut self) -> Next {
        self.show(Screen::Stopping);
        self.halt().await;
        self.show(Screen::SignedOut);
        loop {
            match self.pressed().await? {
                Action::Next => return Ok(Step::SignIn),
                Action::AskRemove => return Ok(Step::AskRemove(Box::new(Step::SignedOut))),
                Action::MakeWay => return Ok(Step::Updating),
                _ => {}
            }
        }
    }

    // ---- making way for a new version of the program itself ----

    pub(super) async fn make_way(&mut self) -> Next {
        let agent = self.site.agent.clone();
        let pause = async move { agent.pause(false).await };
        Ok(match self.attend(pause, Self::everyday_press).await? {
            Ok(Ok(Pause::Ready)) => Step::Updating,
            Ok(_) => Step::Everyday,
            Err(step) => step,
        })
    }

    pub(super) async fn updating(&mut self) -> Next {
        self.show(Screen::Stopping);
        self.halt().await;
        self.show(Screen::Updating);
        while self.pressed().await? != Action::Next {}
        Ok(Step::Look)
    }

    // ---- not working, and it should ----

    pub(super) async fn failed(&mut self, failure: Failure) -> Next {
        tracing::error!(step = failure.step, error = %failure.error, "failed");
        let removal = failure.step == "remove";
        // The agent ran and may come back by itself: the computer was only busy or asleep.
        let ran = matches!(failure.step, "connect" | "everyday" | "openclaw" | "restart");
        let again = self.again(failure.step);
        self.failures += 1;
        self.restarted = false;
        let began = Instant::now();
        let mut report = ReportState::None;
        loop {
            self.show(Screen::Failed { removal, report });
            let (site, due) = (self.site.clone(), again.as_ref().map(|(pause, _)| *pause));
            let mut look = pin!(async move {
                sleep(RETRY).await;
                if ran && matches!(site.agent.condition().await, Condition::Working | Condition::Idle) {
                    return Some((true, None));
                }
                if due.is_none_or(|pause| began.elapsed() < pause) {
                    return None;
                }
                // The owner's Docker is not woken up when nobody asked for it.
                if site.engine.kind() == EngineKind::Docker {
                    return match site.engine.check().await {
                        Ok(Check::Ready) => Some((false, site.agent.look().await.ok())),
                        _ => None,
                    };
                }
                Some((false, None))
            });
            let action = match self.race(look.as_mut()).await? {
                Or::Done(Some((true, _))) => return Ok(Step::Connect),
                Or::Done(Some((_, here))) => {
                    // A restart that failed has stopped it itself.
                    let theirs = ran && failure.step != "restart";
                    let by_command = here.filter(|_| theirs).and_then(|here| self.by_command(here));
                    return Ok(by_command.or(again.map(|(_, step)| step)).unwrap_or(Step::Look));
                }
                Or::Done(None) => continue,
                Or::Pressed(action) => action,
            };
            match action {
                Action::Next if removal => return Ok(Step::Remove),
                Action::Back if removal => {
                    self.saved.removing = false;
                    self.save();
                    return Ok(Step::Look);
                }
                Action::Next if ran || failure.step == "start" => return Ok(Step::Renew),
                Action::Next => return Ok(Step::Look),
                Action::AskRemove if !removal => return Ok(Step::AskRemove(Box::new(Step::Look))),
                Action::MakeWay => return Ok(Step::Updating),
                Action::SendReport => {
                    // Without an account the cloud takes nothing: the owner signs in first.
                    let mut token = self.token().await?;
                    if token.is_none() {
                        match timeout(REPORT_SIGN_IN, self.approval(true)).await.unwrap_or(Ok(None))? {
                            Some(Step::Place) => token = self.token().await?,
                            // The cloud refused, and what the owner has to know is still the failure.
                            Some(_) => report = ReportState::NotSent,
                            None => {}
                        }
                    }
                    let Some(token) = token else { continue };
                    self.show(Screen::Failed { removal, report: ReportState::Sending });
                    let sent = self.sending(token, &failure);
                    let sent = self.finish(sent).await?;
                    report = if sent { ReportState::Sent } else { ReportState::NotSent };
                }
                _ => {}
            }
        }
    }

    /// What happens by itself after a failure, and when. An agent that worked on this computer has to
    /// work again without anybody at it: after a restart on a busy disk, or with a mended version.
    fn again(&self, step: &str) -> Option<(Duration, Step)> {
        if self.saved.stage != Stage::Installed || self.saved.stopped {
            return None;
        }
        let tries = usize::try_from(self.failures).unwrap_or(usize::MAX);
        let soon = AGAIN[tries.min(AGAIN.len() - 1)];
        match step {
            "remove" => None,
            "start" | "install" if tries < AGAIN.len() => Some((soon, Step::Look)),
            "start" | "install" | "connect" | "everyday" | "openclaw" => Some((UPDATE_EVERY, Step::Renew)),
            _ => Some((soon, Step::Look)),
        }
    }

    pub(super) async fn renew(&mut self) -> Next {
        self.show(Screen::Starting);
        self.awake = true;
        let (view, site, system) = (self.view.clone(), self.site.clone(), self.parts.system.clone());
        let renewed = self
            .finish(async move {
                if !matches!(site.engine.check().await, Ok(Check::Ready)) {
                    return Ok(());
                }
                if system.facts().await.free_disk_bytes < UPDATE_DISK_BYTES {
                    return Err("no room for it".into());
                }
                site.engine.start().await.map_err(|error| error.to_string())?;
                site.agent
                    .renew(&|phase, done, total| show(&view, installing(phase, done, total)))
                    .await
                    .map_err(|error| error.to_string())
            })
            .await?;
        if let Err(error) = renewed {
            tracing::warn!(error, "no newer version");
        }
        Ok(Step::Look)
    }

    /// The report on its way; `false` when it did not arrive.
    pub(super) fn sending(
        &self,
        token: String,
        failure: &Failure,
    ) -> impl Future<Output = bool> + Send + use<> {
        let (cloud, system, agent) =
            (self.parts.cloud.clone(), self.parts.system.clone(), self.site.agent.clone());
        let (home, version) = (self.parts.config.home.clone(), self.parts.version.clone());
        let failure = failure.clone();
        async move {
            let (facts, log) = (system.facts().await, agent.log_tail(200).await);
            let report = Report::new(&home, &version, &facts, failure.step, &failure.error, &log);
            match cloud.send_report(&token, &report).await {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(%error, "the report was not sent");
                    false
                }
            }
        }
    }
}
