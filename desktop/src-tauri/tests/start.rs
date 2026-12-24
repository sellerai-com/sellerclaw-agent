//! The program as others start it: the uninstaller, and Windows as administrator. Neither of them
//! waits for a window, so none may come.
#![cfg(any(windows, target_os = "linux"))]
#![allow(clippy::unwrap_used)]

use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

fn program(args: &[&str]) -> Command {
    let mut program = Command::new(env!("CARGO_BIN_EXE_sellerclaw-desktop"));
    program.args(args);
    program
}

fn end_of(mut program: Child) -> ExitStatus {
    let began = Instant::now();
    loop {
        if let Some(status) = program.try_wait().unwrap() {
            return status;
        }
        if began.elapsed() > Duration::from_secs(60) {
            program.kill().unwrap();
            panic!("it goes on and on");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// There is no agent of this name to stop. Without a display no window could open either.
#[cfg(target_os = "linux")]
#[test]
fn the_uninstaller_gets_its_answer_without_a_window() {
    let dir = tempfile::tempdir().unwrap();
    for args in [&["--uninstall"][..], &["--uninstall", "--delete-data"]] {
        let program = program(args)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env("DOCKER_HOST", "unix:///nowhere")
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("SELLERCLAW_API_URL", "http://127.0.0.1:9")
            .env("SELLERCLAW_DESKTOP_HOME", dir.path().join("home"))
            .env("SELLERCLAW_DESKTOP_NAME", "scdesk-test-uninstall")
            .env("SELLERCLAW_IMAGE", "localhost/scdesk-test-uninstall:none")
            .spawn()
            .unwrap();
        let status = end_of(program);
        let log = std::fs::read_to_string(dir.path().join("home/program.log")).unwrap();
        assert!(status.success(), "{args:?}: {status}, {log}");
    }
}

/// Its answer to a package that is not there, long before there is a window or a log.
#[cfg(windows)]
#[test]
fn the_administrators_part_comes_before_everything_else() {
    const NO_FOLDER: i32 = 0x2000_0001;
    let program = program(&["--install-wsl", r"C:\no such folder\wsl.msi"]).spawn().unwrap();
    assert_eq!(end_of(program).code(), Some(NO_FOLDER));
}
