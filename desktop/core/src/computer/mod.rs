//! [`System`](crate::system::System) of this computer.

use std::io;

use reqwest::Url;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::Computer;
#[cfg(target_os = "macos")]
pub use mac::Computer;
#[cfg(windows)]
pub use windows::Computer;

/// Only a page on the web or on this computer may go to the system's opener, which opens anything.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn page(url: &str) -> io::Result<Url> {
    Url::parse(url)
        .ok()
        .filter(|url| match url.scheme() {
            "https" => true,
            "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1")),
            _ => false,
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a page"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pages_are_opened() {
        for good in [
            "https://app.sellerclaw.ai/device?user_code=KTRW-93PX&from=desktop",
            "http://localhost:5173/team/hosting",
            "http://127.0.0.1:6080/",
        ] {
            assert_eq!(page(good).unwrap().as_str(), good);
        }
        for bad in [
            "http://example.com/",
            "http://localhost:80@example.com/",
            "http://localhost.example.com/",
            "file:///etc/passwd",
            "/etc/passwd",
            "--help",
            "",
        ] {
            assert!(page(bad).is_err(), "{bad}");
        }
    }
}
