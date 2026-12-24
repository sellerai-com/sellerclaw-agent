//! From the first screen to the agent at work.

use std::pin::pin;
use std::time::Duration;

use tokio::time::{Instant, sleep};

use super::{Flow, Next, Or, POLL, Quit, RETRY, Step};
use super::{agent_failed, cloud_failed, engine_failed, failed, installing, metered, not_ready, show};
use crate::agent::{Condition, Here};
use crate::cloud::{Block, CloudError, Move, PlaceKind, Poll};
use crate::config::{
    HEALTH_TIMEOUT_S, IMAGE_DOWNLOAD_BYTES, KEEP_FREE_BYTES, NEED_DISK_BYTES, NEED_MEMORY_BYTES,
};
use crate::engine::{Check, EngineError};
use crate::saved::{Holder, Stage};
use crate::view::{Action, Phase, Screen};

/// The agent repeats the cloud's last refusal until its next knock, up to half a minute later.
const OLD_ANSWER: Duration = Duration::from_secs(60);
/// The cloud machine has five minutes to say goodbye.
const MOVE_TIMEOUT: Duration = Duration::from_secs(8 * 60);
const TOO_OFTEN: Duration = Duration::from_secs(60);
/// The first look at a newer version of an agent that the command installed.
const UPDATE_FOUND: Duration = Duration::from_secs(60);

impl Flow {
    // ---- finding out ----

    pub(super) async fn look(&mut self) -> Next {
        self.show(Screen::Looking);
        if self.saved.removing {
            return Ok(Step::Remove);
        }
        match self.saved.stage {
            Stage::Fresh => {
                let (docker, by_command) = (self.parts.docker.clone(), self.parts.by_command.is_some());
                let there = self
                    .finish(async move {
                        match docker.engine.check().await {
                            Ok(Check::Ready) => {
                                docker.agent.look().await.is_ok_and(|here| here != Here::Nothing)
                            }
                            Ok(_) => by_command,
                            Err(_) => false,
                        }
                    })
                    .await?;
                Ok(if there { Step::Found } else { Step::Welcome })
            }
            _ if self.saved.in_cloud => Ok(Step::Standby),
            Stage::Setup => Ok(Step::Check),
            Stage::Installed if self.saved.stopped => Ok(Step::Stopped),
            Stage::Installed => Ok(Step::Start),
        }
    }

    pub(super) async fn found(&mut self) -> Next {
        self.show(Screen::Found);
        loop {
            if self.pressed().await? == Action::Next {
                self.site = self.parts.docker.clone();
                self.saved.holder = Holder::Docker;
                self.saved.stopped = false;
                self.settle();
                self.update.after(UPDATE_FOUND);
                return Ok(Step::Start);
            }
        }
    }

    /// The agent is on this computer for good.
    fn settle(&mut self) {
        if self.saved.stage != Stage::Installed {
            self.saved.stage = Stage::Installed;
            self.set_autostart(self.saved.autostart);
        }
        self.save();
    }

    pub(super) async fn welcome(&mut self) -> Next {
        self.show(Screen::Welcome {
            download_bytes: IMAGE_DOWNLOAD_BYTES + self.parts.own.engine.download_bytes(),
            disk_bytes: NEED_DISK_BYTES,
        });
        loop {
            match self.pressed().await? {
                Action::Next => {
                    self.saved.stage = Stage::Setup;
                    self.save();
                    return Ok(Step::Check);
                }
                Action::UseCloud => return Ok(Step::Web(Box::new(Step::Welcome))),
                _ => {}
            }
        }
    }

    pub(super) async fn check(&mut self) -> Next {
        self.show(Screen::Looking);
        let (system, engine) = (self.parts.system.clone(), self.site.engine.clone());
        let (facts, check) = self.finish(async move { (system.facts().await, engine.check().await) }).await?;
        if facts.memory_bytes < NEED_MEMORY_BYTES {
            return Ok(Step::Obstacle(Screen::Memory {
                need_bytes: NEED_MEMORY_BYTES,
                have_bytes: facts.memory_bytes,
            }));
        }
        if self.saved.stage != Stage::Installed {
            // What the setup itself took since the first look is not missing.
            let need_bytes = if self.saved.room_checked { KEEP_FREE_BYTES } else { NEED_DISK_BYTES };
            if facts.free_disk_bytes < need_bytes {
                return Ok(Step::Obstacle(Screen::Disk { need_bytes, free_bytes: facts.free_disk_bytes }));
            }
            if !self.saved.room_checked {
                self.saved.room_checked = true;
                self.save();
            }
        }
        match check {
            Ok(check) => Ok(self.checked(check)),
            Err(error) => Ok(engine_failed("check", &error)),
        }
    }

    fn checked(&self, check: Check) -> Step {
        match check {
            Check::Ready | Check::Prepare => match (self.saved.stage, &self.saved.account) {
                (Stage::Installed, _) => Step::Install,
                (_, Some(_)) => Step::Place,
                (_, None) => Step::SignIn,
            },
            other => not_ready(other),
        }
    }

    pub(super) async fn permission(&mut self, denied: bool) -> Next {
        if denied {
            self.show(Screen::Denied);
        } else {
            let engine = self.site.engine.clone();
            let stops_others = self.finish(async move { engine.permit_stops_others().await }).await?;
            self.show(Screen::Permission { stops_others });
        }
        loop {
            match self.pressed().await? {
                Action::Next => return Ok(Step::Permit),
                Action::UseCloud => return Ok(Step::Web(Box::new(Step::Permission { denied }))),
                _ => {}
            }
        }
    }

    pub(super) async fn permit(&mut self) -> Next {
        self.show(metered(Phase::Permit, 0, 0, 1.0, 1.0));
        let (engine, view) = (self.site.engine.clone(), self.view.clone());
        let permit = async move {
            // The question comes when the download is over.
            let progress = |done, total| {
                let screen = if done < total {
                    metered(Phase::Prepare, done, total, 1.0, 90.0)
                } else {
                    metered(Phase::Permit, 0, 0, 90.0, 90.0)
                };
                show(&view, screen);
            };
            engine.permit(&progress).await
        };
        Ok(match self.finish(permit).await? {
            Ok(Check::Permission) => Step::Permission { denied: true },
            Ok(check) => self.checked(check),
            Err(EngineError::Download(error)) => {
                tracing::warn!(%error, "the download stopped");
                Step::Download(Box::new(Step::Permit))
            }
            Err(error) => engine_failed("permission", &error),
        })
    }

    // ---- the account ----

    pub(super) async fn sign_in(&mut self) -> Next {
        Ok(self.approval(false).await?.unwrap_or(Step::Look))
    }

    /// With `cancel` the owner may go back to where they were: `None`.
    pub(super) async fn approval(&mut self, cancel: bool) -> Result<Option<Step>, Quit> {
        let back =
            move |_: &mut Self, action: Action| (cancel && action == Action::Back).then_some(Step::Look);
        let cloud = self.parts.cloud.clone();
        loop {
            self.show(Screen::Signin { code: None, cancel });
            let asked = cloud.clone();
            let sign_in = match self.attend(async move { asked.sign_in().await }, back).await? {
                Err(_) => return Ok(None),
                Ok(Ok(sign_in)) => sign_in,
                Ok(Err(error)) => {
                    if self.wait_out(&error, cancel).await? == Some(Action::Back) && cancel {
                        return Ok(None);
                    }
                    continue;
                }
            };
            self.show(Screen::Signin { code: Some(sign_in.user_code.clone()), cancel });
            self.open_url(&sign_in.url);
            let again = |flow: &mut Self, action: Action| {
                if action == Action::OpenPage {
                    flow.open_url(&sign_in.url);
                }
                back(flow, action)
            };
            let interval = Duration::from_secs(sign_in.interval_s.max(1));
            let mut wait = interval;
            loop {
                let (asked, code) = (cloud.clone(), sign_in.device_code.clone());
                let poll = async move {
                    sleep(wait).await;
                    asked.poll(&code).await
                };
                let Ok(answer) = self.attend(poll, again).await? else { return Ok(None) };
                wait = interval;
                match answer {
                    Ok(Poll::Approved(account)) => {
                        self.saved.account = Some(account);
                        self.save();
                        return Ok(Some(Step::Place));
                    }
                    Ok(Poll::Expired) => break,
                    Ok(Poll::Waiting) | Err(CloudError::Offline(_) | CloudError::Busy) => {}
                    Err(CloudError::TooOften) => wait = TOO_OFTEN,
                    Err(error) => return Ok(Some(cloud_failed("sign-in", &error))),
                }
            }
            self.show(Screen::Expired { cancel });
            loop {
                match self.pressed().await? {
                    Action::Next => break,
                    Action::Back if cancel => return Ok(None),
                    _ => {}
                }
            }
        }
    }

    /// Waits before asking the cloud again; without the internet the owner sees why.
    async fn wait_out(&mut self, error: &CloudError, cancel: bool) -> Result<Option<Action>, Quit> {
        let time = match error {
            CloudError::Offline(_) => {
                self.show(Screen::NoInternet { cancel });
                RETRY
            }
            CloudError::TooOften => TOO_OFTEN,
            _ => RETRY,
        };
        self.pressed_within(time).await
    }

    /// The account of the sign-in that waits for the agent, or of the agent itself.
    pub(super) async fn token(&mut self) -> Result<Option<String>, Quit> {
        if let Some(account) = &self.saved.account {
            return Ok(Some(account.agent_token.clone()));
        }
        self.awake = true;
        let agent = self.site.agent.clone();
        let account = self.finish(async move { agent.account().await }).await?;
        Ok(account.ok().flatten().map(|account| account.agent_token))
    }

    fn forget_account(&mut self) -> Step {
        self.saved.account = None;
        self.save();
        Step::SignIn
    }

    pub(super) async fn place(&mut self) -> Next {
        let Some(token) = self.token().await? else { return Ok(Step::SignIn) };
        let cloud = self.parts.cloud.clone();
        let mut wait = Duration::ZERO;
        loop {
            let (asked, with) = (cloud.clone(), token.clone());
            let ask = async move {
                sleep(wait).await;
                asked.place(&with).await
            };
            wait = RETRY;
            let place = match self.attend(ask, Self::place_press).await? {
                Err(step) => return Ok(step),
                Ok(Ok(place)) => place,
                Ok(Err(CloudError::SignedOut)) => return Ok(self.forget_account()),
                Ok(Err(error @ CloudError::Refused { .. })) => return Ok(cloud_failed("place", &error)),
                Ok(Err(error)) => {
                    self.wait_out(&error, false).await?;
                    wait = Duration::ZERO;
                    continue;
                }
            };
            if let Some(reason) = place.blocked_by.filter(|reason| *reason != Block::Stopped) {
                self.show(Screen::Blocked { reason });
                continue;
            }
            match place.place {
                PlaceKind::MovingHere => {
                    (self.move_wanted, self.move_asked) = (true, true);
                    return Ok(Step::Install);
                }
                PlaceKind::Computer if !place.online || self.saved.stage == Stage::Installed => {
                    return Ok(Step::Install);
                }
                PlaceKind::Computer => {
                    self.show(Screen::Elsewhere);
                    continue;
                }
                PlaceKind::Cloud if !self.move_wanted => {
                    self.show(Screen::Cloud);
                    loop {
                        match self.pressed().await? {
                            Action::MoveHere => break,
                            Action::StayInCloud => return Ok(self.stay_in_cloud().await),
                            _ => {}
                        }
                    }
                    self.move_wanted = true;
                }
                PlaceKind::Cloud | PlaceKind::NotChosen => {}
                PlaceKind::Unknown => return Ok(failed("place", "an answer from a newer cloud")),
            }
            self.show(installing(Phase::Prepare, 0, 0));
            let (asked, with) = (cloud.clone(), token.clone());
            match self.finish(async move { asked.move_here(&with).await }).await? {
                Ok(answer) => {
                    self.move_wanted |= answer == Move::Moving;
                    self.move_asked = true;
                    return Ok(Step::Install);
                }
                Err(CloudError::SignedOut) => return Ok(self.forget_account()),
                Err(error @ CloudError::Refused { .. }) => return Ok(cloud_failed("move", &error)),
                Err(error) => {
                    self.wait_out(&error, false).await?;
                    wait = Duration::ZERO;
                }
            }
        }
    }

    /// The buttons of the screens that wait for something to change in the cloud.
    fn place_press(&mut self, action: Action) -> Option<Step> {
        let blocked = match self.view.borrow().screen {
            Screen::Blocked { .. } => true,
            Screen::Elsewhere => false,
            _ => return None,
        };
        match action {
            Action::OpenPage if blocked => {
                self.open("/settings/billing");
                None
            }
            Action::AskRemove => Some(Step::AskRemove(Box::new(Step::Look))),
            Action::MakeWay => Some(Step::Updating),
            _ => None,
        }
    }

    /// Where the account's agent lives now, if the cloud can be asked.
    async fn lives(&mut self) -> Result<Option<PlaceKind>, Quit> {
        let Some(token) = self.token().await? else { return Ok(None) };
        let cloud = self.parts.cloud.clone();
        let place = self.finish(async move { cloud.place(&token).await }).await?;
        Ok(place.ok().map(|place| place.place))
    }

    pub(super) async fn stay_in_cloud(&mut self) -> Step {
        // It may be here already, signed in and knocking.
        if self.saved.stage == Stage::Installed {
            self.show(Screen::Stopping);
            self.halt().await;
        }
        (self.move_wanted, self.move_asked) = (false, false);
        self.saved.in_cloud = true;
        self.save();
        Step::Standby
    }

    // ---- setting up ----

    pub(super) async fn install(&mut self) -> Next {
        self.show(installing(Phase::Prepare, 0, 0));
        self.awake = true;
        let (view, site) = (self.view.clone(), self.site.clone());
        let done = self
            .finish(async move {
                site.engine
                    .prepare(&|done, total| show(&view, installing(Phase::Prepare, done, total)))
                    .await
                    .map_err(|error| engine_failed("prepare", &error))?;
                site.engine.start().await.map_err(|error| engine_failed("engine", &error))?;
                site.agent
                    .install(&|phase, done, total| show(&view, installing(phase, done, total)))
                    .await
                    .map_err(|error| agent_failed("install", &error))
            })
            .await?;
        match done {
            Ok(()) => {
                self.update.installed();
                Ok(Step::Connect)
            }
            Err(Step::Obstacle(Screen::Disk { need_bytes, .. })) => {
                let system = self.parts.system.clone();
                let free_bytes = self.finish(async move { system.facts().await }).await?.free_disk_bytes;
                // The disk that filled up may be another one than the one that was looked at.
                let need_bytes = need_bytes.max(free_bytes + 1_000_000_000);
                Ok(Step::Obstacle(Screen::Disk { need_bytes, free_bytes }))
            }
            Err(step) => Ok(step),
        }
    }

    pub(super) async fn connect(&mut self) -> Next {
        let mut began = Instant::now();
        let (mut handed, mut restarted) = (0_u8, false);
        let mut heard = began;
        loop {
            let agent = self.site.agent.clone();
            let condition = self.finish(async move { agent.condition().await }).await?;
            if condition != Condition::Silent {
                heard = Instant::now();
            }
            match condition {
                Condition::Silent if heard.elapsed() > Duration::from_secs(HEALTH_TIMEOUT_S) => {
                    if std::mem::replace(&mut self.restarted, true) {
                        return Ok(failed("connect", "no answer"));
                    }
                    let agent = self.site.agent.clone();
                    if let Err(error) = self.finish(async move { agent.restart().await }).await? {
                        return Ok(agent_failed("restart", &error));
                    }
                    heard = Instant::now();
                }
                Condition::Silent => {}
                Condition::SignedOut => {
                    let Some(account) = self.saved.account.clone() else { return Ok(Step::SignIn) };
                    let agent = self.site.agent.clone();
                    match self.finish(async move { agent.sign_in(&account).await }).await? {
                        Ok(()) => {
                            self.saved.account = None;
                            self.settle();
                        }
                        Err(error) if handed >= 3 => return Ok(agent_failed("sign-in", &error)),
                        Err(error) => tracing::warn!(%error, "the agent did not take the sign-in"),
                    }
                    handed += 1;
                }
                // The cloud lets this computer in only after it was asked for the move.
                Condition::InCloud if self.move_wanted && !self.move_asked => return Ok(Step::Place),
                // The move was called off on the website: the owner decides again.
                Condition::InCloud if began.elapsed() > OLD_ANSWER => {
                    (self.move_wanted, self.move_asked) = (false, false);
                    return Ok(Step::Place);
                }
                Condition::InCloud => {}
                Condition::MovingIn => self.show(Screen::Moving),
                // The cloud machine has not said goodbye yet.
                Condition::Elsewhere if self.move_wanted => self.show(Screen::Moving),
                // The agent has not heard from the cloud yet: a move is over only when it lets it in.
                Condition::Starting | Condition::Offline if self.move_wanted => {}
                Condition::Stuck if !restarted => {
                    restarted = true;
                    let agent = self.site.agent.clone();
                    if let Err(error) = self.finish(async move { agent.restart().await }).await? {
                        return Ok(agent_failed("restart", &error));
                    }
                }
                Condition::Elsewhere
                | Condition::Stuck
                | Condition::Offline
                | Condition::Starting
                | Condition::Working
                | Condition::Idle
                | Condition::Broken(_) => return Ok(self.arrived()),
            }
            if began.elapsed() > MOVE_TIMEOUT {
                match self.lives().await? {
                    Some(PlaceKind::Computer) => return Ok(self.arrived()),
                    Some(_) => return Ok(Step::MoveFailed),
                    None => began = Instant::now(),
                }
            }
            self.pressed_within(POLL).await?;
        }
    }

    fn arrived(&mut self) -> Step {
        (self.move_wanted, self.move_asked) = (false, false);
        self.saved.in_cloud = false;
        self.saved.stopped = false;
        self.settle();
        Step::Everyday
    }

    pub(super) async fn move_failed(&mut self) -> Next {
        loop {
            self.show(Screen::Movefail);
            // The agent goes on knocking, and the cloud may let it in after all.
            let agent = self.site.agent.clone();
            let mut look = pin!(async move {
                sleep(RETRY).await;
                agent.condition().await
            });
            match self.race(look.as_mut()).await? {
                Or::Done(Condition::Working | Condition::Idle) | Or::Pressed(Action::Next) => {
                    return Ok(Step::Connect);
                }
                Or::Pressed(Action::StayInCloud) => {}
                _ => continue,
            }
            self.show(Screen::Stopping);
            if let Some(token) = self.token().await? {
                let cloud = self.parts.cloud.clone();
                if let Err(error) = self.finish(async move { cloud.cancel_move(&token).await }).await? {
                    tracing::warn!(%error, "the move was not taken back");
                }
            }
            match self.lives().await? {
                Some(PlaceKind::Cloud) => return Ok(self.stay_in_cloud().await),
                // Too late to take it back: there is no agent in the cloud any more. On the website
                // the owner can send it there again.
                Some(PlaceKind::Computer) => {
                    self.open("/team/hosting");
                    return Ok(Step::Connect);
                }
                _ => {}
            }
        }
    }

    // ---- when something is in the way ----

    /// A lost connection comes back without anybody pressing anything.
    pub(super) async fn download(&mut self, needed_by: Step) -> Next {
        self.show(Screen::Download);
        let mut again = pin!(sleep(Duration::from_secs(60)));
        loop {
            match self.race(again.as_mut()).await? {
                Or::Done(()) | Or::Pressed(Action::Next) => return Ok(needed_by),
                Or::Pressed(Action::UseCloud) => {
                    return Ok(Step::Web(Box::new(Step::Download(Box::new(needed_by)))));
                }
                Or::Pressed(Action::AskRemove) => {
                    return Ok(Step::AskRemove(Box::new(Step::Download(Box::new(needed_by)))));
                }
                Or::Pressed(_) => {}
            }
        }
    }

    pub(super) async fn obstacle(&mut self, screen: Screen) -> Next {
        self.show(screen.clone());
        // The owner may restart the computer without our button.
        if matches!(screen, Screen::Restart | Screen::Virt)
            && let Err(error) = self.parts.system.open_after_restart()
        {
            tracing::warn!(%error, "the program will not open by itself after the restart");
        }
        loop {
            let action = self.pressed().await?;
            let system = &self.parts.system;
            let done = match action {
                Action::Next => return Ok(Step::Look),
                Action::Restart if screen == Screen::Virt => system.restart_into_firmware(),
                Action::Restart => system.restart_computer(),
                Action::OpenPage => system.open_system_update(),
                Action::UseCloud => return Ok(Step::Web(Box::new(Step::Obstacle(screen)))),
                Action::AskRemove => return Ok(Step::AskRemove(Box::new(Step::Obstacle(screen)))),
                _ => Ok(()),
            };
            if let Err(error) = done {
                tracing::warn!(%error, "the system refused");
            }
        }
    }
}
