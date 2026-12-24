//! Where Linux containers run on this computer. Everything above an engine talks to it through the
//! Docker API that every one of them speaks.

use std::io;
use std::sync::Arc;

use async_trait::async_trait;

use crate::config::Config;
use crate::host::{Host, Stream};

pub mod docker;
pub mod lima;
pub mod podman;
pub mod wsl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    /// Docker the owner has already; never installed, stopped or removed by us.
    Docker,
    Podman,
    Lima,
    Wsl,
}

/// What stands between this computer and a running engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// [`Engine::start`] is enough.
    Ready,
    /// [`Engine::prepare`] has work to do, without a question to the owner.
    Prepare,
    /// The system will ask the owner for permission during [`Engine::permit`].
    Permission,
    /// The computer has to be restarted first.
    Restart,
    /// Virtualization is off in the computer's firmware.
    VirtualizationOff,
    SystemTooOld,
    /// Windows on an ARM processor: the engine is made for the others.
    OtherProcessor,
    /// This user account may not run containers.
    Account,
    /// macOS: the program was opened right from its disk image, and what it starts there would be
    /// gone with it. The owner has to move it to Applications.
    Misplaced,
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The owner answered No to the system's question.
    #[error("permission denied")]
    Denied,
    /// The computer turned out not to be ready after all.
    #[error("not ready: {0:?}")]
    NotReady(Check),
    /// Something had to be downloaded and could not be.
    #[error("download failed: {0}")]
    Download(String),
    /// The owner's Docker was taken off this computer, and everything in it.
    #[error("Docker is not on this computer")]
    Absent,
    #[error("{0}")]
    Failed(String),
}

impl From<io::Error> for EngineError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

/// Bytes of the engine's own preparation: done, total (0 while unknown).
pub type Progress<'a> = &'a (dyn Fn(u64, u64) + Send + Sync);

#[async_trait]
pub trait Engine: Send + Sync {
    fn kind(&self) -> EngineKind;

    /// Looks, changes nothing. Quick enough for every start of the program.
    async fn check(&self) -> Result<Check, EngineError>;

    /// Does what needs the system's permission question (Windows only). `Restart` when the computer
    /// has to be restarted afterwards, else what [`Self::check`] would say now. `progress` follows a
    /// download before the question; it is not called once the question may come.
    async fn permit(&self, _progress: Progress<'_>) -> Result<Check, EngineError> {
        self.check().await
    }

    /// Saying yes to that question ends other programs the owner may be working in.
    async fn permit_stops_others(&self) -> bool {
        false
    }

    /// Puts the engine on this computer. Safe to repeat after it was interrupted anywhere.
    async fn prepare(&self, progress: Progress<'_>) -> Result<(), EngineError>;

    /// Returns once [`Self::connect`] works. Does nothing when it already runs.
    async fn start(&self) -> Result<(), EngineError>;

    /// Frees the memory the engine takes. Containers are already stopped. Nothing to stop is fine too.
    async fn stop(&self) -> Result<(), EngineError>;

    /// Takes the engine and everything in it off this computer. Containers are already removed.
    async fn remove(&self) -> Result<(), EngineError>;

    /// A new connection to the Docker API.
    async fn connect(&self) -> io::Result<Stream>;

    /// Bytes this engine takes on the disk now, when it can tell.
    async fn disk_used(&self) -> Option<u64> {
        None
    }

    /// Bytes the engine downloads in [`Self::prepare`], for the first screen.
    fn download_bytes(&self) -> u64 {
        0
    }
}

/// The engine of this system.
pub fn own(config: &Config, host: Arc<dyn Host>) -> Arc<dyn Engine> {
    if cfg!(target_os = "macos") {
        Arc::new(lima::Lima::new(config, host))
    } else if cfg!(windows) {
        Arc::new(wsl::Wsl::new(config, host))
    } else {
        Arc::new(podman::Podman::new(config, host))
    }
}
