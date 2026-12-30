//! One browser's view of an ACP session.
//!
//! Messages exchanged with the browser:
//!   server → client  {"t":"state", turns, first, total, draft, working, model, notice, menu, …}
//!                                                 `turns` are the last ones only: the
//!                                                 first of them is number `first` of
//!                                                 `total`
//!                    {"t":"turns","total":N,"changes":[{"i":N,"turn":{…}}]}
//!                                                 the turns that changed, or came
//!                                                 new
//!                    {"t":"range","from":N,"turns":[…],"total":N}
//!                                                 the turns asked for with `range`
//!                    {"t":"tool","id":…,"tool":{…}|null}     a call, whole, asked for with `tool`
//!                    {"t":"draft","parts":[…]}   the answer being written
//!                    {"t":"working","value":bool}
//!                    {"t":"notice","text":…|null}
//!                    {"t":"menu","menu":{…}|null}  a permission to give
//!                    {"t":"usage","usage":{…}}
//!                    {"t":"commands","commands":[{name,description,hint}]}
//!                    {"t":"auth","auth":{signed_in,account,methods,login,page,code,error}|null}
//!                    {"t":"title","title":…|null}
//!                    {"t":"ready","value":bool}  the agent accepts messages
//!                    {"t":"modes","modes":[{id,name,description}],"mode":id}
//!                    {"t":"options","options":[{id,name,category,current,choices}]}
//!                    {"t":"terminals","terminals":[{id,command,running,cancelable,output}]}
//!                                                 commands working in the background
//!                    {"t":"agent","id":…,"turns":[…],"draft":[…],"working":bool}
//!                                                 a helper agent, by the id of
//!                                                 the call that started it; it
//!                                                 has its last steps, and "omitted"
//!                                                 is how many come before them
//!                    {"t":"agent_range","id":…,"from":N,"parts":[…]}
//!                                                 steps of a helper the page asked for
//!   client → server  {"t":"range","from":N,"to":N}   turns the page does not have
//!                    {"t":"agent_range","id":…,"from":N,"to":N}   earlier steps of a helper
//!                    {"t":"tool","id":…}          a call whose long texts were cut
//!                    {"t":"send","text":…,"files":[path…]}
//!                    {"t":"choose","index":N}   pick an option (tick it, when several)
//!                    {"t":"other","index":N,"text":…}  an answer in words
//!                    {"t":"submit"}              the ticked options are final
//!                    {"t":"mode","id":…}         run the session in another mode
//!                    {"t":"option","id":…,"value":…}  the model, the effort…
//!                    {"t":"cancel_terminal","id":…}   stop a command in the background
//!                    {"t":"cancel_agent","id":…}      stop a helper agent
//!                    {"t":"login","method":…,"secret":…}
//!                    {"t":"logout"}
//!                    {"t":"login_page","login":N}
//!                    {"t":"login_code","login":N,"text":…}
//!                    {"t":"login_cancel","login":N}
//!                    {"t":"interrupt"}
//!
//! Anyone who can see the terminal can use the view, as with a terminal.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use axum::extract::ws::Message;
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use super::Session;
use super::model::{Turn, limited_parts};
use super::state::{Phase, State};
use crate::App;

/// Pictures up to this size travel inside the message. A larger file is
/// passed as a link to where it is stored, which the agent can read: the
/// message goes through the daemon's log, one frame per record.
const MAX_EMBEDDED: u64 = 5 << 20;

/// A browser that connects gets the last turns only: it asks for the others
/// when the person scrolls up to them.
const WINDOW: usize = 40;

/// The most turns one request for a range gets.
const MAX_RANGE: usize = 60;

/// Views are updated at most this often, however fast the agent writes.
const PACE: Duration = Duration::from_millis(80);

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
    /// An answer in words, where a question offers `Other`.
    Other {
        index: usize,
        text: String,
    },
    /// The options ticked in a question are final.
    Submit,
    Mode {
        id: String,
    },
    /// A choice for a setting of the session: the model, the effort.
    Option {
        id: String,
        value: String,
    },
    /// Stop a command that works in the background.
    CancelTerminal {
        id: String,
    },
    /// Stop a helper agent.
    CancelAgent {
        id: String,
    },
    /// Sign in with a way the agent announced.
    Login {
        method: String,
        /// What the person typed, for a method that takes a key.
        #[serde(default)]
        secret: Option<String>,
    },
    /// Sign out (`/logout`).
    Logout,
    /// The person opened the page of a sign-in, or copied its link.
    LoginPage {
        login: u64,
    },
    /// The code the page of a sign-in shows.
    LoginCode {
        login: u64,
        text: String,
    },
    /// The person gave up signing in.
    LoginCancel {
        login: u64,
    },
    /// Turns the page does not have: from the first to before the last.
    Range {
        from: usize,
        to: usize,
    },
    /// Steps of a helper that the page does not have: from the first to before the last.
    AgentRange {
        id: String,
        from: usize,
        to: usize,
    },
    /// A call whole, when its long texts were cut.
    Tool {
        id: String,
    },
    Interrupt,
    /// Commands of the terminal view that have no meaning here.
    #[serde(other)]
    Unsupported,
}

/// What the browser has been told, so only changes are sent.
#[derive(Default)]
struct Sent {
    generation: u64,
    /// The version of the state when the turns were last sent.
    turns_version: u64,
    draft: String,
    working: bool,
    ready: bool,
    notice: Option<String>,
    menu: String,
    usage: String,
    commands: String,
    auth: String,
    title: Option<String>,
    model: Option<String>,
    modes: String,
    options: String,
    terminals: String,
    /// The revision of each helper agent the browser has.
    helpers: HashMap<String, u64>,
}

pub async fn serve(
    app: Arc<App>,
    user: String,
    id: String,
    cwd: String,
    wanted: super::Wanted,
    mut ws: crate::mux::Channel,
) {
    let session = app.acp.open(&id, &cwd, wanted);
    // Subscribe first, so nothing between the snapshot and the first wake-up
    // is lost.
    let mut changed = session.subscribe();
    let mut access = app.pty.access_changes();
    // The HTTP authorization check predates this subscription. Sharing may
    // have been revoked while the channel was opening.
    if !matches!(app.pty.get_visible(&user, &id).await, Ok(Some(_))) {
        return;
    }
    let mut sent = Sent::default();
    if ws
        .send(Message::Text(snapshot(&session, &mut sent).into()))
        .await
        .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            message = ws.recv() => match message {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<Command>(&text) {
                    Ok(command) => {
                        if !matches!(app.pty.get_visible(&user, &id).await, Ok(Some(_))) { return; }
                        // A question about the conversation is answered, not run.
                        if let Some(reply) = answer(&session, &command) {
                            if ws.send(Message::Text(reply.into())).await.is_err() { return; }
                            continue;
                        }
                        // The page shows a message as work at once. If the turn is
                        // already over, say so, whatever it was told before.
                        let shown_as_work = matches!(&command, Command::Send { text, .. } if !text.starts_with('/'));
                        if let Err(e) = run(&app, &session, &id, command).await {
                            let text = json!({"t": "notice", "text": format!("{e:#}")}).to_string();
                            if ws.send(Message::Text(text.into())).await.is_err() { return; }
                        }
                        // When the agent is not working already, the turn was over
                        // before the browser could hear that it had started, and
                        // no change would ever tell it.
                        if shown_as_work && !session.read(|state| state.working()) {
                            sent.working = false;
                            let text = json!({"t": "working", "value": false}).to_string();
                            if ws.send(Message::Text(text.into())).await.is_err() { return; }
                        }
                    }
                    Err(e) => tracing::warn!("acp {id}: bad message: {e}"),
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            },
            woke = changed.changed() => {
                if woke.is_err() { return; }
                for text in changes(&session, &mut sent) {
                    if ws.send(Message::Text(text.into())).await.is_err() { return; }
                }
                // Several changes during the pause make one update.
                tokio::time::sleep(PACE).await;
            },
            change = access.recv() => {
                if matches!(change, Err(RecvError::Closed)) { return; }
                if !matches!(app.pty.get_visible(&user, &id).await, Ok(Some(_))) { return; }
            },
        }
    }
}

/// `fixed`: the configuration keeps the session in its mode.
fn modes_json(state: &State, fixed: bool) -> Value {
    json!({"available": state.modes, "current": state.mode, "fixed": fixed})
}

/// The settings drawn as lists in the page: the model and the effort. The
/// mode has its own list, and the others (fast, ultracode…) are left to the
/// agent's own commands.
fn options_json(state: &State) -> Value {
    let shown: Vec<_> = state
        .config
        .iter()
        .filter(|option| matches!(option.category.as_str(), "model" | "thought_level"))
        .collect();
    json!(shown)
}

fn usage_json(state: &State) -> Value {
    json!({
        "used": state.usage.used,
        "size": state.usage.size,
        "cost": state.usage.cost,
        "last": state.usage.last,
    })
}

/// Whether the agent is signed in, with the ways to sign in when it is not.
fn auth_json(state: &State) -> Value {
    let methods = state.login_methods();
    let account = state.auth.as_ref().map_or("", |auth| auth.account.as_str());
    if state.auth.is_none()
        && methods.is_empty()
        && state.page.is_none()
        && state.code.is_none()
        && state.login_error.is_none()
    {
        return Value::Null;
    }
    json!({
        "login": state.displayed_login(),
        "error": state.login_error,
        "page": state.page.as_ref().map(|page| json!({
            "url": page.url, "message": page.message, "answered": page.answered,
            "code_sent": page.code_sent, "user_code": page.user_code,
        })),
        "code": state.code.as_ref().map(|code| json!({"label": code.label, "message": code.message})),
        "signed_in": !state.signed_out(),
        "account": account,
        "methods": methods.iter()
            .map(|method| json!({
                "id": method.id, "name": method.name, "description": method.description,
                "secret": method.secret,
            }))
            .collect::<Vec<_>>(),
    })
}

/// The commands the agent offers (`/name`), as the page needs them.
fn commands_json(state: &State) -> Value {
    Value::Array(
        state
            .commands
            .iter()
            .filter_map(|command| {
                let name = command["name"].as_str()?;
                Some(json!({
                    "name": name,
                    "description": command["description"].as_str().unwrap_or(""),
                    "hint": command["input"]["hint"].as_str(),
                }))
            })
            .collect(),
    )
}

/// The reply to a question about the conversation: turns the page does not
/// have, or a call whole.
fn answer(session: &Session, command: &Command) -> Option<String> {
    match command {
        Command::Range { from, to } => {
            Some(session.read(|state| range_json(state, *from, *to).to_string()))
        }
        Command::AgentRange { id, from, to } => {
            Some(session.read(|state| agent_range_json(state, id, *from, *to).to_string()))
        }
        Command::Tool { id } => Some(session.read(|state| tool_json(state, id).to_string())),
        _ => None,
    }
}

/// The turns from `from` to before `to`, at most [`MAX_RANGE`] of them.
pub(super) fn range_json(state: &State, from: usize, to: usize) -> Value {
    let total = state.turns.len();
    let from = from.min(total);
    let to = to.clamp(from, total).min(from + MAX_RANGE);
    json!({
        "t": "range", "from": from, "total": total,
        "turns": state.turns[from..to].iter().map(Turn::limited).collect::<Vec<_>>(),
    })
}

/// The steps of a helper from `from`, as [`range_json`] does for the turns.
pub(super) fn agent_range_json(state: &State, id: &str, from: usize, to: usize) -> Value {
    let (from, parts) = state
        .helpers
        .get(id)
        .map_or((from, Vec::new()), |helper| helper.steps(from, to));
    json!({"t": "agent_range", "id": id, "from": from, "parts": parts})
}

pub(super) fn tool_json(state: &State, id: &str) -> Value {
    json!({"t": "tool", "id": id, "tool": state.find_tool(id)})
}

/// The position of the first turn a browser that connects gets.
pub(super) fn first_shown(state: &State) -> usize {
    state.turns.len().saturating_sub(WINDOW)
}

/// The answer being written, as the page gets it.
fn draft_json(state: &State) -> Value {
    json!(limited_parts(&state.draft))
}

/// The whole state, for a browser that connects.
fn snapshot(session: &Session, sent: &mut Sent) -> String {
    session.read(|state| {
        *sent = Sent {
            generation: session.generation(),
            turns_version: state.version,
            draft: draft_json(state).to_string(),
            working: state.working(),
            ready: state.phase == Phase::Ready,
            notice: state.notice.clone(),
            menu: serde_json::to_string(&state.menu()).unwrap_or_default(),
            usage: usage_json(state).to_string(),
            commands: commands_json(state).to_string(),
            auth: auth_json(state).to_string(),
            title: state.title.clone(),
            model: state.model.clone(),
            modes: modes_json(state, session.mode_is_fixed()).to_string(),
            options: options_json(state).to_string(),
            terminals: json!(state.background_terminals()).to_string(),
            helpers: state
                .helpers
                .iter()
                .map(|(id, helper)| (id.clone(), helper.rev))
                .collect(),
        };
        let first = first_shown(state);
        json!({
            "t": "state",
            "agent": "claude",
            "acp": true,
            "turns": state.turns[first..].iter().map(Turn::limited).collect::<Vec<_>>(),
            "first": first,
            "total": state.turns.len(),
            "draft": draft_json(state),
            "working": sent.working,
            "model": state.model,
            "notice": state.notice,
            "menu": state.menu(),
            "usage": usage_json(state),
            "commands": commands_json(state),
            "auth": auth_json(state),
            "title": state.title,
            "ready": sent.ready,
            "modes": modes_json(state, session.mode_is_fixed()),
            "options": options_json(state),
            "terminals": state.background_terminals(),
            "agents": state
                .helpers
                .iter()
                .map(|(id, helper)| (id.clone(), helper.view()))
                .collect::<serde_json::Map<_, _>>(),
        })
        .to_string()
    })
}

/// The messages that bring a browser up to date, and nothing else.
fn changes(session: &Session, sent: &mut Sent) -> Vec<String> {
    let generation = session.generation();
    if generation != sent.generation {
        // The state was rebuilt: tell the browser everything again.
        return vec![snapshot(session, sent)];
    }
    session.read(|state| {
        let mut messages = Vec::new();
        let changed = state.turns_changed_since(sent.turns_version);
        if !changed.is_empty() {
            sent.turns_version = state.version;
            // The browser empties its draft when it receives the turns.
            sent.draft = "[]".into();
            let changes: Vec<Value> = changed
                .iter()
                .map(|index| json!({"i": index, "turn": state.turns[*index].limited()}))
                .collect();
            messages.push(
                json!({"t": "turns", "total": state.turns.len(), "changes": changes}).to_string(),
            );
        }
        let draft = draft_json(state).to_string();
        if draft != sent.draft {
            messages.push(json!({"t": "draft", "parts": draft_json(state)}).to_string());
            sent.draft = draft;
        }
        if state.working() != sent.working {
            sent.working = state.working();
            messages.push(json!({"t": "working", "value": sent.working}).to_string());
        }
        if (state.phase == Phase::Ready) != sent.ready {
            sent.ready = state.phase == Phase::Ready;
            messages.push(json!({"t": "ready", "value": sent.ready}).to_string());
        }
        if state.notice != sent.notice {
            sent.notice = state.notice.clone();
            messages.push(json!({"t": "notice", "text": state.notice}).to_string());
        }
        let menu = serde_json::to_string(&state.menu()).unwrap_or_default();
        if menu != sent.menu {
            messages.push(json!({"t": "menu", "menu": state.menu()}).to_string());
            sent.menu = menu;
        }
        let usage = usage_json(state).to_string();
        if usage != sent.usage {
            messages.push(json!({"t": "usage", "usage": usage_json(state)}).to_string());
            sent.usage = usage;
        }
        let auth = auth_json(state).to_string();
        if auth != sent.auth {
            messages.push(json!({"t": "auth", "auth": auth_json(state)}).to_string());
            sent.auth = auth;
        }
        let commands = commands_json(state).to_string();
        if commands != sent.commands {
            messages.push(json!({"t": "commands", "commands": commands_json(state)}).to_string());
            sent.commands = commands;
        }
        let terminals = json!(state.background_terminals()).to_string();
        if terminals != sent.terminals {
            messages.push(
                json!({"t": "terminals", "terminals": state.background_terminals()}).to_string(),
            );
            sent.terminals = terminals;
        }
        let options = options_json(state).to_string();
        if options != sent.options {
            messages.push(json!({"t": "options", "options": options_json(state)}).to_string());
            sent.options = options;
        }
        let modes = modes_json(state, session.mode_is_fixed()).to_string();
        if modes != sent.modes {
            messages.push(
                json!({"t": "modes", "modes": modes_json(state, session.mode_is_fixed())})
                    .to_string(),
            );
            sent.modes = modes;
        }
        for (id, helper) in &state.helpers {
            if sent.helpers.get(id) != Some(&helper.rev) {
                sent.helpers.insert(id.clone(), helper.rev);
                let mut message = helper.view();
                message["t"] = json!("agent");
                message["id"] = json!(id);
                messages.push(message.to_string());
            }
        }
        if state.model != sent.model {
            sent.model = state.model.clone();
            messages.push(json!({"t": "model", "name": state.model}).to_string());
        }
        if state.title != sent.title {
            sent.title = state.title.clone();
            messages.push(json!({"t": "title", "title": state.title}).to_string());
        }
        messages
    })
}

async fn run(app: &Arc<App>, session: &Session, id: &str, command: Command) -> Result<()> {
    match command {
        Command::Send { text, files } => {
            let blocks = blocks(&app.data_dir, id, &text, &files)?;
            session.prompt(blocks).await
        }
        Command::Choose { index } => session.choose(index).await,
        Command::Other { index, text } => session.other(index, &text).await,
        Command::Submit => session.submit().await,
        Command::Mode { id } => session.set_mode(&id).await,
        Command::CancelTerminal { id } => session.cancel_terminal(&id).await,
        Command::CancelAgent { id } => session.cancel_helper(&id).await,
        Command::Option { id, value } => session.set_option(&id, &value).await,
        Command::Login { method, secret } => session.login(&method, secret.as_deref()).await,
        Command::Logout => session.logout().await,
        Command::LoginPage { login } => session.login_answer(login, State::login_page_opened).await,
        Command::LoginCode { login, text } => {
            session
                .login_answer(login, |state| state.login_code(&text))
                .await
        }
        Command::LoginCancel { login } => session.login_answer(login, State::login_cancel).await,
        Command::Interrupt => session.interrupt().await,
        // Answered before it gets here.
        Command::Range { .. }
        | Command::AgentRange { .. }
        | Command::Tool { .. }
        | Command::Unsupported => Ok(()),
    }
}

/// The content blocks of a message: its text, then each attached file, a
/// picture inside the message and anything else as a link.
fn blocks(data_dir: &Path, terminal: &str, text: &str, files: &[String]) -> Result<Vec<Value>> {
    let uploads = super::uploads::uploads_dir(data_dir, terminal);
    let mut blocks = Vec::new();
    if !text.trim().is_empty() {
        blocks.push(json!({"type": "text", "text": text}));
    }
    for file in files {
        let path = Path::new(file);
        if !path.starts_with(&uploads) || path.components().any(|c| c == Component::ParentDir) {
            bail!("{file} is not a file attached to this terminal");
        }
        let root = uploads.canonicalize()?;
        let resolved = crate::files::resolve(&root, file)?;
        let attached = crate::files::open_regular(&resolved)?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let picture = match path.extension().and_then(|e| e.to_str()) {
            Some("png") => Some("image/png"),
            Some("jpg" | "jpeg") => Some("image/jpeg"),
            Some("gif") => Some("image/gif"),
            Some("webp") => Some("image/webp"),
            _ => None,
        };
        match picture {
            Some(mime) if attached.metadata()?.len() <= MAX_EMBEDDED => {
                let mut bytes = Vec::new();
                attached.take(MAX_EMBEDDED + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_EMBEDDED {
                    bail!("The attached picture grew beyond 5 MiB; attach it again");
                }
                let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                blocks.push(json!({"type": "image", "mimeType": mime, "data": data}));
            }
            _ => blocks.push(json!({
                "type": "resource_link",
                "uri": reqwest::Url::from_file_path(&resolved).map_err(|_| anyhow::anyhow!("Invalid attachment path"))?.as_str(),
                "name": name,
            })),
        }
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_stay_in_the_session_and_must_be_regular_files() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("ce-attachment-{}", rand::random::<u64>()));
        let uploads = crate::acp::uploads::uploads_dir(&dir, "one");
        std::fs::create_dir_all(&uploads).unwrap();
        let outside = dir.join("secret.png");
        std::fs::write(&outside, b"secret").unwrap();
        let link = uploads.join("link.png");
        symlink(&outside, &link).unwrap();
        assert!(blocks(&dir, "one", "", &[link.to_string_lossy().into_owned()]).is_err());
        let fifo = uploads.join("pipe.png");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: name is a valid NUL-terminated path in this test's directory.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(blocks(&dir, "one", "", &[fifo.to_string_lossy().into_owned()]).is_err());
        let picture = uploads.join("image.png");
        std::fs::write(&picture, b"picture").unwrap();
        let content = blocks(
            &dir,
            "one",
            "hello",
            &[picture.to_string_lossy().into_owned()],
        )
        .unwrap();
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["data"], "cGljdHVyZQ==");
        let document = uploads.join("notes #1.txt");
        std::fs::write(&document, b"notes").unwrap();
        let content = blocks(&dir, "one", "", &[document.to_string_lossy().into_owned()]).unwrap();
        let uri = reqwest::Url::parse(content[0]["uri"].as_str().unwrap()).unwrap();
        assert_eq!(
            uri.to_file_path().unwrap(),
            document.canonicalize().unwrap()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn model_changes_are_sent_to_an_existing_view() {
        let session = Session {
            id: "test".into(),
            cwd: "/".into(),
            wanted: crate::acp::Wanted::default(),
            pty: crate::pty::PtyClient::for_test("/unused".into()),
            state: std::sync::Mutex::new(State::default()),
            generation: std::sync::atomic::AtomicU64::new(0),
            changed: tokio::sync::watch::channel(0).0,
            replay: tokio::sync::Notify::new(),
        };
        let mut sent = Sent::default();
        snapshot(&session, &mut sent);
        session.state.lock().unwrap().model = Some("New model".into());
        assert!(
            changes(&session, &mut sent)
                .iter()
                .any(|message| serde_json::from_str::<Value>(message).unwrap()
                    == json!({"t":"model", "name":"New model"}))
        );
        assert!(changes(&session, &mut sent).is_empty());
    }
}
