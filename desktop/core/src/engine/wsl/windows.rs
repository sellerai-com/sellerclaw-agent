//! Windows itself: its registry, its services, its question for an administrator, and what that
//! administrator does.

use std::ffi::{OsStr, OsString, c_void};
use std::fs;
use std::io::{self, Read};
use std::mem::size_of_val;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Cryptography::{
    CERT_NAME_ATTR_TYPE, CertGetNameStringW, szOID_ORGANIZATION_NAME,
};
use windows_sys::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CHOICE_FILE,
    WTD_DISABLE_MD2_MD4, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData,
    WinVerifyTrust,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_VOLATILE, REG_SZ,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegEnumKeyExW,
    RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS,
};
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, IMAGE_FILE_MACHINE_ARM64};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, GetCurrentProcess, GetExitCodeProcess, INFINITE, IsProcessorFeaturePresent,
    IsWow64Process2, PF_VIRT_FIRMWARE_ENABLED, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramFiles, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    SHGetKnownFolderPath, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

use super::look::Facts;
use super::permit::{self, NO_FOLDER, NOT_MICROSOFTS, PACKAGE, RESTART, WRONG_FILE};
use super::{Distro, Windows};

const LXSS: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";
const VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
/// Lives until Windows starts anew, and everybody on this computer sees it.
const NOTE: &str = r"SOFTWARE\SellerClawRestart";

pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn done(code: u32) -> io::Result<()> {
    if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code.cast_signed())) }
}

// ---- the registry ----

/// One of the two parts of the registry this program looks into.
#[derive(Clone, Copy)]
pub enum Hive {
    Computer,
    User,
}

impl Hive {
    fn key(self) -> HKEY {
        match self {
            Self::Computer => HKEY_LOCAL_MACHINE,
            Self::User => HKEY_CURRENT_USER,
        }
    }

    pub fn text(self, key: &str, name: &str) -> Option<OsString> {
        let (key, name) = (wide(key), wide(name));
        let read = |data: &mut [u16]| {
            let mut size = u32::try_from(size_of_val(data)).ok()?;
            let into = if data.is_empty() { null_mut() } else { data.as_mut_ptr().cast() };
            // SAFETY: the texts end with a zero, `size` is the size of `data` in bytes.
            let code = unsafe {
                RegGetValueW(
                    self.key(),
                    key.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_SZ,
                    null_mut(),
                    into,
                    &raw mut size,
                )
            };
            (code == 0).then_some(size as usize / 2)
        };
        let mut data = vec![0; read(&mut [])?];
        read(&mut data)?;
        let end = data.iter().position(|unit| *unit == 0).unwrap_or(data.len());
        Some(OsString::from_wide(&data[..end]))
    }

    fn number(self, key: &str, name: &str) -> Option<u32> {
        let (key, name) = (wide(key), wide(name));
        let (mut number, mut size) = (0_u32, 4_u32);
        // SAFETY: the texts end with a zero, `number` has the four bytes that are asked for.
        let code = unsafe {
            let into = (&raw mut number).cast();
            RegGetValueW(
                self.key(),
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                null_mut(),
                into,
                &raw mut size,
            )
        };
        (code == 0).then_some(number)
    }

    pub fn set_text(self, key: &str, name: &str, value: &OsStr) -> io::Result<()> {
        let (key, name, value) = (wide(key), wide(name), wide(value));
        let size = u32::try_from(size_of_val(&value[..])).map_err(io::Error::other)?;
        // SAFETY: the texts end with a zero, `size` is the size of `value` in bytes.
        done(unsafe {
            RegSetKeyValueW(self.key(), key.as_ptr(), name.as_ptr(), REG_SZ, value.as_ptr().cast(), size)
        })
    }

    fn set_number(self, key: &str, name: &str, value: u32) -> io::Result<()> {
        let (key, name) = (wide(key), wide(name));
        // SAFETY: the texts end with a zero, the value has four bytes.
        done(unsafe {
            let value = (&raw const value).cast();
            RegSetKeyValueW(self.key(), key.as_ptr(), name.as_ptr(), REG_DWORD, value, 4)
        })
    }

    /// Fine as well when it is not there.
    pub fn forget(self, key: &str, name: &str) -> io::Result<()> {
        let (key, name) = (wide(key), wide(name));
        // SAFETY: the texts end with a zero.
        match done(unsafe { RegDeleteKeyValueW(self.key(), key.as_ptr(), name.as_ptr()) }) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn open(self, key: &str) -> io::Result<Key> {
        let (key, mut open) = (wide(key), null_mut());
        // SAFETY: the text ends with a zero.
        done(unsafe { RegOpenKeyExW(self.key(), key.as_ptr(), 0, KEY_READ, &raw mut open) })?;
        Ok(Key(open))
    }

    /// Makes a key that the next start of Windows does not find any more.
    fn note(self, key: &str) -> io::Result<()> {
        let (key, mut open) = (wide(key), null_mut());
        // SAFETY: the text ends with a zero; the handle is closed by `Key`.
        done(unsafe {
            let access = KEY_READ | KEY_WRITE;
            let (root, volatile) = (self.key(), REG_OPTION_VOLATILE);
            RegCreateKeyExW(
                root,
                key.as_ptr(),
                0,
                null(),
                volatile,
                access,
                null(),
                &raw mut open,
                null_mut(),
            )
        })?;
        drop(Key(open));
        Ok(())
    }
}

struct Key(HKEY);

impl Key {
    fn names(&self) -> Vec<String> {
        let mut names = Vec::new();
        loop {
            // The longest name a key can have.
            let mut name = [0_u16; 256];
            let mut size = 256;
            let index = u32::try_from(names.len()).unwrap_or(u32::MAX);
            // SAFETY: `size` is the size of `name` in letters.
            let code = unsafe {
                let into = name.as_mut_ptr();
                RegEnumKeyExW(self.0, index, into, &raw mut size, null(), null_mut(), null_mut(), null_mut())
            };
            if code != 0 {
                return names;
            }
            names.push(String::from_utf16_lossy(&name[..size as usize]));
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by us and closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

// ---- programs ----

pub fn system_dir() -> PathBuf {
    let mut path = [0_u16; 260];
    // SAFETY: the size is the size of `path` in letters.
    let length = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), 260) } as usize;
    // The fallback is where it is on every computer; the environment could be anybody's word.
    if length == 0 || length > path.len() {
        r"C:\Windows\System32".into()
    } else {
        OsString::from_wide(&path[..length]).into()
    }
}

/// Opens a program, a page or a part of Windows, as a double click would. With `wait`, its exit code.
fn execute(verb: &str, file: &OsStr, args: &str, show: i32, wait: bool) -> io::Result<u32> {
    let (verb, file, args) = (wide(verb), wide(file), wide(args));
    // A thread of its own, because the call sets up COM in the thread it is made from.
    let work = move || {
        let mut info = SHELLEXECUTEINFOW {
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | if wait { SEE_MASK_NOCLOSEPROCESS } else { 0 },
            lpVerb: verb.as_ptr(),
            lpFile: file.as_ptr(),
            lpParameters: args.as_ptr(),
            nShow: show,
            ..Default::default()
        };
        info.cbSize = u32::try_from(size_of_val(&info)).map_err(io::Error::other)?;
        let mut code = 0;
        // SAFETY: the texts end with a zero and outlive the call; the process is closed once.
        unsafe {
            CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).cast_unsigned());
            let opened =
                if ShellExecuteExW(&raw mut info) == 0 { Err(io::Error::last_os_error()) } else { Ok(()) };
            CoUninitialize();
            opened?;
            if wait {
                if info.hProcess.is_null() {
                    return Err(io::Error::other("Windows does not say how it ended"));
                }
                WaitForSingleObject(info.hProcess, INFINITE);
                GetExitCodeProcess(info.hProcess, &raw mut code);
                CloseHandle(info.hProcess);
            }
        }
        Ok(code)
    };
    std::thread::spawn(work).join().map_err(|_| io::Error::other("a thread broke"))?
}

pub fn open(what: &str) -> io::Result<()> {
    execute("open", what.as_ref(), "", SW_SHOWNORMAL, false).map(|_| ())
}

/// Windows asks the owner for it. Error 1223 is a No.
pub fn elevate(program: &Path, args: &str) -> io::Result<u32> {
    execute("runas", program.as_os_str(), args, SW_HIDE, true)
}

// ---- looking ----

pub fn build() -> u32 {
    let build = Hive::Computer.text(VERSION, "CurrentBuildNumber");
    build.and_then(|build| build.to_str()?.parse().ok()).unwrap_or(0)
}

/// `24H2`
pub fn release() -> Option<OsString> {
    Hive::Computer.text(VERSION, "DisplayVersion")
}

/// Windows on ARM runs the program for other processors as well, and tells it nothing.
pub fn on_arm() -> bool {
    let (mut own, mut native) = (0, 0);
    // SAFETY: two numbers to write into.
    let known = unsafe { IsWow64Process2(GetCurrentProcess(), &raw mut own, &raw mut native) };
    known != 0 && native == IMAGE_FILE_MACHINE_ARM64
}

pub struct ThisWindows;

impl Windows for ThisWindows {
    fn emulated(&self) -> bool {
        cfg!(not(target_arch = "aarch64")) && on_arm()
    }

    fn build(&self) -> u32 {
        build()
    }

    fn service(&self, name: &str) -> bool {
        let name = wide(name);
        // SAFETY: the text ends with a zero; both handles are closed once.
        unsafe {
            let all = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
            if all.is_null() {
                return false;
            }
            let service = OpenServiceW(all, name.as_ptr(), SERVICE_QUERY_STATUS);
            let there = !service.is_null();
            if there {
                CloseServiceHandle(service);
            }
            CloseServiceHandle(all);
            there
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn hypervisor(&self) -> bool {
        // The processor's own word for it, which `Win32_ComputerSystem.HypervisorPresent` repeats.
        std::arch::x86_64::__cpuid(1).ecx >> 31 == 1
    }

    /// Other processors have no such word, nor a switch in the firmware: the import will tell.
    #[cfg(not(target_arch = "x86_64"))]
    fn hypervisor(&self) -> bool {
        true
    }

    fn firmware(&self) -> bool {
        // SAFETY: a number in, a number out.
        unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) != 0 }
    }

    fn restart_noted(&self) -> bool {
        Hive::Computer.open(NOTE).is_ok()
    }

    fn wsl_noted(&self) -> bool {
        Hive::User.open(&format!(r"{LXSS}\InstallStatus")).is_ok()
    }

    fn package(&self) -> Option<String> {
        Hive::Computer.text(&format!(r"{LXSS}\MSI"), "Version")?.into_string().ok()
    }

    fn distros(&self) -> Vec<Distro> {
        const INSTALLED: u32 = 1;
        let Ok(all) = Hive::User.open(LXSS) else { return Vec::new() };
        let distro = |id: String| {
            let key = format!(r"{LXSS}\{id}");
            let name = Hive::User.text(&key, "DistributionName")?.into_string().ok()?;
            let folder = Hive::User.text(&key, "BasePath")?.into();
            Some(Distro { name, folder, whole: Hive::User.number(&key, "State") == Some(INSTALLED) })
        };
        all.names().into_iter().filter_map(distro).collect()
    }

    fn no_welcome(&self) -> io::Result<()> {
        Hive::User.set_number(LXSS, "OOBEComplete", 1)
    }

    fn wsl(&self) -> PathBuf {
        // The one in the folder of Windows only starts this one, and is not on every computer.
        let folder = Hive::Computer.text(&format!(r"{LXSS}\MSI"), "InstallLocation");
        let own = folder.map(|folder| PathBuf::from(folder).join("wsl.exe"));
        own.filter(|own| own.exists()).unwrap_or_else(|| system_dir().join("wsl.exe"))
    }

    fn sha256(&self, file: &Path) -> io::Result<String> {
        sha256(file)
    }

    fn elevate(&self, args: &str) -> io::Result<u32> {
        elevate(&std::env::current_exe()?, args)
    }
}

fn sha256(file: &Path) -> io::Result<String> {
    let mut file = fs::File::open(file)?;
    let mut sum = Sha256::new();
    let mut piece = vec![0; 1 << 20];
    loop {
        match file.read(&mut piece)? {
            0 => return Ok(sum.finalize().iter().map(|byte| format!("{byte:02x}")).collect()),
            read => sum.update(&piece[..read]),
        }
    }
}

// ---- as administrator ----

/// Installs what WSL lacks. What the ordinary program downloaded is copied to where only an
/// administrator writes and looked at there: nobody can change it between the look and the use.
pub fn install(msi: Option<&Path>) -> u32 {
    let folder = msi.map(|_| Folder::new());
    let msi = match (msi, &folder) {
        (Some(msi), Some(Ok(folder))) => match folder.take(msi) {
            Ok(msi) => Some(msi),
            Err(code) => return code,
        },
        (Some(_), _) => return NO_FOLDER,
        (None, _) => None,
    };
    let steps = permit::steps(&Facts::of(&ThisWindows), msi.as_deref());
    let answer = permit::take(&steps, |step| {
        let mut command = Command::new(system_dir().join(step.program));
        let status = command.args(&step.args).creation_flags(CREATE_NO_WINDOW).status()?;
        Ok(status.code().unwrap_or(-1).cast_unsigned())
    });
    if answer == RESTART {
        // Without the note the program would ask once more instead of waiting for the restart.
        let _ = Hive::Computer.note(NOTE);
    }
    answer
}

/// A folder of ours beside the programs of this computer. It goes when the work is done.
struct Folder(PathBuf);

impl Folder {
    fn new() -> io::Result<Self> {
        let folder = program_files()?.join("SellerClaw setup");
        if folder.exists() {
            fs::remove_dir_all(&folder)?;
        }
        fs::create_dir(&folder)?;
        Ok(Self(folder))
    }

    fn take(&self, msi: &Path) -> Result<PathBuf, u32> {
        let own = self.0.join(PACKAGE.name);
        fs::copy(msi, &own).map_err(|_| NO_FOLDER)?;
        if !sha256(&own).is_ok_and(|sum| sum == PACKAGE.sha256) {
            return Err(WRONG_FILE);
        }
        if signer(&own).as_deref() != Some("Microsoft Corporation") {
            return Err(NOT_MICROSOFTS);
        }
        Ok(own)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn program_files() -> io::Result<PathBuf> {
    let mut path = null_mut();
    // SAFETY: the text belongs to us after the call, ends with a zero, and is freed once.
    unsafe {
        let code = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, null_mut(), &raw mut path);
        let found = if code == 0 {
            let length = (0..).take_while(|&letter| *path.add(letter) != 0).count();
            Ok(OsString::from_wide(std::slice::from_raw_parts(path, length)).into())
        } else {
            Err(io::Error::from_raw_os_error(code))
        };
        CoTaskMemFree(path.cast());
        found
    }
}

/// The company whose signature on the file Windows trusts.
fn signer(file: &Path) -> Option<String> {
    let path = wide(file);
    let mut about = WINTRUST_FILE_INFO { pcwszFilePath: path.as_ptr(), ..Default::default() };
    about.cbStruct = u32::try_from(size_of_val(&about)).ok()?;
    let mut data = WINTRUST_DATA {
        dwUIChoice: WTD_UI_NONE,
        // The computer may be behind a proxy that lets no such question through.
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &raw mut about },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_DISABLE_MD2_MD4,
        ..Default::default()
    };
    data.cbStruct = u32::try_from(size_of_val(&data)).ok()?;
    let mut how = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: both structures outlive the calls; what the state points to is read before it is closed.
    unsafe {
        let with: *mut c_void = (&raw mut data).cast();
        let trusted = WinVerifyTrust(INVALID_HANDLE_VALUE, &raw mut how, with) == 0;
        let name = if trusted { organization(&data) } else { None };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(INVALID_HANDLE_VALUE, &raw mut how, (&raw mut data).cast());
        name
    }
}

/// # Safety
/// `data` comes from a successful `WinVerifyTrust` and its state is still open.
unsafe fn organization(data: &WINTRUST_DATA) -> Option<String> {
    // SAFETY: every pointer is checked before it is followed; the name fits or is cut.
    unsafe {
        let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
        if provider.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
        if signer.is_null() {
            return None;
        }
        let certificate = WTHelperGetProvCertFromChain(signer, 0);
        if certificate.is_null() {
            return None;
        }
        let mut name = [0_u16; 256];
        let of = szOID_ORGANIZATION_NAME.cast();
        let length =
            CertGetNameStringW((*certificate).pCert, CERT_NAME_ATTR_TYPE, 0, of, name.as_mut_ptr(), 256);
        // The zero at its end is counted.
        String::from_utf16(&name[..(length as usize).checked_sub(1)?]).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = r"Software\SellerClawTest";

    #[test]
    fn the_registry_keeps_and_forgets() {
        let value = OsStr::new(r#""C:\Users\Анна\SellerClaw.exe" --background"#);
        Hive::User.set_text(KEY, "value", value).unwrap();
        assert_eq!(Hive::User.text(KEY, "value").as_deref(), Some(value));
        assert_eq!(Hive::User.number(KEY, "value"), None);
        Hive::User.forget(KEY, "value").unwrap();
        Hive::User.forget(KEY, "value").unwrap();
        assert_eq!(Hive::User.text(KEY, "value"), None);
        Hive::User.set_number(KEY, "number", 1).unwrap();
        assert_eq!(Hive::User.number(KEY, "number"), Some(1));

        let note = format!(r"{KEY}\note");
        assert!(Hive::User.open(&note).is_err());
        Hive::User.note(&note).unwrap();
        assert!(Hive::User.open(&note).is_ok());
        assert_eq!(Hive::User.open(KEY).unwrap().names(), ["note"]);
        // SAFETY: the texts end with a zero.
        unsafe {
            use windows_sys::Win32::System::Registry::RegDeleteKeyW;
            RegDeleteKeyW(HKEY_CURRENT_USER, wide(&note).as_ptr());
            RegDeleteKeyW(HKEY_CURRENT_USER, wide(KEY).as_ptr());
        }
    }

    #[test]
    fn windows_tells_about_itself() {
        let windows = ThisWindows;
        assert!(windows.build() >= 19041, "{}", windows.build());
        // Tests are built for the computer they run on.
        assert!(!windows.emulated());
        assert!(windows.service("EventLog"));
        assert!(!windows.service("SellerClawNoSuchService"));
        assert!(system_dir().join("msiexec.exe").exists());
        assert!(system_dir().join("dism.exe").exists());
        assert!(system_dir().join("bcdedit.exe").exists());
        assert!(program_files().unwrap().is_dir());
    }

    #[test]
    fn what_a_program_ends_with_comes_back() {
        // As `elevate` does, without the question.
        let command = system_dir().join("cmd.exe");
        assert_eq!(execute("open", command.as_os_str(), "/c exit 3010", SW_HIDE, true).unwrap(), 3010);
        assert!(execute("open", "no such program".as_ref(), "", SW_HIDE, true).is_err());
    }

    #[test]
    fn a_signature_is_read_and_a_missing_one_noticed() {
        // Signed in the file itself, while most of Windows is signed in a catalog.
        let edge = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
        assert_eq!(signer(Path::new(edge)).as_deref(), Some("Microsoft Corporation"));
        assert_eq!(signer(&std::env::current_exe().unwrap()), None);
    }

    #[test]
    fn a_sum_is_a_sum() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), "abc").unwrap();
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256(file.path()).unwrap(), sum);
    }

    /// Downloads 370 MB: `SCDESK_MSI` names the package.
    #[test]
    #[ignore = "needs the package of WSL, and an administrator"]
    fn microsofts_package_passes_and_a_changed_one_does_not() {
        let msi = PathBuf::from(std::env::var_os("SCDESK_MSI").unwrap());
        let folder = Folder::new().unwrap();
        assert_eq!(folder.take(&msi), Ok(folder.0.join(PACKAGE.name)));
        let changed = tempfile::NamedTempFile::new().unwrap();
        fs::write(changed.path(), "not a package").unwrap();
        assert_eq!(folder.take(changed.path()), Err(WRONG_FILE));
    }
}
