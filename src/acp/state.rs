//! What an ACP session shows, built by reading in order the messages sent to
//! and received from the agent.
//!
//! The state is a function of the log kept by the daemon (`ptyd_pipe`): the
//! same records give the same state, live or replayed after the web server
//! restarted. Nothing here talks to the agent. `take_due` lists the messages
//! the session owes it (the opening exchange, refusals), and the other methods
//! build the messages for what the person does.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Value, json};

use crate::chat::anthropic::tool_part;
use crate::chat::menu::{Menu, MenuOption};
use crate::chat::model::{Event, EventKind, Media, Output, Part, Role, Turn};

/// Where the opening exchange (`initialize`, then `session/new`) stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    NeedInitialize,
    Initializing,
    NeedSession,
    Opening,
    Ready,
    /// The agent refused to start. The notice says why.
    Failed,
    /// The agent's process ended.
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    Initialize,
    NewSession,
    Prompt,
    /// A request whose answer only matters if it is an error.
    Other,
}

/// A way the agent can run a session: how often it asks before acting.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mode {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Choice {
    id: String,
    name: String,
}

/// The agent asks for permission before a tool call.
#[derive(Debug, Clone, PartialEq)]
pub struct Permission {
    request: Value,
    title: String,
    body: String,
    options: Vec<Choice>,
    /// A reply has been built; the log will show it.
    answered: bool,
}

impl Permission {
    /// The question as the browser draws any menu.
    pub fn menu(&self) -> Menu {
        Menu {
            needs_enter: false,
            multiple: false,
            title: self.title.clone(),
            body: self.body.clone(),
            question: String::new(),
            options: self
                .options
                .iter()
                .map(|option| MenuOption {
                    label: option.name.clone(),
                    detail: String::new(),
                    checked: None,
                    number: None,
                    selected: false,
                })
                .collect(),
        }
    }
}

/// How full the context is and what the session has cost, when the agent says.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub used: Option<u64>,
    pub size: Option<u64>,
    pub cost: Option<Value>,
    /// The windows of the plan's rate limit, as the agent reports them.
    pub limits: Option<Value>,
    /// Tokens of the last finished request: input, output, cached.
    pub last: Option<Value>,
}

pub struct State {
    pub phase: Phase,
    pub session_id: Option<String>,
    pub turns: Vec<Turn>,
    /// The answer being written: parts not yet in a turn.
    pub draft: Vec<Part>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub usage: Usage,
    pub notice: Option<String>,
    pub permission: Option<Permission>,
    pub commands: Vec<Value>,
    pub modes: Vec<Mode>,
    pub mode: Option<String>,
    /// Bumped by every record, so a view knows something changed.
    pub version: u64,
    /// Bumped when `turns` changes, so a view sends them only then.
    pub turns_rev: u64,
    next_id: u64,
    sent: HashMap<u64, Sent>,
    /// Requests of the agent we do not serve; each gets an error reply.
    refuse: Vec<Value>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            phase: Phase::NeedInitialize,
            session_id: None,
            turns: Vec::new(),
            draft: Vec::new(),
            title: None,
            model: None,
            usage: Usage::default(),
            notice: None,
            permission: None,
            commands: Vec::new(),
            modes: Vec::new(),
            mode: None,
            version: 0,
            turns_rev: 0,
            next_id: 1,
            sent: HashMap::new(),
            refuse: Vec::new(),
        }
    }
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

impl State {
    pub fn working(&self) -> bool {
        self.sent.values().any(|sent| *sent == Sent::Prompt)
    }

    pub fn menu(&self) -> Option<Menu> {
        self.permission
            .as_ref()
            .filter(|permission| !permission.answered)
            .map(Permission::menu)
    }

    /// Reads one record of the log.
    pub fn apply(&mut self, record: &Value, media: &Media) {
        self.version += 1;
        let message = &record["m"];
        match record["d"].as_str() {
            Some("in") => self.received(message, media),
            Some("out") => self.sent_message(message, media),
            Some("exit") => self.exited(record),
            _ => {}
        }
    }

    fn received(&mut self, message: &Value, media: &Media) {
        let method = message.get("method").and_then(Value::as_str);
        match (method, message.get("id")) {
            (None, Some(id)) => self.answered(id, message),
            (Some(method), Some(id)) => self.requested(id, method, message),
            (Some("session/update"), None) => self.updated(&message["params"]["update"], media),
            _ => {}
        }
    }

    /// The agent's answer to one of our requests.
    fn answered(&mut self, id: &Value, message: &Value) {
        let Some(kind) = id.as_u64().and_then(|id| self.sent.remove(&id)) else {
            return;
        };
        let failure = message.get("error").map(|error| {
            let text = str_of(error, "message");
            if text.is_empty() {
                "The agent returned an error"
            } else {
                text
            }
            .to_string()
        });
        let result = &message["result"];
        match kind {
            Sent::Initialize => match failure {
                None => self.phase = Phase::NeedSession,
                Some(text) => self.fail(text),
            },
            Sent::NewSession => match failure {
                None => {
                    self.session_id = Some(str_of(result, "sessionId").to_string());
                    self.model = current_model(result);
                    self.modes = result["modes"]["availableModes"]
                        .as_array()
                        .map(|modes| {
                            modes
                                .iter()
                                .map(|mode| Mode {
                                    id: str_of(mode, "id").into(),
                                    name: str_of(mode, "name").into(),
                                    description: str_of(mode, "description").into(),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    self.mode = result["modes"]["currentModeId"]
                        .as_str()
                        .map(String::from)
                        .or_else(|| config_value(&result["configOptions"], "mode"));
                    self.phase = Phase::Ready;
                }
                Some(text) => self.fail(text),
            },
            Sent::Other => {
                if let Some(text) = failure {
                    self.notice = Some(text);
                }
            }
            Sent::Prompt => {
                self.flush_draft();
                if let Some(text) = failure {
                    self.notice = Some(text);
                } else {
                    self.notice = None;
                    if result["stopReason"] == "cancelled" {
                        self.push_turn(Turn {
                            role: Role::Assistant,
                            parts: vec![Part::Event(Event {
                                kind: EventKind::Interrupted,
                                title: "Interrupted".into(),
                                detail: String::new(),
                            })],
                        });
                    }
                    self.usage.last = result.get("usage").cloned();
                }
            }
        }
    }

    fn fail(&mut self, text: String) {
        self.phase = Phase::Failed;
        self.notice = Some(text);
    }

    /// A request from the agent. Permission is the one we serve.
    fn requested(&mut self, id: &Value, method: &str, message: &Value) {
        if method != "session/request_permission" {
            self.refuse.push(id.clone());
            return;
        }
        let params = &message["params"];
        let call = &params["toolCall"];
        let input = &call["rawInput"];
        let mut body = ["command", "file_path", "path", "url", "pattern", "query"]
            .iter()
            .find_map(|key| input.get(*key).and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        if body.is_empty() {
            body = str_of(call, "title").to_string();
        }
        // The Claude adapter names the tool in `name`; others may use `_meta`.
        let tool = call["name"]
            .as_str()
            .or_else(|| call["_meta"]["claudeCode"]["toolName"].as_str());
        let title = match tool {
            Some(tool) => format!("Allow {tool}?"),
            None => "Your permission is needed".to_string(),
        };
        self.permission = Some(Permission {
            request: id.clone(),
            title,
            body,
            options: params["options"]
                .as_array()
                .map(|options| {
                    options
                        .iter()
                        .map(|option| Choice {
                            id: str_of(option, "optionId").to_string(),
                            name: str_of(option, "name").to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            answered: false,
        });
    }

    /// A message we sent, as the log shows it.
    fn sent_message(&mut self, message: &Value, media: &Media) {
        let id = message.get("id");
        match (message.get("method").and_then(Value::as_str), id) {
            (Some(method), Some(id)) => {
                let Some(number) = id.as_u64() else { return };
                self.next_id = self.next_id.max(number + 1);
                match method {
                    "initialize" => {
                        self.sent.insert(number, Sent::Initialize);
                        self.phase = Phase::Initializing;
                    }
                    "session/new" => {
                        self.sent.insert(number, Sent::NewSession);
                        self.phase = Phase::Opening;
                    }
                    "session/set_mode" => {
                        self.sent.insert(number, Sent::Other);
                    }
                    "session/prompt" => {
                        self.sent.insert(number, Sent::Prompt);
                        self.flush_draft();
                        let parts = message["params"]["prompt"]
                            .as_array()
                            .map(|blocks| {
                                blocks
                                    .iter()
                                    .filter_map(|block| prompt_part(block, media))
                                    .collect()
                            })
                            .unwrap_or_default();
                        self.push_turn(Turn {
                            role: Role::User,
                            parts,
                        });
                    }
                    _ => {}
                }
            }
            // Our reply to a request of the agent.
            (None, Some(id)) => {
                self.refuse.retain(|pending| pending != id);
                if self
                    .permission
                    .as_ref()
                    .is_some_and(|permission| &permission.request == id)
                {
                    self.permission = None;
                }
            }
            _ => {}
        }
    }

    fn exited(&mut self, record: &Value) {
        self.flush_draft();
        self.sent.clear();
        self.permission = None;
        self.phase = Phase::Ended;
        let stderr = str_of(record, "stderr").trim();
        let code = record["code"]
            .as_i64()
            .map(|code| format!(" (exit code {code})"))
            .unwrap_or_default();
        self.notice = Some(if stderr.is_empty() {
            format!("The agent stopped{code}.")
        } else {
            format!("The agent stopped{code}:\n{stderr}")
        });
    }

    fn push_turn(&mut self, turn: Turn) {
        self.turns.push(turn);
        self.turns_rev += 1;
    }

    fn flush_draft(&mut self) {
        if !self.draft.is_empty() {
            let parts = std::mem::take(&mut self.draft);
            self.push_turn(Turn {
                role: Role::Assistant,
                parts,
            });
        }
    }

    /// A `session/update` notification.
    fn updated(&mut self, update: &Value, media: &Media) {
        match str_of(update, "sessionUpdate") {
            "agent_message_chunk" => self.append_text(update, media, false),
            "agent_thought_chunk" => self.append_text(update, media, true),
            "tool_call" => {
                let id = str_of(update, "toolCallId");
                let mut part = tool_part(id, &tool_name(update), update["rawInput"].clone());
                if let Part::Tool(tool) = &mut part
                    && tool.summary.is_empty()
                {
                    tool.summary = str_of(update, "title").to_string();
                }
                if update["status"] == "completed" || update["status"] == "failed" {
                    set_output(&mut part, output_of(update, media));
                }
                self.draft.push(part);
            }
            "tool_call_update" => self.update_tool(update, media),
            "plan" => self.set_plan(update),
            "usage_update" => {
                self.usage.used = update["used"].as_u64().or(self.usage.used);
                self.usage.size = update["size"].as_u64().or(self.usage.size);
                if let Some(cost) = update.get("cost") {
                    self.usage.cost = Some(cost.clone());
                }
                if let Some(windows) = update["_meta"]["_claude/rateLimit"].get("unifiedWindows") {
                    self.usage.limits = Some(windows.clone());
                }
                if let Some(model) = update["_meta"]["_claude/model"].as_str() {
                    self.model = Some(model.to_string());
                }
            }
            "current_mode_update" => {
                if let Some(mode) = update["currentModeId"].as_str() {
                    self.mode = Some(mode.to_string());
                }
            }
            // The Claude adapter reports a change of mode (and of model) this
            // way, with all the options of the session.
            "config_option_update" => {
                let options = &update["configOptions"];
                if let Some(mode) = config_value(options, "mode") {
                    self.mode = Some(mode);
                }
                if let Some(model) = current_model(&json!({"configOptions": options})) {
                    self.model = Some(model);
                }
            }
            "session_info_update" => {
                if let Some(title) = update["title"].as_str() {
                    self.title = Some(title.to_string());
                }
            }
            "available_commands_update" => {
                if let Some(commands) = update["availableCommands"].as_array() {
                    self.commands = commands.clone();
                }
            }
            _ => {}
        }
    }

    fn append_text(&mut self, update: &Value, media: &Media, thought: bool) {
        let content = &update["content"];
        match str_of(content, "type") {
            "text" => {
                let text = str_of(content, "text");
                match self.draft.last_mut() {
                    Some(Part::Text { text: last }) if !thought => last.push_str(text),
                    Some(Part::Thinking { text: last }) if thought => last.push_str(text),
                    _ if thought => self.draft.push(Part::Thinking { text: text.into() }),
                    _ => self.draft.push(Part::Text { text: text.into() }),
                }
            }
            "image" => {
                if let Some(image) =
                    media.put_base64(str_of(content, "mimeType"), str_of(content, "data"))
                {
                    self.draft.push(Part::Image { image });
                }
            }
            _ => {}
        }
    }

    fn update_tool(&mut self, update: &Value, media: &Media) {
        let id = str_of(update, "toolCallId");
        let is_call = |part: &&mut Part| match part {
            Part::Tool(tool) => tool.id == id,
            Part::Question(question) => question.id == id,
            _ => false,
        };
        // The call is in the draft, or in an earlier turn if a message of the
        // person moved the draft there.
        if let Some(part) = self.draft.iter_mut().rev().find(is_call) {
            change_tool(part, update, media);
            return;
        }
        let in_turns = self
            .turns
            .iter_mut()
            .rev()
            .flat_map(|turn| turn.parts.iter_mut().rev())
            .find(is_call);
        if let Some(part) = in_turns {
            change_tool(part, update, media);
            self.turns_rev += 1;
        }
    }

    /// The agent's plan is a task list, shown as the one of Claude Code.
    fn set_plan(&mut self, update: &Value) {
        let todos: Vec<Value> = update["entries"]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| json!({"content": entry["content"], "status": entry["status"]}))
                    .collect()
            })
            .unwrap_or_default();
        let part = tool_part("plan", "TodoWrite", json!({"todos": todos}));
        match self
            .draft
            .iter_mut()
            .find(|part| matches!(part, Part::Tool(tool) if tool.id == "plan"))
        {
            Some(existing) => *existing = part,
            None => self.draft.push(part),
        }
    }

    // ------------------------------------------------------ what we owe

    /// The messages to send now: the opening exchange, and a refusal for each
    /// request of the agent that we do not serve. Calling it again returns
    /// nothing new until the log changes.
    pub fn take_due(&mut self, cwd: &str, version: &str) -> Vec<Value> {
        let mut due = Vec::new();
        match self.phase {
            Phase::NeedInitialize => {
                let id = self.allocate(Sent::Initialize);
                self.phase = Phase::Initializing;
                due.push(json!({
                    "jsonrpc": "2.0", "id": id, "method": "initialize",
                    "params": {
                        "protocolVersion": 1,
                        // Nothing offered: the agent uses its own tools.
                        "clientCapabilities": {},
                        "clientInfo": {"name": "codeenv", "version": version},
                    }
                }));
            }
            Phase::NeedSession => {
                let id = self.allocate(Sent::NewSession);
                self.phase = Phase::Opening;
                due.push(json!({
                    "jsonrpc": "2.0", "id": id, "method": "session/new",
                    "params": {"cwd": cwd, "mcpServers": []}
                }));
            }
            _ => {}
        }
        for id in std::mem::take(&mut self.refuse) {
            due.push(json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "not supported by this client"}
            }));
        }
        due
    }

    fn allocate(&mut self, kind: Sent) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.sent.insert(id, kind);
        id
    }

    /// A message of the person. Needs an open session.
    pub fn prompt(&mut self, blocks: Vec<Value>) -> Option<Value> {
        let session = self.session_id.clone()?;
        if self.phase != Phase::Ready || blocks.is_empty() {
            return None;
        }
        let id = self.allocate(Sent::Prompt);
        Some(json!({
            "jsonrpc": "2.0", "id": id, "method": "session/prompt",
            "params": {"sessionId": session, "prompt": blocks}
        }))
    }

    /// The person picked another mode for the session.
    pub fn set_mode(&mut self, mode: &str) -> Option<Value> {
        let session = self.session_id.clone()?;
        if self.phase != Phase::Ready || !self.modes.iter().any(|known| known.id == mode) {
            return None;
        }
        let id = self.allocate(Sent::Other);
        Some(json!({
            "jsonrpc": "2.0", "id": id, "method": "session/set_mode",
            "params": {"sessionId": session, "modeId": mode}
        }))
    }

    /// The person picked option `index` of the permission menu.
    pub fn choose(&mut self, index: usize) -> Option<Value> {
        let permission = self.permission.as_mut().filter(|p| !p.answered)?;
        let option = permission.options.get(index)?;
        permission.answered = true;
        Some(json!({
            "jsonrpc": "2.0", "id": permission.request,
            "result": {"outcome": {"outcome": "selected", "optionId": option.id}}
        }))
    }

    /// Stops the turn: the pending permission is declined, then the agent is
    /// told to cancel.
    pub fn interrupt(&mut self) -> Vec<Value> {
        let mut messages = Vec::new();
        if let Some(permission) = self.permission.as_mut().filter(|p| !p.answered) {
            permission.answered = true;
            messages.push(json!({
                "jsonrpc": "2.0", "id": permission.request,
                "result": {"outcome": {"outcome": "cancelled"}}
            }));
        }
        if let Some(session) = &self.session_id {
            messages.push(json!({
                "jsonrpc": "2.0", "method": "session/cancel",
                "params": {"sessionId": session}
            }));
        }
        messages
    }
}

/// Applies an update to a tool call: its better-known input, its title and,
/// once it ends, its output.
fn change_tool(part: &mut Part, update: &Value, media: &Media) {
    if let Part::Tool(tool) = part {
        if let Some(input) = update.get("rawInput").filter(|input| !input.is_null())
            && let Part::Tool(mut fresh) = tool_part(&tool.id, &tool.name, input.clone())
        {
            fresh.output = tool.output.take();
            if fresh.summary.is_empty() {
                fresh.summary = std::mem::take(&mut tool.summary);
            }
            *tool = fresh;
        }
        if tool.summary.is_empty()
            && let Some(title) = update["title"].as_str()
        {
            tool.summary = title.to_string();
        }
    }
    if update["status"] == "completed" || update["status"] == "failed" {
        set_output(part, output_of(update, media));
    }
}

/// The current value of the option `id` of a session.
fn config_value(options: &Value, id: &str) -> Option<String> {
    options
        .as_array()?
        .iter()
        .find(|option| option["id"] == id)?["currentValue"]
        .as_str()
        .map(String::from)
}

fn current_model(result: &Value) -> Option<String> {
    let option = result["configOptions"]
        .as_array()?
        .iter()
        .find(|option| option["id"] == "model")?;
    let current = &option["currentValue"];
    option["options"]
        .as_array()
        .and_then(|options| {
            options
                .iter()
                .find(|candidate| &candidate["value"] == current)
        })
        .and_then(|candidate| candidate["name"].as_str())
        .or_else(|| current.as_str())
        .map(String::from)
}

fn tool_name(update: &Value) -> String {
    update["_meta"]["claudeCode"]["toolName"]
        .as_str()
        .or_else(|| update["name"].as_str())
        .or_else(|| update["title"].as_str())
        .unwrap_or("tool")
        .to_string()
}

fn prompt_part(block: &Value, media: &Media) -> Option<Part> {
    match str_of(block, "type") {
        "text" => Some(Part::Text {
            text: str_of(block, "text").into(),
        }),
        "image" => media
            .put_base64(str_of(block, "mimeType"), str_of(block, "data"))
            .map(|image| Part::Image { image }),
        "resource_link" => Some(Part::Text {
            text: format!("Attached: {}", str_of(block, "name")),
        }),
        _ => None,
    }
}

/// What a finished tool call returned: the clean output of the tool when the
/// agent passes it on, else its text.
fn output_of(update: &Value, media: &Media) -> Output {
    let meta = &update["_meta"]["claudeCode"]["toolResponse"];
    let mut text = String::new();
    let mut images = Vec::new();
    if let Some(stdout) = meta["stdout"].as_str() {
        text = stdout.to_string();
        if let Some(stderr) = meta["stderr"].as_str().filter(|stderr| !stderr.is_empty()) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(stderr);
        }
    } else if let Some(raw) = update["rawOutput"].as_str() {
        text = raw.to_string();
    } else {
        for item in update["content"].as_array().into_iter().flatten() {
            let inner = if item["type"] == "content" {
                &item["content"]
            } else {
                item
            };
            match str_of(inner, "type") {
                "text" => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(str_of(inner, "text"));
                }
                "image" => images
                    .extend(media.put_base64(str_of(inner, "mimeType"), str_of(inner, "data"))),
                _ => {}
            }
        }
    }
    Output {
        text,
        images,
        error: update["status"] == "failed",
    }
}

fn set_output(part: &mut Part, output: Output) {
    match part {
        Part::Tool(tool) => tool.output = Some(output),
        Part::Question(question) => {
            question.answer = Some(if output.error {
                "No answer".to_string()
            } else {
                output.text
            })
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::model::ToolKind;

    fn feed(state: &mut State, media: &Media, records: &[Value]) {
        for record in records {
            state.apply(record, media);
        }
    }

    fn out(message: Value) -> Value {
        json!({"d": "out", "m": message})
    }

    fn incoming(message: Value) -> Value {
        json!({"d": "in", "m": message})
    }

    fn update(update: Value) -> Value {
        incoming(json!({"jsonrpc": "2.0", "method": "session/update",
                        "params": {"sessionId": "s1", "update": update}}))
    }

    fn open(state: &mut State, media: &Media) {
        let due = state.take_due("/work", "1");
        assert_eq!(due[0]["method"], "initialize");
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}),
            )],
        );
        let due = state.take_due("/work", "1");
        assert_eq!(due[0]["method"], "session/new");
        assert_eq!(due[0]["params"]["cwd"], "/work");
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(json!({"jsonrpc":"2.0","id":2,"result":{
                "sessionId":"s1",
                "configOptions":[{"id":"model","currentValue":"sonnet",
                    "options":[{"value":"opus","name":"Opus"},{"value":"sonnet","name":"Sonnet 5.5"}]}]}}))],
        );
    }

    /// The exchange of a real session with the Claude adapter: a prompt, a
    /// shell tool call with its updates, and the answer.
    fn conversation() -> Vec<Value> {
        vec![
            out(
                json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"s1",
                "prompt":[{"type":"text","text":"Run echo hello"}]}}),
            ),
            update(json!({"sessionUpdate":"session_info_update","title":"Shell echo"})),
            update(
                json!({"sessionUpdate":"usage_update","used":23859,"size":1000000,
                "_meta":{"_claude/model":"claude-sonnet-5-5"}}),
            ),
            update(
                json!({"_meta":{"claudeCode":{"toolName":"Bash"}},"toolCallId":"t1",
                "sessionUpdate":"tool_call","title":"Terminal","kind":"execute","status":"pending","rawInput":{}}),
            ),
            update(
                json!({"_meta":{"claudeCode":{"toolName":"Bash"}},"toolCallId":"t1",
                "sessionUpdate":"tool_call_update","title":"echo hello",
                "rawInput":{"command":"echo hello","description":"Print hello"}}),
            ),
            update(
                json!({"toolCallId":"t1","sessionUpdate":"tool_call_update","status":"completed",
                "_meta":{"claudeCode":{"toolName":"Bash","toolResponse":{"stdout":"hello","stderr":""}}},
                "rawOutput":"hello","content":[{"type":"content","content":{"type":"text","text":"```console\nhello\n```"}}]}),
            ),
            update(
                json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"It printed `hel"}}),
            ),
            update(
                json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"lo`."}}),
            ),
            update(
                json!({"sessionUpdate":"usage_update","used":27624,"size":1000000,
                "cost":{"amount":0.06,"currency":"USD"},
                "_meta":{"_claude/rateLimit":{"unifiedWindows":{"five_hour":{"utilization":0.05}}}}}),
            ),
            incoming(
                json!({"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn",
                "usage":{"inputTokens":4,"outputTokens":96}}}),
            ),
        ]
    }

    #[test]
    fn the_opening_exchange_is_owed_once_and_ends_with_a_ready_session() {
        let (mut state, media) = (State::default(), Media::new(None));
        assert_eq!(state.phase, Phase::NeedInitialize);
        let first = state.take_due("/work", "1");
        assert_eq!(first.len(), 1);
        // Nothing more is owed until the answer comes.
        assert!(state.take_due("/work", "1").is_empty());
        feed(&mut state, &media, &[out(first[0].clone())]);
        assert!(state.take_due("/work", "1").is_empty());
        open_from_initialize(&mut state, &media);
        assert_eq!(state.phase, Phase::Ready);
        assert_eq!(state.session_id.as_deref(), Some("s1"));
    }

    fn open_from_initialize(state: &mut State, media: &Media) {
        feed(
            state,
            media,
            &[incoming(json!({"jsonrpc":"2.0","id":1,"result":{}}))],
        );
        let due = state.take_due("/work", "1");
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}),
            )],
        );
    }

    #[test]
    fn a_turn_becomes_a_user_message_tool_calls_and_an_answer() {
        let (mut state, media) = (State::default(), Media::new(None));
        open(&mut state, &media);
        // The model is named by the options of the new session.
        assert_eq!(state.model.as_deref(), Some("Sonnet 5.5"));
        let records = conversation();
        feed(&mut state, &media, &records[..4]);
        // While the agent works, the answer is a draft and the person's
        // message is already a turn.
        assert!(state.working());
        assert_eq!(state.turns.len(), 1);
        assert_eq!(state.turns[0].role, Role::User);
        assert_eq!(state.draft.len(), 1);
        feed(&mut state, &media, &records[4..]);
        assert!(!state.working());
        assert!(state.draft.is_empty());
        assert_eq!(state.turns.len(), 2);
        let parts = &state.turns[1].parts;
        let Part::Tool(tool) = &parts[0] else {
            panic!("{parts:?}")
        };
        assert_eq!(tool.kind, ToolKind::Shell);
        assert_eq!(tool.summary, "Print hello");
        assert_eq!(tool.input["command"], "echo hello");
        assert_eq!(tool.output.as_ref().unwrap().text, "hello");
        assert!(!tool.output.as_ref().unwrap().error);
        assert_eq!(
            parts[1],
            Part::Text {
                text: "It printed `hello`.".into()
            }
        );
        assert_eq!(state.title.as_deref(), Some("Shell echo"));
        assert_eq!(state.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(state.usage.used, Some(27624));
        assert_eq!(
            state.usage.limits.as_ref().unwrap()["five_hour"]["utilization"],
            0.05
        );
        assert_eq!(state.usage.last.as_ref().unwrap()["outputTokens"], 96);
    }

    #[test]
    fn reading_the_same_log_again_gives_the_same_conversation() {
        let media = Media::new(None);
        let mut log = vec![
            out(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})),
            incoming(json!({"jsonrpc":"2.0","id":1,"result":{}})),
            out(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/work"}})),
            incoming(json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}})),
        ];
        log.extend(conversation());
        let (mut live, mut replayed) = (State::default(), State::default());
        for record in &log {
            live.apply(record, &media);
        }
        for record in &log {
            replayed.apply(record, &media);
        }
        assert_eq!(live.turns, replayed.turns);
        assert_eq!(live.phase, Phase::Ready);
        // Nothing is owed after a replay: the log shows it all happened, and
        // the next message does not reuse an id.
        assert!(replayed.take_due("/work", "1").is_empty());
        let message = replayed
            .prompt(vec![json!({"type":"text","text":"more"})])
            .unwrap();
        assert_eq!(message["id"], 4);
    }

    #[test]
    fn a_permission_request_is_a_menu_answered_with_the_chosen_option() {
        let (mut state, media) = (State::default(), Media::new(None));
        open(&mut state, &media);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":7,"method":"session/request_permission",
                "params":{"sessionId":"s1",
                    "toolCall":{"toolCallId":"t9","title":"rm -rf build","name":"Bash","kind":"execute",
                        "rawInput":{"command":"rm -rf build"}},
                    "options":[{"optionId":"allow","name":"Yes","kind":"allow_once"},
                               {"optionId":"reject","name":"No","kind":"reject_once"}]}}),
            )],
        );
        let menu = state.menu().unwrap();
        assert_eq!(menu.title, "Allow Bash?");
        assert_eq!(menu.body, "rm -rf build");
        assert_eq!(
            menu.options
                .iter()
                .map(|option| option.label.as_str())
                .collect::<Vec<_>>(),
            ["Yes", "No"]
        );
        assert!(state.choose(5).is_none());
        let reply = state.choose(0).unwrap();
        assert_eq!(reply["id"], 7);
        assert_eq!(
            reply["result"]["outcome"],
            json!({"outcome":"selected","optionId":"allow"})
        );
        // Answering twice sends nothing; the menu goes once the log shows it.
        assert!(state.choose(1).is_none());
        assert!(state.menu().is_none());
        feed(&mut state, &media, &[out(reply)]);
        assert!(state.permission.is_none());
    }

    #[test]
    fn a_waiting_permission_is_declined_when_the_person_interrupts() {
        let (mut state, media) = (State::default(), Media::new(None));
        open(&mut state, &media);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":"p","method":"session/request_permission",
                "params":{"sessionId":"s1","toolCall":{"toolCallId":"t"},"options":[]}}),
            )],
        );
        let messages = state.interrupt();
        assert_eq!(messages[0]["result"]["outcome"]["outcome"], "cancelled");
        assert_eq!(messages[0]["id"], "p");
        assert_eq!(messages[1]["method"], "session/cancel");
        feed(
            &mut state,
            &media,
            &[
                out(
                    json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"prompt":[]}}),
                ),
                incoming(json!({"jsonrpc":"2.0","id":3,"result":{"stopReason":"cancelled"}})),
            ],
        );
        let Part::Event(event) = &state.turns.last().unwrap().parts[0] else {
            panic!("{:?}", state.turns)
        };
        assert_eq!(event.kind, EventKind::Interrupted);
    }

    #[test]
    fn requests_this_client_does_not_serve_are_refused_once() {
        let (mut state, media) = (State::default(), Media::new(None));
        open(&mut state, &media);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":4,"method":"fs/read_text_file","params":{}}),
            )],
        );
        let due = state.take_due("/work", "1");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0]["id"], 4);
        assert_eq!(due[0]["error"]["code"], -32601);
        assert!(state.take_due("/work", "1").is_empty());
    }

    #[test]
    fn a_refusal_already_in_the_log_is_not_sent_again() {
        let (mut state, media) = (State::default(), Media::new(None));
        open(&mut state, &media);
        feed(
            &mut state,
            &media,
            &[
                incoming(json!({"jsonrpc":"2.0","id":4,"method":"fs/read_text_file","params":{}})),
                out(json!({"jsonrpc":"2.0","id":4,"error":{"code":-32601,"message":"no"}})),
            ],
        );
        assert!(state.take_due("/work", "1").is_empty());
    }

    #[test]
    fn a_failed_start_and_an_exit_leave_a_notice() {
        let (mut state, media) = (State::default(), Media::new(None));
        let due = state.take_due("/work", "1");
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"Authentication required"}}),
            )],
        );
        assert_eq!(state.phase, Phase::Failed);
        assert_eq!(state.notice.as_deref(), Some("Authentication required"));
        assert!(
            state
                .prompt(vec![json!({"type":"text","text":"hi"})])
                .is_none()
        );

        let mut state = State::default();
        feed(
            &mut state,
            &media,
            &[json!({"d":"exit","code":127,"stderr":"claude: command not found\n"})],
        );
        assert_eq!(state.phase, Phase::Ended);
        assert!(state.notice.unwrap().contains("command not found"));
    }

    #[test]
    fn a_message_while_the_agent_works_keeps_the_order_of_the_turns() {
        let (mut state, media) = (State::default(), Media::new(None));
        open(&mut state, &media);
        feed(
            &mut state,
            &media,
            &[
                out(
                    json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"prompt":[{"type":"text","text":"one"}]}}),
                ),
                update(
                    json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"working"}}),
                ),
                out(
                    json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"prompt":[{"type":"text","text":"two"}]}}),
                ),
            ],
        );
        let roles: Vec<Role> = state.turns.iter().map(|turn| turn.role).collect();
        assert_eq!(roles, [Role::User, Role::Assistant, Role::User]);
        assert!(state.working());
    }

    #[test]
    fn the_modes_of_a_session_can_be_changed_to_a_known_one() {
        let (mut state, media) = (State::default(), Media::new(None));
        let due = state.take_due("/work", "1");
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(json!({"jsonrpc":"2.0","id":1,"result":{}}))],
        );
        let due = state.take_due("/work", "1");
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1",
                "modes":{"currentModeId":"default","availableModes":[
                    {"id":"default","name":"Manual","description":"Ask first"},
                    {"id":"bypassPermissions","name":"Bypass","description":"Never ask"}]}}}),
            )],
        );
        assert_eq!(state.mode.as_deref(), Some("default"));
        assert_eq!(state.modes.len(), 2);
        assert!(state.set_mode("unknown").is_none());
        let message = state.set_mode("bypassPermissions").unwrap();
        assert_eq!(message["method"], "session/set_mode");
        assert_eq!(message["params"]["modeId"], "bypassPermissions");
        feed(&mut state, &media, &[out(message.clone())]);
        feed(
            &mut state,
            &media,
            &[update(
                json!({"sessionUpdate":"current_mode_update","currentModeId":"bypassPermissions"}),
            )],
        );
        assert_eq!(state.mode.as_deref(), Some("bypassPermissions"));
        // The Claude adapter says it with the options of the session instead.
        feed(
            &mut state,
            &media,
            &[update(
                json!({"sessionUpdate":"config_option_update","configOptions":[
                {"id":"model","currentValue":"opus","options":[{"value":"opus","name":"Opus 5.5"}]},
                {"id":"mode","category":"mode","currentValue":"plan","options":[{"value":"plan"}]}]}),
            )],
        );
        assert_eq!(state.mode.as_deref(), Some("plan"));
        assert_eq!(state.model.as_deref(), Some("Opus 5.5"));
        // A refusal is shown, and nothing else changes.
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":message["id"],"error":{"code":-1,"message":"Not allowed as root"}}),
            )],
        );
        assert_eq!(state.notice.as_deref(), Some("Not allowed as root"));
        assert!(!state.working());
    }

    #[test]
    fn the_plan_is_one_task_list_that_is_updated_in_place() {
        let (mut state, media) = (State::default(), Media::new(None));
        open(&mut state, &media);
        for status in ["pending", "completed"] {
            feed(
                &mut state,
                &media,
                &[update(
                    json!({"sessionUpdate":"plan","entries":[{"content":"Do it","status":status,"priority":"high"}]}),
                )],
            );
        }
        assert_eq!(state.draft.len(), 1);
        let Part::Tool(tool) = &state.draft[0] else {
            panic!()
        };
        assert_eq!(tool.kind, ToolKind::Todo);
        assert_eq!(tool.input["todos"][0]["status"], "completed");
    }
}
