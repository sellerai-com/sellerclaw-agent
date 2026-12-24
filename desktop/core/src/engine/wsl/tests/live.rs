//! Linux with Docker instead of Windows with WSL, and everything else as it is: the archive, Docker in
//! it and the way there. See `engine/wsl/test/wsl.exe`.

use serde_json::json;

use super::super::*;
use crate::config::Profile;
use crate::docker_api::DockerApi;
use crate::host::RealHost;

struct Played(&'static str);

impl Windows for Played {
    fn emulated(&self) -> bool {
        false
    }
    fn build(&self) -> u32 {
        26100
    }
    fn service(&self, _name: &str) -> bool {
        true
    }
    fn hypervisor(&self) -> bool {
        true
    }
    fn firmware(&self) -> bool {
        true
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
        let folder = ["container", "inspect", "-f", "{{index .Config.Labels \"folder\"}}", self.0];
        let told = std::process::Command::new("docker").args(folder).output().unwrap();
        let folder = String::from_utf8(told.stdout).unwrap().trim().into();
        let distro = Distro { name: self.0.into(), folder, whole: true };
        if told.status.success() { vec![distro] } else { Vec::new() }
    }
    fn no_welcome(&self) -> io::Result<()> {
        Ok(())
    }
    fn wsl(&self) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/wsl/test/wsl.exe")
    }
    fn sha256(&self, _file: &Path) -> io::Result<String> {
        unreachable!()
    }
    fn elevate(&self, _args: &str) -> io::Result<u32> {
        unreachable!()
    }
}

/// `SCDESK_RESOURCES` is the folder with `engine/sellerclaw-engine-….tar.gz` in it.
#[tokio::test]
#[ignore = "needs Docker, the archive of engine/wsl/build.sh and the internet"]
async fn the_real_engine() {
    const DISTRO: &str = "scdesk-windows-live";
    let image = std::env::var("SCDESK_IMAGE").unwrap_or_else(|_| "quay.io/libpod/alpine:latest".into());
    let home = tempfile::tempdir().unwrap();
    let mut config = Config::new(Profile::Production, home.path().into());
    config.container = DISTRO.into();
    config.resources = Some(std::env::var_os("SCDESK_RESOURCES").unwrap().into());
    let program = || {
        let engine = Arc::new(Wsl::on(Arc::new(Played(DISTRO)), &config, Arc::new(RealHost)));
        (DockerApi::new(engine.clone()), engine)
    };
    let (api, engine) = program();
    let inside = async |command: &str| {
        engine.wire.inside(["/bin/sh", "-c", command]).timeout(ANSWER).run().await.unwrap().out()
    };
    let page = async || {
        inside("for i in 1 2 3 4 5 6 7 8 9; do wget -qO- 127.0.0.1:18001 && break; sleep 1; done").await
    };
    let step = |what: &str, began: Instant| println!("{what}: {:.1} s", began.elapsed().as_secs_f32());

    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    let began = Instant::now();
    engine.prepare(&|_, _| {}).await.unwrap();
    step("the import", began);
    assert_eq!(engine.check().await.unwrap(), Check::Ready);
    let began = Instant::now();
    engine.start().await.unwrap();
    step("the first start", began);
    println!("api {}", api.ping().await.unwrap());

    let mut pull = api.pull(&image).await.unwrap();
    while pull.next(false).await.unwrap().is_some() {}
    let serve = "echo start >> /data/said; \
        while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\n%s' \"$(cat /data/said)\" | nc -l -p 8001; done";
    let spec = json!({
        "Image": image,
        "Cmd": ["sh", "-c", serve],
        "ExposedPorts": {"8001/tcp": {}},
        "HostConfig": {
            "PortBindings": {"8001/tcp": [{"HostIp": "127.0.0.1", "HostPort": "18001"}]},
            "Binds": ["agent-data:/data"],
            "RestartPolicy": {"Name": "unless-stopped"},
        },
    });
    api.create("agent", &spec).await.unwrap();
    api.start("agent").await.unwrap();
    assert_eq!(page().await, "start");

    let began = Instant::now();
    engine.stop().await.unwrap();
    step("the stop", began);
    let began = Instant::now();
    engine.start().await.unwrap();
    step("the second start", began);
    assert_eq!(page().await, "start\nstart", "the agent comes back with what it knew");

    // The distribution as an earlier version of the program left it.
    inside(&format!("cd {ENGINE} && mv {VERSION} old && ln -sfn old current")).await;
    fs::write(&engine.stamp, "old").unwrap();
    assert_eq!(engine.check().await.unwrap(), Check::Prepare);
    let began = Instant::now();
    engine.prepare(&|_, _| {}).await.unwrap();
    step("the update", began);
    assert_eq!(engine.check().await.unwrap(), Check::Ready);
    assert_eq!(
        inside(&format!("ls {ENGINE}; readlink {ENGINE}/current")).await,
        format!("{VERSION}\ncurrent\n{VERSION}")
    );
    engine.start().await.unwrap();
    assert_eq!(page().await, "start\nstart\nstart", "and after an update too");

    // Somebody closes the program by force.
    *engine.keeper.lock().await = None;
    let began = Instant::now();
    while !inside("pidof dockerd").await.is_empty() {
        assert!(began.elapsed() < STOP, "Docker still runs");
        sleep(Duration::from_millis(200)).await;
    }
    step("the end without a word", began);
    assert!(inside(&format!("cat {LOG}")).await.contains("Daemon shutdown complete"));

    // The next start of the program finds everything.
    let (api, next) = program();
    assert!(api.container("agent").await.unwrap().unwrap().state.running, "asking starts the engine");
    assert_eq!(page().await, "start\nstart\nstart\nstart");
    next.remove().await.unwrap();
    assert_eq!(next.here(), Here::Nothing);
    assert!(!next.folder.exists());
}
