//! What Windows lacks is put in with one question to the owner: this program starts itself once more
//! as administrator, and that second one installs. `wsl --install` is no way to do it: it answers 0
//! even when a restart is due, and says so only in the owner's language.

#[cfg(any(windows, test))]
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::sleep;

use super::Windows;
#[cfg(any(windows, test))]
use super::look::{Facts, PLATFORM};
use crate::engine::{EngineError, Progress};

/// The first argument of the second start.
pub const FLAG: &str = "--install-wsl";

/// Microsoft's own package of WSL.
pub struct Package {
    pub name: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

#[cfg(not(target_arch = "aarch64"))]
pub const PACKAGE: Package = Package {
    name: "wsl.3.0.5.0.x64.msi",
    url: "https://github.com/microsoft/WSL/releases/download/3.0.5/wsl.3.0.5.0.x64.msi",
    size: 367_788_032,
    sha256: "2313efc5873e3f8552f42e77f950fabd913c0289078fa89d2100f3421a525eaa",
};
#[cfg(target_arch = "aarch64")]
pub const PACKAGE: Package = Package {
    name: "wsl.3.0.5.0.arm64.msi",
    url: "https://github.com/microsoft/WSL/releases/download/3.0.5/wsl.3.0.5.0.arm64.msi",
    size: 341_422_080,
    sha256: "0596d4e3f4df1d7c78eed39ac83576863a9fd663c90fac35f76ba7d2c8d79157",
};

// ---- the download ----

/// Downloads in a row that brought nothing.
const TRIES: u32 = 5;

impl Package {
    /// Puts the whole package into the folder. What an earlier start of the program left is used.
    pub async fn fetch(
        &self,
        windows: &dyn Windows,
        folder: &Path,
        progress: Progress<'_>,
    ) -> Result<PathBuf, EngineError> {
        let (file, part) = (folder.join(self.name), folder.join(format!("{}.part", self.name)));
        if file.exists() {
            return Ok(file);
        }
        fs::create_dir_all(folder)?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(|error| EngineError::Failed(error.to_string()))?;
        let mut tries = 0;
        while let Err(error) = self.go_on(&client, &part, &mut tries, progress).await {
            tries += 1;
            tracing::warn!(%error, tries, "the download of WSL stopped");
            if tries == TRIES {
                return Err(EngineError::Download(error));
            }
            sleep(Duration::from_secs(2_u64.pow(tries))).await;
        }
        let sum = windows.sha256(&part)?;
        if sum != self.sha256 {
            fs::remove_file(&part)?;
            return Err(EngineError::Download(format!(
                "{} is not what Microsoft released: {sum}",
                self.name
            )));
        }
        fs::rename(&part, &file)?;
        Ok(file)
    }

    /// Goes on from where the file ends.
    async fn go_on(
        &self,
        client: &reqwest::Client,
        part: &Path,
        tries: &mut u32,
        progress: Progress<'_>,
    ) -> Result<(), String> {
        let text = |error: &dyn std::error::Error| error.source().unwrap_or(error).to_string();
        let mut have = fs::metadata(part).map_or(0, |part| part.len());
        if have == self.size {
            return Ok(());
        }
        let mut request = client.get(self.url);
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }
        let mut answer = request.send().await.map_err(|error| text(&error))?;
        let status = answer.status().as_u16();
        // A server that does not go on sends the whole file.
        if status == 200 {
            have = 0;
        }
        if !answer.status().is_success() {
            // There is more in it than there should be.
            if status == 416 {
                let _ = fs::remove_file(part);
            }
            return Err(format!("the server answered {status}"));
        }
        let mut file = fs::OpenOptions::new();
        let file = if have > 0 { file.append(true) } else { file.write(true).create(true).truncate(true) };
        let mut file = file.open(part).map_err(|error| error.to_string())?;
        while let Some(piece) = answer.chunk().await.map_err(|error| text(&error))? {
            file.write_all(&piece).map_err(|error| error.to_string())?;
            have += piece.len() as u64;
            *tries = 0;
            progress(have, self.size);
        }
        if have == self.size { Ok(()) } else { Err(format!("{have} bytes of {}", self.size)) }
    }
}

// ---- the second start ----

/// The administrator's answers beside those of Windows: 0, and 3010 for a restart.
pub const RESTART: u32 = 3010;
/// The owner answered No to Windows' question.
pub const CANCELLED: i32 = 1223;
pub const NO_FOLDER: u32 = 0x2000_0001;
pub const WRONG_FILE: u32 = 0x2000_0002;
pub const NOT_MICROSOFTS: u32 = 0x2000_0003;
/// In front of the last two bytes of what a program of Windows ended with.
const MSIEXEC: u32 = 0x2001_0000;
const DISM: u32 = 0x2002_0000;
const BCDEDIT: u32 = 0x2003_0000;

pub fn explain(code: u32) -> String {
    let end = code & 0xffff;
    match (code, code & 0xffff_0000) {
        (NO_FOLDER, _) => "no folder for the package of WSL".into(),
        (WRONG_FILE, _) => "the package of WSL was changed".into(),
        (NOT_MICROSOFTS, _) => "the package of WSL is not signed by Microsoft".into(),
        (_, MSIEXEC) => format!("the installation of WSL ended with {end}"),
        (_, DISM) => format!("Windows did not switch on a part of itself: 0x{end:04x}"),
        (_, BCDEDIT) => format!("Windows did not switch on its hypervisor: {end}"),
        _ => format!("the administrator's part ended with {code:#x}"),
    }
}

/// A program of Windows and what it is told.
#[cfg(any(windows, test))]
pub struct Step {
    pub program: &'static str,
    pub args: Vec<OsString>,
    ours: u32,
}

/// What the administrator has to do on this computer.
#[cfg(any(windows, test))]
pub fn steps(facts: &Facts, msi: Option<&Path>) -> Vec<Step> {
    let mut steps = Vec::new();
    if let Some(msi) = msi {
        let mut args: Vec<OsString> = vec!["/i".into(), msi.into()];
        args.extend(["/qn", "/norestart", "REBOOT=ReallySuppress"].map(Into::into));
        steps.push(Step { program: "msiexec.exe", args, ours: MSIEXEC });
    }
    for part in &facts.missing {
        let part = format!("/featurename:{part}");
        let args = ["/online", "/quiet", "/norestart", "/enable-feature", "/all", &part];
        steps.push(Step { program: "dism.exe", args: args.map(Into::into).into(), ours: DISM });
    }
    if !facts.missing.contains(&PLATFORM) && !facts.hypervisor {
        let args = ["/set", "hypervisorlaunchtype", "auto"].map(Into::into).into();
        steps.push(Step { program: "bcdedit.exe", args, ours: BCDEDIT });
    }
    steps
}

/// Does all of them, or stops at the first that fails. The answer is the second start's exit code.
#[cfg(any(windows, test))]
pub fn take(steps: &[Step], mut run: impl FnMut(&Step) -> std::io::Result<u32>) -> u32 {
    let mut answer = 0;
    for step in steps {
        match run(step) {
            // The hypervisor starts together with Windows and never later.
            Ok(0) if step.ours != BCDEDIT => {}
            Ok(0 | 1641 | RESTART) => answer = RESTART,
            Ok(code) => return step.ours | (code & 0xffff),
            Err(_) => return step.ours | 0xffff,
        }
    }
    answer
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::super::look::{PLATFORM, SUBSYSTEM};
    use super::super::tests::FakeWindows;
    use super::*;

    fn facts(missing: &[&'static str], hypervisor: bool) -> Facts {
        Facts { missing: missing.into(), hypervisor, ..Facts::of(&FakeWindows::ready()) }
    }

    fn lines(steps: &[Step]) -> Vec<String> {
        let line = |step: &Step| {
            let args: Vec<_> = step.args.iter().map(|arg| arg.to_string_lossy()).collect();
            format!("{} {}", step.program, args.join(" "))
        };
        steps.iter().map(line).collect()
    }

    #[test]
    fn only_what_is_missing_is_installed() {
        let msi = Path::new("C:/Program Files/SellerClaw setup/wsl.msi");
        let install =
            "msiexec.exe /i C:/Program Files/SellerClaw setup/wsl.msi /qn /norestart REBOOT=ReallySuppress";
        let feature =
            |name| format!("dism.exe /online /quiet /norestart /enable-feature /all /featurename:{name}");
        assert_eq!(
            lines(&steps(&facts(&[PLATFORM, SUBSYSTEM], false), Some(msi))),
            [install.into(), feature(PLATFORM), feature(SUBSYSTEM)]
        );
        assert_eq!(lines(&steps(&facts(&[], true), Some(msi))), [install]);
        assert_eq!(lines(&steps(&facts(&[PLATFORM], false), None)), [feature(PLATFORM)]);
        assert_eq!(lines(&steps(&facts(&[], false), None)), ["bcdedit.exe /set hypervisorlaunchtype auto"]);
    }

    #[test]
    fn the_answer_is_a_restart_when_one_step_wants_it_and_the_first_failure_ends_it() {
        let all = steps(&facts(&[PLATFORM, SUBSYSTEM], false), Some(Path::new("wsl.msi")));
        let answer = |codes: &[u32]| {
            let mut codes = codes.iter();
            let answer = take(&all, |_| Ok(*codes.next().unwrap()));
            assert!(codes.next().is_none(), "a step was not taken");
            answer
        };
        assert_eq!(answer(&[0, 0, 0]), 0);
        assert_eq!(answer(&[0, 3010, 0]), RESTART);
        assert_eq!(answer(&[1641, 0, 0]), RESTART);
        let busy = answer(&[1618]);
        assert_eq!(explain(busy), "the installation of WSL ended with 1618");
        assert_eq!(explain(answer(&[0, 0x800f_0922])), "Windows did not switch on a part of itself: 0x0922");
        let gone = take(&all, |_| Err(io::ErrorKind::NotFound.into()));
        assert_eq!(explain(gone), "the installation of WSL ended with 65535");

        let boot = steps(&facts(&[], false), None);
        assert_eq!(take(&boot, |_| Ok(0)), RESTART);
        assert_eq!(explain(take(&boot, |_| Ok(5))), "Windows did not switch on its hypervisor: 5");
    }

    /// A server that hangs up after `piece` bytes of every answer. Says what it was asked for.
    async fn serve(body: &'static [u8], piece: usize, ranges: bool) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/wsl.msi", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let said = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = vec![0; 4096];
                let read = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..read]).to_lowercase();
                let range = request.lines().find_map(|line| line.strip_prefix("range: bytes="));
                said.lock().unwrap().push(range.unwrap_or("all").to_owned());
                let from =
                    range.filter(|_| ranges).map_or(0, |range| range.trim_end_matches('-').parse().unwrap());
                let left = &body[from..];
                let status = if from > 0 { "206 Partial Content" } else { "200 OK" };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    left.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&left[..piece.min(left.len())]).await.unwrap();
            }
        });
        (url, asked)
    }

    const BODY: &[u8] = b"0123456789";

    async fn follow(url: String, folder: &Path, progress: Progress<'_>) -> Result<PathBuf, EngineError> {
        let package = Package { name: "wsl.msi", url: url.leak(), size: 10, sha256: "sum of 0123456789" };
        package.fetch(&FakeWindows::ready(), folder, progress).await
    }

    async fn fetch(url: String, folder: &Path) -> Result<PathBuf, EngineError> {
        follow(url, folder, &|_, _| {}).await
    }

    #[tokio::test(start_paused = true)]
    async fn a_broken_download_goes_on_from_where_it_stopped() {
        let folder = tempfile::tempdir().unwrap();
        let (url, asked) = serve(BODY, 4, true).await;
        let seen = Mutex::new(Vec::new());
        let note: Progress<'_> = &|done, total| seen.lock().unwrap().push((done, total));
        let file = follow(url.clone(), folder.path(), note).await.unwrap();
        assert_eq!(fs::read(&file).unwrap(), BODY);
        assert_eq!(*asked.lock().unwrap(), ["all", "4-", "8-"]);
        assert_eq!(*seen.lock().unwrap(), [(4, 10), (8, 10), (10, 10)], "the end of it is told");
        // Downloaded is downloaded.
        let quiet: Progress<'_> = &|_, _| panic!("nothing is downloaded");
        assert_eq!(follow(url, folder.path(), quiet).await.unwrap(), file);
        assert_eq!(asked.lock().unwrap().len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_cannot_go_on_starts_again() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("wsl.msi.part"), "0123").unwrap();
        let (url, asked) = serve(BODY, 10, false).await;
        assert_eq!(fs::read(fetch(url, folder.path()).await.unwrap()).unwrap(), BODY);
        assert_eq!(*asked.lock().unwrap(), ["4-"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_download_that_brings_nothing_or_something_else_is_given_up() {
        let folder = tempfile::tempdir().unwrap();
        let (url, asked) = serve(BODY, 0, true).await;
        assert!(matches!(fetch(url, folder.path()).await, Err(EngineError::Download(_))));
        // The clock of this test runs ahead of the network: a try may be over before the server hears it.
        assert!((1..=TRIES as usize).contains(&asked.lock().unwrap().len()));

        let (url, _) = serve(b"9876543210", 10, true).await;
        assert!(matches!(fetch(url, folder.path()).await, Err(EngineError::Download(_))));
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0, "a wrong file does not stay");
    }
}
