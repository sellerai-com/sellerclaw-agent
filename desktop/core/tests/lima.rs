//! The Mac's engine for real, with the internet: on a Mac, in CI and by hand, or on Linux with QEMU,
//! where only the virtual machine's driver is another one.
//! `cargo test --test lima -- --ignored --nocapture`, with
//! - `SCDESK_RESOURCES`: the folder with `engine/lima/`, which `engine/lima/build-lima.sh` fills;
//! - `SCDESK_ENGINE_IMAGE`: the system's disk, when the pinned one is not published yet;
//! - `SCDESK_HOME`: a folder of the test's own with a short name;
//! - `SCDESK_IMAGE`: a small image with a shell.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sellerclaw_desktop_core::config::{Config, Profile};
use sellerclaw_desktop_core::docker_api::{ApiError, DockerApi};
use sellerclaw_desktop_core::engine::lima::Lima;
use sellerclaw_desktop_core::engine::{Check, Engine};
use sellerclaw_desktop_core::host::{Cmd, Host, Output, RealHost, Running, Stream};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

const NAME: &str = "scdesk-lima-test";
const PORT: u16 = 18011;
/// Of the 150 MB. A new system goes on writing to its own disk meanwhile.
const GIVEN_BACK: u64 = 100_000_000;

/// This computer, and on Linux the two questions only a Mac can answer.
struct ThisMac;

#[async_trait]
impl Host for ThisMac {
    async fn run(&self, cmd: Cmd) -> io::Result<Output> {
        let told = match cmd.line().as_str() {
            "sw_vers -productVersion" => "15.2",
            "sysctl -n kern.hv_support" => "1",
            "sysctl -n hw.memsize" => "8589934592",
            _ => "",
        };
        if cfg!(target_os = "macos") || told.is_empty() {
            return RealHost.run(cmd).await;
        }
        Ok(Output { code: Some(0), stdout: told.into(), stderr: Vec::new() })
    }

    async fn hold(&self, cmd: Cmd) -> io::Result<Box<dyn Running>> {
        RealHost.hold(cmd).await
    }

    async fn pipe(&self, cmd: Cmd) -> io::Result<Stream> {
        RealHost.pipe(cmd).await
    }
}

async fn page(port: u16) -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
    stream.write_all(b"GET / HTTP/1.0\r\n\r\n").await.ok()?;
    let mut text = String::new();
    stream.read_to_string(&mut text).await.ok()?;
    (!text.is_empty()).then_some(text)
}

async fn page_within(port: u16, seconds: u32) -> Option<String> {
    for _ in 0..seconds * 5 {
        if let Some(text) = page(port).await {
            return Some(text);
        }
        sleep(Duration::from_millis(200)).await;
    }
    None
}

/// Prints how long each step took.
struct Clock(Instant);

impl Clock {
    fn lap(&mut self, what: &str) {
        println!("{:7.1} s  {what}", self.0.elapsed().as_secs_f32());
        self.0 = Instant::now();
    }
}

fn var(name: &str) -> PathBuf {
    std::env::var_os(name).unwrap_or_else(|| panic!("{name} is not set")).into()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs limactl and a virtual machine"]
async fn a_container_lives_through_everything_the_program_does() {
    let home = var("SCDESK_HOME");
    // QEMU cannot keep the machine away from this computer's own services, Apple's driver can.
    let profile = if cfg!(target_os = "macos") { Profile::Production } else { Profile::Local };
    let mut config = Config::new(profile, home.clone());
    config.resources = Some(var("SCDESK_RESOURCES"));
    config.container = NAME.into();
    let engine = Arc::new(Lima::new(&config, Arc::new(ThisMac)));
    engine.remove().await.unwrap();

    let pin = if cfg!(target_arch = "aarch64") {
        include_str!("../../engine/lima/image-aarch64.json")
    } else {
        include_str!("../../engine/lima/image-x86_64.json")
    };
    let pin: serde_json::Value = serde_json::from_str(pin).unwrap();
    let downloads = home.join("downloads");
    let bring = || {
        if let Some(image) = std::env::var_os("SCDESK_ENGINE_IMAGE") {
            fs::create_dir_all(&downloads).unwrap();
            let name = pin["url"].as_str().unwrap().rsplit('/').next().unwrap();
            fs::copy(image, downloads.join(name)).unwrap();
        }
    };
    bring();

    let mut clock = Clock(Instant::now());
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    clock.lap("check");
    engine.prepare(&|_, _| {}).await.unwrap();
    assert_eq!(engine.check().await.unwrap(), Check::Ready);
    clock.lap("prepare");
    engine.start().await.unwrap();
    clock.lap("first start");
    engine.start().await.unwrap();
    clock.lap("start of a machine that runs");

    let api = DockerApi::new(engine.clone());
    println!("           api {}, {} bytes", api.ping().await.unwrap(), engine.disk_used().await.unwrap());
    let image = std::env::var("SCDESK_IMAGE").unwrap_or_else(|_| "quay.io/libpod/alpine:latest".into());
    let pull = async || {
        let mut pull = api.pull(&image).await?;
        while pull.next(false).await?.is_some() {}
        Ok::<_, ApiError>(())
    };
    // The internet is not what is tried out here.
    let mut tries = 1..10;
    while let Err(error) = pull().await {
        println!("           {error}");
        tries.next().unwrap();
    }
    clock.lap("pull");

    // The container answers with what is in its volume and with what this computer says to it.
    let serve = "while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\n%s %s' \"$(cat /data/said)\" \
                 \"$(nc -w 3 host.docker.internal 18012 </dev/null 2>&1)\" | nc -l -p 8001; done";
    let spec = json!({
        "Image": image,
        "Cmd": ["sh", "-c", serve],
        "ExposedPorts": {"8001/tcp": {}},
        "HostConfig": {
            "PortBindings": {"8001/tcp": [{"HostIp": "127.0.0.1", "HostPort": PORT.to_string()}]},
            "Binds": [format!("{NAME}-data:/data")],
            "ExtraHosts": ["host.docker.internal:host-gateway"],
            "RestartPolicy": {"Name": "unless-stopped"},
        },
    });
    let own = TcpListener::bind("127.0.0.1:18012").await.unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = own.accept().await {
            let _ = stream.write_all(b"from this computer").await;
        }
    });
    api.create(NAME, &spec).await.unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    for (name, bytes) in [("said", &b"hello"[..]), ("big", &vec![7; 150_000_000])] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o600);
        tar.append_data(&mut header, name, bytes).unwrap();
    }
    api.put_archive(NAME, "/data", tar.into_inner().unwrap()).await.unwrap();
    clock.lap("150 MB through the socket");
    api.start(NAME).await.unwrap();
    let text = page_within(PORT, 60).await.unwrap();
    clock.lap("the container and its port");
    let hosts = api.read_file(NAME, "/etc/hosts").await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&hosts).contains("192.168.5.2\thost.docker.internal"));
    assert!(text.contains("\r\n\r\nhello"), "{text}");
    assert_eq!(text.contains("from this computer"), profile == Profile::Local, "{text}");

    api.stop(NAME, 1).await.unwrap();
    clock.lap("stop the container");
    engine.stop().await.unwrap();
    clock.lap("stop");
    assert!(engine.connect().await.is_err());
    engine.start().await.unwrap();
    clock.lap("second start");
    api.start(NAME).await.unwrap();
    assert!(page_within(PORT, 60).await.unwrap().contains("hello"));
    clock.lap("the container and its port");

    // Power cut: the machine is gone from one moment to the next. QEMU is a process of its own.
    // Linux takes five seconds to put on the disk that the container runs.
    sleep(Duration::from_secs(10)).await;
    let files = fs::read_dir(home.join("lima/vm")).unwrap().map(|file| file.unwrap().path());
    let pids = files.filter(|file| file.extension().is_some_and(|name| name == "pid"));
    let pids: Vec<_> = pids.map(|file| fs::read_to_string(file).unwrap().trim().to_owned()).collect();
    assert!(!pids.is_empty());
    std::process::Command::new("kill").arg("-9").args(&pids).status().unwrap();
    while api.ping().await.is_ok() {
        sleep(Duration::from_millis(200)).await;
    }
    assert!(page_within(PORT, 400).await.unwrap().contains("hello"), "it comes back by itself");
    clock.lap("back after a crash");

    // The program is opened again, by an update that brought another system for the machine.
    drop(api);
    drop(engine);
    fs::write(home.join("lima/vm/sellerclaw-image"), "an older one").unwrap();
    let engine = Arc::new(Lima::new(&config, Arc::new(ThisMac)));
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    bring();
    engine.prepare(&|_, _| {}).await.unwrap();
    clock.lap("another system");
    engine.start().await.unwrap();
    clock.lap("its first start");
    let api = DockerApi::new(engine.clone());
    assert!(!api.container(NAME).await.unwrap().unwrap().state.running, "it was stopped politely");
    api.start(NAME).await.unwrap();
    assert!(page_within(PORT, 60).await.unwrap().contains("hello"), "the data is still there");

    let full = engine.disk_used().await.unwrap();
    api.stop(NAME, 1).await.unwrap();
    api.remove(NAME).await.unwrap();
    api.remove_volume(&format!("{NAME}-data")).await.unwrap();
    clock.lap("remove the container");
    let mut left = full;
    for _ in 0..60 {
        left = engine.disk_used().await.unwrap();
        if left + GIVEN_BACK < full {
            break;
        }
        sleep(Duration::from_secs(1)).await;
    }
    println!("           {full} bytes, then {left}");
    assert!(left + GIVEN_BACK < full, "deleted files are given back");
    clock.lap("the space is back");

    engine.remove().await.unwrap();
    clock.lap("remove");
    assert!(!home.join("lima").exists());
}
