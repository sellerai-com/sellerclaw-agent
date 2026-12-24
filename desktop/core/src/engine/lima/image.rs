//! The disk with the virtual machine's system. Built by `engine/lima/build-image.sh`, published once
//! under a name of its own, and downloaded for this Mac's processor only.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::Duration;

use reqwest::header::RANGE;
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::time::sleep;

use super::{EngineError, Progress};

const PIN: &str = if cfg!(target_arch = "aarch64") {
    include_str!("../../../../engine/lima/image-aarch64.json")
} else {
    include_str!("../../../../engine/lima/image-x86_64.json")
};

/// Tries in a row that brought nothing.
const TRIES: u32 = 3;
const PAUSE: Duration = Duration::from_secs(3);
const SILENCE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Image {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

impl Image {
    pub fn pinned() -> Self {
        serde_json::from_str(PIN).unwrap_or_default()
    }

    pub fn name(&self) -> &str {
        self.url.rsplit('/').next().unwrap_or_default()
    }

    /// Goes on where an earlier download broke off. Only the size is looked at: Lima compares the
    /// digest when it makes the machine.
    pub async fn fetch(&self, file: &Path, progress: Progress<'_>) -> Result<(), EngineError> {
        if size(file)? == self.size {
            return Ok(());
        }
        let part = file.with_extension("part");
        let client = Client::builder()
            .connect_timeout(SILENCE)
            .read_timeout(SILENCE)
            .build()
            .map_err(|error| EngineError::Failed(full(&error)))?;
        let mut tries = 0;
        loop {
            let before = size(&part)?;
            match self.go_on(&client, &part, before, progress).await {
                Err(EngineError::Download(error)) => {
                    tries = if size(&part)? > before { 0 } else { tries + 1 };
                    if tries == TRIES {
                        return Err(EngineError::Download(error));
                    }
                    tracing::warn!(%error, "the download goes on in a moment");
                    sleep(PAUSE).await;
                }
                done => {
                    done?;
                    return Ok(fs::rename(&part, file)?);
                }
            }
        }
    }

    async fn go_on(
        &self,
        client: &Client,
        part: &Path,
        mut have: u64,
        progress: Progress<'_>,
    ) -> Result<(), EngineError> {
        let lost = |error: reqwest::Error| EngineError::Download(full(&error));
        progress(have, self.size);
        if have != self.size {
            let request = client.get(&self.url).header(RANGE, format!("bytes={have}-"));
            let answer = request.send().await.and_then(reqwest::Response::error_for_status);
            let mut answer = answer.map_err(lost)?;
            let mut file = tokio::fs::OpenOptions::new().create(true).append(true).open(part).await?;
            // Some proxies send everything from the start again.
            if answer.status() != StatusCode::PARTIAL_CONTENT {
                file.set_len(0).await?;
                have = 0;
            }
            while let Some(bytes) = answer.chunk().await.map_err(lost)? {
                file.write_all(&bytes).await?;
                file.flush().await?;
                have += bytes.len() as u64;
                progress(have, self.size);
            }
        }
        if have == self.size {
            Ok(())
        } else {
            Err(EngineError::Download(format!("{have} bytes instead of {}", self.size)))
        }
    }
}

fn size(file: &Path) -> io::Result<u64> {
    match fs::metadata(file) {
        Ok(file) => Ok(file.len()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

/// With what caused it: the library's own words are only "error sending request".
fn full(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}
