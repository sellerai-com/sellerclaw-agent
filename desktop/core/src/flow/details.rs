//! Home and Offline looked at closely: what the agent does and has done, its log, a word to the
//! support. The agent is asked about it only while this is open.

use std::time::Duration;

use super::everyday::Update;
use super::{Failure, Flow, Quit, Step};
use crate::config::UPDATE_DISK_BYTES;
use crate::report::{self, SAVED_LINES};
use crate::view::{Action, Details, Newer, Said, Screen};

/// Who opens the details wants to know about a newer version now.
const LOOKED_LATELY: Duration = Duration::from_secs(10 * 60);

/// The details as they stand open.
#[derive(Default)]
pub(super) struct Open {
    /// As the agent said last.
    known: Option<Details>,
    old: bool,
    said: Said,
    folder: Option<String>,
    /// A press that takes time, done between two looks at the agent.
    todo: Option<Todo>,
}

enum Todo {
    SaveLog,
    Tell(String),
}

impl Flow {
    /// The screen of a working agent, or of one that cannot reach the cloud.
    pub(super) fn everyday_screen(&self, online: bool) -> Screen {
        let Some(open) = &self.details else {
            return if online { self.home(false) } else { Screen::Offline };
        };
        Screen::Details {
            online,
            plan: self.thinking.plan,
            plan_signed_out: self.thinking.signed_out,
            doing: self.doing.clone(),
            details: open.known.clone().map(Box::new),
            old: open.old,
            newer: self.update.newer(self.site.agent.fetching()),
            needs_bytes: self.update.short_of_disk.then_some(UPDATE_DISK_BYTES),
            said: open.said,
            folder: open.folder.clone(),
        }
    }

    /// The presses of this screen and the one that opens it. `false`: this press is not one of them.
    pub(super) fn details_press(&mut self, action: &Action) -> bool {
        let online = match self.view.borrow().screen {
            Screen::Home { updating: false, .. } => true,
            Screen::Offline => false,
            Screen::Details { online, .. } => online,
            _ => return false,
        };
        let Some(open) = &mut self.details else {
            if *action != Action::Details {
                return false;
            }
            self.details = Some(Open::default());
            self.update.look_soon(LOOKED_LATELY);
            self.show(self.everyday_screen(online));
            return true;
        };
        match action {
            Action::Back => self.details = None,
            Action::UpdateAgent => self.update.ask(),
            Action::SaveLog => {
                (open.said, open.todo) = (Said::Saving, Some(Todo::SaveLog));
            }
            Action::Tell { text } => {
                (open.said, open.todo) = (Said::Sending, Some(Todo::Tell(text.clone())));
            }
            _ => return false,
        }
        self.show(self.everyday_screen(online));
        true
    }

    /// One round of the everyday: reads what the open details show and does what was pressed there.
    pub(super) async fn show_everyday(&mut self, online: bool) -> Result<Option<Step>, Quit> {
        self.doing = self.site.agent.doing().await;
        if self.details.is_some() {
            let agent = self.site.agent.clone();
            let read = match self.attend(async move { agent.details().await }, Self::everyday_press).await? {
                Ok(read) => read,
                Err(step) => return Ok(Some(step)),
            };
            if let Some(open) = &mut self.details {
                match read {
                    Ok(known) => (open.old, open.known) = (known.is_none(), known),
                    // What it said a moment ago is still the best there is.
                    Err(error) => tracing::debug!(%error, "no details"),
                }
            }
        }
        self.show(self.everyday_screen(online));
        let Some(todo) = self.details.as_mut().and_then(|open| open.todo.take()) else { return Ok(None) };
        let (said, folder) = match todo {
            Todo::SaveLog => match self.save_log().await? {
                Ok(folder) => (Said::Saved, folder),
                Err(step) => return Ok(Some(step)),
            },
            Todo::Tell(text) => match self.tell(text).await? {
                Ok(true) => (Said::Sent, None),
                Ok(false) => (Said::NotSent, None),
                Err(step) => return Ok(Some(step)),
            },
        };
        let said = if said == Said::Saved && folder.is_none() { Said::NotSaved } else { said };
        if let Some(open) = &mut self.details {
            // Unless something else was pressed meanwhile.
            if open.todo.is_none() {
                (open.said, open.folder) = (said, folder);
            }
            self.show(self.everyday_screen(online));
        }
        Ok(None)
    }

    /// `agent 5.3.0, OpenClaw 2026.12.17`, as far as it is known.
    fn versions(&self) -> String {
        let known = self.details.as_ref().and_then(|open| open.known.as_ref());
        let named = |name: &str, version: Option<&String>| version.map(|version| format!("{name} {version}"));
        [
            named("program", Some(&self.parts.version)),
            named("agent", known.and_then(|known| known.version.as_ref())),
            named("OpenClaw", known.and_then(|known| known.openclaw_version.as_ref())),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ")
    }

    /// The name of the folder where the log lies now.
    async fn save_log(&mut self) -> Result<Result<Option<String>, Step>, Quit> {
        let (agent, system) = (self.site.agent.clone(), self.parts.system.clone());
        let (home, folder) = (self.parts.config.home.clone(), self.parts.config.downloads.clone());
        let versions = self.versions();
        let work = async move {
            let (facts, log) = (system.facts().await, agent.log_tail(SAVED_LINES).await);
            let saved = tokio::task::spawn_blocking(move || {
                report::save(&folder, &home, &versions, &facts, &log)?;
                let name = folder.file_name().unwrap_or(folder.as_os_str());
                std::io::Result::Ok(name.to_string_lossy().into_owned())
            });
            match saved.await {
                Ok(Ok(folder)) => Some(folder),
                Ok(Err(error)) => {
                    tracing::warn!(%error, "the log was not saved");
                    None
                }
                Err(error) => {
                    tracing::error!(%error, "the log was not saved");
                    None
                }
            }
        };
        self.attend(work, Self::everyday_press).await
    }

    async fn tell(&mut self, text: String) -> Result<Result<bool, Step>, Quit> {
        let Some(token) = self.token().await? else { return Ok(Ok(false)) };
        let error = format!("{}\n\n{}", text.trim(), self.versions());
        let failure = Failure { step: "asked", error: error.trim_start().to_owned() };
        let sending = self.sending(token, &failure);
        self.attend(sending, Self::everyday_press).await
    }
}

impl Update {
    fn newer(&self, arriving: bool) -> Newer {
        if self.here_since.is_some() {
            return if self.asked { Newer::Asked } else { Newer::Ready };
        }
        match (&self.fetching, self.latest) {
            (Some(_), _) if arriving => Newer::Downloading,
            (Some(_), _) => Newer::Checking,
            (None, true) => Newer::Latest,
            (None, false) => Newer::Unknown,
        }
    }
}
