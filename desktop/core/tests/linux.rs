//! Podman of the system, for real: an ordinary user on a computer with Podman, and the internet or
//! an image that is there already. In CI and by hand:
//! `cargo test --test linux -- --ignored`, with `SCDESK_IMAGE` naming a small image with a shell.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use sellerclaw_desktop_core::config::{Config, Profile};
use sellerclaw_desktop_core::docker_api::DockerApi;
use sellerclaw_desktop_core::engine::podman::Podman;
use sellerclaw_desktop_core::engine::{Check, Engine};
use sellerclaw_desktop_core::host::RealHost;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::sleep;

const NAME: &str = "scdesk-linux-test";

fn services() -> usize {
    let mut found = 0;
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let line = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        found += usize::from(String::from_utf8_lossy(&line).contains(&format!("{NAME}.sock")));
    }
    found
}

fn engine(home: &std::path::Path) -> Podman {
    let mut config = Config::new(Profile::Production, home.into());
    config.container = NAME.into();
    Podman::new(&config, Arc::new(RealHost))
}

/// What the container answers on its port, as the owner's computer sees it.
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

#[tokio::test]
#[ignore = "needs Podman"]
async fn a_container_lives_through_everything_the_program_does() {
    let image = std::env::var("SCDESK_IMAGE").unwrap_or_else(|_| "quay.io/libpod/alpine:latest".into());
    let home = tempfile::tempdir().unwrap();
    let engine = Arc::new(engine(home.path()));
    assert_eq!(engine.check().await.unwrap(), Check::Ready);
    engine.stop().await.unwrap(); // Nothing runs yet.
    engine.start().await.unwrap();
    let api = DockerApi::new(engine.clone());
    println!("api {}", api.ping().await.unwrap());

    if api.image(&image).await.unwrap().is_none() {
        let mut pull = api.pull(&image).await.unwrap();
        while pull.next(false).await.unwrap().is_some() {}
    }
    println!("image {:?}", api.image(&image).await.unwrap());

    let _ = api.remove(NAME).await;
    let serve =
        "while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\n%s' \"$(cat /data/said)\" | nc -l -p 8001; done";
    api.create(
        NAME,
        &json!({
            "Image": image,
            "Cmd": ["sh", "-c", serve],
            "ExposedPorts": {"8001/tcp": {}},
            "HostConfig": {
                "PortBindings": {"8001/tcp": [{"HostIp": "127.0.0.1", "HostPort": "18001"}]},
                "Binds": [format!("{NAME}-data:/data")],
                "ExtraHosts": ["host.docker.internal:host-gateway"],
                "RestartPolicy": {"Name": "unless-stopped"},
            },
        }),
    )
    .await
    .unwrap();

    // A file put in before the first start.
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(5);
    header.set_mode(0o600);
    tar.append_data(&mut header, "said", &b"hello"[..]).unwrap();
    api.put_archive(NAME, "/data", tar.into_inner().unwrap()).await.unwrap();

    api.start(NAME).await.unwrap();
    assert!(page_within(18001, 10).await.unwrap().ends_with("hello"));
    let hosts = api.read_file(NAME, "/etc/hosts").await.unwrap().unwrap();
    println!("hosts\n{}", String::from_utf8_lossy(&hosts));
    assert!(String::from_utf8_lossy(&hosts).contains("host.docker.internal"));

    // The program is closed or killed and opened again: the container never notices.
    engine.stop().await.unwrap();
    assert_eq!(services(), 0);
    assert!(page_within(18001, 5).await.is_some(), "it works without the service");
    let engine = Arc::new(self::engine(home.path()));
    let api = DockerApi::new(engine.clone());
    assert!(api.container(NAME).await.unwrap().unwrap().state.running, "connecting starts the service");

    api.stop(NAME, 1).await.unwrap();
    assert!(page(18001).await.is_none());
    api.start(NAME).await.unwrap();
    assert!(page_within(18001, 10).await.unwrap().ends_with("hello"), "the data stays");

    api.stop(NAME, 1).await.unwrap();
    api.remove(NAME).await.unwrap();
    api.remove_volume(&format!("{NAME}-data")).await.unwrap();
    engine.remove().await.unwrap();
    assert_eq!(services(), 0);
}
