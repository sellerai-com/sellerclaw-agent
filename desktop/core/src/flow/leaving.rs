//! The website instead of this computer, and taking the agent off it.

use std::pin::pin;

use super::everyday::Update;
use super::{ASIDE, Flow, Next, Or, Parts, Step, failed};
use crate::agent::Thinking;
use crate::engine::{Check, EngineError, EngineKind};
use crate::saved::{Holder, Saved, Stage};
use crate::view::{Action, Screen};

/// For the uninstaller: no window and no questions. Stops the agent and, with `data`, takes it off
/// this computer with everything it keeps. `true` when all of it is done.
pub async fn uninstall(parts: Parts, data: bool) -> bool {
    // The handle keeps the ways to the flow open; without them it would hear that the owner left.
    let (_handle, mut flow) = Flow::new(parts);
    if data {
        return matches!(flow.remove().await, Ok(Step::Removed));
    }
    // The program that had the agent running was closed a moment ago.
    flow.awake = true;
    flow.saved.autostart_lost = flow.saved.stage == Stage::Installed;
    flow.save();
    flow.halt().await
}

impl Flow {
    pub(super) async fn web(&mut self, back: Step) -> Next {
        self.open("/team/hosting");
        self.show(Screen::Web);
        loop {
            match self.pressed_within(ASIDE).await? {
                Some(Action::OpenPage | Action::Next) => self.open("/team/hosting"),
                Some(Action::Back) | None => return Ok(back),
                Some(_) => {}
            }
        }
    }

    pub(super) async fn ask_remove(&mut self, back: Step) -> Next {
        self.show(Screen::Remove { freed_bytes: None });
        let site = self.site.clone();
        let mut used = pin!(async move {
            match site.engine.disk_used().await {
                None => site.agent.disk_used().await,
                used => used,
            }
        });
        let mut measured = false;
        loop {
            let action = if measured {
                let Some(action) = self.pressed_within(ASIDE).await? else { return Ok(back) };
                action
            } else {
                match self.race(used.as_mut()).await? {
                    Or::Done(freed_bytes) => {
                        measured = true;
                        self.show(Screen::Remove { freed_bytes });
                        continue;
                    }
                    Or::Pressed(action) => action,
                }
            };
            match action {
                Action::Back => return Ok(back),
                Action::Remove => {
                    self.saved.removing = true;
                    self.save();
                    return Ok(Step::Remove);
                }
                _ => {}
            }
        }
    }

    /// Safe to repeat after it was interrupted anywhere.
    pub(super) async fn remove(&mut self) -> Next {
        self.show(Screen::Removing);
        self.parts.system.set_keep_awake(false);
        self.update = Update::default();
        if (self.move_asked || self.saved.account.is_some())
            && let Some(token) = self.token().await?
        {
            let cloud = self.parts.cloud.clone();
            if let Err(error) = self.finish(async move { cloud.cancel_move(&token).await }).await? {
                tracing::warn!(%error, "the move was not taken back");
            }
        }
        let (site, installed, awake) = (self.site.clone(), self.saved.stage == Stage::Installed, self.awake);
        let gone = self
            .finish(async move {
                if matches!(site.engine.kind(), EngineKind::Lima | EngineKind::Wsl) {
                    // A machine of our own goes with everything in it, even one whose disk is full
                    // or that does not start any more. It is not woken up only to say goodbye.
                    if awake && let Err(error) = site.agent.sign_out().await {
                        tracing::warn!(%error, "the agent was not signed out");
                    }
                } else {
                    let there = match site.engine.check().await {
                        // The agent went together with the owner's Docker.
                        Err(EngineError::Absent) => false,
                        // It may sleep: nothing can be removed from it until it wakes up.
                        check => installed || matches!(check, Ok(Check::Ready)),
                    };
                    if there {
                        site.engine.start().await.map_err(|error| error.to_string())?;
                        site.agent.remove(true).await.map_err(|error| error.to_string())?;
                    }
                }
                site.engine.remove().await.map_err(|error| error.to_string())
            })
            .await?;
        if let Err(error) = gone {
            return Ok(failed("remove", error));
        }
        self.set_autostart(false);
        // The command would only say that its agent is gone, and the next start would look for it.
        if self.saved.holder == Holder::Docker
            && let Some(command) = self.parts.by_command.take()
            && let Err(error) = std::fs::remove_file(&command)
        {
            tracing::warn!(%error, "the command stays");
        }
        if let Err(error) = self.parts.store.clear() {
            tracing::error!(%error, "the state was not cleared");
        }
        self.start_over(Saved::default());
        Ok(Step::Removed)
    }

    fn start_over(&mut self, saved: Saved) {
        self.saved = saved;
        self.site = self.parts.own.clone();
        (self.move_wanted, self.move_asked) = (false, false);
        self.thinking = Thinking::default();
    }

    /// The setup begins again, in an engine of our own.
    pub(super) fn gone(&mut self) -> Next {
        tracing::warn!("Docker was uninstalled together with the agent");
        let Saved { autostart, keep_awake, .. } = self.saved;
        self.start_over(Saved { autostart, keep_awake, ..Saved::default() });
        self.save();
        Ok(Step::Look)
    }

    pub(super) async fn removed(&mut self) -> Next {
        self.show(Screen::Removed);
        loop {
            match self.pressed().await? {
                Action::UseCloud => return Ok(Step::Web(Box::new(Step::Removed))),
                Action::Back | Action::Next => return Ok(Step::Welcome),
                _ => {}
            }
        }
    }
}
