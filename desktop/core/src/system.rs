//! What the program asks of the computer itself.

use std::io;

use async_trait::async_trait;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// Free space where the engine keeps the agent.
    pub free_disk_bytes: u64,
    pub memory_bytes: u64,
    /// For a report: `Ubuntu 24.04.3 LTS`, `macOS 15.2`, `Windows 11 24H2`.
    pub os_version: String,
    pub arch: String,
}

#[async_trait]
pub trait System: Send + Sync {
    async fn facts(&self) -> Facts;
    /// Opens a page in the owner's browser. Only our own and the plans' addresses are ever passed.
    fn open_url(&self, url: &str) -> io::Result<()>;
    /// The system's own update settings.
    fn open_system_update(&self) -> io::Result<()>;
    fn set_autostart(&self, on: bool) -> io::Result<()>;
    /// While on, the computer does not fall asleep as long as it is plugged in.
    fn set_keep_awake(&self, on: bool);
    /// The program opens by itself, once, after the next start of the computer, whoever restarts it.
    fn open_after_restart(&self) -> io::Result<()> {
        Ok(())
    }
    fn restart_computer(&self) -> io::Result<()>;
    /// Restarts into the firmware settings, where virtualization is switched on.
    fn restart_into_firmware(&self) -> io::Result<()>;
}
