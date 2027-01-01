//! How a session of protocol 2 is followed.
//!
//! The agent says itself when it works (`state_update`), lists the work that
//! goes on in the background (terminals, helpers), reports the helpers it
//! delegates to as sessions of their own, and creates a tool call by its first
//! update.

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
            _ => self.updated(update),
        }
    }

    /// The agent's own word on whether it works, and on the work that goes on
    /// in the background.
    fn state_update(&mut self, update: &Value) {
        self.background = update["background"].as_array().cloned().unwrap_or_default();
        for entry in &self.background {
            if entry["type"] == "terminal"
                && let Some(id) = entry["terminalId"].as_str()
                && !self.terminal_history.iter().any(|known| known == id)
            {
                self.terminal_history.push(id.to_string());
            }
        }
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
            if let Some(rev) = self.turn_revs.last_mut() {
                *rev = self.version;
            }
        }
    }

    /// A message of the agent, or its reasoning, in chunks or whole. Another
    /// message id starts another part.
    fn message_text(&mut self, update: &Value, media: &Media) {
        let kind = str_of(update, "sessionUpdate");
        let thought = kind.contains("thought");
        let mut whole = !kind.ends_with("_chunk");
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
            whole = false;
        }
    }

    /// A tool call is created by its first update, and patched by the next.
    fn tool_update_v2(&mut self, owner: Option<&str>, update: &Value, media: &Media) {
        let id = str_of(update, "toolCallId").to_string();
        if id.is_empty() {
            return;
        }
        if self.place_of(&id, owner).is_some() {
            self.update_tool(owner, update, media);
        } else {
            self.tool_called(update, media, owner);
        }
        if let Some(owner) = owner {
            self.tool_owners
                .entry(id.clone())
                .or_insert_with(|| owner.to_string());
        }
        // A command's output is the one of its terminal.
        for item in update["content"].as_array().into_iter().flatten() {
            if str_of(item, "type") == "terminal" {
                let terminal = str_of(item, "terminalId").to_string();
                if let Some(before) = self.tool_terminals.insert(id.clone(), terminal.clone())
                    && before != terminal
                    && let Some(tools) = self.terminal_tools.get_mut(&before)
                {
                    tools.retain(|tool| *tool != id);
                }
                let tools = self.terminal_tools.entry(terminal).or_default();
                if !tools.contains(&id) {
                    tools.push(id.clone());
                }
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
        if terminal.exited
            && let Some(helper) = self.helpers.get_mut(session)
            && helper.background_terminals.remove(&id)
            && !helper.working()
        {
            helper.rev = self.version;
            self.helper_done(session, false);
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
        let tools = self
            .terminal_tools
            .get(terminal)
            .cloned()
            .unwrap_or_default();
        for tool in tools {
            self.show_terminal_output(&tool);
        }
    }

    // ------------------------------------------------------- helper agents

    /// The helper that is the session `id`, created when first seen. It is
    /// shown in the conversation by a call of its own.
    pub(super) fn ensure_child(&mut self, id: &str) -> &mut Helper {
        if !self.helpers.contains_key(id) {
            self.calls.insert(id.to_string());
            self.draft.push(tool_part(
                id,
                "Agent",
                json!({"description": "", "prompt": ""}),
            ));
            let version = self.version;
            let background = self
                .background
                .iter()
                .any(|entry| entry["type"] == "subagent" && entry["sessionId"] == id);
            self.helpers.insert(
                id.to_string(),
                Helper {
                    background,
                    running: true,
                    rev: version,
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

    /// An idle helper may still be waiting for commands or other helpers.
    fn child_state(&mut self, id: &str, state: &Value) {
        let reason = str_of(state, "stopReason");
        let now = str_of(state, "state");
        // The helper may omit a list already supplied by its parent. An agent
        // that no longer sees what a helper does ("unknown") must not have it
        // shown as working, nor its commands.
        let entries = if matches!(reason, "cancelled" | "error") || now == "unknown" {
            Some(&[][..])
        } else {
            state["background"].as_array().map(Vec::as_slice)
        };
        let mut terminals = HashSet::new();
        let mut children = HashSet::new();
        for entry in entries.unwrap_or_default() {
            match str_of(entry, "type") {
                "terminal" => {
                    let terminal = str_of(entry, "terminalId");
                    let exited = self
                        .terminals
                        .get(terminal)
                        .is_some_and(|known| known.session == id && known.exited);
                    if !terminal.is_empty() && !exited {
                        terminals.insert(terminal.to_owned());
                    }
                }
                "subagent" => {
                    let child = str_of(entry, "sessionId");
                    if !child.is_empty()
                        && child != id
                        && self.helpers.get(child).is_none_or(Helper::working)
                    {
                        children.insert(child.to_owned());
                    }
                }
                _ => {}
            }
        }
        let Some(helper) = self.helpers.get_mut(id) else {
            return;
        };
        helper.running = match now {
            "running" | "requires_action" => true,
            "idle" | "unknown" => false,
            // A state of the agent's own: what was known stays.
            _ => helper.running,
        };
        if entries.is_some() {
            helper.background_terminals = terminals;
            helper.background_helpers = children;
        }
        helper.rev = self.version;
        if !helper.working() {
            self.helper_done(id, reason == "error");
        }
    }

    /// A helper is done: its call gets its result, and a helper that waited
    /// only for it is done too.
    fn helper_done(&mut self, id: &str, failed: bool) {
        let mut done = vec![(id.to_owned(), failed)];
        while let Some((child, failed)) = done.pop() {
            self.finish_child(&child, failed);
            for (parent, helper) in &mut self.helpers {
                if helper.background_helpers.remove(&child) && !helper.working() {
                    helper.rev = self.version;
                    done.push((parent.clone(), false));
                }
            }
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
            "subagent_update" => self.subagent_update(update),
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
                let id = str_of(update, "messageId");
                let same = !id.is_empty() && helper.message_id.as_deref() == Some(id);
                match helper.parts.last_mut() {
                    Some(Part::Text { text: last }) if same => {
                        if update["sessionUpdate"] == "agent_message" {
                            *last = text;
                        } else {
                            last.push_str(&text);
                        }
                    }
                    _ => helper.parts.push(Part::Text { text }),
                }
                helper.message_id = Some(id.to_string());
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

    /// The terminals the agent has listed as working in the background, as the
    /// page shows them: the ones that work (`listed`), then, up to a limit,
    /// the ones that have ended, which the page keeps in a list of their own.
    /// Only the terminals the page shows (`with_output`) come with their output.
    pub fn background_terminals(&self, with_output: impl Fn(&str) -> bool) -> Vec<Value> {
        const KEPT_FINISHED: usize = 20;
        let mut shown: Vec<Value> =
            self.terminal_history
                .iter()
                .filter_map(|id| {
                    let terminal = self.terminals.get(id)?;
                    let listed = self.background.iter().any(|entry| {
                        entry["type"] == "terminal" && entry["terminalId"] == id.as_str()
                    });
                    // The call that runs in it, which the page leaves out of the text
                    // while the command is listed.
                    let tool = self
                        .terminal_tools
                        .get(id.as_str())
                        .and_then(|tools| tools.first())
                        .cloned();
                    let mut entry = json!({
                        "id": id,
                        "tool": tool,
                        "command": terminal.command,
                        "listed": listed,
                        "running": listed && !terminal.exited,
                        "cancelable": terminal.cancelable,
                    });
                    if with_output(id) {
                        let text = terminal.text();
                        let tail: String = text
                            .chars()
                            .rev()
                            .take(2000)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect();
                        entry["output"] = json!(tail);
                    }
                    Some(entry)
                })
                .collect();
        // The oldest ended ones go first.
        let mut ended = shown
            .iter()
            .filter(|entry| entry["running"] == false)
            .count();
        shown.retain(|entry| {
            if entry["running"] == false && ended > KEPT_FINISHED {
                ended -= 1;
                return false;
            }
            true
        });
        shown
    }

    /// The person stops a terminal that works in the background.
    pub fn cancel_terminal(&mut self, id: &str) -> Option<Value> {
        let terminal = self
            .terminals
            .get(id)
            .filter(|terminal| terminal.cancelable && !terminal.exited)?;
        let session = terminal.session.clone();
        let request = self.allocate(Sent::Other);
        Some(json!({
            "jsonrpc": "2.0", "id": request, "method": "terminal/cancel",
            "params": {"sessionId": session, "terminalId": id}
        }))
    }
}
