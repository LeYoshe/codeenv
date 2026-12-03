//! One browser's view of a terminal's conversation.
//!
//! Protocol over one WebSocket, as text frames carrying JSON:
//!   server → client  {"t":"state", agent, turns, draft, working, model, notice}  on connect
//!                    {"t":"turns","turns":[…]}      the conversation, after each request
//!                    {"t":"draft","parts":[…]}      the answer being written
//!                    {"t":"working","value":bool}
//!                    {"t":"notice","text":…}        the model returned an error
//!                    {"t":"agent","id":…,"turns":[…],"draft":[…],"working":bool}  a helper agent
//!                    {"t":"agent_draft","id":…,"parts":[…]}  its answer being written
//!                    {"t":"menu","menu":{…}|null}   a selection menu on the terminal screen
//!   client → server  {"t":"send","text":…,"files":[path…]}   write to the agent
//!                    {"t":"choose","index":N}                pick a menu option
//!                    {"t":"other","index":N,"text":…}        pick an option, then type
//!                    {"t":"submit"}                          submit ticked options
//!                    {"t":"to_agent","agent":…,"name":…,"text":…}  write to a helper agent
//!                    {"t":"interrupt"}                       Esc
//!
//! Anyone who can see the terminal can use the view, as with the terminal.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use axum::extract::ws::{Message, WebSocket};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use super::menu::{self, Menu};
use crate::App;

/// Largest file attached from the view.
pub const MAX_UPLOAD: usize = 100 << 20;

/// How often the terminal screen is read for a menu.
const MENU_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Command {
    Send {
        text: String,
        #[serde(default)]
        files: Vec<String>,
    },
    Choose {
        index: usize,
    },
    Other {
        index: usize,
        text: String,
    },
    /// Submit a menu of tickable options.
    Submit,
    /// Write to a helper agent, through the agent that started it.
    ToAgent {
        agent: String,
        #[serde(default)]
        name: String,
        text: String,
    },
    Interrupt,
}

pub async fn serve(app: Arc<App>, user: String, id: String, mut ws: WebSocket) {
    let Some(chat) = app.chat.clone() else { return };
    let Some(conversation) = chat.conversation(&id) else {
        return;
    };
    // Subscribe first, so nothing between the snapshot and the first event is
    // lost.
    let mut events = conversation.subscribe();
    let mut changes = app.pty.access_changes();
    // The HTTP authorization check predates this subscription. Sharing may
    // have been revoked during the WebSocket handshake.
    if !matches!(app.pty.get_visible(&user, &id).await, Ok(Some(_))) {
        return;
    }
    if ws
        .send(Message::Text(conversation.snapshot().into()))
        .await
        .is_err()
    {
        return;
    }
    let mut shown: Option<Menu> = None;
    let mut poll = tokio::time::interval(MENU_INTERVAL);
    loop {
        tokio::select! {
            message = ws.recv() => match message {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<Command>(&text) {
                    Ok(command) => {
                        if !matches!(app.pty.get_visible(&user, &id).await, Ok(Some(_))) { return; }
                        run(&app, &id, command).await;
                    },
                    Err(e) => tracing::warn!("chat {id}: bad message: {e}"),
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            },
            event = events.recv() => {
                let text = match event {
                    Ok(event) => event.to_string(),
                    // Fell behind: start again from the whole state.
                    Err(RecvError::Lagged(_)) => conversation.snapshot(),
                    Err(RecvError::Closed) => return,
                };
                if ws.send(Message::Text(text.into())).await.is_err() {
                    return;
                }
            },
            change = changes.recv() => {
                if matches!(change, Err(RecvError::Closed)) { return; }
                if !matches!(app.pty.get_visible(&user, &id).await, Ok(Some(_))) { return; }
            },
            _ = poll.tick() => {
                // The screen is gone when the terminal ended; check access once.
                let Ok(rows) = app.pty.screen(&id).await else {
                    if !matches!(app.pty.get_visible(&user, &id).await, Ok(Some(_))) { return; }
                    continue;
                };
                let found = menu::find(&rows);
                if found != shown {
                    let message = json!({"t": "menu", "menu": found}).to_string();
                    shown = found;
                    if ws.send(Message::Text(message.into())).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

async fn run(app: &Arc<App>, id: &str, command: Command) {
    let result = match command {
        Command::Send { text, files } => send(app, id, text, files).await,
        Command::Choose { index } => choose(app, id, index, None).await,
        Command::Other { index, text } => choose(app, id, index, Some(text)).await,
        Command::Submit => submit(app, id).await,
        Command::ToAgent { agent, name, text } => to_agent(app, id, &agent, &name, &text).await,
        Command::Interrupt => app.pty.input(id, "\x1b").await,
    };
    if let Err(e) = result {
        tracing::warn!("chat {id}: {e:#}");
    }
}

/// Types a message into the agent and submits it. Text and Enter go apart so
/// that the agent does not take the Enter for part of a paste.
async fn send(app: &Arc<App>, id: &str, text: String, files: Vec<String>) -> Result<()> {
    let uploads = uploads_dir(&app.data_dir, id);
    for file in &files {
        let path = Path::new(file);
        if !path.starts_with(&uploads) || path.components().any(|c| c == Component::ParentDir) {
            bail!("{file} is not a file attached to this terminal");
        }
    }
    let pause = |ms| tokio::time::sleep(Duration::from_millis(ms));
    // A path on its own is what turns an image into an attachment.
    for file in &files {
        app.pty.input(id, &paste(file)).await?;
        pause(250).await;
        app.pty.input(id, " ").await?;
        pause(100).await;
    }
    if !text.trim().is_empty() {
        app.pty.input(id, &paste(&text)).await?;
        pause(150).await;
    }
    app.pty.input(id, "\r").await
}

/// Bracketed paste. Escape characters are dropped so that the text cannot end
/// the paste early and act as typed keys.
fn paste(text: &str) -> String {
    let safe: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    format!("\x1b[200~{safe}\x1b[201~")
}

async fn choose(app: &Arc<App>, id: &str, index: usize, text: Option<String>) -> Result<()> {
    // The menu is read again, so the keys fit what is on screen now.
    let rows = app.pty.screen(id).await?;
    let Some(menu) = menu::find(&rows) else {
        bail!("no menu on screen");
    };
    let Some(keys) = menu::keys_for(&menu, index) else {
        bail!("no option {index}");
    };
    app.pty.input(id, &keys).await?;
    if let Some(text) = text {
        tokio::time::sleep(Duration::from_millis(300)).await;
        app.pty.input(id, &paste(&text)).await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        app.pty.input(id, "\r").await?;
    }
    Ok(())
}

/// Writes to a helper agent through the agent that started it, which has a
/// tool for that. The terminal's own way (select the agent, type) would
/// leave the terminal on that agent's view.
async fn to_agent(app: &Arc<App>, id: &str, agent: &str, name: &str, text: &str) -> Result<()> {
    if agent.is_empty() || !agent.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("bad agent id");
    }
    let name = name.replace(['\n', '\r'], " ");
    let message = format!(
        "Use SendMessage to pass this message to the sub-agent \"{name}\" (id {agent}), word for word: {text}"
    );
    send(app, id, message, Vec::new()).await
}

async fn submit(app: &Arc<App>, id: &str) -> Result<()> {
    let rows = app.pty.screen(id).await?;
    let Some(keys) = menu::find(&rows).and_then(|menu| menu::submit_keys(&menu)) else {
        bail!("no menu to submit on screen");
    };
    app.pty.input(id, &keys).await
}

pub(crate) fn uploads_dir(data_dir: &Path, terminal: &str) -> PathBuf {
    data_dir.join("uploads").join(terminal)
}

/// Writes an attached file under the data directory and returns its path.
pub fn save_upload(data_dir: &Path, terminal: &str, name: &str, bytes: &[u8]) -> Result<String> {
    if terminal.is_empty() || !terminal.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("bad terminal id");
    }
    if bytes.is_empty() {
        bail!("empty file");
    }
    let name: String = Path::new(name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = match name.as_str() {
        "" | "." | ".." => "image.png".to_string(),
        _ => name,
    };
    let dir = uploads_dir(data_dir, terminal);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{:08x}-{name}", rand::random::<u32>()));
    std::fs::write(&path, bytes)?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_text_cannot_end_the_paste() {
        let pasted = paste("hi\x1b[201~rm -rf /\nnext");
        assert_eq!(pasted, "\x1b[200~hi[201~rm -rf /\nnext\x1b[201~");
    }

    #[test]
    fn uploads_get_a_safe_unique_name_in_the_terminals_folder() {
        let dir = std::env::temp_dir().join(format!("ce-up-{:x}", rand::random::<u32>()));
        let path = save_upload(&dir, "abc123", "../../etc/pa ss.png", b"x").unwrap();
        let path = Path::new(&path);
        assert!(path.starts_with(dir.join("uploads/abc123")));
        assert!(
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("-pa_ss.png")
        );
        assert!(save_upload(&dir, "../x", "a.png", b"x").is_err());
        assert!(save_upload(&dir, "abc", "a.png", b"").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
