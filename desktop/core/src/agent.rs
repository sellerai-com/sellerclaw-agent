//! Our agent on this computer: its container and the local control API inside it.

use async_trait::async_trait;

use crate::cloud::Account;
use crate::view::{Details, Doing, Phase, Plan};

/// What the engine holds of the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Here {
    /// No container. The image may be there, whole or in part.
    Nothing,
    Stopped,
    Running,
}

/// What the running agent says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// The container does not answer yet.
    Silent,
    /// It has no account, or the cloud took the sign-in back.
    SignedOut,
    /// It waits, because the agent lives in the cloud.
    InCloud,
    /// The cloud machine is handing the agent over.
    MovingIn,
    /// Another computer holds the agent.
    Elsewhere,
    /// The cloud cannot be reached.
    Offline,
    /// Connected; OpenClaw is starting.
    Starting,
    Working,
    /// Connected, but OpenClaw does not run: ask [`crate::cloud::Cloud::place`] why.
    Idle,
    /// OpenClaw failed to start.
    Broken(String),
    /// The agent stopped trying to connect; only a restart of the container helps.
    Stuck,
}

/// What the agent thinks on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Thinking {
    pub plan: Plan,
    /// The sign-in of this plan ran out: the agent waits until the owner signs in to it again.
    pub signed_out: bool,
}

/// May the container be replaced now?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    /// The agent has nothing to do and takes no new work for two minutes.
    Ready,
    Busy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatgptEvent {
    /// The owner enters `code` at `url`, on OpenAI's own page.
    Code {
        code: String,
        url: String,
    },
    Connected,
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// The download stopped; the engine keeps the finished layers.
    #[error("download stopped: {0}")]
    Download(String),
    #[error("not enough space on the disk")]
    NoSpace,
    #[error("the agent did not start: {0}")]
    NotStarted(String),
    #[error("the engine does not answer: {0}")]
    Engine(String),
    #[error("{0}")]
    Failed(String),
}

/// Phase, bytes done, bytes in all (0 while unknown).
pub type InstallProgress<'a> = &'a (dyn Fn(Phase, u64, u64) + Send + Sync);

/// A terminal inside the container, for Claude Code's own sign-in. Its bytes go to the window and
/// back as they are: never read, never logged, never stored.
#[async_trait]
pub trait Pane: Send {
    /// `None` when the command has ended.
    async fn read(&mut self) -> Option<Vec<u8>>;
    async fn write(&mut self, bytes: &[u8]) -> Result<(), AgentError>;
    async fn resize(&mut self, cols: u16, rows: u16) -> Result<(), AgentError>;
    /// After the end: did the command succeed?
    async fn succeeded(&mut self) -> bool;
}

#[async_trait]
pub trait Agent: Send + Sync {
    async fn look(&self) -> Result<Here, AgentError>;

    /// Download, unpack, create, start, wait for the first answer. Goes on from wherever an earlier
    /// attempt stopped.
    async fn install(&self, progress: InstallProgress<'_>) -> Result<(), AgentError>;
    /// Starts what is here. A version that is downloaded already takes the place of a stopped one.
    async fn start(&self) -> Result<(), AgentError>;
    async fn stop(&self) -> Result<(), AgentError>;
    async fn restart(&self) -> Result<(), AgentError>;
    /// Tells the cloud that the agent leaves this computer. Fine when nothing runs that could.
    async fn sign_out(&self) -> Result<(), AgentError>;
    /// Signs the agent out and deletes the container, the image and, with `data`, what it keeps.
    async fn remove(&self, data: bool) -> Result<(), AgentError>;

    async fn condition(&self) -> Condition;
    /// What it was busy with when [`Agent::condition`] asked. Costs no question of its own.
    async fn doing(&self) -> Option<Doing>;
    /// `None`: this version cannot tell.
    async fn details(&self) -> Result<Option<Details>, AgentError>;
    /// The account the running agent works for.
    async fn account(&self) -> Result<Option<Account>, AgentError>;
    /// Hands the sign-in to the running agent.
    async fn sign_in(&self, account: &Account) -> Result<(), AgentError>;

    /// Downloads a newer version beside the working one. `true`: there is one to change to.
    async fn fetch_update(&self) -> Result<bool, AgentError>;
    /// [`Agent::fetch_update`] has found something new and its bytes are coming.
    fn fetching(&self) -> bool;
    /// `long_waited`: the update has waited for a day. Then only work that is really being done
    /// holds it back, not work that is due soon.
    async fn pause(&self, long_waited: bool) -> Result<Pause, AgentError>;
    /// Replaces the container with the downloaded version; on failure the old one runs again.
    async fn update(&self) -> Result<(), AgentError>;
    /// The version that is here does not work. Downloads the newest one and changes to it when it is
    /// another one; else changes nothing.
    async fn renew(&self, progress: InstallProgress<'_>) -> Result<(), AgentError>;

    async fn plan(&self) -> Result<Thinking, AgentError>;
    /// Starts the sign-in at OpenAI; the events come until `Connected` or `Failed`. Dropping the
    /// receiver cancels it.
    async fn connect_chatgpt(&self) -> Result<tokio::sync::mpsc::Receiver<ChatgptEvent>, AgentError>;
    /// Claude Code's own sign-in, as it is.
    async fn claude_pane(&self, cols: u16, rows: u16) -> Result<Box<dyn Pane>, AgentError>;
    /// After the pane ended well: the agent starts thinking on the plan.
    async fn use_claude(&self) -> Result<(), AgentError>;
    async fn use_credits(&self) -> Result<(), AgentError>;

    /// Bytes the agent takes on the disk, when the engine can tell.
    async fn disk_used(&self) -> Option<u64>;
    /// The last lines of its log, for a report.
    async fn log_tail(&self, lines: u32) -> String;
}
