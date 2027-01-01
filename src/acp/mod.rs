//! Conversations with agents that speak the Agent Client Protocol.
//!
//! The agent runs as a pipe session of the daemon (`ptyd_pipe`), which keeps
//! the log of every message. `state` turns that log into the conversation. A
//! session here only follows the log and sends what the conversation owes the
//! agent, so it can be rebuilt at any time: after a restart of codeenv it
//! attaches from the start of the log and replays it.
//!
//! The session has no terminal. The agent uses its own tools; this client
//! offers it nothing (no file access, no terminals).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;
use tokio::sync::watch;

use crate::pty::PtyClient;
use crate::ptyd::{KIND_DATA, read_frame};
use model::Media;
use state::{Opening, Phase, State};

pub mod menu;
pub mod model;
pub mod past;
pub mod state;
pub mod tools;
pub mod uploads;
pub mod view;

/// The sessions of this process, and the pictures seen in them.
pub struct Acp {
    pty: PtyClient,
    media: Media,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

/// Initial session settings. Empty values leave the choice to the agent.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    pub mode: String,
    /// The session stays in `mode`; otherwise it only starts in it.
    pub mode_locked: bool,
    pub model: String,
    pub effort: String,
    /// A new conversation, or one the agent already has.
    pub open: Opening,
    /// The MCP servers of the configuration, in the form of the protocol.
    pub mcp: Vec<serde_json::Value>,
    /// The provider settings of the configuration (`providers/set` params).
    pub providers: Vec<serde_json::Value>,
}

impl Wanted {
    /// The daemon records the command name and initial mode, not the button ID.
    /// On restart, unlock only if every matching command permits it.
    pub fn of(terminal: &crate::ptyd::TerminalInfo, buttons: &[crate::config::Button]) -> Self {
        let mut matching = buttons
            .iter()
            .filter(|button| button.name == terminal.button && button.acp_mode == terminal.acp_mode)
            .peekable();
        let mode_locked =
            matching.peek().is_none() || matching.any(|button| button.acp_mode_locked);
        Self {
            mode: terminal.acp_mode.clone(),
            mode_locked,
            model: terminal.acp_model.clone(),
            effort: terminal.acp_effort.clone(),
            open: Opening::parse(&terminal.acp_open),
            mcp: serde_json::from_str(&terminal.acp_mcp).unwrap_or_default(),
            providers: serde_json::from_str(&terminal.acp_providers).unwrap_or_default(),
        }
    }
}

pub struct Session {
    id: String,
    cwd: String,
    wanted: Wanted,
    pty: PtyClient,
    state: Mutex<State>,
    /// Counts the times the state was rebuilt from the whole log, so a view
    /// does not take the revisions of the new state for those it has seen.
    generation: AtomicU64,
    /// The state's version, sent after each change: views wake up and read it.
    changed: watch::Sender<u64>,
    /// A failed send may have changed state without reaching the log.
    replay: tokio::sync::Notify,
    /// Whether the state has caught up with the log. Until then it is a part
    /// of the conversation, which views do not show.
    loaded: AtomicBool,
}

impl Acp {
    pub fn new(pty: PtyClient) -> Arc<Self> {
        Arc::new(Self {
            pty,
            media: Media::new(None),
            sessions: Mutex::new(HashMap::new()),
        })
    }

    pub fn media(&self) -> &Media {
        &self.media
    }

    /// The session of terminal `id`, following its log from now on.
    pub fn open(self: &Arc<Self>, id: &str, cwd: &str, wanted: Wanted) -> Arc<Session> {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(session) = sessions.get(id) {
            return session.clone();
        }
        let session = Arc::new(Session {
            id: id.into(),
            cwd: cwd.into(),
            wanted,
            pty: self.pty.clone(),
            state: Mutex::new(State::default()),
            generation: AtomicU64::new(0),
            changed: watch::channel(0).0,
            replay: tokio::sync::Notify::new(),
            loaded: AtomicBool::new(false),
        });
        sessions.insert(id.into(), session.clone());
        tokio::spawn(follow(self.clone(), session.clone()));
        session
    }

    /// Takes up the sessions the daemon already has, after a restart.
    pub async fn resume(self: &Arc<Self>, buttons: &[crate::config::Button]) -> Result<()> {
        for terminal in self.pty.list_all().await? {
            if terminal.acp {
                self.open(&terminal.id, &terminal.cwd, Wanted::of(&terminal, buttons));
            }
        }
        Ok(())
    }

    /// The conversations of the agent that a session here holds, with the
    /// terminal of each. A session that ended holds nothing.
    pub fn held_conversations(&self) -> HashMap<String, String> {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(terminal, session)| {
                let state = session.state.lock().unwrap();
                if matches!(state.phase, Phase::Ended | Phase::Failed) {
                    return None;
                }
                // A conversation being taken up is held before the agent answers.
                let held = state
                    .session_id
                    .clone()
                    .or_else(|| match &session.wanted.open {
                        Opening::Resume(id) => Some(id.clone()),
                        _ => None,
                    })?;
                Some((held, terminal.clone()))
            })
            .collect()
    }

    /// Drops the sessions of ended terminals once no view uses them.
    /// Candidates are captured before asking the daemon, so a session created
    /// meanwhile cannot be removed on an older list.
    pub fn candidates(&self) -> Vec<String> {
        self.sessions.lock().unwrap().keys().cloned().collect()
    }

    pub fn release_ended(&self, candidates: &[String], live: &[String]) {
        self.sessions.lock().unwrap().retain(|id, session| {
            !candidates.contains(id) || live.contains(id) || Arc::strong_count(session) > 2
        });
    }
}

impl Session {
    /// The conversation, read under the lock.
    pub fn read<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        read(&self.state.lock().unwrap())
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Whether the state has caught up with the log since it was last rebuilt.
    pub fn loaded(&self) -> bool {
        self.loaded.load(Ordering::SeqCst)
    }

    /// The state has caught up with the log: the views can show it.
    fn caught_up(&self, version: u64) {
        if !self.loaded.swap(true, Ordering::SeqCst) {
            let _ = self.changed.send(version);
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn contains_media(&self, media: &str) -> bool {
        self.read(|state| state.contains_media(media))
    }

    async fn send(&self, messages: Vec<Value>) -> Result<()> {
        for message in &messages {
            if let Err(error) = self.pty.pipe_send(&self.id, message).await {
                self.replay.notify_one();
                return Err(error);
            }
        }
        Ok(())
    }

    /// A message of the person, as content blocks.
    pub async fn prompt(&self, blocks: Vec<Value>) -> Result<()> {
        let message = self.state.lock().unwrap().prompt(blocks);
        match message {
            Some(message) => self.send(vec![message]).await,
            None => anyhow::bail!("The agent is not ready yet"),
        }
    }

    pub async fn choose(&self, index: usize) -> Result<()> {
        let messages = self.state.lock().unwrap().choose(index);
        match messages {
            Some(messages) => self.answered(messages).await,
            None => anyhow::bail!("There is nothing to choose"),
        }
    }

    /// An answer the person wrote where a question offers `Other`.
    pub async fn other(&self, index: usize, text: &str) -> Result<()> {
        let messages = self.state.lock().unwrap().other(index, text);
        match messages {
            Some(messages) => self.answered(messages).await,
            None => anyhow::bail!("There is no question to answer in words"),
        }
    }

    pub async fn submit(&self) -> Result<()> {
        let messages = self.state.lock().unwrap().submit();
        match messages {
            Some(messages) => self.answered(messages).await,
            None => anyhow::bail!("There is nothing to submit"),
        }
    }

    /// What a choice changed: the views see it at once, the agent hears of it
    /// when the whole answer is ready.
    async fn answered(&self, messages: Vec<Value>) -> Result<()> {
        let version = self.state.lock().unwrap().version;
        let _ = self.changed.send(version);
        self.send(messages).await
    }

    /// The person chose a value for a setting of the session (model, effort).
    pub async fn set_option(&self, id: &str, value: &str) -> Result<()> {
        let message = {
            let mut state = self.state.lock().unwrap();
            if self.mode_is_fixed()
                && state
                    .config
                    .iter()
                    .any(|option| option.id == id && option.category == "mode")
            {
                anyhow::bail!("The mode of this session is set by the configuration");
            }
            state.set_config(id, value)
        };
        match message {
            Some(message) => self.send(vec![message]).await,
            None => anyhow::bail!("This session has no setting {id:?} with the value {value:?}"),
        }
    }

    /// The person stops a terminal that works in the background.
    pub async fn cancel_terminal(&self, id: &str) -> Result<()> {
        let message = self.state.lock().unwrap().cancel_terminal(id);
        match message {
            Some(message) => self.send(vec![message]).await,
            None => anyhow::bail!("That command cannot be stopped"),
        }
    }

    /// The person stops a helper that the agent lets them stop.
    pub async fn cancel_helper(&self, id: &str) -> Result<()> {
        let message = self.state.lock().unwrap().cancel_helper(id);
        match message {
            Some(message) => self.send(vec![message]).await,
            None => anyhow::bail!("That agent cannot be stopped"),
        }
    }

    /// Whether the person may not change the mode of the session.
    pub fn mode_is_fixed(&self) -> bool {
        self.wanted.mode_locked && !self.wanted.mode.is_empty()
    }

    pub async fn set_mode(&self, mode: &str) -> Result<()> {
        if self.mode_is_fixed() {
            anyhow::bail!("The mode of this session is set by the configuration");
        }
        let message = self.state.lock().unwrap().set_mode(mode);
        match message {
            Some(message) => self.send(vec![message]).await,
            None => anyhow::bail!("This session has no mode {mode:?}"),
        }
    }

    pub async fn login(&self, method: &str, secret: Option<&str>) -> Result<()> {
        let message = self.state.lock().unwrap().login(method, secret);
        match message {
            Some(message) => self.send(vec![message]).await,
            None => anyhow::bail!("This agent has no way to sign in called {method:?}"),
        }
    }

    /// A delayed click in another tab must not answer a replacement login.
    pub async fn login_answer(
        &self,
        login: u64,
        answer: impl FnOnce(&mut State) -> Vec<Value>,
    ) -> Result<()> {
        let messages = {
            let mut state = self.state.lock().unwrap();
            if state.displayed_login() != Some(login) {
                anyhow::bail!("This sign-in request has expired");
            }
            answer(&mut state)
        };
        self.send(messages).await
    }

    pub async fn logout(&self) -> Result<()> {
        let message = self.state.lock().unwrap().logout();
        match message {
            Some(message) => self.send(vec![message]).await,
            None => anyhow::bail!("This agent has no way to sign out"),
        }
    }

    pub async fn interrupt(&self) -> Result<()> {
        let messages = self.state.lock().unwrap().interrupt();
        self.send(messages).await
    }
}

/// Follows the log of the session until its program ends.
async fn follow(acp: Arc<Acp>, session: Arc<Session>) {
    let mut offset = 0;
    let mut wait = Duration::from_millis(200);
    loop {
        match read_log(&acp, &session, &mut offset).await {
            Ok(Flow::Ended) => return,
            // The daemon replaced itself, or a slow read was cut: attach again
            // from where we are.
            Ok(Flow::Cut) => wait = Duration::from_millis(200),
            Err(e) => {
                if format!("{e:#}").contains("no such terminal") {
                    // It ended while nobody was reading.
                    let mut state = session.state.lock().unwrap();
                    state.apply(&serde_json::json!({"d": "exit"}), acp.media());
                    let _ = session.changed.send(state.version);
                    session.caught_up(state.version);
                    return;
                }
                tracing::warn!("acp {}: {e:#}", session.id);
                wait = (wait * 2).min(Duration::from_secs(5));
                // The state may be ahead of the log (a message taken but not
                // sent). Read the whole log again, which is always right.
                offset = 0;
                let mut state = session.state.lock().unwrap();
                *state = State::default();
                session.loaded.store(false, Ordering::SeqCst);
                session.generation.fetch_add(1, Ordering::SeqCst);
                let _ = session.changed.send(0);
            }
        }
        tokio::time::sleep(wait).await;
    }
}

enum Flow {
    Ended,
    Cut,
}

async fn read_log(acp: &Acp, session: &Session, offset: &mut u64) -> Result<Flow> {
    let mut log = session.pty.pipe_attach(&session.id, *offset).await?;
    let mut pending: Vec<u8> = Vec::new();
    // The conversation owes the agent nothing while the log is still being
    // replayed: what it owed is in the log.
    if *offset >= log.len {
        let version = session.state.lock().unwrap().version;
        session.caught_up(version);
        drive(session).await?;
    }
    loop {
        let frame = tokio::select! {
            frame = read_frame(&mut log.stream) => frame?,
            _ = session.replay.notified() => anyhow::bail!("rebuilding after a failed send"),
        };
        let Some((kind, data)) = frame else { break };

        if kind != KIND_DATA {
            continue;
        }
        pending.extend_from_slice(&data);
        let mut ended = false;
        let version = {
            let mut state = session.state.lock().unwrap();
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                // Reattach at the last complete record if the stream closes
                // during a record split across several frames.
                *offset += line.len() as u64;
                match serde_json::from_slice::<Value>(&line) {
                    Ok(record) => {
                        state.apply(&record, acp.media());
                        ended |= state.phase == Phase::Ended;
                    }
                    Err(e) => tracing::warn!("acp {}: bad log record: {e}", session.id),
                }
            }
            let _ = session.changed.send(state.version);
            state.version
        };
        // The end of the program is the end of its log.
        if ended || *offset >= log.len {
            session.caught_up(version);
        }
        if ended {
            return Ok(Flow::Ended);
        }
        if *offset >= log.len {
            drive(session).await?;
        }
    }
    Ok(Flow::Cut)
}

/// Sends what the conversation owes the agent.
async fn drive(session: &Session) -> Result<()> {
    let due = {
        let mut state = session.state.lock().unwrap();
        state.servers.clone_from(&session.wanted.mcp);
        state.providers.clone_from(&session.wanted.providers);
        let configured_mode = if session.mode_is_fixed() || state.requested_mode.is_none() {
            session.wanted.mode.as_str()
        } else {
            ""
        };
        let mut due = state.take_due(
            &session.cwd,
            env!("CARGO_PKG_VERSION"),
            configured_mode,
            &session.wanted.open,
        );
        due.extend(state.take_defaults(&session.wanted.model, &session.wanted.effort));
        due
    };
    session.send(due).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptyd::{KIND_JSON, Response, write_frame, write_json};

    #[test]
    fn a_session_keeps_the_mode_lock_of_its_command_as_configured_now() {
        let terminal: crate::ptyd::TerminalInfo = serde_json::from_value(serde_json::json!({
            "id": "t1", "title": "", "created": 0, "cwd": "/", "cols": 80, "command": "agent", "clients": 0, "activity": 0,
            "acp": true, "acp_mode": "bypassPermissions", "button": "claude",
        }))
        .unwrap();
        let button = |extra: &str| -> crate::config::Button {
            toml::from_str(&format!(
                "name = \"claude\"\ncommand = \"agent\"\nmode = \"acp\"\nacp_mode = \"bypassPermissions\"\n{extra}"
            ))
            .unwrap()
        };
        assert!(Wanted::of(&terminal, &[button("")]).mode_locked);
        assert!(!Wanted::of(&terminal, &[button("acp_mode_locked = false")]).mode_locked);
        // The daemon cannot distinguish two commands with the same name and initial mode.
        let unlocked = button("acp_mode_locked = false");
        assert!(Wanted::of(&terminal, &[unlocked.clone(), button("")]).mode_locked);
        assert!(Wanted::of(&terminal, &[button(""), unlocked]).mode_locked);
        // Gone from the configuration: it stays locked.
        assert!(Wanted::of(&terminal, &[]).mode_locked);
    }

    #[tokio::test]
    async fn a_failed_send_rebuilds_the_conversation_without_a_phantom_prompt() {
        let path = std::env::temp_dir().join(format!("ce-replay-{}.sock", rand::random::<u64>()));
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let records = [
                serde_json::json!({"d":"out","m":{"id":1,"method":"initialize"}}),
                serde_json::json!({"d":"in","m":{"id":1,"result":{"protocolVersion":2}}}),
                serde_json::json!({"d":"out","m":{"id":2,"method":"session/new"}}),
                serde_json::json!({"d":"in","m":{"id":2,"result":{"sessionId":"s1"}}}),
            ];
            let log = records
                .iter()
                .map(|record| format!("{record}\n"))
                .collect::<String>();
            let mut attached = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (_, bytes) = read_frame(&mut stream).await.unwrap().unwrap();
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                if request["op"] == "pipe_attach" {
                    assert_eq!(request["from"], 0);
                    write_json(
                        &mut stream,
                        &Response {
                            ok: true,
                            len: Some(log.len() as u64),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                    write_frame(&mut stream, KIND_DATA, log.as_bytes())
                        .await
                        .unwrap();
                    attached.push(stream);
                } else {
                    assert_eq!(request["op"], "pipe_send");
                    write_json(
                        &mut stream,
                        &Response {
                            ok: false,
                            error: Some("send refused".into()),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                }
            }
        });
        let pty = PtyClient::for_test(path.clone());
        let acp = Acp::new(pty.clone());
        let session = Arc::new(Session {
            id: "test".into(),
            cwd: "/".into(),
            wanted: Wanted::default(),
            pty,
            state: Mutex::new(State::default()),
            generation: AtomicU64::new(0),
            changed: watch::channel(0).0,
            replay: tokio::sync::Notify::new(),
            loaded: AtomicBool::new(false),
        });
        let following = tokio::spawn(follow(acp, session.clone()));
        tokio::time::timeout(Duration::from_secs(3), async {
            while session.read(|state| state.phase) != Phase::Ready {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                session
                    .prompt(vec![serde_json::json!({"type":"text","text":"hello"})])
                    .await
                    .is_err()
            );
            while session.generation() == 0 || session.read(|state| state.phase) != Phase::Ready {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            session.read(|state| {
                assert!(!state.working());
                assert!(state.turns.is_empty());
            });
        })
        .await
        .unwrap();
        following.abort();
        server.abort();
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn a_cut_in_a_record_replays_it_from_its_start() {
        let path = std::env::temp_dir().join(format!("ce-log-{}.sock", rand::random::<u64>()));
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let pty = PtyClient::for_test(path.clone());
        let acp = Acp::new(pty.clone());
        let session = Session {
            id: "test".into(),
            cwd: "/".into(),
            wanted: Wanted::default(),
            pty,
            state: Mutex::new(State::default()),
            generation: AtomicU64::new(0),
            changed: watch::channel(0).0,
            replay: tokio::sync::Notify::new(),
            loaded: AtomicBool::new(false),
        };
        let server = tokio::spawn(async move {
            let record = b"{\"d\":\"exit\",\"code\":0}\n";
            for cut in [true, false] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (kind, request) = read_frame(&mut stream).await.unwrap().unwrap();
                assert_eq!(kind, KIND_JSON);
                assert_eq!(
                    serde_json::from_slice::<Value>(&request).unwrap()["from"],
                    0
                );
                write_json(
                    &mut stream,
                    &Response {
                        ok: true,
                        len: Some(record.len() as u64),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                write_frame(
                    &mut stream,
                    KIND_DATA,
                    if cut { &record[..10] } else { record },
                )
                .await
                .unwrap();
            }
        });
        let mut offset = 0;
        assert!(matches!(
            read_log(&acp, &session, &mut offset).await.unwrap(),
            Flow::Cut
        ));
        assert_eq!(offset, 0);
        assert!(matches!(
            read_log(&acp, &session, &mut offset).await.unwrap(),
            Flow::Ended
        ));
        assert_eq!(session.read(|s| s.phase), Phase::Ended);
        server.await.unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
