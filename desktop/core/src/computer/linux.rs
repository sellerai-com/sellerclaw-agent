//! A Linux desktop. What keeps the computer awake is asked of the desktop's portal, which GNOME, KDE
//! and Cinnamon all have. A lock of `systemd-inhibit` would not stop GNOME: before systemd 257 logind
//! lets a user override the user's own lock.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use zbus::zvariant::Value;

use super::page;
use crate::config::Config;
use crate::host::Host;
use crate::system::{Facts, System};

/// What our package calls the program and its icon.
const NAME: &str = "sellerclaw-desktop";
const POWER: &str = "/sys/class/power_supply";
const POWER_EVERY: Duration = Duration::from_secs(60);
/// The first one that is there opens.
const UPDATERS: [&[&str]; 4] = [
    &["update-manager"],
    &["mintupdate"],
    &["plasma-discover", "--mode", "update"],
    &["gnome-software", "--mode=updates"],
];

pub struct Computer {
    data: PathBuf,
    config: PathBuf,
    awake: Mutex<Option<JoinHandle<()>>>,
}

impl Computer {
    pub fn new(_config: &Config, _host: Arc<dyn Host>) -> Self {
        Self {
            data: dirs::data_dir().unwrap_or_default(),
            config: dirs::config_dir().unwrap_or_default(),
            awake: Mutex::new(None),
        }
    }

    fn autostart(&self) -> PathBuf {
        self.config.join("autostart/ai.sellerclaw.desktop.desktop")
    }

    fn write_autostart(&self, options: &str) -> io::Result<()> {
        let file = self.autostart();
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(file, entry(&std::env::current_exe()?, options))
    }
}

#[async_trait]
impl System for Computer {
    async fn facts(&self) -> Facts {
        let read = |file: &str| fs::read_to_string(file).unwrap_or_default();
        Facts {
            free_disk_bytes: free(&self.data.join("containers")).unwrap_or_default(),
            memory_bytes: memory(&read("/proc/meminfo")).unwrap_or_default(),
            os_version: os_name(&read("/etc/os-release")).unwrap_or_else(|| "Linux".into()),
            arch: std::env::consts::ARCH.into(),
        }
    }

    fn open_url(&self, url: &str) -> io::Result<()> {
        let mut command = Command::new("xdg-open");
        command.arg(page(url)?.as_str());
        launch(command)
    }

    fn open_system_update(&self) -> io::Result<()> {
        for updater in UPDATERS {
            let mut command = Command::new(updater[0]);
            command.args(&updater[1..]);
            match launch(command) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                done => return done,
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }

    fn set_autostart(&self, on: bool) -> io::Result<()> {
        if on {
            return self.write_autostart(" --background");
        }
        match fs::remove_file(self.autostart()) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn set_keep_awake(&self, on: bool) {
        let mut awake = self.awake.lock().unwrap_or_else(PoisonError::into_inner);
        if !on {
            if let Some(task) = awake.take() {
                task.abort();
            }
        } else if awake.is_none() {
            *awake = Some(tokio::spawn(keep_awake()));
        }
    }

    fn restart_computer(&self) -> io::Result<()> {
        self.write_autostart("")?;
        let mut command = Command::new("systemctl");
        command.arg("reboot");
        launch(command)
    }

    fn restart_into_firmware(&self) -> io::Result<()> {
        let mut command = Command::new("systemctl");
        command.args(["reboot", "--firmware-setup"]);
        launch(command)
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        self.set_keep_awake(false);
    }
}

/// Starts a program of the desktop, which stays when this one is closed.
fn launch(mut command: Command) -> io::Result<()> {
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("SELLERCLAW_") {
            command.env_remove(name);
        }
    }
    let mut child =
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn()?;
    // Somebody has to take note of its end, or it stays in the list of processes.
    std::thread::spawn(move || match child.wait() {
        Ok(status) if status.success() => {}
        ended => tracing::warn!(program = ?command.get_program(), ?ended, "a program of the desktop failed"),
    });
    Ok(())
}

/// Bytes an ordinary user may still write where `path` is or would be.
fn free(path: &Path) -> Option<u64> {
    let there = path.ancestors().find(|path| path.exists())?;
    let disk = rustix::fs::statvfs(there).ok()?;
    Some(disk.f_bavail * disk.f_frsize)
}

/// `MemTotal:       32768000 kB`
fn memory(meminfo: &str) -> Option<u64> {
    let total = meminfo.lines().find_map(|line| line.strip_prefix("MemTotal:"))?;
    Some(total.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

fn os_name(os_release: &str) -> Option<String> {
    let name = os_release.lines().find_map(|line| line.strip_prefix("PRETTY_NAME="))?;
    Some(name.trim_matches('"').to_owned())
}

/// The file that starts the program together with the desktop. `TryExec`: it says nothing once the
/// program is removed.
fn entry(program: &Path, options: &str) -> String {
    // While the package is updated, the running program has no path any more.
    let (exec, there) = if program.starts_with("/usr/bin") {
        (NAME.to_owned(), NAME.to_owned())
    } else {
        let program = program.to_string_lossy();
        let mut quoted = String::new();
        for letter in program.chars() {
            match letter {
                // Hidden twice: from the quotes, and from the file, where a backslash is two.
                '"' | '`' | '$' => quoted.push_str(r"\\"),
                '\\' => quoted.push_str(r"\\\"),
                '%' => quoted.push('%'),
                _ => {}
            }
            quoted.push(letter);
        }
        (format!("\"{quoted}\""), program.replace('\\', r"\\"))
    };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=SellerClaw\n\
         Exec={exec}{options}\n\
         TryExec={there}\n\
         Icon={NAME}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// Until it is aborted: while the computer is plugged in, it does not fall asleep by itself. The
/// screen may still go dark.
async fn keep_awake() {
    let mut held = None;
    let mut told = false;
    loop {
        if !plugged_in(Path::new(POWER)) {
            held = None;
        } else if held.is_none() {
            match inhibit().await {
                Ok(connection) => held = Some(connection),
                Err(error) if !told => {
                    tracing::warn!(%error, "the desktop does not let the computer stay awake");
                    told = true;
                }
                Err(_) => {}
            }
        }
        sleep(POWER_EVERY).await;
    }
}

/// Holds for as long as the connection is open, so it ends with this program, however that ends.
async fn inhibit() -> zbus::Result<zbus::Connection> {
    const SUSPEND: u32 = 4;
    let connection = zbus::Connection::session().await?;
    let options = HashMap::from([("reason", Value::from("The SellerClaw agent is working"))]);
    connection
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Inhibit"),
            "Inhibit",
            &("", SUSPEND, options),
        )
        .await?;
    Ok(connection)
}

/// Some supply gives power, or no battery of the computer itself is being drained.
fn plugged_in(power: &Path) -> bool {
    let Ok(supplies) = fs::read_dir(power) else { return true };
    let mut drained = false;
    for supply in supplies.flatten() {
        let read = |file: &str| fs::read_to_string(supply.path().join(file)).unwrap_or_default();
        if read("type").trim() != "Battery" {
            if read("online").trim() == "1" {
                return true;
            }
        } else if read("scope").trim() != "Device" {
            // Not the battery of a mouse or a headset.
            drained |= read("status").trim() == "Discharging";
        }
    }
    !drained
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, file: &str, text: &str) {
        let file = dir.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn computer(dir: &Path) -> Computer {
        Computer { data: dir.join("data"), config: dir.join("config"), awake: Mutex::new(None) }
    }

    #[tokio::test]
    async fn the_facts_come_from_the_system() {
        let dir = tempfile::tempdir().unwrap();
        let facts = computer(dir.path()).facts().await;
        assert!(facts.free_disk_bytes > 0, "Podman's folder does not exist yet, its disk does");
        assert!(facts.memory_bytes > 1 << 28);
        assert_ne!(facts.os_version, "");
        assert_eq!(memory("MemTotal:       32768000 kB\nMemFree: 1 kB\n"), Some(33_554_432_000));
        assert_eq!(
            os_name("NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.3 LTS\"\n").as_deref(),
            Some("Ubuntu 24.04.3 LTS")
        );
    }

    #[test]
    fn autostart_is_a_file_that_comes_and_goes() {
        let dir = tempfile::tempdir().unwrap();
        let computer = computer(dir.path());
        computer.set_autostart(false).unwrap();
        computer.set_autostart(true).unwrap();
        let text =
            fs::read_to_string(dir.path().join("config/autostart/ai.sellerclaw.desktop.desktop")).unwrap();
        assert!(text.starts_with("[Desktop Entry]\nType=Application\nName=SellerClaw\n"));
        assert!(
            text.contains(&format!("Exec=\"{}\" --background\n", std::env::current_exe().unwrap().display()))
        );
        computer.set_autostart(false).unwrap();
        assert!(!computer.autostart().exists());
    }

    #[test]
    fn the_installed_program_is_started_by_its_name_and_any_other_by_its_path() {
        let exec = |program: &str| {
            let text = entry(Path::new(program), " --background");
            text.lines().find_map(|line| line.strip_prefix("Exec=")).unwrap().to_owned()
        };
        assert_eq!(exec("/usr/bin/sellerclaw-desktop"), "sellerclaw-desktop --background");
        assert_eq!(exec("/usr/bin/sellerclaw-desktop (deleted)"), "sellerclaw-desktop --background");
        assert_eq!(exec("/home/anna/my apps/check"), r#""/home/anna/my apps/check" --background"#);
        assert_eq!(exec(r"/a$b\c%d"), r#""/a\\$b\\\\c%%d" --background"#);
    }

    #[test]
    fn a_program_that_was_removed_is_not_started() {
        let there = |program: &str| {
            let text = entry(Path::new(program), " --background");
            text.lines().find_map(|line| line.strip_prefix("TryExec=")).unwrap().to_owned()
        };
        assert_eq!(there("/usr/bin/sellerclaw-desktop"), "sellerclaw-desktop");
        assert_eq!(there("/home/anna/my apps/check"), "/home/anna/my apps/check", "no quotes here");
        assert_eq!(there(r"/a\b%d"), r"/a\\b%d");
    }

    #[test]
    fn a_computer_is_plugged_in_unless_its_own_battery_is_drained() {
        let supplies = |list: &[(&str, &str)]| {
            let dir = tempfile::tempdir().unwrap();
            for (file, text) in list {
                write(dir.path(), file, text);
            }
            plugged_in(dir.path())
        };
        assert!(supplies(&[]), "a desktop computer");
        assert!(plugged_in(Path::new("/nowhere")));
        let laptop = |online, status| {
            supplies(&[
                ("AC/type", "Mains\n"),
                ("AC/online", online),
                ("BAT0/type", "Battery\n"),
                ("BAT0/status", status),
            ])
        };
        assert!(laptop("1\n", "Charging\n"));
        assert!(laptop("1\n", "Discharging\n"), "a weak charger");
        assert!(laptop("0\n", "Full\n"));
        assert!(!laptop("0\n", "Discharging\n"));
        assert!(supplies(&[
            ("hidpp_battery_0/type", "Battery\n"),
            ("hidpp_battery_0/scope", "Device\n"),
            ("hidpp_battery_0/status", "Discharging\n"),
        ]));
    }

    /// GNOME says what the programs of the session ask of it; 4 is "do not suspend", 8 would keep the
    /// screen on.
    #[tokio::test]
    #[ignore = "needs a GNOME session on a computer that is plugged in"]
    async fn the_desktop_hears_that_the_computer_has_to_stay_awake() {
        fn asked() -> String {
            let args = ["--user", "get-property", "org.gnome.SessionManager", "/org/gnome/SessionManager"];
            let mut command = Command::new("busctl");
            command.args(args).args(["org.gnome.SessionManager", "InhibitedActions"]);
            String::from_utf8(command.output().unwrap().stdout).unwrap().trim().to_owned()
        }
        let dir = tempfile::tempdir().unwrap();
        let computer = computer(dir.path());
        assert_eq!(asked(), "u 0", "another program keeps this computer awake");
        computer.set_keep_awake(true);
        computer.set_keep_awake(true);
        sleep(Duration::from_secs(1)).await;
        assert_eq!(asked(), "u 4");
        computer.set_keep_awake(false);
        sleep(Duration::from_secs(1)).await;
        assert_eq!(asked(), "u 0");
    }
}
