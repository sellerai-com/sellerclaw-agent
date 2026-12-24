//! A Mac and a `limactl` that remember what they were told. The answers were written down from the
//! real one, made by `engine/lima/build-lima.sh`.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener};

use super::*;
use crate::config::Profile;
use crate::host::Running;

const LISTED: &str = r#"{"name":"vm","hostname":"lima-vm","status":"@","dir":"/home/anna/l/vm","vmType":"qemu","arch":"x86_64","cpus":2,"memory":2147483648,"disk":1073741824,"additionalDisks":[{"name":"data","format":true}],"sshLocalPort":35311,"hostAgentPID":289,"driverPID":310}"#;
const WRONG: &str = concat!(
    r#"{"arch":"x86_64","digest":"sha256:01","level":"info","location":"/i","msg":"Attempting to download the image","time":"2026-12-24T12:06:33Z"}"#,
    "\n",
    r#"{"level":"fatal","msg":"failed to download `/i`: expected digest `sha256:01`, got `sha256:02`","time":"2026-12-24T12:06:33Z"}"#,
);
const EXITING: &str = r#"{"level":"fatal","msg":"exiting, status={Running:false Degraded:false Exiting:true Errors:[] SSHLocalPort:0} (hint: see \"/home/anna/l/vm/ha.stderr.log\")","time":"2026-12-24T12:06:33Z"}"#;

/// The machine and its process go on.
const GAVE_UP: &str = r#"{"level":"fatal","msg":"did not receive an event with the `running` status","time":"2026-12-24T12:06:33Z"}"#;

#[derive(Default)]
struct State {
    said: Vec<String>,
    status: Option<&'static str>,
    docker: Option<JoinHandle<()>>,
    /// Requests Docker got, pings aside.
    asked: Vec<String>,
    /// Commands of `limactl` that fail, and with which words.
    fails: Vec<(&'static str, &'static str)>,
    macos: &'static str,
    hypervisor: &'static str,
}

struct Mac {
    home: PathBuf,
    state: Arc<Lock<State>>,
}

impl Mac {
    fn with(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
    }

    /// What `limactl` was told since the last look, the questions aside.
    fn said(&self) -> Vec<String> {
        let said = std::mem::take(&mut self.state.lock().unwrap().said);
        said.into_iter().filter(|line| line != "list --json").collect()
    }

    fn docker(&self) {
        let socket = self.home.join("vm/sock/docker.sock");
        fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(socket).unwrap();
        let state = self.state.clone();
        let docker = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0; 1024];
                let read = stream.read(&mut request).await.unwrap_or_default();
                let request = String::from_utf8_lossy(&request[..read]);
                let line = request.lines().next().unwrap_or_default();
                if !line.contains("/_ping") {
                    state.lock().unwrap().asked.push(line.into());
                }
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nOK").await;
            }
        });
        self.with(|state| state.docker = Some(docker));
    }

    fn unplug(&self) {
        self.with(|state| {
            if let Some(docker) = state.docker.take() {
                docker.abort();
            }
        });
        let _ = fs::remove_file(self.home.join("vm/sock/docker.sock"));
    }
}

fn answer(code: i32, out: &str, err: &str) -> Output {
    Output { code: Some(code), stdout: out.into(), stderr: err.into() }
}

#[async_trait]
impl Host for Mac {
    async fn run(&self, cmd: Cmd) -> io::Result<Output> {
        let args: Vec<_> = cmd.args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        if !cmd.program.ends_with("limactl") {
            let state = self.state.lock().unwrap();
            return Ok(match cmd.line().as_str() {
                "sw_vers -productVersion" => answer(0, state.macos, ""),
                "sysctl -n kern.hv_support" => answer(0, state.hypervisor, ""),
                "sysctl -n hw.memsize" => answer(0, "17179869184\n", ""),
                other => panic!("{other}"),
            });
        }
        assert_eq!(args[..2], ["--tty=false", "--log-format=json"]);
        assert_eq!(cmd.env[0], ("LIMA_HOME".into(), self.home.clone().into()));
        let said = args[2..].join(" ").replace(&*self.home.to_string_lossy(), "~");
        let (failure, status) = {
            let mut state = self.state.lock().unwrap();
            state.said.push(said.clone());
            let failure = state.fails.iter().position(|(start, _)| said.starts_with(start));
            (failure.map(|at| state.fails.remove(at).1), state.status)
        };
        if let Some(words) = failure {
            if words == GAVE_UP {
                self.with(|state| state.status = Some("Running"));
            }
            return match words {
                "hangs" => Err(io::ErrorKind::TimedOut.into()),
                words => Ok(answer(1, "", words)),
            };
        }
        match said.as_str() {
            "list --json" => {
                return Ok(answer(
                    0,
                    &status.map_or(String::new(), |status| LISTED.replace('@', status)),
                    "",
                ));
            }
            "delete -f vm" => {
                self.unplug();
                self.with(|state| state.status = None);
                let _ = fs::remove_dir_all(self.home.join("vm"));
            }
            "disk delete -f data" => {}
            "disk create data --size 40GiB --format raw" => {
                fs::create_dir_all(self.home.join("_disks/data")).unwrap();
                fs::write(self.home.join("_disks/data/datadisk"), "the agent's data").unwrap();
            }
            "create --name vm ~/vm.yaml" => {
                assert_eq!(status, None);
                fs::create_dir_all(self.home.join("vm")).unwrap();
                fs::copy(self.home.join("vm.yaml"), self.home.join("vm/lima.yaml")).unwrap();
                self.with(|state| state.status = Some("Stopped"));
            }
            "start --timeout 300s vm" => {
                self.docker();
                self.with(|state| state.status = Some("Running"));
            }
            "stop vm" | "stop -f vm" => {
                self.unplug();
                self.with(|state| state.status = Some("Stopped"));
            }
            other => panic!("{other}"),
        }
        Ok(answer(0, "", ""))
    }

    async fn hold(&self, _cmd: Cmd) -> io::Result<Box<dyn Running>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    async fn pipe(&self, _cmd: Cmd) -> io::Result<Stream> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The program on a new Mac. The image is downloaded already.
fn lima(dir: &Path) -> (Lima, Arc<Mac>) {
    let mut config = Config::new(Profile::Production, dir.join("home"));
    config.resources = Some(dir.into());
    fs::create_dir_all(dir.join("engine/lima/bin")).unwrap();
    fs::write(dir.join("engine/lima/bin/limactl"), "").unwrap();
    let state = State { macos: "15.2\n", hypervisor: "1\n", ..State::default() };
    let mac = Arc::new(Mac { home: dir.join("home/lima"), state: Arc::new(Lock::new(state)) });
    let mut lima = Lima::new(&config, mac.clone());
    lima.image = Image { url: "http://127.0.0.1:1/engine-1.qcow2".into(), size: 5, sha256: "01".into() };
    bring(&lima);
    (lima, mac)
}

fn bring(lima: &Lima) {
    fs::create_dir_all(&lima.downloads).unwrap();
    fs::write(lima.downloads.join(lima.image.name()), "image").unwrap();
}

fn count(_: u64, _: u64) {}

const MADE: [&str; 3] =
    ["disk delete -f data", "disk create data --size 40GiB --format raw", "create --name vm ~/vm.yaml"];
const START: &str = "start --timeout 300s vm";

#[tokio::test]
async fn an_old_mac_is_told_so_before_anything_is_downloaded() {
    let dir = tempfile::tempdir().unwrap();
    let (lima, mac) = lima(dir.path());
    assert_eq!(lima.check().await.unwrap(), Check::Prepare);
    for (macos, check) in [
        ("26.1", Check::Prepare),
        ("14", Check::Prepare),
        ("13.5", Check::Prepare),
        ("13.4.1", Check::SystemTooOld),
        ("12.7.6", Check::SystemTooOld),
    ] {
        mac.with(|state| state.macos = macos);
        assert_eq!(lima.check().await.unwrap(), check, "{macos}");
    }
    mac.with(|state| (state.macos, state.hypervisor) = ("15.2", "0\n"));
    assert_eq!(lima.check().await.unwrap(), Check::VirtualizationOff);
    mac.with(|state| state.hypervisor = "1\n");
    fs::remove_file(dir.path().join("engine/lima/bin/limactl")).unwrap();
    assert!(lima.check().await.is_err());
}

/// Like the disk image of the program, the system's own volume cannot be written to.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_program_that_was_not_moved_to_applications_is_told_so() {
    let dir = tempfile::tempdir().unwrap();
    let (mut lima, _) = lima(dir.path());
    Arc::get_mut(&mut lima.vm).unwrap().limactl = "/usr/bin/true".into();
    assert_eq!(lima.check().await.unwrap(), Check::Misplaced);
}

#[tokio::test]
async fn the_machine_is_made_once_then_started_and_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let (lima, mac) = lima(dir.path());
    lima.stop().await.unwrap();
    assert!(mac.state.lock().unwrap().said.is_empty(), "there is nothing to stop yet");
    assert!(matches!(lima.start().await, Err(EngineError::NotReady(Check::Prepare))));
    lima.prepare(&count).await.unwrap();
    assert_eq!(mac.said(), MADE);
    assert_eq!(lima.check().await.unwrap(), Check::Ready);
    assert!(!lima.downloads.join("engine-1.qcow2").exists());
    lima.prepare(&count).await.unwrap();
    assert_eq!(mac.said(), [""; 0]);

    assert!(lima.connect().await.is_err());
    lima.start().await.unwrap();
    lima.start().await.unwrap();
    assert_eq!(mac.said(), [START]);
    assert!(answers(lima.connect().await.unwrap()).await);

    lima.stop().await.unwrap();
    lima.stop().await.unwrap();
    assert_eq!(mac.said(), ["stop vm"]);
    assert_eq!(mac.state.lock().unwrap().asked, ["POST /containers/sellerclaw-agent/stop?t=30 HTTP/1.1"]);
    assert!(lima.connect().await.is_err(), "it was stopped on purpose");

    assert!(lima.disk_used().await.unwrap() > 0);
    lima.remove().await.unwrap();
    assert_eq!(mac.said(), ["delete -f vm"]);
    assert!(!lima.vm.home.exists() && !lima.downloads.exists());
    assert_eq!(lima.disk_used().await, None);
    lima.remove().await.unwrap();
    assert_eq!(mac.said(), [""; 0]);
    assert_eq!(lima.check().await.unwrap(), Check::Prepare);
}

#[tokio::test]
async fn a_damaged_download_is_thrown_away() {
    let dir = tempfile::tempdir().unwrap();
    let (lima, mac) = lima(dir.path());
    mac.with(|state| state.fails.push(("create", WRONG)));
    let error = lima.prepare(&count).await.unwrap_err();
    let EngineError::Download(error) = error else { panic!("{error:?}") };
    assert!(error.ends_with("expected digest `sha256:01`, got `sha256:02`"), "{error}");
    assert!(!lima.downloads.join("engine-1.qcow2").exists());
    assert_eq!(lima.check().await.unwrap(), Check::Prepare);

    bring(&lima);
    mac.with(|state| {
        (state.status, state.fails) = (Some("Stopped"), vec![("create", "no space left on device")])
    });
    assert!(matches!(lima.prepare(&count).await, Err(EngineError::Failed(_))));
    assert!(lima.downloads.join("engine-1.qcow2").exists(), "it was not the download");
    mac.said();
    mac.with(|state| state.status = Some("Stopped"));
    lima.prepare(&count).await.unwrap();
    assert_eq!(mac.said(), ["delete -f vm", MADE[2]], "what the failed try left is in the way");
}

#[tokio::test]
async fn a_new_image_replaces_the_system_and_keeps_the_agent() {
    let dir = tempfile::tempdir().unwrap();
    let (mut lima, mac) = lima(dir.path());
    lima.prepare(&count).await.unwrap();
    lima.start().await.unwrap();
    mac.said();

    lima.image =
        Image { url: "http://127.0.0.1:1/engine-2.qcow2".into(), sha256: "02".into(), ..lima.image.clone() };
    bring(&lima);
    assert_eq!(lima.check().await.unwrap(), Check::Prepare);
    // The old machine runs on until then, and the owner may stop it.
    lima.stop().await.unwrap();
    assert_eq!(mac.said(), ["stop vm"]);
    assert_eq!(mac.state.lock().unwrap().asked.len(), 1, "the agent said goodbye");
    lima.vm.up(PATIENCE).await.unwrap();
    mac.said();
    lima.prepare(&count).await.unwrap();
    assert_eq!(mac.said(), ["stop vm", "delete -f vm", MADE[2]]);
    assert_eq!(mac.state.lock().unwrap().asked.len(), 2, "the agent said goodbye");
    assert_eq!(fs::read(lima.vm.home.join("_disks/data/datadisk")).unwrap(), b"the agent's data");
    lima.start().await.unwrap();
    assert_eq!(lima.check().await.unwrap(), Check::Ready);
}

#[tokio::test]
async fn a_machine_of_an_older_program_is_started_again_the_new_way() {
    let dir = tempfile::tempdir().unwrap();
    let (lima, mac) = lima(dir.path());
    lima.prepare(&count).await.unwrap();
    lima.start().await.unwrap();
    fs::write(lima.vm.started_by(), "0").unwrap();
    fs::write(lima.vm.folder().join("lima.yaml"), "old").unwrap();
    mac.said();
    lima.start().await.unwrap();
    assert_eq!(mac.said(), ["stop vm", START]);
    let yaml = fs::read_to_string(lima.vm.folder().join("lima.yaml")).unwrap();
    assert!(yaml.contains("\nvmType: ") && yaml.contains("digest: sha256:01\n"));
}

#[tokio::test(start_paused = true)]
async fn whatever_state_the_machine_is_in_it_runs_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let (lima, mac) = lima(dir.path());
    lima.prepare(&count).await.unwrap();
    lima.vm.up(PATIENCE).await.unwrap();
    mac.said();

    // A crash: `start` repairs it.
    mac.unplug();
    mac.with(|state| state.status = Some("Broken"));
    lima.vm.up(PATIENCE).await.unwrap();
    assert_eq!(mac.said(), [START]);

    // Its process lives, the machine in it does not, and Lima cannot stop it either.
    mac.unplug();
    mac.with(|state| state.fails.push(("stop vm", "hangs")));
    lima.vm.up(PATIENCE).await.unwrap();
    assert_eq!(mac.said(), ["stop vm", "stop -f vm", START]);

    // Lima lost its patience, the machine did not.
    lima.vm.down().await.unwrap();
    mac.with(|state| state.fails.push(("start", GAVE_UP)));
    let late = async {
        sleep(Duration::from_secs(20)).await;
        mac.docker();
    };
    let (up, ()) = tokio::join!(lima.vm.up(PATIENCE), late);
    up.unwrap();
    assert_eq!(mac.said(), ["stop vm", START]);

    // It does not start at all, and nothing half-started stays.
    lima.vm.down().await.unwrap();
    mac.with(|state| state.fails.push(("start", EXITING)));
    let began = Instant::now();
    let error = lima.vm.up(PATIENCE).await.unwrap_err().to_string();
    assert!(error.contains(": exiting, status=") && began.elapsed() < Duration::from_secs(1), "{error}");
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_fell_silent_comes_back_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let (lima, mac) = lima(dir.path());
    lima.prepare(&count).await.unwrap();
    lima.start().await.unwrap();
    mac.said();
    sleep(Duration::from_secs(600)).await;
    assert_eq!(mac.said(), [""; 0]);

    mac.unplug();
    let silent = Instant::now();
    while lima.connect().await.is_err() {
        sleep(Duration::from_secs(1)).await;
    }
    assert!(silent.elapsed() < Duration::from_secs(90), "{:?}", silent.elapsed());
    assert_eq!(mac.said(), ["stop vm", START]);

    lima.stop().await.unwrap();
    mac.said();
    sleep(Duration::from_secs(600)).await;
    assert_eq!(mac.said(), [""; 0], "it was stopped on purpose");
}

#[tokio::test]
async fn the_machine_gets_a_part_of_the_mac_and_nothing_of_its_owner() {
    let dir = tempfile::tempdir().unwrap();
    let (lima, _) = lima(dir.path());
    let yaml = lima.vm.yaml("01", Path::new(r#"/Users/an"na/image"#)).await.unwrap();
    assert!(yaml.contains(r#"- location: "/Users/an\"na/image""#), "{yaml}");
    assert!(yaml.contains("\nmemory: 6144MiB\n") && yaml.contains("hostLoopback: false\n"));
    assert!(yaml.contains("\nmounts: []\n"));
    let filled = yaml.lines().filter(|line| !line.starts_with('#'));
    assert!(!filled.into_iter().any(|line| line.contains('@')), "{yaml}");

    let mut config = Config::new(Profile::Local, dir.path().into());
    assert!(Lima::new(&config, lima.vm.host.clone()).vm.loopback, "the cloud is on this computer");
    config.agent_api_url = "https://api.sellerclaw.ai".into();
    assert!(!Lima::new(&config, lima.vm.host.clone()).vm.loopback);

    for (gib, part) in [(8, 3.2), (4, 3.0), (12, 4.8), (64, 6.0)] {
        #[allow(clippy::cast_precision_loss)]
        let got = share(gib * GIB) as f64 / GIB as f64;
        assert!((got - part).abs() < 0.01, "{gib} GiB: {got}");
    }
}

#[test]
fn the_folder_is_short_enough_for_a_socket() {
    let config = |home: &str| Config::new(Profile::Production, home.into());
    assert_eq!(
        home(&config("/Users/anna/.sellerclaw-desktop")),
        Path::new("/Users/anna/.sellerclaw-desktop/lima")
    );
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("a".repeat(60));
    fs::create_dir(&long).unwrap();
    let uid = owner(dir.path());
    let mut config = config(&long.join(".sellerclaw-desktop").to_string_lossy());
    assert_eq!(home(&config), PathBuf::from(format!("/Users/Shared/.sellerclaw-{uid}")));
    config.container = "check".into();
    assert_eq!(home(&config), PathBuf::from(format!("/Users/Shared/.check-{uid}")));
    let socket = home(&config).join("vm/ssh.sock.1234567890123456");
    assert!(socket.as_os_str().len() < 104);
}

#[test]
fn both_processors_have_an_image() {
    for (arch, pin) in [
        ("aarch64", include_str!("../../../../engine/lima/image-aarch64.json")),
        ("x86_64", include_str!("../../../../engine/lima/image-x86_64.json")),
    ] {
        let image: Image = serde_json::from_str(pin).unwrap();
        assert!(image.name().ends_with(&format!("-{arch}.qcow2")) && image.url.starts_with("https://"));
        assert!(image.size > 100_000_000 && image.sha256.len() == 64);
    }
    assert!(Image::pinned().url.contains(std::env::consts::ARCH));
}

/// Sends the file in pieces: each connection breaks off after `piece` bytes.
async fn server(file: &'static [u8], piece: usize, ranges: bool) -> (String, Arc<Lock<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/engine.qcow2", listener.local_addr().unwrap());
    let asked = Arc::new(Lock::new(Vec::new()));
    let log = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0; 1024];
            let read = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..read]).to_lowercase();
            let range = request.lines().find_map(|line| line.strip_prefix("range: bytes=")).unwrap();
            log.lock().unwrap().push(range.into());
            let from: usize = range.trim_end_matches('-').parse().unwrap();
            let (status, rest) =
                if ranges { ("206 Partial Content", &file[from..]) } else { ("200 OK", file) };
            let head = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n", rest.len());
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&rest[..rest.len().min(piece)]).await;
        }
    });
    (url, asked)
}

#[tokio::test]
async fn a_download_goes_on_where_it_broke_off() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("engine.qcow2");
    let (url, asked) = server(b"0123456789", 4, true).await;
    let image = Image { url, size: 10, sha256: String::new() };
    let seen = Lock::new(Vec::new());
    image.fetch(&file, &|done, total| seen.lock().unwrap().push((done, total))).await.unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"0123456789");
    assert_eq!(*asked.lock().unwrap(), ["0-", "4-", "8-"]);
    let seen = seen.into_inner().unwrap();
    assert!(seen.is_sorted() && seen.first() == Some(&(0, 10)) && seen.last() == Some(&(10, 10)));
    image.fetch(&file, &count).await.unwrap();
    assert_eq!(asked.lock().unwrap().len(), 3, "it is there already");
}

#[tokio::test]
async fn a_server_may_begin_from_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("engine.qcow2");
    fs::write(dir.path().join("engine.part"), "0123").unwrap();
    let (url, asked) = server(b"0123456789", 10, false).await;
    Image { url, size: 10, sha256: String::new() }.fetch(&file, &count).await.unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"0123456789");
    assert_eq!(*asked.lock().unwrap(), ["4-"]);
}

#[tokio::test]
async fn without_a_connection_the_download_says_so() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("engine.part"), "0123").unwrap();
    let image = Image { url: "http://127.0.0.1:1/engine.qcow2".into(), size: 10, sha256: String::new() };
    let error = image.fetch(&dir.path().join("engine.qcow2"), &count).await.unwrap_err();
    let EngineError::Download(error) = error else { panic!("{error:?}") };
    assert!(error.contains("refused"), "{error}");
    assert_eq!(fs::read(dir.path().join("engine.part")).unwrap(), b"0123");
}
