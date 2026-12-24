//! Podman of the distribution, which our package brings along, without root and without a daemon.
//! The Docker API comes from `podman system service`, which lives as long as this program. The
//! containers do not depend on it: Podman gives each one a small keeper of its own.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep};

use super::docker::{answers, open};
use super::{Check, Engine, EngineError, EngineKind, Progress};
use crate::config::Config;
use crate::host::{Cmd, Host, Running, Stream};

/// The first that knows `host-gateway`, which the agent is started with.
const OLDEST: (u32, u32) = (4, 7);
/// The very first start lays out Podman's storage.
const START: Duration = Duration::from_secs(60);

pub struct Podman {
    host: Arc<dyn Host>,
    etc: PathBuf,
    socket: PathBuf,
    service: Mutex<Option<Box<dyn Running>>>,
}

impl Podman {
    pub fn new(config: &Config, host: Arc<dyn Host>) -> Self {
        let dir = match dirs::runtime_dir() {
            Some(dir) => dir.join("sellerclaw-desktop"),
            None => config.home.join("run"),
        };
        Self {
            host,
            etc: "/etc".into(),
            // Named after the container, so a second copy of the program has a service of its own.
            socket: dir.join(format!("{}.sock", config.container)),
            service: Mutex::new(None),
        }
    }

    async fn run(&self, cmd: Cmd) -> Result<String, EngineError> {
        let line = cmd.line();
        let output =
            self.host.run(cmd).await.map_err(|error| EngineError::Failed(format!("{line}: {error}")))?;
        if output.ok() {
            Ok(output.out())
        } else {
            Err(EngineError::Failed(format!("{line}: {}", output.err())))
        }
    }

    /// Every user inside a container needs an id outside of it, and only an administrator gives them.
    async fn has_ids(&self) -> Result<bool, EngineError> {
        let id = self.run(Cmd::new("id")).await?;
        let Some((uid, name)) = who(&id) else {
            return Err(EngineError::Failed(format!("unknown user: {id}")));
        };
        for (file, flag) in [("subuid", None), ("subgid", Some("-g"))] {
            let given = fs::read_to_string(self.etc.join(file)).unwrap_or_default();
            if given.lines().any(|line| [uid, name].contains(&line.split(':').next().unwrap_or_default())) {
                continue;
            }
            // A company's directory keeps them elsewhere.
            if self.run(Cmd::new("getsubids").args(flag).args([name])).await.is_err() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn ready(&self) -> bool {
        match open(&self.socket).await {
            Ok(stream) => answers(stream).await,
            Err(_) => false,
        }
    }

    fn command(&self) -> Cmd {
        Cmd::new("podman").args([
            "system",
            "service",
            "--time=0",
            &format!("unix://{}", self.socket.display()),
        ])
    }

    /// Ends every service on our socket: ours, and one left by a program that was killed.
    async fn clear(&self) {
        #[cfg(target_os = "linux")]
        for round in 0..40 {
            use rustix::process::{Signal, kill_process};

            let left = processes(&self.command());
            if left.is_empty() {
                break;
            }
            for pid in left {
                let _ = kill_process(pid, if round < 30 { Signal::TERM } else { Signal::KILL });
            }
            sleep(Duration::from_millis(100)).await;
        }
        let _ = fs::remove_file(&self.socket);
    }
}

/// The number and the name in what `id` prints: `uid=1000(anna) gid=…`.
fn who(id: &str) -> Option<(&str, &str)> {
    let (uid, rest) = id.strip_prefix("uid=")?.split_once('(')?;
    Some((uid, rest.split_once(')')?.0))
}

/// `podman version 4.9.3`
fn version(line: &str) -> Option<(u32, u32)> {
    let mut parts = line.rsplit(' ').next()?.split('.').map(str::parse);
    Some((parts.next()?.ok()?, parts.next()?.ok()?))
}

/// The processes running exactly this command. Podman restarts itself as a second process, which
/// outlives the first one when that is killed.
#[cfg(target_os = "linux")]
fn processes(cmd: &Cmd) -> Vec<rustix::process::Pid> {
    use std::os::unix::ffi::OsStrExt;

    let mut args = Vec::new();
    for arg in &cmd.args {
        args.push(0);
        args.extend(arg.as_bytes());
    }
    args.push(0);
    let Ok(all) = fs::read_dir("/proc") else { return Vec::new() };
    all.flatten()
        .filter(|entry| fs::read(entry.path().join("cmdline")).is_ok_and(|line| line.ends_with(&args)))
        .filter_map(|entry| rustix::process::Pid::from_raw(entry.file_name().to_str()?.parse().ok()?))
        .collect()
}

#[async_trait]
impl Engine for Podman {
    fn kind(&self) -> EngineKind {
        EngineKind::Podman
    }

    async fn check(&self) -> Result<Check, EngineError> {
        let line = self.run(Cmd::new("podman").args(["--version"])).await?;
        match version(&line) {
            Some(version) if version >= OLDEST => {}
            Some(_) => return Ok(Check::SystemTooOld),
            None => return Err(EngineError::Failed(format!("unknown Podman: {line}"))),
        }
        // Asked first: Podman remembers that it had no ids until the computer restarts.
        if !self.has_ids().await? {
            return Ok(Check::Account);
        }
        match self.run(Cmd::new("podman").args(["info", "--format", "{{.Host.Security.Rootless}}"])).await {
            Ok(_) => Ok(Check::Ready),
            Err(EngineError::Failed(error)) if forbidden(&error) => {
                tracing::warn!(%error, "this account may not run containers");
                Ok(Check::Account)
            }
            Err(error) => Err(error),
        }
    }

    async fn prepare(&self, _progress: Progress<'_>) -> Result<(), EngineError> {
        Ok(())
    }

    async fn start(&self) -> Result<(), EngineError> {
        let mut service = self.service.lock().await;
        if let Some(running) = service.as_mut()
            && running.alive()
            && self.ready().await
        {
            return Ok(());
        }
        *service = None;
        self.clear().await;
        if let Some(dir) = self.socket.parent() {
            fs::create_dir_all(dir)?;
            #[cfg(unix)]
            fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        }
        let mut running = self.host.hold(self.command()).await?;
        let until = Instant::now() + START;
        while !self.ready().await {
            if !running.alive() {
                return Err(EngineError::Failed("Podman's service ended at once".into()));
            }
            if Instant::now() > until {
                return Err(EngineError::Failed("Podman's service does not answer".into()));
            }
            sleep(Duration::from_millis(100)).await;
        }
        *service = Some(running);
        Ok(())
    }

    async fn stop(&self) -> Result<(), EngineError> {
        let mut service = self.service.lock().await;
        self.clear().await;
        if let Some(mut running) = service.take() {
            running.kill().await;
        }
        Ok(())
    }

    /// Podman and what else the owner keeps in it stay.
    async fn remove(&self) -> Result<(), EngineError> {
        self.stop().await
    }

    async fn connect(&self) -> io::Result<Stream> {
        if let Ok(stream) = open(&self.socket).await {
            return Ok(stream);
        }
        // It died, or was not needed yet.
        self.start().await.map_err(io::Error::other)?;
        open(&self.socket).await
    }
}

/// Podman's folders. They show the end of a download, during which its API is silent: what arrived
/// waits in a folder of its own, and a list names the layers that are unpacked.
#[derive(Debug, Clone)]
pub struct Storage {
    downloads: PathBuf,
    layers: PathBuf,
}

/// What lies there at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stored {
    /// The bytes of every download that goes on.
    pub downloads: HashMap<OsString, u64>,
    /// Unpacked layers by the first twelve characters of their digests, as the API calls them.
    pub layers: HashSet<String>,
}

impl Storage {
    /// `info`: what `podman info` says.
    pub fn new(info: &Value) -> Option<Self> {
        let store = |name: &str| info["store"][name].as_str();
        let layers = format!("{}-layers/layers.json", store("graphDriverName")?);
        Some(Self {
            downloads: store("imageCopyTmpDir")?.into(),
            layers: Path::new(store("graphRoot")?).join(layers),
        })
    }

    /// What cannot be read counts as not there.
    pub fn look(&self) -> Stored {
        let size = |dir: PathBuf| -> u64 {
            let files = fs::read_dir(dir).into_iter().flatten().flatten();
            files.filter_map(|file| Some(file.metadata().ok()?.len())).sum()
        };
        let downloads = fs::read_dir(&self.downloads).into_iter().flatten().flatten();
        let downloads = downloads
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("container_images_storage"))
            .map(|entry| (entry.file_name(), size(entry.path())));
        let layers = fs::read(&self.layers).ok().and_then(|list| serde_json::from_slice(&list).ok());
        let layers: Vec<Value> = layers.unwrap_or_default();
        let whole = layers.iter().filter(|layer| layer["flags"]["incomplete"] != true);
        let digest = |layer: &Value| {
            Some(layer["compressed-diff-digest"].as_str()?.strip_prefix("sha256:")?.get(..12)?.to_owned())
        };
        Stored { downloads: downloads.collect(), layers: whole.filter_map(digest).collect() }
    }
}

/// The kernel, AppArmor or a missing helper refuses what containers of an ordinary user need.
fn forbidden(error: &str) -> bool {
    let error = error.to_lowercase();
    ["permission denied", "operation not permitted", "newuidmap", "newgidmap", "user namespace"]
        .iter()
        .any(|sign| error.contains(sign))
}

#[cfg(unix)]
#[cfg(test)]
pub(super) mod tests {
    use std::sync::Mutex as Lock;

    use serde_json::json;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::task::JoinHandle;

    use super::*;
    use crate::config::Profile;
    use crate::host::Output;

    /// Answers a command by its beginning; what is not in the list succeeds without a word.
    pub struct FakeHost {
        answers: Vec<(&'static str, i32, &'static str)>,
        said: Lock<Vec<String>>,
    }

    impl FakeHost {
        pub fn new(answers: &[(&'static str, i32, &'static str)]) -> Arc<Self> {
            Arc::new(Self { answers: answers.into(), said: Lock::default() })
        }

        pub fn said(&self) -> Vec<String> {
            self.said.lock().unwrap().clone()
        }
    }

    /// An engine's socket that answers everything with OK.
    pub fn listen(socket: PathBuf) -> Server {
        let listener = tokio::net::UnixListener::bind(socket).unwrap();
        Server(tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0; 1024]).await;
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nOK").await;
            }
        }))
    }

    pub struct Server(JoinHandle<()>);

    #[async_trait]
    impl Running for Server {
        fn alive(&mut self) -> bool {
            !self.0.is_finished()
        }

        async fn kill(&mut self) {
            self.0.abort();
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    #[async_trait]
    impl Host for FakeHost {
        async fn run(&self, cmd: Cmd) -> io::Result<Output> {
            let line = cmd.line();
            self.said.lock().unwrap().push(line.clone());
            let Some((_, code, text)) = self.answers.iter().find(|(start, ..)| line.starts_with(start))
            else {
                return Ok(Output { code: Some(0), ..Output::default() });
            };
            if *code == 127 {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(Output { code: Some(*code), stdout: text.as_bytes().into(), stderr: text.as_bytes().into() })
        }

        async fn hold(&self, cmd: Cmd) -> io::Result<Box<dyn Running>> {
            let line = cmd.line();
            self.said.lock().unwrap().push(line.clone());
            Ok(Box::new(listen(line.split_once("unix://").unwrap().1.into())))
        }

        async fn pipe(&self, _cmd: Cmd) -> io::Result<Stream> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    const VERSION: (&str, i32, &str) = ("podman --version", 0, "podman version 4.9.3\n");
    const ID: (&str, i32, &str) = ("id", 0, "uid=1000(anna) gid=1000(anna) groups=1000(anna),27(sudo)\n");
    const NO_IDS: (&str, i32, &str) = ("getsubids", 1, "Error fetching ranges");

    fn podman(dir: &Path, host: &Arc<FakeHost>) -> Podman {
        let config = Config::new(Profile::Production, dir.into());
        Podman { etc: dir.into(), socket: dir.join("run/agent.sock"), ..Podman::new(&config, host.clone()) }
    }

    async fn check(
        ids: [&str; 2],
        answers: &[(&'static str, i32, &'static str)],
    ) -> Result<Check, EngineError> {
        let dir = tempfile::tempdir().unwrap();
        for (file, text) in ["subuid", "subgid"].iter().zip(ids) {
            fs::write(dir.path().join(file), text).unwrap();
        }
        podman(dir.path(), &FakeHost::new(answers)).check().await
    }

    const GIVEN: [&str; 2] = ["ann:100000:65536\nanna:165536:65536\n", "1000:165536:65536\n"];

    #[tokio::test]
    async fn podman_has_to_be_there_and_new_enough() {
        assert_eq!(check(GIVEN, &[VERSION, ID]).await.unwrap(), Check::Ready);
        let five = ("podman --version", 0, "podman version 5.4.2");
        assert_eq!(check(GIVEN, &[five, ID]).await.unwrap(), Check::Ready);
        let old = ("podman --version", 0, "podman version 3.4.4");
        assert_eq!(check(GIVEN, &[old, ID]).await.unwrap(), Check::SystemTooOld);
        assert!(check(GIVEN, &[("podman --version", 127, "")]).await.is_err());
    }

    #[tokio::test]
    async fn the_account_needs_ids_for_the_users_inside() {
        for ids in [["", ""], ["ann:100000:65536\n", GIVEN[1]], [GIVEN[0], ""]] {
            assert_eq!(check(ids, &[VERSION, ID, NO_IDS]).await.unwrap(), Check::Account, "{ids:?}");
        }
        let directory = ("getsubids", 0, "0: anna 100000 65536");
        assert_eq!(check(["", ""], &[VERSION, ID, directory]).await.unwrap(), Check::Ready);
    }

    #[tokio::test]
    async fn what_the_system_forbids_is_told_apart_from_what_is_broken() {
        let refused = ("podman info", 125, "Error: cannot clone: Permission denied");
        assert_eq!(check(GIVEN, &[VERSION, ID, refused]).await.unwrap(), Check::Account);
        let broken = ("podman info", 125, "Error: database disk image is malformed");
        assert!(check(GIVEN, &[VERSION, ID, broken]).await.unwrap_err().to_string().contains("malformed"));
    }

    #[tokio::test]
    async fn the_service_is_held_once_and_comes_back_when_it_dies() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let host = FakeHost::new(&[]);
        let podman = podman(dir.path(), &host);
        fs::create_dir(dir.path().join("run")).unwrap();
        fs::write(&podman.socket, "left by a program that was killed").unwrap();

        podman.start().await.unwrap();
        podman.start().await.unwrap();
        assert!(answers(podman.connect().await.unwrap()).await);
        let service = format!("podman system service --time=0 unix://{}", podman.socket.display());
        assert_eq!(host.said().len(), 1);
        assert_eq!(fs::metadata(dir.path().join("run")).unwrap().permissions().mode() & 0o777, 0o700);

        podman.service.lock().await.as_mut().unwrap().kill().await;
        while podman.ready().await {
            tokio::task::yield_now().await;
        }
        assert!(answers(podman.connect().await.unwrap()).await);
        assert_eq!(host.said(), [service.clone(), service]);

        podman.stop().await.unwrap();
        assert!(!podman.socket.exists());
        assert!(podman.service.lock().await.is_none());
        podman.stop().await.unwrap();
    }

    #[test]
    fn the_folders_show_what_arrived_and_what_is_unpacked() {
        let dir = tempfile::tempdir().unwrap();
        let info = json!({ "store": {
            "graphDriverName": "overlay",
            "graphRoot": dir.path().join("graph"),
            "imageCopyTmpDir": dir.path(),
        }});
        let storage = Storage::new(&info).unwrap();
        assert_eq!(storage.look(), Stored::default());

        let download = dir.path().join("container_images_storage123");
        fs::create_dir_all(&download).unwrap();
        fs::write(download.join("1"), [0; 20]).unwrap();
        fs::write(download.join("2"), [0; 3]).unwrap();
        fs::create_dir_all(dir.path().join("somebody else's")).unwrap();
        fs::create_dir_all(dir.path().join("graph/overlay-layers")).unwrap();
        let layers = json!([
            { "id": "1", "compressed-diff-digest": "sha256:aaaaaaaaaaaaaaaa", "compressed-size": 20 },
            { "id": "2", "compressed-diff-digest": "sha256:bbbbbbbbbbbbbbbb", "flags": { "incomplete": true } },
            { "id": "3", "diff-digest": "sha256:cccccccccccccccc" },
        ]);
        fs::write(dir.path().join("graph/overlay-layers/layers.json"), layers.to_string()).unwrap();
        let stored = storage.look();
        assert_eq!(stored.downloads, [("container_images_storage123".into(), 23)].into());
        assert_eq!(stored.layers, ["aaaaaaaaaaaa".to_owned()].into());

        assert!(Storage::new(&json!({ "store": {} })).is_none());
    }

    #[tokio::test]
    async fn there_may_be_nothing_to_stop() {
        let dir = tempfile::tempdir().unwrap();
        let host = FakeHost::new(&[]);
        let podman = podman(dir.path(), &host);
        podman.stop().await.unwrap();
        podman.remove().await.unwrap();
        assert_eq!(host.said(), [""; 0], "and nothing is started for that");
    }
}
