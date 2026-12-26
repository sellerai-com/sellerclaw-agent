//! [`Agent`](crate::agent::Agent) as a container of an engine: the same container
//! `install.sh::start_container` makes, so the command and the program can look after each other's.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use http_body_util::Full;
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, DATE, HOST};
use hyper::{Method, Request};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, OwnedMutexGuard, mpsc};
use tokio::time::{Instant, sleep, timeout};

use crate::agent::{
    Agent, AgentError, ChatgptEvent, Condition, Here, InstallProgress, Pane, Pause, Thinking,
};
use crate::cloud::Account;
use crate::config::{CONTROL_PORT, Config, HEALTH_TIMEOUT_S, STOP_TIMEOUT_S, VIEW_PORT};
use crate::docker_api::{
    ApiError, Container, DockerApi, Exec, Lines, Running, SILENCE, Said, exchange, late, layer_sizes,
    same_image,
};
use crate::engine::podman::{Storage, Stored};
use crate::engine::{Engine, EngineKind};
use crate::view::{Details, Doing, Phase, Plan};

const DATA: &str = "/data";
/// `/health` asks its supervisor first, and that may take five seconds.
const HEALTH_ANSWER: Duration = Duration::from_secs(8);
const ANSWER: Duration = Duration::from_secs(60);
/// The agent saves its sign-ins to the cloud before it pauses.
const PAUSE_ANSWER: Duration = Duration::from_secs(90);
/// Changing the plan restarts OpenClaw.
const PLAN_ANSWER: Duration = Duration::from_secs(300);
/// When another account signs in, the agent first stops OpenClaw and clears what is not its own.
const SIGN_IN_ANSWER: Duration = Duration::from_secs(180);
/// The agent says goodbye to the cloud first.
const SIGN_OUT_ANSWER: Duration = Duration::from_secs(35);
/// The agent talks to the cloud every ten seconds.
const HEARD_LATELY: chrono::TimeDelta = chrono::TimeDelta::seconds(60);
/// Between a specialist's last word and the main agent's first there is a moment of silence.
const QUIET: Duration = Duration::from_secs(10);
/// How long the old version is kept for the sake of a new one whose OpenClaw is slow to come up.
const PROOF: Duration = Duration::from_secs(120);
/// The cloud needs a moment to start OpenClaw, and one bad answer is not a broken agent.
const LASTS: Duration = Duration::from_secs(30);
/// Podman says nothing while it unpacks, and notices by itself when a connection is dead. To cut it
/// off throws away everything that is not unpacked yet.
const PODMAN_SILENCE: Duration = Duration::from_secs(900);
/// Longer than the pauses of a download that goes well.
const PAUSE: Duration = Duration::from_secs(2);
/// Downloads in a row that brought no new layer.
const TRIES: u32 = 4;
/// The engine measures everything it holds; nobody waits for the number meanwhile.
const DISK_ANSWER: Duration = Duration::from_secs(60);

/// Podman reads the image's settings, a few kilobytes, even when nothing is new.
const SETTINGS: u64 = 1_000_000;

const NO_SPACE: &[&str] = &["no space left", "disk quota exceeded"];
const PORT_TAKEN: &[&str] =
    &["port is already allocated", "address already in use", "ports are not available"];
/// Another try would be answered the same.
const NO_IMAGE: &[&str] =
    &["manifest unknown", "no matching manifest", "no image found in", "repository does not exist"];

fn failed(error: ApiError) -> AgentError {
    match error {
        ApiError::Io(error) => AgentError::Engine(error),
        refused if refused.says(NO_SPACE) => AgentError::NoSpace,
        refused => AgentError::Failed(refused.to_string()),
    }
}

/// Where the container's ports are on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ports {
    pub control: u16,
    pub view: u16,
}

impl Ports {
    /// The usual ones, and free ones in place of those that are taken.
    async fn pick() -> io::Result<Self> {
        Ok(Self { control: pick(CONTROL_PORT).await?, view: pick(VIEW_PORT).await? })
    }

    fn of(container: &Container) -> Self {
        Self {
            control: container.port(CONTROL_PORT).unwrap_or(CONTROL_PORT),
            view: container.port(VIEW_PORT).unwrap_or(VIEW_PORT),
        }
    }

    async fn free(self) -> bool {
        free(self.control).await && free(self.view).await
    }
}

async fn pick(usual: u16) -> io::Result<u16> {
    if free(usual).await {
        return Ok(usual);
    }
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?.local_addr()?.port())
}

/// Asked on the computer itself: an engine in a virtual machine does not see who holds its ports.
async fn free(port: u16) -> bool {
    // Any refusal counts, not only "in use": Windows keeps whole ranges of ports to itself (10013).
    // macOS and Windows let a program take an address that a listener on all addresses serves already.
    let answers = timeout(Duration::from_millis(300), TcpStream::connect((Ipv4Addr::LOCALHOST, port))).await;
    !matches!(answers, Ok(Ok(_))) && TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await.is_ok()
}

/// What `docker run` in `install.sh::start_container` asks for. `tests/container.rs` compares them.
pub fn spec(config: &Config, image: &str, ports: Ports) -> Value {
    let on = |port: u16| json!([{ "HostIp": "127.0.0.1", "HostPort": port.to_string() }]);
    let (control, view) = (format!("{CONTROL_PORT}/tcp"), format!("{VIEW_PORT}/tcp"));
    json!({
        "Image": image,
        "Env": [
            format!("SELLERCLAW_API_URL={}", config.agent_api_url),
            format!("SELLERCLAW_WEB_URL={}", config.web_url),
            format!("SELLERCLAW_DATA_DIR={DATA}"),
        ],
        "ExposedPorts": { control.clone(): {}, view.clone(): {} },
        "HostConfig": {
            "Binds": [format!("{}:{DATA}", config.volume)],
            "ExtraHosts": ["host.docker.internal:host-gateway"],
            "PortBindings": { control: on(ports.control), view: on(ports.view) },
            "RestartPolicy": { "Name": "unless-stopped" },
        },
    })
}

/// Adds up what an engine says about single layers.
#[derive(Debug, Default)]
struct Layers {
    layers: HashMap<String, Layer>,
    /// The registry told all of them. Podman speaks of the image's settings as of one more layer.
    listed: bool,
    /// Podman does not tell how the unpacking goes, its storage may.
    unpacking_told: bool,
    /// Podman names a layer only when its turn comes.
    one_by_one: bool,
    /// More than the image's settings comes over the wire: this is a new version.
    arriving: bool,
}

#[derive(Debug, Default)]
struct Layer {
    /// As it travels.
    size: Option<u64>,
    loaded: u64,
    all_loaded: bool,
    unpacked: u64,
    done: bool,
}

impl Layers {
    fn new(sizes: &HashMap<String, u64>, engine: EngineKind) -> Self {
        let layer =
            |(id, size): (&String, &u64)| (id.clone(), Layer { size: Some(*size), ..Layer::default() });
        Self {
            layers: sizes.iter().map(layer).collect(),
            listed: !sizes.is_empty(),
            unpacking_told: false,
            arriving: false,
            one_by_one: engine == EngineKind::Podman,
        }
    }

    /// `false` for a line that is not about a layer.
    fn hear(&mut self, said: &Said) -> bool {
        let (Some(id), Some(status)) = (&said.id, said.status.as_deref()) else { return false };
        let bytes = said.progress.as_ref().and_then(crate::docker_api::Counted::bytes);
        let known = ["Pulling fs layer", "Waiting", "Downloading", "Verifying Checksum", "Download complete"];
        let ends = ["Extracting", "Pull complete", "Already exists"];
        if !known.contains(&status) && !ends.contains(&status) {
            return false;
        }
        if self.listed && !self.layers.contains_key(id) {
            return false;
        }
        let layer = self.layers.entry(id.clone()).or_default();
        match status {
            "Downloading" => {
                if let Some((current, total)) = bytes {
                    self.arriving |= current > SETTINGS;
                    layer.loaded = current;
                    layer.size = layer.size.or(Some(total).filter(|total| *total > 0));
                }
            }
            "Verifying Checksum" | "Download complete" => layer.all_loaded = true,
            "Extracting" => {
                layer.all_loaded = true;
                self.unpacking_told = true;
                layer.unpacked = bytes.map_or(layer.unpacked, |(current, _)| current);
            }
            "Pull complete" | "Already exists" => {
                self.unpacking_told |= status == "Pull complete";
                (layer.all_loaded, layer.done) = (true, true);
            }
            _ => {}
        }
        true
    }

    /// Podman's storage tells the rest: how it was before the download, and how it is now.
    fn see(&mut self, before: &Stored, now: &Stored) {
        let mine = now.downloads.iter().filter(|(name, _)| !before.downloads.contains_key(*name));
        let arrived: u64 = mine.map(|(_, size)| size).sum();
        self.arriving |= arrived > SETTINGS;
        if !self.listed {
            return;
        }
        let new = self.layers.iter().filter(|(id, _)| !before.layers.contains(*id));
        let all_arrived = arrived >= new.filter_map(|(_, layer)| layer.size).sum();
        for (id, layer) in &mut self.layers {
            layer.done |= now.layers.contains(id);
            layer.all_loaded |= layer.done || all_arrived;
            self.unpacking_told |= layer.done;
        }
    }

    fn finished(&self) -> usize {
        self.layers.values().filter(|layer| layer.all_loaded).count()
    }

    fn all_loaded(&self) -> bool {
        !self.layers.is_empty() && self.layers.values().all(|layer| layer.all_loaded)
    }

    fn meter(&self) -> (Phase, u64, u64) {
        let layers = self.layers.values();
        let count = |all: fn(&Layer) -> bool, some: fn(&Layer) -> u64| -> u64 {
            let part = |layer: &Layer| match layer.size {
                Some(size) if all(layer) => size,
                Some(size) => some(layer).min(size),
                None => some(layer),
            };
            self.layers.values().map(part).sum()
        };
        // A layer that was here before may come without a size; the others have one by then.
        let sized = layers.clone().all(|layer| layer.size.is_some() || layer.all_loaded);
        let named = self.listed || !self.one_by_one;
        let total = if sized && named { layers.clone().filter_map(|layer| layer.size).sum() } else { 0 };
        // Without the list any of Podman's layers may be the last.
        if !self.all_loaded() || !(self.listed || self.unpacking_told) {
            return (Phase::Download, count(|layer| layer.all_loaded, |layer| layer.loaded), total);
        }
        if !self.unpacking_told {
            return (Phase::Unpack, 0, 0);
        }
        (Phase::Unpack, count(|layer| layer.done, |layer| layer.unpacked), total)
    }
}

/// `GET /health` of the agent, the part that matters here.
#[derive(Debug, Default, Deserialize)]
struct Health {
    #[serde(default)]
    status: String,
    #[serde(default)]
    tasks: Tasks,
    openclaw: OpenClaw,
    session: Session,
    last_command: Option<LastCommand>,
    /// `null` when the agent does not know, absent in one that never does.
    now: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Tasks {
    ping_loop: Ping,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Ping {
    last_success_at: Option<DateTime<Utc>>,
    consecutive_errors: u32,
    last_error_code: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OpenClaw {
    status: Option<String>,
    error: Option<String>,
    /// The number of its process, another one after every fall.
    container_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Session {
    connected: bool,
    signed_in: bool,
}

#[derive(Debug, Default, Deserialize)]
struct LastCommand {
    command_type: String,
}

impl Health {
    /// `now` by the agent's own clock: the one of a virtual machine falls behind while the computer
    /// sleeps.
    fn condition(&self, now: DateTime<Utc>) -> Condition {
        if !self.session.signed_in {
            return Condition::SignedOut;
        }
        // Its connection to the cloud crashed for good.
        if self.status == "unhealthy" {
            return Condition::Stuck;
        }
        let ping = &self.tasks.ping_loop;
        match ping.last_error_code.as_deref() {
            Some("agent_runs_in_cloud") => return Condition::InCloud,
            Some("agent_move_in_progress") => return Condition::MovingIn,
            Some("agent_connection_already_active") => return Condition::Elsewhere,
            _ => {}
        }
        if ping.consecutive_errors > 0 {
            return Condition::Offline;
        }
        if !self.session.connected {
            // The cloud sent this computer away, and the agent does not knock again by itself.
            let sent_away = self.last_command.as_ref().is_some_and(|last| last.command_type == "disconnect");
            return if sent_away { Condition::Stuck } else { Condition::Starting };
        }
        match ping.last_success_at {
            // The container has just started and knows its session from before.
            None => return Condition::Starting,
            Some(at) if now - at > HEARD_LATELY => return Condition::Offline,
            Some(_) => {}
        }
        match self.openclaw.status.as_deref() {
            Some("running") => Condition::Working,
            Some("starting") => Condition::Starting,
            Some("error") => Condition::Broken(self.openclaw.error.clone().unwrap_or_default()),
            _ => Condition::Idle,
        }
    }
}

struct Answer {
    status: u16,
    /// The agent's clock.
    at: DateTime<Utc>,
    body: Bytes,
}

/// One request to the agent's control API, over the port of its container on this computer.
async fn request(
    port: u16,
    method: Method,
    path: &str,
    key: &str,
    body: Option<&Value>,
    limit: Duration,
) -> Result<Answer, ApiError> {
    let io = |error: &dyn std::fmt::Display| ApiError::Io(format!("the agent does not answer: {error}"));
    let mut request = Request::builder().method(method).uri(path).header(HOST, format!("127.0.0.1:{port}"));
    if !key.is_empty() {
        request = request.header(AUTHORIZATION, format!("Bearer {key}"));
    }
    if body.is_some() {
        request = request.header(CONTENT_TYPE, "application/json");
    }
    let body = Full::new(body.map(|body| Bytes::from(body.to_string())).unwrap_or_default());
    let request = request.body(body).map_err(|error| io(&error))?;
    let work = async {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.map_err(|error| io(&error))?;
        let reply = exchange(Box::new(stream), request).await?;
        let status = reply.response.status().as_u16();
        let date = reply.response.headers().get(DATE).and_then(|date| date.to_str().ok());
        let at = date.and_then(|date| DateTime::parse_from_rfc2822(date).ok());
        let at = at.map_or_else(Utc::now, |at| at.to_utc());
        Ok(Answer { status, at, body: reply.bytes().await? })
    };
    timeout(limit, work).await.map_err(|_| io(&"too slow"))?
}

/// What the program has found out about the container; read again when it stops being true.
#[derive(Default)]
struct Memory {
    port: Option<u16>,
    key: Option<String>,
    doing: Option<Doing>,
}

#[derive(Clone)]
pub struct ContainerAgent {
    config: Arc<Config>,
    engine: EngineKind,
    api: Arc<DockerApi>,
    memory: Arc<Mutex<Memory>>,
    /// One plan's sign-in at a time, its end included.
    signing_in: Arc<Mutex<()>>,
    /// The download under way brings something new.
    arriving: Arc<AtomicBool>,
}

/// A download. When it is over, however it ended, nothing is arriving: the next look at the registry
/// would take the word of this one for its own.
struct Download<'a>(&'a AtomicBool);

impl Drop for Download<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl ContainerAgent {
    pub fn new(config: &Config, engine: Arc<dyn Engine>) -> Self {
        Self {
            config: Arc::new(config.clone()),
            engine: engine.kind(),
            api: Arc::new(DockerApi::new(engine)),
            memory: Arc::default(),
            signing_in: Arc::default(),
            arriving: Arc::default(),
        }
    }

    fn name(&self) -> &str {
        &self.config.container
    }

    /// Where the old container waits during an update.
    fn aside(&self) -> String {
        format!("{}-before-update", self.config.container)
    }

    /// The image of a version that did not work here. Kept over the end of the program: every start
    /// would try it again otherwise, and that takes minutes.
    fn refused(&self) -> PathBuf {
        self.config.home.join("refused-version")
    }

    fn refuse(&self, image: &str) {
        let kept = fs::create_dir_all(&self.config.home).and_then(|()| fs::write(self.refused(), image));
        if let Err(error) = kept {
            tracing::warn!(%error, "the version will be tried again");
        }
    }

    /// The agent's container. One that an interrupted update left aside comes back under its name.
    async fn container(&self) -> Result<Option<Container>, AgentError> {
        let found = self.api.container(self.name()).await.map_err(failed)?;
        if found.is_some() || self.api.container(&self.aside()).await.map_err(failed)?.is_none() {
            return Ok(found);
        }
        tracing::warn!("an update was interrupted: the old version comes back");
        self.api.rename(&self.aside(), self.name()).await.map_err(failed)?;
        self.api.container(self.name()).await.map_err(failed)
    }

    // ---- the image ----

    /// One download from beginning to end.
    async fn pull_once(&self, layers: &mut Layers, progress: InstallProgress<'_>) -> Result<(), ApiError> {
        let mut silence = SILENCE;
        let storage = self.storage().await;
        let before = look(storage.as_ref()).await;
        let mut stored = before.clone();
        let mut pull = self.api.pull(&self.config.image).await?;
        let mut told: Option<(Phase, Instant)> = None;
        let mut heard = Instant::now();
        loop {
            if let Ok(said) = timeout(PAUSE, pull.next(true)).await {
                let Some(said) = said? else { return Ok(()) };
                heard = Instant::now();
                if !layers.hear(&said) {
                    continue;
                }
                if self.engine == EngineKind::Podman {
                    silence = PODMAN_SILENCE;
                }
            } else {
                let now = look(storage.as_ref()).await;
                if now != stored {
                    heard = Instant::now();
                    layers.see(&before, &now);
                    stored = now;
                }
                // The engine may unpack for minutes without a word.
                if !layers.all_loaded() && heard.elapsed() > silence {
                    return Err(late());
                }
            }
            if layers.arriving {
                self.arriving.store(true, Ordering::Relaxed);
            }
            let (phase, done, total) = layers.meter();
            if told.is_none_or(|(last, at)| last != phase || at.elapsed() > Duration::from_millis(200)) {
                progress(phase, done, total);
                told = Some((phase, Instant::now()));
            }
        }
    }

    /// Downloads the image; a broken connection is tried again, the finished layers stay.
    async fn pull(&self, progress: Option<InstallProgress<'_>>) -> Result<(), AgentError> {
        let _download = Download(&self.arriving);
        let (mut tries, mut best) = (0, 0);
        let mut sizes = HashMap::new();
        loop {
            if progress.is_some() && sizes.is_empty() {
                sizes = self.sizes().await;
            }
            let mut layers = Layers::new(&sizes, self.engine);
            let done = self.pull_once(&mut layers, progress.unwrap_or(&|_, _, _| {})).await;
            let Err(error) = done else { return Ok(()) };
            if error.says(NO_SPACE) || error.says(NO_IMAGE) {
                return Err(failed(error));
            }
            tries = if layers.finished() > best { 1 } else { tries + 1 };
            best = best.max(layers.finished());
            if tries >= TRIES {
                return Err(AgentError::Download(error.to_string()));
            }
            tracing::warn!(%error, tries, "the download stopped");
            sleep(Duration::from_secs(2_u64.pow(tries))).await;
        }
    }

    async fn storage(&self) -> Option<Storage> {
        if self.engine != EngineKind::Podman {
            return None;
        }
        Storage::new(&self.api.podman().await.ok()?)
    }

    async fn sizes(&self) -> HashMap<String, u64> {
        let Ok(arch) = self.api.arch().await else { return HashMap::new() };
        layer_sizes(&self.config.image, &arch).await.unwrap_or_default()
    }

    /// Downloads the newest version. One that was downloaded earlier and never came to work goes.
    async fn fetch(&self, progress: Option<InstallProgress<'_>>) -> Result<(), AgentError> {
        let before = self.api.image(&self.config.image).await.map_err(failed)?;
        self.pull(progress).await?;
        let newest = self.api.image(&self.config.image).await.map_err(failed)?;
        if let (Some(before), Some(newest), Some(container)) = (before, newest, self.container().await?)
            && !same_image(&before.id, &newest.id)
            && !same_image(&before.id, &container.image)
        {
            self.drop_image(&before.id).await;
        }
        Ok(())
    }

    /// Is another version downloaded than the container's, one that was not refused?
    async fn newer(&self, container: &Container) -> Result<bool, AgentError> {
        let Some(newest) = self.api.image(&self.config.image).await.map_err(failed)? else {
            return Ok(false);
        };
        let refused =
            fs::read_to_string(self.refused()).is_ok_and(|refused| same_image(&refused, &newest.id));
        Ok(!refused && !same_image(&newest.id, &container.image))
    }

    /// Deletes an image unless some name or container still needs it.
    async fn drop_image(&self, id: &str) {
        let Ok(Some(image)) = self.api.image(id).await else { return };
        if image.named() {
            return;
        }
        if let Err(error) = self.api.remove_image(id).await {
            tracing::info!(%error, "the old image stays");
        }
    }

    // ---- the container ----

    /// Creates it and starts it. A port that somebody took in the meantime is changed for a free one.
    async fn create(&self, image: &str, mut ports: Ports) -> Result<(), AgentError> {
        self.memory.lock().await.port = None;
        for _ in 0..3 {
            let mut spec = spec(&self.config, image, ports);
            if self.engine == EngineKind::Podman {
                // The network `podman run` gives an ordinary user. Over the API Podman makes a bridge
                // like Docker's, and that takes firewall tools the computer may not have.
                spec["HostConfig"]["NetworkMode"] = json!("private");
            }
            self.api.create(self.name(), &spec).await.map_err(failed)?;
            match self.api.start(self.name()).await {
                Err(error) if error.says(PORT_TAKEN) => {
                    self.api.remove(self.name()).await.map_err(failed)?;
                    ports = Ports::pick().await.map_err(no_port)?;
                }
                started => return started.map_err(not_started),
            }
        }
        Err(AgentError::NotStarted("every port is taken".into()))
    }

    /// Until the agent answers for the first time.
    async fn wait(&self) -> Result<(), AgentError> {
        let began = Instant::now();
        let (mut restarts, mut falls) = (None, 0);
        loop {
            if self.health().await.is_some() {
                return Ok(());
            }
            let fall = match self.api.container(self.name()).await {
                Ok(Some(Container { state, restart_count, .. })) => {
                    let again = restarts.replace(restart_count).is_some_and(|last| last < restart_count);
                    (again || state.restarting || !state.running)
                        .then(|| format!("the container ended with code {}", state.exit_code))
                }
                Ok(None) => return Err(AgentError::NotStarted("the container is gone".into())),
                Err(error) => Some(error.to_string()),
            };
            // The engine starts a fallen container again: once or twice is forgiven.
            falls += u32::from(fall.is_some());
            if let Some(reason) = fall.filter(|_| falls == 5) {
                return Err(AgentError::NotStarted(reason));
            }
            if began.elapsed() > Duration::from_secs(HEALTH_TIMEOUT_S) {
                return Err(AgentError::NotStarted(format!("no answer in {HEALTH_TIMEOUT_S} seconds")));
            }
            sleep(Duration::from_secs(1)).await;
        }
    }

    /// Until OpenClaw works in a new version too: the first answer comes before it starts. The cloud
    /// starts it only for an agent that is signed in and may work, so any other is good as it is.
    async fn prove(&self) -> Result<(), AgentError> {
        let began = Instant::now();
        let (mut since, mut last) = (began, Condition::Silent);
        let (mut process, mut falls) = (None, 0);
        loop {
            let health = self.health().await;
            if let Some(seen) = health.as_ref().and_then(|(health, _)| health.openclaw.container_id.clone()) {
                falls += u32::from(process.as_ref().is_some_and(|last| *last != seen));
                process = Some(seen);
            }
            // Its connection to the cloud crashes again and again: the old version is the better one.
            if health.as_ref().is_some_and(|(health, _)| health.status == "unhealthy") {
                return Err(AgentError::NotStarted("its connection to the cloud crashed".into()));
            }
            let condition = health.map_or(Condition::Silent, |(health, now)| health.condition(now));
            if std::mem::discriminant(&condition) != std::mem::discriminant(&last) {
                since = Instant::now();
            }
            last = condition;
            let (lasts, late) = (since.elapsed() > LASTS, began.elapsed() > PROOF);
            match &last {
                Condition::Working if self.openclaw_answers().await => return Ok(()),
                Condition::SignedOut | Condition::InCloud | Condition::MovingIn | Condition::Stuck => {
                    return Ok(());
                }
                Condition::Idle | Condition::Offline | Condition::Elsewhere if lasts => return Ok(()),
                Condition::Broken(error) if lasts || late => {
                    return Err(AgentError::NotStarted(format!("OpenClaw does not start: {error}")));
                }
                Condition::Silent if lasts || late => {
                    return Err(AgentError::NotStarted("no answer after the first one".into()));
                }
                _ if late && falls > 2 => {
                    return Err(AgentError::NotStarted(format!("OpenClaw ended {falls} times")));
                }
                // Slow is not broken.
                _ if late => return Ok(()),
                _ => {}
            }
            sleep(Duration::from_secs(2)).await;
        }
    }

    /// Its process runs well before OpenClaw answers. An older agent cannot tell.
    async fn openclaw_answers(&self) -> bool {
        match self.ask(Method::GET, "/activity", None, ANSWER).await {
            Ok((200, activity)) => activity["state"] != "stopped" && activity["running"].is_array(),
            Ok((404, _)) => true,
            _ => false,
        }
    }

    /// Puts a new container in the place of the present one. If it does not work, the old one runs
    /// again. The program may be killed at any point: [`Self::container`] and [`Agent::start`] mend it.
    async fn replace(&self, old: &Container, image: &str, ports: Ports) -> Result<(), AgentError> {
        let aside = async {
            if old.state.running {
                self.api.stop(self.name(), STOP_TIMEOUT_S).await?;
            }
            self.api.rename(self.name(), &self.aside()).await
        };
        if let Err(error) = aside.await {
            // Nothing has changed yet, except that it may be stopped.
            let _ = self.api.start(self.name()).await;
            return Err(failed(error));
        }
        let started = match self.create(image, ports).await {
            // The same version in another place has nothing to prove.
            Ok(()) if image == old.image => self.wait().await,
            Ok(()) => self.works().await,
            error => error,
        };
        self.settle(started).await?.map_or(Ok(()), Err)
    }

    async fn works(&self) -> Result<(), AgentError> {
        self.wait().await?;
        self.prove().await
    }

    /// Starts a stopped container in the downloaded version. When that one does not work, the version
    /// that was here is as good a start.
    async fn start_newer(&self, old: &Container, ports: Ports) -> Result<(), AgentError> {
        let changed = self.replace(old, &self.config.image, ports).await;
        if changed.is_err() && matches!(self.look().await, Ok(Here::Running)) {
            return Ok(());
        }
        changed
    }

    /// `false`: there is nothing to change to.
    async fn change_to_newest(&self) -> Result<bool, AgentError> {
        let Some(old) = self.container().await? else { return Ok(false) };
        if !self.newer(&old).await? {
            return Ok(false);
        }
        self.replace(&old, &self.config.image, Ports::of(&old)).await.map(|()| true)
    }

    /// Downloads the newest version and changes to it. `false`: it is the one that is here.
    async fn renewed(&self, progress: InstallProgress<'_>) -> Result<bool, AgentError> {
        self.fetch(Some(progress)).await?;
        progress(Phase::Start, 0, 0);
        self.finish_update().await?;
        self.change_to_newest().await
    }

    /// An update was interrupted while the new version was starting.
    async fn finish_update(&self) -> Result<(), AgentError> {
        if self.api.container(&self.aside()).await.map_err(failed)?.is_some() {
            self.settle(self.works().await).await?;
        }
        Ok(())
    }

    /// The new container stands beside the old one: the one that works stays. The reason, when that
    /// is the old one.
    async fn settle(&self, started: Result<(), AgentError>) -> Result<Option<AgentError>, AgentError> {
        let Err(error) = started else {
            let old = self.api.container(&self.aside()).await;
            if let Err(error) = self.api.remove(&self.aside()).await {
                tracing::warn!(%error, "the old container stays until the next start");
            } else if let Ok(Some(old)) = old {
                self.drop_image(&old.image).await;
            }
            return Ok(None);
        };
        tracing::error!(%error, "the new version does not work, back to the old one");
        if let (AgentError::NotStarted(_), Ok(Some(new))) = (&error, self.api.container(self.name()).await) {
            self.refuse(&new.image);
        }
        self.api.remove(self.name()).await.map_err(failed)?;
        self.api.rename(&self.aside(), self.name()).await.map_err(failed)?;
        self.memory.lock().await.port = None;
        self.api.start(self.name()).await.map_err(not_started)?;
        Ok(Some(error))
    }

    // ---- the control API inside ----

    async fn port(&self) -> Result<u16, AgentError> {
        let mut memory = self.memory.lock().await;
        if let Some(port) = memory.port {
            return Ok(port);
        }
        let container = self.api.container(self.name()).await.map_err(failed)?;
        let port =
            container.filter(|container| container.state.running).and_then(|there| there.port(CONTROL_PORT));
        memory.port = port;
        port.ok_or_else(|| AgentError::Failed("the agent does not run".into()))
    }

    async fn key(&self) -> Result<String, AgentError> {
        let mut memory = self.memory.lock().await;
        if let Some(key) = &memory.key {
            return Ok(key.clone());
        }
        let file = self.api.read_file(self.name(), &format!("{DATA}/secrets.json")).await.map_err(failed)?;
        let secrets = file.and_then(|file| serde_json::from_slice::<Value>(&file).ok()).unwrap_or_default();
        let Some(key) = secrets["local_api_key"].as_str() else {
            return Err(AgentError::Failed("the agent has no key yet".into()));
        };
        Ok(memory.key.insert(key.to_owned()).clone())
    }

    async fn health(&self) -> Option<(Health, DateTime<Utc>)> {
        let port = self.port().await.ok()?;
        match request(port, Method::GET, "/health", "", None, HEALTH_ANSWER).await {
            Ok(answer) if answer.status == 200 => {
                serde_json::from_slice(&answer.body).ok().map(|health| (health, answer.at))
            }
            Ok(_) => None,
            Err(_) => {
                self.memory.lock().await.port = None;
                None
            }
        }
    }

    /// The status and the JSON of the answer.
    async fn ask(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        limit: Duration,
    ) -> Result<(u16, Value), AgentError> {
        let mut renewed = false;
        loop {
            let (port, key) = (self.port().await?, self.key().await?);
            let answer = request(port, method.clone(), path, &key, body, limit).await;
            let answer = match answer {
                Ok(answer) => answer,
                Err(error) => {
                    self.memory.lock().await.port = None;
                    return Err(AgentError::Failed(error.to_string()));
                }
            };
            if answer.status == 401 && !renewed {
                self.memory.lock().await.key = None;
                renewed = true;
                continue;
            }
            return Ok((answer.status, serde_json::from_slice(&answer.body).unwrap_or_default()));
        }
    }

    /// Changes what the agent thinks on. The agent answers 200 even when the change did not work out.
    async fn change_plan(&self, path: &str) -> Result<(), AgentError> {
        let (status, body) = self.ask(Method::POST, path, None, PLAN_ANSWER).await?;
        if status != 200 {
            return Err(refusal(status, &body));
        }
        match body["error"].as_str() {
            Some(error) => Err(AgentError::Failed(error.to_owned())),
            None if body["applied"] == true => Ok(()),
            None => Err(AgentError::Failed("the change was not applied".into())),
        }
    }

    // ---- a plan's sign-in ----

    fn as_node<'a>(cmd: &'a [&'a str], terminal: Option<(u16, u16)>) -> Exec<'a> {
        let env: &[&str] = match terminal {
            Some(_) => &["HOME=/home/node", "TERM=xterm-256color"],
            None => &["HOME=/home/node"],
        };
        Exec { cmd, user: "node", env, dir: "/app", terminal }
    }

    /// Ends a command of a sign-in, which an engine lets run on when the program hangs up: first as
    /// its owner would, and it cleans up after itself, then by force. `false` for the latter.
    async fn end(&self, mut running: Running, politely: &[u8], pattern: &str) -> bool {
        let by_itself = async {
            let _ = running.write(politely).await;
            running.close_input().await;
            while running.read().await.is_some() {}
        };
        if timeout(Duration::from_secs(10), by_itself).await.is_ok() {
            return true;
        }
        let kill = async {
            let cmd = ["pkill", "-TERM", "-u", "node", "-f", pattern];
            let mut killer = self.api.exec(self.name(), Self::as_node(&cmd, None)).await?;
            while killer.read().await.is_some() {}
            Ok::<(), ApiError>(())
        };
        if !matches!(timeout(Duration::from_secs(10), kill).await, Ok(Ok(()))) {
            tracing::warn!("a sign-in was left running");
        }
        false
    }

    async fn follow_chatgpt(&self, mut running: Running, tell: mpsc::Sender<ChatgptEvent>) {
        let mut lines = Lines::default();
        // Why it came to nothing; `None` when the owner left.
        let reason = 'heard: loop {
            let piece = tokio::select! {
                piece = running.read() => piece,
                () = tell.closed() => break None,
            };
            match piece {
                Some((false, text)) => lines.push(&text),
                // Words for people at a terminal.
                Some((true, _)) => continue,
                None => {
                    let code = self.api.exit_code(&running.id).await.unwrap_or(-1);
                    break Some(format!("the sign-in ended with code {code}"));
                }
            }
            while let Some(line) = lines.next() {
                match chatgpt_event(&line) {
                    Some(ChatgptEvent::Failed(error)) => break 'heard Some(error),
                    Some(event) => {
                        let connected = event == ChatgptEvent::Connected;
                        let _ = tell.send(event).await;
                        if connected {
                            return;
                        }
                    }
                    None => {}
                }
            }
        };
        let ended = self.end(running, b"cancel\n", "sellerclaw_agent connect chatgpt").await;
        if !ended
            && let Err(error) = self.ask(Method::POST, "/ai-subscription/chatgpt/cancel", None, ANSWER).await
        {
            tracing::warn!(%error, "the sign-in at ChatGPT was not taken back");
        }
        if let Some(reason) = reason {
            let _ = tell.send(ChatgptEvent::Failed(reason)).await;
        }
    }
}

/// Podman unpacks onto the same disk, so a look may take long.
async fn look(storage: Option<&Storage>) -> Stored {
    let Some(storage) = storage.cloned() else { return Stored::default() };
    tokio::task::spawn_blocking(move || storage.look()).await.unwrap_or_default()
}

fn no_port(error: io::Error) -> AgentError {
    AgentError::NotStarted(error.to_string())
}

fn not_started(error: ApiError) -> AgentError {
    match failed(error) {
        AgentError::Failed(error) => AgentError::NotStarted(error),
        other => other,
    }
}

/// A refusal in the agent's words: `{"detail": "…"}` or `{"detail": {"code", "message"}}`.
fn refusal(status: u16, body: &Value) -> AgentError {
    let detail = &body["detail"];
    let words = detail["message"].as_str().or(detail.as_str()).unwrap_or("the agent refused");
    AgentError::Failed(format!("{words} ({status})"))
}

/// A line of `connect chatgpt --events`. `None` for what this program does not know.
fn chatgpt_event(line: &[u8]) -> Option<ChatgptEvent> {
    let said: Value = serde_json::from_slice(line).ok()?;
    let text = |name: &str| said[name].as_str().map(str::to_owned);
    match said["event"].as_str()? {
        "code" => {
            let (code, url) = (text("code")?, text("url")?);
            Some(if is_openai(&url) {
                ChatgptEvent::Code { code, url }
            } else {
                ChatgptEvent::Failed("the sign-in page is not OpenAI's".into())
            })
        }
        "connected" => Some(ChatgptEvent::Connected),
        "failed" => {
            let error = text("error").or(text("message")).unwrap_or_else(|| "no reason given".into());
            Some(ChatgptEvent::Failed(error))
        }
        _ => None,
    }
}

fn is_openai(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else { return false };
    let host = url.host_str().unwrap_or_default();
    let of = |own: &str| host.strip_suffix(own).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
    url.scheme() == "https" && (of("openai.com") || of("chatgpt.com"))
}

/// The agent's own file with the sign-in, in a tar archive. The agent runs as user 1000.
fn sign_in_file(account: &Account) -> io::Result<Vec<u8>> {
    let content = json!({
        "user_id": account.user_id,
        "user_email": account.user_email,
        "user_name": account.user_name,
        "agent_token": account.agent_token,
        "connected_at": Utc::now().to_rfc3339(),
    })
    .to_string();
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o600);
    header.set_uid(1000);
    header.set_gid(1000);
    header.set_mtime(u64::try_from(Utc::now().timestamp()).unwrap_or(0));
    let mut archive = tar::Builder::new(Vec::new());
    archive.append_data(&mut header, "agent_token.json", content.as_bytes())?;
    archive.into_inner()
}

/// Claude Code's window. Leaving it early ends the command.
struct ClaudePane {
    agent: ContainerAgent,
    exec: String,
    running: Option<Running>,
    turn: Option<OwnedMutexGuard<()>>,
}

#[async_trait]
impl Pane for ClaudePane {
    async fn read(&mut self) -> Option<Vec<u8>> {
        let piece = self.running.as_mut()?.read().await;
        if piece.is_none() {
            self.running = None;
        }
        piece.map(|(_, bytes)| bytes.to_vec())
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), AgentError> {
        match &mut self.running {
            Some(running) => running.write(bytes).await.map_err(failed),
            None => Ok(()),
        }
    }

    async fn resize(&mut self, cols: u16, rows: u16) -> Result<(), AgentError> {
        self.agent.api.resize(&self.exec, cols, rows).await.map_err(failed)
    }

    async fn succeeded(&mut self) -> bool {
        self.agent.api.exit_code(&self.exec).await == Ok(0)
    }
}

impl Drop for ClaudePane {
    fn drop(&mut self) {
        let (Some(running), Ok(runtime)) = (self.running.take(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        let (agent, turn) = (self.agent.clone(), self.turn.take());
        runtime.spawn(async move {
            agent.end(running, b"\x03", "claude auth login|sellerclaw_agent connect claude").await;
            drop(turn);
        });
    }
}

#[async_trait]
impl Agent for ContainerAgent {
    async fn look(&self) -> Result<Here, AgentError> {
        Ok(match self.container().await? {
            None => Here::Nothing,
            Some(container) if container.state.running => Here::Running,
            Some(_) => Here::Stopped,
        })
    }

    async fn install(&self, progress: InstallProgress<'_>) -> Result<(), AgentError> {
        if self.container().await?.is_some() {
            progress(Phase::Start, 0, 0);
            let started = match self.start().await {
                Ok(()) => self.wait().await,
                error => error,
            };
            let Err(error @ AgentError::NotStarted(_)) = started else { return started };
            tracing::warn!(%error, "what is here does not start: a newer version may");
            return match self.renewed(progress).await {
                Ok(true) => Ok(()),
                _ => Err(error),
            };
        }
        if self.api.image(&self.config.image).await.map_err(failed)?.is_none() {
            progress(Phase::Download, 0, 0);
            self.pull(Some(progress)).await?;
        } else {
            let _download = Download(&self.arriving);
            let mut layers = Layers::new(&self.sizes().await, self.engine);
            if let Err(error) = self.pull_once(&mut layers, progress).await {
                tracing::warn!(%error, "no look for a newer version, the downloaded one is used");
            }
        }
        progress(Phase::Start, 0, 0);
        let ports = Ports::pick().await.map_err(no_port)?;
        self.create(&self.config.image, ports).await?;
        self.wait().await
    }

    async fn start(&self) -> Result<(), AgentError> {
        let mut looks = 0;
        loop {
            let Some(container) = self.container().await? else {
                return Err(AgentError::NotStarted("there is no container".into()));
            };
            if container.state.running {
                break;
            }
            // An update that was interrupted is finished first, below.
            let finished = self.api.container(&self.aside()).await.map_err(failed)?.is_none();
            let newer = finished && self.newer(&container).await?;
            // Whoever holds a port may be on the way out: the last run of this container, for one.
            if Ports::of(&container).free().await {
                if newer {
                    return self.start_newer(&container, Ports::of(&container)).await;
                }
                match self.api.start(self.name()).await {
                    Err(error) if error.says(PORT_TAKEN) => {}
                    started => {
                        started.map_err(not_started)?;
                        break;
                    }
                }
            }
            if looks == 5 {
                tracing::warn!("another program took the agent's port: it moves to a free one");
                let ports = Ports::pick().await.map_err(no_port)?;
                if newer {
                    return self.start_newer(&container, ports).await;
                }
                return self.replace(&container, &container.image, ports).await;
            }
            looks += 1;
            sleep(Duration::from_secs(1)).await;
        }
        self.finish_update().await
    }

    async fn stop(&self) -> Result<(), AgentError> {
        self.api.stop(self.name(), STOP_TIMEOUT_S).await.map_err(failed)
    }

    async fn restart(&self) -> Result<(), AgentError> {
        self.stop().await?;
        self.start().await
    }

    async fn sign_out(&self) -> Result<(), AgentError> {
        if self.health().await.is_some() {
            self.ask(Method::POST, "/auth/disconnect", None, SIGN_OUT_ANSWER).await?;
        }
        Ok(())
    }

    async fn remove(&self, data: bool) -> Result<(), AgentError> {
        if let Err(error) = self.sign_out().await {
            tracing::warn!(%error, "the agent was not signed out");
        }
        let mut images = Vec::new();
        for name in [self.name(), &self.aside()] {
            let Some(container) = self.api.container(name).await.map_err(failed)? else { continue };
            if container.state.running {
                self.api.stop(name, STOP_TIMEOUT_S).await.map_err(failed)?;
            }
            self.api.remove(name).await.map_err(failed)?;
            images.push(container.image);
        }
        *self.memory.lock().await = Memory::default();
        let _ = fs::remove_file(self.refused());
        if let Err(error) = self.api.remove_image(&self.config.image).await {
            tracing::warn!(%error, "the image stays");
        }
        for image in images {
            self.drop_image(&image).await;
        }
        if data {
            self.api.remove_volume(&self.config.volume).await.map_err(failed)?;
        }
        Ok(())
    }

    async fn condition(&self) -> Condition {
        let health = self.health().await;
        let doing = health.as_ref().and_then(|(health, _)| health.now.clone());
        self.memory.lock().await.doing = doing.and_then(|doing| serde_json::from_value(doing).ok());
        health.map_or(Condition::Silent, |(health, now)| health.condition(now))
    }

    async fn doing(&self) -> Option<Doing> {
        self.memory.lock().await.doing.clone()
    }

    async fn details(&self) -> Result<Option<Details>, AgentError> {
        match self.ask(Method::GET, "/details", None, HEALTH_ANSWER).await? {
            (200, body) => {
                serde_json::from_value(body).map(Some).map_err(|error| AgentError::Failed(error.to_string()))
            }
            (404, _) => Ok(None),
            (status, body) => Err(refusal(status, &body)),
        }
    }

    async fn account(&self) -> Result<Option<Account>, AgentError> {
        let file =
            self.api.read_file(self.name(), &format!("{DATA}/agent_token.json")).await.map_err(failed)?;
        // The agent reads a damaged file as "not signed in" too.
        Ok(file.and_then(|file| serde_json::from_slice(&file).ok()))
    }

    async fn sign_in(&self, account: &Account) -> Result<(), AgentError> {
        let body = json!({
            "agent_token": account.agent_token,
            "user_id": account.user_id,
            "user_email": account.user_email,
            "user_name": account.user_name,
        });
        let mut said = self.ask(Method::POST, "/auth/token", Some(&body), SIGN_IN_ANSWER).await?;
        // OpenClaw of the account before this one did not let go of its files. After a restart
        // nothing runs yet that could hold them.
        if said.1["detail"]["code"] == "previous_account_in_the_way" {
            tracing::warn!("the previous account is in the way: the agent is restarted");
            self.restart().await?;
            self.wait().await?;
            said = self.ask(Method::POST, "/auth/token", Some(&body), SIGN_IN_ANSWER).await?;
        }
        let (status, answer) = said;
        match status {
            200..=299 => Ok(()),
            // An older agent takes it from its file, and only a start reads the file whole.
            404 | 405 => {
                let file = sign_in_file(account).map_err(|error| AgentError::Failed(error.to_string()))?;
                self.stop().await?;
                self.api.put_archive(self.name(), DATA, file).await.map_err(failed)?;
                self.start().await
            }
            _ => Err(refusal(status, &answer)),
        }
    }

    async fn fetch_update(&self) -> Result<bool, AgentError> {
        self.fetch(None).await?;
        let Some(container) = self.container().await? else { return Ok(false) };
        self.newer(&container).await
    }

    fn fetching(&self) -> bool {
        self.arriving.load(Ordering::Relaxed)
    }

    async fn pause(&self, long_waited: bool) -> Result<Pause, AgentError> {
        for wait in [Duration::ZERO, QUIET] {
            sleep(wait).await;
            match self.ask(Method::GET, "/activity", None, ANSWER).await? {
                (200, activity) if activity["safe_to_update"] == true => {}
                // With a task every ten minutes there is always one due soon.
                (200, activity) if long_waited && activity["state"] == "idle" => {}
                // An older agent cannot tell. After this one change it can, so it gets the change the
                // command makes: the container is asked to end and has time to.
                (404, _) => return Ok(Pause::Ready),
                _ => return Ok(Pause::Busy),
            }
        }
        let (status, answer) = self.ask(Method::POST, "/activity/pause", None, PAUSE_ANSWER).await?;
        let ready = status == 200 && matches!(answer["status"].as_str(), Some("ready" | "stopped"));
        Ok(if ready { Pause::Ready } else { Pause::Busy })
    }

    async fn update(&self) -> Result<(), AgentError> {
        self.change_to_newest().await.map(drop)
    }

    async fn renew(&self, progress: InstallProgress<'_>) -> Result<(), AgentError> {
        self.renewed(progress).await.map(drop)
    }

    async fn plan(&self) -> Result<Thinking, AgentError> {
        let (status, body) = self.ask(Method::GET, "/ai-subscription", None, ANSWER).await?;
        if status != 200 {
            return Err(refusal(status, &body));
        }
        let plan = match body["provider"].as_str() {
            Some("chatgpt") => Plan::Chatgpt,
            Some("claude") => Plan::Claude,
            _ => Plan::Credits,
        };
        // The last look may still have been at the plan before this one.
        let (seen, now) = (&body["status"], &body["provider"]);
        let signed_out = now.is_string() && seen["provider"] == *now && seen["state"] == "signed_out";
        Ok(Thinking { plan, signed_out })
    }

    async fn connect_chatgpt(&self) -> Result<mpsc::Receiver<ChatgptEvent>, AgentError> {
        let turn = self.signing_in.clone().lock_owned().await;
        let cmd = ["python", "-m", "sellerclaw_agent", "connect", "chatgpt", "--events"];
        let running = self.api.exec(self.name(), Self::as_node(&cmd, None)).await.map_err(failed)?;
        let (tell, events) = mpsc::channel(8);
        let agent = self.clone();
        tokio::spawn(async move {
            agent.follow_chatgpt(running, tell).await;
            drop(turn);
        });
        Ok(events)
    }

    async fn claude_pane(&self, cols: u16, rows: u16) -> Result<Box<dyn Pane>, AgentError> {
        let turn = self.signing_in.clone().lock_owned().await;
        let cmd = ["python", "-m", "sellerclaw_agent", "connect", "claude", "--sign-in"];
        let exec = Self::as_node(&cmd, Some((cols, rows)));
        let running = self.api.exec(self.name(), exec).await.map_err(failed)?;
        let exec = running.id.clone();
        Ok(Box::new(ClaudePane { agent: self.clone(), exec, running: Some(running), turn: Some(turn) }))
    }

    async fn use_claude(&self) -> Result<(), AgentError> {
        self.change_plan("/ai-subscription/claude/activate").await
    }

    async fn use_credits(&self) -> Result<(), AgentError> {
        self.change_plan("/ai-subscription/disconnect").await
    }

    async fn disk_used(&self) -> Option<u64> {
        self.api.usage(DISK_ANSWER).await.ok()?.of(self.name(), &self.config.volume)
    }

    async fn log_tail(&self, lines: u32) -> String {
        self.api.logs(self.name(), lines).await.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real answer of agent 5.2.0, signed in while the cloud could not be reached.
    const HEALTH: &str = include_str!("../tests/fixtures/health.json");
    const NOW: &str = "2026-12-24T12:00:00Z";

    /// The recorded answer as it would be on a good day, with these fields changed.
    fn condition(changes: &[(&str, Value)]) -> Condition {
        let mut health: Value = serde_json::from_str(HEALTH).unwrap();
        let good_day = [
            ("/status", json!("healthy")),
            ("/session/connected", json!(true)),
            ("/openclaw/status", json!("running")),
            ("/tasks/ping_loop/consecutive_errors", json!(0)),
            ("/tasks/ping_loop/last_success_at", json!("2026-12-24T11:59:52.123456+00:00")),
        ];
        for (path, value) in good_day.iter().chain(changes) {
            *health.pointer_mut(path).unwrap() = value.clone();
        }
        serde_json::from_value::<Health>(health).unwrap().condition(NOW.parse().unwrap())
    }

    #[test]
    fn a_recorded_answer_without_the_cloud_is_offline() {
        let health: Health = serde_json::from_str(HEALTH).unwrap();
        assert_eq!(health.condition(Utc::now()), Condition::Offline);
    }

    #[test]
    fn what_the_agent_says_is_what_the_owner_sees() {
        const CODE: &str = "/tasks/ping_loop/last_error_code";
        const ERRORS: &str = "/tasks/ping_loop/consecutive_errors";
        const HEARD: &str = "/tasks/ping_loop/last_success_at";
        let refused = |code: &str| {
            condition(&[("/session/connected", json!(false)), (ERRORS, json!(4)), (CODE, json!(code))])
        };
        let disconnected = json!({ "command_type": "disconnect", "outcome": "completed", "error": null });

        assert_eq!(condition(&[]), Condition::Working);
        assert_eq!(condition(&[("/session/signed_in", json!(false))]), Condition::SignedOut);
        assert_eq!(refused("agent_runs_in_cloud"), Condition::InCloud);
        assert_eq!(refused("agent_move_in_progress"), Condition::MovingIn);
        assert_eq!(refused("agent_connection_already_active"), Condition::Elsewhere);
        assert_eq!(refused("agent_runs_on_computer"), Condition::Offline);
        assert_eq!(condition(&[(ERRORS, json!(1))]), Condition::Offline);
        assert_eq!(condition(&[(HEARD, json!("2026-12-24T11:58:00+00:00"))]), Condition::Offline);
        assert_eq!(condition(&[("/status", json!("unhealthy"))]), Condition::Stuck);

        // Sent away by the cloud; the same while the last word still has to reach it.
        let away = ("/last_command", disconnected);
        assert_eq!(condition(&[("/session/connected", json!(false)), away.clone()]), Condition::Stuck);
        assert_eq!(condition(&[away]), Condition::Working);

        // Signed in a moment ago, also after another account; started a moment ago.
        assert_eq!(
            condition(&[("/session/connected", json!(false)), (HEARD, json!(null))]),
            Condition::Starting
        );
        let long_ago = json!("2026-12-23T11:58:00+00:00");
        assert_eq!(
            condition(&[("/session/connected", json!(false)), (HEARD, long_ago)]),
            Condition::Starting
        );
        assert_eq!(condition(&[(HEARD, json!(null))]), Condition::Starting);

        assert_eq!(condition(&[("/openclaw/status", json!("starting"))]), Condition::Starting);
        assert_eq!(condition(&[("/openclaw/status", json!("stopped"))]), Condition::Idle);
        let broken = [("/openclaw/status", json!("error")), ("/openclaw/error", json!("no config"))];
        assert_eq!(condition(&broken), Condition::Broken("no config".into()));
    }

    /// Everything the meter showed during a recorded pull.
    fn replay(engine: EngineKind, recorded: &str, sizes: &HashMap<String, u64>) -> Vec<(Phase, u64, u64)> {
        let mut layers = Layers::new(sizes, engine);
        let said = recorded.lines().filter_map(|line| serde_json::from_str::<Said>(line).ok());
        said.filter_map(|said| layers.hear(&said).then(|| layers.meter())).collect()
    }

    /// Of `nginx:1.27-alpine`, which both engines downloaded for the record.
    fn sizes() -> HashMap<String, u64> {
        let sizes = [
            ("f18232174bc9", 3_642_247),
            ("61ca4f733c80", 1_791_436),
            ("b464cfdf2a63", 629),
            ("d7e507024086", 955),
            ("81bd8ed7ec67", 402),
            ("197eb75867ef", 1_209),
            ("34a64644b756", 1_397),
            ("39c2ddfd6010", 15_522_356),
        ];
        sizes.map(|(id, size)| (id.to_owned(), size)).into()
    }

    #[test]
    fn the_meter_follows_docker_through_a_bad_connection() {
        let sizes = sizes();
        let all: u64 = sizes.values().sum();
        let meter = replay(EngineKind::Docker, include_str!("../tests/fixtures/pull-docker.jsonl"), &sizes);
        assert!(meter.iter().all(|(_, done, total)| *total == all && done <= total));
        // One layer was here already.
        assert_eq!(meter[0], (Phase::Download, 3_642_247, all));
        let unpack = meter.iter().position(|(phase, ..)| *phase == Phase::Unpack).unwrap();
        assert!(meter[unpack..].iter().all(|(phase, ..)| *phase == Phase::Unpack));
        assert!(meter[unpack..].is_sorted_by_key(|(_, done, _)| *done));
        assert_eq!(meter.last(), Some(&(Phase::Unpack, all, all)));
    }

    #[test]
    fn a_new_version_is_told_from_a_mere_look() {
        let arrives = |lines: &[Value]| {
            let mut layers = Layers::new(&HashMap::new(), EngineKind::Podman);
            for line in lines {
                layers.hear(&serde_json::from_value(line.clone()).unwrap());
            }
            layers.arriving
        };
        let said = |status: &str, done: u64| json!({ "id": "f18232174bc9", "status": status, "progressDetail": { "current": done, "total": 3_642_247 } });
        assert!(!arrives(&[said("Pulling fs layer", 0), said("Already exists", 0)]));
        assert!(!arrives(&[said("Downloading", 9_000), said("Download complete", 0)]), "the settings alone");
        assert!(arrives(&[said("Downloading", 9_000), said("Downloading", 2_000_000)]));
    }

    #[test]
    fn the_meter_of_podman_knows_no_unpacking() {
        let sizes = sizes();
        let all: u64 = sizes.values().sum();
        let meter = replay(EngineKind::Podman, include_str!("../tests/fixtures/pull-podman.jsonl"), &sizes);
        let unpack = meter.iter().position(|(phase, ..)| *phase == Phase::Unpack).unwrap();
        assert!(meter[..unpack].iter().all(|(_, done, total)| *total == all && done < total));
        assert!(meter[..unpack].iter().any(|(_, done, _)| *done > 0));
        // The settings of the image come last, and the meter does not go back for them.
        assert!(meter[unpack..].iter().all(|shown| *shown == (Phase::Unpack, 0, 0)));
    }

    #[test]
    fn the_storage_of_podman_tells_when_everything_arrived_and_how_the_unpacking_goes() {
        let ids = ["aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc"].map(str::to_owned);
        let [here, small, big] = ids.clone();
        let sizes: HashMap<String, u64> = ids.into_iter().zip([5, 20, 300]).collect();
        let stored = |bytes: u64, layers: &[&String]| Stored {
            downloads: [("another".into(), 1000), ("ours".into(), bytes)].into(),
            layers: layers.iter().map(|id| (*id).clone()).collect(),
        };
        let mut before = stored(0, &[&here]);
        before.downloads.remove(std::ffi::OsStr::new("ours"));
        let said = |status: &str| json!({ "id": big, "status": status, "progressDetail": { "current": 290, "total": 300 } });

        let mut layers = Layers::new(&sizes, EngineKind::Podman);
        layers.hear(&serde_json::from_value(said("Downloading")).unwrap());
        layers.see(&before, &stored(319, &[&here]));
        assert_eq!(layers.meter(), (Phase::Download, 295, 325));
        // The last bytes come without a word of the engine.
        layers.see(&before, &stored(320, &[&here]));
        assert_eq!(layers.meter(), (Phase::Unpack, 5, 325));
        layers.see(&before, &stored(320, &[&here, &small]));
        assert_eq!(layers.meter(), (Phase::Unpack, 25, 325));
        layers.see(&before, &stored(320, &[&here, &small, &big]));
        assert_eq!(layers.meter(), (Phase::Unpack, 325, 325));

        // Without the list more layers may come than those that were named.
        let mut layers = Layers::new(&HashMap::new(), EngineKind::Podman);
        layers.hear(&serde_json::from_value(said("Download complete")).unwrap());
        layers.see(&before, &stored(320, &[&here, &big]));
        assert_eq!(layers.meter().0, Phase::Download);
    }

    #[test]
    fn without_the_list_the_meter_of_podman_stays_at_the_download() {
        let meter =
            replay(EngineKind::Podman, include_str!("../tests/fixtures/pull-podman.jsonl"), &HashMap::new());
        // Nor is there a total: more layers may come than those that were named.
        assert!(meter.iter().all(|(phase, _, total)| *phase == Phase::Download && *total == 0));
        assert!(meter.is_sorted_by_key(|(_, done, _)| *done));
    }

    #[test]
    fn a_total_is_shown_only_once_it_is_known() {
        let meter =
            replay(EngineKind::Docker, include_str!("../tests/fixtures/pull-docker.jsonl"), &HashMap::new());
        let known = meter.iter().position(|(_, _, total)| *total > 0).unwrap();
        assert!(meter[..known].iter().any(|(_, done, _)| *done > 0));
        assert!(meter[known..].windows(2).all(|pair| pair[0].2 == pair[1].2));
    }

    #[test]
    fn seconds_are_not_bytes() {
        let line =
            r#"{"id":"aaaaaaaaaaaa","status":"Extracting","progressDetail":{"current":3,"units":"s"}}"#;
        let line = [
            r#"{"id":"aaaaaaaaaaaa","status":"Downloading","progressDetail":{"current":5,"total":900}}"#,
            line,
        ];
        assert_eq!(
            replay(EngineKind::Docker, &line.join("\n"), &HashMap::new()).last(),
            Some(&(Phase::Unpack, 0, 900))
        );
    }

    /// Windows refuses a port of a range it keeps to itself, as Linux does with the first thousand.
    #[tokio::test]
    async fn a_port_the_system_does_not_give_is_not_free() {
        let refused = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 1));
        if refused.is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied) {
            assert!(!free(1).await);
            assert_ne!(pick(1).await.unwrap(), 1);
        }
    }

    #[test]
    fn only_openais_own_pages_are_opened() {
        for good in ["https://auth.openai.com/codex/device", "https://chatgpt.com/auth", "https://openai.com"]
        {
            assert!(is_openai(good), "{good}");
        }
        for bad in [
            "http://auth.openai.com/",
            "https://openai.com.example.com/",
            "https://notopenai.com/",
            "https://openai.com@example.com/",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!is_openai(bad), "{bad}");
        }
    }
}
