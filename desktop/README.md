# SellerClaw for Mac, Windows and Linux

A small program that installs the SellerClaw agent on the client's own computer and keeps it running,
without a terminal. The agent is the released image `ghcr.io/sellerai-com/sellerclaw-agent`, unchanged;
the program brings what runs it, starts it with the arguments of `install.sh` and looks after it.

| System | What runs the agent | Comes as |
|---|---|---|
| Linux: Ubuntu 24.04+, Mint 22+, Debian 13+ | rootless Podman, a dependency of the package | `.deb`, updates through our apt repository |
| Windows 10 and 11, x64 | a WSL 2 distribution of our own with Docker in it | installer without administrator's rights, updates itself |
| macOS 13.5+, both processors | a small virtual machine started by Lima | `.dmg`, updates itself |

A working Docker with an agent installed by command is taken over as it is.

## How the parts talk

```
ui/  ── act, copy, open_link ──▶  src-tauri/  ── Action ──▶  core/  ──▶  Engine    Podman, WSL, Lima
     ◀────────── View ──────────              ◀── View ───         ──▶  Agent     the container and its local API
                                                                    ──▶  Cloud     sign-in, where the agent runs
                                                                    ──▶  System    disk, memory, autostart, sleep
```

- `core/src/flow/` decides everything. It holds the state, saves every step and can go on after a
  restart. Its only output is a `View` (`view.rs`), its only input an `Action`.
- The four parts are traits with fakes in the tests, so the whole flow is tested without a computer to
  install on. `real.rs` puts the real ones together.
- `ui/` draws a `View` and knows nothing else. No build step, no framework, no network.
- `src-tauri/` is the window, the tray, notifications, updates and the log.

## Folders

| Folder | What is in it |
|---|---|
| `core/` | everything the program does, without its window; `src/bin/check.rs` is the program as JSON lines |
| `src-tauri/` | the window (Tauri 2); `tauri.<system>.conf.json` is what differs in a system's package |
| `ui/` | the page in the window: screens, looks, `i18n/`, tests |
| `engine/wsl/`, `engine/lima/` | build the engines that Windows and macOS need |
| `packaging/` | packages, signatures, the apt repository, `latest.json`, publishing |
| `e2e/` | a whole life with a real engine and a real agent against a pretended cloud |

`.github/workflows/desktop.yml` checks all of it on the three systems and leaves unsigned packages to
try; `desktop-release.yml` ships a tag: [RELEASING.md](RELEASING.md).

## Work on it, on Linux

Rust 1.92+, Node 22+, Python 3.12+ and

```bash
sudo apt install libssl-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf \
  podman uidmap passt slirp4netns catatonit dbus-user-session
```

```bash
cd desktop
cargo test                                      # the core
cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --all --check
(cd ui && npm test && npm run look)             # every screen at http://127.0.0.1:3480
cargo check -p sellerclaw-desktop-core --target x86_64-pc-windows-msvc    # or aarch64-apple-darwin
```

The program beside a real agent on the same computer, with a container and a folder of its own:

```bash
export SELLERCLAW_DESKTOP_NAME=sellerclaw-dev SELLERCLAW_DESKTOP_HOME=/tmp/sellerclaw-dev
SELLERCLAW_ENV=staging cargo run -p sellerclaw-desktop       # `local`: the stack on this computer
```

| Variable | Meaning |
|---|---|
| `SELLERCLAW_ENV` | `production`, `staging`, `local`: the cloud and the agent's image, when it is another than the build's |
| `SELLERCLAW_BUILD_ENV` | the same, for the build: what the program is made for. A beta is made for staging, anything that says nothing for production |
| `SELLERCLAW_API_URL`, `SELLERCLAW_WEB_URL` | another cloud |
| `SELLERCLAW_AGENT_API_URL` | the same cloud as the agent reaches it from its container |
| `SELLERCLAW_IMAGE` | another agent |
| `SELLERCLAW_DESKTOP_NAME`, `SELLERCLAW_DESKTOP_HOME` | another container and folder than the installed program's |
| `SELLERCLAW_DESKTOP_RESOURCES` | the folder with `engine/` in it, for the program without its window |

A whole life with a real engine, about six minutes and a download of the agent: the sign-in, a move from
the cloud, stop, start, quit, a move away and back, the removal and nothing left behind.

```bash
cargo build -p sellerclaw-desktop-core --bins
python3 e2e/run.py --program target/debug/sellerclaw-desktop-check
```

It takes the published agent. What needs a newer one is proven with `--image`, and turns green in
`desktop.yml` when that agent is released. `e2e/fake_cloud.py` answers as the real cloud does: a change in
`src/agent/hosting` or `src/agent/connection` of sellerclaw belongs there as well.

The engines of Windows and of the Mac alone, on such a computer: the first lines of `core/tests/wsl.rs` and
`core/tests/lima.rs` say what they need.

A package:

```bash
cd src-tauri && TAURI_LINUX_AYATANA_APPINDICATOR=true npx @tauri-apps/cli@2.13.1 build --bundles deb
```

Tests of `packaging/` and `e2e/`, from the repository's root:

```bash
uv run --extra server python -m pytest desktop/packaging/test desktop/e2e
sudo desktop/packaging/test/apt.sh              # installs and removes for real: only where that is fine
```

## Removing

The program's own "Remove" takes the agent with everything it keeps. Removing the program itself goes
through the system, and first the agent has to stop:

| System | What the system runs | The agent's files |
|---|---|---|
| Windows | `packaging/windows/hooks.nsh`: closes the program, then `sellerclaw-desktop.exe --uninstall`, with "Delete the application data" also `--delete-data` | stay for a later installation, or go with the program |
| Linux | `packaging/linux/prerm`: asks the programs of all users to leave, waits until their agents have stopped | stay |
| macOS | nothing: the owner drags the program away | stay, "Remove" in the program first |

`packaging/test/setup.ps1` and `packaging/test/apt.sh` prove the first two.
