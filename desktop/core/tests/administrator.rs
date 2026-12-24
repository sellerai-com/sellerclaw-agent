//! The check program is started once more by Windows as administrator, like the real one.
#![cfg(windows)]
#![allow(clippy::unwrap_used)]

use std::process::{Command, Stdio};

#[test]
fn the_administrators_part_comes_before_everything_else() {
    const NO_FOLDER: i32 = 0x2000_0001;
    let program = Command::new(env!("CARGO_BIN_EXE_sellerclaw-desktop-check"))
        .args(["--install-wsl", r"C:\no such folder\wsl.msi"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(program.status.code(), Some(NO_FOLDER));
    assert!(program.stdout.is_empty(), "it showed a screen");
}
