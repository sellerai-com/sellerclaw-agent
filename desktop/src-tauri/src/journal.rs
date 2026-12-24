//! The program's own log: `program.log` in its folder, and one older file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tracing_subscriber::filter::LevelFilter;

const FILE: &str = "program.log";
const OLDER: &str = "program.old.log";
const LIMIT: u64 = 1_000_000;
/// Set to anything, it makes the program write down every command it runs.
const VERBOSE: &str = "SELLERCLAW_DESKTOP_VERBOSE";

/// Sends the log and every panic to the file. Without a writable folder the program works all the same.
pub fn open(home: &Path) {
    let file = match Journal::open(home, LIMIT) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("no log in {}: {error}", home.display());
            return;
        }
    };
    let verbose = std::env::var_os(VERBOSE).is_some();
    tracing_subscriber::fmt()
        .with_max_level(if verbose { LevelFilter::DEBUG } else { LevelFilter::INFO })
        .with_ansi(false)
        .with_writer(Mutex::new(file))
        .init();
    std::panic::set_hook(Box::new(|panic| tracing::error!("{panic}")));
    tracing::info!(version = env!("CARGO_PKG_VERSION"), os = std::env::consts::OS, "opened");
}

struct Journal {
    home: PathBuf,
    file: File,
    size: u64,
    limit: u64,
}

impl Journal {
    fn open(home: &Path, limit: u64) -> io::Result<Self> {
        let mut folder = fs::DirBuilder::new();
        folder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        folder.create(home)?;
        let file = append(home)?;
        let size = file.metadata()?.len();
        Ok(Self { home: home.to_owned(), file, size, limit })
    }
}

fn append(home: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(home.join(FILE))
}

impl Write for Journal {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        if self.size > 0 && self.size + line.len() as u64 > self.limit {
            fs::rename(self.home.join(FILE), self.home.join(OLDER))?;
            self.file = append(&self.home)?;
            self.size = 0;
        }
        let written = self.file.write(line)?;
        self.size += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_older_half_is_kept_and_the_rest_goes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("new folder");
        let mut journal = Journal::open(&home, 10).unwrap();
        for line in ["1 first\n", "2 second\n", "3 third\n"] {
            journal.write_all(line.as_bytes()).unwrap();
        }
        assert_eq!(fs::read_to_string(home.join(FILE)).unwrap(), "3 third\n");
        assert_eq!(fs::read_to_string(home.join(OLDER)).unwrap(), "2 second\n");

        // The next start of the program goes on in the same file and knows its size.
        let mut journal = Journal::open(&home, 10).unwrap();
        journal.write_all(b"4\n").unwrap();
        assert_eq!(fs::read_to_string(home.join(FILE)).unwrap(), "3 third\n4\n");
    }
}
