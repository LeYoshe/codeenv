//! How a tool call of the agent is described in the conversation: a kind and
//! one line, or a question to the person.

use serde_json::Value;

use super::model::*;

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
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
        truncated: None,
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
