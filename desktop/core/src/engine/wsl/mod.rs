//! Docker in a WSL distribution of our own. The owner's other distributions and Docker Desktop are
//! never touched. WSL ends a distribution fifteen seconds after its last program on Windows has gone,
//! whatever works inside, so one `wsl.exe` with the script `sellerclaw-engine` is held for as long as
//! the agent works. When this program dies, the script hears it and stops Docker properly.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf, split};
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use super::docker::answers;
use super::{Check, Engine, EngineError, EngineKind, Progress};
use crate::config::{Config, NAME};
use crate::host::{Cmd, Host, Output, Stream};

mod look;
#[cfg(not(windows))]
mod not_windows;
mod permit;
#[cfg(windows)]
pub(crate) mod windows;

use look::{Facts, OLDEST_WSL, Version};
use permit::{FLAG, PACKAGE, RESTART};

/// The engine that `engine/wsl/build.sh` puts into the archive of this program.
const VERSION: &str = include_str!("../../../../engine/wsl/VERSION").trim_ascii();
const ENGINE: &str = "/opt/sellerclaw-engine";
const LOG: &str = "/var/log/sellerclaw-engine.log";
/// Where our Docker listens, see `daemon.json`. Docker Desktop puts its own socket in the usual place
/// of the distribution that WSL takes by default, and that may be ours.
const SOCKET: &str = "unix:///run/sellerclaw/docker.sock";
const DISK: &str = "ext4.vhdx";

/// The computer has just started, its disk is busy, and WSL starts its virtual machine first.
const READY: Duration = Duration::from_secs(180);
/// The agent's container is stopped by then.
const STOP: Duration = Duration::from_secs(40);
/// Unpacking the archive on a slow disk.
const UNPACK: Duration = Duration::from_secs(15 * 60);
/// `wsl.exe` itself waits up to a minute when Windows is updating it.
const ANSWER: Duration = Duration::from_secs(90);
const COMPACT: Duration = Duration::from_secs(30 * 60);
/// How often the distribution is ended before the owner hears that it still runs, and how long after
/// each time a late start would show.
const ENDS: u32 = 5;
const SETTLED: Duration = Duration::from_secs(1);
/// One update of the agent leaves about three gigabytes, and the next one fills them again. Less than
/// a few of them is not worth keeping the disk busy, and a start or a removal waiting for it.
const WASTE: u64 = 8_000_000_000;
/// `wsl --manage … --compact` came with it.
const COMPACTS: Version = (3, 0, 0);
const CLOCK_EVERY: Duration = Duration::from_secs(15);
const CLOCK_OFF: Duration = Duration::from_secs(5);

/// A distribution in the registry of this user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Distro {
    pub name: String,
    pub folder: PathBuf,
    /// Not in the middle of an import or a removal.
    pub whole: bool,
}

/// What only Windows itself tells or does. Behind a trait, so that what is made of it is tested on
/// any system.
pub(crate) trait Windows: Send + Sync {
    /// Windows on an ARM processor runs this program, which was made for the others.
    fn emulated(&self) -> bool;
    fn build(&self) -> u32;
    fn service(&self, name: &str) -> bool;
    fn hypervisor(&self) -> bool;
    /// Virtualization is on in the firmware, as far as Windows can tell.
    fn firmware(&self) -> bool;
    /// The administrator's part left a note that a restart is due. A restart takes it away.
    fn restart_noted(&self) -> bool;
    /// `wsl --install` did.
    fn wsl_noted(&self) -> bool;
    /// The version of WSL's package.
    fn package(&self) -> Option<String>;
    fn distros(&self) -> Vec<Distro>;
    /// WSL greets the owner of a first distribution with a large window about Linux. Nobody asked for
    /// Linux here, so WSL is told that it has greeted.
    fn no_welcome(&self) -> io::Result<()>;
    fn wsl(&self) -> PathBuf;
    fn sha256(&self, file: &Path) -> io::Result<String>;
    /// Starts this program once more as administrator and waits for its exit code.
    fn elevate(&self, args: &str) -> io::Result<u32>;
}

/// The administrator's part of [`Engine::permit`]. `Some` when this start of the program was that:
/// do nothing else and exit with it.
pub fn elevated_main() -> Option<i32> {
    #[cfg(windows)]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next()? == FLAG {
            return Some(windows::install(args.next().map(PathBuf::from).as_deref()).cast_signed());
        }
    }
    None
}

/// The held `wsl.exe`.
struct Keeper {
    input: WriteHalf<Stream>,
    /// Ends when the script does.
    output: JoinHandle<()>,
    clock: JoinHandle<()>,
}

impl Keeper {
    fn alive(&self) -> bool {
        !self.output.is_finished()
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.output.abort();
        self.clock.abort();
    }
}

/// What the registry says about the distribution with our name.
#[derive(Debug, PartialEq, Eq)]
enum Here {
    Nothing,
    Ours,
    /// Ours, but nothing is in it: an import that was broken off, or a disk that somebody deleted.
    Empty,
    SomebodyElses(PathBuf),
}

/// How a distribution of ours is spoken to.
#[derive(Clone)]
struct Wire {
    host: Arc<dyn Host>,
    windows: Arc<dyn Windows>,
    distro: String,
}

#[derive(Clone)]
pub struct Wsl {
    wire: Wire,
    /// Where the disk of the distribution is.
    folder: PathBuf,
    /// The version of the engine in it, written down when it was put there.
    stamp: PathBuf,
    /// The size of the disk after it was compacted: smaller it does not get.
    compacted: PathBuf,
    downloads: PathBuf,
    archive: Option<PathBuf>,
    /// Held while the engine starts, stops or is worked on.
    keeper: Arc<Mutex<Option<Keeper>>>,
    /// It was stopped on purpose and not started since. The lock above may still be taken then: the
    /// disk is being compacted.
    stopped: Arc<AtomicBool>,
    /// Breaks off a start that nobody but a request to Docker asked for.
    leaving: Arc<Notify>,
}

impl Wsl {
    pub fn new(config: &Config, host: Arc<dyn Host>) -> Self {
        #[cfg(windows)]
        let windows = windows::ThisWindows;
        #[cfg(not(windows))]
        let windows = not_windows::NotWindows;
        Self::on(Arc::new(windows), config, host)
    }

    fn on(windows: Arc<dyn Windows>, config: &Config, host: Arc<dyn Host>) -> Self {
        // A second copy of the program has a distribution of its own.
        let distro = if config.container == NAME { "SellerClaw" } else { &config.container };
        let archive = format!("sellerclaw-engine-{}.tar.gz", std::env::consts::ARCH);
        Self {
            wire: Wire { host, windows, distro: distro.into() },
            folder: config.home.join("engine"),
            stamp: config.home.join("engine-version"),
            compacted: config.home.join("engine-compacted"),
            downloads: config.home.join("downloads"),
            archive: config.resources.as_ref().map(|folder| plain(folder).join("engine").join(archive)),
            keeper: Arc::default(),
            stopped: Arc::default(),
            leaving: Arc::default(),
        }
    }

    /// `false` only when Windows is sure.
    fn has_disk(&self) -> bool {
        self.folder.join(DISK).try_exists().unwrap_or(true)
    }

    fn here(&self) -> Here {
        let distros = self.wire.windows.distros();
        let Some(distro) = distros.iter().find(|distro| distro.name.eq_ignore_ascii_case(&self.wire.distro))
        else {
            return Here::Nothing;
        };
        let same = |path: &Path| plain(path).to_string_lossy().to_lowercase();
        if same(&distro.folder) != same(&self.folder) {
            Here::SomebodyElses(distro.folder.clone())
        } else if distro.whole && self.has_disk() {
            Here::Ours
        } else {
            Here::Empty
        }
    }

    async fn version(&self) -> Result<Option<Version>, EngineError> {
        match self.wire.wsl(["--version"]).timeout(ANSWER).run().await {
            Ok(output) if output.ok() => Ok(look::version(&look::words(&output.stdout))),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn import(&self, archive: &Path) -> Result<(), EngineError> {
        if self.has_disk() {
            // It was in use, and what the agent knows is in it.
            if self.stamp.exists() {
                let disk = self.folder.join(DISK);
                return Err(EngineError::Failed(format!(
                    "WSL has forgotten the engine's disk: {}",
                    disk.display()
                )));
            }
            // An import that was broken off.
            fs::remove_file(self.folder.join(DISK))?;
        }
        if let Some(parent) = self.folder.parent() {
            fs::create_dir_all(parent)?;
        }
        let args: [OsString; 6] = [
            "--import".into(),
            self.wire.distro.clone().into(),
            self.folder.clone().into(),
            archive.into(),
            "--version".into(),
            "2".into(),
        ];
        if let Err(error) = self.wire.windows.no_welcome() {
            tracing::warn!(%error, "WSL will show its welcome");
        }
        self.wire.wsl(args).timeout(UNPACK).done("the import").await
    }

    /// Puts a new version beside the old one and lets it take over. The agent and its data are not
    /// in either.
    async fn update(&self, archive: &Path) -> Result<(), EngineError> {
        let new = format!("{ENGINE}/{VERSION}");
        let unpack = ["/bin/tar", "-xzf", "-", "-C", "/", new.trim_start_matches('/')];
        let archive = tokio::fs::read(archive).await?;
        self.wire.inside(unpack).stdin(archive).timeout(UNPACK).done("the new engine").await?;
        self.rest(self.keeper.lock().await.take()).await;
        self.wire.inside([format!("{new}/activate")]).timeout(ANSWER).done("the new engine").await?;
        self.wire.terminate().await
    }

    /// Holds a new `wsl.exe` until it says that Docker answers.
    async fn hold(&self) -> Result<Keeper, EngineError> {
        let script = format!("{ENGINE}/current/bin/sellerclaw-engine");
        let stream = self.wire.host.pipe(self.wire.inside([script]).0).await?;
        let (mut output, input) = split(stream);
        let mut said = Vec::new();
        let ready = timeout(READY, async {
            while !look::words(&said).lines().any(|line| line == "READY") {
                let mut piece = [0; 1024];
                match output.read(&mut piece).await {
                    Ok(0) | Err(_) => return false,
                    Ok(read) => said.extend(&piece[..read]),
                }
            }
            true
        });
        match ready.await {
            Ok(true) => {}
            Ok(false) if !said.is_empty() => return Err(look::trouble("the engine", &look::words(&said))),
            Ok(false) => {
                return Err(EngineError::Failed(format!("Docker did not start: {}", self.log().await)));
            }
            Err(_) => {
                return Err(EngineError::Failed(format!("Docker does not answer: {}", self.log().await)));
            }
        }
        let output = tokio::spawn(drain(output));
        let clock = tokio::spawn(watch_clock(self.wire.clone()));
        Ok(Keeper { input, output, clock })
    }

    async fn log(&self) -> String {
        let tail = self.wire.inside(["/usr/bin/tail", "-n", "20", LOG]).timeout(ANSWER).run().await;
        tail.map(|output| output.out()).unwrap_or_default()
    }

    /// Docker answers through `wsl.exe` too, if not at once: the computer may be busy.
    async fn ready(&self) -> bool {
        for wait in 0..5 {
            sleep(Duration::from_secs(wait)).await;
            if let Ok(stream) = self.pipe().await
                && answers(stream).await
            {
                return true;
            }
        }
        false
    }

    async fn pipe(&self) -> io::Result<Stream> {
        let docker = format!("{ENGINE}/current/bin/docker");
        self.wire.host.pipe(self.wire.inside([docker.as_str(), "-H", SOCKET, "system", "dial-stdio"]).0).await
    }

    /// Asks the script to stop Docker, and waits until it has.
    async fn rest(&self, keeper: Option<Keeper>) {
        let Some(mut keeper) = keeper else { return };
        let _ = keeper.input.write_all(b"\n").await;
        let _ = keeper.input.flush().await;
        if timeout(STOP, &mut keeper.output).await.is_err() {
            tracing::warn!("the engine did not stop in time");
        }
    }

    /// Bytes of the disk's file that hold nothing any more.
    async fn waste(&self) -> u64 {
        // Blocks, free blocks and their size.
        let asked = self.wire.inside(["/bin/stat", "-f", "-c", "%b %f %S", "/"]).timeout(ANSWER).run().await;
        let Ok(told) = asked else { return 0 };
        let mut numbers =
            told.out().split(' ').map(|number| number.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
        numbers.resize(3, 0);
        let used = numbers[0].saturating_sub(numbers[1]) * numbers[2];
        let compacted = fs::read_to_string(&self.compacted).ok().and_then(|size| size.parse().ok());
        let size = self.disk_used().await.unwrap_or(0);
        if used == 0 { 0 } else { size.saturating_sub(used.max(compacted.unwrap_or(0))) }
    }

    /// With the lock held.
    async fn bring_up(&self, keeper: &mut Option<Keeper>) -> Result<(), EngineError> {
        if keeper.as_ref().is_some_and(Keeper::alive) && self.ready().await {
            return Ok(());
        }
        *keeper = None;
        let began = Instant::now();
        let mut tries = 0;
        let held = loop {
            tries += 1;
            match self.hold().await {
                Ok(held) => break held,
                Err(EngineError::Failed(error)) if look::busy(&error) && began.elapsed() < COMPACT => {
                    tracing::info!("the engine's disk is being compacted");
                }
                // Right after an update of WSL its first answer may be an error.
                Err(EngineError::Failed(error)) if tries < 3 => tracing::warn!(%error, tries, "the engine"),
                Err(error) => return Err(error),
            }
            sleep(Duration::from_secs(3)).await;
        };
        if let Err(error) = self.wire.set_clock().await {
            tracing::warn!(%error, "the engine's clock was not set");
        }
        if !self.ready().await {
            return Err(EngineError::Failed("Docker works, but nothing comes through from it".into()));
        }
        *keeper = Some(held);
        Ok(())
    }

    /// Starts again an engine that ended without us: `wsl --shutdown` and updates of WSL do that.
    async fn bring_back(&self) -> io::Result<()> {
        let mut keeper = self.keeper.lock().await;
        if self.stopped.load(Ordering::Relaxed) {
            return Err(asleep());
        }
        self.bring_up(&mut keeper).await.map_err(io::Error::other)
    }

    async fn unregister(&self) -> Result<(), EngineError> {
        self.wire.wsl(["--unregister", &self.wire.distro]).timeout(ANSWER).done("the removal").await
    }
}

/// A command for `wsl.exe`.
struct Call<'a>(Cmd, &'a dyn Host);

impl Call<'_> {
    fn timeout(self, time: Duration) -> Self {
        Self(self.0.timeout(time), self.1)
    }

    fn stdin(self, bytes: Vec<u8>) -> Self {
        Self(self.0.stdin(bytes), self.1)
    }

    async fn run(self) -> io::Result<Output> {
        self.1.run(self.0).await
    }

    async fn done(self, what: &str) -> Result<(), EngineError> {
        let output = self.run().await?;
        if output.ok() {
            return Ok(());
        }
        // Its own errors go to the standard output, those of a program inside to the other one.
        Err(look::trouble(what, &format!("{}\n{}", look::words(&output.stdout), output.err())))
    }
}

impl Wire {
    fn wsl<S: Into<OsString>>(&self, args: impl IntoIterator<Item = S>) -> Call<'_> {
        let cmd =
            Cmd::new(self.windows.wsl()).args(args).env("WSL_UTF8", "1").env("WSL_DISABLE_WARNINGS", "1");
        Call(cmd, &*self.host)
    }

    /// A program inside the distribution, which starts for it when it does not run.
    fn inside<S: Into<OsString>>(&self, command: impl IntoIterator<Item = S>) -> Call<'_> {
        let mut call = self.wsl(["-d", &self.distro, "-u", "root", "--cd", "/", "--exec"]);
        call.0 = call.0.args(command);
        call
    }

    /// Ends the distribution, and answers only when it stays ended: a `wsl.exe` that was on its way
    /// at that moment starts it once more.
    async fn terminate(&self) -> Result<(), EngineError> {
        for _ in 0..ENDS {
            let ended = self.wsl(["--terminate", &self.distro]).timeout(ANSWER).done("the end").await;
            sleep(SETTLED).await;
            match (self.running().await, ended) {
                (Ok(false), _) | (Err(_), Ok(())) => return Ok(()),
                (_, ended) => tracing::warn!(?ended, "the distribution still runs"),
            }
        }
        Err(EngineError::Failed(format!("WSL does not end {}", self.distro)))
    }

    async fn running(&self) -> io::Result<bool> {
        let output = self.wsl(["--list", "--running", "--quiet"]).timeout(ANSWER).run().await?;
        let words = look::words(&output.stdout);
        if !output.ok() {
            return Err(io::Error::other(words));
        }
        Ok(words.lines().any(|name| name.trim().eq_ignore_ascii_case(&self.distro)))
    }

    /// The clock inside falls behind while the computer sleeps, and WSL catches up slowly. The cloud
    /// refuses a computer that lives in the past.
    async fn set_clock(&self) -> Result<(), EngineError> {
        let now = || SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        let before = now();
        let told = self.inside(["/bin/date", "+%s"]).timeout(ANSWER).run().await?.out();
        let Ok(inside) = told.parse().map(Duration::from_secs) else {
            return Err(EngineError::Failed(format!("no time from the engine: {told}")));
        };
        if inside + CLOCK_OFF >= before && inside <= now() + CLOCK_OFF {
            return Ok(());
        }
        tracing::info!(inside = inside.as_secs(), now = now().as_secs(), "the engine's clock is set");
        let right = format!("@{}", now().as_secs());
        self.inside(["/bin/date", "-s", &right]).timeout(ANSWER).done("the clock").await
    }
}

fn asleep() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "the engine is stopped")
}

/// Reads what nobody needs, until the other end is closed.
async fn drain(mut output: ReadHalf<Stream>) {
    let mut rest = [0; 1024];
    while matches!(output.read(&mut rest).await, Ok(1..)) {}
}

/// Sets the clock whenever the computer has slept.
async fn watch_clock(wire: Wire) {
    loop {
        let before = SystemTime::now();
        sleep(CLOCK_EVERY).await;
        if before.elapsed().is_ok_and(|time| time > CLOCK_EVERY * 2)
            && let Err(error) = wire.set_clock().await
        {
            tracing::warn!(%error, "the engine's clock was not set");
        }
    }
}

/// Without the prefix that turns the rules of Windows for paths off: `wsl.exe` keeps to them.
fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.into(),
        _ => path.into(),
    }
}

#[async_trait]
impl Engine for Wsl {
    fn kind(&self) -> EngineKind {
        EngineKind::Wsl
    }

    async fn check(&self) -> Result<Check, EngineError> {
        // WSL imitates no processor, so nothing of the engine would start there. Known before
        // anything is downloaded or installed.
        if self.wire.windows.emulated() {
            return Ok(Check::OtherProcessor);
        }
        let facts = Facts::of(&*self.wire.windows);
        let version = self.version().await?;
        let check = facts.decide(version);
        if check != Check::Prepare {
            tracing::info!(?facts, ?version, "WSL");
            return Ok(check);
        }
        let current = fs::read_to_string(&self.stamp).is_ok_and(|stamp| stamp.trim() == VERSION);
        Ok(if current && self.here() == Here::Ours { Check::Ready } else { Check::Prepare })
    }

    async fn permit(&self, progress: Progress<'_>) -> Result<Check, EngineError> {
        let check = self.check().await?;
        if check != Check::Permission {
            return Ok(check);
        }
        let mut args = FLAG.to_owned();
        if self.version().await?.is_none_or(|version| version < OLDEST_WSL) {
            let msi = PACKAGE.fetch(&*self.wire.windows, &self.downloads, progress).await?;
            args = format!("{args} \"{}\"", msi.display());
        }
        let windows = self.wire.windows.clone();
        let answer = tokio::task::spawn_blocking(move || windows.elevate(&args)).await;
        match answer.map_err(io::Error::other)? {
            Ok(0) => {}
            Ok(RESTART) => {
                let _ = fs::remove_dir_all(&self.downloads);
                return Ok(Check::Restart);
            }
            Ok(code) => return Err(EngineError::Failed(permit::explain(code))),
            Err(error) if error.raw_os_error() == Some(permit::CANCELLED) => return Err(EngineError::Denied),
            Err(error) => return Err(error.into()),
        }
        let _ = fs::remove_dir_all(&self.downloads);
        match self.check().await? {
            // Asking the same question once more would help nobody.
            Check::Permission => {
                let facts = Facts::of(&*self.wire.windows);
                Err(EngineError::Failed(format!("WSL is installed and still not there: {facts:?}")))
            }
            check => Ok(check),
        }
    }

    /// An older WSL makes way for a newer one, and every distribution in it ends: Docker Desktop too.
    async fn permit_stops_others(&self) -> bool {
        let older = self.version().await.is_ok_and(|version| version.is_some_and(|there| there < OLDEST_WSL));
        let distros = self.wire.windows.distros();
        older && distros.iter().any(|distro| !distro.name.eq_ignore_ascii_case(&self.wire.distro))
    }

    async fn prepare(&self, _progress: Progress<'_>) -> Result<(), EngineError> {
        let archive = self.archive.as_deref().filter(|archive| archive.exists());
        let archive =
            archive.ok_or_else(|| EngineError::Failed("the program came without its engine".into()))?;
        let here = self.here();
        match &here {
            Here::SomebodyElses(folder) => {
                let (name, folder) = (&self.wire.distro, folder.display());
                return Err(EngineError::Failed(format!(
                    "another WSL distribution is called {name}: {folder}"
                )));
            }
            Here::Ours => {
                let began = Instant::now();
                let output = loop {
                    let current = self.wire.inside(["/usr/bin/readlink", &format!("{ENGINE}/current")]);
                    let output = current.timeout(ANSWER).run().await?;
                    if output.ok() {
                        break output;
                    }
                    // The program that left to make way for this one has started it.
                    let words = look::words(&output.stdout);
                    if !look::busy(&words) || began.elapsed() > COMPACT {
                        return Err(look::trouble("the engine", &words));
                    }
                    sleep(Duration::from_secs(3)).await;
                };
                if output.out() != VERSION {
                    self.update(archive).await?;
                }
            }
            Here::Empty => {
                self.unregister().await?;
                self.import(archive).await?;
            }
            Here::Nothing => self.import(archive).await?,
        }
        fs::write(&self.stamp, VERSION)?;
        Ok(())
    }

    async fn start(&self) -> Result<(), EngineError> {
        let mut keeper = self.keeper.lock().await;
        self.stopped.store(false, Ordering::Relaxed);
        self.bring_up(&mut keeper).await
    }

    async fn stop(&self) -> Result<(), EngineError> {
        // A compaction may take half an hour, and nobody has to wait for it to close the program.
        if self.stopped.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.leaving.notify_waiters();
        let mut keeper = self.keeper.clone().lock_owned().await;
        let held = keeper.take();
        // Without a distribution of ours `wsl.exe` has nothing to end, and may not even be there.
        if held.is_none() && !matches!(self.here(), Here::Ours | Here::Empty) {
            return Ok(());
        }
        let waste = if held.as_ref().is_some_and(Keeper::alive) { self.waste().await } else { 0 };
        self.rest(held).await;
        self.wire.terminate().await?;
        self.stopped.store(true, Ordering::Relaxed);
        let compacts = |version: Option<Version>| version.is_some_and(|version| version >= COMPACTS);
        if waste < WASTE || !self.version().await.is_ok_and(compacts) {
            return Ok(());
        }
        // Nobody waits for it but the next start. WSL finishes it even when this program is closed.
        let (wire, disk, compacted) = (self.wire.clone(), self.folder.join(DISK), self.compacted.clone());
        tokio::spawn(async move {
            tracing::info!(waste, "the engine's disk is compacted");
            let compact = wire.wsl(["--manage", &wire.distro, "--compact"]).timeout(COMPACT);
            if let Err(error) = compact.done("the compaction").await {
                tracing::warn!(%error, "the engine's disk stays as large as it is");
            }
            if let Ok(disk) = fs::metadata(disk) {
                let _ = fs::write(compacted, disk.len().to_string());
            }
            drop(keeper);
        });
        Ok(())
    }

    async fn remove(&self) -> Result<(), EngineError> {
        self.leaving.notify_waiters();
        let mut keeper = self.keeper.lock().await;
        self.rest(keeper.take()).await;
        if matches!(self.here(), Here::Ours | Here::Empty) {
            self.unregister().await?;
        }
        for folder in [&self.folder, &self.downloads] {
            match fs::remove_dir_all(folder) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
        }
        for file in [&self.stamp, &self.compacted] {
            let _ = fs::remove_file(file);
        }
        self.stopped.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Does not wake an engine that was stopped: nothing runs in it, and whoever leaves the program
    /// would wait for its start.
    async fn connect(&self) -> io::Result<Stream> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err(asleep());
        }
        if !self.keeper.lock().await.as_ref().is_some_and(Keeper::alive) {
            // By itself: whoever asks waits a minute at most, a slow computer needs longer, and a
            // start that is broken off begins from nothing at the next question.
            let engine = self.clone();
            let back = tokio::spawn(async move {
                let leaving = engine.leaving.notified();
                tokio::select! {
                    done = engine.bring_back() => done,
                    () = leaving => Err(asleep()),
                }
            });
            back.await.map_err(io::Error::other)??;
        }
        self.pipe().await
    }

    async fn disk_used(&self) -> Option<u64> {
        Some(fs::metadata(self.folder.join(DISK)).ok()?.len())
    }

    fn download_bytes(&self) -> u64 {
        let there = self.wire.windows.package().and_then(|version| look::version(&version));
        if there.is_some_and(|version| version >= OLDEST_WSL) { 0 } else { PACKAGE.size }
    }
}

#[cfg(test)]
mod tests;
