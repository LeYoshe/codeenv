//! Runs the real server and daemon with a stand-in ACP agent: a conversation
//! with a permission to give, which must survive a restart of the server; a
//! question, a helper agent, and an agent that stops.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[path = "support/mux_client.rs"]
mod mux_client;
use mux_client::{Frame, Mux};

/// The channel of the conversation on the page's WebSocket.
const CHAT: u16 = 1;

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    async fn start(dir: &Path, port: u16) -> Server {
        Self::start_with_lock(dir, port, false).await
    }

    async fn start_with_lock(dir: &Path, port: u16, locked: bool) -> Server {
        // Normally installed at startup, before the first HTTP client is built.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let agent = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/acp_agent.py");
        let config = dir.join("config.toml");
        std::fs::write(
            &config,
            format!(
                "listen = \"127.0.0.1:{port}\"\nroot = {root:?}\ndata_dir = {data:?}\nshell = \"/bin/sh\"\n\
                 [auth]\nmode = \"insecure\"\nuser = \"dev@example.com\"\n\
                 [[buttons]]\nname = \"Fake agent\"\nmode = \"acp\"\ncommand = \"python3 {agent}\"\n\
                 [[buttons]]\nname = \"Fixed agent\"\nmode = \"acp\"\nacp_mode = \"bypassPermissions\"\ncommand = \"python3 {agent}\"\n\
                 [[buttons]]\nname = \"Login agent\"\nmode = \"acp\"\ncommand = \"ACP_NEED_LOGIN=1 FAKE_KEY=1 python3 {agent}\"\n\
                 [[buttons]]\nname = \"Defaults agent\"\nmode = \"acp\"\nacp_model = \"deep\"\nacp_effort = \"HIGH\"\ncommand = \"python3 {agent}\"\n\
                 [[buttons]]\nname = \"No key agent\"\nmode = \"acp\"\ncommand = \"ACP_NEED_LOGIN=1 python3 {agent}\"\n\
                 [[buttons]]\nname = \"Adjustable agent\"\nmode = \"acp\"\nacp_mode = \"default\"\nacp_mode_locked = {locked}\ncommand = \"python3 {agent}\"\n",
                root = dir.join("root"),
                data = dir.join("data"),
                agent = agent.display(),
            ),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("root")).unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_codeenv"))
            .arg("-c")
            .arg(&config)
            .env("CODEENV_TEST_SERVICE_SECRET", "not-for-the-agent")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let server = Server { child, port };
        let deadline = Instant::now() + Duration::from_secs(20);
        while server.get("/api/me").await.is_err() {
            assert!(Instant::now() < deadline, "the server did not start");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        server
    }

    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    async fn get(&self, path: &str) -> reqwest::Result<Value> {
        reqwest::Client::new()
            .get(format!("http://{}{path}", self.host()))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Value) -> Value {
        let response = reqwest::Client::new()
            .request(method, format!("http://{}{path}", self.host()))
            .header("origin", format!("http://{}", self.host()))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{path}: {}",
            response.status()
        );
        response.json().await.unwrap_or(Value::Null)
    }

    async fn chat(&self, id: &str) -> Chat {
        let mut request = format!("ws://{}/api/ws", self.host())
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("origin", format!("http://{}", self.host()).parse().unwrap());
        let (socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let mut mux = Mux::new(socket);
        mux.open_ok(CHAT, "chat", json!({"id": id})).await;
        Chat {
            mux,
            turns: Vec::new(),
            draft: Vec::new(),
            draft_first: 0,
            menu: Value::Null,
            modes: Value::Null,
            ready: false,
            working: false,
            notice: Value::Null,
            agents: json!({}),
            options: json!([]),
            terminals: json!([]),
        }
    }
}

/// What a browser knows, kept the way the chat page keeps it.
struct Chat {
    mux: Mux,
    turns: Vec<Value>,
    draft: Vec<Value>,
    /// The step of the answer being written that `draft` starts with.
    draft_first: usize,
    menu: Value,
    modes: Value,
    ready: bool,
    working: bool,
    notice: Value,
    agents: Value,
    options: Value,
    terminals: Value,
}

impl Chat {
    fn apply(&mut self, message: &Value) {
        let array = |value: &Value| value.as_array().cloned().unwrap_or_default();
        match message["t"].as_str() {
            Some("state") => {
                self.turns = array(&message["turns"]);
                self.draft = array(&message["draft"]);
                self.draft_first = message["draft_first"].as_u64().unwrap_or(0) as usize;
                self.menu = message["menu"].clone();
                self.modes = message["modes"].clone();
                self.ready = message["ready"] == true;
                self.working = message["working"] == true;
                self.notice = message["notice"].clone();
                self.agents = message["agents"].clone();
                self.options = message["options"].clone();
                self.terminals = message["terminals"].clone();
            }
            Some("terminals") => self.terminals = message["terminals"].clone(),
            Some("options") => self.options = message["options"].clone(),
            Some("agent") => self.agents[message["id"].as_str().unwrap()] = message.clone(),
            // The turns that changed, or came: a conversation this short is all here.
            Some("turns") => {
                for change in array(&message["changes"]) {
                    let index = change["i"].as_u64().unwrap() as usize;
                    match self.turns.get_mut(index) {
                        Some(turn) => *turn = change["turn"].clone(),
                        None => self.turns.push(change["turn"].clone()),
                    }
                }
                self.draft.clear();
            }
            // The steps that changed or came, from `first`.
            Some("draft") => {
                let first = message["first"].as_u64().unwrap() as usize;
                if message["reset"] == true {
                    self.draft.clear();
                    self.draft_first = first;
                } else if first > self.draft_first {
                    self.draft
                        .drain(..(first - self.draft_first).min(self.draft.len()));
                    self.draft_first = first;
                }
                let len = message["len"].as_u64().unwrap() as usize;
                self.draft
                    .resize(len.saturating_sub(self.draft_first), Value::Null);
                for change in array(&message["changes"]) {
                    let index = change["i"].as_u64().unwrap() as usize;
                    self.draft[index - self.draft_first] = change["part"].clone();
                }
            }
            Some("menu") => self.menu = message["menu"].clone(),
            Some("modes") => self.modes = message["modes"].clone(),
            Some("ready") => self.ready = message["value"] == true,
            Some("working") => self.working = message["value"] == true,
            Some("notice") => self.notice = message["text"].clone(),
            _ => {}
        }
    }

    /// Reads until what the browser knows satisfies `done`.
    async fn until(&mut self, what: &str, done: impl Fn(&Chat) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = self
                .mux
                .next_for(CHAT, left)
                .await
                .unwrap_or_else(|| panic!("the socket closed while waiting for {what}"));
            match frame {
                Frame::Message(_, message) => self.apply(&message),
                Frame::Closed(_, reason) => {
                    panic!("the channel closed ({reason}) while waiting for {what}")
                }
                _ => {}
            }
        }
    }

    async fn say(&mut self, message: Value) {
        self.mux.send(CHAT, message).await;
    }

    fn texts(&self) -> String {
        self.turns
            .iter()
            .flat_map(|turn| turn["parts"].as_array().cloned().unwrap_or_default())
            .filter_map(|part| part["text"].as_str().map(String::from))
            .collect::<Vec<_>>()
            .join("|")
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn temporary(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ce-{name}-{:x}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The daemon outlives the server by design; stop the one of this test.
fn stop_daemon(dir: &Path) {
    let _ = Command::new("pkill")
        .arg("-f")
        .arg(format!(
            "ptyd --socket {}",
            dir.join("data/ptyd.sock").display()
        ))
        .status();
}

#[tokio::test]
async fn a_conversation_with_a_permission_survives_a_restart_of_the_server() {
    let dir = temporary("acp");
    let port = free_port();
    let server = Server::start(&dir, port).await;

    let created = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button": "global-0", "title": "Agent"}),
        )
        .await;
    assert_eq!(created["acp"], true, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    let listed = server.get("/api/terminals").await.unwrap();
    assert_eq!(listed[0]["acp"], true);

    // The opening exchange happens by itself.
    let mut chat = server.chat(&id).await;
    chat.until("a ready agent", |chat| chat.ready).await;

    // A message, then the agent asks permission and waits for the answer.
    chat.say(json!({"t": "send", "text": "hello", "files": []}))
        .await;
    chat.until("a permission menu", |chat| !chat.menu.is_null())
        .await;
    assert_eq!(chat.menu["title"], "Allow Bash?");
    assert_eq!(chat.menu["body"], "echo hi");
    assert_eq!(chat.menu["options"][0]["label"], "Yes");
    assert!(chat.working);
    assert_eq!(chat.turns.len(), 1, "the person's message is a turn");
    chat.say(json!({"t": "choose", "index": 0})).await;
    // One batch of changes tells the end of the work before the end of the menu.
    chat.until("the answer", |chat| {
        chat.turns.len() == 2 && !chat.working && chat.menu.is_null()
    })
    .await;
    assert!(
        chat.texts().contains("You said: hello. |Permission: allow"),
        "{}",
        chat.texts()
    );
    let tool = &chat.turns[1]["parts"][1];
    assert_eq!(tool["kind"], "shell");
    assert_eq!(tool["output"]["text"], "hi");
    drop(chat);

    // The server restarts. The agent kept running in the daemon, and the
    // conversation is read again from its log.
    let agent_pid = server.get("/api/terminals").await.unwrap()[0]["pid"].clone();
    assert!(agent_pid.as_u64().unwrap() > 0);
    drop(server);
    let server = Server::start(&dir, port).await;
    assert_eq!(
        server.get("/api/terminals").await.unwrap()[0]["pid"],
        agent_pid
    );
    let mut chat = server.chat(&id).await;
    chat.until("the conversation", |chat| {
        chat.turns.len() == 2 && chat.ready
    })
    .await;
    assert!(chat.texts().contains("Permission: allow"));
    chat.say(json!({"t": "send", "text": "again", "files": []}))
        .await;
    chat.until("a second permission menu", |chat| !chat.menu.is_null())
        .await;
    chat.say(json!({"t": "choose", "index": 1})).await;
    chat.until("the second answer", |chat| {
        chat.turns.len() == 4 && !chat.working
    })
    .await;
    assert!(
        chat.texts().contains("Permission: reject"),
        "{}",
        chat.texts()
    );
    assert_eq!(chat.turns[3]["parts"][1]["output"]["error"], true);

    // The session can run in another mode, which the agent names. In this
    // one it no longer asks.
    chat.until("the modes", |chat| {
        chat.modes["available"]
            .as_array()
            .is_some_and(|modes| modes.len() == 2)
    })
    .await;
    assert_eq!(chat.modes["current"], "default");
    chat.say(json!({"t": "mode", "id": "bypassPermissions"}))
        .await;
    chat.until("the new mode", |chat| {
        chat.modes["current"] == "bypassPermissions"
    })
    .await;
    chat.say(json!({"t": "send", "text": "no questions", "files": []}))
        .await;
    chat.until("an answer without a menu", |chat| {
        chat.turns.len() == 6 && !chat.working
    })
    .await;
    assert!(
        chat.texts().contains("Permission: bypass"),
        "{}",
        chat.texts()
    );

    // Ending the session ends the agent. Like a terminal's, its view closes.
    server
        .call(
            reqwest::Method::DELETE,
            &format!("/api/terminals/{id}"),
            Value::Null,
        )
        .await;
    let deadline = Instant::now() + Duration::from_secs(15);
    while !server
        .get("/api/terminals")
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty()
    {
        assert!(Instant::now() < deadline, "the session did not end");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let closed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match chat.mux.next_for(CHAT, Duration::from_secs(10)).await {
                None | Some(Frame::Closed(..)) => return,
                Some(_) => {}
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "the view stayed open");

    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn questions_helpers_and_a_session_that_ended() {
    let dir = temporary("acp2");
    let port = free_port();
    let server = Server::start(&dir, port).await;
    let id = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button": "global-0", "title": "Agent"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut chat = server.chat(&id).await;
    chat.until("a ready agent", |chat| chat.ready).await;

    // A helper agent: its calls are kept apart from the conversation, and its
    // report is the result of the call that started it. The page gets its
    // steps while it shows it.
    chat.say(json!({"t": "watch", "agents": ["task1"]})).await;
    chat.say(json!({"t": "send", "text": "run helper", "files": []}))
        .await;
    chat.until("the helper's work", |chat| {
        chat.turns.len() == 2
            && !chat.working
            && chat.agents["task1"]["working"] == false
            && chat.agents["task1"]["turns"]
                .as_array()
                .is_some_and(|t| t.len() == 2)
    })
    .await;
    let parts = chat.turns[1]["parts"].as_array().unwrap();
    let tools: Vec<_> = parts.iter().filter(|part| part["type"] == "tool").collect();
    assert_eq!(tools.len(), 1, "only the helper's call: {parts:?}");
    assert_eq!(tools[0]["kind"], "agent");
    assert_eq!(tools[0]["output"]["text"], "a.md is fine");
    let helper = &chat.agents["task1"];
    assert_eq!(helper["turns"][0]["parts"][0]["text"], "Read a.md");
    assert_eq!(
        helper["turns"][1]["parts"][0]["output"]["text"],
        "contents of a"
    );

    // A helper in the background is listed, and cannot be written to.
    chat.say(json!({"t": "send", "text": "background helper", "files": []}))
        .await;
    // The agent reports the helper before it lists it in the background.
    chat.until("the helper in the background", |chat| {
        chat.agents["abc123"]["background"] == true && !chat.working
    })
    .await;
    assert_eq!(chat.agents["abc123"]["working"], true);
    assert_eq!(chat.agents["abc123"]["title"], "Watch");
    assert!(chat.agents["abc123"].get("turns").is_none());

    // Questions: one at a time, then the whole form goes back.
    chat.say(json!({"t": "send", "text": "ask me", "files": []}))
        .await;
    chat.until("the first question", |chat| !chat.menu.is_null())
        .await;
    assert_eq!(chat.menu["question"], "Which color?");
    assert_eq!(chat.menu["options"][2]["label"], "Other");
    chat.say(json!({"t": "choose", "index": 1})).await;
    chat.until("the second question", |chat| chat.menu["multiple"] == true)
        .await;
    assert_eq!(chat.menu["options"][2]["label"], "Submit");
    chat.say(json!({"t": "choose", "index": 0})).await;
    chat.until("a ticked box", |chat| {
        chat.menu["options"][0]["checked"] == true
    })
    .await;
    chat.say(json!({"t": "submit"})).await;
    chat.until("the answers", |chat| {
        chat.menu.is_null() && !chat.working && chat.texts().contains("Answers:")
    })
    .await;
    assert!(
        chat.texts().contains(
            r#"Answers: {"action": "accept", "content": {"question_0": "Blue", "question_1": ["A"]}}"#
        ),
        "{}",
        chat.texts()
    );

    // The helper and the answers are read again after the server restarts.
    drop(chat);
    drop(server);
    let server = Server::start(&dir, port).await;
    let mut chat = server.chat(&id).await;
    chat.say(json!({"t": "watch", "agents": ["task1"]})).await;
    chat.until("the conversation again", |chat| {
        chat.ready
            && chat.agents["task1"]["turns"]
                .as_array()
                .is_some_and(|t| t.len() == 2)
    })
    .await;
    assert!(chat.texts().contains("Answers:"));

    // The agent stops. The session stays, with its conversation, until it is
    // closed.
    chat.say(json!({"t": "send", "text": "crash now", "files": []}))
        .await;
    chat.until("the notice", |chat| {
        chat.notice
            .as_str()
            .is_some_and(|n| n.contains("the agent crashed"))
    })
    .await;
    assert!(!chat.ready);
    let listed = server.get("/api/terminals").await.unwrap();
    assert_eq!(listed[0]["command"], "ended", "{listed}");
    drop(chat);
    drop(server);
    let server = Server::start(&dir, port).await;
    let mut chat = server.chat(&id).await;
    chat.until("the ended conversation", |chat| {
        chat.notice
            .as_str()
            .is_some_and(|n| n.contains("the agent crashed"))
            && chat.texts().contains("Answers:")
    })
    .await;
    assert!(!chat.ready);
    server
        .call(
            reqwest::Method::DELETE,
            &format!("/api/terminals/{id}"),
            Value::Null,
        )
        .await;
    assert!(
        server
            .get("/api/terminals")
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );

    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_unlocked_mode_survives_restart_until_the_command_locks_it() {
    let dir = temporary("adjustable-mode");
    let port = free_port();
    let server = Server::start(&dir, port).await;
    let id = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button":"global-5","title":"Adjustable"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut chat = server.chat(&id).await;
    chat.until("initial mode", |chat| chat.modes["current"] == "default")
        .await;
    assert_eq!(chat.modes["fixed"], false);
    chat.say(json!({"t":"mode","id":"bypassPermissions"})).await;
    chat.until("chosen mode", |chat| {
        chat.modes["current"] == "bypassPermissions"
    })
    .await;
    drop(chat);
    drop(server);
    let server = Server::start(&dir, port).await;
    let mut chat = server.chat(&id).await;
    chat.until("restored choice", |chat| {
        chat.modes["current"] == "bypassPermissions"
    })
    .await;
    assert_eq!(chat.modes["fixed"], false);
    drop(chat);
    drop(server);
    let server = Server::start_with_lock(&dir, port, true).await;
    let mut chat = server.chat(&id).await;
    chat.until("relocked mode", |chat| {
        chat.modes["fixed"] == true && chat.modes["current"] == "default"
    })
    .await;
    drop(chat);
    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_mode_set_by_the_configuration_is_applied_and_cannot_be_changed() {
    let dir = temporary("acp3");
    let port = free_port();
    let server = Server::start(&dir, port).await;
    let id = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button": "global-1", "title": "Fixed"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut chat = server.chat(&id).await;
    chat.until("the mode of the configuration", |chat| {
        chat.modes["current"] == "bypassPermissions"
    })
    .await;
    assert_eq!(chat.modes["fixed"], true);
    // The agent runs in that mode: it does not ask.
    chat.say(json!({"t": "send", "text": "no menu", "files": []}))
        .await;
    chat.until("an answer without a menu", |chat| {
        chat.texts().contains("Permission: bypass")
    })
    .await;
    assert!(chat.menu.is_null());
    // Changing it is refused.
    chat.say(json!({"t": "mode", "id": "default"})).await;
    chat.until("a refusal", |chat| {
        chat.notice
            .as_str()
            .is_some_and(|notice| notice.contains("set by the configuration"))
    })
    .await;
    assert_eq!(chat.modes["current"], "bypassPermissions");

    // The generic settings endpoint must enforce the same restriction.
    chat.notice = Value::Null;
    chat.say(json!({"t": "option", "id": "mode", "value": "default"}))
        .await;
    chat.until("a refusal through settings", |chat| {
        chat.notice
            .as_str()
            .is_some_and(|notice| notice.contains("set by the configuration"))
    })
    .await;
    assert_eq!(chat.modes["current"], "bypassPermissions");

    // The server restarts: the session is still held to its mode.
    drop(chat);
    drop(server);
    let server = Server::start(&dir, port).await;
    let mut chat = server.chat(&id).await;
    chat.until("the conversation again", |chat| chat.ready)
        .await;
    assert_eq!(chat.modes["fixed"], true);
    assert_eq!(chat.modes["current"], "bypassPermissions");

    // Another command of the same agent, without the setting, stays free.
    let free = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button": "global-0", "title": "Free"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut other = server.chat(&free).await;
    other
        .until("a free session", |chat| {
            chat.modes["fixed"] == false && chat.modes["current"].is_string()
        })
        .await;
    assert_eq!(other.modes["current"], "default");

    drop(chat);
    drop(other);
    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_agent_that_wants_a_login_gets_it_from_its_environment() {
    let dir = temporary("acp4");
    let port = free_port();
    let server = Server::start(&dir, port).await;
    let create = |button: &'static str| {
        let server = &server;
        async move {
            server
                .call(
                    reqwest::Method::POST,
                    "/api/terminals",
                    json!({"button": button, "title": "Login"}),
                )
                .await["id"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };
    // The agent has its key: the login is made, and the session opens.
    let id = create("global-2").await;
    let mut chat = server.chat(&id).await;
    chat.until("a session after the login", |chat| chat.ready)
        .await;
    chat.say(json!({"t": "send", "text": "run helper", "files": []}))
        .await;
    chat.until("an answer", |chat| {
        chat.texts().contains("The helper said it is fine.")
    })
    .await;
    // After a restart of the server the log is read again, without a second login.
    drop(chat);
    drop(server);
    let server = Server::start(&dir, port).await;
    let mut chat = server.chat(&id).await;
    chat.until("the conversation again", |chat| {
        chat.ready && chat.texts().contains("The helper said it is fine.")
    })
    .await;
    // The agent has no key: the session says what to set.
    let id = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button": "global-4", "title": "No key"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut other = server.chat(&id).await;
    other
        .until("the notice", |chat| {
            chat.notice
                .as_str()
                .is_some_and(|notice| notice.contains("FAKE_KEY"))
        })
        .await;
    assert!(!other.ready);
    drop(chat);
    drop(other);
    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_model_and_the_effort_can_be_chosen_when_the_agent_offers_them() {
    let dir = temporary("acp5");
    let port = free_port();
    let server = Server::start(&dir, port).await;
    let id = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button": "global-0", "title": "Settings"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut chat = server.chat(&id).await;
    chat.until("the settings", |chat| {
        chat.options
            .as_array()
            .is_some_and(|options| options.len() == 2)
    })
    .await;
    let current = |chat: &Chat, id: &str| {
        chat.options
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["id"] == id)
            .map(|option| option["current"].clone())
    };
    assert_eq!(current(&chat, "model"), Some(json!("fast")));
    assert_eq!(current(&chat, "effort"), Some(json!("medium")));
    assert_eq!(chat.options[0]["category"], "model");
    assert_eq!(chat.options[0]["choices"][1]["value"], "deep");

    chat.say(json!({"t": "option", "id": "model", "value": "deep"}))
        .await;
    chat.until("the new model", |chat| {
        current(chat, "model") == Some(json!("deep"))
    })
    .await;
    assert_eq!(
        current(&chat, "effort"),
        Some(json!("medium")),
        "the others stay"
    );

    // A value the agent never offered is refused, and so is one it refuses,
    // with the reason it gives.
    chat.say(json!({"t": "option", "id": "model", "value": "nonsense"}))
        .await;
    chat.until("a refusal", |chat| {
        chat.notice
            .as_str()
            .is_some_and(|notice| notice.contains("nonsense"))
    })
    .await;
    chat.say(json!({"t": "option", "id": "model", "value": "broken"}))
        .await;
    chat.until("the reason", |chat| {
        chat.notice
            .as_str()
            .is_some_and(|notice| notice == "Internal error: The model is not available")
    })
    .await;
    assert_eq!(current(&chat, "model"), Some(json!("deep")));

    // After a restart of the server, the settings are read again.
    drop(chat);
    drop(server);
    let server = Server::start(&dir, port).await;
    let mut chat = server.chat(&id).await;
    chat.until("the settings again", |chat| {
        current(chat, "model") == Some(json!("deep"))
    })
    .await;
    drop(chat);
    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_model_and_the_effort_of_a_command_are_applied_at_the_start() {
    let dir = temporary("acp6");
    let port = free_port();
    let server = Server::start(&dir, port).await;
    let id = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button": "global-3", "title": "Defaults"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut chat = server.chat(&id).await;
    let current = |chat: &Chat, id: &str| {
        chat.options
            .as_array()
            .and_then(|options| options.iter().find(|option| option["id"] == id))
            .map(|option| option["current"].clone())
    };
    // Nobody chose anything: the command did.
    chat.until("the defaults of the command", |chat| {
        current(chat, "model") == Some(json!("deep"))
            && current(chat, "effort") == Some(json!("high"))
    })
    .await;
    // And the person may choose another afterwards.
    chat.say(json!({"t": "option", "id": "model", "value": "fast"}))
        .await;
    chat.until("the choice of the person", |chat| {
        current(chat, "model") == Some(json!("fast"))
    })
    .await;
    // A restart does not put the default back.
    drop(chat);
    drop(server);
    let server = Server::start(&dir, port).await;
    let mut chat = server.chat(&id).await;
    chat.until("the same choice", |chat| {
        current(chat, "model") == Some(json!("fast"))
    })
    .await;
    assert_eq!(current(&chat, "effort"), Some(json!("high")));
    drop(chat);
    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn work_the_agent_goes_on_with_alone_is_shown_as_working_and_then_settles() {
    let dir = temporary("acp7");
    let port = free_port();
    let server = Server::start(&dir, port).await;
    let id = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button": "global-0", "title": "Alone"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut chat = server.chat(&id).await;
    chat.until("a ready agent", |chat| chat.ready).await;
    chat.say(json!({"t": "send", "text": "background answer", "files": []}))
        .await;
    // The turn of the message ends...
    chat.until("the end of the turn", |chat| {
        chat.texts().contains("Started.") && !chat.working
    })
    .await;
    // ...then the agent goes on with nothing to answer: it is working.
    chat.until("work alone", |chat| chat.working && !chat.draft.is_empty())
        .await;
    // Its own marker ends it: what it wrote is a turn, and it rests.
    chat.until("the end of the work alone", |chat| {
        !chat.working && chat.texts().contains("Late news.")
    })
    .await;
    assert!(chat.draft.is_empty());
    drop(chat);
    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_command_in_the_background_can_be_stopped() {
    let dir = temporary("acp8");
    let port = free_port();
    let server = Server::start(&dir, port).await;
    let id = server
        .call(
            reqwest::Method::POST,
            "/api/terminals",
            json!({"button": "global-0", "title": "Command"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut chat = server.chat(&id).await;
    chat.until("a ready agent", |chat| chat.ready).await;
    chat.say(json!({"t": "send", "text": "background command", "files": []}))
        .await;
    // The turn is over, and the command is listed as running.
    chat.until("the command in the background", |chat| {
        !chat.working
            && chat.texts().contains("Started.")
            && chat.terminals[0]["running"] == true
            && chat.terminals[0]["cancelable"] == true
    })
    .await;
    assert_eq!(chat.terminals[0]["command"], "sleep 60");
    chat.say(json!({"t": "cancel_terminal", "id": "term1"}))
        .await;
    // The agent no longer lists it: it is not running, and stays known as ended.
    chat.until("the command stopped", |chat| {
        chat.terminals
            .as_array()
            .is_some_and(|list| list.len() == 1 && list[0]["listed"] == false)
    })
    .await;
    assert_eq!(chat.terminals[0]["running"], false);
    drop(chat);
    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a request for a new session answers, status and body.
async fn create(server: &Server, body: Value) -> (reqwest::StatusCode, Value) {
    let response = reqwest::Client::new()
        .post(format!("http://{}/api/terminals", server.host()))
        .header("origin", format!("http://{}", server.host()))
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn an_earlier_conversation_is_listed_taken_up_and_copied_when_it_is_held() {
    let dir = temporary("acp-past");
    let port = free_port();
    let server = Server::start(&dir, port).await;

    // The agent keeps two conversations here (and one of another folder, which
    // is not listed), the latest first.
    let listed = server
        .get("/api/acp/sessions?command=global-0&cwd=")
        .await
        .unwrap();
    assert_eq!(listed["error"], Value::Null, "{listed}");
    let ids: Vec<&str> = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["past-1", "past-2"]);
    assert_eq!(listed["sessions"][0]["title"], "Earlier work");
    assert_eq!(listed["sessions"][0]["held"], false);

    // Taken up: the history comes back, and the session is ready.
    let (status, created) = create(
        &server,
        json!({"button": "global-0", "title": "Taken up", "resume": {"session": "past-1"}}),
    )
    .await;
    assert!(status.is_success(), "{created}");
    assert!(created.get("acp_mcp").is_none());
    assert!(created.get("acp_providers").is_none());
    let id = created["id"].as_str().unwrap().to_string();
    let mut chat = server.chat(&id).await;
    chat.until("the history and a ready agent", |chat| {
        chat.ready && chat.texts().contains("Earlier answer")
    })
    .await;
    assert!(chat.texts().contains("Earlier question|Earlier answer"));
    assert_eq!(chat.turns.len(), 2, "{}", chat.texts());
    // It goes on: a message is sent to the same conversation.
    chat.say(json!({"t": "send", "text": "and then?", "files": []}))
        .await;
    chat.until("a permission menu", |chat| !chat.menu.is_null())
        .await;
    chat.say(json!({"t": "choose", "index": 0})).await;
    chat.until("an answer", |chat| {
        chat.texts().contains("You said: and then?")
    })
    .await;
    drop(chat);

    // Held by that session now: listed as such, and not to be taken up twice.
    let listed = server
        .get("/api/acp/sessions?command=global-0&cwd=")
        .await
        .unwrap();
    assert_eq!(listed["sessions"][0]["held"], true);
    assert_eq!(listed["sessions"][0]["held_by"], "Taken up");
    assert_eq!(listed["sessions"][1]["held"], false);
    let (status, refused) = create(
        &server,
        json!({"button": "global-0", "title": "Again", "resume": {"session": "past-1"}}),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT, "{refused}");

    // Copied instead: the history is there, in a conversation of its own.
    let (status, created) = create(
        &server,
        json!({"button": "global-0", "title": "Copy",
               "resume": {"session": "past-1", "fork": true}}),
    )
    .await;
    assert!(status.is_success(), "{created}");
    let mut chat = server.chat(created["id"].as_str().unwrap()).await;
    chat.until("the copied history", |chat| {
        chat.ready && chat.texts().contains("Earlier answer")
    })
    .await;
    assert_eq!(chat.turns.len(), 2, "{}", chat.texts());
    drop(chat);

    // A conversation the agent does not have: the session says so.
    let (status, created) = create(
        &server,
        json!({"button": "global-0", "title": "Gone", "resume": {"session": "missing-1"}}),
    )
    .await;
    assert!(status.is_success(), "{created}");
    let mut chat = server.chat(created["id"].as_str().unwrap()).await;
    chat.until("a notice", |chat| !chat.notice.is_null()).await;
    assert!(
        chat.notice
            .as_str()
            .unwrap()
            .contains("could not be resumed"),
        "{}",
        chat.notice
    );
    drop(chat);

    // Only a session with an agent takes up a conversation, and only one the
    // agent named.
    let (status, _) = create(
        &server,
        json!({"title": "Shell", "resume": {"session": "past-1"}}),
    )
    .await;
    assert!(status.is_client_error());
    let (status, _) = create(
        &server,
        json!({"button": "global-0", "resume": {"session": "not an id!"}}),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);
    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_resumes_only_create_one_session() {
    let dir = temporary("acp-resume-race");
    let server = Server::start(&dir, free_port()).await;
    let body = json!({"button":"global-0", "resume":{"session":"past-1"}});
    let (a, b) = tokio::join!(create(&server, body.clone()), create(&server, body));
    let mut statuses = [a.0.as_u16(), b.0.as_u16()];
    statuses.sort();
    drop(server);
    stop_daemon(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(statuses, [200, 409]);
}
