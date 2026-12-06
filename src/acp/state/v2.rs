//! What protocol 2 changes in how a session is followed.
//!
//! The agent says itself when it works (`state_update`), lists the work that
//! goes on in the background (terminals, helpers), reports the helpers it
//! delegates to as sessions of their own, and creates a tool call by its first
//! update. The rest of `State` is shared with protocol 1; the version is the
//! one the agent chose in its answer to `initialize`, so replaying a log
//! follows the same path.

use base64::Engine;

use super::*;

/// The most of a terminal's output kept: the end of it.
const MAX_TERMINAL_OUTPUT: usize = 64 * 1024;

/// A terminal an agent reports, with what it printed. Only for display: the
/// agent runs the process.
#[derive(Debug, Clone, Default)]
pub struct Terminal {
    /// The session that reports it (a helper's terminal belongs to the helper).
    pub session: String,
    pub command: String,
    pub output: Vec<u8>,
    pub exited: bool,
    /// The agent accepts `terminal/cancel` for it.
    pub cancelable: bool,
}

impl Terminal {
    fn append(&mut self, data: &str) {
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) {
            self.output.extend_from_slice(&bytes);
            if self.output.len() > MAX_TERMINAL_OUTPUT {
                let cut = self.output.len() - MAX_TERMINAL_OUTPUT;
                self.output.drain(..cut);
            }
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output).into_owned()
    }
}

/// The kind of tool call the standard names, as the page tells them apart.
pub(super) fn standard_kind(kind: &str) -> Option<ToolKind> {
    match kind {
        "read" => Some(ToolKind::Read),
        "edit" | "delete" | "move" => Some(ToolKind::Edit),
        "search" => Some(ToolKind::Search),
        "execute" => Some(ToolKind::Shell),
        "fetch" => Some(ToolKind::Fetch),
        _ => None,
    }
}

/// Whether an update gives a tool call its last status.
pub(super) fn is_final(update: &Value) -> bool {
    matches!(
        update["status"].as_str(),
        Some("completed" | "failed" | "cancelled")
    )
}

impl State {
    /// The agent is Claude's adapter, whose helpers and reports have habits
    /// the standard does not describe.
    fn is_claude(&self) -> bool {
        self.agent_name.contains("claude")
    }

    pub(super) fn updated_v2(&mut self, session: &str, update: &Value, media: &Media) {
        // A helper's session is not the one of the conversation.
        let own = self.session_id.as_deref();
        if own.is_some() && own != Some(session) {
            self.child_updated(session, update, media);
            return;
        }
        match str_of(update, "sessionUpdate") {
            "state_update" => self.state_update(update),
            "user_message" | "user_message_chunk" => self.user_message(update),
            "agent_message_chunk" | "agent_thought_chunk" | "agent_message" | "agent_thought" => {
                self.message_text(update, media)
            }
            "tool_call_update" => self.tool_update_v2(None, update, media),
            "terminal_update" => self.terminal_update(session, update),
            "terminal_output_chunk" => self.terminal_output(update),
            "subagent_update" => self.subagent_update(update),
            "session_message" => self.session_message(update),
            "plan_update" => {
                if update["plan"]["type"] == "items" {
                    self.set_plan_entries(&update["plan"]["entries"]);
                }
            }
            // Gone in protocol 2.
            "tool_call" | "current_mode_update" | "plan" => {}
            _ => self.updated(update, media),
        }
    }

    /// The agent's own word on whether it works, and on the work that goes on
    /// in the background.
    fn state_update(&mut self, update: &Value) {
        self.background = update["background"].as_array().cloned().unwrap_or_default();
        self.sync_background_helpers();
        match str_of(update, "state") {
            "running" => {
                self.run = Run::Running;
                self.notice = None;
            }
            "requires_action" => self.run = Run::RequiresAction,
            "idle" => {
                self.run = Run::Idle;
                self.turn_ended(update);
            }
            _ => {}
        }
    }

    /// Foreground work stopped: what it wrote is a turn, and why it stopped.
    fn turn_ended(&mut self, update: &Value) {
        self.flush_draft();
        match str_of(update, "stopReason") {
            "cancelled" => self.push_turn(Turn {
                role: Role::Assistant,
                parts: vec![Part::Event(Event {
                    kind: EventKind::Interrupted,
                    title: "Interrupted".into(),
                    detail: String::new(),
                })],
            }),
            "error" => {
                self.notice = Some(match update.get("error") {
                    Some(error) if error.is_object() => error_text(error),
                    _ => "The agent stopped on an error.".to_string(),
                })
            }
            reason @ ("max_tokens" | "max_turn_requests" | "refusal") => {
                self.notice = Some(format!("The agent stopped: {}.", reason.replace('_', " ")))
            }
            _ => {}
        }
        if let Some(usage) = update.get("usage").filter(|usage| usage.is_object()) {
            self.usage.last = Some(usage.clone());
        }
    }

    /// The agent echoes the messages it takes. Ours are already shown, so an
    /// echo is skipped; any other message of the person is shown.
    fn user_message(&mut self, update: &Value) {
        let id = str_of(update, "messageId").to_string();
        if self.echoed.contains(&id) {
            return;
        }
        if self.foreign_message.as_deref() != Some(id.as_str()) {
            if self.echoes > 0 {
                self.echoes -= 1;
                self.echoed.insert(id);
                return;
            }
            self.foreign_message = Some(id);
            self.flush_draft();
            self.push_turn(Turn {
                role: Role::User,
                parts: Vec::new(),
            });
        }
        let text = match &update["content"] {
            Value::Array(blocks) => blocks
                .iter()
                .map(|block| str_of(block, "text"))
                .collect::<Vec<_>>()
                .join(""),
            block => str_of(block, "text").to_string(),
        };
        if let Some(turn) = self.turns.last_mut() {
            match turn.parts.last_mut() {
                Some(Part::Text { text: last }) => last.push_str(&text),
                _ => turn.parts.push(Part::Text { text }),
            }
            self.turns_rev += 1;
        }
    }

    /// A message of the agent, or its reasoning, in chunks or whole. Another
    /// message id starts another part.
    fn message_text(&mut self, update: &Value, media: &Media) {
        let kind = str_of(update, "sessionUpdate");
        let thought = kind.contains("thought");
        let whole = !kind.ends_with("_chunk");
        let id = str_of(update, "messageId").to_string();
        let blocks: Vec<&Value> = match &update["content"] {
            Value::Array(blocks) => blocks.iter().collect(),
            block => vec![block],
        };
        for block in blocks {
            if str_of(block, "type") != "text" {
                self.append_text(&json!({"content": block}), media, thought);
                continue;
            }
            let text = str_of(block, "text");
            let same = !id.is_empty() && self.draft_message.as_deref() == Some(id.as_str());
            let last = self.draft.last_mut();
            match last {
                Some(Part::Text { text: last }) if same && !thought => {
                    if whole {
                        *last = text.to_string();
                    } else {
                        last.push_str(text);
                    }
                }
                Some(Part::Thinking { text: last }) if same && thought => {
                    if whole {
                        *last = text.to_string();
                    } else {
                        last.push_str(text);
                    }
                }
                _ if thought => self.draft.push(Part::Thinking { text: text.into() }),
                _ => self.draft.push(Part::Text { text: text.into() }),
            }
            self.draft_message = Some(id.clone());
        }
    }

    /// A tool call is created by its first update, and patched by the next.
    fn tool_update_v2(&mut self, owner: Option<&str>, update: &Value, media: &Media) {
        let id = str_of(update, "toolCallId").to_string();
        if id.is_empty() {
            return;
        }
        if self.place_of(&id, owner).is_some() {
            self.update_tool(update, media);
        } else {
            self.tool_called(update, media, owner);
        }
        // A command's output is the one of its terminal.
        for item in update["content"].as_array().into_iter().flatten() {
            if str_of(item, "type") == "terminal" {
                self.tool_terminals
                    .insert(id.clone(), str_of(item, "terminalId").to_string());
            }
        }
        self.show_terminal_output(&id);
    }

    /// Gives the call the output of its terminal, which is all a command
    /// reports in protocol 2.
    fn show_terminal_output(&mut self, tool_id: &str) {
        let Some(text) = self
            .tool_terminals
            .get(tool_id)
            .and_then(|terminal| self.terminals.get(terminal))
            .map(Terminal::text)
            .filter(|text| !text.is_empty())
        else {
            return;
        };
        let Some(place) = self.place_of(tool_id, None) else {
            return;
        };
        if let Some(Part::Tool(tool)) = self.part_at(&place, tool_id)
            && let Some(output) = &mut tool.output
            && output.text != text
        {
            output.text = text;
            self.changed_at(&place);
        }
    }

    fn terminal_update(&mut self, session: &str, update: &Value) {
        let id = str_of(update, "terminalId").to_string();
        if id.is_empty() {
            return;
        }
        let terminal = self
            .terminals
            .entry(id.clone())
            .or_insert_with(|| Terminal {
                session: session.to_string(),
                ..Terminal::default()
            });
        if let Some(command) = update["command"].as_str() {
            terminal.command = command.to_string();
        }
        if let Some(data) = update["output"]["data"].as_str() {
            terminal.append(data);
        }
        if update["exitStatus"].is_object() {
            terminal.exited = true;
        }
        if update.get("capabilities").is_some() {
            terminal.cancelable = update["capabilities"]["cancel"].is_object();
        }
        self.terminal_shown(&id);
    }

    fn terminal_output(&mut self, update: &Value) {
        let id = str_of(update, "terminalId").to_string();
        if let Some(terminal) = self.terminals.get_mut(&id) {
            terminal.append(str_of(update, "data"));
        }
        self.terminal_shown(&id);
    }

    /// The calls that run in this terminal show what it printed.
    fn terminal_shown(&mut self, terminal: &str) {
        let tools: Vec<String> = self
            .tool_terminals
            .iter()
            .filter(|(_, id)| id.as_str() == terminal)
            .map(|(tool, _)| tool.clone())
            .collect();
        for tool in tools {
            self.show_terminal_output(&tool);
        }
    }

    // ------------------------------------------------------- helper agents

    /// The helper that is the session `id`, created when first seen. It is
    /// shown in the conversation by a call of its own, as in protocol 1.
    fn ensure_child(&mut self, id: &str) -> &mut Helper {
        if !self.helpers.contains_key(id) {
            self.draft.push(tool_part(
                id,
                "Agent",
                json!({"description": "", "prompt": ""}),
            ));
            let version = self.version;
            self.helpers.insert(
                id.to_string(),
                Helper {
                    working: true,
                    rev: version,
                    // Claude's helper sessions are named by the id its
                    // `SendMessage` tool takes. The standard has no way to
                    // write to a helper.
                    agent_id: self.is_claude().then(|| id.to_string()),
                    ..Helper::default()
                },
            );
        }
        self.helpers.get_mut(id).expect("just created")
    }

    fn subagent_update(&mut self, update: &Value) {
        let id = str_of(update, "sessionId").to_string();
        if id.is_empty() {
            return;
        }
        self.ensure_child(&id);
        if let Some(title) = update["title"].as_str().filter(|title| !title.is_empty()) {
            self.set_child_title(&id, title);
        }
        if update["state"].is_object() {
            let state = update["state"].clone();
            self.child_state(&id, &state);
        }
        // What the person may do with it: stop it, if it says so.
        if update.get("capabilities").is_some() {
            let cancelable = update["capabilities"]["cancel"].is_object();
            let version = self.version;
            if let Some(helper) = self.helpers.get_mut(&id) {
                helper.cancelable = cancelable;
                helper.rev = version;
            }
        }
    }

    /// The person stops a helper that says it can be stopped.
    pub fn cancel_helper(&mut self, id: &str) -> Option<Value> {
        self.helpers.get(id).filter(|helper| helper.cancelable)?;
        Some(json!({
            "jsonrpc": "2.0", "method": "session/cancel",
            "params": {"sessionId": id}
        }))
    }

    fn set_child_title(&mut self, id: &str, title: &str) {
        let version = self.version;
        if let Some(helper) = self.helpers.get_mut(id) {
            helper.title = title.to_string();
            helper.rev = version;
        }
        if let Some(place) = self.place_of(id, None)
            && let Some(Part::Tool(tool)) = self.part_at(&place, id)
        {
            tool.summary = title.to_string();
            self.changed_at(&place);
        }
    }

    /// A helper works until its own state says it is idle.
    fn child_state(&mut self, id: &str, state: &Value) {
        let version = self.version;
        let idle = state["state"] == "idle";
        let failed = state["stopReason"] == "error";
        if let Some(helper) = self.helpers.get_mut(id) {
            helper.working = !idle;
            helper.rev = version;
        }
        if idle {
            self.finish_child(id, failed);
        }
    }

    /// The call of a helper that is done has a result, which is its report.
    fn finish_child(&mut self, id: &str, failed: bool) {
        let Some(place) = self.place_of(id, None) else {
            return;
        };
        if let Some(Part::Tool(tool)) = self.part_at(&place, id)
            && tool.output.is_none()
        {
            tool.output = Some(Output {
                text: String::new(),
                images: Vec::new(),
                error: failed,
            });
            self.changed_at(&place);
        }
        self.apply_report(id);
    }

    /// What the agent and its helpers say to each other: the instructions of a
    /// helper, and its report.
    fn session_message(&mut self, update: &Value) {
        let sender = str_of(update, "senderSessionId");
        let recipient = str_of(update, "recipientSessionId");
        let text: Vec<&str> = update["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| str_of(block, "type") == "text")
            .map(|block| str_of(block, "text"))
            // Claude's adapter starts a report with a note of the tools used.
            .filter(|text| !(self.is_claude() && text.starts_with("<tools-used-before-summary>")))
            .collect();
        if text.is_empty() {
            return;
        }
        let text = text.join("\n").trim().to_string();
        let version = self.version;
        if self.helpers.contains_key(recipient) && Some(sender) == self.session_id.as_deref() {
            // The instructions.
            if let Some(helper) = self.helpers.get_mut(recipient) {
                helper.prompt = text.clone();
                helper.rev = version;
            }
            if let Some(place) = self.place_of(recipient, None)
                && let Some(Part::Tool(tool)) = self.part_at(&place, recipient)
            {
                tool.input = json!({"description": tool.summary, "prompt": text});
                self.changed_at(&place);
            }
        } else if self.helpers.contains_key(sender) && Some(recipient) == self.session_id.as_deref()
        {
            // The report.
            if let Some(helper) = self.helpers.get_mut(sender) {
                helper.report = Some(text);
                helper.rev = version;
            }
            self.apply_report(sender);
        }
    }

    /// What a helper's session reports.
    fn child_updated(&mut self, session: &str, update: &Value, media: &Media) {
        match str_of(update, "sessionUpdate") {
            "state_update" => {
                self.ensure_child(session);
                self.child_state(session, update);
            }
            "tool_call_update" => {
                self.ensure_child(session);
                self.tool_update_v2(Some(session), update, media);
            }
            "agent_message_chunk" | "agent_message" => {
                let text = match &update["content"] {
                    Value::Array(blocks) => blocks
                        .iter()
                        .map(|block| str_of(block, "text"))
                        .collect::<Vec<_>>()
                        .join(""),
                    block => str_of(block, "text").to_string(),
                };
                let version = self.version;
                let helper = self.ensure_child(session);
                match helper.parts.last_mut() {
                    Some(Part::Text { text: last }) => last.push_str(&text),
                    _ => helper.parts.push(Part::Text { text }),
                }
                helper.rev = version;
            }
            "terminal_update" => self.terminal_update(session, update),
            "terminal_output_chunk" => self.terminal_output(update),
            "session_message" => self.session_message(update),
            // Its settings, usage and messages to the person are its own.
            _ => {}
        }
    }

    /// Which helpers the agent lists as working in the background.
    fn sync_background_helpers(&mut self) {
        let version = self.version;
        let listed: HashSet<&str> = self
            .background
            .iter()
            .filter(|entry| entry["type"] == "subagent")
            .filter_map(|entry| entry["sessionId"].as_str())
            .collect();
        for (id, helper) in &mut self.helpers {
            let background = listed.contains(id.as_str());
            if helper.background != background {
                helper.background = background;
                helper.rev = version;
            }
        }
    }

    // --------------------------------------------------- background tasks

    /// The terminals the agent lists as working in the background, as the
    /// page shows them.
    pub fn background_terminals(&self) -> Vec<Value> {
        self.background
            .iter()
            .filter(|entry| entry["type"] == "terminal")
            .filter_map(|entry| {
                let id = entry["terminalId"].as_str()?;
                let terminal = self.terminals.get(id)?;
                let text = terminal.text();
                let tail: String = text
                    .chars()
                    .rev()
                    .take(2000)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                // The call that runs in it, which the page leaves out of the text
                // while the command is listed.
                let tool = self
                    .tool_terminals
                    .iter()
                    .find(|(_, terminal)| terminal.as_str() == id)
                    .map(|(tool, _)| tool.clone());
                Some(json!({
                    "id": id,
                    "tool": tool,
                    "command": terminal.command,
                    "running": !terminal.exited,
                    "cancelable": terminal.cancelable,
                    "output": tail,
                }))
            })
            .collect()
    }

    /// The person stops a terminal that works in the background.
    pub fn cancel_terminal(&mut self, id: &str) -> Option<Value> {
        let terminal = self
            .terminals
            .get(id)
            .filter(|terminal| terminal.cancelable)?;
        let session = terminal.session.clone();
        let request = self.allocate(Sent::Other);
        Some(json!({
            "jsonrpc": "2.0", "id": request, "method": "terminal/cancel",
            "params": {"sessionId": session, "terminalId": id}
        }))
    }
}
