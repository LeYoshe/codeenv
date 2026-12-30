//! The conversation format the page draws, the same for every agent. The
//! browser only knows this format.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub role: Role,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text {
        text: String,
    },
    /// The model's reasoning, when the agent shows it.
    Thinking {
        text: String,
    },
    Image {
        image: ImageRef,
    },
    Tool(Tool),
    /// The agent asks the person to choose.
    Question(Question),
    /// Something that happened in the session without being said: a slash
    /// command, a compaction of the history.
    Event(Event),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Command,
    Compaction,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub kind: EventKind,
    pub title: String,
    /// What the command printed, or the summary that replaced the history.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// A picture, stored in [`Media`] and fetched by the browser by `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageRef {
    pub id: String,
    pub mime: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Write,
    Edit,
    Shell,
    Search,
    Fetch,
    /// Hands work to another agent.
    Agent,
    Plan,
    Todo,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub id: String,
    pub kind: ToolKind,
    /// The agent's own name for the tool.
    pub name: String,
    /// One line: the file, the command, the query.
    pub summary: String,
    pub input: Value,
    /// Absent while the tool is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Output>,
    /// Set on a call sent to the page with its long texts cut (see
    /// [`Tool::limited`]): the size, in bytes, of what the call holds in all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<u64>,
}

/// A text longer than this many characters is not sent to the page whole.
const LONG: usize = 8_000;
/// What is kept of it: the first characters, and for an output the last ones too.
const HEAD: usize = 2_500;
const TAIL: usize = 1_500;

/// `text` cut to its start, and to its end when `tail` is set, if it is long.
fn shortened(text: &str, tail: bool) -> Option<String> {
    let count = text.chars().count();
    if count <= LONG {
        return None;
    }
    let head_end = text
        .char_indices()
        .nth(HEAD)
        .map_or(text.len(), |(at, _)| at);
    if !tail {
        return Some(format!(
            "{}\n… ({} more characters)",
            &text[..head_end],
            count - HEAD
        ));
    }
    let tail_start = text
        .char_indices()
        .nth(count - TAIL)
        .map_or(text.len(), |(at, _)| at);
    Some(format!(
        "{}\n… ({} characters not shown) …\n{}",
        &text[..head_end],
        count - HEAD - TAIL,
        &text[tail_start..]
    ))
}

/// Every long string in `value`, cut to its start. Whether any was cut.
fn shorten_strings(value: &mut Value) -> bool {
    match value {
        Value::String(text) => match shortened(text, false) {
            Some(short) => {
                *text = short;
                true
            }
            None => false,
        },
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |cut, item| shorten_strings(item) | cut),
        Value::Object(fields) => fields
            .values_mut()
            .fold(false, |cut, field| shorten_strings(field) | cut),
        _ => false,
    }
}

impl Tool {
    /// The call as the page gets it at first: the long texts of its input and
    /// its output are cut, and `truncated` says so. A call holds a whole file
    /// that was written, or the whole output of a command, which a
    /// conversation of thousands of calls cannot all send. The page asks for
    /// the call whole when the person wants to read it.
    pub fn limited(&self) -> Tool {
        let mut limited = self.clone();
        let mut cut = shorten_strings(&mut limited.input);
        if let Some(output) = limited.output.as_mut()
            && let Some(short) = shortened(&output.text, true)
        {
            output.text = short;
            cut = true;
        }
        if cut {
            limited.truncated = Some(
                self.input.to_string().len() as u64
                    + self
                        .output
                        .as_ref()
                        .map_or(0, |output| output.text.len() as u64),
            );
        }
        limited
    }
}

impl Part {
    pub fn limited(&self) -> Part {
        match self {
            Part::Tool(tool) => Part::Tool(tool.limited()),
            other => other.clone(),
        }
    }
}

impl Turn {
    /// The turn as the page gets it (see [`Tool::limited`]).
    pub fn limited(&self) -> Turn {
        Turn {
            role: self.role,
            parts: self.parts.iter().map(Part::limited).collect(),
        }
    }
}

/// `parts` as the page gets them (see [`Tool::limited`]).
pub fn limited_parts(parts: &[Part]) -> Vec<Part> {
    parts.iter().map(Part::limited).collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageRef>,
    #[serde(default)]
    pub error: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    /// Id of the tool call that asked.
    pub id: String,
    pub items: Vec<QuestionItem>,
    /// What the person answered, once they did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionItem {
    pub header: String,
    pub question: String,
    pub multiple: bool,
    pub options: Vec<QuestionOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
    /// What choosing it would give, drawn as monospace text (a mock-up).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preview: String,
}

/// Pictures seen in conversations. They arrive base64-encoded in every
/// request that repeats them, so they are kept once, by content.
pub struct Media {
    inner: Mutex<MediaInner>,
    /// Where pictures are also written, when conversations are kept.
    dir: Option<PathBuf>,
}

struct MediaInner {
    images: HashMap<String, (String, Vec<u8>)>,
    order: Vec<String>,
    bytes: usize,
}

/// Memory bound for all pictures. The oldest go first.
const MEDIA_LIMIT: usize = 256 << 20;

impl Media {
    pub fn new(dir: Option<PathBuf>) -> Self {
        if let Some(dir) = &dir {
            let _ = std::fs::create_dir_all(dir);
        }
        Self {
            inner: Mutex::new(MediaInner {
                images: HashMap::new(),
                order: Vec::new(),
                bytes: 0,
            }),
            dir,
        }
    }

    /// Stores a base64 picture and returns its reference. Returns `None` when
    /// the data is not base64 or the type is not a picture the browser may
    /// show.
    pub fn put_base64(&self, mime: &str, data: &str) -> Option<ImageRef> {
        let mime = allowed_mime(mime)?;
        let id: String = Sha256::digest(data.as_bytes())
            .iter()
            .take(12)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let mut inner = self.inner.lock().unwrap();
        if !inner.images.contains_key(&id) {
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .ok()?;
            if let Some(dir) = &self.dir {
                let _ = std::fs::write(dir.join(format!("{id}.{}", extension(mime))), &bytes);
            }
            inner.bytes += bytes.len();
            inner.order.push(id.clone());
            inner.images.insert(id.clone(), (mime.to_string(), bytes));
            while inner.bytes > MEDIA_LIMIT && inner.order.len() > 1 {
                let oldest = inner.order.remove(0);
                if let Some((_, bytes)) = inner.images.remove(&oldest) {
                    inner.bytes -= bytes.len();
                }
            }
        }
        Some(ImageRef {
            id,
            mime: mime.to_string(),
        })
    }

    pub fn get(&self, id: &str) -> Option<(String, Vec<u8>)> {
        if let Some(found) = self.inner.lock().unwrap().images.get(id) {
            return Some(found.clone());
        }
        // Not in memory (evicted, or from before a restart): the kept copy.
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let dir = self.dir.as_ref()?;
        ["png", "jpg", "gif", "webp"].iter().find_map(|extension| {
            let bytes = std::fs::read(dir.join(format!("{id}.{extension}"))).ok()?;
            Some((mime_of(extension).to_string(), bytes))
        })
    }
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

fn mime_of(extension: &str) -> &'static str {
    match extension {
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/png",
    }
}

/// Raster formats only: SVG can carry scripts.
fn allowed_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_tool() -> Tool {
        Tool {
            id: "t1".into(),
            kind: ToolKind::Write,
            name: "Write".into(),
            summary: "file.txt".into(),
            input: serde_json::json!({"file_path": "file.txt", "content": "é".repeat(20_000)}),
            output: Some(Output {
                text: format!("{}END", "x".repeat(30_000)),
                images: Vec::new(),
                error: false,
            }),
            truncated: None,
        }
    }

    #[test]
    fn long_texts_of_a_call_are_cut_and_the_call_says_so() {
        let tool = long_tool();
        let limited = tool.limited();
        let content = limited.input["content"].as_str().unwrap();
        assert!(content.chars().count() < 3_000, "the start only");
        assert!(content.ends_with("more characters)"));
        assert_eq!(limited.input["file_path"], "file.txt", "short texts stay");
        let output = &limited.output.as_ref().unwrap().text;
        assert!(output.chars().count() < 4_200);
        assert!(output.ends_with("END"), "an output keeps its end");
        assert!(output.contains("characters not shown"));
        assert_eq!(
            limited.truncated,
            Some(tool.input.to_string().len() as u64 + 30_003)
        );
        // The original is untouched, and a short call is sent as it is.
        assert_eq!(tool.output.as_ref().unwrap().text.len(), 30_003);
        let mut short = tool.clone();
        short.input = serde_json::json!({"command": "ls"});
        short.output = Some(Output {
            text: "ok".into(),
            images: Vec::new(),
            error: false,
        });
        assert_eq!(short.limited(), short);
    }

    #[test]
    fn pictures_are_stored_once_and_only_rasters() {
        let media = Media::new(None);
        let first = media.put_base64("image/png", "aGVsbG8=").unwrap();
        let again = media.put_base64("image/png", "aGVsbG8=").unwrap();
        assert_eq!(first, again);
        assert_eq!(media.get(&first.id).unwrap().1, b"hello");
        assert!(media.put_base64("image/svg+xml", "aGVsbG8=").is_none());
        assert!(media.put_base64("image/png", "not base64!").is_none());
    }

    #[test]
    fn kept_pictures_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("ce-media-{:x}", rand::random::<u32>()));
        let image = Media::new(Some(dir.clone()))
            .put_base64("image/jpeg", "aGVsbG8=")
            .unwrap();
        let (mime, bytes) = Media::new(Some(dir.clone())).get(&image.id).unwrap();
        assert_eq!(
            (mime.as_str(), bytes.as_slice()),
            ("image/jpeg", &b"hello"[..])
        );
        // Ids are hashes: nothing else is read from the folder.
        assert!(Media::new(Some(dir.clone())).get("../x").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
