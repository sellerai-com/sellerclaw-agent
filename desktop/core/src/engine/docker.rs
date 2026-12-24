//! Docker the owner has already, where the command (`install.sh`) put the agent. Only used: never
//! installed, stopped or removed.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::Full;
use hyper::Request;
use hyper::header::HOST;
use serde_json::Value;
use tokio::time::{Instant, sleep, timeout};

use super::{Check, Engine, EngineError, EngineKind, Progress};
use crate::config::Config;
use crate::docker_api::exchange;
use crate::host::{Cmd, Host, Stream};

const WINDOWS_APP: &str = r"C:\Program Files\Docker\Docker\Docker Desktop.exe";
/// See `install.sh::DOCKER_START_TIMEOUT_S`.
const WAKE: Duration = Duration::from_secs(300);
/// Nothing was woken, but right after the computer starts Docker may still be on its way.
const ON_ITS_WAY: Duration = Duration::from_secs(30);

pub struct Docker {
    host: Arc<dyn Host>,
    home: PathBuf,
    sockets: Vec<PathBuf>,
}

impl Docker {
    pub fn new(_config: &Config, host: Arc<dyn Host>) -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let docker_host = std::env::var("DOCKER_HOST").ok().or_else(|| chosen(&home));
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let sockets = sockets(docker_host.as_deref(), &home, runtime.as_deref());
        Self { host, home, sockets }
    }

    async fn ready(&self) -> bool {
        match self.connect().await {
            Ok(stream) => answers(stream).await,
            Err(_) => false,
        }
    }
}

/// The command's own file, when it was used on this computer: its agent may be asleep together with
/// Docker.
pub fn by_command(home: &Path) -> Option<PathBuf> {
    let file = home.join(".local/bin/sellerclaw-agent");
    file.exists().then_some(file)
}

/// Docker may sleep, but it is here. Not told by the command's own file: that one outlives a Docker
/// that was uninstalled.
fn installed(home: &Path) -> bool {
    let places: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/Applications/Docker.app",
            "/Applications/OrbStack.app",
            "/Applications/Rancher Desktop.app",
            "/usr/local/bin/docker",
            "/opt/homebrew/bin/docker",
        ]
    } else if cfg!(windows) {
        &[WINDOWS_APP]
    } else {
        &["/usr/bin/docker", "/usr/local/bin/docker", "/snap/bin/docker", "/opt/docker-desktop"]
    };
    let own = [".docker/bin/docker", ".rd/bin/docker", ".orbstack/bin/docker", "bin/docker"];
    places.iter().any(|place| Path::new(place).exists()) || own.iter().any(|own| home.join(own).exists())
}

/// Where the owner's `docker` goes: `docker context use`, which Docker Desktop, Colima and a Docker
/// without root call by themselves.
fn chosen(home: &Path) -> Option<String> {
    let read = |file: &Path| serde_json::from_slice::<Value>(&fs::read(file).ok()?).ok();
    let folder = home.join(".docker");
    let config = read(&folder.join("config.json"))?;
    let name = config["currentContext"].as_str().filter(|name| *name != "default")?;
    let contexts = fs::read_dir(folder.join("contexts/meta")).ok()?;
    let context = contexts
        .flatten()
        .filter_map(|context| read(&context.path().join("meta.json")))
        .find(|context| context["Name"] == name)?;
    context["Endpoints"]["docker"]["Host"].as_str().map(Into::into)
}

fn sockets(docker_host: Option<&str>, home: &Path, runtime: Option<&Path>) -> Vec<PathBuf> {
    if cfg!(windows) {
        return vec!["//./pipe/docker_engine".into()];
    }
    if let Some(socket) = docker_host.and_then(|url| url.strip_prefix("unix://")) {
        return vec![socket.into()];
    }
    // While Docker Desktop runs, `docker` means Docker Desktop, so it comes before the system's own.
    let mut sockets = vec![
        home.join(".docker/desktop/docker.sock"),
        home.join(".docker/run/docker.sock"),
        "/var/run/docker.sock".into(),
        home.join(".colima/default/docker.sock"),
    ];
    sockets.extend(runtime.map(|runtime| runtime.join("docker.sock")));
    sockets
}

#[cfg(unix)]
pub(super) async fn open(socket: &Path) -> io::Result<Stream> {
    Ok(Box::new(tokio::net::UnixStream::connect(socket).await?))
}

#[cfg(windows)]
pub(super) async fn open(pipe: &Path) -> io::Result<Stream> {
    use tokio::net::windows::named_pipe::ClientOptions;

    const ERROR_PIPE_BUSY: i32 = 231;
    let mut tries = 0;
    loop {
        match ClientOptions::new().open(pipe) {
            // All its ends are taken for a moment.
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) && tries < 100 => {
                tries += 1;
                sleep(Duration::from_millis(50)).await;
            }
            opened => return Ok(Box::new(opened?)),
        }
    }
}

/// Docker Desktop takes connections long before its Docker works.
pub(super) async fn answers(stream: Stream) -> bool {
    let Ok(ping) = Request::get("/_ping").header(HOST, "localhost").body(Full::<Bytes>::default()) else {
        return false;
    };
    let answer = timeout(Duration::from_secs(5), exchange(stream, ping)).await;
    matches!(answer, Ok(Ok(reply)) if reply.response.status().is_success())
}

#[async_trait]
impl Engine for Docker {
    fn kind(&self) -> EngineKind {
        EngineKind::Docker
    }

    async fn check(&self) -> Result<Check, EngineError> {
        match self.connect().await {
            Ok(stream) => {
                if answers(stream).await {
                    return Ok(Check::Ready);
                }
            }
            // The user is not in the `docker` group.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(Check::Account),
            Err(_) => {}
        }
        if installed(&self.home) { Ok(Check::Prepare) } else { Err(EngineError::Absent) }
    }

    async fn prepare(&self, _progress: Progress<'_>) -> Result<(), EngineError> {
        self.start().await
    }

    async fn start(&self) -> Result<(), EngineError> {
        if self.ready().await {
            return Ok(());
        }
        let wake = if cfg!(target_os = "macos") {
            Cmd::new("open").args(["-ga", "Docker"])
        } else if cfg!(windows) {
            Cmd::new("cmd").args(["/c", "start", "", WINDOWS_APP])
        } else {
            Cmd::new("systemctl").args(["--user", "start", "docker-desktop"])
        };
        let woken = self.host.run(wake).await.is_ok_and(|output| output.ok());
        let until = Instant::now() + if woken { WAKE } else { ON_ITS_WAY };
        while !self.ready().await {
            if Instant::now() > until {
                return Err(EngineError::Failed("Docker did not start".into()));
            }
            sleep(Duration::from_secs(1)).await;
        }
        Ok(())
    }

    async fn stop(&self) -> Result<(), EngineError> {
        Ok(())
    }

    async fn remove(&self) -> Result<(), EngineError> {
        Ok(())
    }

    async fn connect(&self) -> io::Result<Stream> {
        let mut refused = io::Error::from(io::ErrorKind::NotFound);
        for socket in &self.sockets {
            match open(socket).await {
                Ok(stream) => return Ok(stream),
                Err(error) if error.kind() != io::ErrorKind::NotFound => refused = error,
                Err(_) => {}
            }
        }
        Err(refused)
    }
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::super::podman::tests::{FakeHost, listen};
    use super::*;

    fn docker(home: &Path, host: &Arc<FakeHost>) -> Docker {
        Docker {
            host: host.clone(),
            home: home.into(),
            sockets: vec![home.join("one.sock"), home.join("two.sock")],
        }
    }

    #[test]
    fn the_owners_docker_is_the_one_the_command_line_uses() {
        let home = Path::new("/home/anna");
        let runtime = Some(Path::new("/run/user/1000"));
        assert_eq!(sockets(Some("unix:///srv/docker.sock"), home, runtime), [Path::new("/srv/docker.sock")]);
        let usual = sockets(None, home, runtime);
        assert_eq!(usual[0], Path::new("/home/anna/.docker/desktop/docker.sock"));
        assert_eq!(usual[2], Path::new("/var/run/docker.sock"));
        assert_eq!(usual[4], Path::new("/run/user/1000/docker.sock"), "a Docker without root");
        assert_eq!(sockets(Some("tcp://10.0.0.5:2375"), home, runtime), usual);
        assert_eq!(sockets(None, home, None), usual[..4]);
    }

    #[test]
    fn a_docker_chosen_with_its_command_is_found() {
        let home = tempfile::tempdir().unwrap();
        let write = |file: &str, text: &str| {
            let file = home.path().join(".docker").join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        assert_eq!(chosen(home.path()), None);
        write("config.json", r#"{"auths": {}}"#);
        assert_eq!(chosen(home.path()), None);
        write("config.json", r#"{"currentContext": "colima"}"#);
        assert_eq!(chosen(home.path()), None, "it was removed");
        let context = |name: &str| {
            format!(r#"{{"Name":"{name}","Endpoints":{{"docker":{{"Host":"unix:///{name}.sock"}}}}}}"#)
        };
        write("contexts/meta/1f/meta.json", &context("orbstack"));
        write("contexts/meta/2e/meta.json", &context("colima"));
        write("contexts/meta/3d/meta.json", "not JSON");
        assert_eq!(chosen(home.path()).as_deref(), Some("unix:///colima.sock"));
        write("config.json", r#"{"currentContext": "default"}"#);
        assert_eq!(chosen(home.path()), None);
    }

    #[tokio::test]
    async fn docker_is_ready_when_it_answers_not_when_its_socket_is_there() {
        let home = tempfile::tempdir().unwrap();
        let docker = docker(home.path(), &FakeHost::new(&[]));
        let asleep = tokio::net::UnixListener::bind(home.path().join("two.sock")).unwrap();
        drop(asleep);
        assert!(!docker.ready().await);
        let _server = listen(home.path().join("one.sock"));
        assert_eq!(docker.check().await.unwrap(), Check::Ready);
    }

    #[tokio::test]
    async fn a_sleeping_docker_of_the_command_is_woken() {
        let home = tempfile::tempdir().unwrap();
        fs_wrapper(home.path());
        // This computer may have no Docker of its own.
        std::fs::create_dir_all(home.path().join("bin")).unwrap();
        std::fs::write(home.path().join("bin/docker"), "").unwrap();
        let host = FakeHost::new(&[]);
        let docker = docker(home.path(), &host);
        assert_eq!(docker.check().await.unwrap(), Check::Prepare);
        docker.stop().await.unwrap();

        let socket = home.path().join("one.sock");
        let woken = tokio::spawn(async move {
            sleep(Duration::from_millis(200)).await;
            listen(socket)
        });
        docker.prepare(&|_, _| {}).await.unwrap();
        let _server = woken.await.unwrap();
        assert_eq!(host.said().len(), 1, "one attempt to wake it: {:?}", host.said());
        assert_eq!(docker.check().await.unwrap(), Check::Ready);

        docker.stop().await.unwrap();
        docker.remove().await.unwrap();
        assert_eq!(host.said().len(), 1, "it is not ours to stop");
    }

    fn fs_wrapper(home: &Path) {
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::fs::write(home.join(".local/bin/sellerclaw-agent"), "#!/bin/sh\n").unwrap();
    }
}
