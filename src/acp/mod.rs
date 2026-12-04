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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;
use tokio::sync::watch;

use crate::chat::model::{Media, Part};
use crate::pty::PtyClient;
use crate::ptyd::{KIND_DATA, read_frame};
use state::{Phase, State};

pub mod state;
pub mod view;

/// The sessions of this process, and the pictures seen in them.
pub struct Acp {
    pty: PtyClient,
    media: Media,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

pub struct Session {
    id: String,
    cwd: String,
    pty: PtyClient,
    state: Mutex<State>,
    /// Counts the times the state was rebuilt from the whole log, so a view
    /// does not take the revisions of the new state for those it has seen.
    generation: AtomicU64,
    /// The state's version, sent after each change: views wake up and read it.
    changed: watch::Sender<u64>,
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
    pub fn open(self: &Arc<Self>, id: &str, cwd: &str) -> Arc<Session> {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(session) = sessions.get(id) {
            return session.clone();
        }
        let session = Arc::new(Session {
            id: id.into(),
            cwd: cwd.into(),
            pty: self.pty.clone(),
            state: Mutex::new(State::default()),
            generation: AtomicU64::new(0),
            changed: watch::channel(0).0,
        });
        sessions.insert(id.into(), session.clone());
        tokio::spawn(follow(self.clone(), session.clone()));
        session
    }

    /// Takes up the sessions the daemon already has, after a restart.
    pub async fn resume(self: &Arc<Self>) -> Result<()> {
        for terminal in self.pty.list_all().await? {
            if terminal.acp {
                self.open(&terminal.id, &terminal.cwd);
            }
        }
        Ok(())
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

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn contains_media(&self, media: &str) -> bool {
        let has = |part: &Part| match part {
            Part::Image { image } => image.id == media,
            Part::Tool(tool) => tool
                .output
                .as_ref()
                .is_some_and(|output| output.images.iter().any(|image| image.id == media)),
            _ => false,
        };
        self.read(|state| {
            state
                .turns
                .iter()
                .flat_map(|turn| &turn.parts)
                .chain(&state.draft)
                .any(has)
        })
    }

    async fn send(&self, messages: Vec<Value>) -> Result<()> {
        for message in &messages {
            self.pty.pipe_send(&self.id, message).await?;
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

    /// A message for a helper agent that works in the background. The agent
    /// that started it passes it on, with its own tool: nothing in the
    /// protocol writes to a helper.
    pub async fn message_helper(&self, agent: &str, name: &str, text: &str) -> Result<()> {
        if !self.state.lock().unwrap().has_working_helper(agent) {
            anyhow::bail!("That agent does not work in the background any more");
        }
        let name = name.replace('"', "'");
        self.prompt(vec![serde_json::json!({"type": "text", "text": format!(
            "Use SendMessage to pass this message to the sub-agent \"{name}\" (id {agent}), word for word: {text}"
        )})])
        .await
    }

    pub async fn set_mode(&self, mode: &str) -> Result<()> {
        let message = self.state.lock().unwrap().set_mode(mode);
        match message {
            Some(message) => self.send(vec![message]).await,
            None => anyhow::bail!("This session has no mode {mode:?}"),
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
                    return;
                }
                tracing::warn!("acp {}: {e:#}", session.id);
                wait = (wait * 2).min(Duration::from_secs(5));
                // The state may be ahead of the log (a message taken but not
                // sent). Read the whole log again, which is always right.
                offset = 0;
                let mut state = session.state.lock().unwrap();
                *state = State::default();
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
        drive(session).await?;
    }
    while let Some((kind, data)) = read_frame(&mut log.stream).await? {
        if kind != KIND_DATA {
            continue;
        }
        *offset += data.len() as u64;
        pending.extend_from_slice(&data);
        let mut ended = false;
        {
            let mut state = session.state.lock().unwrap();
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                match serde_json::from_slice::<Value>(&line) {
                    Ok(record) => {
                        state.apply(&record, acp.media());
                        ended |= state.phase == Phase::Ended;
                    }
                    Err(e) => tracing::warn!("acp {}: bad log record: {e}", session.id),
                }
            }
            let _ = session.changed.send(state.version);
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
    let due = session
        .state
        .lock()
        .unwrap()
        .take_due(&session.cwd, env!("CARGO_PKG_VERSION"));
    session.send(due).await
}
