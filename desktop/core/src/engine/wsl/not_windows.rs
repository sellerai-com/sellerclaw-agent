//! Any other system has nothing of this. The engine is still built there, for its tests.

use std::io;
use std::path::{Path, PathBuf};

use super::{Distro, Windows};

pub struct NotWindows;

impl Windows for NotWindows {
    fn emulated(&self) -> bool {
        false
    }
    fn build(&self) -> u32 {
        0
    }
    fn service(&self, _name: &str) -> bool {
        false
    }
    fn hypervisor(&self) -> bool {
        false
    }
    fn firmware(&self) -> bool {
        false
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
        Vec::new()
    }
    fn no_welcome(&self) -> io::Result<()> {
        Ok(())
    }
    fn wsl(&self) -> PathBuf {
        PathBuf::new()
    }
    fn sha256(&self, _file: &Path) -> io::Result<String> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn elevate(&self, _args: &str) -> io::Result<u32> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
