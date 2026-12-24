//! A Mac, asked and told by the commands that come with it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;

use super::page;
use crate::config::Config;
use crate::engine::lima::borrowed;
use crate::host::{Cmd, Host};
use crate::system::{Facts, System};

/// The program's bundle: see `src-tauri/tauri.conf.json`.
const ID: &str = "ai.sellerclaw.desktop";

pub struct Computer {
    host: Arc<dyn Host>,
    /// The engine keeps the agent here.
    home: PathBuf,
    /// What launchd starts together with the owner's desktop.
    agents: PathBuf,
    awake: Mutex<Option<Child>>,
}

impl Computer {
    pub fn new(config: &Config, host: Arc<dyn Host>) -> Self {
        let computer = Self {
            host,
            home: config.home.clone(),
            agents: dirs::home_dir().unwrap_or_default().join("Library/LaunchAgents"),
            awake: Mutex::new(None),
        };
        computer.follow_the_program();
        computer
    }

    async fn ask(&self, program: &str, args: &[&str]) -> Option<String> {
        let output = self.host.run(Cmd::new(program).args(args.iter().copied())).await.ok()?;
        output.ok().then(|| output.out())
    }

    fn autostart(&self) -> PathBuf {
        self.agents.join(format!("{ID}.plist"))
    }

    /// The owner moved the program, say from the desktop to Applications: launchd would look for it in
    /// the old place, in vain and without a word. A disk image is no place to look in either.
    fn follow_the_program(&self) {
        let Ok(file) = fs::read_to_string(self.autostart()) else { return };
        if program(&file).is_some_and(|program| !program.exists() || borrowed(&program))
            && std::env::current_exe().is_ok_and(|program| !borrowed(&program))
            && let Err(error) = self.set_autostart(true)
        {
            tracing::warn!(%error, "the program will not start with the computer");
        }
    }
}

#[async_trait]
impl System for Computer {
    async fn facts(&self) -> Facts {
        let version = self.ask("sw_vers", &["-productVersion"]).await.unwrap_or_default();
        let memory = self.ask("sysctl", &["-n", "hw.memsize"]).await;
        Facts {
            free_disk_bytes: free(&self.home).unwrap_or_default(),
            memory_bytes: memory.and_then(|bytes| bytes.parse().ok()).unwrap_or_default(),
            os_version: format!("macOS {version}").trim_end().into(),
            arch: std::env::consts::ARCH.into(),
        }
    }

    fn open_url(&self, url: &str) -> io::Result<()> {
        open(page(url)?.as_str())
    }

    fn open_system_update(&self) -> io::Result<()> {
        let version = Command::new("sw_vers").arg("-productVersion").output()?.stdout;
        open(updates(&String::from_utf8_lossy(&version)))
    }

    /// Only the file: launchd reads it at the next login. To tell it now would start the program a
    /// second time, and to tell it that the file is gone would end this one.
    fn set_autostart(&self, on: bool) -> io::Result<()> {
        if on {
            fs::create_dir_all(&self.agents)?;
            return fs::write(self.autostart(), agent(&std::env::current_exe()?));
        }
        match fs::remove_file(self.autostart()) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn set_keep_awake(&self, on: bool) {
        let mut awake = self.awake.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(child) = awake.as_mut() {
            if on && matches!(child.try_wait(), Ok(None)) {
                return;
            }
            let _ = child.kill();
            let _ = child.wait();
            *awake = None;
        }
        if on {
            // `-s` holds only while the Mac is plugged in, and the screen may still go dark; `-w`
            // ends it together with this program, however that ends.
            let program = std::process::id().to_string();
            match quiet("caffeinate").args(["-s", "-w", &program]).spawn() {
                Ok(child) => *awake = Some(child),
                Err(error) => tracing::warn!(%error, "the Mac may fall asleep"),
            }
        }
    }

    /// Nothing on a Mac needs it.
    fn restart_computer(&self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// A Mac has no such settings.
    fn restart_into_firmware(&self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        self.set_keep_awake(false);
    }
}

fn quiet(program: &str) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

fn open(what: &str) -> io::Result<()> {
    let mut child = quiet("open").arg(what).spawn()?;
    // Somebody has to take note of its end, or it stays in the list of processes.
    std::thread::spawn(move || match child.wait() {
        Ok(status) if status.success() => {}
        ended => tracing::warn!(?ended, "nothing opened"),
    });
    Ok(())
}

/// macOS 13 got new settings with new names.
fn updates(version: &str) -> &'static str {
    let major: u32 = version.trim().split('.').next().and_then(|major| major.parse().ok()).unwrap_or(13);
    if major < 13 {
        "x-apple.systempreferences:com.apple.preferences.softwareupdate"
    } else {
        "x-apple.systempreferences:com.apple.Software-Update-Settings.extension"
    }
}

/// Bytes an ordinary user may still write where `path` is or would be.
fn free(path: &Path) -> Option<u64> {
    let there = path.ancestors().find(|path| path.exists())?;
    let disk = rustix::fs::statvfs(there).ok()?;
    Some(disk.f_bavail * disk.f_frsize)
}

/// The file that starts the program together with the desktop. System Settings shows it under Login
/// Items by the name and icon of the bundle it names.
fn agent(program: &Path) -> String {
    let program = program.to_string_lossy();
    let program = program.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    // Without AbandonProcessGroup launchd would end the new program that replaces this one after an
    // update.
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{ID}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{program}</string>
        <string>--background</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>AbandonProcessGroup</key>
    <true/>
    <key>AssociatedBundleIdentifiers</key>
    <string>{ID}</string>
</dict>
</plist>
"#
    )
}

/// The program that a file made by `agent` starts.
fn program(agent: &str) -> Option<PathBuf> {
    let (_, arguments) = agent.split_once("<array>")?;
    let (_, program) = arguments.split_once("<string>")?;
    let (program, _) = program.split_once("</string>")?;
    Some(program.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::RealHost;

    fn computer(dir: &Path) -> Computer {
        Computer {
            host: Arc::new(RealHost),
            home: dir.join("home"),
            agents: dir.join("LaunchAgents"),
            awake: Mutex::new(None),
        }
    }

    #[tokio::test]
    async fn the_facts_come_from_the_system() {
        let dir = tempfile::tempdir().unwrap();
        let facts = computer(dir.path()).facts().await;
        assert!(facts.free_disk_bytes > 0, "the folder does not exist yet, its disk does");
        assert!(facts.memory_bytes > 1 << 30);
        assert!(facts.os_version.starts_with("macOS 1") || facts.os_version.starts_with("macOS 2"));
    }

    #[test]
    fn autostart_is_a_file_that_launchd_understands() {
        let dir = tempfile::tempdir().unwrap();
        let computer = computer(dir.path());
        computer.set_autostart(false).unwrap();
        computer.set_autostart(true).unwrap();
        let read = Command::new("plutil")
            .args(["-extract", "ProgramArguments", "json", "-o", "-"])
            .arg(computer.autostart())
            .output()
            .unwrap();
        let program = std::env::current_exe().unwrap();
        assert_eq!(
            serde_json::from_slice::<Vec<String>>(&read.stdout).unwrap(),
            [&*program.to_string_lossy(), "--background"]
        );
        computer.set_autostart(false).unwrap();
        assert!(!computer.autostart().exists());
    }

    #[test]
    fn a_path_may_have_signs_of_xml_in_it() {
        let path = Path::new("/A & <B> &lt;/x");
        assert!(agent(path).contains("<string>/A &amp; &lt;B&gt; &amp;lt;/x</string>"));
        assert_eq!(program(&agent(path)).unwrap(), path);
    }

    #[test]
    fn the_program_starts_with_the_mac_from_where_its_owner_moved_it() {
        let dir = tempfile::tempdir().unwrap();
        let computer = computer(dir.path());
        let starts = || fs::read_to_string(computer.autostart()).ok().and_then(|file| program(&file));
        computer.follow_the_program();
        assert_eq!(starts(), None, "the owner did not ask for it");

        fs::create_dir_all(&computer.agents).unwrap();
        let old = dir.path().join("old");
        fs::write(&old, "").unwrap();
        fs::write(computer.autostart(), agent(&old)).unwrap();
        computer.follow_the_program();
        assert_eq!(starts(), Some(old.clone()), "a second copy changes nothing");
        fs::remove_file(old).unwrap();
        computer.follow_the_program();
        assert_eq!(starts(), std::env::current_exe().ok());

        // The system's own disk is read-only, like a disk image.
        fs::write(computer.autostart(), agent(Path::new("/bin/ls"))).unwrap();
        computer.follow_the_program();
        assert_eq!(starts(), std::env::current_exe().ok());
    }

    #[test]
    fn the_updates_are_where_this_macos_has_them() {
        assert!(updates("12.7.6\n").ends_with("com.apple.preferences.softwareupdate"));
        for new in ["13.4\n", "26.1\n", ""] {
            assert!(updates(new).ends_with("Software-Update-Settings.extension"));
        }
    }

    #[test]
    fn the_mac_is_kept_awake_by_one_process_that_ends_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let computer = computer(dir.path());
        let pid = || computer.awake.lock().unwrap().as_ref().map(Child::id);
        computer.set_keep_awake(true);
        let first = pid().unwrap();
        computer.set_keep_awake(true);
        assert_eq!(pid(), Some(first));
        computer.awake.lock().unwrap().as_mut().unwrap().kill().unwrap();
        computer.awake.lock().unwrap().as_mut().unwrap().wait().unwrap();
        computer.set_keep_awake(true);
        assert_ne!(pid(), Some(first), "it comes back when it died");
        computer.set_keep_awake(false);
        assert_eq!(pid(), None);
    }
}
