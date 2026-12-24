//! Is this Windows ready for a distribution of ours? Decided without administrator rights and
//! without the texts of `wsl.exe`, which speak the owner's language.

use super::Windows;
use crate::engine::{Check, EngineError};

pub type Version = (u32, u32, u32);

/// WSL's own package installs from here on.
const OLDEST_WINDOWS: u32 = 19041;
pub const WINDOWS_11: u32 = 22000;
const WINDOWS_11_22H2: u32 = 22621;
/// The oldest WSL whose network and clock the engine was written against. A newer one stays as it
/// is: a change of the package stops the owner's other distributions.
pub const OLDEST_WSL: Version = (2, 6, 3);

pub const PLATFORM: &str = "VirtualMachinePlatform";
pub const SUBSYSTEM: &str = "Microsoft-Windows-Subsystem-Linux";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub build: u32,
    /// Parts of Windows that have to be switched on.
    pub missing: Vec<&'static str>,
    pub hypervisor: bool,
    pub firmware: bool,
    pub restart: bool,
}

impl Facts {
    pub fn of(windows: &dyn Windows) -> Self {
        let build = windows.build();
        // As WSL looks for them itself (`wslutil.cpp`, `IsVirtualMachinePlatformInstalled`).
        let mut services = vec!["vmcompute", "HNS"];
        if build >= WINDOWS_11_22H2 {
            services.push("vfpext");
        }
        let mut missing = Vec::new();
        if !services.iter().all(|service| windows.service(service)) {
            missing.push(PLATFORM);
        }
        if build < WINDOWS_11 && !windows.service("LxssManager") {
            missing.push(SUBSYSTEM);
        }
        // `wsl --install` leaves its note even when the parts work at once.
        let restart = windows.restart_noted() || (!missing.is_empty() && windows.wsl_noted());
        Self { build, missing, hypervisor: windows.hypervisor(), firmware: windows.firmware(), restart }
    }

    /// What has to happen before a distribution can be imported; `Prepare` when nothing has to.
    pub fn decide(&self, wsl: Option<Version>) -> Check {
        if self.build < OLDEST_WINDOWS {
            return Check::SystemTooOld;
        }
        // Asked first: Windows calls the firmware's switch off for as long as a hypervisor runs. And
        // the way into the firmware is a restart anyway.
        if !self.hypervisor && !self.firmware {
            return Check::VirtualizationOff;
        }
        if self.restart {
            return Check::Restart;
        }
        // Everything is there and the hypervisor does not start: somebody switched it off at boot.
        if !self.missing.is_empty() || !self.hypervisor || wsl.is_none_or(|wsl| wsl < OLDEST_WSL) {
            return Check::Permission;
        }
        Check::Prepare
    }
}

/// What `wsl.exe` itself says: UTF-8 when it heeds `WSL_UTF8`, UTF-16 when it is too old for that.
pub fn words(bytes: &[u8]) -> String {
    let text = if bytes.contains(&0) {
        let units: Vec<u16> =
            bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.trim().to_owned()
}

/// The first `1.2.3` in a text. The words around it are translated, and WSL's own version comes first.
pub fn version(text: &str) -> Option<Version> {
    text.split(|letter: char| !letter.is_ascii_digit() && letter != '.').find_map(|word| {
        let mut parts = word.split('.').map(str::parse);
        Some((parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?))
    })
}

/// `Wsl/Service/CreateInstance/…`: the part of an error that is not translated.
fn code(text: &str) -> Option<&str> {
    let code = &text[text.find("Wsl/")?..];
    let end = code.find(|letter: char| !letter.is_ascii_alphanumeric() && !"/_".contains(letter));
    Some(&code[..end.unwrap_or(code.len())])
}

/// An error of `wsl.exe`. Some of them are about the computer, although [`Facts`] looked well.
pub fn trouble(what: &str, text: &str) -> EngineError {
    let code = code(text).unwrap_or_default();
    match code.rsplit('/').next().unwrap_or_default() {
        // A virtual machine without virtualization of its own, for one.
        "HCS_E_HYPERV_NOT_INSTALLED" => EngineError::NotReady(Check::VirtualizationOff),
        "HCS_E_SERVICE_NOT_AVAILABLE" => EngineError::NotReady(Check::Restart),
        "ERROR_NOT_SUPPORTED" if code.contains("/HCS/") => EngineError::NotReady(Check::Restart),
        "WSL_E_OS_NOT_SUPPORTED" => EngineError::NotReady(Check::SystemTooOld),
        _ => EngineError::Failed(format!("{what}: {text}")),
    }
}

/// The distribution is being compacted, by a program that has left meanwhile.
pub fn busy(text: &str) -> bool {
    code(text).is_some_and(|code| code.ends_with("/E_ILLEGAL_STATE_CHANGE"))
}

#[cfg(test)]
mod tests {
    use super::super::tests::FakeWindows;
    use super::*;

    const GOOD: Option<Version> = Some((3, 0, 5));

    fn check(windows: &FakeWindows, wsl: Option<Version>) -> Check {
        Facts::of(windows).decide(wsl)
    }

    #[test]
    fn a_ready_windows_needs_nothing() {
        assert_eq!(check(&FakeWindows::ready(), GOOD), Check::Prepare);
        assert_eq!(check(&FakeWindows::ready(), Some(OLDEST_WSL)), Check::Prepare);
        // Nothing but the package decides what a note of `wsl --install` is worth.
        assert_eq!(check(&FakeWindows { wsl_noted: true, ..FakeWindows::ready() }, GOOD), Check::Prepare);
    }

    #[test]
    fn an_old_windows_has_to_be_updated_first() {
        let windows =
            |build| FakeWindows { build, hypervisor: false, firmware: false, ..FakeWindows::ready() };
        assert_eq!(check(&windows(19040), None), Check::SystemTooOld);
        assert_eq!(check(&windows(19041), None), Check::VirtualizationOff);
    }

    #[test]
    fn wsl_is_installed_when_it_is_missing_or_old() {
        for wsl in [None, Some((2, 6, 2)), Some((1, 2, 5))] {
            assert_eq!(check(&FakeWindows::ready(), wsl), Check::Permission, "{wsl:?}");
        }
    }

    /// The hypervisor comes with the platform, so a fresh Windows runs none.
    fn fresh(services: &'static [&'static str], build: u32) -> FakeWindows {
        FakeWindows { build, services, hypervisor: false, firmware: true, ..FakeWindows::ready() }
    }

    #[test]
    fn the_platform_is_there_when_its_services_are() {
        for (build, services, missing) in [
            (26100, &["vmcompute", "HNS", "vfpext"][..], &[][..]),
            (26100, &["vmcompute", "HNS"], &[PLATFORM]),
            (26100, &["HNS", "vfpext"], &[PLATFORM]),
            (26100, &[], &[PLATFORM]),
            (22000, &["vmcompute", "HNS"], &[]),
            (19045, &["vmcompute", "HNS", "LxssManager"], &[]),
            (19045, &["vmcompute", "HNS"], &[SUBSYSTEM]),
            (19045, &[], &[PLATFORM, SUBSYSTEM]),
        ] {
            let facts = Facts::of(&FakeWindows { build, services, ..FakeWindows::ready() });
            assert_eq!(facts.missing, missing, "{build} {services:?}");
            let expected = if missing.is_empty() { Check::Prepare } else { Check::Permission };
            assert_eq!(facts.decide(GOOD), expected, "{build} {services:?}");
        }
        assert_eq!(check(&fresh(&[], 26100), None), Check::Permission);
    }

    #[test]
    fn a_restart_that_is_due_comes_before_another_question() {
        let after_us = FakeWindows { restart_noted: true, ..fresh(&[], 26100) };
        assert_eq!(check(&after_us, GOOD), Check::Restart);
        let after_wsl_install = FakeWindows { wsl_noted: true, ..fresh(&[], 26100) };
        assert_eq!(check(&after_wsl_install, GOOD), Check::Restart);
    }

    #[test]
    fn virtualization_is_off_when_nothing_runs_on_it_and_the_firmware_says_so() {
        let windows = |hypervisor, firmware| FakeWindows { hypervisor, firmware, ..fresh(&[], 26100) };
        assert_eq!(check(&windows(false, false), None), Check::VirtualizationOff);
        assert_eq!(check(&windows(false, true), None), Check::Permission);
        // Under a hypervisor Windows says "off" about the firmware, and is wrong.
        assert_eq!(check(&FakeWindows::ready(), GOOD), Check::Prepare);
        let due = FakeWindows { restart_noted: true, ..windows(false, false) };
        assert_eq!(check(&due, GOOD), Check::VirtualizationOff);
    }

    #[test]
    fn a_hypervisor_that_is_switched_off_at_boot_takes_permission() {
        let windows = FakeWindows { hypervisor: false, firmware: true, ..FakeWindows::ready() };
        assert_eq!(check(&windows, GOOD), Check::Permission);
    }

    #[test]
    fn versions_are_read_in_any_language_and_encoding() {
        let german = "WSL-Version: 2.6.3.0\r\nKernelversion: 6.6.87.2-1\r\nWindows-Version: 10.0.26100.6899";
        assert_eq!(version(german), Some((2, 6, 3)));
        assert_eq!(version("WSL 版本： 3.0.5.0\n内核版本： 6.18.1-1"), Some((3, 0, 5)));
        assert_eq!(version("The Windows Subsystem for Linux is not installed."), None);
        assert_eq!(version("Windows 10. 1.0"), None);

        let utf16: Vec<u8> = "Версия WSL: 2.6.3.0\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(words(&utf16), "Версия WSL: 2.6.3.0");
        assert_eq!(words("Версия\r\n".as_bytes()), "Версия");
        assert_eq!(words(b""), "");
    }

    #[test]
    fn errors_are_known_by_their_code() {
        let ready = |text: &str| match trouble("import", text) {
            EngineError::NotReady(check) => Some(check),
            _ => None,
        };
        let russian = "WSL2 не удается запустить.\r\nКод ошибки: Wsl/Service/RegisterDistro/CreateVm/HCS/HCS_E_HYPERV_NOT_INSTALLED\r\n";
        assert_eq!(ready(russian), Some(Check::VirtualizationOff));
        let create = |code: &str| format!("Error code: Wsl/Service/RegisterDistro/CreateVm/HCS/{code}");
        assert_eq!(ready(&create("HCS_E_SERVICE_NOT_AVAILABLE")), Some(Check::Restart));
        assert_eq!(ready(&create("ERROR_NOT_SUPPORTED")), Some(Check::Restart));
        assert_eq!(ready("Error code: Wsl/Service/ERROR_NOT_SUPPORTED"), None);
        assert_eq!(ready("Error code: Wsl/WSL_E_OS_NOT_SUPPORTED"), Some(Check::SystemTooOld));
        let other = trouble("import", "No space.\nError code: Wsl/Service/RegisterDistro/0x80070070");
        assert_eq!(other.to_string(), "import: No space.\nError code: Wsl/Service/RegisterDistro/0x80070070");

        assert!(busy("Error code: Wsl/Service/E_ILLEGAL_STATE_CHANGE."));
        assert!(!busy("Error code: Wsl/Service/WSL_E_DISTRO_NOT_FOUND"));
        assert!(!busy("no code at all"));
    }
}
