//! What the program remembers between its starts.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cloud::Account;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Install was never pressed.
    #[default]
    Fresh,
    /// Install was pressed; every start of the program goes on from there.
    Setup,
    Installed,
}

/// Which engine holds our agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Holder {
    #[default]
    Own,
    /// Docker of the owner, where the command installed it.
    Docker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub stage: Stage,
    pub holder: Holder,
    /// The owner keeps the agent in the cloud; this computer waits.
    pub in_cloud: bool,
    /// The owner pressed Stop.
    pub stopped: bool,
    /// The owner pressed Remove, and it is not finished: nothing else happens before that.
    pub removing: bool,
    /// There was enough space when the setup began. What it took since then does not count again.
    pub room_checked: bool,
    pub autostart: bool,
    /// The uninstaller of Windows took the autostart away and left everything else.
    pub autostart_lost: bool,
    pub keep_awake: bool,
    /// Only until the agent has it. Kept in a file of its own that nobody else may read.
    #[serde(skip)]
    pub account: Option<Account>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            stage: Stage::Fresh,
            holder: Holder::Own,
            in_cloud: false,
            stopped: false,
            removing: false,
            room_checked: false,
            autostart: true,
            autostart_lost: false,
            keep_awake: true,
            account: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn state(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    fn account(&self) -> PathBuf {
        self.dir.join("sign-in.json")
    }

    /// Damaged or missing files read as a fresh start: every step checks what is already done.
    pub fn load(&self) -> Saved {
        let mut saved: Saved = read(&self.state()).unwrap_or_default();
        saved.account = read(&self.account());
        saved
    }

    pub fn save(&self, saved: &Saved) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        match &saved.account {
            Some(account) => write_private(&self.account(), &serde_json::to_vec(account)?)?,
            None => forget(&self.account())?,
        }
        write_private(&self.state(), &serde_json::to_vec_pretty(saved)?)
    }

    pub fn clear(&self) -> io::Result<()> {
        forget(&self.account())?;
        forget(&self.state())
    }
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn forget(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Whole or not at all, and readable by the owner alone (on Windows the profile folder sees to it).
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let part = path.with_extension("part");
    forget(&part)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&part)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&part, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> Account {
        Account {
            agent_token: "sca_test".into(),
            user_id: "7b0c6f3e-0000-4000-8000-000000000001".into(),
            user_email: "owner@example.com".into(),
            user_name: "Owner".into(),
        }
    }

    #[test]
    fn a_missing_or_damaged_file_is_a_fresh_start() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        assert_eq!(store.load(), Saved::default());
        fs::write(dir.path().join("state.json"), b"{ half").unwrap();
        assert_eq!(store.load(), Saved::default());
    }

    #[test]
    fn everything_comes_back_and_the_token_stays_out_of_the_state_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let saved =
            Saved { stage: Stage::Setup, autostart: false, account: Some(account()), ..Saved::default() };
        store.save(&saved).unwrap();
        assert_eq!(store.load(), saved);
        assert!(!fs::read_to_string(dir.path().join("state.json")).unwrap().contains("sca_"));

        store.save(&Saved { account: None, ..saved }).unwrap();
        assert!(!dir.path().join("sign-in.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_token() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        store.save(&Saved { account: Some(account()), ..Saved::default() }).unwrap();
        let mode = fs::metadata(dir.path().join("sign-in.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
