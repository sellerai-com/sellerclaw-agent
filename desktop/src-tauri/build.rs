fn main() {
    // The release build fills this folder; without it the program is built all the same, for a look at
    // its window.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os != "linux")
        && let Err(error) = std::fs::create_dir_all("resources/engine")
    {
        panic!("resources/engine: {error}");
    }
    // Naming the commands puts them under the capabilities: anything not allowed there is refused.
    let commands = tauri_build::AppManifest::new().commands(&["view", "act", "copy", "open_link"]);
    if let Err(error) = tauri_build::try_build(tauri_build::Attributes::new().app_manifest(commands)) {
        panic!("{error:#}");
    }
}
