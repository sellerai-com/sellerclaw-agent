//! What the window shows and what the owner can press. The window holds no logic: it draws a
//! [`View`] and sends back an [`Action`].

use serde::{Deserialize, Serialize};

use crate::cloud::Block;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    Linux,
    Mac,
    Win,
}

impl Os {
    pub const HERE: Self = if cfg!(target_os = "macos") {
        Self::Mac
    } else if cfg!(windows) {
        Self::Win
    } else {
        Self::Linux
    };
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct View {
    pub os: Os,
    /// The program's own version.
    pub version: String,
    #[serde(flatten)]
    pub screen: Screen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Windows installs a part of itself and asks the owner for permission.
    Permit,
    /// The engine: Linux's own on macOS and Windows, nothing or a moment on Linux.
    Prepare,
    Download,
    Unpack,
    Start,
}

/// What pays for the agent's thinking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    #[default]
    Credits,
    Chatgpt,
    Claude,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "screen", rename_all = "snake_case")]
pub enum Screen {
    /// The program has just opened and is looking around.
    Looking,
    Welcome {
        download_bytes: u64,
        disk_bytes: u64,
    },
    /// An agent installed by the command is already here.
    Found,

    // Before the download: every question there is.
    Permission {
        /// The installation ends the owner's Docker Desktop and other Linux programs.
        stops_others: bool,
    },
    Denied,
    Restart,
    /// `code` is absent while it is being asked for. `cancel`: only a report waits for the sign-in,
    /// and Back leads to the failure it is about.
    Signin {
        code: Option<String>,
        cancel: bool,
    },
    Expired {
        cancel: bool,
    },
    /// The agent runs in the cloud now: move it here?
    Cloud,
    /// Setting up waits for the internet and goes on by itself.
    NoInternet {
        cancel: bool,
    },

    Installing {
        phase: Phase,
        done_bytes: u64,
        total_bytes: u64,
        percent: u8,
    },
    Moving,

    // Everyday.
    Home {
        plan: Plan,
        /// The plan's sign-in ran out: the agent waits for a new one.
        plan_signed_out: bool,
        autostart: bool,
        keep_awake: bool,
        updating: bool,
        /// The disk is too full for the next version of the agent, which needs so many free bytes.
        needs_bytes: Option<u64>,
        /// `None`: the agent does not say, because it is older than this program or has just started.
        doing: Option<Doing>,
    },
    /// Working, but the cloud cannot be reached.
    Offline,
    /// Home and Offline for the curious: everything there is to know, and no switches.
    Details {
        online: bool,
        plan: Plan,
        plan_signed_out: bool,
        doing: Option<Doing>,
        /// `None`: it has not answered yet.
        details: Option<Box<Details>>,
        /// The agent is older than this screen and has nothing to tell.
        old: bool,
        newer: Newer,
        needs_bytes: Option<u64>,
        said: Said,
        /// Where the log was saved: the name of the folder.
        folder: Option<String>,
    },
    Starting,
    Stopping,
    Stopped,
    /// The agent works in the cloud, this computer waits.
    Standby,
    /// The agent works on another computer of the owner.
    Elsewhere,
    /// This computer was signed out in SellerClaw.
    SignedOut,
    /// SellerClaw does not let the agent work; the reason is settled there, not here.
    Blocked {
        reason: Block,
    },

    Brain {
        plan: Plan,
        plan_signed_out: bool,
    },
    /// `code` is absent while OpenAI is being asked for it.
    Chatgpt {
        code: Option<String>,
    },
    /// Claude Code's own window; its bytes travel apart from the views.
    Claude,
    /// The plan was not connected.
    PlanFailed {
        plan: Plan,
    },

    // Something is in the way.
    Virt,
    Disk {
        need_bytes: u64,
        free_bytes: u64,
    },
    Memory {
        need_bytes: u64,
        have_bytes: u64,
    },
    Old,
    /// The agent does not run on this processor.
    Processor,
    /// Linux: containers cannot run under this account, and only an administrator can change it.
    Account,
    /// The download stopped; what has arrived is kept. It goes on by itself after a minute.
    Download,
    /// macOS: the program has to be moved to Applications and opened from there.
    Applications,
    Failed {
        /// The agent could not be removed. Next tries again, Back keeps the agent.
        removal: bool,
        report: ReportState,
    },
    /// The move takes longer than usual and is not finished.
    Movefail,

    /// The browser is open on Hosting.
    Web,
    Remove {
        freed_bytes: Option<u64>,
    },
    Removing,
    Removed,
    /// The program itself is being replaced; the new one opens by itself.
    Updating,
}

/// What the agent is busy with, in its own words (`event_feed.py`); times are RFC 3339.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Doing {
    pub kind: Busy,
    /// Of a task.
    pub name: Option<String>,
    /// The messenger that a message waits for.
    pub channel: Option<String>,
    pub since: Option<String>,
    /// When a used up plan is reset.
    pub until: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Busy {
    Idle,
    Chat,
    Whatsapp,
    Telegram,
    Task,
    /// A message waits until `channel` is back.
    Waiting,
    /// The owner's plan is used up, the agent goes on when it is reset.
    Limit,
    /// Something else, or something a newer agent has a name for.
    #[serde(other)]
    Work,
}

/// How the agent stands and what it has done, as its `/details` says.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Details {
    pub version: Option<String>,
    /// For a report only.
    #[serde(skip_serializing)]
    pub openclaw_version: Option<String>,
    pub up_since: Option<String>,
    /// The newest first.
    pub events: Vec<Event>,
    /// Only those the owner has connected.
    pub messengers: Vec<Messenger>,
    pub plan: Option<Usage>,
    /// Of an agent that works on them.
    pub credits: Option<Credits>,
    pub next_task: Option<NextTask>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub at: String,
    pub kind: Happening,
    pub name: Option<String>,
    pub channel: Option<String>,
    pub provider: Option<String>,
    pub seconds: Option<f64>,
    pub until: Option<String>,
    pub version: Option<String>,
    /// Of a messenger that is down, see `Messenger`.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Happening {
    Started,
    Stopped,
    Failed,
    Updated,
    Chat,
    ChatFailed,
    Messenger,
    MessengerFailed,
    Task,
    TaskFailed,
    Offline,
    Online,
    MessengerDown,
    MessengerUp,
    MessengerUnlinked,
    Waiting,
    Plan,
    Limit,
    LimitOver,
    PlanSignedOut,
    /// Of a newer agent: the window leaves it out.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Messenger {
    pub channel: String,
    pub connected: bool,
    /// `bot_token`: Telegram does not accept it, and only the owner can bring a new one.
    pub reason: Option<String>,
}

/// How much of the owner's plan is used up.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub state: Option<String>,
    pub windows: Vec<Window>,
    pub resumes_at: Option<String>,
    /// Claude tells only while the agent works, so this can be hours ago.
    pub limits_observed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Credits {
    pub left: f64,
    pub renews_at: Option<String>,
    pub observed_at: Option<String>,
}

/// A plan has two, or only the weekly one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub window: String,
    pub used_percent: f64,
    pub reset_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextTask {
    pub name: String,
    pub at: String,
}

/// Is there a newer version of the agent?
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Newer {
    Unknown,
    Checking,
    Downloading,
    Latest,
    /// It is here and takes the old one's place when the agent has nothing to do.
    Ready,
    /// The owner does not want to wait for a quiet hour: the end of the present work is enough.
    Asked,
}

/// The answer to the two buttons of the details.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Said {
    #[default]
    Nothing,
    Saving,
    Saved,
    NotSaved,
    Sending,
    Sent,
    NotSent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportState {
    None,
    Sending,
    Sent,
    NotSent,
}

/// Every button and switch of the window and of the menu in the tray.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// The main button of a screen: Install, Continue, Try again, Get a new code, Check again.
    Next,
    /// Leaves a side screen (brain, remove, web, a plan's sign-in) without changing anything.
    Back,
    /// Restart the computer, or restart it into its firmware settings on the `virt` screen.
    Restart,
    /// Open the page of the current step again (sign-in, a plan's sign-in, hosting, billing, system update).
    OpenPage,
    MoveHere,
    StayInCloud,
    UseCloud,
    Chat,
    /// Open the settings of the messengers on the site.
    OpenMessengers,
    Start,
    Stop,
    SetAutostart {
        on: bool,
    },
    SetKeepAwake {
        on: bool,
    },
    ChoosePlan,
    UsePlan {
        plan: Plan,
    },
    /// Keys typed into Claude Code's window, and its size.
    PaneInput {
        text: String,
    },
    PaneSize {
        cols: u16,
        rows: u16,
    },
    SendReport,
    /// Everything about the working agent; Back leads home.
    Details,
    /// Changes to the newer version as soon as the agent ends what it is doing.
    UpdateAgent,
    SaveLog,
    /// Tells the support what is wrong, in the owner's words, with the log.
    Tell {
        text: String,
    },
    AskRemove,
    Remove,
    /// From the tray: stop the agent and leave.
    Quit,
    /// From the program's own update, never from the window: stop the agent as soon as it has nothing
    /// to do. `Screen::Updating` is the answer; without it the agent is busy. `Next` takes it back.
    #[serde(skip)]
    MakeWay,
}
