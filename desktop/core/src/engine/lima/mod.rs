//! Docker in a small Linux of our own, in a virtual machine that Lima (`limactl`) runs through
//! Apple's Virtualization framework. The machine is a process of its own, which stays when this
//! program ends. Its system can be replaced at any time; what Docker keeps is on a second disk.

use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as Lock, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::Full;
use hyper::Request;
use hyper::header::HOST;
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use super::docker::{answers, open};
use super::{Check, Engine, EngineError, EngineKind, Progress};
use crate::config::{Config, NAME, STOP_TIMEOUT_S};
use crate::docker_api::exchange;
use crate::host::{Cmd, Host, Output, Stream};

mod image;
#[cfg(unix)]
#[cfg(test)]
mod tests;

use image::Image;

/// Raised with every change of `engine/lima` that a machine takes over only by a restart.
const VERSION: &str = include_str!("../../../../engine/lima/VERSION").trim_ascii();
const TEMPLATE: &str = include_str!("../../../../engine/lima/lima.yaml");
/// Elsewhere than on a Mac the engine is only tried out.
const VM_TYPE: &str = if cfg!(target_os = "macos") { "vz" } else { "qemu" };
/// Lima's names for the machine and for Docker's disk. Short: see [`home`].
const VM: &str = "vm";
const DISK: &str = "data";
const DISK_SIZE: &str = "40GiB";

/// Older ones do not start a new Linux on an Intel processor.
const OLDEST: (u32, u32) = (13, 5);
const GIB: u64 = 1 << 30;

/// Seconds on a Mac, minutes where the processor is only imitated.
const START: Duration = Duration::from_secs(300);
/// Docker comes up a moment after the machine.
const PATIENCE: Duration = Duration::from_secs(60);
/// Lima itself pulls the plug thirty seconds after it asked the machine to switch off.
const STOP: Duration = Duration::from_secs(60);
const MAKE: Duration = Duration::from_secs(300);
const PING_EVERY: Duration = Duration::from_secs(15);
/// Pings without an answer after which the machine is started again.
const SILENT: u32 = 3;

pub struct Lima {
    vm: Arc<Vm>,
    image: Image,
    downloads: PathBuf,
    /// Revives the machine for as long as it should run.
    watch: Lock<Option<JoinHandle<()>>>,
}

struct Vm {
    host: Arc<dyn Host>,
    limactl: PathBuf,
    /// What Lima calls LIMA_HOME: everything of the machine is in it.
    home: PathBuf,
    container: String,
    /// The cloud runs on this computer.
    loopback: bool,
    /// Held while the machine is made, started or stopped.
    work: Mutex<()>,
}

impl Lima {
    pub fn new(config: &Config, host: Arc<dyn Host>) -> Self {
        let resources = config.resources.clone().unwrap_or_default();
        Self {
            vm: Arc::new(Vm {
                host,
                limactl: resources.join("engine/lima/bin/limactl"),
                home: home(config),
                container: config.container.clone(),
                loopback: config.agent_api_url.contains("host.docker.internal"),
                work: Mutex::new(()),
            }),
            image: Image::pinned(),
            downloads: config.home.join("downloads"),
            watch: Lock::new(None),
        }
    }

    /// Lets the machine stay the way it is.
    async fn unwatch(&self) {
        let watch = self.watch.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(watch) = watch {
            watch.abort();
            let _ = watch.await;
        }
    }
}

#[async_trait]
impl Engine for Lima {
    fn kind(&self) -> EngineKind {
        EngineKind::Lima
    }

    async fn check(&self) -> Result<Check, EngineError> {
        let system = self.vm.tell(Cmd::new("sw_vers").args(["-productVersion"])).await?;
        if version(&system).is_none_or(|version| version < OLDEST) {
            return Ok(Check::SystemTooOld);
        }
        let can = self.vm.host.run(Cmd::new("sysctl").args(["-n", "kern.hv_support"])).await?;
        if can.out() == "0" {
            return Ok(Check::VirtualizationOff);
        }
        // Not after everything was downloaded.
        if !self.vm.limactl.exists() {
            return Err(EngineError::Failed(format!("{} is missing", self.vm.limactl.display())));
        }
        if borrowed(&self.vm.limactl) {
            return Ok(Check::Misplaced);
        }
        Ok(if self.vm.has(&self.image) { Check::Ready } else { Check::Prepare })
    }

    async fn prepare(&self, progress: Progress<'_>) -> Result<(), EngineError> {
        if self.vm.has(&self.image) {
            return Ok(());
        }
        fs::create_dir_all(&self.downloads)?;
        let file = self.downloads.join(self.image.name());
        self.image.fetch(&file, progress).await?;
        let made = self.vm.make(&self.image, &file).await;
        // Used up, or not what it should be.
        if matches!(made, Ok(()) | Err(EngineError::Download(_))) {
            let _ = fs::remove_file(&file);
        }
        made
    }

    async fn start(&self) -> Result<(), EngineError> {
        self.vm.up(PATIENCE).await?;
        let mut watch = self.watch.lock().unwrap_or_else(PoisonError::into_inner);
        if watch.as_ref().is_none_or(JoinHandle::is_finished) {
            *watch = Some(tokio::spawn(revive(self.vm.clone())));
        }
        Ok(())
    }

    async fn stop(&self) -> Result<(), EngineError> {
        self.unwatch().await;
        let _work = self.vm.work.lock().await;
        // Lima would make its own folder just to look into it.
        if !self.vm.folder().exists() {
            return Ok(());
        }
        self.vm.down().await
    }

    async fn remove(&self) -> Result<(), EngineError> {
        self.unwatch().await;
        let _work = self.vm.work.lock().await;
        if self.vm.home.exists() {
            self.vm.limactl(["delete", "-f", VM], STOP).await?;
            fs::remove_dir_all(&self.vm.home)?;
        }
        if self.downloads.exists() {
            fs::remove_dir_all(&self.downloads)?;
        }
        Ok(())
    }

    /// Does not wake a machine that was stopped; one that died is started again by [`revive`].
    async fn connect(&self) -> io::Result<Stream> {
        open(&self.vm.socket()).await
    }

    async fn disk_used(&self) -> Option<u64> {
        allocated(&self.vm.home).ok()
    }

    fn download_bytes(&self) -> u64 {
        self.image.size
    }
}

impl Drop for Lima {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.lock().unwrap_or_else(PoisonError::into_inner).take() {
            watch.abort();
        }
    }
}

impl Vm {
    fn folder(&self) -> PathBuf {
        self.home.join(VM)
    }

    fn socket(&self) -> PathBuf {
        self.folder().join("sock/docker.sock")
    }

    /// Which image the machine was made of. Written when it is complete.
    fn made_of(&self) -> PathBuf {
        self.folder().join("sellerclaw-image")
    }

    /// Which [`VERSION`] started it.
    fn started_by(&self) -> PathBuf {
        self.folder().join("sellerclaw-version")
    }

    fn has(&self, image: &Image) -> bool {
        fs::read_to_string(self.made_of()).is_ok_and(|made_of| made_of == image.sha256)
    }

    async fn ready(&self) -> bool {
        match open(&self.socket()).await {
            Ok(stream) => answers(stream).await,
            Err(_) => false,
        }
    }

    async fn ready_within(&self, patience: Duration) -> bool {
        let until = Instant::now() + patience;
        loop {
            if self.ready().await {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            sleep(Duration::from_millis(500)).await;
        }
    }

    async fn tell(&self, cmd: Cmd) -> Result<String, EngineError> {
        let line = cmd.line();
        let output =
            self.host.run(cmd).await.map_err(|error| EngineError::Failed(format!("{line}: {error}")))?;
        if output.ok() {
            Ok(output.out())
        } else {
            Err(EngineError::Failed(format!("{line}: {}", complaint(&output))))
        }
    }

    async fn limactl<const N: usize>(&self, args: [&str; N], limit: Duration) -> Result<String, EngineError> {
        let cmd = Cmd::new(&self.limactl)
            .args(["--tty=false", "--log-format=json"])
            .args(args)
            .env("LIMA_HOME", &self.home)
            // It runs `ssh`, and only the system's own is known to work.
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .timeout(limit);
        self.tell(cmd).await
    }

    /// `Running`, `Stopped`, `Broken`; `None` when there is no machine.
    async fn status(&self) -> Result<Option<String>, EngineError> {
        #[derive(Deserialize)]
        struct Instance {
            name: String,
            status: String,
        }
        let list = self.limactl(["list", "--json"], STOP).await?;
        let instances = list.lines().filter_map(|line| serde_json::from_str::<Instance>(line).ok());
        Ok(instances.filter(|instance| instance.name == VM).map(|instance| instance.status).next())
    }

    /// Makes a new machine in the place of an older one. Docker's disk stays.
    async fn make(&self, image: &Image, file: &Path) -> Result<(), EngineError> {
        let _work = self.work.lock().await;
        fs::create_dir_all(&self.home)?;
        #[cfg(unix)]
        fs::set_permissions(&self.home, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        if self.status().await?.is_some() {
            self.down().await?;
            self.limactl(["delete", "-f", VM], STOP).await?;
        }
        if !self.home.join("_disks").join(DISK).join("datadisk").exists() {
            // What an earlier try may have left behind.
            self.limactl(["disk", "delete", "-f", DISK], STOP).await?;
            self.limactl(["disk", "create", DISK, "--size", DISK_SIZE, "--format", "raw"], STOP).await?;
        }
        let yaml = self.home.join("vm.yaml");
        fs::write(&yaml, self.yaml(&image.sha256, file).await?)?;
        let made = self.limactl(["create", "--name", VM, &yaml.to_string_lossy()], MAKE).await;
        made.map_err(|error| match error {
            EngineError::Failed(error) if error.contains("expected digest") => EngineError::Download(error),
            error => error,
        })?;
        Ok(fs::write(self.made_of(), &image.sha256)?)
    }

    async fn yaml(&self, sha256: &str, file: &Path) -> Result<String, EngineError> {
        let memory = self.tell(Cmd::new("sysctl").args(["-n", "hw.memsize"])).await?;
        let memory: u64 =
            memory.parse().map_err(|_| EngineError::Failed(format!("unknown memory: {memory}")))?;
        let cpus = std::thread::available_parallelism().map_or(1, usize::from).min(4);
        Ok(TEMPLATE
            .replace("@VM_TYPE@", VM_TYPE)
            // JSON's quotes are YAML's as well.
            .replace("@IMAGE@", &serde_json::json!(file).to_string())
            .replace("@SHA256@", sha256)
            .replace("@CPUS@", &cpus.to_string())
            .replace("@MEMORY@", &format!("{}MiB", share(memory) >> 20))
            .replace("@LOOPBACK@", &self.loopback.to_string()))
    }

    /// Whatever state the machine is in, it runs afterwards and Docker answers.
    async fn up(&self, patience: Duration) -> Result<(), EngineError> {
        let _work = self.work.lock().await;
        let ours = fs::read_to_string(self.started_by()).is_ok_and(|version| version == VERSION);
        if ours && self.ready().await {
            return Ok(());
        }
        let (Ok(sha256), Some(status)) = (fs::read_to_string(self.made_of()), self.status().await?) else {
            return Err(EngineError::NotReady(Check::Prepare));
        };
        if status == "Running" {
            // A start that was broken off goes on by itself.
            if ours && self.ready_within(patience).await {
                return Ok(());
            }
            self.down().await?;
        }
        // From any other state `start` finds its own way, also after a crash or a power cut.
        let yaml = self.yaml(&sha256, Path::new("/gone")).await?;
        fs::write(self.folder().join("lima.yaml"), yaml)?;
        fs::write(self.started_by(), VERSION)?;
        let limit = format!("{}s", START.as_secs());
        let started = self.limactl(["start", "--timeout", &limit, VM], START + STOP).await;
        // Lima may give up on a machine that is only slow, and it does not look at Docker at all.
        let runs = started.is_ok() || self.status().await?.as_deref() == Some("Running");
        if self.ready_within(if runs { PATIENCE } else { Duration::ZERO }).await {
            return Ok(());
        }
        let error = started.err().unwrap_or(EngineError::Failed("Docker does not answer".into()));
        for log in ["ha.stderr.log", "serialv.log"] {
            tracing::warn!("{log}: {}", end_of(&self.folder().join(log)));
        }
        self.down().await?;
        Err(error)
    }

    async fn down(&self) -> Result<(), EngineError> {
        match self.status().await?.as_deref() {
            None | Some("Stopped") => return Ok(()),
            Some(_) => {}
        }
        self.quiet().await;
        if let Err(error) = self.limactl(["stop", VM], STOP).await {
            tracing::warn!(%error, "the virtual machine does not stop by itself");
            self.limactl(["stop", "-f", VM], STOP).await?;
        }
        Ok(())
    }

    /// The agent says goodbye to the cloud, which takes longer than Lima waits. Usually it has been
    /// stopped before, and this does nothing.
    async fn quiet(&self) {
        let path = format!("/containers/{}/stop?t={STOP_TIMEOUT_S}", self.container);
        let stop = Request::post(path).header(HOST, "localhost").body(Full::<Bytes>::default());
        if self.ready().await
            && let (Ok(stop), Ok(stream)) = (stop, open(&self.socket()).await)
        {
            let limit = Duration::from_secs(u64::from(STOP_TIMEOUT_S) + 5);
            let _ = timeout(limit, exchange(stream, stop)).await;
        }
    }
}

/// Runs beside the machine. After a long sleep of the Mac it may be dead although its process lives;
/// the pauses here do not count that sleep.
async fn revive(vm: Arc<Vm>) {
    let mut silent = 0;
    loop {
        sleep(PING_EVERY).await;
        if vm.ready().await {
            silent = 0;
            continue;
        }
        silent += 1;
        if silent < SILENT {
            continue;
        }
        silent = 0;
        tracing::warn!("Docker in the virtual machine is silent: starting the machine again");
        if let Err(error) = vm.up(Duration::ZERO).await {
            tracing::warn!(%error, "the virtual machine did not come back");
        }
    }
}

/// Lima's sockets are in it, and macOS allows 103 bytes for the path of one. Someone with a very long
/// name gets a folder outside of their own.
fn home(config: &Config) -> PathBuf {
    const LONGEST: usize = 103 - "/vm/ssh.sock.1234567890123456".len();
    let home = config.home.join("lima");
    // Lima measures the path with every link followed.
    let real = config.home.parent().and_then(|parent| parent.canonicalize().ok()).unwrap_or_default();
    let real = real.join(config.home.file_name().unwrap_or_default()).join("lima");
    if real.as_os_str().len() <= LONGEST {
        return home;
    }
    let name = if config.container == NAME { "sellerclaw" } else { &config.container };
    PathBuf::from(format!("/Users/Shared/.{name}-{}", owner(&config.home)))
}

/// The number of the user whose folder this is or will be in.
fn owner(path: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        path.ancestors().find_map(|path| fs::metadata(path).ok()).map_or(0, |folder| folder.uid())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0
    }
}

/// The program was started from the disk image it came in, or macOS runs a hidden copy of one that
/// was only unpacked. Both places are read-only and go away, and the machine with them.
pub(crate) fn borrowed(program: &Path) -> bool {
    #[cfg(target_os = "macos")]
    return rustix::fs::statvfs(program)
        .is_ok_and(|disk| disk.f_flag.contains(rustix::fs::StatVfsMountFlags::RDONLY));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = program;
        false
    }
}

/// `15.2`, `13.6.1`
fn version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.split('.').map(str::parse);
    Some((parts.next()?.ok()?, parts.next().unwrap_or(Ok(0)).ok()?))
}

/// The machine's part of the Mac's memory. What it has once used it keeps until it stops.
fn share(memory: u64) -> u64 {
    (memory / 5 * 2).clamp(3 * GIB, 6 * GIB)
}

/// What the files take on the disk: that of a machine is mostly holes.
fn allocated(path: &Path) -> io::Result<u64> {
    let here = fs::symlink_metadata(path)?;
    #[cfg(unix)]
    let mut bytes = std::os::unix::fs::MetadataExt::blocks(&here) * 512;
    #[cfg(not(unix))]
    let mut bytes = here.len();
    if here.is_dir() {
        for entry in fs::read_dir(path)? {
            // Lima's files come and go.
            bytes += entry.map_or(0, |entry| allocated(&entry.path()).unwrap_or_default());
        }
    }
    Ok(bytes)
}

/// Lima's log and what the machine writes on its console are the only witnesses of a bad start.
fn end_of(log: &Path) -> String {
    let mut bytes = Vec::new();
    if let Ok(mut file) = fs::File::open(log) {
        let start = file.metadata().map_or(0, |file| file.len().saturating_sub(2000));
        let _ = file.seek(SeekFrom::Start(start)).and_then(|_| file.read_to_end(&mut bytes));
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The last thing `limactl` complained about, out of its lines of JSON.
fn complaint(output: &Output) -> String {
    #[derive(Deserialize)]
    struct Line {
        level: String,
        msg: String,
    }
    let text = output.err();
    let mut lines = text.lines().rev().filter_map(|line| serde_json::from_str::<Line>(line).ok());
    lines.find(|line| matches!(line.level.as_str(), "fatal" | "error")).map_or(text.clone(), |line| line.msg)
}
