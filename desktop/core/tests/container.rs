//! The agent's container: that it is the one `install.sh` makes, and that nothing which goes wrong on
//! the way leaves the owner without an agent. The engine here is pretended; `live` at the end talks
//! to a real one, and only when asked: `cargo test --test container -- --ignored`.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::{self, Read};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sellerclaw_desktop_core::agent::{Agent, AgentError, ChatgptEvent, Condition, Here, Pause, Thinking};
use sellerclaw_desktop_core::cloud::Account;
use sellerclaw_desktop_core::config::{CONTROL_PORT, Config, Profile, STOP_TIMEOUT_S};
use sellerclaw_desktop_core::container::{ContainerAgent, Ports, spec};
use sellerclaw_desktop_core::engine::{Check, Engine, EngineError, EngineKind, Progress};
use sellerclaw_desktop_core::host::Stream;
use sellerclaw_desktop_core::view::{Busy, Happening, Phase, Plan};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

// ---- the same container as the command makes ----

/// The arguments of `docker run` in `install.sh`, its variables filled in as for `config`.
fn installer_arguments(config: &Config) -> Vec<String> {
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../install.sh")).unwrap();
    let mut variables: HashMap<&str, String> = script
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| name.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
        .map(|(name, value)| {
            // NAME="${SOMETHING:-default}" or NAME=value
            let value = value.trim_matches('"');
            let default = value.strip_prefix("${").and_then(|rest| rest.split_once(":-"));
            (name, default.map_or(value, |(_, default)| default.trim_end_matches('}')).to_owned())
        })
        .collect();
    variables.insert("API_URL", config.agent_api_url.clone());
    variables.insert("WEB_URL", config.web_url.clone());
    variables.insert("IMAGE", config.image.clone());

    let run = script.split_once("set -- run -d").unwrap().1.split_once("\n    if ").unwrap().0;
    let run = run.replace("\\\n", " ");
    let mut words: Vec<String> =
        run.split_whitespace().map(|word| word.trim_matches('"').to_owned()).collect();
    for word in &mut words {
        // Longer names first: `$API_URL` is not `$API` and a rest.
        let mut names: Vec<_> = variables.keys().copied().collect();
        names.sort_by_key(|name| std::cmp::Reverse(name.len()));
        for name in names {
            *word = word.replace(&format!("${name}"), &variables[name]);
        }
        assert!(!word.contains('$'), "a variable this test does not know: {word}");
    }
    words
}

#[test]
fn the_container_is_the_one_install_sh_makes() {
    let config = Config::new(Profile::Production, "/nowhere".into());
    let mut arguments = installer_arguments(&config).into_iter();
    let mut wanted = json!({ "Env": [], "ExposedPorts": {}, "HostConfig": { "PortBindings": {} } });
    let host = |wanted: &mut Value, name: &str, value: Value| wanted["HostConfig"][name] = value;
    while let Some(word) = arguments.next() {
        if !word.starts_with('-') {
            wanted["Image"] = json!(word);
            assert_eq!(arguments.next(), None, "a command after the image");
            break;
        }
        let value = arguments.next().unwrap();
        match word.as_str() {
            "--name" => assert_eq!(value, config.container),
            "--restart" => host(&mut wanted, "RestartPolicy", json!({ "Name": value })),
            "-v" => host(&mut wanted, "Binds", json!([value])),
            "--add-host" => host(&mut wanted, "ExtraHosts", json!([value])),
            "-e" => wanted["Env"].as_array_mut().unwrap().push(json!(value)),
            "-p" => {
                let parts: Vec<&str> = value.split(':').collect();
                let inside = format!("{}/tcp", parts[2]);
                wanted["HostConfig"]["PortBindings"][&inside] =
                    json!([{ "HostIp": parts[0], "HostPort": parts[1] }]);
                wanted["ExposedPorts"][&inside] = json!({});
            }
            other => panic!("install.sh got a new argument: {other} {value}"),
        }
    }
    assert_eq!(spec(&config, &config.image, Ports { control: 8001, view: 6080 }), wanted);
}

#[test]
fn it_gets_as_much_time_as_install_sh_gives() {
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../install.sh")).unwrap();
    assert!(script.contains(&format!("\nSTOP_TIMEOUT_S={STOP_TIMEOUT_S}\n")));
    let health = sellerclaw_desktop_core::config::HEALTH_TIMEOUT_S;
    assert!(script.contains(&format!("\nHEALTH_TIMEOUT_S={health}\n")));
}

// ---- a pretended engine with a pretended agent ----

#[derive(Default)]
struct World {
    /// What changed anything, in order.
    log: Vec<String>,
    /// Names and the image each leads to.
    tags: BTreeMap<String, String>,
    images: BTreeSet<String>,
    /// What the registry has under the tag now, and how the next downloads fail.
    newest: String,
    pulls: VecDeque<String>,
    /// Versions that end at once.
    broken: BTreeSet<String>,
    containers: BTreeMap<String, Held>,
    files: HashMap<String, Value>,
    /// The archives that were unpacked into the container.
    unpacked: Vec<Vec<u8>>,
    /// The agent's answers by `METHOD /path`; the last one stays.
    answers: HashMap<String, VecDeque<(u16, Value)>>,
    /// The health of some versions, one after another; the others answer as above.
    health: HashMap<String, VecDeque<(u16, Value)>>,
    /// What the agent was asked, except its health.
    asked: Vec<(String, Value)>,
    key: String,
    /// What the command of a sign-in prints, and whether it then waits for its input to end.
    prints: String,
    waits: bool,
    /// It does not care that its input has ended.
    stubborn: bool,
    /// The program's own folder.
    home: Option<tempfile::TempDir>,
    podman: bool,
    /// How long the engine says nothing in the middle of the next download.
    silent: Option<Duration>,
    /// The bytes of a download that are more than a few.
    brings: u64,
}

struct Held {
    image: String,
    spec: Value,
    server: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(server) = &self.server {
            server.abort();
        }
    }
}

type Shared = Arc<Mutex<World>>;

struct Pretended(Shared);

#[async_trait]
impl Engine for Pretended {
    fn kind(&self) -> EngineKind {
        if self.0.lock().unwrap().podman { EngineKind::Podman } else { EngineKind::Docker }
    }

    async fn check(&self) -> Result<Check, EngineError> {
        Ok(Check::Ready)
    }

    async fn prepare(&self, _: Progress<'_>) -> Result<(), EngineError> {
        Ok(())
    }

    async fn start(&self) -> Result<(), EngineError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), EngineError> {
        Ok(())
    }

    async fn remove(&self) -> Result<(), EngineError> {
        Ok(())
    }

    async fn connect(&self) -> io::Result<Stream> {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve_engine(theirs, self.0.clone()));
        Ok(Box::new(ours))
    }
}

struct Asked {
    line: String,
    head: String,
    body: Vec<u8>,
}

async fn hear(stream: &mut (impl AsyncRead + Unpin)) -> Option<Asked> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.ok()?);
    }
    let head = String::from_utf8(head).unwrap();
    let length = head
        .to_lowercase()
        .lines()
        .find_map(|line| Some(line.strip_prefix("content-length: ")?.parse().unwrap()));
    let mut body = vec![0; length.unwrap_or(0)];
    stream.read_exact(&mut body).await.ok()?;
    let line = head.lines().next().unwrap().trim_end_matches(" HTTP/1.1").to_owned();
    Some(Asked { line, head, body })
}

async fn say(stream: &mut (impl AsyncWrite + Unpin), status: u16, body: &[u8]) {
    let head = format!("HTTP/1.1 {status} So\r\nApi-Version: 1.41\r\nContent-Length: {}\r\n\r\n", body.len());
    let head = if status == 204 || status == 304 { format!("HTTP/1.1 {status} So\r\n\r\n") } else { head };
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
}

async fn serve_engine(mut stream: tokio::io::DuplexStream, world: Shared) {
    let Some(asked) = hear(&mut stream).await else { return };
    let line = asked.line.replace("/v1.41", "");
    if line.starts_with("POST /exec/sign-in/start") {
        let (prints, waits) = {
            let world = world.lock().unwrap();
            (world.prints.clone(), world.waits)
        };
        stream
            .write_all(b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n")
            .await
            .unwrap();
        let mut frame = vec![1, 0, 0, 0];
        frame.extend_from_slice(&u32::try_from(prints.len()).unwrap().to_be_bytes());
        frame.extend_from_slice(prints.as_bytes());
        stream.write_all(&frame).await.unwrap();
        if waits {
            let mut typed = String::new();
            stream.read_to_string(&mut typed).await.unwrap();
            world.lock().unwrap().log.push(format!("typed {}", typed.trim()));
            if world.lock().unwrap().stubborn {
                std::future::pending::<()>().await;
            }
        }
        return;
    }
    if line == "POST /containers/agent/start" && !world.lock().unwrap().containers.contains_key("agent") {
        return say(&mut stream, 404, b"{}").await;
    }
    if let Some(name) = line.strip_prefix("POST /containers/").and_then(|rest| rest.strip_suffix("/start")) {
        let (status, body) = start(name, &world).await;
        return say(&mut stream, status, body.to_string().as_bytes()).await;
    }
    let (status, body) = answer(&line, &asked.body, &mut world.lock().unwrap());
    let silent =
        if line.starts_with("POST /images/create") { world.lock().unwrap().silent.take() } else { None };
    if let Some(silent) = silent {
        let head = format!("HTTP/1.1 200 So\r\nContent-Length: {}\r\n\r\n", body.len());
        let (first, rest) = body.split_at(body.iter().position(|byte| *byte == b'\n').unwrap() + 1);
        let _ = stream.write_all(&[head.as_bytes(), first].concat()).await;
        tokio::time::sleep(silent).await;
        let _ = stream.write_all(rest).await;
        return;
    }
    say(&mut stream, status, &body).await;
}

async fn start(name: &str, world: &Shared) -> (u16, Value) {
    let (port, image) = {
        let world = world.lock().unwrap();
        let held = &world.containers[name];
        if held.server.is_some() {
            return (304, Value::Null);
        }
        let port = &held.spec["HostConfig"]["PortBindings"]["8001/tcp"][0]["HostPort"];
        (port.as_str().unwrap().to_owned(), held.image.clone())
    };
    let Ok(listener) = TcpListener::bind(format!("127.0.0.1:{port}")).await else {
        return (
            500,
            json!({ "message": format!("rootlessport listen tcp 127.0.0.1:{port}: bind: address already in use") }),
        );
    };
    let (agent, version) = (world.clone(), image.clone());
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (agent, version) = (agent.clone(), version.clone());
            tokio::spawn(async move { serve_agent(&mut stream, &agent, &version).await });
        }
    });
    let mut world = world.lock().unwrap();
    world.log.push(format!("start {name}"));
    let broken = world.broken.contains(&image);
    if broken {
        server.abort();
    } else {
        world.containers.get_mut(name).unwrap().server = Some(server);
    }
    (204, Value::Null)
}

async fn serve_agent(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), world: &Shared, version: &str) {
    let Some(asked) = hear(stream).await else { return };
    let (status, body) = {
        let mut world = world.lock().unwrap();
        let allowed =
            asked.line == "GET /health" || asked.head.contains(&format!("Bearer {}\r\n", world.key));
        if asked.line != "GET /health" {
            world.asked.push((asked.line.clone(), serde_json::from_slice(&asked.body).unwrap_or_default()));
        }
        let world = &mut *world;
        let answers = match world.health.get_mut(version) {
            Some(health) if asked.line == "GET /health" => Some(health),
            _ => world.answers.get_mut(&asked.line),
        };
        match answers {
            _ if !allowed => (401, json!({ "detail": "unauthorized" })),
            Some(answers) if answers.len() > 1 => answers.pop_front().unwrap(),
            Some(answers) => answers[0].clone(),
            None => (404, json!({ "detail": "Not Found" })),
        }
    };
    say(stream, status, body.to_string().as_bytes()).await;
}

fn answer(line: &str, body: &[u8], world: &mut World) -> (u16, Vec<u8>) {
    let not_found = (404, br#"{"message":"no such thing"}"#.to_vec());
    let ok = |value: Value| (200, value.to_string().into_bytes());
    let (path, query) = line.split_once('?').unwrap_or((line, ""));
    let words: Vec<&str> = path.split(['/', ' ']).filter(|word| !word.is_empty()).collect();
    match words[..] {
        ["GET", "_ping"] => (200, b"OK".to_vec()),
        ["GET", "version"] => ok(json!({ "Arch": "amd64" })),
        ["GET", "v4.0.0", "libpod", "info"] => not_found,
        ["POST", "images", "create"] => {
            if let Some(error) = world.pulls.pop_front() {
                world.log.push("pull fails".into());
                return ok(json!({ "error": error, "errorDetail": { "message": error } }));
            }
            world.log.push("pull".into());
            let newest = world.newest.clone();
            world.images.insert(newest.clone());
            world.tags.insert("agent-image:latest".into(), newest);
            let said = |status: &str, done: u64| json!({ "id": "aaaaaaaaaaaa", "status": status, "progressDetail": { "current": done, "total": 9 } });
            let lines = [
                said("Downloading", world.brings.max(4)),
                said("Download complete", 0),
                said("Extracting", 5),
                said("Pull complete", 0),
            ];
            (200, lines.map(|line| format!("{line}\r\n")).concat().into_bytes())
        }
        ["GET", "images", name, "json"] => {
            let id = world.tags.get(name).cloned().unwrap_or(name.to_owned());
            if !world.images.contains(&id) {
                return not_found;
            }
            let tags: Vec<&String> =
                world.tags.iter().filter(|(_, to)| **to == id).map(|(tag, _)| tag).collect();
            ok(json!({ "Id": id, "Size": 100, "RepoTags": tags }))
        }
        ["DELETE", "images", name] => {
            let id = world.tags.remove(name).unwrap_or(name.to_owned());
            if world.containers.values().any(|held| held.image == id) {
                return (409, br#"{"message":"image is in use"}"#.to_vec());
            }
            world.images.remove(&id);
            world.log.push(format!("delete image {id}"));
            ok(json!([]))
        }
        ["POST", "containers", "create"] => {
            let name = query.trim_start_matches("name=").to_owned();
            let spec: Value = serde_json::from_slice(body).unwrap();
            let image = spec["Image"].as_str().unwrap();
            let image = world.tags.get(image).cloned().unwrap_or(image.to_owned());
            assert!(world.images.contains(&image) && !world.containers.contains_key(&name));
            world.log.push(format!("create {name} of {image}"));
            world.containers.insert(name, Held { image, spec, server: None });
            (201, br#"{"Id":"1"}"#.to_vec())
        }
        ["GET", "containers", name, "json"] => {
            let Some(held) = world.containers.get(name) else { return not_found };
            ok(json!({
                "Image": held.image,
                "State": { "Running": held.server.is_some(), "ExitCode": 3 },
                "HostConfig": held.spec["HostConfig"],
            }))
        }
        ["POST", "containers", name, "stop"] => {
            let Some(held) = world.containers.get_mut(name) else { return not_found };
            let Some(server) = held.server.take() else { return (304, Vec::new()) };
            server.abort();
            world.log.push(format!("stop {name} {query}"));
            (204, Vec::new())
        }
        ["POST", "containers", name, "rename"] => {
            let held = world.containers.remove(name).unwrap();
            let new = query.trim_start_matches("name=").to_owned();
            world.log.push(format!("rename {name} {new}"));
            world.containers.insert(new, held);
            (204, Vec::new())
        }
        ["DELETE", "containers", name] => {
            if world.containers.remove(name).is_none() {
                return not_found;
            }
            world.log.push(format!("remove {name}"));
            (204, Vec::new())
        }
        ["DELETE", "volumes", name] => {
            world.log.push(format!("delete volume {name}"));
            (204, Vec::new())
        }
        ["GET", "containers", _, "archive"] => {
            let file = query.trim_start_matches("path=/data/");
            let Some(content) = world.files.get(file) else { return not_found };
            let content = content.to_string();
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            let mut archive = tar::Builder::new(Vec::new());
            archive.append_data(&mut header, file, content.as_bytes()).unwrap();
            (200, archive.into_inner().unwrap())
        }
        ["PUT", "containers", _, "archive"] => {
            world.log.push(format!("unpack {query}"));
            world.unpacked.push(body.to_vec());
            (200, Vec::new())
        }
        ["POST", "containers", _, "exec"] => {
            let spec: Value = serde_json::from_slice(body).unwrap();
            let cmd: Vec<&str> =
                spec["Cmd"].as_array().unwrap().iter().map(|word| word.as_str().unwrap()).collect();
            world.log.push(format!("exec {} as {}", cmd.join(" "), spec["User"].as_str().unwrap()));
            if cmd[0] == "pkill" {
                // Nobody waits any more, and it says nothing itself.
                (world.waits, world.stubborn) = (false, false);
                world.prints.clear();
            }
            (201, br#"{"Id":"sign-in"}"#.to_vec())
        }
        ["GET", "exec", "sign-in", "json"] => ok(json!({ "Running": false, "ExitCode": 1 })),
        _ => panic!("a call this test does not know: {line}"),
    }
}

/// OpenClaw as the agent sees it, on a day when everything else is well.
fn openclaw(status: &str, process: Option<&str>) -> (u16, Value) {
    let mut health = healthy();
    health["openclaw"] = json!({ "status": status, "error": null, "container_id": process });
    (200, health)
}

fn healthy() -> Value {
    json!({
        "status": "healthy",
        "tasks": { "ping_loop": {
            "last_success_at": chrono::Utc::now().to_rfc3339(), "consecutive_errors": 0, "last_error_code": null,
        } },
        "openclaw": { "status": "running", "error": null },
        "session": { "connected": true, "signed_in": true },
        "last_command": null,
    })
}

/// A paused clock jumps to the next timer as soon as the test has nothing to do, and an answer on its
/// way over the loopback counts as nothing: macOS brings it a moment later, and a minute of waiting is
/// over at once. A thread at work holds the clock, so every second of it leaves the network real time.
fn pace() {
    tokio::spawn(async {
        loop {
            let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(5))).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

/// Nothing installed; the registry has version `v1`.
fn world() -> (ContainerAgent, Shared) {
    pace();
    // Tests run side by side: with the usual port taken, each gets one of its own.
    static USUAL: OnceLock<io::Result<std::net::TcpListener>> = OnceLock::new();
    let _ = USUAL.get_or_init(|| std::net::TcpListener::bind(("127.0.0.1", CONTROL_PORT)));
    let home = tempfile::tempdir().unwrap();
    let world = World { newest: "v1".into(), key: "k1".into(), home: Some(home), ..World::default() };
    let world = Arc::new(Mutex::new(world));
    {
        let mut world = world.lock().unwrap();
        world.files.insert("secrets.json".into(), json!({ "local_api_key": "k1" }));
        world.answers.insert("GET /health".into(), [(200, healthy())].into());
    }
    (opened(&world), world)
}

/// The program, opened for the first time or again.
fn opened(world: &Shared) -> ContainerAgent {
    let home = world.lock().unwrap().home.as_ref().unwrap().path().to_owned();
    let mut config = Config::new(Profile::Production, home);
    // No registry in the name: nothing here goes to the network.
    config.image = "agent-image:latest".into();
    config.container = "agent".into();
    config.volume = "agent-data".into();
    ContainerAgent::new(&config, Arc::new(Pretended(world.clone())))
}

/// Version `v1` works, `v2` is downloaded beside it.
async fn with_update() -> (ContainerAgent, Shared) {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    assert!(!agent.fetch_update().await.unwrap());
    world.lock().unwrap().newest = "v2".into();
    assert!(agent.fetch_update().await.unwrap());
    world.lock().unwrap().log.clear();
    (agent, world)
}

impl World {
    fn answer(&mut self, line: &str, status: u16, body: Value) {
        self.answers.insert(line.into(), [(status, body)].into());
    }

    /// The version in the agent's place, and does it run?
    fn agent(&self) -> (&str, bool) {
        let held = &self.containers["agent"];
        (&held.image, held.server.is_some())
    }

    fn names(&self) -> Vec<&str> {
        self.containers.keys().map(String::as_str).collect()
    }
}

const ASIDE: &str = "agent-before-update";

fn agent_port(world: &Shared) -> u16 {
    let world = world.lock().unwrap();
    let port = &world.containers["agent"].spec["HostConfig"]["PortBindings"]["8001/tcp"][0]["HostPort"];
    port.as_str().unwrap().parse().unwrap()
}

// ---- installing, starting ----

#[tokio::test]
async fn installs_from_nothing_and_then_has_nothing_left_to_do() {
    let (agent, world) = world();
    assert_eq!(agent.look().await.unwrap(), Here::Nothing);
    assert_eq!(agent.condition().await, Condition::Silent);

    let heard = Mutex::new(Vec::new());
    agent.install(&|phase, done, total| heard.lock().unwrap().push((phase, done, total))).await.unwrap();
    let heard = heard.into_inner().unwrap();
    assert_eq!(
        heard,
        [(Phase::Download, 0, 0), (Phase::Download, 4, 9), (Phase::Unpack, 5, 9), (Phase::Start, 0, 0)]
    );
    assert_eq!(world.lock().unwrap().log, ["pull", "create agent of v1", "start agent"]);
    assert_eq!(agent.look().await.unwrap(), Here::Running);
    assert_eq!(agent.condition().await, Condition::Working);

    agent.install(&|_, _, _| {}).await.unwrap();
    assert_eq!(world.lock().unwrap().log.len(), 3);

    agent.stop().await.unwrap();
    assert_eq!(agent.look().await.unwrap(), Here::Stopped);
    agent.install(&|_, _, _| {}).await.unwrap();
    assert_eq!(world.lock().unwrap().log[3..], ["stop agent t=30", "start agent"]);
}

#[tokio::test]
async fn a_broken_download_is_tried_again_and_a_full_disk_is_not() {
    let (agent, world) = world();
    world.lock().unwrap().pulls = ["unexpected EOF".into()].into();
    agent.install(&|_, _, _| {}).await.unwrap();
    assert_eq!(world.lock().unwrap().log[..2], ["pull fails", "pull"]);

    let (agent, world) = self::world();
    world.lock().unwrap().pulls = ["write /x: no space left on device".into()].into();
    assert!(matches!(agent.install(&|_, _, _| {}).await, Err(AgentError::NoSpace)));
    assert_eq!(world.lock().unwrap().log, ["pull fails"]);
}

#[tokio::test(start_paused = true)]
async fn a_silent_download_is_started_again_but_podman_may_be_unpacking() {
    let pulls = async |podman: bool, minutes: u64| {
        let (_, world) = world();
        world.lock().unwrap().podman = podman;
        world.lock().unwrap().silent = Some(Duration::from_secs(60 * minutes));
        opened(&world).install(&|_, _, _| {}).await.unwrap();
        world.lock().unwrap().log.iter().filter(|did| *did == "pull").count()
    };
    assert_eq!((pulls(false, 1).await, pulls(false, 3).await), (1, 2));
    assert_eq!((pulls(true, 10).await, pulls(true, 20).await), (1, 2));
}

#[tokio::test]
async fn a_downloaded_image_is_enough_without_the_registry() {
    let (agent, world) = world();
    {
        let mut world = world.lock().unwrap();
        world.images.insert("v0".into());
        world.tags.insert("agent-image:latest".into(), "v0".into());
        world.pulls = ["no route to host".into()].into();
    }
    agent.install(&|_, _, _| {}).await.unwrap();
    assert_eq!(world.lock().unwrap().log, ["pull fails", "create agent of v0", "start agent"]);
}

#[tokio::test]
async fn a_port_taken_while_the_agent_was_stopped_is_changed() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    let before = agent_port(&world);
    agent.stop().await.unwrap();
    let _somebody = TcpListener::bind(("127.0.0.1", before)).await.unwrap();
    agent.start().await.unwrap();
    assert_ne!(agent_port(&world), before);
    assert_eq!(agent.condition().await, Condition::Working);
    let world = world.lock().unwrap();
    assert_eq!(world.names(), ["agent"]);
    assert!(world.images.contains("v1"));
}

// ---- updating ----

/// The details, opened right after an update, said that one more was on its way.
#[tokio::test(start_paused = true)]
async fn nothing_is_arriving_once_a_download_is_over() {
    let (agent, world) = world();
    world.lock().unwrap().brings = 2_000_000;
    agent.install(&|_, _, _| {}).await.unwrap();
    assert!(!agent.fetching(), "the installation is over");

    world.lock().unwrap().newest = "v2".into();
    world.lock().unwrap().silent = Some(Duration::from_secs(60));
    let halfway = tokio::time::timeout(Duration::from_secs(50), async {
        while !agent.fetching() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    let (found, halfway) = tokio::join!(agent.fetch_update(), halfway);
    assert!(found.unwrap());
    halfway.expect("the new version is on its way");
    assert!(!agent.fetching(), "the new version is here");
}

#[tokio::test]
async fn an_update_leaves_one_container_and_one_image() {
    let (agent, world) = with_update().await;
    agent.update().await.unwrap();
    assert_eq!(
        world.lock().unwrap().log,
        [
            "stop agent t=30",
            "rename agent agent-before-update",
            "create agent of v2",
            "start agent",
            "remove agent-before-update",
            "delete image v1",
        ]
    );
    assert_eq!(agent.condition().await, Condition::Working);
    assert!(!agent.fetch_update().await.unwrap());
}

#[tokio::test]
async fn a_version_that_does_not_start_gives_way_to_the_old_one_and_is_not_tried_again() {
    let (agent, world) = with_update().await;
    world.lock().unwrap().broken.insert("v2".into());
    assert!(matches!(agent.update().await, Err(AgentError::NotStarted(_))));
    {
        let world = world.lock().unwrap();
        assert_eq!(world.names(), ["agent"]);
        assert_eq!(world.containers["agent"].image, "v1");
    }
    assert_eq!(agent.condition().await, Condition::Working);
    assert!(!agent.fetch_update().await.unwrap());

    // The next version comes, and the broken one takes no space any more.
    world.lock().unwrap().newest = "v3".into();
    assert!(agent.fetch_update().await.unwrap());
    assert_eq!(world.lock().unwrap().images, BTreeSet::from(["v1".into(), "v3".into()]));
}

/// The program was killed right after the old container was moved aside.
#[tokio::test]
async fn an_update_cut_off_before_the_new_container_is_undone() {
    let (agent, world) = with_update().await;
    agent.stop().await.unwrap();
    let held = world.lock().unwrap().containers.remove("agent").unwrap();
    world.lock().unwrap().containers.insert(ASIDE.into(), held);

    assert_eq!(agent.look().await.unwrap(), Here::Stopped);
    assert_eq!(world.lock().unwrap().names(), ["agent"]);
    agent.start().await.unwrap();
    assert_eq!(agent.condition().await, Condition::Working);
}

/// The program was killed while the new container was starting.
#[tokio::test]
async fn an_update_cut_off_halfway_ends_with_the_container_that_works() {
    for (broken, stays, goes) in [(false, "v2", "v1"), (true, "v1", "v2")] {
        let (agent, world) = with_update().await;
        agent.stop().await.unwrap();
        {
            let mut world = world.lock().unwrap();
            let old = world.containers.remove("agent").unwrap();
            let new = Held { image: "v2".into(), spec: old.spec.clone(), server: None };
            world.containers.insert(ASIDE.into(), old);
            world.containers.insert("agent".into(), new);
            if broken {
                world.broken.insert("v2".into());
            }
        }
        agent.start().await.unwrap();
        let world = world.lock().unwrap();
        assert_eq!(world.names(), ["agent"]);
        assert_eq!(world.containers["agent"].image, stays);
        assert!(world.containers["agent"].server.is_some());
        assert_eq!(world.images.contains(goes), broken, "the new image stays under its tag");
    }
}

#[tokio::test]
async fn the_agent_tells_what_it_is_doing_and_an_older_one_does_not() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    assert_eq!(agent.condition().await, Condition::Working);
    assert_eq!(agent.doing().await, None);
    assert_eq!(agent.details().await.unwrap(), None);

    let mut health = healthy();
    health["now"] = json!({ "kind": "task", "name": "Morning report", "since": "2026-12-25T07:00:00+00:00" });
    world.lock().unwrap().answer("GET /health", 200, health.clone());
    let answer = json!({
        "version": "5.3.0",
        "openclaw_version": null,
        "up_since": "2026-12-25T06:14:00+00:00",
        "now": health["now"],
        "events": [
            { "at": "2026-12-25T07:00:00+00:00", "kind": "chat", "seconds": 26 },
            { "at": "2026-12-25T06:59:00+00:00", "kind": "something_new", "of": "a newer agent" },
        ],
        "messengers": [
            { "channel": "whatsapp", "connected": true },
            { "channel": "telegram", "connected": false, "reason": "bot_token" },
        ],
        "plan": {
            "provider": "chatgpt", "state": "ok",
            "windows": [{ "window": "5h", "used_percent": 9, "reset_at": null }],
            "limits_observed_at": "2026-12-25T06:58:00+00:00",
        },
        "credits": { "left": 6562.6884, "renews_at": "2027-01-05T14:43:08Z" },
        "next_task": { "name": "Evening report", "at": "2026-12-25T15:00:00Z" },
    });
    world.lock().unwrap().answer("GET /details", 200, answer);
    assert_eq!(agent.condition().await, Condition::Working);
    let doing = agent.doing().await.unwrap();
    assert_eq!((doing.kind, doing.name.as_deref()), (Busy::Task, Some("Morning report")));
    let details = agent.details().await.unwrap().unwrap();
    let kinds: Vec<_> = details.events.iter().map(|event| event.kind).collect();
    assert_eq!(kinds, [Happening::Chat, Happening::Unknown]);
    assert_eq!(details.events[0].seconds, Some(26.0));
    let reasons: Vec<_> = details.messengers.iter().map(|its| its.reason.as_deref()).collect();
    assert_eq!(reasons, [None, Some("bot_token")]);
    assert_eq!(details.next_task.unwrap().name, "Evening report");
    assert_eq!(details.credits.unwrap().left, 6562.6884);
    let observed = details.plan.unwrap().limits_observed_at;
    assert_eq!(observed.as_deref(), Some("2026-12-25T06:58:00+00:00"));

    // Whatever stands there, the agent works.
    for (now, busy) in
        [(json!({ "kind": "dreaming" }), Some(Busy::Work)), (json!(7), None), (Value::Null, None)]
    {
        health["now"] = now;
        world.lock().unwrap().answer("GET /health", 200, health.clone());
        assert_eq!(agent.condition().await, Condition::Working);
        assert_eq!(agent.doing().await.map(|doing| doing.kind), busy);
    }
    world.lock().unwrap().answer("GET /details", 500, json!({}));
    assert!(agent.details().await.is_err());
}

#[tokio::test]
async fn the_agent_is_replaced_only_while_it_has_nothing_to_do() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    // An older agent cannot tell, and without this change it never could.
    assert_eq!(agent.condition().await, Condition::Working);
    assert_eq!(agent.pause(false).await.unwrap(), Pause::Ready);

    world.lock().unwrap().answer("GET /activity", 200, json!({ "state": "busy", "safe_to_update": false }));
    assert_eq!(agent.pause(false).await.unwrap(), Pause::Busy);
    assert_eq!(agent.pause(true).await.unwrap(), Pause::Busy);

    world.lock().unwrap().answer("GET /activity", 200, json!({ "state": "idle", "safe_to_update": true }));
    let answers = [(200, json!({ "status": "ready" })), (200, json!({ "status": "busy" }))];
    world.lock().unwrap().answers.insert("POST /activity/pause".into(), answers.into());
    let began = Instant::now();
    let (first, second) = (agent.pause(false).await.unwrap(), agent.pause(false).await.unwrap());
    assert_eq!((first, second), (Pause::Ready, Pause::Busy));
    assert!(began.elapsed() >= Duration::from_secs(20), "two looks ten seconds apart");
}

#[tokio::test(start_paused = true)]
async fn a_task_that_is_always_due_soon_holds_an_update_back_only_for_a_while() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    {
        let mut world = world.lock().unwrap();
        world.answer("GET /activity", 200, json!({ "state": "idle", "safe_to_update": false }));
        world.answer("POST /activity/pause", 200, json!({ "status": "ready" }));
    }
    assert_eq!(agent.pause(false).await.unwrap(), Pause::Busy);
    assert_eq!(agent.pause(true).await.unwrap(), Pause::Ready);
    // The agent has the last word: it may have begun to work meanwhile.
    world.lock().unwrap().answer("POST /activity/pause", 200, json!({ "status": "busy" }));
    assert_eq!(agent.pause(true).await.unwrap(), Pause::Busy);
}

// ---- a new version has to work ----

/// The clock of these tests jumps to the next alarm as soon as there is nothing to do. On Linux what is
/// sent to the same computer is there at once; elsewhere it takes a moment, and the clock runs away.
const CLOCK_WAITS: bool = cfg!(target_os = "linux");

/// How often OpenClaw ended within two minutes is a question of the clock, so only where it waits.
#[tokio::test(start_paused = true)]
#[cfg_attr(not(target_os = "linux"), ignore = "the clock runs away")]
async fn the_old_version_goes_only_when_openclaw_works_in_the_new_one() {
    let up = |process: &str| openclaw("running", Some(process));
    let (down, starting, broken) =
        (openclaw("stopped", None), openclaw("starting", None), openclaw("error", None));
    let mut crashed = healthy();
    crashed["status"] = json!("unhealthy");
    let falling: Vec<_> = (0..90).map(|look| up(&(look / 3).to_string())).collect();
    let answers = json!({ "state": "idle", "running": [] });
    let silent = json!({ "state": "starting", "running": null });
    let cases = [
        // The cloud starts it a few seconds after the first answer.
        ("works", vec![down.clone(), starting.clone(), up("7")], &answers, "v2"),
        ("is slow", vec![starting, up("7")], &silent, "v2"),
        ("one bad answer", vec![broken.clone(), up("7")], &answers, "v2"),
        ("does not start", vec![down, broken], &silent, "v1"),
        ("ends again and again", falling, &silent, "v1"),
        ("loses the cloud", vec![up("7"), (200, crashed)], &silent, "v1"),
    ];
    for (what, health, activity, stays) in cases {
        let (agent, world) = with_update().await;
        world.lock().unwrap().health.insert("v2".into(), health.into());
        world.lock().unwrap().answer("GET /activity", 200, activity.clone());
        let began = tokio::time::Instant::now();
        let done = agent.update().await;
        assert_eq!(done.is_ok(), stays == "v2", "{what}: {done:?}");
        let limit = Duration::from_secs(if activity["running"].is_array() { 15 } else { 150 });
        assert!(began.elapsed() < limit, "{what}: {:?}", began.elapsed());
        let world = world.lock().unwrap();
        assert_eq!((world.agent(), world.names()), ((stays, true), vec!["agent"]), "{what}");
    }
}

/// Without an account, a network or a permission nobody starts OpenClaw.
#[tokio::test(start_paused = true)]
async fn a_new_version_that_nobody_starts_is_not_waited_for() {
    let (_, mut signed_out) = openclaw("stopped", None);
    signed_out["session"] = json!({ "connected": false, "signed_in": false });
    let (_, mut offline) = openclaw("stopped", None);
    offline["tasks"]["ping_loop"]["consecutive_errors"] = json!(3);
    let (_, blocked) = openclaw("stopped", None);
    for (health, limit) in [(signed_out, 5), (offline, 40), (blocked, 40)] {
        let (agent, world) = with_update().await;
        world.lock().unwrap().health.insert("v2".into(), [(200, health.clone())].into());
        let began = tokio::time::Instant::now();
        agent.update().await.unwrap();
        let took = began.elapsed();
        assert!(!CLOCK_WAITS || took < Duration::from_secs(limit), "{took:?} for {health}");
        assert_eq!(world.lock().unwrap().agent(), ("v2", true));
    }
}

#[tokio::test(start_paused = true)]
async fn a_stopped_agent_starts_in_the_version_that_was_downloaded() {
    let (agent, world) = with_update().await;
    agent.start().await.unwrap();
    assert_eq!(world.lock().unwrap().log, [""; 0], "a running one is left alone");

    agent.stop().await.unwrap();
    agent.start().await.unwrap();
    let change = [
        "stop agent t=30",
        "rename agent agent-before-update",
        "create agent of v2",
        "start agent",
        "remove agent-before-update",
        "delete image v1",
    ];
    assert_eq!(world.lock().unwrap().log, change);

    // The same when somebody holds its port, and when the program restarts it.
    let (agent, world) = with_update().await;
    let port = agent_port(&world);
    agent.stop().await.unwrap();
    let _somebody = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    agent.start().await.unwrap();
    assert_eq!(world.lock().unwrap().agent(), ("v2", true));
    assert_ne!(agent_port(&world), port);

    let (agent, world) = with_update().await;
    agent.restart().await.unwrap();
    assert_eq!(world.lock().unwrap().agent(), ("v2", true));
}

#[tokio::test(start_paused = true)]
async fn a_version_that_does_not_work_costs_one_start_and_not_every_one() {
    let (agent, world) = with_update().await;
    world.lock().unwrap().broken.insert("v2".into());
    agent.stop().await.unwrap();
    agent.start().await.unwrap();
    assert_eq!(world.lock().unwrap().agent(), ("v1", true), "the version from before is started");
    agent.stop().await.unwrap();

    let agent = opened(&world);
    world.lock().unwrap().log.clear();
    agent.start().await.unwrap();
    assert_eq!(world.lock().unwrap().log, ["start agent"]);
    assert!(!agent.fetch_update().await.unwrap());

    world.lock().unwrap().newest = "v3".into();
    assert!(agent.fetch_update().await.unwrap());
    agent.stop().await.unwrap();
    agent.start().await.unwrap();
    assert_eq!(world.lock().unwrap().agent(), ("v3", true));
}

// ---- a version that does not work gives way to the next one ----

#[tokio::test(start_paused = true)]
async fn trying_the_installation_again_gets_the_version_that_was_mended() {
    let (agent, world) = world();
    world.lock().unwrap().broken.insert("v1".into());
    let install = async || agent.install(&|_, _, _| {}).await.map_err(|error| error.to_string());
    let reason = Err("the agent did not start: the container ended with code 3".to_owned());
    assert_eq!(install().await, reason);
    world.lock().unwrap().log.clear();
    assert_eq!(install().await, reason, "nothing newer yet");
    assert_eq!(world.lock().unwrap().log, ["start agent", "pull"]);
    world.lock().unwrap().pulls = vec!["no route to host".to_owned(); 4].into();
    assert_eq!(install().await, reason, "without the registry");

    world.lock().unwrap().newest = "v2".into();
    world.lock().unwrap().log.clear();
    assert_eq!(install().await, Ok(()));
    let world = world.lock().unwrap();
    assert_eq!(world.agent(), ("v2", true));
    assert_eq!(world.log.iter().filter(|line| *line == "pull").count(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_version_that_stopped_working_is_renewed() {
    for how in ["broken", "silent", "stopped"] {
        let (agent, world) = world();
        agent.install(&|_, _, _| {}).await.unwrap();
        match how {
            "broken" => {
                _ = world.lock().unwrap().health.insert("v1".into(), [openclaw("error", None)].into())
            }
            "silent" => _ = world.lock().unwrap().health.insert("v1".into(), [(500, json!(null))].into()),
            _ => agent.stop().await.unwrap(),
        }
        world.lock().unwrap().log.clear();
        agent.renew(&|_, _, _| {}).await.unwrap();
        assert_eq!(world.lock().unwrap().log, ["pull"], "{how}: there is no other version");

        world.lock().unwrap().newest = "v2".into();
        let heard = Mutex::new(Vec::new());
        agent.renew(&|phase, done, total| heard.lock().unwrap().push((phase, done, total))).await.unwrap();
        assert_eq!(world.lock().unwrap().agent(), ("v2", true), "{how}");
        assert_eq!(world.lock().unwrap().images, BTreeSet::from(["v2".into()]));
        let heard = heard.into_inner().unwrap();
        assert_eq!(heard, [(Phase::Download, 4, 9), (Phase::Unpack, 5, 9), (Phase::Start, 0, 0)]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_version_is_not_what_an_agent_is_renewed_with() {
    let (agent, world) = with_update().await;
    world.lock().unwrap().broken.insert("v2".into());
    agent.update().await.unwrap_err();
    world.lock().unwrap().log.clear();
    agent.renew(&|_, _, _| {}).await.unwrap();
    assert_eq!(world.lock().unwrap().log, ["pull"]);

    world.lock().unwrap().newest = "v3".into();
    agent.renew(&|_, _, _| {}).await.unwrap();
    assert_eq!(world.lock().unwrap().agent(), ("v3", true));

    world.lock().unwrap().pulls = vec!["no route to host".to_owned(); 4].into();
    assert!(matches!(agent.renew(&|_, _, _| {}).await, Err(AgentError::Download(_))));
    assert_eq!(world.lock().unwrap().agent(), ("v3", true));
}

// ---- the account ----

fn account() -> Account {
    Account {
        agent_token: "sca_test".into(),
        user_id: "7b0c6f3e-0000-4000-8000-000000000001".into(),
        user_email: "owner@example.com".into(),
        user_name: "Owner".into(),
    }
}

#[tokio::test]
async fn the_sign_in_goes_to_the_running_agent() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    world.lock().unwrap().answer("POST /auth/token", 200, json!({ "connected": true }));
    // The agent made itself a new key after this program read the old one.
    agent.plan().await.unwrap_err();
    {
        let mut world = world.lock().unwrap();
        world.key = "k2".into();
        world.files.insert("secrets.json".into(), json!({ "local_api_key": "k2" }));
        world.asked.clear();
    }
    agent.sign_in(&account()).await.unwrap();
    let world = world.lock().unwrap();
    assert_eq!(world.asked.len(), 2, "once with the old key, once with the new one");
    assert_eq!(world.asked[1], ("POST /auth/token".into(), serde_json::to_value(account()).unwrap()));
}

#[tokio::test]
async fn an_account_that_the_one_before_it_blocks_is_let_in_after_a_restart() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    let blocked = json!({ "detail": { "code": "previous_account_in_the_way", "message": "Busy." } });
    world.lock().unwrap().answers.insert(
        "POST /auth/token".into(),
        VecDeque::from([(500, blocked.clone()), (200, json!({ "connected": true }))]),
    );
    world.lock().unwrap().log.clear();
    agent.sign_in(&account()).await.unwrap();
    assert_eq!(world.lock().unwrap().log, ["stop agent t=30", "start agent"]);

    // It is still in the way: the reason comes in the agent's words.
    world.lock().unwrap().answers.insert("POST /auth/token".into(), VecDeque::from([(500, blocked)]));
    assert_eq!(agent.sign_in(&account()).await.unwrap_err().to_string(), "Busy. (500)");
}

#[tokio::test]
async fn an_older_agent_gets_the_sign_in_as_its_file() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    assert_eq!(agent.account().await.unwrap(), None);
    agent.sign_in(&account()).await.unwrap();

    let archive = world.lock().unwrap().unpacked.pop().unwrap();
    let mut archive = tar::Archive::new(&archive[..]);
    let mut entry = archive.entries().unwrap().next().unwrap().unwrap();
    let header = entry.header();
    assert_eq!((header.uid().unwrap(), header.gid().unwrap(), header.mode().unwrap()), (1000, 1000, 0o600));
    assert_eq!(entry.path().unwrap().to_str(), Some("agent_token.json"));
    let mut content = String::new();
    entry.read_to_string(&mut content).unwrap();
    let content: Value = serde_json::from_str(&content).unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(content["connected_at"].as_str().unwrap()).is_ok());

    assert_eq!(world.lock().unwrap().log[3..], ["stop agent t=30", "unpack path=/data", "start agent"]);
    world.lock().unwrap().files.insert("agent_token.json".into(), content);
    assert_eq!(agent.account().await.unwrap(), Some(account()));
}

// ---- the plans ----

#[tokio::test]
async fn a_change_of_plan_that_was_not_applied_is_an_error() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    let says = |body: Value| world.lock().unwrap().answer("POST /ai-subscription/claude/activate", 200, body);
    says(json!({ "provider": "claude", "applied": true, "error": null }));
    agent.use_claude().await.unwrap();
    says(json!({ "provider": "claude", "applied": false, "error": "the gateway did not start" }));
    assert_eq!(agent.use_claude().await.unwrap_err().to_string(), "the gateway did not start");
    says(json!({ "provider": "claude", "applied": false, "error": null }));
    agent.use_claude().await.unwrap_err();
    let refusal =
        json!({ "detail": { "code": "claude_not_signed_in", "message": "Claude is not signed in." } });
    world.lock().unwrap().answer("POST /ai-subscription/claude/activate", 409, refusal);
    assert_eq!(agent.use_claude().await.unwrap_err().to_string(), "Claude is not signed in. (409)");

    for (provider, plan) in
        [(json!("chatgpt"), Plan::Chatgpt), (json!("claude"), Plan::Claude), (json!(null), Plan::Credits)]
    {
        world.lock().unwrap().answer(
            "GET /ai-subscription",
            200,
            json!({ "provider": provider, "status": null }),
        );
        assert_eq!(agent.plan().await.unwrap(), Thinking { plan, signed_out: false });
    }
    for (state, of, signed_out) in [
        ("connected", "claude", false),
        ("limit_reached", "claude", false),
        ("signed_out", "claude", true),
        // Seen before the owner changed the plan.
        ("signed_out", "chatgpt", false),
    ] {
        let body = json!({ "provider": "claude", "status": { "provider": of, "state": state } });
        world.lock().unwrap().answer("GET /ai-subscription", 200, body);
        assert_eq!(agent.plan().await.unwrap(), Thinking { plan: Plan::Claude, signed_out });
    }
}

const CODE: &str = r#"{"event":"started"}
{"event":"code","code":"GR7K-Q2MX","url":"https://auth.openai.com/codex/device"}
"#;

#[tokio::test]
async fn chatgpt_shows_its_code_and_connects() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    world.lock().unwrap().prints = format!("{CODE}{{\"event\":\"connected\"}}\n");
    let mut events = agent.connect_chatgpt().await.unwrap();
    let url = "https://auth.openai.com/codex/device".to_owned();
    assert_eq!(events.recv().await, Some(ChatgptEvent::Code { code: "GR7K-Q2MX".into(), url }));
    assert_eq!(events.recv().await, Some(ChatgptEvent::Connected));
    assert_eq!(events.recv().await, None);
    let world = world.lock().unwrap();
    assert_eq!(world.log[3..], ["exec python -m sellerclaw_agent connect chatgpt --events as node"]);
    assert_eq!(world.asked, []);
}

#[tokio::test]
async fn a_chatgpt_sign_in_that_fails_says_why() {
    for (prints, reason) in [
        ("{\"event\":\"failed\",\"error\":\"The code expired.\"}\n", "The code expired."),
        ("Signing in needs an interactive terminal.\n", "the sign-in ended with code 1"),
        (
            "{\"event\":\"code\",\"code\":\"X\",\"url\":\"https://auth.openai.com.example.com/\"}\n",
            "the sign-in page is not OpenAI's",
        ),
    ] {
        let (agent, world) = world();
        agent.install(&|_, _, _| {}).await.unwrap();
        world.lock().unwrap().prints = prints.into();
        let mut events = agent.connect_chatgpt().await.unwrap();
        assert_eq!(events.recv().await, Some(ChatgptEvent::Failed(reason.into())));
    }
}

#[tokio::test]
async fn leaving_the_chatgpt_sign_in_ends_it_before_another_one_starts() {
    let exec = "exec python -m sellerclaw_agent connect chatgpt --events as node";
    let kill = "exec pkill -TERM -u node -f sellerclaw_agent connect chatgpt as node";
    for stubborn in [false, true] {
        let (agent, world) = world();
        agent.install(&|_, _, _| {}).await.unwrap();
        {
            let mut world = world.lock().unwrap();
            (world.prints, world.waits, world.stubborn) = (CODE.into(), true, stubborn);
            world.answer("POST /ai-subscription/chatgpt/cancel", 200, json!({}));
        }
        let mut events = agent.connect_chatgpt().await.unwrap();
        assert!(matches!(events.recv().await, Some(ChatgptEvent::Code { .. })));
        drop(events);
        let _again = agent.connect_chatgpt().await.unwrap();
        let world = world.lock().unwrap();
        // The command takes the sign-in back itself; one that had to be killed could not.
        if stubborn {
            assert_eq!(world.log[3..], [exec, "typed cancel", kill, exec]);
            assert_eq!(world.asked[0].0, "POST /ai-subscription/chatgpt/cancel");
        } else {
            assert_eq!(world.log[3..], [exec, "typed cancel", exec]);
            assert_eq!(world.asked, []);
        }
    }
}

// ---- leaving ----

#[tokio::test]
async fn removing_signs_out_first_and_leaves_nothing() {
    let (agent, world) = with_update().await;
    world.lock().unwrap().answer("POST /auth/disconnect", 200, json!({ "status": "ok" }));
    agent.remove(true).await.unwrap();
    let world = world.lock().unwrap();
    assert_eq!(world.asked, [("POST /auth/disconnect".into(), Value::Null)]);
    assert_eq!(
        world.log,
        ["stop agent t=30", "remove agent", "delete image v2", "delete image v1", "delete volume agent-data"]
    );
    assert!(world.images.is_empty() && world.containers.is_empty());
}

#[tokio::test]
async fn an_image_with_another_name_is_not_ours_to_delete() {
    let (agent, world) = world();
    agent.install(&|_, _, _| {}).await.unwrap();
    world.lock().unwrap().tags.insert("somebody-elses:latest".into(), "v1".into());
    world.lock().unwrap().tags.remove("agent-image:latest");
    agent.remove(false).await.unwrap();
    let world = world.lock().unwrap();
    assert!(world.images.contains("v1"));
    assert!(!world.log.iter().any(|line| line.starts_with("delete volume")));
}

// ---- a real engine ----

/// `SCDESK_SOCKET` (else Docker's own), only our names, removed at the end.
#[cfg(unix)]
mod live {
    use super::*;
    use sellerclaw_desktop_core::config::NAME;
    use sellerclaw_desktop_core::docker_api::{DockerApi, Exec, layer_sizes};

    struct Socket(String);

    #[async_trait]
    impl Engine for Socket {
        fn kind(&self) -> EngineKind {
            if self.0.contains("podman") { EngineKind::Podman } else { EngineKind::Docker }
        }

        async fn check(&self) -> Result<Check, EngineError> {
            Ok(Check::Ready)
        }

        async fn prepare(&self, _: Progress<'_>) -> Result<(), EngineError> {
            Ok(())
        }

        async fn start(&self) -> Result<(), EngineError> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), EngineError> {
            Ok(())
        }

        async fn remove(&self) -> Result<(), EngineError> {
            Ok(())
        }

        async fn connect(&self) -> io::Result<Stream> {
            Ok(Box::new(tokio::net::UnixStream::connect(&self.0).await?))
        }
    }

    fn engine() -> Arc<dyn Engine> {
        Arc::new(Socket(std::env::var("SCDESK_SOCKET").unwrap_or("/var/run/docker.sock".into())))
    }

    /// What it says once it answers.
    async fn condition(agent: &ContainerAgent) -> Condition {
        let began = Instant::now();
        loop {
            let condition = agent.condition().await;
            if condition != Condition::Silent || began.elapsed() > Duration::from_secs(60) {
                return condition;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn output(api: &DockerApi, name: &str, exec: Exec<'_>, typed: &[u8]) -> (String, String, i64) {
        let mut running = api.exec(name, exec).await.unwrap();
        running.write(typed).await.unwrap();
        if exec.terminal.is_none() {
            running.close_input().await;
        }
        let (mut out, mut err) = (Vec::new(), Vec::new());
        while let Some((is_error, bytes)) = running.read().await {
            if is_error { &mut err } else { &mut out }.extend_from_slice(&bytes);
        }
        let code = api.exit_code(&running.id).await.unwrap();
        (String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap(), code)
    }

    #[tokio::test]
    #[ignore = "needs the network"]
    async fn the_registry_tells_how_much_of_the_agent_travels() {
        let image = std::env::var("SCDESK_REGISTRY_IMAGE").unwrap_or(Config::from_env().image);
        for arch in ["amd64", "arm64"] {
            let sizes = layer_sizes(&image, arch).await.unwrap();
            println!("{image} {arch}: {} layers, {} bytes", sizes.len(), sizes.values().sum::<u64>());
        }
    }

    /// Any image with `sh` will do: `SCDESK_IMAGE`.
    #[tokio::test]
    #[ignore = "needs an engine"]
    async fn the_engine_does_everything_asked_of_it() {
        let image = std::env::var("SCDESK_IMAGE").unwrap_or("redis:7-alpine".into());
        let (name, volume) = ("scdesk-container-api", "scdesk-container-api-data");
        let api = DockerApi::new(engine());
        println!("API {} {}", api.ping().await.unwrap(), api.arch().await.unwrap());
        api.remove(name).await.unwrap();
        api.remove_volume(volume).await.unwrap();
        assert!(api.container(name).await.unwrap().is_none());
        assert!(api.image("scdesk-container-nothing:latest").await.unwrap().is_none());

        let network = if engine().kind() == EngineKind::Podman { "private" } else { "default" };
        let spec = json!({
            "Image": image,
            "Entrypoint": ["sh", "-c", "echo to-out; echo to-err >&2; trap 'exit 7' TERM QUIT; while :; do sleep 0.1; done"],
            "HostConfig": {
                "NetworkMode": network,
                "Binds": [format!("{volume}:/data")],
                "PortBindings": { "8001/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "38001" }] },
            },
            "ExposedPorts": { "8001/tcp": {} },
        });
        api.create(name, &spec).await.unwrap();
        api.start(name).await.unwrap();
        api.start(name).await.unwrap();
        let container = api.container(name).await.unwrap().unwrap();
        assert!(container.state.running);
        assert_eq!(container.port(8001), Some(38001));
        assert!(api.image(&container.image).await.unwrap().unwrap().named());

        fn exec<'a>(cmd: &'a [&'a str], terminal: Option<(u16, u16)>) -> Exec<'a> {
            Exec { cmd, user: "1000", env: &["A=b c"], dir: "/tmp", terminal }
        }
        let cmd = ["sh", "-c", "id -u; pwd; echo \"$A\"; echo bad >&2; cat; exit 5"];
        let (out, err, code) = output(&api, name, exec(&cmd, None), b"typed").await;
        assert_eq!((out.as_str(), err.as_str(), code), ("1000\n/tmp\nb c\ntyped", "bad\n", 5));

        let cmd = ["sh", "-c", "sleep 0.5; stty size; read -r line; echo \"got $line\"; exit 3"];
        let (out, _, code) = output(&api, name, exec(&cmd, Some((101, 37))), b"hello\r").await;
        assert!(out.contains("37 101\r\n") && out.contains("got hello\r\n"), "{out:?}");
        assert_eq!(code, 3);

        // Files, into a container that runs and one that does not.
        for (running, text) in [(true, "one"), (false, "two")] {
            if !running {
                let began = Instant::now();
                api.stop(name, 10).await.unwrap();
                println!("stopped in {:?}", began.elapsed());
                api.stop(name, 10).await.unwrap();
                assert_eq!(api.container(name).await.unwrap().unwrap().state.exit_code, 7);
            }
            let mut header = tar::Header::new_gnu();
            header.set_size(3);
            header.set_mode(0o600);
            header.set_uid(1000);
            header.set_gid(1000);
            let mut archive = tar::Builder::new(Vec::new());
            archive.append_data(&mut header, "note", text.as_bytes()).unwrap();
            api.put_archive(name, "/data", archive.into_inner().unwrap()).await.unwrap();
            assert_eq!(api.read_file(name, "/data/note").await.unwrap().unwrap(), text.as_bytes());
        }
        assert_eq!(api.read_file(name, "/data/nothing").await.unwrap(), None);
        api.rename(name, "scdesk-container-api-old").await.unwrap();
        api.rename("scdesk-container-api-old", name).await.unwrap();
        api.start(name).await.unwrap();
        let (out, _, _) =
            output(&api, name, exec(&["stat", "-c", "%u:%g %a", "/data/note"], None), b"").await;
        assert_eq!(out, "1000:1000 600\n");

        let log = api.logs(name, 50).await.unwrap();
        assert!(log.contains("to-out\n") && log.contains("to-err\n"), "{log:?}");
        let used = api.usage(Duration::from_secs(60)).await.unwrap().of(name, volume);
        println!("takes {used:?} bytes");
        assert!(used.unwrap() > 1_000_000);
        api.remove(name).await.unwrap();
        api.remove_volume(volume).await.unwrap();
        assert!(api.container(name).await.unwrap().is_none());
    }

    /// A real download, up to the start of the container: `SCDESK_PULL_IMAGE`, ours to delete.
    #[tokio::test]
    #[ignore = "needs an engine and the network"]
    async fn a_download_is_measured_from_its_first_byte() {
        let mut config = Config::new(Profile::Production, "/nowhere".into());
        config.image =
            std::env::var("SCDESK_PULL_IMAGE").unwrap_or("mirror.gcr.io/library/nginx:1.27-alpine".into());
        config.container = "scdesk-container-pull".into();
        config.volume = "scdesk-container-pull-data".into();
        let api = DockerApi::new(engine());
        assert!(api.image(&config.image).await.unwrap().is_none(), "somebody has this image");
        let agent = ContainerAgent::new(&config, engine());
        let heard = Mutex::new(Vec::new());
        let progress = |phase, done, total| {
            println!("{phase:?} {done}/{total}");
            heard.lock().unwrap().push((phase, done, total));
        };
        // This image has no /health to wait for.
        let started = async {
            while !api.container(&config.container).await.unwrap().is_some_and(|it| it.state.running) {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        tokio::select! {
            done = agent.install(&progress) => done.unwrap(),
            () = started => {}
        }
        agent.remove(true).await.unwrap();
        assert!(api.image(&config.image).await.unwrap().is_none());
        let heard = heard.into_inner().unwrap();
        let downloads: Vec<_> = heard.iter().filter(|(phase, ..)| *phase == Phase::Download).collect();
        println!("{} steps of the meter", downloads.len());
        // The registry may not have told the sizes: then there is no total.
        assert!(downloads.iter().all(|(_, done, total)| *total == 0 || done <= total));
        let order =
            |phase: &Phase| [Phase::Download, Phase::Unpack, Phase::Start].iter().position(|p| p == phase);
        assert!(heard.is_sorted_by_key(|(phase, ..)| order(phase)), "the meter went back");
    }

    /// The whole life of the container, with the small images of `fixtures/stand-in`.
    #[tokio::test]
    #[ignore = "needs an engine and the stand-in images"]
    async fn a_stand_in_is_installed_updated_and_removed() {
        let home = tempfile::tempdir().unwrap();
        let made_of = |version: &str| {
            let mut config = Config::new(Profile::Production, home.path().into());
            config.image = format!("localhost/scdesk-container-standin:{version}");
            config.container = "scdesk-container-life".into();
            config.volume = "scdesk-container-life-data".into();
            (ContainerAgent::new(&config, engine()), config)
        };
        let api = DockerApi::new(engine());
        // The tag of one agent stands still; an agent with the next tag sees it moved.
        let ((one, config), (two, _), (broken, _)) = (made_of("one"), made_of("two"), made_of("broken"));
        let name = config.container.as_str();
        for left in [name, &format!("{name}-before-update")] {
            api.remove(left).await.unwrap();
        }
        api.remove_volume(&config.volume).await.unwrap();
        let version = async || {
            let cat = Exec { cmd: &["cat", "/version"], user: "node", dir: "/", ..Exec::default() };
            output(&api, name, cat, b"").await.0.trim().to_owned()
        };
        let mut began = Instant::now();
        let mut lap = |what: &str| {
            println!("{what}: {:.1?}", began.elapsed());
            began = Instant::now();
        };

        one.install(&|_, _, _| {}).await.unwrap();
        lap("install");
        assert_eq!((condition(&one).await, version().await.as_str()), (Condition::SignedOut, "one"));
        assert_eq!(one.plan().await.unwrap().plan, Plan::Credits);
        one.sign_in(&account()).await.unwrap();
        assert_eq!(one.account().await.unwrap(), Some(account()));
        let ls = Exec {
            cmd: &["stat", "-c", "%U %a", "/data/agent_token.json"],
            user: "root",
            dir: "/",
            ..Exec::default()
        };
        assert_eq!(output(&api, name, ls, b"").await.0, "node 600\n");
        lap("sign in");

        two.update().await.unwrap();
        assert_eq!(version().await, "two");
        assert_eq!(two.account().await.unwrap(), Some(account()));
        lap("update");
        assert!(matches!(broken.update().await, Err(AgentError::NotStarted(_))));
        assert_eq!((condition(&two).await, version().await.as_str()), (Condition::SignedOut, "two"));
        lap("failed update");

        // A stopped one starts in the version under its tag, except in one that was refused.
        broken.restart().await.unwrap();
        assert_eq!((condition(&two).await, version().await.as_str()), (Condition::SignedOut, "two"));
        one.start().await.unwrap();
        assert_eq!(version().await, "two", "it runs");
        one.restart().await.unwrap();
        assert_eq!(version().await, "one");
        two.restart().await.unwrap();
        assert_eq!((condition(&two).await, version().await.as_str()), (Condition::SignedOut, "two"));
        assert_eq!(two.account().await.unwrap(), Some(account()));
        lap("restarts in another version");

        two.stop().await.unwrap();
        api.rename(name, &format!("{name}-before-update")).await.unwrap();
        assert_eq!(two.look().await.unwrap(), Here::Stopped);
        let port = api.container(name).await.unwrap().unwrap().port(CONTROL_PORT).unwrap();
        let somebody = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        two.start().await.unwrap();
        assert_ne!(api.container(name).await.unwrap().unwrap().port(CONTROL_PORT), Some(port));
        assert_eq!((condition(&two).await, version().await.as_str()), (Condition::SignedOut, "two"));
        drop(somebody);
        lap("mended, and moved to another port");

        let mut events = two.connect_chatgpt().await.unwrap();
        assert!(matches!(events.recv().await, Some(ChatgptEvent::Code { .. })));
        drop(events);
        let left = two.claude_pane(80, 24).await.unwrap();
        drop(left);
        let mut pane = two.claude_pane(80, 24).await.unwrap();
        let sign_ins = Exec {
            cmd: &["pgrep", "-f", "[s]ellerclaw_agent connect"],
            user: "root",
            dir: "/",
            ..Exec::default()
        };
        assert_eq!(output(&api, name, sign_ins, b"").await.0.lines().count(), 1, "only the last one runs");
        pane.write(b"good\r").await.unwrap();
        let mut said = Vec::new();
        while let Some(bytes) = pane.read().await {
            said.extend(bytes);
        }
        assert!(String::from_utf8(said).unwrap().starts_with("Paste code here > "));
        assert!(pane.succeeded().await);
        lap("sign-ins of the plans");

        assert!(two.log_tail(50).await.contains("GET /health"));
        println!("takes {:?} bytes", two.disk_used().await);
        two.remove(true).await.unwrap();
        assert_eq!(two.look().await.unwrap(), Here::Nothing);
        assert!(api.image(&config.image).await.unwrap().is_some(), "somebody else's tag stays");
        lap("remove");
    }

    /// An agent of the command, too old for `/activity`, becomes one of this program: `SCDESK_OLD_IMAGE`
    /// and `SCDESK_NEW_IMAGE` are here already and stay.
    #[tokio::test]
    #[ignore = "needs an engine and two versions of the agent"]
    async fn the_agent_of_the_command_gets_its_first_update() {
        let (Ok(old), Ok(new)) = (std::env::var("SCDESK_OLD_IMAGE"), std::env::var("SCDESK_NEW_IMAGE"))
        else {
            return println!("no SCDESK_OLD_IMAGE and SCDESK_NEW_IMAGE");
        };
        let home = tempfile::tempdir().unwrap();
        let made_of = |image: String| {
            let mut config = Config::new(Profile::Production, home.path().into());
            config.image = image;
            config.container = "scdesk-container-first".into();
            config.volume = "scdesk-container-first-data".into();
            config.agent_api_url = "http://127.0.0.1:9".into();
            (ContainerAgent::new(&config, engine()), config)
        };
        let ((old, config), (new, _)) = (made_of(old), made_of(new));
        let api = DockerApi::new(engine());
        let image = async || api.container(&config.container).await.unwrap().unwrap().image;
        let mut began = Instant::now();
        let mut lap = |what: &str| {
            println!("{what}: {:.1?}", began.elapsed());
            began = Instant::now();
        };

        old.install(&|_, _, _| {}).await.unwrap();
        old.sign_in(&account()).await.unwrap();
        println!("the old one says {:?}", condition(&old).await);
        lap("installed by the command");
        let before = image().await;
        assert_eq!(new.pause(false).await.unwrap(), Pause::Ready, "it cannot tell");
        new.update().await.unwrap();
        lap("update");
        assert_ne!(image().await, before);
        assert_eq!(new.account().await.unwrap(), Some(account()));
        println!("the new one says {:?}, {:?}", condition(&new).await, new.plan().await.unwrap());
        assert_eq!(new.pause(false).await.unwrap(), Pause::Ready, "it has nothing to do");
        lap("pause");

        // The same change without the wait for a quiet moment.
        old.restart().await.unwrap();
        assert_eq!(image().await, before);
        lap("restart in the version of another tag");

        // Not `Agent::remove`: it would delete the images as well.
        api.remove(&config.container).await.unwrap();
        api.remove_volume(&config.volume).await.unwrap();
        assert_eq!(new.look().await.unwrap(), Here::Nothing);
    }

    /// The real agent without an account: `SCDESK_AGENT_IMAGE` is a local name that is ours to delete.
    #[tokio::test]
    #[ignore = "needs an engine and the agent's image"]
    async fn the_real_agent_comes_and_goes() {
        let Ok(image) = std::env::var("SCDESK_AGENT_IMAGE") else { return println!("no SCDESK_AGENT_IMAGE") };
        let mut config = Config::new(Profile::Production, "/nowhere".into());
        assert_ne!(image, config.image);
        config.image = image;
        config.container = "scdesk-container-agent".into();
        config.volume = "scdesk-container-agent-data".into();
        assert_ne!(config.container, NAME);
        config.agent_api_url = "http://127.0.0.1:9".into();
        let agent = ContainerAgent::new(&config, engine());

        let mut began = Instant::now();
        let mut lap = |what: &str| {
            println!("{what}: {:.1?}", began.elapsed());
            began = Instant::now();
        };
        agent.install(&|phase, done, total| println!("{phase:?} {done}/{total}")).await.unwrap();
        lap("install");
        assert_eq!(agent.condition().await, Condition::SignedOut);
        assert_eq!(agent.account().await.unwrap(), None);
        assert_eq!(agent.plan().await.unwrap().plan, Plan::Credits);
        lap("condition, account, plan");
        // `None` of an agent from before the details.
        if let Some(details) = agent.details().await.unwrap() {
            println!("{details:?}");
            assert!(details.version.is_some() && details.openclaw_version.is_some());
            assert!(details.events.is_empty() && details.up_since.is_none(), "OpenClaw has never run");
        }
        lap("details");
        println!("pause: {:?}", agent.pause(false).await);
        println!("takes {:?} bytes", agent.disk_used().await);
        assert!(!agent.log_tail(20).await.is_empty());
        lap("pause, disk, log");

        agent.sign_in(&account()).await.unwrap();
        lap("sign in");
        condition(&agent).await;
        assert_eq!(agent.account().await.unwrap(), Some(account()));
        println!("then {:?}", agent.condition().await);
        lap("up again");

        // Left early, whatever it is doing: nothing of it may stay behind.
        let mut pane = agent.claude_pane(80, 24).await.unwrap();
        println!("the pane says {:?} bytes", pane.read().await.map(|bytes| bytes.len()));
        pane.resize(100, 30).await.unwrap();
        drop(pane);
        let mut events = agent.connect_chatgpt().await.unwrap();
        println!("ChatGPT without a cloud: {:?}", events.recv().await);
        let left = Exec {
            cmd: &["pgrep", "-af", "[s]ellerclaw_agent connect"],
            user: "node",
            dir: "/",
            ..Exec::default()
        };
        let left = output(&DockerApi::new(engine()), &config.container, left, b"").await;
        assert_eq!(left.0, "");
        lap("sign-ins of the plans");

        agent.stop().await.unwrap();
        lap("stop");
        assert_eq!(agent.look().await.unwrap(), Here::Stopped);
        agent.start().await.unwrap();
        lap("start");
        agent.install(&|_, _, _| {}).await.unwrap();
        lap("healthy");
        agent.remove(true).await.unwrap();
        lap("remove");
        assert_eq!(agent.look().await.unwrap(), Here::Nothing);
    }
}
