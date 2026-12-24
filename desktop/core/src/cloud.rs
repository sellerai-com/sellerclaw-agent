//! The owner's SellerClaw account: signing in before the agent is downloaded, and where the agent
//! lives now.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// The sign-in the owner approves in the browser. `Debug` hides the code we poll with.
#[derive(Clone, PartialEq, Eq)]
pub struct SignIn {
    /// Ours to poll with; never shown or logged.
    pub device_code: String,
    /// The owner compares it with the page, for example `KTRW-93PX`.
    pub user_code: String,
    /// The approval page, already marked as opened by the program (`from=desktop`).
    pub url: String,
    pub expires_in_s: u64,
    pub interval_s: u64,
}

impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIn").field("expires_in_s", &self.expires_in_s).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Poll {
    Waiting,
    /// The code ran out or was used: ask for a new one.
    Expired,
    Approved(Account),
}

/// Whose agent this is, and the token it works with. `Debug` hides the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub agent_token: String,
    pub user_id: String,
    pub user_email: String,
    pub user_name: String,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account").field("user_id", &self.user_id).finish_non_exhaustive()
    }
}

/// Where the owner's agent lives, as `GET /agent/hosting/place` says.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Place {
    pub place: PlaceKind,
    /// The cloud hears from the agent now, wherever it runs.
    #[serde(default)]
    pub online: bool,
    /// Why the agent will not work even when it is connected.
    #[serde(default)]
    pub blocked_by: Option<Block>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceKind {
    Cloud,
    /// The owner asked for the move already; it ends when this computer connects.
    MovingHere,
    Computer,
    /// Nothing runs anywhere yet.
    NotChosen,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    NoPlan,
    /// The plan is for the owner's own AI and has no SellerClaw agent.
    OwnAssistant,
    PlanPaused,
    NoCredits,
    /// The owner pressed Stop in SellerClaw.
    Stopped,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Move {
    /// The cloud machine keeps working until this computer connects.
    Moving,
    /// Nothing ran in the cloud: this computer may connect.
    Moved,
    AlreadyHere,
}

#[derive(Debug, thiserror::Error)]
pub enum CloudError {
    #[error("the cloud cannot be reached: {0}")]
    Offline(String),
    /// The token is not valid any more.
    #[error("signed out")]
    SignedOut,
    /// The cloud machine is just starting or stopping: ask again in a few seconds.
    #[error("the cloud machine is busy")]
    Busy,
    /// Too many requests from this address: ask again in a minute.
    #[error("asked too often")]
    TooOften,
    #[error("the cloud refused: {status} {message}")]
    Refused { status: u16, message: String },
}

#[async_trait]
pub trait Cloud: Send + Sync {
    async fn sign_in(&self) -> Result<SignIn, CloudError>;
    async fn poll(&self, device_code: &str) -> Result<Poll, CloudError>;
    async fn place(&self, token: &str) -> Result<Place, CloudError>;
    async fn move_here(&self, token: &str) -> Result<Move, CloudError>;
    /// Takes back a move that has not ended yet. Nothing to take back is not an error.
    async fn cancel_move(&self, token: &str) -> Result<(), CloudError>;
    async fn send_report(&self, token: &str, report: &crate::report::Report) -> Result<(), CloudError>;
}
