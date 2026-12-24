//! What the agent thinks on: SellerClaw credits or the owner's own ChatGPT or Claude plan.

use std::pin::pin;
use std::time::Duration;

use tokio::time::{Instant, timeout_at};

use super::{ASIDE, Flow, Next, Or, Step};
use crate::agent::{ChatgptEvent, Thinking};
use crate::view::{Action, Plan, Screen};

/// An owner who looks for a password or a phone needs a while.
const SIGN_IN: Duration = Duration::from_secs(30 * 60);

fn back(_: &mut Flow, action: Action) -> Option<Step> {
    (action == Action::Back).then_some(Step::Brain)
}

impl Flow {
    pub(super) async fn brain(&mut self) -> Next {
        let Thinking { plan, signed_out } = self.thinking;
        self.show(Screen::Brain { plan, plan_signed_out: signed_out });
        loop {
            let Some(action) = self.pressed_within(ASIDE).await? else { return Ok(Step::Everyday) };
            match action {
                Action::Back => return Ok(Step::Everyday),
                // The plan in use is offered as well: its sign-in runs out one day.
                Action::UsePlan { plan: Plan::Chatgpt } => return Ok(Step::Chatgpt),
                Action::UsePlan { plan: Plan::Claude } => return Ok(Step::Claude),
                Action::UsePlan { plan: Plan::Credits } if plan == Plan::Credits => {
                    return Ok(Step::Everyday);
                }
                Action::UsePlan { plan: Plan::Credits } => {
                    let agent = self.site.agent.clone();
                    return Ok(match self.attend(async move { agent.use_credits().await }, back).await? {
                        Ok(Ok(())) => self.thinks_on(Plan::Credits),
                        Ok(Err(error)) => {
                            tracing::warn!(%error, "credits were not switched on");
                            Step::PlanFailed(Plan::Credits)
                        }
                        Err(step) => step,
                    });
                }
                _ => {}
            }
        }
    }

    fn thinks_on(&mut self, plan: Plan) -> Step {
        self.thinking = Thinking { plan, signed_out: false };
        Step::Everyday
    }

    pub(super) async fn plan_failed(&mut self, plan: Plan) -> Next {
        self.show(Screen::PlanFailed { plan });
        loop {
            let Some(action) = self.pressed_within(ASIDE).await? else { return Ok(Step::Everyday) };
            match action {
                Action::Back => return Ok(Step::Brain),
                Action::Next => {
                    return Ok(match plan {
                        Plan::Chatgpt => Step::Chatgpt,
                        Plan::Claude => Step::Claude,
                        Plan::Credits => Step::Brain,
                    });
                }
                _ => {}
            }
        }
    }

    pub(super) async fn chatgpt(&mut self) -> Next {
        self.show(Screen::Chatgpt { code: None });
        let agent = self.site.agent.clone();
        let mut events = match self.attend(async move { agent.connect_chatgpt().await }, back).await? {
            Ok(Ok(events)) => events,
            Ok(Err(error)) => {
                tracing::warn!(%error, "the sign-in at ChatGPT did not start");
                return Ok(Step::PlanFailed(Plan::Chatgpt));
            }
            Err(step) => return Ok(step),
        };
        let mut page = None;
        loop {
            let mut event = pin!(events.recv());
            match self.race(event.as_mut()).await? {
                Or::Done(Some(ChatgptEvent::Code { code, url })) => {
                    self.show(Screen::Chatgpt { code: Some(code) });
                    page = Some(url);
                }
                Or::Done(Some(ChatgptEvent::Connected)) => return Ok(self.thinks_on(Plan::Chatgpt)),
                Or::Done(Some(ChatgptEvent::Failed(error))) => {
                    tracing::warn!(%error, "ChatGPT was not connected");
                    return Ok(Step::PlanFailed(Plan::Chatgpt));
                }
                Or::Done(None) => return Ok(Step::PlanFailed(Plan::Chatgpt)),
                Or::Pressed(Action::OpenPage) => {
                    if let Some(url) = &page {
                        self.open_url(url);
                    }
                }
                Or::Pressed(Action::Back) => return Ok(Step::Brain),
                Or::Pressed(_) => {}
            }
        }
    }

    pub(super) async fn claude(&mut self) -> Next {
        self.show(Screen::Claude);
        let agent = self.site.agent.clone();
        let mut pane = match self.attend(async move { agent.claude_pane(80, 24).await }, back).await? {
            Ok(Ok(pane)) => pane,
            Ok(Err(error)) => {
                tracing::warn!(%error, "the sign-in at Claude did not start");
                return Ok(Step::PlanFailed(Plan::Claude));
            }
            Err(step) => return Ok(step),
        };
        // Claude Code waits for its code for ever.
        let mut until = Instant::now() + SIGN_IN;
        loop {
            // The press is handled after the read is dropped: both need the pane.
            let press = {
                let mut read = pin!(pane.read());
                let Ok(next) = timeout_at(until, self.race(read.as_mut())).await else {
                    return Ok(Step::Everyday);
                };
                match next? {
                    Or::Done(Some(bytes)) => {
                        // Nobody listens while the window is closed.
                        let _ = self.pane.send(bytes);
                        continue;
                    }
                    Or::Done(None) => break,
                    Or::Pressed(action) => action,
                }
            };
            until = Instant::now() + SIGN_IN;
            let done = match press {
                Action::PaneInput { text } => pane.write(text.as_bytes()).await,
                Action::PaneSize { cols, rows } => pane.resize(cols, rows).await,
                Action::Back => return Ok(Step::Brain),
                _ => Ok(()),
            };
            if let Err(error) = done {
                tracing::warn!(%error, "Claude Code's window");
            }
        }
        if !pane.succeeded().await {
            return Ok(Step::PlanFailed(Plan::Claude));
        }
        let agent = self.site.agent.clone();
        Ok(match self.attend(async move { agent.use_claude().await }, back).await? {
            Ok(Ok(())) => self.thinks_on(Plan::Claude),
            Ok(Err(error)) => {
                tracing::warn!(%error, "the Claude plan was not switched on");
                Step::PlanFailed(Plan::Claude)
            }
            Err(step) => step,
        })
    }
}
