//! Names and addresses. They match `install.sh`: a container started by the command and one started
//! by the program are the same container, so either can look after it.

use std::path::PathBuf;

pub const IMAGE_REPO: &str = "ghcr.io/sellerai-com/sellerclaw-agent";
/// The container and, with `-data`, its volume.
pub const NAME: &str = "sellerclaw-agent";

/// Inside the container.
pub const CONTROL_PORT: u16 = 8001;
pub const VIEW_PORT: u16 = 6080;

/// Time the agent gets to say goodbye to the cloud (see `install.sh::STOP_TIMEOUT_S`).
pub const STOP_TIMEOUT_S: u32 = 30;
/// See `install.sh::HEALTH_TIMEOUT_S`.
pub const HEALTH_TIMEOUT_S: u64 = 240;

/// The agent's image as it travels. For the first screen only; the real number comes with the download.
pub const IMAGE_DOWNLOAD_BYTES: u64 = 1_210_000_000;
/// The image unpacked, a second copy during an update, and the agent's own data.
pub const NEED_DISK_BYTES: u64 = 8_000_000_000;
/// Asked for again once the setup is under way: the engine must not run into a full disk halfway.
pub const KEEP_FREE_BYTES: u64 = 1_500_000_000;
/// A newer version of the agent is downloaded and unpacked beside the working one.
pub const UPDATE_DISK_BYTES: u64 = 6_000_000_000;
/// The disk filled up during the download or the unpacking.
pub const MORE_DISK_BYTES: u64 = 4_000_000_000;
/// Memory of the whole computer. A machine sold as "4 GB" reports a little less, "8 GB" as well. On
/// macOS and Windows a second system runs beside the owner's own.
pub const NEED_MEMORY_BYTES: u64 = if cfg!(target_os = "linux") { 3_500_000_000 } else { 7_000_000_000 };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Production,
    Staging,
    /// The developer's stack on this computer.
    Local,
}

impl Profile {
    fn named(name: &str) -> Option<Self> {
        match name {
            "production" => Some(Self::Production),
            "staging" => Some(Self::Staging),
            "local" => Some(Self::Local),
            _ => None,
        }
    }

    /// The cloud this program was built for: staging in a beta, production in a stable version. It is
    /// in the program itself, because the owner opens it from a menu and the system at sign-in, and
    /// neither passes a variable.
    fn built_for() -> Self {
        option_env!("SELLERCLAW_BUILD_ENV").and_then(Self::named).unwrap_or(Self::Production)
    }
}

/// Which SellerClaw cloud, which image. `SELLERCLAW_ENV` picks another profile than the build's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub profile: Profile,
    /// The cloud as this program reaches it.
    pub api_url: String,
    /// The cloud as the agent reaches it from inside its container.
    pub agent_api_url: String,
    pub web_url: String,
    pub image: String,
    pub container: String,
    pub volume: String,
    /// Settings, logs and (Windows, macOS) the engine's files.
    pub home: PathBuf,
    /// Files that came with the program (Windows, macOS: `engine/`). The window knows where they are.
    pub resources: Option<PathBuf>,
    /// Where the owner finds what they asked to save.
    pub downloads: PathBuf,
}

impl Config {
    pub fn new(profile: Profile, home: PathBuf) -> Self {
        let (api, agent_api, web, tag) = match profile {
            Profile::Production => (
                "https://api.sellerclaw.ai",
                "https://api.sellerclaw.ai",
                "https://app.sellerclaw.ai",
                "latest",
            ),
            Profile::Staging => (
                "https://sellerclaw-staging.fly.dev",
                "https://sellerclaw-staging.fly.dev",
                "https://staging-app.sellerclaw.ai",
                "beta",
            ),
            Profile::Local => {
                ("http://localhost:8000", "http://host.docker.internal:8000", "http://localhost:3000", "beta")
            }
        };
        Self {
            profile,
            api_url: api.into(),
            agent_api_url: agent_api.into(),
            web_url: web.into(),
            image: format!("{IMAGE_REPO}:{tag}"),
            container: NAME.into(),
            volume: format!("{NAME}-data"),
            home,
            resources: None,
            downloads: dirs::download_dir().or_else(dirs::home_dir).unwrap_or_else(std::env::temp_dir),
        }
    }

    /// The profile from `SELLERCLAW_ENV`, the image from `SELLERCLAW_IMAGE`, the folder from
    /// `SELLERCLAW_DESKTOP_HOME`; without them the build's own profile in the user's own folder.
    /// `SELLERCLAW_DESKTOP_NAME` renames the container, so a check never meets a real agent, and
    /// `SELLERCLAW_DESKTOP_RESOURCES` says where `engine/` lies when there is no window to know it.
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let profile =
            var("SELLERCLAW_ENV").as_deref().and_then(Profile::named).unwrap_or_else(Profile::built_for);
        let home = var("SELLERCLAW_DESKTOP_HOME").map_or_else(default_home, PathBuf::from);
        let mut config = Self::new(profile, home);
        if let Some(image) = var("SELLERCLAW_IMAGE") {
            config.image = image;
        }
        if let Some(name) = var("SELLERCLAW_DESKTOP_NAME") {
            config.volume = format!("{name}-data");
            config.container = name;
        }
        if let Some(url) = var("SELLERCLAW_API_URL") {
            config.api_url = url.clone();
            config.agent_api_url = var("SELLERCLAW_AGENT_API_URL").unwrap_or(url);
        }
        if let Some(url) = var("SELLERCLAW_WEB_URL") {
            config.web_url = url;
        }
        config.resources = var("SELLERCLAW_DESKTOP_RESOURCES").map(PathBuf::from);
        config
    }
}

/// Short on macOS and Linux on purpose: Lima puts unix sockets under it, and their path may not be
/// longer than about a hundred characters. On Windows it is the folder the uninstaller clears; the
/// program itself is installed into `SellerClaw` beside it, and removing the agent must not touch that.
fn default_home() -> PathBuf {
    let base = if cfg!(windows) { dirs::data_local_dir() } else { dirs::home_dir() };
    let name = if cfg!(windows) { "ai.sellerclaw.desktop" } else { ".sellerclaw-desktop" };
    base.unwrap_or_else(std::env::temp_dir).join(name)
}
