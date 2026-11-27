//! The conversation format shown by the chat view, the same for every agent.
//!
//! Each adapter (`anthropic.rs`, …) turns what its agent sends to the model
//! into these types. The browser only knows this format.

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
