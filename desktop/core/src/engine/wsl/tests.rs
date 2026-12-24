use std::sync::Mutex as Lock;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::SeqCst};

use tokio::io::{AsyncBufReadExt, BufReader, DuplexStream, duplex};
use tokio::sync::Notify;

use super::*;
use crate::config::Profile;
use crate::host::Running;

#[cfg(target_os = "linux")]
mod live;

/// Windows as a test wants it.
pub struct FakeWindows {
    pub emulated: bool,
    pub build: u32,
    pub services: &'static [&'static str],
    pub hypervisor: bool,
    pub firmware: bool,
    pub restart_noted: bool,
    pub wsl_noted: bool,
    pub package: Option<&'static str>,
}

impl FakeWindows {
    /// Windows 11 whose WSL works.
    pub fn ready() -> Self {
        Self {
            emulated: false,
            build: 26100,
            services: &["vmcompute", "HNS", "vfpext"],
            hypervisor: true,
            // What Windows says about it under a hypervisor.
            firmware: false,
            restart_noted: false,
            wsl_noted: false,
            package: Some("3.0.5.0"),
        }
    }
}

impl Windows for FakeWindows {
    fn emulated(&self) -> bool {
        self.emulated
    }
    fn build(&self) -> u32 {
        self.build
    }
    fn service(&self, name: &str) -> bool {
        self.services.contains(&name)
    }
    fn hypervisor(&self) -> bool {
        self.hypervisor
    }
    fn firmware(&self) -> bool {
        self.firmware
    }
    fn restart_noted(&self) -> bool {
        self.restart_noted
    }
    fn wsl_noted(&self) -> bool {
        self.wsl_noted
    }
    fn package(&self) -> Option<String> {
        self.package.map(Into::into)
    }
    fn distros(&self) -> Vec<Distro> {
        Vec::new()
    }
    fn no_welcome(&self) -> io::Result<()> {
        Ok(())
    }
    fn wsl(&self) -> PathBuf {
        "wsl.exe".into()
    }
    fn sha256(&self, file: &Path) -> io::Result<String> {
        Ok(format!("sum of {}", fs::read_to_string(file)?))
    }
    fn elevate(&self, _args: &str) -> io::Result<u32> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// A computer with WSL: what its registry, its administrator and its `wsl.exe` do in the tests below.
struct Pc {
    home: PathBuf,
    /// `None`: this Windows has no WSL yet.
    wsl: Lock<Option<&'static str>>,
    distros: Lock<Vec<Distro>>,
    /// The engine `current` leads to.
    engine: Lock<String>,
    /// What `wsl.exe` says instead of starting the engine, and how often.
    trouble: Lock<Vec<&'static str>>,
    /// How long the engine takes until it is ready.
    slow: Lock<Duration>,
    elevated: Lock<Option<io::Result<u32>>>,
    works_after: AtomicBool,
    said: Lock<Vec<String>>,
    clock_off: AtomicI64,
    used: AtomicU64,
    /// How often the distribution is still there after it was ended.
    survives: AtomicU32,
    /// A compaction does not come to its end.
    compacts_on: AtomicBool,
    /// Scripts that hold the distribution now.
    running: Arc<AtomicU32>,
    shutdown: Arc<Notify>,
}

const WSL_3: &str = "WSL version: 3.0.5.0\nKernel version: 6.18.1-1\n";

impl Pc {
    fn new(home: &Path) -> Arc<Self> {
        fs::create_dir_all(home.join("app/engine")).unwrap();
        let archive = format!("app/engine/sellerclaw-engine-{}.tar.gz", std::env::consts::ARCH);
        fs::write(home.join(archive), "the archive").unwrap();
        Arc::new(Self {
            home: home.into(),
            wsl: Lock::new(Some(WSL_3)),
            distros: Lock::default(),
            engine: Lock::default(),
            trouble: Lock::default(),
            slow: Lock::default(),
            elevated: Lock::default(),
            works_after: AtomicBool::new(true),
            said: Lock::default(),
            clock_off: AtomicI64::new(0),
            used: AtomicU64::new(0),
            survives: AtomicU32::new(0),
            compacts_on: AtomicBool::new(false),
            running: Arc::default(),
            shutdown: Arc::default(),
        })
    }

    fn engine(self: &Arc<Self>) -> Wsl {
        let mut config = Config::new(Profile::Production, self.home.join("SellerClaw"));
        config.resources = Some(self.home.join("app"));
        Wsl::on(self.clone(), &config, self.clone())
    }

    fn disk(&self) -> PathBuf {
        self.home.join("SellerClaw/engine/ext4.vhdx")
    }

    /// The disk's file, which takes no room for what is not in it.
    fn grow(&self, size: u64) {
        let file = fs::File::options().write(true).open(self.disk()).unwrap();
        if cfg!(windows) {
            let flag =
                std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(self.disk()).output();
            assert!(flag.unwrap().status.success());
        }
        file.set_len(size).unwrap();
    }

    /// What was done since the last question, without what all commands begin with.
    fn said(&self) -> Vec<String> {
        let inside = "-d SellerClaw -u root --cd / --exec ";
        let said = std::mem::take(&mut *self.said.lock().unwrap());
        let asks = ["--version", "--list --running --quiet"];
        said.iter()
            .filter(|line| !asks.contains(&line.as_str()))
            .map(|line| line.replace(inside, "> "))
            .collect()
    }

    fn now(&self) -> i64 {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
        i64::try_from(now).unwrap() + self.clock_off.load(SeqCst)
    }
}

/// `sellerclaw-engine`: it says that it is ready and waits for a line, or for the end of everything.
async fn script(mut end: DuplexStream, slow: Duration, running: Arc<AtomicU32>, shutdown: Arc<Notify>) {
    running.fetch_add(1, SeqCst);
    sleep(slow).await;
    let _ = end.write_all(b"READY\n").await;
    let (mut line, mut input) = (String::new(), BufReader::new(end));
    tokio::select! {
        _ = input.read_line(&mut line) => {}
        () = shutdown.notified() => {}
    }
    running.fetch_sub(1, SeqCst);
}

impl Windows for Pc {
    fn emulated(&self) -> bool {
        false
    }
    fn build(&self) -> u32 {
        26100
    }
    fn service(&self, _name: &str) -> bool {
        self.wsl.lock().unwrap().is_some()
    }
    fn hypervisor(&self) -> bool {
        self.wsl.lock().unwrap().is_some()
    }
    fn firmware(&self) -> bool {
        self.wsl.lock().unwrap().is_none()
    }
    fn restart_noted(&self) -> bool {
        false
    }
    fn wsl_noted(&self) -> bool {
        false
    }
    fn package(&self) -> Option<String> {
        None
    }
    fn distros(&self) -> Vec<Distro> {
        self.distros.lock().unwrap().clone()
    }
    fn no_welcome(&self) -> io::Result<()> {
        self.said.lock().unwrap().push("no welcome".into());
        Ok(())
    }
    fn wsl(&self) -> PathBuf {
        "wsl.exe".into()
    }
    fn sha256(&self, _file: &Path) -> io::Result<String> {
        Ok(PACKAGE.sha256.into())
    }
    fn elevate(&self, args: &str) -> io::Result<u32> {
        self.said.lock().unwrap().push(format!("runas {args}"));
        let answer = self.elevated.lock().unwrap().take().unwrap();
        if matches!(answer, Ok(0)) && self.works_after.load(SeqCst) {
            *self.wsl.lock().unwrap() = Some(WSL_3);
        }
        answer
    }
}

fn answer(code: i32, text: impl Into<Vec<u8>>) -> io::Result<Output> {
    Ok(Output { code: Some(code), stdout: text.into(), stderr: Vec::new() })
}

#[async_trait]
impl Host for Pc {
    async fn run(&self, cmd: Cmd) -> io::Result<Output> {
        assert_eq!(cmd.program, Path::new("wsl.exe"));
        assert!(cmd.env.contains(&("WSL_UTF8".into(), "1".into())));
        let args: Vec<String> = cmd.args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        self.said.lock().unwrap().push(args.join(" "));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match args[..] {
            ["--version"] => match *self.wsl.lock().unwrap() {
                Some(text) => answer(0, text),
                None => answer(50, "The Windows Subsystem for Linux is not installed."),
            },
            ["--import", name, folder, archive, "--version", "2"] => {
                assert_eq!(fs::read(archive).unwrap(), b"the archive");
                assert!(!self.disk().exists(), "WSL does not write over a disk");
                fs::create_dir_all(folder).unwrap();
                fs::write(self.disk(), "").unwrap();
                *self.engine.lock().unwrap() = VERSION.into();
                self.distros.lock().unwrap().push(Distro {
                    name: name.into(),
                    folder: folder.into(),
                    whole: true,
                });
                answer(0, "")
            }
            ["--unregister", _] => {
                self.distros.lock().unwrap().clear();
                let _ = fs::remove_file(self.disk());
                answer(0, "")
            }
            ["--list", "--running", "--quiet"] => {
                let left = self.survives.load(SeqCst);
                self.survives.store(left.saturating_sub(1), SeqCst);
                if left > 0 { answer(0, "Ubuntu\r\nSellerClaw\r\n") } else { answer(0, "") }
            }
            ["--manage", _, "--compact"] if self.compacts_on.load(SeqCst) => std::future::pending().await,
            ["--terminate", _] | ["--manage", _, "--compact"] => answer(0, ""),
            ["-d", "SellerClaw", "-u", "root", "--cd", "/", "--exec", ref command @ ..] => match command {
                ["/usr/bin/readlink", _] if !self.trouble.lock().unwrap().is_empty() => {
                    answer(1, self.trouble.lock().unwrap().pop().unwrap())
                }
                ["/usr/bin/readlink", _] => answer(0, format!("{}\n", self.engine.lock().unwrap())),
                ["/bin/tar", ..] => {
                    assert_eq!(cmd.stdin, b"the archive");
                    answer(0, "")
                }
                [activate] => {
                    assert_eq!(self.running.load(SeqCst), 0, "Docker still runs");
                    let new = activate.strip_prefix("/opt/sellerclaw-engine/").unwrap();
                    *self.engine.lock().unwrap() = new.strip_suffix("/activate").unwrap().into();
                    answer(0, "")
                }
                ["/bin/date", "+%s"] => answer(0, format!("{}\n", self.now())),
                ["/bin/date", "-s", time] => {
                    let time: i64 = time.strip_prefix('@').unwrap().parse().unwrap();
                    self.clock_off.fetch_add(time - self.now(), SeqCst);
                    answer(0, "")
                }
                ["/bin/stat", ..] => answer(0, format!("{} 0 1\n", self.used.load(SeqCst))),
                ["/usr/bin/tail", ..] => answer(0, "no space left on device\n"),
                _ => panic!("{command:?}"),
            },
            _ => panic!("{args:?}"),
        }
    }

    async fn hold(&self, _cmd: Cmd) -> io::Result<Box<dyn Running>> {
        unreachable!("its input would be closed")
    }

    async fn pipe(&self, cmd: Cmd) -> io::Result<Stream> {
        let line = cmd.line();
        let (ours, mut theirs) = duplex(4096);
        if line.ends_with("/current/bin/sellerclaw-engine") {
            self.said.lock().unwrap().push("the engine".into());
            if let Some(trouble) = self.trouble.lock().unwrap().pop() {
                tokio::spawn(async move { theirs.write_all(trouble.as_bytes()).await });
                return Ok(Box::new(ours));
            }
            tokio::spawn(script(
                theirs,
                *self.slow.lock().unwrap(),
                self.running.clone(),
                self.shutdown.clone(),
            ));
        } else {
            assert!(
                line.ends_with("--exec /opt/sellerclaw-engine/current/bin/docker -H unix:///run/sellerclaw/docker.sock system dial-stdio"),
                "{line}"
            );
            assert_eq!(self.running.load(SeqCst), 1, "nobody holds the distribution");
            tokio::spawn(async move {
                let _ = theirs.read(&mut [0; 1024]).await;
                let _ = theirs.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nOK").await;
            });
        }
        Ok(Box::new(ours))
    }
}

const NONE: Progress<'static> = &|_, _| {};

/// A computer on which the engine is installed, and nothing said about it any more.
async fn installed() -> (tempfile::TempDir, Arc<Pc>, Wsl) {
    let home = tempfile::tempdir().unwrap();
    let pc = Pc::new(home.path());
    let engine = pc.engine();
    engine.prepare(NONE).await.unwrap();
    pc.said();
    (home, pc, engine)
}

#[tokio::test]
async fn the_engine_is_imported_once_held_while_it_works_and_ended() {
    let home = tempfile::tempdir().unwrap();
    let pc = Pc::new(home.path());
    let engine = pc.engine();
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    engine.prepare(NONE).await.unwrap();
    let archive = engine.archive.as_ref().unwrap().display().to_string();
    let import = format!("--import SellerClaw {} {archive} --version 2", engine.folder.display());
    assert_eq!(pc.said(), ["no welcome", &import]);
    assert_eq!(engine.check().await.unwrap(), Check::Ready);

    engine.start().await.unwrap();
    engine.start().await.unwrap();
    assert!(answers(engine.connect().await.unwrap()).await);
    assert_eq!(pc.said(), ["the engine", "> /bin/date +%s"]);
    assert_eq!(pc.running.load(SeqCst), 1);
    assert_eq!(engine.disk_used().await, Some(0));

    engine.stop().await.unwrap();
    assert_eq!(pc.running.load(SeqCst), 0, "Docker had the time to stop");
    assert_eq!(pc.said().last().unwrap(), "--terminate SellerClaw");

    // The next start of the program.
    let engine = pc.engine();
    assert_eq!(engine.check().await.unwrap(), Check::Ready);
    engine.prepare(NONE).await.unwrap();
    assert_eq!(pc.said(), ["> /usr/bin/readlink /opt/sellerclaw-engine/current"]);
}

#[tokio::test]
async fn a_new_engine_moves_into_the_living_distribution() {
    let (_home, pc, engine) = installed().await;
    *pc.engine.lock().unwrap() = "1.0.0-1".into();
    fs::write(&engine.stamp, "1.0.0-1").unwrap();
    engine.start().await.unwrap();
    pc.said();
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    engine.prepare(NONE).await.unwrap();
    assert_eq!(
        pc.said(),
        [
            "> /usr/bin/readlink /opt/sellerclaw-engine/current".to_owned(),
            format!("> /bin/tar -xzf - -C / opt/sellerclaw-engine/{VERSION}"),
            format!("> /opt/sellerclaw-engine/{VERSION}/activate"),
            "--terminate SellerClaw".to_owned(),
        ]
    );
    assert_eq!(engine.check().await.unwrap(), Check::Ready);
}

#[tokio::test(start_paused = true)]
async fn a_new_engine_waits_for_the_compaction_that_the_old_program_started() {
    let (_home, pc, engine) = installed().await;
    *pc.engine.lock().unwrap() = "1.0.0-1".into();
    fs::write(&engine.stamp, "1.0.0-1").unwrap();
    let trouble = |trouble: &[&'static str]| *pc.trouble.lock().unwrap() = trouble.to_vec();
    trouble(&["Error code: Wsl/Service/E_ILLEGAL_STATE_CHANGE"; 100]);
    engine.prepare(NONE).await.unwrap();
    assert_eq!(engine.check().await.unwrap(), Check::Ready);

    trouble(&["Error code: Wsl/Service/RPC_S_CALL_FAILED"]);
    assert!(engine.prepare(NONE).await.is_err());
    trouble(&["Error code: Wsl/Service/E_ILLEGAL_STATE_CHANGE"; 10_000]);
    assert!(engine.prepare(NONE).await.is_err(), "not for ever");
}

#[tokio::test]
async fn a_distribution_of_somebody_else_is_left_alone() {
    let (_home, pc, engine) = installed().await;
    pc.distros.lock().unwrap()[0].folder = r"D:\linux\sellerclaw".into();
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    let error = engine.prepare(NONE).await.unwrap_err().to_string();
    assert_eq!(error, r"another WSL distribution is called SellerClaw: D:\linux\sellerclaw");
    engine.remove().await.unwrap();
    assert_eq!(pc.said(), [""; 0]);
    assert_eq!(pc.distros.lock().unwrap().len(), 1);
}

#[test]
fn windows_writes_the_same_folder_in_more_ways_than_one() {
    let home = tempfile::tempdir().unwrap();
    let pc = Pc::new(home.path());
    let mut engine = pc.engine();
    engine.folder = home.path().into();
    fs::write(home.path().join(DISK), "").unwrap();
    let distro = Distro { name: "sellerclaw".into(), folder: home.path().into(), whole: true };
    pc.distros.lock().unwrap().push(distro);
    assert_eq!(engine.here(), Here::Ours);
    assert_eq!(plain(Path::new(r"\\?\C:\Users\Anna")), Path::new(r"C:\Users\Anna"));
    assert_eq!(plain(Path::new(r"\\?\UNC\server\share")), Path::new(r"\\?\UNC\server\share"));
}

#[tokio::test]
async fn an_import_that_was_broken_off_starts_again() {
    let (_home, pc, engine) = installed().await;
    pc.distros.lock().unwrap()[0].whole = false;
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    engine.prepare(NONE).await.unwrap();
    let said = pc.said();
    assert_eq!(said[0], "--unregister SellerClaw");
    assert!(said[2].starts_with("--import "));

    // The computer went off, and only the file was written by then.
    pc.distros.lock().unwrap().clear();
    fs::remove_file(&engine.stamp).unwrap();
    engine.prepare(NONE).await.unwrap();
    assert_eq!(engine.check().await.unwrap(), Check::Ready);

    // The same, but the disk was in use: the agent's data may be in it.
    pc.distros.lock().unwrap().clear();
    let error = engine.prepare(NONE).await.unwrap_err().to_string();
    assert!(error.starts_with("WSL has forgotten the engine's disk: "), "{error}");
    assert!(pc.disk().exists());
}

#[tokio::test]
async fn a_disk_that_somebody_deleted_is_made_anew() {
    let (_home, pc, engine) = installed().await;
    fs::remove_file(pc.disk()).unwrap();
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    engine.prepare(NONE).await.unwrap();
    assert_eq!(pc.said()[0], "--unregister SellerClaw");
    assert_eq!(engine.check().await.unwrap(), Check::Ready);
}

#[tokio::test]
async fn the_engine_comes_back_after_somebody_ended_wsl() {
    let (_home, pc, engine) = installed().await;
    engine.start().await.unwrap();
    pc.said();
    pc.shutdown.notify_waiters();
    while engine.keeper.lock().await.as_ref().unwrap().alive() {
        tokio::task::yield_now().await;
    }
    assert!(answers(engine.connect().await.unwrap()).await);
    assert_eq!(pc.said()[0], "the engine");
    assert_eq!(pc.running.load(SeqCst), 1);
}

/// WSL was ended by its own update on a computer that needs two and a half minutes to come back, and
/// whoever asks for Docker waits one.
async fn slow_and_ended() -> (tempfile::TempDir, Arc<Pc>, Wsl) {
    let (home, pc, engine) = installed().await;
    engine.start().await.unwrap();
    *pc.slow.lock().unwrap() = Duration::from_secs(150);
    pc.shutdown.notify_waiters();
    while engine.keeper.lock().await.as_ref().unwrap().alive() {
        tokio::task::yield_now().await;
    }
    pc.said();
    (home, pc, engine)
}

#[tokio::test(start_paused = true)]
async fn a_slow_computer_gets_its_engine_back_although_nobody_waits_that_long() {
    let (_home, pc, engine) = slow_and_ended().await;
    let mut asked = 1;
    while !matches!(timeout(Duration::from_secs(60), engine.connect()).await, Ok(Ok(_))) {
        asked += 1;
        assert!(asked < 5, "it starts from nothing again and again");
    }
    assert_eq!(asked, 3);
    let starts = pc.said().iter().filter(|line| *line == "the engine").count();
    assert_eq!((starts, pc.running.load(SeqCst)), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn an_engine_that_is_coming_back_does_not_keep_the_program_open() {
    let (_home, pc, engine) = slow_and_ended().await;
    assert!(timeout(Duration::from_secs(10), engine.connect()).await.is_err());
    timeout(Duration::from_secs(1), engine.stop()).await.unwrap().unwrap();
    sleep(Duration::from_secs(200)).await;
    assert_eq!(pc.running.load(SeqCst), 0);
    assert!(engine.connect().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn what_wsl_says_instead_of_starting_is_understood() {
    let (_home, pc, engine) = installed().await;
    let start = |trouble: &[&'static str]| {
        *pc.trouble.lock().unwrap() = trouble.iter().rev().copied().collect();
        engine.start()
    };
    let off = "Error code: Wsl/Service/CreateInstance/CreateVm/HCS/HCS_E_HYPERV_NOT_INSTALLED";
    assert!(matches!(start(&[off]).await, Err(EngineError::NotReady(Check::VirtualizationOff))));

    let busy = "Error code: Wsl/Service/E_ILLEGAL_STATE_CHANGE";
    start(&[busy; 20]).await.unwrap();
    engine.stop().await.unwrap();

    let moment = "Error code: Wsl/Service/RPC_S_CALL_FAILED";
    start(&[moment, moment]).await.unwrap();
    engine.stop().await.unwrap();
    let error = start(&[moment; 3]).await.unwrap_err().to_string();
    assert_eq!(error, format!("the engine: {moment}"));
    let error = start(&[""; 3]).await.unwrap_err().to_string();
    assert_eq!(error, "Docker did not start: no space left on device");
}

#[tokio::test]
async fn a_clock_that_fell_behind_is_set() {
    let (_home, pc, engine) = installed().await;
    pc.clock_off.store(-3600, SeqCst);
    engine.start().await.unwrap();
    assert!(pc.clock_off.load(SeqCst).abs() <= 1);
    assert!(pc.said().last().unwrap().starts_with("> /bin/date -s @"));
    pc.clock_off.store(3, SeqCst);
    engine.wire.set_clock().await.unwrap();
    assert_eq!(pc.said(), ["> /bin/date +%s"], "a moment is not worth it");
}

#[tokio::test(start_paused = true)]
async fn a_disk_full_of_nothing_is_compacted_once() {
    let (_home, pc, engine) = installed().await;
    let compact = "--manage SellerClaw --compact".to_owned();
    let round = async |size, used| {
        engine.start().await.unwrap();
        pc.grow(size);
        pc.used.store(used, SeqCst);
        engine.stop().await.unwrap();
        // It goes on by itself, and the next start waits for it.
        drop(engine.keeper.lock().await);
        let said = pc.said();
        assert_eq!(said.contains(&compact), said.last() == Some(&compact), "only when nothing runs");
        said.contains(&compact)
    };
    assert!(!round(8_000_000_000, 4_000_000_000).await, "what one update leaves");
    assert!(round(12_000_000_000, 4_000_000_000).await);
    assert!(!round(12_000_000_000, 4_000_000_000).await, "it did not get smaller the last time");
    assert!(round(20_000_000_000, 4_000_000_000).await);
    assert!(!round(40_000_000_000, 0).await, "nobody knows how much is used");
    *pc.wsl.lock().unwrap() = Some("WSL version: 2.7.14.0");
    assert!(!round(40_000_000_000, 4_000_000_000).await, "this WSL cannot");
}

#[tokio::test(start_paused = true)]
async fn what_does_not_run_is_stopped_at_once() {
    let home = tempfile::tempdir().unwrap();
    let pc = Pc::new(home.path());
    let engine = pc.engine();
    engine.stop().await.unwrap();
    assert_eq!(pc.said(), [""; 0], "there is no distribution yet");

    engine.prepare(NONE).await.unwrap();
    engine.start().await.unwrap();
    pc.grow(12_000_000_000);
    pc.used.store(4_000_000_000, SeqCst);
    pc.compacts_on.store(true, SeqCst);
    engine.stop().await.unwrap();
    // The owner closes the program while the disk is being compacted, or after a start that waits
    // for the end of it.
    let started = timeout(Duration::from_secs(5), engine.start()).await;
    assert!(started.is_err());
    let leave = async {
        assert!(engine.connect().await.is_err(), "nobody starts it only to stop it");
        engine.stop().await.unwrap();
    };
    timeout(Duration::from_secs(1), leave).await.unwrap();

    pc.distros.lock().unwrap()[0].folder = r"D:\linux\sellerclaw".into();
    pc.said();
    pc.engine().stop().await.unwrap();
    assert_eq!(pc.said(), [""; 0], "it is somebody else's");
}

#[tokio::test]
async fn an_engine_that_a_new_one_waits_for_is_stopped_too() {
    let (_home, pc, engine) = installed().await;
    engine.start().await.unwrap();
    fs::write(&engine.stamp, "1.0.0-1").unwrap();
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    engine.stop().await.unwrap();
    assert_eq!(pc.running.load(SeqCst), 0);

    // The program died, and another copy of it stops what is left.
    engine.start().await.unwrap();
    pc.said();
    pc.engine().stop().await.unwrap();
    assert_eq!(pc.said(), ["--terminate SellerClaw"]);
}

#[tokio::test(start_paused = true)]
async fn it_is_ended_only_when_it_stays_ended() {
    let (_home, pc, engine) = installed().await;
    let end = "--terminate SellerClaw";
    engine.start().await.unwrap();
    pc.said();
    pc.survives.store(2, SeqCst);
    engine.stop().await.unwrap();
    assert_eq!(pc.said().iter().filter(|line| *line == end).count(), 3, "somebody was starting it");

    engine.start().await.unwrap();
    pc.survives.store(u32::MAX, SeqCst);
    assert_eq!(engine.stop().await.unwrap_err().to_string(), "WSL does not end SellerClaw");
    // It is not taken for stopped, and the next try ends it.
    pc.survives.store(0, SeqCst);
    pc.said();
    engine.stop().await.unwrap();
    assert_eq!(pc.said(), [end]);
}

#[tokio::test]
async fn nothing_of_it_stays_behind() {
    let (_home, pc, engine) = installed().await;
    engine.start().await.unwrap();
    engine.remove().await.unwrap();
    assert_eq!(pc.said().last().unwrap(), "--unregister SellerClaw");
    assert_eq!(pc.running.load(SeqCst), 0);
    assert_eq!(fs::read_dir(pc.home.join("SellerClaw")).unwrap().count(), 0);
    engine.remove().await.unwrap();
    assert_eq!(pc.said(), [""; 0]);
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
}

/// A computer without WSL. Microsoft's package is downloaded already.
fn without_wsl(home: &Path) -> (Arc<Pc>, Wsl) {
    let pc = Pc::new(home);
    *pc.wsl.lock().unwrap() = None;
    let engine = pc.engine();
    fs::create_dir_all(&engine.downloads).unwrap();
    fs::write(engine.downloads.join(PACKAGE.name), "the package").unwrap();
    (pc, engine)
}

#[tokio::test]
async fn wsl_is_installed_with_one_question() {
    let home = tempfile::tempdir().unwrap();
    let (pc, engine) = without_wsl(home.path());
    assert_eq!(engine.check().await.unwrap(), Check::Permission);

    *pc.elevated.lock().unwrap() = Some(Err(io::Error::from_raw_os_error(1223)));
    let quiet: Progress<'_> = &|_, _| panic!("nothing is downloaded");
    assert!(matches!(engine.permit(quiet).await, Err(EngineError::Denied)));
    let package = engine.downloads.join(PACKAGE.name);
    assert_eq!(pc.said(), [format!("runas --install-wsl \"{}\"", package.display())]);
    assert!(package.exists(), "the next try needs it");

    *pc.elevated.lock().unwrap() = Some(Ok(0x2001_0652));
    let error = engine.permit(&|_, _| {}).await.unwrap_err().to_string();
    assert_eq!(error, "the installation of WSL ended with 1618");

    *pc.elevated.lock().unwrap() = Some(Ok(3010));
    assert_eq!(engine.permit(&|_, _| {}).await.unwrap(), Check::Restart);
    assert!(!engine.downloads.exists());

    let (pc, engine) = without_wsl(home.path());
    *pc.elevated.lock().unwrap() = Some(Ok(0));
    assert_eq!(engine.permit(&|_, _| {}).await.unwrap(), Check::Prepare);
    pc.said();
    assert_eq!(engine.permit(&|_, _| {}).await.unwrap(), Check::Prepare);
    assert_eq!(pc.said(), [""; 0], "nothing to ask for any more");
}

#[tokio::test]
async fn an_update_of_wsl_is_told_to_whoever_works_in_it() {
    let home = tempfile::tempdir().unwrap();
    let pc = Pc::new(home.path());
    let engine = pc.engine();
    let there = |names: &[&str]| {
        let distro = |name: &&str| Distro { name: (*name).into(), folder: "".into(), whole: true };
        *pc.distros.lock().unwrap() = names.iter().map(distro).collect();
    };
    for (wsl, names, told) in [
        (Some("WSL version: 2.3.26.0\n"), &["docker-desktop"][..], true),
        (Some("WSL version: 2.3.26.0\n"), &["SellerClaw"], false),
        (Some("WSL version: 2.3.26.0\n"), &[], false),
        (Some(WSL_3), &["Ubuntu"], false),
        (None, &[], false),
    ] {
        *pc.wsl.lock().unwrap() = wsl;
        there(names);
        assert_eq!(engine.permit_stops_others().await, told, "{wsl:?} {names:?}");
    }
}

#[tokio::test]
async fn the_question_is_not_asked_again_when_the_answer_did_not_help() {
    let home = tempfile::tempdir().unwrap();
    let (pc, engine) = without_wsl(home.path());
    pc.works_after.store(false, SeqCst);
    *pc.elevated.lock().unwrap() = Some(Ok(0));
    let error = engine.permit(&|_, _| {}).await.unwrap_err().to_string();
    assert!(error.starts_with("WSL is installed and still not there: "), "{error}");
}

#[tokio::test]
async fn an_arm_computer_is_told_before_anything_is_downloaded() {
    let home = tempfile::tempdir().unwrap();
    let config = Config::new(Profile::Production, home.path().into());
    // Its own WSL works: only the engine that this program brings along would not.
    let windows = FakeWindows { emulated: true, ..FakeWindows::ready() };
    let engine = Wsl::on(Arc::new(windows), &config, Pc::new(home.path()));
    for answer in [engine.check().await, engine.permit(&|_, _| {}).await] {
        assert_eq!(answer.unwrap(), Check::OtherProcessor);
    }
}

#[test]
fn the_download_is_told_only_when_it_is_needed() {
    let config = Config::new(Profile::Production, "home".into());
    let home = tempfile::tempdir().unwrap();
    let bytes = |package| {
        let windows = FakeWindows { package, ..FakeWindows::ready() };
        Wsl::on(Arc::new(windows), &config, Pc::new(home.path())).download_bytes()
    };
    assert_eq!(bytes(Some("3.0.5.0")), 0);
    assert_eq!(bytes(Some("2.6.3.0")), 0);
    assert_eq!(bytes(Some("2.4.13.0")), PACKAGE.size);
    assert_eq!(bytes(None), PACKAGE.size);
}

#[test]
fn an_ordinary_start_is_not_the_administrators() {
    assert_eq!(elevated_main(), None);
    let mut config = Config::new(Profile::Production, "home".into());
    let name = |config: &Config| Wsl::new(config, Arc::new(crate::host::RealHost)).wire.distro;
    assert_eq!(name(&config), "SellerClaw");
    config.container = "scdesk-test".into();
    assert_eq!(name(&config), "scdesk-test");
}
