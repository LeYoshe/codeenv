//! Experimental conversation view.
//!
//! New terminals point the coding agent at a local gateway (`gateway.rs`),
//! which relays its requests to the model unchanged and reads them on the
//! way. An adapter per agent (`anthropic.rs`) turns that traffic into the
//! common format of `model.rs`, which the browser draws as a chat. The
//! terminal stays the reference: the chat is rebuilt from traffic and from the
//! terminal screen (`menu.rs`), and can lag or misread when an agent changes.
//!
//! Conversations stay in memory, or are written to `data_dir/conversations`
//! when `chat.keep` is set.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

pub mod anthropic;
pub mod gateway;
pub mod menu;
pub mod model;
pub mod view;

use model::{Media, Part, Turn};

/// What a request to the model is part of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// The conversation the person has with the agent.
    Main,
    /// A helper agent started by the main one.
    Sub(String),
    /// Anything else the agent asks the model (titles, suggestions).
    Other,
}

/// Reads one streaming response.
pub trait StreamDecoder: Send {
    fn feed(&mut self, chunk: &[u8]);
    /// What the model has produced so far.
    fn parts(&self, media: &Media) -> Vec<Part>;
    fn model(&self) -> Option<&str>;
    fn usage(&self) -> Option<&Value>;
    fn error(&self) -> Option<&str>;
}

/// Opens the gateway's listener. When `listen` asks for any port, the one
/// used last time is tried first: a terminal keeps the gateway's address in its
/// environment, so a restart of codeenv must not move it.
pub async fn bind_gateway(
    listen: &str,
    port_file: &std::path::Path,
) -> anyhow::Result<tokio::net::TcpListener> {
    use anyhow::Context;
    let wanted: std::net::SocketAddr = listen
        .parse()
        .with_context(|| format!("chat.listen {listen:?}"))?;
    anyhow::ensure!(
        wanted.ip().is_loopback(),
        "chat.listen must be a loopback address (got {wanted}): the gateway has no authentication"
    );
    if wanted.port() != 0 {
        return Ok(tokio::net::TcpListener::bind(wanted).await?);
    }
    let last: Option<u16> = std::fs::read_to_string(port_file)
        .ok()
        .and_then(|text| text.trim().parse().ok());
    if let Some(port) = last {
        let mut previous = wanted;
        previous.set_port(port);
        if let Ok(listener) = tokio::net::TcpListener::bind(previous).await {
            return Ok(listener);
        }
        tracing::warn!(
            "chat gateway: port {port} is taken, using another one; agents already running keep the old address and must be restarted"
        );
    }
    let listener = tokio::net::TcpListener::bind(wanted).await?;
    let _ = std::fs::write(port_file, listener.local_addr()?.port().to_string());
    Ok(listener)
}

/// Draft updates are sent at most this often.
const DRAFT_INTERVAL: Duration = Duration::from_millis(60);

/// Conversations kept in memory at once.
const MAX_CONVERSATIONS: usize = 256;

pub struct Chat {
    pub media: Media,
    /// Base URL of the gateway as seen from a terminal.
    pub gateway_base: String,
    /// Where conversations are written, when they are kept.
    keep_dir: Option<PathBuf>,
    conversations: Mutex<HashMap<String, Arc<Conversation>>>,
}

impl Chat {
    pub fn new(gateway_base: String, keep_dir: Option<PathBuf>) -> Arc<Self> {
        if let Some(dir) = &keep_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        Arc::new(Self {
            media: Media::new(keep_dir.as_ref().map(|dir| dir.join("media"))),
            gateway_base,
            keep_dir,
            conversations: Mutex::new(HashMap::new()),
        })
    }

    /// Environment that makes an agent started in terminal `{id}` use the
    /// gateway. `{id}` is replaced by ptyd.
    pub fn terminal_env(&self) -> Vec<(String, String)> {
        vec![(
            "ANTHROPIC_BASE_URL".into(),
            format!("{}/{{id}}/anthropic", self.gateway_base),
        )]
    }

    /// The conversation of a terminal, created on first use.
    pub fn conversation(&self, terminal: &str) -> Option<Arc<Conversation>> {
        // Ids are twelve hex digits; anything else is not a terminal.
        if terminal.len() != 12 || !terminal.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let mut conversations = self.conversations.lock().unwrap();
        if let Some(existing) = conversations.get(terminal) {
            return Some(existing.clone());
        }
        if conversations.len() >= MAX_CONVERSATIONS {
            return None;
        }
        let file = self
            .keep_dir
            .as_ref()
            .map(|dir| dir.join(format!("{terminal}.json")));
        let conversation = Arc::new(Conversation::new(file));
        conversations.insert(terminal.to_string(), conversation.clone());
        Some(conversation)
    }

    pub fn cached_ids(&self) -> Vec<String> {
        self.conversations.lock().unwrap().keys().cloned().collect()
    }

    /// Release ended terminals once their requests and browser views finish.
    /// Candidates are captured before querying ptyd, so a newly created
    /// conversation cannot be removed based on an older terminal list.
    pub fn release_ended(&self, candidates: &[String], live: &[String]) {
        self.conversations
            .lock()
            .unwrap()
            .retain(|id, conversation| {
                !candidates.contains(id) || live.contains(id) || Arc::strong_count(conversation) > 1
            });
    }

    /// Drops a terminal's conversation from memory unless it is kept on disk.
    pub fn forget(&self, terminal: &str) {
        if self.keep_dir.is_none() {
            self.conversations.lock().unwrap().remove(terminal);
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Saved {
    turns: Vec<Turn>,
    model: Option<String>,
    /// Helper agents' conversations, by agent id.
    #[serde(default)]
    agents: BTreeMap<String, Vec<Turn>>,
}

pub struct Conversation {
    state: Mutex<State>,
    events: broadcast::Sender<Arc<str>>,
    /// A delayed draft update is already planned.
    flush_planned: AtomicBool,
    save_tx: Option<watch::Sender<Option<Saved>>>,
}

struct State {
    turns: Vec<Turn>,
    draft: Vec<Part>,
    model: Option<String>,
    /// Requests of the main conversation in flight.
    working: u32,
    last_draft: Instant,
    notice: Option<String>,
    /// Helper agents started by the main one.
    agents: BTreeMap<String, AgentState>,
}

struct AgentState {
    turns: Vec<Turn>,
    draft: Vec<Part>,
    working: u32,
    last_draft: Instant,
}

impl AgentState {
    fn new(turns: Vec<Turn>) -> Self {
        Self {
            turns,
            draft: Vec::new(),
            working: 0,
            last_draft: Instant::now() - DRAFT_INTERVAL,
        }
    }

    /// Whether the agent is still at work. Between two requests it is: it
    /// waits for the tools its last response called, which the gateway does not
    /// see.
    fn running(&self) -> bool {
        self.working > 0
            || self
                .draft
                .iter()
                .any(|part| matches!(part, Part::Tool(tool) if tool.output.is_none()))
    }

    /// The agent's conversation as the browser gets it.
    fn view(&self, id: &str) -> Value {
        json!({
            "t": "agent",
            "id": id,
            "turns": self.turns,
            "draft": self.draft,
            "working": self.running(),
        })
    }
}

impl Conversation {
    fn new(file: Option<PathBuf>) -> Self {
        let saved: Saved = file
            .as_ref()
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        // One writer per conversation. A watch channel coalesces pending saves
        // while preserving their order and keeps disk I/O off the async runtime.
        let save_tx = file.map(|file| {
            let (tx, mut rx) = watch::channel::<Option<Saved>>(None);
            tokio::spawn(async move {
                while rx.changed().await.is_ok() {
                    let saved = rx.borrow_and_update().clone();
                    let Some(saved) = saved else { continue };
                    let destination = file.clone();
                    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                        let temp = destination.with_extension("json.tmp");
                        std::fs::write(&temp, serde_json::to_vec(&saved)?)?;
                        std::fs::rename(&temp, &destination)?;
                        Ok(())
                    })
                    .await;
                    if !matches!(result, Ok(Ok(()))) {
                        tracing::warn!("saving conversation {}: {result:?}", file.display());
                    }
                }
            });
            tx
        });
        Self {
            state: Mutex::new(State {
                turns: saved.turns,
                draft: Vec::new(),
                model: saved.model,
                working: 0,
                last_draft: Instant::now() - DRAFT_INTERVAL,
                notice: None,
                agents: saved
                    .agents
                    .into_iter()
                    .map(|(id, turns)| (id, AgentState::new(turns)))
                    .collect(),
            }),
            events: broadcast::channel(256).0,
            flush_planned: AtomicBool::new(false),
            save_tx,
        }
    }

    /// The whole state, sent to a browser that connects or fell behind.
    pub fn snapshot(&self) -> String {
        let state = self.state.lock().unwrap();
        json!({
            "t": "state",
            "agent": "claude",
            "turns": state.turns,
            "draft": state.draft,
            "working": state.working > 0,
            "model": state.model,
            "notice": state.notice,
            "agents": state.agents.iter().map(|(id, agent)| (id.clone(), agent.view(id))).collect::<BTreeMap<_, _>>(),
        })
        .to_string()
    }

    /// Media URLs are scoped to the conversation, even though bytes are deduplicated.
    pub fn contains_media(&self, id: &str) -> bool {
        let state = self.state.lock().unwrap();
        let matches = |part: &Part| match part {
            Part::Image { image } => image.id == id,
            Part::Tool(tool) => tool
                .output
                .as_ref()
                .is_some_and(|output| output.images.iter().any(|image| image.id == id)),
            _ => false,
        };
        state
            .turns
            .iter()
            .flat_map(|turn| &turn.parts)
            .chain(&state.draft)
            .any(matches)
            || state.agents.values().any(|agent| {
                agent
                    .turns
                    .iter()
                    .flat_map(|turn| &turn.parts)
                    .chain(&agent.draft)
                    .any(matches)
            })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.events.subscribe()
    }

    /// Whether the agent is waiting for a response of the model.
    pub fn working(&self) -> bool {
        self.state.lock().unwrap().working > 0
    }

    pub fn publish(&self, event: Value) {
        let _ = self.events.send(event.to_string().into());
    }

    /// A request of the agent reached the model.
    pub fn begin(self: &Arc<Self>, kind: &Kind, turns: Option<Vec<Turn>>) {
        let mut state = self.state.lock().unwrap();
        match kind {
            Kind::Main => {
                state.working += 1;
                state.notice = None;
                // The request holds the whole conversation, including what
                // the last response said, so the draft is replaced rather
                // than appended.
                if let Some(turns) = turns {
                    state.turns = turns;
                    state.draft.clear();
                    self.publish(json!({"t": "turns", "turns": state.turns}));
                }
                self.publish(json!({"t": "working", "value": true}));
            }
            Kind::Sub(id) => {
                let agent = state
                    .agents
                    .entry(id.clone())
                    .or_insert_with(|| AgentState::new(Vec::new()));
                agent.working += 1;
                if let Some(turns) = turns {
                    agent.turns = turns;
                    agent.draft.clear();
                }
                self.publish(agent.view(id));
            }
            Kind::Other => {}
        }
    }

    /// New output from the model.
    pub fn progress(self: &Arc<Self>, kind: &Kind, decoder: &dyn StreamDecoder, media: &Media) {
        let mut state = self.state.lock().unwrap();
        match kind {
            Kind::Main => {
                state.draft = decoder.parts(media);
                if let Some(model) = decoder.model() {
                    state.model = Some(model.to_string());
                }
                if state.last_draft.elapsed() >= DRAFT_INTERVAL {
                    self.send_draft(&mut state);
                } else if !self.flush_planned.swap(true, Ordering::SeqCst) {
                    let conversation = self.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(DRAFT_INTERVAL).await;
                        conversation.flush_planned.store(false, Ordering::SeqCst);
                        let mut state = conversation.state.lock().unwrap();
                        conversation.send_draft(&mut state);
                    });
                }
            }
            Kind::Sub(id) => {
                if let Some(agent) = state.agents.get_mut(id) {
                    agent.draft = decoder.parts(media);
                    // The last update comes with `finish`.
                    if agent.last_draft.elapsed() >= DRAFT_INTERVAL {
                        agent.last_draft = Instant::now();
                        self.publish(json!({"t": "agent_draft", "id": id, "parts": agent.draft}));
                    }
                }
            }
            Kind::Other => {}
        }
    }

    fn send_draft(&self, state: &mut State) {
        state.last_draft = Instant::now();
        self.publish(json!({"t": "draft", "parts": state.draft}));
    }

    /// The response ended, normally or not.
    pub fn finish(self: &Arc<Self>, kind: &Kind, problem: Option<String>) {
        let mut state = self.state.lock().unwrap();
        match kind {
            Kind::Main => {
                state.working = state.working.saturating_sub(1);
                self.send_draft(&mut state);
                if let Some(problem) = problem {
                    state.notice = Some(problem.clone());
                    self.publish(json!({"t": "notice", "text": problem}));
                }
                self.publish(json!({"t": "working", "value": state.working > 0}));
            }
            Kind::Sub(id) => {
                if let Some(agent) = state.agents.get_mut(id) {
                    agent.working = agent.working.saturating_sub(1);
                    self.publish(agent.view(id));
                }
            }
            Kind::Other => return,
        }
        self.save(&state);
    }

    /// Writes the conversation when it is kept. The answer is part of the next
    /// request; without one (the agent has finished) the draft ends the
    /// conversation, so both are kept.
    fn save(&self, state: &State) {
        let Some(save_tx) = &self.save_tx else {
            return;
        };
        let with_draft = |turns: &[Turn], draft: &[Part]| {
            let mut turns = turns.to_vec();
            if !draft.is_empty() {
                turns.push(Turn {
                    role: model::Role::Assistant,
                    parts: draft.to_vec(),
                });
            }
            turns
        };
        let saved = Saved {
            turns: with_draft(&state.turns, &state.draft),
            model: state.model.clone(),
            agents: state
                .agents
                .iter()
                .map(|(id, agent)| (id.clone(), with_draft(&agent.turns, &agent.draft)))
                .collect(),
        };
        save_tx.send_replace(Some(saved));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::Role;

    struct Fixed(Vec<Part>);
    impl StreamDecoder for Fixed {
        fn feed(&mut self, _: &[u8]) {}
        fn parts(&self, _: &Media) -> Vec<Part> {
            self.0.clone()
        }
        fn model(&self) -> Option<&str> {
            Some("m1")
        }
        fn usage(&self) -> Option<&Value> {
            None
        }
        fn error(&self) -> Option<&str> {
            None
        }
    }

    fn say(text: &str) -> Vec<Part> {
        vec![Part::Text { text: text.into() }]
    }

    async fn exchange(chat: &Arc<Chat>, terminal: &str, ask: &str, answer: &str) {
        let conversation = chat.conversation(terminal).unwrap();
        let turns = vec![Turn {
            role: Role::User,
            parts: say(ask),
        }];
        conversation.begin(&Kind::Main, Some(turns));
        conversation.progress(&Kind::Main, &Fixed(say(answer)), &chat.media);
        conversation.finish(&Kind::Main, None);
    }

    #[tokio::test]
    async fn ended_conversations_release_capacity_without_interrupting_active_views() {
        let chat = Chat::new("http://x".into(), None);
        for id in 0..MAX_CONVERSATIONS {
            chat.conversation(&format!("{id:012x}")).unwrap();
        }
        assert!(chat.conversation("ffffffffffff").is_none());
        let viewing = chat.conversation("000000000001").unwrap();
        chat.release_ended(&chat.cached_ids(), &["000000000000".into()]);
        assert_eq!(chat.cached_ids().len(), 2);
        assert!(Arc::ptr_eq(
            &viewing,
            &chat.conversation("000000000001").unwrap()
        ));
        assert!(chat.conversation("ffffffffffff").is_some());
    }

    #[tokio::test]
    async fn rapid_saves_leave_the_latest_complete_conversation() {
        let dir = std::env::temp_dir().join(format!("ce-save-{:x}", rand::random::<u64>()));
        let chat = Chat::new("http://x".into(), Some(dir.clone()));
        let id = "0123456789ab";
        for i in 0..100 {
            exchange(&chat, id, &format!("question {i}"), &format!("answer {i}")).await;
            tokio::task::yield_now().await;
        }
        drop(chat);
        let file = dir.join(format!("{id}.json"));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(bytes) = std::fs::read(&file) {
                    let saved: Saved = serde_json::from_slice(&bytes).unwrap();
                    if serde_json::to_string(&saved).unwrap().contains("answer 99") {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn conversations_are_kept_on_disk_only_when_asked() {
        let dir = std::env::temp_dir().join(format!("ce-chat-{:x}", rand::random::<u32>()));
        let id = "0123456789ab";

        // Not kept: nothing is written, and ending the terminal forgets it.
        let chat = Chat::new("http://x".into(), None);
        exchange(&chat, id, "hi", "hello").await;
        assert!(chat.conversation(id).unwrap().snapshot().contains("hello"));
        chat.forget(id);
        assert!(!chat.conversation(id).unwrap().snapshot().contains("hello"));
        assert!(!dir.exists());

        // Kept: a new process (a new `Chat`) finds the conversation again,
        // including the answer no later request has repeated.
        let chat = Chat::new("http://x".into(), Some(dir.clone()));
        exchange(&chat, id, "hi", "hello").await;
        for _ in 0..100 {
            if dir.join(format!("{id}.json")).exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let restarted = Chat::new("http://x".into(), Some(dir.clone()));
        let snapshot: Value =
            serde_json::from_str(&restarted.conversation(id).unwrap().snapshot()).unwrap();
        assert_eq!(snapshot["turns"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot["turns"][1]["parts"][0]["text"], "hello");
        // Ending the terminal keeps its conversation.
        restarted.forget(id);
        assert!(
            restarted
                .conversation(id)
                .unwrap()
                .snapshot()
                .contains("hello")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_helper_agent_has_its_own_conversation() {
        let chat = Chat::new("http://x".into(), None);
        let conversation = chat.conversation("0123456789ab").unwrap();
        let mut events = conversation.subscribe();
        let helper = Kind::Sub("a43c".into());
        let prompt = vec![Turn {
            role: Role::User,
            parts: say("Count the files"),
        }];
        conversation.begin(&helper, Some(prompt));
        conversation.progress(&helper, &Fixed(say("There are 3")), &chat.media);
        conversation.finish(&helper, None);
        // The main conversation is untouched, and the helper's is kept apart.
        let snapshot: Value = serde_json::from_str(&conversation.snapshot()).unwrap();
        assert_eq!(snapshot["turns"], json!([]));
        assert_eq!(snapshot["working"], false);
        let agent = &snapshot["agents"]["a43c"];
        assert_eq!(agent["turns"][0]["parts"][0]["text"], "Count the files");
        assert_eq!(agent["draft"][0]["text"], "There are 3");
        assert_eq!(agent["working"], false);
        // Waiting for the tool it called is still working.
        let tool = Part::Tool(model::Tool {
            id: "t1".into(),
            kind: model::ToolKind::Shell,
            name: "Bash".into(),
            summary: "sleep".into(),
            input: json!({}),
            output: None,
        });
        conversation.begin(&helper, None);
        conversation.progress(&helper, &Fixed(vec![tool]), &chat.media);
        conversation.finish(&helper, None);
        let snapshot: Value = serde_json::from_str(&conversation.snapshot()).unwrap();
        assert_eq!(snapshot["agents"]["a43c"]["working"], true);
        // The browser was told while it happened.
        let first: Value = serde_json::from_str(&events.recv().await.unwrap()).unwrap();
        assert_eq!(
            (first["t"].as_str(), first["working"].as_bool()),
            (Some("agent"), Some(true))
        );
    }

    #[tokio::test]
    async fn the_gateway_keeps_its_port_across_restarts() {
        let dir = std::env::temp_dir().join(format!("ce-port-{:x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("port");
        let first = bind_gateway("127.0.0.1:0", &file).await.unwrap();
        let port = first.local_addr().unwrap().port();
        drop(first);
        let second = bind_gateway("127.0.0.1:0", &file).await.unwrap();
        assert_eq!(second.local_addr().unwrap().port(), port);
        // Taken by someone else: another port is used, and remembered.
        let third = bind_gateway("127.0.0.1:0", &file).await.unwrap();
        assert_ne!(third.local_addr().unwrap().port(), port);
        assert!(bind_gateway("0.0.0.0:0", &file).await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_terminal_ids_get_a_conversation() {
        let chat = Chat::new("http://x".into(), None);
        assert!(chat.conversation("../../etc/pw").is_none());
        assert!(chat.conversation("0123456789ab").is_some());
        assert!(chat.conversation("0123456789abc").is_none());
    }
}
