//! The menu bar of macOS. Without Edit in it, copy and paste do not work in the window.

use tauri::AppHandle;
use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};

use crate::texts::Texts;
use crate::tray::QUIT;

pub fn build(app: &AppHandle, texts: &Texts) -> tauri::Result<Menu<tauri::Wry>> {
    // Not the system's own Quit: that one would end the program under a working agent.
    let quit = MenuItemBuilder::with_id(QUIT, texts.get("tray.quit")).accelerator("Cmd+Q").build(app)?;
    let program = SubmenuBuilder::new(app, "SellerClaw")
        .about(None)
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .item(&quit)
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let window = SubmenuBuilder::new(app, "Window").minimize().close_window().build()?;
    MenuBuilder::new(app).items(&[&program, &edit, &window]).build()
}
