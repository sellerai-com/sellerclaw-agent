//! The Docker API over an engine's connection: the few calls [`crate::container`] makes, in the form
//! that Docker, Podman's compatibility API and Docker inside WSL all understand.

use std::collections::HashMap;
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{CONNECTION, CONTENT_TYPE, HOST, UPGRADE};
use hyper::upgrade::Upgraded;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::OnceCell;
use tokio::time::timeout;

use crate::engine::Engine;
use crate::host::Stream;

/// The newest version of the API this was tried with. An older engine names its own.
const NEWEST: (u32, u32) = (1, 49);
const ANSWER: Duration = Duration::from_secs(60);
/// Creating or deleting a container of a big image takes minutes on a busy disk.
const WORK: Duration = Duration::from_secs(300);
/// Tens of thousands of files, one after another, on a slow and busy disk.
const DELETE: Duration = Duration::from_secs(30 * 60);
/// A download that says nothing for so long is dead: the registry's connection hangs.
pub(crate) const SILENCE: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// No connection, a broken one, or no answer in time.
    #[error("{0}")]
    Io(String),
    /// The engine answered with a refusal.
    #[error("{message} ({status})")]
    Refused { status: u16, message: String },
}

impl ApiError {
    fn io(error: &dyn Error) -> Self {
        let mut text = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            text = format!("{text}: {cause}");
            source = cause.source();
        }
        Self::Io(text)
    }

    pub fn is(&self, code: u16) -> bool {
        matches!(self, Self::Refused { status, .. } if *status == code)
    }

    /// Does the refusal say one of these, in lower case?
    pub fn says(&self, words: &[&str]) -> bool {
        let Self::Refused { message, .. } = self else { return false };
        let message = message.to_lowercase();
        words.iter().any(|word| message.contains(word))
    }
}

pub(crate) fn late() -> ApiError {
    ApiError::Io("no answer in time".into())
}

/// `None` for what is not there.
fn found<T>(answer: Result<T, ApiError>) -> Result<Option<T>, ApiError> {
    match answer {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.is(404) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Fine as well when it is not there, or is already so.
fn settled(answer: Result<Reply, ApiError>) -> Result<(), ApiError> {
    match answer {
        Err(error) if !error.is(404) && !error.is(304) => Err(error),
        _ => Ok(()),
    }
}

/// Ends the connection's task, and with it the connection.
struct Connection(tokio::task::JoinHandle<()>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// An answer and the connection it still comes through. Dropping it halfway hangs up.
pub(crate) struct Reply {
    pub response: Response<Incoming>,
    connection: Connection,
}

impl Reply {
    pub async fn bytes(self) -> Result<Bytes, ApiError> {
        let body = self.response.into_body().collect().await.map_err(|error| ApiError::io(&error))?;
        Ok(body.to_bytes())
    }
}

/// One request over a connection of its own.
pub(crate) async fn exchange(stream: Stream, request: Request<Full<Bytes>>) -> Result<Reply, ApiError> {
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| ApiError::io(&error))?;
    let connection = Connection(tokio::spawn(async move {
        // Its error reaches the request as well.
        let _ = connection.with_upgrades().await;
    }));
    let response = sender.send_request(request).await.map_err(|error| ApiError::io(&error))?;
    Ok(Reply { response, connection })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Image {
    pub id: String,
    /// Unpacked.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    repo_tags: Option<Vec<String>>,
}

impl Image {
    /// Some name still leads to it.
    pub fn named(&self) -> bool {
        self.repo_tags.as_ref().is_some_and(|tags| !tags.is_empty())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Container {
    /// The id of the image it was made from.
    pub image: String,
    pub state: State,
    /// How often the engine started it again by itself.
    #[serde(default)]
    pub restart_count: i64,
    #[serde(default)]
    host_config: HostConfig,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct State {
    pub running: bool,
    pub restarting: bool,
    pub exit_code: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct HostConfig {
    port_bindings: Option<HashMap<String, Option<Vec<Binding>>>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Binding {
    host_port: String,
}

impl Container {
    /// Where this port of the container is on the computer.
    pub fn port(&self, inside: u16) -> Option<u16> {
        let bindings = self.host_config.port_bindings.as_ref()?.get(&format!("{inside}/tcp"))?;
        bindings.as_ref()?.first()?.host_port.parse().ok()
    }
}

/// Bytes on the disk, as far as the engine tells them.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Usage {
    images: Option<Vec<Image>>,
    containers: Option<Vec<ContainerUsage>>,
    volumes: Option<Vec<VolumeUsage>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct ContainerUsage {
    names: Option<Vec<String>>,
    #[serde(rename = "ImageID")]
    image: String,
    size_rw: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct VolumeUsage {
    name: String,
    usage_data: Option<VolumeSize>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct VolumeSize {
    size: i64,
}

impl Usage {
    /// The container, its image and its volume together. `None` without the container.
    pub fn of(&self, container: &str, volume: &str) -> Option<u64> {
        let named = |names: &Option<Vec<String>>| {
            names.iter().flatten().any(|name| name.trim_start_matches('/') == container)
        };
        let container = self.containers.iter().flatten().find(|other| named(&other.names))?;
        let image = self.images.iter().flatten().find(|image| same_image(&image.id, &container.image))?;
        let volume = self.volumes.iter().flatten().find(|other| other.name == volume);
        let kept = volume.and_then(|volume| volume.usage_data.as_ref()).map_or(0, |usage| usage.size);
        // -1 stands for "not measured".
        let measured = |size: i64| u64::try_from(size).unwrap_or(0);
        Some(image.size + measured(container.size_rw) + measured(kept))
    }
}

/// Podman writes the ids of images without `sha256:` in some places.
pub fn same_image(one: &str, other: &str) -> bool {
    one.trim_start_matches("sha256:") == other.trim_start_matches("sha256:")
}

/// One line of a pull.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Said {
    /// The first twelve characters of the layer's digest.
    pub id: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "progressDetail")]
    pub progress: Option<Counted>,
    error: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Counted {
    current: u64,
    total: u64,
    /// `s` when Docker counts seconds here instead of bytes.
    units: Option<String>,
}

impl Counted {
    /// Bytes done and in all.
    pub fn bytes(&self) -> Option<(u64, u64)> {
        self.units.is_none().then_some((self.current, self.total))
    }
}

/// A download that goes on as long as this is held; the engine keeps the finished layers.
pub struct Pull {
    reply: Reply,
    lines: Lines,
}

impl Pull {
    /// `None` when the image is here. `patient`: the engine may be silent for as long as it wants.
    /// Nothing is lost when the call is dropped.
    pub async fn next(&mut self, patient: bool) -> Result<Option<Said>, ApiError> {
        loop {
            if let Some(line) = self.lines.next() {
                let said: Said = serde_json::from_slice(&line).map_err(|error| ApiError::io(&error))?;
                return match said.error {
                    Some(message) => Err(ApiError::Refused { status: 500, message }),
                    None => Ok(Some(said)),
                };
            }
            let frame = self.reply.response.body_mut().frame();
            let frame =
                if patient { frame.await } else { timeout(SILENCE, frame).await.map_err(|_| late())? };
            match frame {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        self.lines.push(&data);
                    }
                }
                Some(Err(error)) => return Err(ApiError::io(&error)),
                None if self.lines.0.is_empty() => return Ok(None),
                None => self.lines.push(b"\n"),
            }
        }
    }
}

/// Cuts a stream into lines; what follows the last one waits for the rest.
#[derive(Default)]
pub(crate) struct Lines(BytesMut);

impl Lines {
    pub fn push(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    /// The next whole line that is not empty.
    pub fn next(&mut self) -> Option<Bytes> {
        loop {
            let end = self.0.iter().position(|byte| *byte == b'\n')?;
            let line = self.0.split_to(end + 1).freeze();
            if !line.trim_ascii().is_empty() {
                return Some(line);
            }
        }
    }
}

/// Takes apart the output of a command without a terminal: eight bytes of header, then the text.
#[derive(Default)]
struct Frames(BytesMut);

impl Frames {
    /// The next whole piece, and whether it is an error text.
    fn next(&mut self) -> Option<(bool, Bytes)> {
        let header: [u8; 8] = self.0.get(..8)?.try_into().ok()?;
        let size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
        if self.0.len() < 8 + size {
            return None;
        }
        self.0.advance(8);
        Some((header[0] == 2, self.0.split_to(size).freeze()))
    }
}

/// A command to run in a container.
#[derive(Debug, Clone, Copy, Default)]
pub struct Exec<'a> {
    pub cmd: &'a [&'a str],
    pub user: &'a str,
    pub env: &'a [&'a str],
    pub dir: &'a str,
    /// Columns and rows of the terminal it gets; without one its output is told apart from its errors.
    pub terminal: Option<(u16, u16)>,
}

/// A command that runs in the container, and its streams. It goes on when this is dropped.
pub struct Running {
    pub id: String,
    io: TokioIo<Upgraded>,
    frames: Frames,
    terminal: bool,
}

impl Running {
    /// The next piece of its output; `None` at the end. Nothing is lost when the call is dropped.
    pub async fn read(&mut self) -> Option<(bool, Bytes)> {
        loop {
            if self.terminal && !self.frames.0.is_empty() {
                return Some((false, self.frames.0.split().freeze()));
            }
            if !self.terminal
                && let Some(piece) = self.frames.next()
            {
                return Some(piece);
            }
            // A broken connection is the end as well: the exit code says how it went.
            if !matches!(self.io.read_buf(&mut self.frames.0).await, Ok(size) if size > 0) {
                return None;
            }
        }
    }

    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), ApiError> {
        self.io.write_all(bytes).await.map_err(|error| ApiError::io(&error))?;
        self.io.flush().await.map_err(|error| ApiError::io(&error))
    }

    /// The command reads the end of its input.
    pub async fn close_input(&mut self) {
        let _ = self.io.shutdown().await;
    }
}

pub struct DockerApi {
    engine: Arc<dyn Engine>,
    version: OnceCell<String>,
}

impl DockerApi {
    pub fn new(engine: Arc<dyn Engine>) -> Self {
        Self { engine, version: OnceCell::new() }
    }

    /// The version of the API to talk to this engine in.
    pub async fn ping(&self) -> Result<String, ApiError> {
        let reply = timeout(ANSWER, self.request(Method::GET, "/_ping", None, false)).await;
        let reply = reply.map_err(|_| late())??;
        let theirs = reply.response.headers().get("api-version").and_then(|value| value.to_str().ok());
        let theirs = theirs.and_then(|version| {
            let (major, minor) = version.split_once('.')?;
            Some((major.parse().ok()?, minor.parse().ok()?))
        });
        let (major, minor) = theirs.map_or(NEWEST, |theirs: (u32, u32)| theirs.min(NEWEST));
        Ok(format!("{major}.{minor}"))
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<(&str, Bytes)>,
        upgrade: bool,
    ) -> Result<Reply, ApiError> {
        let mut request = Request::builder().method(method).uri(path).header(HOST, "docker");
        if upgrade {
            request = request.header(CONNECTION, "Upgrade").header(UPGRADE, "tcp");
        }
        let body = match body {
            Some((kind, bytes)) => {
                request = request.header(CONTENT_TYPE, kind);
                Full::new(bytes)
            }
            None => Full::default(),
        };
        let request = request.body(body).map_err(|error| ApiError::io(&error))?;
        let stream = self.engine.connect().await.map_err(|error| ApiError::io(&error))?;
        let reply = exchange(stream, request).await?;
        let status = reply.response.status();
        if status.is_success() || status == StatusCode::SWITCHING_PROTOCOLS {
            return Ok(reply);
        }
        let bytes = reply.bytes().await?;
        let message = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|error| error["message"].as_str().map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_owned());
        Err(ApiError::Refused { status: status.as_u16(), message })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<(&str, Bytes)>,
        upgrade: bool,
        limit: Duration,
    ) -> Result<Reply, ApiError> {
        let work = async {
            let version = self.version.get_or_try_init(|| self.ping()).await?;
            self.request(method, &format!("/v{version}{path}"), body, upgrade).await
        };
        timeout(limit, work).await.map_err(|_| late())?
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, limit: Duration) -> Result<T, ApiError> {
        let reply = self.call(Method::GET, path, None, false, limit).await?;
        let bytes = timeout(limit, reply.bytes()).await.map_err(|_| late())??;
        serde_json::from_slice(&bytes).map_err(|error| ApiError::io(&error))
    }

    async fn post(&self, path: &str, body: &Value, upgrade: bool) -> Result<Reply, ApiError> {
        let body = ("application/json", Bytes::from(body.to_string()));
        self.call(Method::POST, path, Some(body), upgrade, WORK).await
    }

    async fn ask(&self, method: Method, path: &str) -> Result<Reply, ApiError> {
        self.call(method, path, None, false, WORK).await
    }

    async fn delete(&self, path: &str) -> Result<(), ApiError> {
        settled(self.call(Method::DELETE, path, None, false, DELETE).await)
    }

    /// The processor the engine runs images for, in the words of the registry: `amd64`, `arm64`.
    pub async fn arch(&self) -> Result<String, ApiError> {
        let version: Value = self.get("/version", ANSWER).await?;
        Ok(version["Arch"].as_str().unwrap_or_default().to_owned())
    }

    /// What only Podman tells, in the API of its own.
    pub async fn podman(&self) -> Result<Value, ApiError> {
        let work =
            async { self.request(Method::GET, "/v4.0.0/libpod/info", None, false).await?.bytes().await };
        let bytes = timeout(ANSWER, work).await.map_err(|_| late())??;
        serde_json::from_slice(&bytes).map_err(|error| ApiError::io(&error))
    }

    // ---- images ----

    pub async fn image(&self, name: &str) -> Result<Option<Image>, ApiError> {
        found(self.get(&format!("/images/{name}/json"), ANSWER).await)
    }

    pub async fn pull(&self, image: &str) -> Result<Pull, ApiError> {
        let (name, tag) = split_tag(image);
        let path = format!("/images/create?fromImage={name}&tag={tag}");
        let reply = self.call(Method::POST, &path, None, false, SILENCE).await?;
        Ok(Pull { reply, lines: Lines::default() })
    }

    /// Takes the name off it, and deletes it when that was the last one. An image in use stays.
    pub async fn remove_image(&self, name: &str) -> Result<(), ApiError> {
        self.delete(&format!("/images/{name}")).await
    }

    // ---- containers ----

    pub async fn container(&self, name: &str) -> Result<Option<Container>, ApiError> {
        found(self.get(&format!("/containers/{name}/json"), ANSWER).await)
    }

    pub async fn create(&self, name: &str, spec: &Value) -> Result<(), ApiError> {
        self.post(&format!("/containers/create?name={name}"), spec, false).await.map(drop)
    }

    pub async fn start(&self, name: &str) -> Result<(), ApiError> {
        match self.ask(Method::POST, &format!("/containers/{name}/start")).await {
            Err(error) if !error.is(304) => Err(error),
            _ => Ok(()),
        }
    }

    /// Asks it to end and waits so many seconds before it is killed.
    pub async fn stop(&self, name: &str, seconds: u32) -> Result<(), ApiError> {
        let path = format!("/containers/{name}/stop?t={seconds}");
        settled(self.ask(Method::POST, &path).await)
    }

    pub async fn rename(&self, name: &str, new: &str) -> Result<(), ApiError> {
        self.ask(Method::POST, &format!("/containers/{name}/rename?name={new}")).await.map(drop)
    }

    /// Kills it when it runs. Its named volume stays.
    pub async fn remove(&self, name: &str) -> Result<(), ApiError> {
        self.delete(&format!("/containers/{name}?force=true")).await
    }

    pub async fn remove_volume(&self, name: &str) -> Result<(), ApiError> {
        self.delete(&format!("/volumes/{name}")).await
    }

    /// The last lines of the container's log, both streams in the order they came.
    pub async fn logs(&self, name: &str, lines: u32) -> Result<String, ApiError> {
        let path = format!("/containers/{name}/logs?stdout=true&stderr=true&tail={lines}");
        let reply = self.ask(Method::GET, &path).await?;
        let bytes = timeout(ANSWER, reply.bytes()).await.map_err(|_| late())??;
        let mut frames = Frames(BytesMut::from(&bytes[..]));
        let mut log = Vec::new();
        while let Some((_, text)) = frames.next() {
            log.extend_from_slice(&text);
        }
        Ok(String::from_utf8_lossy(&log).into_owned())
    }

    pub async fn usage(&self, limit: Duration) -> Result<Usage, ApiError> {
        self.get("/system/df", limit).await
    }

    // ---- files ----

    /// Unpacks a tar archive into a folder of the container, which may be stopped.
    pub async fn put_archive(&self, name: &str, folder: &str, tar: Vec<u8>) -> Result<(), ApiError> {
        let path = format!("/containers/{name}/archive?path={folder}");
        let body = Some(("application/x-tar", Bytes::from(tar)));
        self.call(Method::PUT, &path, body, false, WORK).await.map(drop)
    }

    /// A file of the container, which may be stopped.
    pub async fn read_file(&self, name: &str, file: &str) -> Result<Option<Vec<u8>>, ApiError> {
        let path = format!("/containers/{name}/archive?path={file}");
        let Some(reply) = found(self.ask(Method::GET, &path).await)? else { return Ok(None) };
        let tar = timeout(ANSWER, reply.bytes()).await.map_err(|_| late())??;
        let mut archive = tar::Archive::new(tar.reader());
        let unpack = |mut entry: tar::Entry<'_, _>| {
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut bytes).map(|_| bytes)
        };
        let first =
            archive.entries().and_then(|mut entries| entries.next().transpose()?.map(unpack).transpose());
        first.map_err(|error| ApiError::io(&error))
    }

    // ---- commands ----

    /// Starts a command with its input and output attached.
    pub async fn exec(&self, name: &str, exec: Exec<'_>) -> Result<Running, ApiError> {
        let terminal = exec.terminal.is_some();
        let spec = json!({
            "AttachStdin": true,
            "AttachStdout": true,
            "AttachStderr": true,
            "Tty": terminal,
            "Cmd": exec.cmd,
            "User": exec.user,
            "Env": exec.env,
            "WorkingDir": exec.dir,
        });
        let reply = self.post(&format!("/containers/{name}/exec"), &spec, false).await?;
        let made: Value =
            serde_json::from_slice(&reply.bytes().await?).map_err(|error| ApiError::io(&error))?;
        let id = made["Id"].as_str().unwrap_or_default().to_owned();

        let start = json!({ "Detach": false, "Tty": terminal });
        let Reply { response, connection } = self.post(&format!("/exec/{id}/start"), &start, true).await?;
        let io = hyper::upgrade::on(response).await.map_err(|error| ApiError::io(&error))?;
        drop(connection);
        if let Some((cols, rows)) = exec.terminal
            && let Err(error) = self.resize(&id, cols, rows).await
        {
            // It may have ended already; the window says its size again anyway.
            tracing::debug!(%error, "the terminal kept its size");
        }
        Ok(Running { id, io: TokioIo::new(io), frames: Frames::default(), terminal })
    }

    pub async fn resize(&self, exec: &str, cols: u16, rows: u16) -> Result<(), ApiError> {
        self.ask(Method::POST, &format!("/exec/{exec}/resize?h={rows}&w={cols}")).await.map(drop)
    }

    /// How a command ended, asked after its output has: the engine may learn it a moment later.
    pub async fn exit_code(&self, exec: &str) -> Result<i64, ApiError> {
        for _ in 0..50 {
            let state: Value = self.get(&format!("/exec/{exec}/json"), ANSWER).await?;
            if state["Running"] == false
                && let Some(code) = state["ExitCode"].as_i64()
            {
                return Ok(code);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(late())
    }
}

/// `ghcr.io/owner/name:tag` → name and tag, or name and `sha256:…`.
fn split_tag(image: &str) -> (&str, &str) {
    if let Some(split) = image.split_once('@') {
        return split;
    }
    match image.rsplit_once(':') {
        // A colon before the last slash belongs to the registry's port.
        Some((name, tag)) if !tag.contains('/') => (name, tag),
        _ => (image, "latest"),
    }
}

/// How much of `image` travels: the bytes of every layer by the id a pull calls it. The engines tell
/// the size of a layer only once its turn has come, too late for an honest meter. `None` when the
/// registry does not say.
pub async fn layer_sizes(image: &str, arch: &str) -> Option<HashMap<String, u64>> {
    let (name, tag) = split_tag(image);
    let (registry, name) = name.split_once('/').filter(|(registry, _)| registry.contains(['.', ':']))?;
    let http =
        reqwest::Client::builder().connect_timeout(Duration::from_secs(5)).timeout(Duration::from_secs(10));
    let http = http.build().ok()?;
    let manifests = format!("https://{registry}/v2/{name}/manifests");
    let mut pass = None;
    let mut wanted = tag.to_owned();
    // At most: a pass, the list of processors, the image for ours.
    for _ in 0..3 {
        let mut request = http.get(format!("{manifests}/{wanted}")).header("accept", MANIFESTS);
        if let Some(pass) = &pass {
            request = request.bearer_auth(pass);
        }
        let answer = send(request).await?;
        if answer.status() == 401 && pass.is_none() {
            let asks = answer.headers().get("www-authenticate")?.to_str().ok()?;
            let given: Value = send(http.get(pass_url(asks)?)).await?.json().await.ok()?;
            pass = Some(given["token"].as_str().or(given["access_token"].as_str())?.to_owned());
            continue;
        }
        let manifest: Value = answer.error_for_status().ok()?.json().await.ok()?;
        if let Some(images) = manifest["manifests"].as_array() {
            let ours = |image: &&Value| {
                image["platform"]["os"] == "linux" && image["platform"]["architecture"].as_str() == Some(arch)
            };
            wanted = images.iter().find(ours)?["digest"].as_str()?.to_owned();
            continue;
        }
        let size = |layer: &Value| {
            let id = layer["digest"].as_str()?.strip_prefix("sha256:")?.get(..12)?;
            Some((id.to_owned(), layer["size"].as_u64()?))
        };
        return manifest["layers"].as_array()?.iter().map(size).collect();
    }
    None
}

/// One lost request would leave the whole download without a meter, so it is sent again.
async fn send(request: reqwest::RequestBuilder) -> Option<reqwest::Response> {
    for wait in [1, 2] {
        match request.try_clone()?.send().await {
            Ok(answer) => return Some(answer),
            Err(error) => tracing::info!(%error, "the registry does not answer"),
        }
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
    request.send().await.ok()
}

const MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.oci.image.manifest.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json";

/// `Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:…:pull"` → the address
/// that gives anybody a pass to a public image.
fn pass_url(asks: &str) -> Option<reqwest::Url> {
    let parts = asks.strip_prefix("Bearer ")?.split(',').filter_map(|part| part.trim().split_once('='));
    let parts: HashMap<&str, &str> = parts.map(|(name, value)| (name, value.trim_matches('"'))).collect();
    let mut url = reqwest::Url::parse(parts.get("realm")?).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    for name in ["service", "scope"] {
        if let Some(value) = parts.get(name) {
            url.query_pairs_mut().append_pair(name, value);
        }
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_is_split_into_name_and_tag() {
        assert_eq!(split_tag("ghcr.io/a/b:beta"), ("ghcr.io/a/b", "beta"));
        assert_eq!(split_tag("ghcr.io/a/b"), ("ghcr.io/a/b", "latest"));
        assert_eq!(split_tag("localhost:5000/b"), ("localhost:5000/b", "latest"));
        assert_eq!(split_tag("ghcr.io/a/b@sha256:12"), ("ghcr.io/a/b", "sha256:12"));
    }

    #[test]
    fn output_is_taken_apart_wherever_the_connection_cuts_it() {
        let mut frames = Frames::default();
        let whole = b"\x01\0\0\0\0\0\0\x05hello\x02\0\0\0\0\0\0\x03bad";
        let mut heard = Vec::new();
        for byte in whole {
            frames.0.extend_from_slice(&[*byte]);
            heard.extend(frames.next());
        }
        assert_eq!(heard, [(false, Bytes::from("hello")), (true, Bytes::from("bad"))]);
    }

    #[test]
    fn lines_wait_for_their_end() {
        let mut lines = Lines::default();
        lines.push(b"{\"a\":1}\r\n\r\n{\"b\"");
        assert_eq!(lines.next().unwrap().trim_ascii(), b"{\"a\":1}");
        assert_eq!(lines.next(), None);
        lines.push(b":2}\n");
        assert_eq!(lines.next().unwrap().trim_ascii(), b"{\"b\":2}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_question_to_the_registry_that_got_lost_is_asked_again() {
        let registry = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", registry.local_addr().unwrap());
        tokio::spawn(async move {
            drop(registry.accept().await.unwrap());
            let (mut stream, _) = registry.accept().await.unwrap();
            let _ = stream.read(&mut [0; 1024]).await;
            stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nOK").await.unwrap();
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(send(http.get(url)).await.unwrap().status(), 200);
        assert!(send(http.get("http://127.0.0.1:1")).await.is_none());
    }

    #[test]
    fn a_pass_is_asked_for_where_the_registry_says_and_only_over_https() {
        let url =
            pass_url(r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:a/b:pull""#);
        assert_eq!(
            url.unwrap().as_str(),
            "https://ghcr.io/token?service=ghcr.io&scope=repository%3Aa%2Fb%3Apull"
        );
        assert_eq!(pass_url(r#"Bearer realm="http://ghcr.io/token""#), None);
    }
}
