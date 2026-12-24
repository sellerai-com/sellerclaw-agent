//! The program without its window, for CI and for us. Every view is a line of JSON on the standard
//! output, every action a line of JSON on the standard input; the end of the input closes the
//! program. `SELLERCLAW_DESKTOP_HOME`, `SELLERCLAW_DESKTOP_NAME` and `XDG_CONFIG_HOME` keep it away
//! from the program installed on the same computer.

use std::io::BufRead;

use sellerclaw_desktop_core::config::Config;
use sellerclaw_desktop_core::engine::wsl::elevated_main;
use sellerclaw_desktop_core::flow::program;
use sellerclaw_desktop_core::real::parts;
use sellerclaw_desktop_core::view::Action;
use tracing_subscriber::filter::LevelFilter;

#[tokio::main]
async fn main() {
    // Windows started this copy as administrator: it installs and does nothing else.
    if let Some(code) = elevated_main() {
        std::process::exit(code);
    }

    let level = std::env::var("RUST_LOG").ok().and_then(|level| level.parse().ok());
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(level.unwrap_or(LevelFilter::INFO))
        .init();

    let (program, work) = program(parts(Config::from_env(), env!("CARGO_PKG_VERSION")));
    // A thread of its own: a read of the standard input cannot be broken off.
    let actions = program.actions;
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            match serde_json::from_str::<Action>(&line) {
                Ok(action) => {
                    if actions.send(action).is_err() {
                        break;
                    }
                }
                Err(error) => tracing::error!(%error, "not an action"),
            }
        }
    });

    let mut view = program.view;
    let print = async move {
        loop {
            let line = serde_json::to_string(&*view.borrow_and_update());
            println!("{}", line.unwrap_or_default());
            if view.changed().await.is_err() {
                break;
            }
        }
    };
    tokio::join!(print, work);
}
