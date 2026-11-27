//! Adapter for the Anthropic Messages API, as used by Claude Code.
//!
//! Every request carries the whole conversation, so the chat is rebuilt from
//! the latest request plus the response that is still streaming.
//!
//! What follows depends on how Claude Code behaves today (names of tools,
//! text of its internal prompts); none of it is a documented interface.

use std::collections::BTreeMap;

use axum::http::HeaderMap;
use serde_json::Value;

use super::model::*;
use super::{Kind, StreamDecoder};

/// Whether a request belongs to the main conversation, to a sub-agent, or is
/// something the agent does on the side (suggestions, summaries, titles).
pub fn classify(path: &str, headers: &HeaderMap, request: &Value) -> Kind {
    let path = path.trim_matches('/');
    if path != "v1/messages" && !path.ends_with("/v1/messages") {
        return Kind::Other;
    }
    // The agent's own requests carry its tools; side calls do not.
    let has_tools = request
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    if !has_tools || is_side_request(request) {
        return Kind::Other;
    }
    match headers
        .get("x-claude-code-agent-id")
        .and_then(|value| value.to_str().ok())
    {
        Some(agent) if !agent.is_empty() => Kind::Sub(agent.to_string()),
        _ => Kind::Main,
    }
}

fn is_side_request(request: &Value) -> bool {
    let Some(messages) = request.get("messages").and_then(Value::as_array) else {
        return false;
    };
    let Some(last_user) = messages
        .iter()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
    else {
        return false;
    };
    blocks(last_user).iter().any(|block| {
        block.get("type").and_then(Value::as_str) == Some("text")
            && block
                .get("text")
                .and_then(Value::as_str)
                .map(without_reminders)
                .is_some_and(|text| {
                    text.starts_with("[SUGGESTION MODE")
                        || text.starts_with(
                            "Your task is to create a detailed summary of the conversation",
                        )
                })
    })
}

/// The content of a message as a list of blocks, whether the API was given a
/// plain string or blocks.
fn blocks(message: &Value) -> Vec<Value> {
    match message.get("content") {
        Some(Value::String(text)) => vec![serde_json::json!({"type": "text", "text": text})],
        Some(Value::Array(blocks)) => blocks.clone(),
        _ => Vec::new(),
    }
}

/// Claude Code wraps reminders and tool noise in `<system-reminder>` tags
/// inside the person's messages.
fn without_reminders(text: &str) -> String {
    let mut clean = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<system-reminder>") {
        clean.push_str(&rest[..start]);
        match rest[start..].find("</system-reminder>") {
            Some(end) => rest = &rest[start + end + "</system-reminder>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    clean.push_str(rest);
    clean.trim().to_string()
}

/// Text Claude Code inserts that the person did not write.
fn is_internal_text(text: &str) -> bool {
    const PREFIXES: [&str; 5] = [
        "<local-command-std",
        "<command-message>",
        "<command-name>",
        "<command-args>",
        "Caveat: The messages below",
    ];
    PREFIXES.iter().any(|prefix| text.starts_with(prefix))
}

enum SessionEvent {
    Show(Event),
    /// What a command printed, to attach to the command.
    Output(String),
}

/// The text between `<name>` and `</name>`.
fn tag(text: &str, name: &str) -> Option<String> {
    let start = text.find(&format!("<{name}>"))? + name.len() + 2;
    let end = text[start..].find(&format!("</{name}>"))? + start;
    Some(text[start..end].trim().to_string())
}

/// Messages Claude Code writes into the conversation for what is not said:
/// slash commands and their output, the summary that replaces a compacted
/// history, an interrupted request.
fn session_event(text: &str) -> Option<SessionEvent> {
    if let Some(name) = tag(text, "command-name") {
        let args = tag(text, "command-args").unwrap_or_default();
        let title = if args.is_empty() {
            name
        } else {
            format!("{name} {args}")
        };
        return Some(SessionEvent::Show(Event {
            kind: EventKind::Command,
            title,
            detail: String::new(),
        }));
    }
    if let Some(output) = tag(text, "local-command-stdout") {
        return Some(SessionEvent::Output(output));
    }
    if text.starts_with("This session is being continued from a previous conversation") {
        return Some(SessionEvent::Show(Event {
            kind: EventKind::Compaction,
            title: "Conversation compacted".into(),
            detail: text.to_string(),
        }));
    }
    if text.starts_with("[Request interrupted by user") {
        return Some(SessionEvent::Show(Event {
            kind: EventKind::Interrupted,
            title: "Interrupted".into(),
            detail: String::new(),
        }));
    }
    None
}

/// The output belongs to the command before it: in this message, or at the
/// end of the previous one.
fn attach_command_output(parts: &mut [Part], previous: Option<&mut Turn>, output: String) {
    let command = parts
        .iter_mut()
        .rev()
        .chain(
            previous
                .into_iter()
                .flat_map(|turn| turn.parts.iter_mut().rev()),
        )
        .find_map(|part| match part {
            Part::Event(event) if event.kind == EventKind::Command => Some(event),
            _ => None,
        });
    if let Some(command) = command {
        command.detail = output;
    }
}

/// The messages of a request, in the common format.
pub fn turns(request: &Value, media: &Media) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    // Where each tool call is, to attach its result when it arrives.
    let mut calls: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let Some(messages) = request.get("messages").and_then(Value::as_array) else {
        return turns;
    };
    for message in messages {
        let role = match message.get("role").and_then(Value::as_str) {
            Some("assistant") => Role::Assistant,
            Some("user") => Role::User,
            _ => continue,
        };
        let mut parts = Vec::new();
        // Set after a slash command: the text right after it is what it printed.
        let mut after_command = false;
        for block in blocks(message) {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                    let text = match role {
                        Role::User => without_reminders(text),
                        Role::Assistant => text.trim().to_string(),
                    };
                    if role == Role::User {
                        let printed = std::mem::take(&mut after_command);
                        let event = session_event(&text);
                        if printed
                            && event.is_none()
                            && !text.is_empty()
                            && !is_internal_text(&text)
                        {
                            attach_command_output(&mut parts, None, text);
                            continue;
                        }
                        if let Some(event) = event {
                            match event {
                                SessionEvent::Show(event) => {
                                    after_command = matches!(event.kind, EventKind::Command);
                                    parts.push(Part::Event(event))
                                }
                                SessionEvent::Output(output) => {
                                    attach_command_output(&mut parts, turns.last_mut(), output)
                                }
                            }
                            continue;
                        }
                        if text.is_empty() || is_internal_text(&text) {
                            continue;
                        }
                    }
                    if text.is_empty() {
                        continue;
                    }
                    parts.push(Part::Text { text });
                }
                Some("thinking") => {
                    let text = block.get("thinking").and_then(Value::as_str).unwrap_or("");
                    if !text.trim().is_empty() {
                        parts.push(Part::Thinking { text: text.into() });
                    }
                }
                Some("image") => {
                    if let Some(image) = image(&block, media) {
                        parts.push(Part::Image { image });
                    }
                }
                Some("tool_use") | Some("server_tool_use") => {
                    let id = str_field(&block, "id");
                    let part = tool_part(
                        &id,
                        &str_field(&block, "name"),
                        block.get("input").cloned().unwrap_or(Value::Null),
                    );
                    // Parts of consecutive assistant messages are merged below.
                    let turn_index = match turns.last() {
                        Some(last) if role == Role::Assistant && last.role == role => {
                            turns.len() - 1
                        }
                        _ => turns.len(),
                    };
                    let offset = if turn_index < turns.len() {
                        turns[turn_index].parts.len()
                    } else {
                        0
                    };
                    calls.insert(id, (turn_index, offset + parts.len()));
                    parts.push(part);
                }
                Some("tool_result") => {
                    let id = str_field(&block, "tool_use_id");
                    let result = tool_output(&block, media);
                    if let Some((turn_index, part_index)) = calls.get(&id)
                        && let Some(part) = turns
                            .get_mut(*turn_index)
                            .and_then(|turn| turn.parts.get_mut(*part_index))
                    {
                        attach_output(part, result);
                    }
                }
                _ => {}
            }
        }
        if parts.is_empty() {
            continue;
        }
        match turns.last_mut() {
            Some(last) if role == Role::Assistant && last.role == role => last.parts.extend(parts),
            _ => turns.push(Turn { role, parts }),
        }
    }
    turns
}

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn image(block: &Value, media: &Media) -> Option<ImageRef> {
    let source = block.get("source")?;
    if source.get("type").and_then(Value::as_str) != Some("base64") {
        return None;
    }
    media.put_base64(
        source.get("media_type").and_then(Value::as_str)?,
        source.get("data").and_then(Value::as_str)?,
    )
}

fn tool_output(block: &Value, media: &Media) -> Output {
    let mut text = String::new();
    let mut images = Vec::new();
    match block.get("content") {
        Some(Value::String(content)) => text = content.clone(),
        Some(Value::Array(items)) => {
            for item in items {
                match item.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(item.get("text").and_then(Value::as_str).unwrap_or(""));
                    }
                    Some("image") => images.extend(image(item, media)),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Output {
        text,
        images,
        error: block
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

fn attach_output(part: &mut Part, output: Output) {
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

/// A tool call in the common format. Questions to the person get their own
/// part; the rest are described by kind and one line.
pub fn tool_part(id: &str, name: &str, input: Value) -> Part {
    if name == "AskUserQuestion"
        && let Some(items) = question_items(&input)
    {
        return Part::Question(Question {
            id: id.into(),
            items,
            answer: None,
        });
    }
    let (kind, summary) = describe(name, &input);
    Part::Tool(Tool {
        id: id.into(),
        kind,
        name: name.into(),
        summary,
        input,
        output: None,
    })
}

fn question_items(input: &Value) -> Option<Vec<QuestionItem>> {
    let questions = input.get("questions")?.as_array()?;
    let items: Vec<QuestionItem> = questions
        .iter()
        .map(|question| QuestionItem {
            header: str_field(question, "header"),
            question: str_field(question, "question"),
            multiple: question
                .get("multiSelect")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            options: question
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .map(|option| QuestionOption {
                            label: str_field(option, "label"),
                            description: str_field(option, "description"),
                            preview: str_field(option, "preview"),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect();
    (!items.is_empty()).then_some(items)
}

fn describe(name: &str, input: &Value) -> (ToolKind, String) {
    let first = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| input.get(*key).and_then(Value::as_str))
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    };
    match name {
        "Read" => (ToolKind::Read, first(&["file_path"])),
        "Write" => (ToolKind::Write, first(&["file_path"])),
        "Edit" | "MultiEdit" | "NotebookEdit" => {
            (ToolKind::Edit, first(&["file_path", "notebook_path"]))
        }
        "Bash" => (ToolKind::Shell, first(&["description", "command"])),
        "Grep" | "Glob" => (ToolKind::Search, first(&["pattern"])),
        "WebSearch" => (ToolKind::Search, first(&["query"])),
        "WebFetch" => (ToolKind::Fetch, first(&["url"])),
        "Task" | "Agent" => (ToolKind::Agent, first(&["description", "prompt"])),
        "TodoWrite" => (ToolKind::Todo, String::new()),
        "ExitPlanMode" => (ToolKind::Plan, String::new()),
        _ => (ToolKind::Other, first(&["description", "command", "path"])),
    }
}

/// Reads the server-sent events of a streaming response.
#[derive(Default)]
pub struct Stream {
    buffer: Vec<u8>,
    blocks: BTreeMap<u64, Block>,
    model: Option<String>,
    usage: Option<Value>,
    error: Option<String>,
}

enum Block {
    Text(String),
    Thinking(String),
    Tool {
        id: String,
        name: String,
        json: String,
    },
}

impl StreamDecoder for Stream {
    fn feed(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
        while let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            if let Some(data) = line.trim_end().strip_prefix("data:")
                && let Ok(event) = serde_json::from_str::<Value>(data.trim())
            {
                self.event(&event);
            }
        }
    }

    fn parts(&self, media: &Media) -> Vec<Part> {
        let _ = media;
        self.blocks
            .values()
            .filter_map(|block| match block {
                Block::Text(text) if !text.trim().is_empty() => {
                    Some(Part::Text { text: text.clone() })
                }
                Block::Thinking(text) if !text.trim().is_empty() => {
                    Some(Part::Thinking { text: text.clone() })
                }
                Block::Tool { id, name, json } => Some(tool_part(
                    id,
                    name,
                    serde_json::from_str(json).unwrap_or(Value::Null),
                )),
                _ => None,
            })
            .collect()
    }

    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn usage(&self) -> Option<&Value> {
        self.usage.as_ref()
    }

    fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

impl Stream {
    fn event(&mut self, event: &Value) {
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(message) = event.get("message") {
                    self.model = message
                        .get("model")
                        .and_then(Value::as_str)
                        .map(String::from);
                    self.usage = message.get("usage").cloned();
                }
            }
            Some("content_block_start") => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(block) = event.get("content_block") else {
                    return;
                };
                let started = match block.get("type").and_then(Value::as_str) {
                    Some("text") => Block::Text(str_field(block, "text")),
                    Some("thinking") => Block::Thinking(str_field(block, "thinking")),
                    Some("tool_use") | Some("server_tool_use") => Block::Tool {
                        id: str_field(block, "id"),
                        name: str_field(block, "name"),
                        json: String::new(),
                    },
                    _ => return,
                };
                self.blocks.insert(index, started);
            }
            Some("content_block_delta") => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(delta) = event.get("delta") else {
                    return;
                };
                match (
                    self.blocks.get_mut(&index),
                    delta.get("type").and_then(Value::as_str),
                ) {
                    (Some(Block::Text(text)), Some("text_delta")) => {
                        text.push_str(delta.get("text").and_then(Value::as_str).unwrap_or(""))
                    }
                    (Some(Block::Thinking(text)), Some("thinking_delta")) => {
                        text.push_str(delta.get("thinking").and_then(Value::as_str).unwrap_or(""))
                    }
                    (Some(Block::Tool { json, .. }), Some("input_json_delta")) => json.push_str(
                        delta
                            .get("partial_json")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    ),
                    _ => {}
                }
            }
            Some("message_delta") => {
                if let Some(usage) = event.get("usage") {
                    self.usage = Some(usage.clone());
                }
            }
            Some("error") => {
                self.error = Some(
                    event
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("The model returned an error")
                        .to_string(),
                )
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn text(turn: &Turn, index: usize) -> &str {
        match &turn.parts[index] {
            Part::Text { text } => text,
            other => panic!("not text: {other:?}"),
        }
    }

    #[test]
    fn rebuilds_a_conversation_with_tools_and_images() {
        let media = Media::new(None);
        let request = json!({
            "tools": [{"name": "Read"}],
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "<system-reminder>noise</system-reminder>"},
                    {"type": "text", "text": "Fix the title"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGVsbG8="}},
                ]},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "Looking."},
                    {"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "/a/deck.html"}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "<h1>Old</h1>"},
                ]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "t2", "name": "Edit", "input": {"file_path": "/a/deck.html"}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t2", "content": "failed", "is_error": true},
                ]},
            ]
        });
        let turns = turns(&request, &media);
        // Tool results are not turns of their own, and the two assistant
        // messages around them stay separate because the person's message
        // between them had nothing to show.
        assert_eq!(turns.len(), 2, "{turns:#?}");
        assert_eq!(turns[0].role, Role::User);
        assert_eq!(text(&turns[0], 0), "Fix the title");
        assert!(matches!(turns[0].parts[1], Part::Image { .. }));
        assert_eq!(turns[1].parts.len(), 3);
        let Part::Tool(read) = &turns[1].parts[1] else {
            panic!()
        };
        assert_eq!(read.kind, ToolKind::Read);
        assert_eq!(read.summary, "/a/deck.html");
        assert_eq!(read.output.as_ref().unwrap().text, "<h1>Old</h1>");
        let Part::Tool(edit) = &turns[1].parts[2] else {
            panic!()
        };
        assert!(edit.output.as_ref().unwrap().error);
    }

    #[test]
    fn slash_commands_and_compaction_are_events_not_messages() {
        let media = Media::new(None);
        let request = json!({
            "tools": [{"name": "Read"}],
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "<command-name>/usage</command-name>\n<command-args></command-args>"},
                    {"type": "text", "text": "## Usage\n\nA table of numbers."},
                    {"type": "text", "text": "And then I wrote this"},
                ]},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": "This session is being continued from a previous conversation that ran out of context. Summary: we built a deck."},
                {"role": "user", "content": [{"type": "text", "text": "Caveat: The messages below were generated by the user while running local commands. DO NOT respond."}]},
                {"role": "user", "content": [{"type": "text", "text": "<command-name>/context</command-name>\n<command-message>context</command-message>\n<command-args></command-args>"}]},
                {"role": "user", "content": [{"type": "text", "text": "<local-command-stdout>Context usage: 12%</local-command-stdout>"}]},
                {"role": "user", "content": "Now fix the title"},
                {"role": "assistant", "content": [{"type": "text", "text": "Done."}]},
                {"role": "user", "content": "[Request interrupted by user]"},
            ]
        });
        let turns = turns(&request, &media);
        let events: Vec<&Event> = turns
            .iter()
            .flat_map(|turn| &turn.parts)
            .filter_map(|part| match part {
                Part::Event(event) => Some(event),
                _ => None,
            })
            .collect();
        let kinds: Vec<EventKind> = events.iter().map(|event| event.kind).collect();
        assert_eq!(
            kinds,
            [
                EventKind::Command,
                EventKind::Compaction,
                EventKind::Command,
                EventKind::Interrupted
            ]
        );
        // What a command prints comes as the next block, without tags.
        assert_eq!(events[0].title, "/usage");
        assert!(events[0].detail.starts_with("## Usage"));
        assert!(events[1].detail.contains("we built a deck"));
        assert_eq!(
            (events[2].title.as_str(), events[2].detail.as_str()),
            ("/context", "Context usage: 12%")
        );
        // The only thing the person said is a message.
        let said: Vec<&str> = turns
            .iter()
            .flat_map(|turn| &turn.parts)
            .filter_map(|part| match part {
                Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            said,
            ["And then I wrote this", "ok", "Now fix the title", "Done."]
        );
    }

    #[test]
    fn a_question_becomes_a_choice_with_its_answer() {
        let media = Media::new(None);
        let request = json!({
            "tools": [{"name": "AskUserQuestion"}],
            "messages": [
                {"role": "user", "content": "Pick a theme"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "q1", "name": "AskUserQuestion",
                    "input": {"questions": [{"header": "Theme", "question": "Which one?", "multiSelect": false,
                        "options": [{"label": "Dark", "description": "Dark slides", "preview": "┌──┐"}, {"label": "Light", "description": ""}]}]}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "q1", "content": "\"Which one?\"=\"Dark\""}]},
            ]
        });
        let turns = turns(&request, &media);
        let Part::Question(question) = &turns[1].parts[0] else {
            panic!("{:?}", turns[1].parts)
        };
        assert_eq!(question.items[0].options[0].label, "Dark");
        assert_eq!(question.items[0].options[0].description, "Dark slides");
        assert_eq!(question.items[0].options[0].preview, "┌──┐");
        assert_eq!(question.items[0].options[1].preview, "");
        assert_eq!(question.answer.as_deref(), Some("\"Which one?\"=\"Dark\""));
    }

    #[test]
    fn tells_the_main_conversation_from_side_requests() {
        let mut headers = HeaderMap::new();
        let main =
            json!({"tools": [{"name": "Read"}], "messages": [{"role": "user", "content": "hi"}]});
        assert_eq!(classify("v1/messages", &headers, &main), Kind::Main);
        let titles = json!({"messages": [{"role": "user", "content": "hi"}]});
        assert_eq!(classify("v1/messages", &headers, &titles), Kind::Other);
        let suggest = json!({"tools": [{"name": "Read"}], "messages": [{"role": "user", "content": "[SUGGESTION MODE: next]"}]});
        assert_eq!(classify("v1/messages", &headers, &suggest), Kind::Other);
        assert_eq!(
            classify("v1/messages/count_tokens", &headers, &main),
            Kind::Other
        );
        headers.insert("x-claude-code-agent-id", "abc".parse().unwrap());
        assert_eq!(
            classify("v1/messages", &headers, &main),
            Kind::Sub("abc".into())
        );
    }

    #[test]
    fn decodes_a_stream_split_anywhere() {
        let sse = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"model\":\"m1\",\"usage\":{\"input_tokens\":5}}}\n\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n\
data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t9\",\"name\":\"Bash\",\"input\":{}}}\n\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"ls\\\"\"}}\n\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"}\"}}\n\n";
        for size in [1, 7, 64, sse.len()] {
            let mut stream = Stream::default();
            for chunk in sse.as_bytes().chunks(size) {
                stream.feed(chunk);
            }
            let parts = stream.parts(&Media::new(None));
            assert_eq!(parts.len(), 2, "chunk size {size}");
            assert_eq!(
                parts[0],
                Part::Text {
                    text: "Hello".into()
                }
            );
            let Part::Tool(tool) = &parts[1] else {
                panic!()
            };
            assert_eq!((tool.kind, tool.summary.as_str()), (ToolKind::Shell, "ls"));
            assert_eq!(stream.model(), Some("m1"));
        }
    }
}
