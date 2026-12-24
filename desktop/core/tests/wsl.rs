//! The engine of Windows, for real: a computer with WSL, the internet and the archive that
//! `engine/wsl/build.sh` makes on Linux. In CI and by hand:
//! `cargo test --test wsl -- --ignored --nocapture`, with `SCDESK_RESOURCES` naming the folder with
//! `engine\sellerclaw-engine-….tar.gz` in it. Other distributions stay as they are.
#![cfg(windows)]
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use sellerclaw_desktop_core::config::{Config, Profile};
use sellerclaw_desktop_core::docker_api::DockerApi;
use sellerclaw_desktop_core::engine::wsl::Wsl;
use sellerclaw_desktop_core::engine::{Check, Engine};
use sellerclaw_desktop_core::host::RealHost;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep};

/// The distribution and the container.
const NAME: &str = "scdesk-windows-test";
const VERSION: &str = include_str!("../../engine/wsl/VERSION").trim_ascii();
const PORT: u16 = 18001;

fn program(home: &Path) -> (DockerApi, Arc<Wsl>) {
    let mut config = Config::new(Profile::Production, home.into());
    config.container = NAME.into();
    config.resources = Some(std::env::var_os("SCDESK_RESOURCES").unwrap().into());
    let engine = Arc::new(Wsl::new(&config, Arc::new(RealHost)));
    (DockerApi::new(engine.clone()), engine)
}

fn wsl(args: &[&str]) -> (bool, String) {
    let output = Command::new("wsl.exe").args(args).env("WSL_UTF8", "1").output().unwrap();
    (output.status.success(), String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn inside(command: &str) -> String {
    wsl(&["-d", NAME, "-u", "root", "--cd", "/", "--exec", "/bin/sh", "-c", command]).1
}

/// What Windows shows of Linux by itself: WSL's welcome, a shortcut in the Start menu and a profile in
/// the terminal.
fn shown() -> Vec<String> {
    let mut shown = Vec::new();
    let welcome = Command::new("tasklist").args(["/fi", "imagename eq wslsettings.exe"]).output().unwrap();
    if String::from_utf8_lossy(&welcome.stdout).contains("wslsettings") {
        shown.push("the welcome".into());
    }
    let folder = |name: &str| std::path::PathBuf::from(std::env::var_os(name).unwrap());
    let shortcut = folder("APPDATA").join(format!(r"Microsoft\Windows\Start Menu\{NAME}.lnk"));
    let profiles = folder("LOCALAPPDATA").join(r"Microsoft\Windows Terminal\Fragments\Microsoft.WSL");
    let profiles = std::fs::read_dir(profiles).into_iter().flatten().map(|file| file.unwrap().path());
    let ours =
        |file: &std::path::PathBuf| std::fs::read_to_string(file).is_ok_and(|text| text.contains(NAME));
    let files = profiles.filter(ours).chain([shortcut]).filter(|file| file.exists());
    shown.extend(files.map(|file| file.display().to_string()));
    shown
}

/// What the container answers on its port, as the owner's browser sees it.
async fn page() -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", PORT)).await.ok()?;
    stream.write_all(b"GET / HTTP/1.0\r\n\r\n").await.ok()?;
    let mut text = String::new();
    stream.read_to_string(&mut text).await.ok()?;
    text.split_once("\r\n\r\n").map(|(_, page)| page.to_owned())
}

/// Waits until the container has started so many times.
async fn starts(number: usize) {
    let began = Instant::now();
    loop {
        let page = page().await;
        if page.as_deref().is_some_and(|page| page.matches("start").count() == number) {
            println!("start {number} on 127.0.0.1 after {:?}", began.elapsed());
            return;
        }
        assert!(began.elapsed() < Duration::from_secs(60), "{page:?} instead of {number} starts");
        sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
#[ignore = "needs WSL and the archive of the engine"]
async fn the_agent_lives_through_everything_the_program_does() {
    // A user whose name is not in English.
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().join("Имя и фамилия");
    let (api, engine) = program(&home);
    assert_eq!(engine.download_bytes(), 0, "WSL is here");
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);

    let began = Instant::now();
    engine.prepare(&|_, _| {}).await.unwrap();
    println!("the import: {:?}, {:?} bytes", began.elapsed(), engine.disk_used().await.unwrap());
    assert!(shown().is_empty(), "the owner sees Linux: {:?}", shown());
    assert_eq!(engine.check().await.unwrap(), Check::Ready, "the registry names the same folder");
    let began = Instant::now();
    engine.start().await.unwrap();
    println!("the first start: {:?}", began.elapsed());
    println!("api {}", api.ping().await.unwrap());
    println!(
        "{}",
        inside("cat /proc/self/cgroup; ls /sys/fs/cgroup; iptables-legacy -t nat -S; docker info 2>&1")
    );

    let image = std::env::var("SCDESK_IMAGE").unwrap_or_else(|_| "quay.io/libpod/alpine:latest".into());
    let mut pull = api.pull(&image).await.unwrap();
    while pull.next(false).await.unwrap().is_some() {}
    let serve = "nc -z -w 20 quay.io 443 && echo online >> /data/said; echo start >> /data/said; \
        while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\n%s' \"$(cat /data/said)\" | nc -l -p 8001; done";
    let spec = json!({
        "Image": image,
        "Cmd": ["sh", "-c", serve],
        "ExposedPorts": {"8001/tcp": {}},
        "HostConfig": {
            "PortBindings": {"8001/tcp": [{"HostIp": "127.0.0.1", "HostPort": PORT.to_string()}]},
            "Binds": ["agent-data:/data"],
            "RestartPolicy": {"Name": "unless-stopped"},
        },
    });
    api.create(NAME, &spec).await.unwrap();

    // Every byte comes through `wsl.exe` as it was, and there are more than its buffers hold.
    let bytes: Vec<u8> = (0..3_000_000_u32).map(|number| (number * 7 % 256) as u8).collect();
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o600);
    tar.append_data(&mut header, "bytes", &bytes[..]).unwrap();
    api.put_archive(NAME, "/data", tar.into_inner().unwrap()).await.unwrap();
    assert!(api.read_file(NAME, "/data/bytes").await.unwrap().unwrap() == bytes, "the bytes changed");

    api.start(NAME).await.unwrap();
    starts(1).await;
    assert!(page().await.unwrap().contains("online"), "containers have no internet");

    // The program is closed, and opened again on another day.
    let began = Instant::now();
    engine.stop().await.unwrap();
    println!("the stop: {:?}", began.elapsed());
    assert!(!wsl(&["--list", "--running", "--quiet"]).1.contains(NAME));
    let (done, said) = wsl(&["--manage", NAME, "--compact"]);
    println!("the compaction: {said}, {:?} bytes", engine.disk_used().await.unwrap());
    assert!(done);
    engine.start().await.unwrap();
    starts(2).await;

    // Somebody ends WSL while the agent works. On a computer that is not CI's only our part of it.
    let end: &[&str] =
        if std::env::var_os("CI").is_some() { &["--shutdown"] } else { &["--terminate", NAME] };
    assert!(wsl(end).0);
    // A question that comes before Windows has told of the end finds nobody; the program asks again.
    let began = Instant::now();
    while let Err(error) = api.ping().await {
        assert!(began.elapsed() < Duration::from_secs(60), "{error}");
        sleep(Duration::from_millis(200)).await;
    }
    starts(3).await;

    // The clock as it is after a night's sleep.
    engine.stop().await.unwrap();
    inside("date -s @$(($(date +%s) - 3600))");
    engine.start().await.unwrap();
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    assert!(now.abs_diff(inside("date +%s").parse().unwrap()) <= 5);
    starts(4).await;

    // The distribution as an earlier version of the program left it.
    inside(&format!("cd /opt/sellerclaw-engine && mv {VERSION} old && ln -sfn old current"));
    std::fs::write(home.join("engine-version"), "old").unwrap();
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    let began = Instant::now();
    engine.prepare(&|_, _| {}).await.unwrap();
    println!("the update: {:?}", began.elapsed());
    assert_eq!(engine.check().await.unwrap(), Check::Ready);
    assert_eq!(
        inside("readlink /opt/sellerclaw-engine/current; ls /opt/sellerclaw-engine | wc -l"),
        format!("{VERSION}\n2")
    );
    engine.start().await.unwrap();
    starts(5).await;

    // The program is closed by force: Docker stops by itself, and nothing is broken.
    drop((api, engine));
    let began = Instant::now();
    while !inside("pidof dockerd").is_empty() {
        assert!(began.elapsed() < Duration::from_secs(60), "Docker still runs");
        sleep(Duration::from_millis(500)).await;
    }
    println!("the end without a word: {:?}", began.elapsed());
    assert!(inside("tail -n 5 /var/log/sellerclaw-engine.log").contains("Daemon shutdown complete"));
    let (api, engine) = program(&home);
    assert!(api.container(NAME).await.unwrap().unwrap().state.running, "asking starts the engine");
    starts(6).await;

    engine.remove().await.unwrap();
    assert!(!wsl(&["--list", "--quiet"]).1.contains(NAME));
    assert!(!home.join("engine").exists());
}
