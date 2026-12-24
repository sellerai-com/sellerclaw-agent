//! A Windows computer.

use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::size_of_val;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Power::{
    GetSystemPowerStatus, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
    SYSTEM_POWER_STATUS,
};
use windows_sys::Win32::System::SystemInformation::{
    FirmwareTypeUefi, GetFirmwareType, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};

use super::page;
use crate::config::Config;
use crate::engine::wsl::windows::{Hive, build, elevate, on_arm, open, release, system_dir, wide};
use crate::host::Host;
use crate::system::{Facts, System};

/// The program's name in the lists of what starts with Windows.
const NAME: &str = "SellerClaw";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Once, after the next sign-in, and then forgotten by Windows itself.
const RUN_ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
const POWER_EVERY: Duration = Duration::from_secs(60);
const WINDOWS_11: u32 = 22000;

pub struct Computer {
    home: PathBuf,
    awake: Mutex<Option<JoinHandle<()>>>,
}

impl Computer {
    pub fn new(config: &Config, _host: Arc<dyn Host>) -> Self {
        Self { home: config.home.clone(), awake: Mutex::new(None) }
    }
}

#[async_trait]
impl System for Computer {
    async fn facts(&self) -> Facts {
        Facts {
            free_disk_bytes: free(&self.home).unwrap_or_default(),
            memory_bytes: memory().unwrap_or_default(),
            os_version: version(build(), release()),
            arch: if on_arm() { "aarch64" } else { std::env::consts::ARCH }.into(),
        }
    }

    fn open_url(&self, url: &str) -> io::Result<()> {
        open(page(url)?.as_str())
    }

    fn open_system_update(&self) -> io::Result<()> {
        open("ms-settings:windowsupdate")
    }

    fn set_autostart(&self, on: bool) -> io::Result<()> {
        if on {
            Hive::User.set_text(RUN, NAME, &start(" --background")?)
        } else {
            Hive::User.forget(RUN, NAME)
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

    fn open_after_restart(&self) -> io::Result<()> {
        Hive::User.set_text(RUN_ONCE, NAME, &start("")?)
    }

    fn restart_computer(&self) -> io::Result<()> {
        // Without a delay nothing is forced: a program with unsaved work may still hold it back.
        let mut command = Command::new(system_dir().join("shutdown.exe"));
        let status = command.args(["/r", "/t", "0"]).creation_flags(CREATE_NO_WINDOW).status()?;
        if status.success() { Ok(()) } else { Err(io::Error::other(format!("shutdown ended with {status}"))) }
    }

    fn restart_into_firmware(&self) -> io::Result<()> {
        let mut kind = 0;
        // SAFETY: a number to write into.
        if unsafe { GetFirmwareType(&raw mut kind) } == 0 || kind != FirmwareTypeUefi {
            // An old BIOS cannot be asked for: the owner presses its key during the restart.
            return self.restart_computer();
        }
        let shutdown = system_dir().join("shutdown.exe");
        if elevate(&shutdown, "/r /fw /t 0")? == 0 {
            return Ok(());
        }
        // This firmware takes no such wish. The way there goes through Windows' own menu.
        match elevate(&shutdown, "/r /o /t 0")? {
            0 => Ok(()),
            code => Err(io::Error::other(format!("shutdown ended with {code}"))),
        }
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        self.set_keep_awake(false);
    }
}

/// How Windows starts this program.
fn start(options: &str) -> io::Result<OsString> {
    let mut line = OsString::from("\"");
    line.push(std::env::current_exe()?);
    line.push("\"");
    line.push(options);
    Ok(line)
}

/// Bytes this user may still write where `path` is or would be.
fn free(path: &Path) -> Option<u64> {
    let there = wide(path.ancestors().find(|path| path.exists())?);
    let mut free = 0;
    // SAFETY: the text ends with a zero, the numbers nobody asked for may be left out.
    let known = unsafe { GetDiskFreeSpaceExW(there.as_ptr(), &raw mut free, null_mut(), null_mut()) };
    (known != 0).then_some(free)
}

fn memory() -> Option<u64> {
    let mut status = MEMORYSTATUSEX::default();
    status.dwLength = u32::try_from(size_of_val(&status)).ok()?;
    // SAFETY: the structure says how large it is.
    let known = unsafe { GlobalMemoryStatusEx(&raw mut status) };
    (known != 0).then_some(status.ullTotalPhys)
}

/// `Windows 11 24H2`. In the registry Windows 11 still calls itself Windows 10.
fn version(build: u32, release: Option<OsString>) -> String {
    let name = if build >= WINDOWS_11 { "Windows 11" } else { "Windows 10" };
    match release.as_deref().and_then(OsStr::to_str) {
        Some(release) => format!("{name} {release}"),
        None => format!("{name} build {build}"),
    }
}

/// Until it is aborted: while the computer is plugged in, it does not fall asleep by itself. The
/// screen may still go dark.
async fn keep_awake() {
    let mut held = None;
    let mut told = false;
    loop {
        if !plugged_in() {
            held = None;
        } else if held.is_none() {
            match stay_awake() {
                Ok(request) => held = Some(request),
                Err(error) if !told => {
                    tracing::warn!(%error, "Windows does not let the computer stay awake");
                    told = true;
                }
                Err(_) => {}
            }
        }
        sleep(POWER_EVERY).await;
    }
}

fn plugged_in() -> bool {
    const ON_BATTERY: u8 = 0;
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: a structure to write into. A computer without a battery may know nothing about it.
    unsafe { GetSystemPowerStatus(&raw mut status) == 0 || status.ACLineStatus != ON_BATTERY }
}

/// Holds for as long as the request is open, so it ends with this program, however that ends.
fn stay_awake() -> io::Result<OwnedHandle> {
    let mut reason = wide("The SellerClaw agent is working");
    let context = REASON_CONTEXT {
        Version: 0,
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 { SimpleReasonString: reason.as_mut_ptr() },
    };
    // SAFETY: Windows copies the reason; the handle is ours alone.
    unsafe {
        let request = PowerCreateRequest(&raw const context);
        if request == INVALID_HANDLE_VALUE || request.is_null() {
            return Err(io::Error::last_os_error());
        }
        let request = OwnedHandle::from_raw_handle(request);
        if PowerSetRequest(request.as_raw_handle(), PowerRequestSystemRequired) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_facts_come_from_windows() {
        let computer = Computer { home: std::env::temp_dir().join("not there yet"), awake: Mutex::new(None) };
        let facts = computer.facts().await;
        assert!(facts.free_disk_bytes > 0);
        assert!(facts.memory_bytes > 1 << 30);
        assert!(facts.os_version.starts_with("Windows 1"), "{}", facts.os_version);
        assert_eq!(facts.arch, std::env::consts::ARCH);
    }

    #[test]
    fn windows_11_is_known_by_its_build() {
        assert_eq!(version(26100, Some("24H2".into())), "Windows 11 24H2");
        assert_eq!(version(19045, Some("22H2".into())), "Windows 10 22H2");
        assert_eq!(version(19041, None), "Windows 10 build 19041");
    }

    #[test]
    fn a_page_that_is_none_is_not_opened() {
        let computer = Computer { home: PathBuf::new(), awake: Mutex::new(None) };
        assert!(computer.open_url("file:///C:/Windows/System32/calc.exe").is_err());
    }

    #[test]
    fn the_program_opens_once_after_a_restart() {
        let computer = Computer { home: PathBuf::new(), awake: Mutex::new(None) };
        let before = Hive::User.text(RUN_ONCE, NAME);
        // The screen that asks for a restart may be shown more than once.
        computer.open_after_restart().unwrap();
        computer.open_after_restart().unwrap();
        let line = Hive::User.text(RUN_ONCE, NAME).unwrap().into_string().unwrap();
        assert_eq!(line, format!("\"{}\"", std::env::current_exe().unwrap().display()));
        Hive::User.forget(RUN_ONCE, NAME).unwrap();
        if let Some(before) = before {
            Hive::User.set_text(RUN_ONCE, NAME, &before).unwrap();
        }
    }

    #[test]
    fn autostart_comes_and_goes() {
        let computer = Computer { home: PathBuf::new(), awake: Mutex::new(None) };
        let before = Hive::User.text(RUN, NAME);
        computer.set_autostart(true).unwrap();
        let line = Hive::User.text(RUN, NAME).unwrap().into_string().unwrap();
        assert_eq!(line, format!("\"{}\" --background", std::env::current_exe().unwrap().display()));
        computer.set_autostart(false).unwrap();
        assert_eq!(Hive::User.text(RUN, NAME), None);
        if let Some(before) = before {
            Hive::User.set_text(RUN, NAME, &before).unwrap();
        }
    }

    #[test]
    fn windows_takes_the_wish_to_stay_awake() {
        // `powercfg /requests` names it, but only to an administrator.
        stay_awake().unwrap();
    }
}
