//! What the page in the window may ask for.

use sellerclaw_desktop_core::view::{Action, View};
use tauri::{AppHandle, State, Url};
use tauri_plugin_clipboard_manager::ClipboardExt;

use crate::shell::{self, Shell};

/// The longest is the note to an administrator, in any language.
const COPY_LIMIT: usize = 1000;
/// Claude Code's window shows links to these.
const LINKS: [&str; 3] = ["claude.ai", "claude.com", "anthropic.com"];

#[tauri::command]
pub fn view(shell: State<'_, Shell>) -> View {
    shell.view()
}

#[tauri::command]
pub fn act(app: AppHandle, shell: State<'_, Shell>, action: Action) {
    match action {
        Action::Quit => shell::quit(&app),
        action => shell.act(action),
    }
}

#[tauri::command]
pub fn copy(app: AppHandle, text: String) -> Result<(), String> {
    if text.chars().count() > COPY_LIMIT {
        return Err("too long".into());
    }
    app.clipboard().write_text(text).map_err(|error| {
        tracing::warn!(%error, "nothing was copied");
        error.to_string()
    })
}

#[tauri::command]
pub fn open_link(shell: State<'_, Shell>, url: &str) -> Result<(), String> {
    let link = allowed(url).ok_or("this link is not opened from here")?;
    shell.open(&link).map_err(|error| {
        tracing::warn!(%error, "the browser did not open");
        error.to_string()
    })
}

fn allowed(link: &str) -> Option<Url> {
    let url = Url::parse(link).ok()?;
    let host = url.host_str()?;
    let known = LINKS
        .iter()
        .any(|site| host.strip_suffix(site).is_some_and(|before| before.is_empty() || before.ends_with('.')));
    let plain = url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    (known && plain).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_plans_own_pages_are_opened() {
        for link in [
            "https://claude.ai/oauth/authorize?code=true&state=x",
            "https://claude.com/cai/oauth/authorize",
            "https://console.anthropic.com/",
            "https://CLAUDE.AI/login",
        ] {
            assert!(allowed(link).is_some(), "{link}");
        }
        for link in [
            "http://claude.ai/",
            "https://notclaude.ai/",
            "https://claude.ai.example.com/",
            "https://claude.ai@example.com/",
            "https://someone@claude.ai/",
            "https://claude.ai:8443/",
            "https://example.com/?claude.ai",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "claude.ai",
            "",
        ] {
            assert!(allowed(link).is_none(), "{link}");
        }
    }
}
