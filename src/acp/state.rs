//! What an ACP session shows, built by reading in order the messages sent to
//! and received from the agent.
//!
//! The state is a function of the log kept by the daemon (`ptyd_pipe`): the
//! same records give the same state, live or replayed after the web server
//! restarted. Nothing here talks to the agent. `take_due` lists the messages
//! the session owes it (the opening exchange, refusals), and the other methods
//! build the messages for what the person does.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::Serialize;
use serde_json::{Value, json};

use super::menu::{Menu, MenuOption};
use super::model::{Event, EventKind, Media, Output, Part, Role, Tool, ToolKind, Turn};
use super::tools::tool_part;

mod v2;

use v2::Terminal;

/// What the agent is doing for the person: it says so itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Run {
    #[default]
    Idle,
    Running,
    /// Waiting for the person (a permission, a question).
    RequiresAction,
}

/// How a session opens with the agent: a new conversation, or one the agent
/// already has.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Opening {
    #[default]
    New,
    /// Take up an earlier conversation (`session/resume`), replaying it.
    Resume(String),
    /// Start from a copy of an earlier conversation (`session/fork`); the copy
    /// is then resumed, to replay it.
    Fork(String),
}

impl Opening {
    /// The form kept with the session: `resume:<id>`, `fork:<id>`, or empty.
    pub fn parse(text: &str) -> Self {
        match text.split_once(':') {
            Some(("resume", id)) if valid_session_id(id) => Self::Resume(id.into()),
            Some(("fork", id)) if valid_session_id(id) => Self::Fork(id.into()),
            _ => Self::New,
        }
    }

    pub fn encode(&self) -> String {
        match self {
            Self::New => String::new(),
            Self::Resume(id) => format!("resume:{id}"),
            Self::Fork(id) => format!("fork:{id}"),
        }
    }

    /// The session of the agent this one takes up, if any.
    pub fn source(&self) -> Option<&str> {
        match self {
            Self::New => None,
            Self::Resume(id) | Self::Fork(id) => Some(id),
        }
    }
}

/// A session id the agent gave, as it is kept and sent back: no spaces or
/// control characters, of a sane length.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// Where the opening exchange (`initialize`, then `session/new`, or
/// `session/resume` or `session/fork` for an earlier conversation) stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    NeedInitialize,
    Initializing,
    NeedSession,
    Opening,
    /// The agent wants a login before it opens a session: the next
    /// `authenticate` is owed.
    NeedAuth,
    Authenticating,
    /// The agent wants a login that only the person can make (a page to open,
    /// say): they choose a way, and the session opens after it.
    SignedOut,
    /// The provider settings of the configuration were sent; their answers
    /// come before the session opens.
    Configuring,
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
    /// `session/resume`: the answer opens the session (it was replayed before).
    ResumeSession,
    /// `session/fork`: the answer names the copy, which is then resumed.
    ForkSession,
    Authenticate,
    /// `providers/set`.
    Provider,
    /// `auth/login` asked by the person, in an open session.
    Login,
    /// `auth/logout` asked by the person.
    Logout,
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
            link: None,
            options: self
                .options
                .iter()
                .map(|option| MenuOption {
                    label: option.name.clone(),
                    detail: String::new(),
                    checked: None,
                    number: None,
                    selected: false,
                    text: false,
                })
                .collect(),
        }
    }
}

/// One question of a form the agent asks, as the person answers it.
#[derive(Debug, Clone, PartialEq)]
struct Field {
    key: String,
    header: String,
    question: String,
    multiple: bool,
    /// What the agent gets back, the label shown, and a description.
    options: Vec<(String, String, String)>,
    /// The field where the person writes an answer of their own.
    custom: Option<String>,
    /// The option to select along with it, when the agent has one for "none
    /// of these" (Codex does).
    other_value: Option<String>,
    /// The person writes the answer (a `string` field with no list of values).
    text: bool,
}

/// The agent asks the person to fill in a form (its questions to the person).
/// The fields are asked one after the other, and the form goes back at once.
#[derive(Debug, Clone, PartialEq)]
pub struct Elicitation {
    request: Value,
    fields: Vec<Field>,
    content: serde_json::Map<String, Value>,
    current: usize,
    /// The boxes ticked in the current field, when it takes several answers.
    ticked: Vec<bool>,
    answered: bool,
    /// For a page the agent asks the person to open (`mode: "url"`): the
    /// page, and the id the agent completes it with.
    url: Option<String>,
    id: Option<String>,
}

/// A setting of the session the agent lets the person choose, such as the
/// model or the effort: a list of values with the one in use.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    /// What the setting is about: `model`, `thought_level` (the effort), `mode`…
    pub category: String,
    pub current: String,
    pub choices: Vec<ConfigChoice>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigChoice {
    pub value: String,
    pub name: String,
    pub description: String,
}

impl ConfigOption {
    /// The settings of a session, from the `configOptions` the agent sends.
    /// Only lists of values (`select`) can be drawn; groups are flattened.
    fn parse_all(options: &Value) -> Vec<Self> {
        options
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|option| {
                let id = option["configId"].as_str()?;
                let choices: Vec<ConfigChoice> = option["options"]
                    .as_array()?
                    .iter()
                    .flat_map(|choice| match choice["options"].as_array() {
                        Some(group) => group.clone(),
                        None => vec![choice.clone()],
                    })
                    .filter_map(|choice| {
                        let value = choice["value"].as_str()?;
                        Some(ConfigChoice {
                            value: value.to_string(),
                            name: choice["name"].as_str().unwrap_or(value).to_string(),
                            description: str_of(&choice, "description").to_string(),
                        })
                    })
                    .collect();
                (!choices.is_empty()).then(|| Self {
                    id: id.to_string(),
                    name: str_of(option, "name").to_string(),
                    category: str_of(option, "category").to_string(),
                    current: option["currentValue"].as_str().unwrap_or("").to_string(),
                    choices,
                })
            })
            .collect()
    }
}

/// What the agent says about its account.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthStatus {
    pub signed_in: bool,
    /// The account shown to the person: its label, or its address.
    pub account: String,
}

/// A way to log in to the agent: environment methods are tried automatically,
/// and agent methods are offered to the person.
#[derive(Debug, Clone, PartialEq)]
struct AuthMethod {
    id: String,
    name: String,
    /// The variables the agent reads, for a method of the environment.
    vars: Vec<String>,
    env: bool,
    /// The agent logs in by itself when asked (`auth/login`): the person
    /// chooses it, as for ChatGPT with Codex.
    agent: bool,
    description: String,
    /// The method takes a secret the person types (an API key): the agent
    /// says so in its own `_meta`, under the id of the method.
    secret: bool,
}

impl AuthMethod {
    fn parse(method: &Value) -> Self {
        Self {
            // `methodId` in the protocol; older agents said `id`.
            id: method["methodId"]
                .as_str()
                .unwrap_or_else(|| str_of(method, "id"))
                .to_string(),
            name: str_of(method, "name").to_string(),
            description: str_of(method, "description").to_string(),
            agent: method["type"] == "agent",
            secret: method["type"] == "agent"
                && method["_meta"][method["methodId"].as_str().unwrap_or_default()].is_object(),
            vars: method["vars"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|var| var["name"].as_str().map(String::from))
                .collect(),
            env: method["type"] == "env_var",
        }
    }
}

/// A way to sign in, as the person is offered it.
pub struct LoginMethod<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    /// Takes a key the person types.
    pub secret: bool,
}

/// A page the agent sends the person to (`mode: "url"`), to sign in on.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    login: Option<u64>,
    pub url: String,
    pub message: String,
    id: Option<String>,
    /// The request of the agent that asks for it.
    request: Value,
    /// The person opened or copied it: the request is answered, and the page
    /// stays until the agent says it is done.
    pub answered: bool,
    /// The person gave the code the page shows.
    pub code_sent: bool,
    /// The code to type on the page, when the agent's words carry it.
    pub user_code: Option<String>,
}

/// The code of Codex's device login. The adapter has it only in its words
/// (`Sign in to ChatGPT and enter this code: ABCD-1234`), so this is specific
/// to it: another adapter's words give no code, and the message is shown whole.
fn codex_user_code(message: &str) -> Option<String> {
    let (_, code) = message.split_once("enter this code: ")?;
    code.split_whitespace().next().map(String::from)
}

/// The code a page shows, which the agent asks for in a form of one text field
/// while the person signs in.
#[derive(Clone, Debug, PartialEq)]
pub struct CodeForm {
    login: u64,
    request: Value,
    key: String,
    pub label: String,
    pub message: String,
}

/// The label of the option that lets the person write an answer.
pub const OTHER: &str = "Other";
const SUBMIT: &str = "Submit";

impl Elicitation {
    /// A form the client can show. Anything else is cancelled.
    fn parse(request: &Value, params: &Value) -> Option<Self> {
        if params["mode"] == "url" {
            // Only a web page: the person opens it, nothing else.
            let url = params["url"]
                .as_str()
                .filter(|url| url.starts_with("https://") || url.starts_with("http://"))?;
            let choice =
                |value: &str, label: &str| (value.to_string(), label.to_string(), String::new());
            return Some(Self {
                request: request.clone(),
                fields: vec![Field {
                    key: "action".into(),
                    header: "Open a page".into(),
                    question: str_of(params, "message").to_string(),
                    multiple: false,
                    options: vec![
                        choice("accept", "Open the page"),
                        choice("decline", "Cancel"),
                    ],
                    custom: None,
                    other_value: None,
                    text: false,
                }],
                content: serde_json::Map::new(),
                current: 0,
                ticked: vec![false; 2],
                answered: false,
                url: Some(url.to_string()),
                id: params["elicitationId"].as_str().map(String::from),
            });
        }
        if params["mode"] != "form" {
            return None;
        }
        let properties = params["requestedSchema"]["properties"].as_object()?;
        let mut keys: Vec<&String> = properties.keys().collect();
        let position = |key: &str| {
            key.rsplit('_')
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(usize::MAX)
        };
        keys.sort_by_key(|key| (position(key), key.to_string()));
        // Codex marks the text field of a question: the free answer, or a note.
        let notes: HashMap<&str, &String> = properties
            .iter()
            .filter(|(_, schema)| schema["_meta"]["codex"]["role"] == "user_note")
            .filter_map(|(key, schema)| {
                Some((schema["_meta"]["codex"]["questionId"].as_str()?, key))
            })
            .collect();
        let single = properties
            .iter()
            .filter(|(key, schema)| {
                !key.ends_with("_custom") && schema["_meta"]["codex"]["role"] != "user_note"
            })
            .count()
            == 1;
        let mut fields = Vec::new();
        for key in keys {
            let base = key.strip_suffix("_custom");
            if base.is_some_and(|base| properties.contains_key(base)) {
                continue;
            }
            let schema = &properties[key];
            if schema["_meta"]["codex"]["role"] == "user_note" {
                continue;
            }
            if schema["type"] == "string"
                && schema.get("oneOf").is_none()
                && schema.get("enum").is_none()
            {
                fields.push(Field {
                    key: key.clone(),
                    header: str_of(schema, "title").to_string(),
                    question: match schema["description"].as_str() {
                        Some(description) if !single => description.to_string(),
                        _ => str_of(params, "message").to_string(),
                    },
                    multiple: false,
                    options: Vec::new(),
                    custom: None,
                    other_value: None,
                    text: true,
                });
                continue;
            }
            let multiple = schema["type"] == "array";
            let choices = if multiple {
                &schema["items"]["anyOf"]
            } else {
                &schema["oneOf"]
            };
            let options: Vec<(String, String, String)> = choices
                .as_array()?
                .iter()
                .filter_map(|choice| {
                    let value = choice["const"].as_str()?;
                    let label = choice["title"].as_str().unwrap_or(value);
                    Some((
                        value.to_string(),
                        label.to_string(),
                        str_of(choice, "description").to_string(),
                    ))
                })
                .collect();
            if options.is_empty() {
                return None;
            }
            let mut options = options;
            let codex = schema["_meta"]["codex"].is_object();
            // Codex: the title is the question, and the last option is "none of
            // these", which goes with a note.
            let mut other_value = None;
            if codex && schema["_meta"]["codex"]["isOther"] == true && options.len() > 1 {
                other_value = options.pop().map(|(value, ..)| value);
            }
            let custom = if codex {
                notes.get(key.as_str()).map(|note| (*note).clone())
            } else {
                let custom = format!("{key}_custom");
                properties.contains_key(&custom).then_some(custom)
            };
            let (header, question) = if codex {
                (String::new(), str_of(schema, "title").to_string())
            } else {
                (
                    str_of(schema, "title").to_string(),
                    match schema["description"].as_str() {
                        Some(description) if !single => description.to_string(),
                        _ => str_of(params, "message").to_string(),
                    },
                )
            };
            fields.push(Field {
                key: key.clone(),
                header,
                question,
                multiple,
                options,
                custom,
                other_value,
                text: false,
            });
        }
        let first = fields.first()?;
        let ticked = vec![false; first.options.len()];
        Some(Self {
            request: request.clone(),
            fields,
            content: serde_json::Map::new(),
            current: 0,
            ticked,
            answered: false,
            url: None,
            id: None,
        })
    }

    /// The field being asked, as the browser draws any menu.
    pub fn menu(&self) -> Menu {
        let field = &self.fields[self.current];
        let mut options: Vec<MenuOption> = field
            .options
            .iter()
            .enumerate()
            .map(|(index, (_, label, description))| MenuOption {
                label: label.clone(),
                detail: description.clone(),
                checked: field.multiple.then(|| self.ticked[index]),
                number: None,
                selected: false,
                text: false,
            })
            .collect();
        let extra = |label: &str| MenuOption {
            label: label.into(),
            detail: String::new(),
            checked: None,
            number: None,
            selected: false,
            text: false,
        };
        if field.multiple {
            options.push(extra(SUBMIT));
        } else if field.text {
            options.push(MenuOption {
                text: true,
                ..extra(if field.header.is_empty() {
                    "Your answer"
                } else {
                    &field.header
                })
            });
        } else if field.custom.is_some() {
            options.push(extra(OTHER));
        }
        Menu {
            needs_enter: false,
            multiple: field.multiple,
            title: field.header.clone(),
            body: String::new(),
            question: field.question.clone(),
            options,
            link: self.url.clone(),
        }
    }

    /// Settles the current field with `value` and moves to the next. The
    /// reply, once there is no field left.
    fn settle(&mut self, key: &str, value: Value) -> Option<Value> {
        if self.url.is_some() {
            // A page to open: the answer is the action, nothing else.
            self.answered = true;
            return Some(json!({
                "jsonrpc": "2.0", "id": self.request, "result": {"action": value}
            }));
        }
        self.content.insert(key.to_string(), value);
        self.current += 1;
        match self.fields.get(self.current) {
            Some(next) => {
                self.ticked = vec![false; next.options.len()];
                None
            }
            None => {
                self.answered = true;
                Some(json!({
                    "jsonrpc": "2.0", "id": self.request,
                    "result": {"action": "accept", "content": self.content}
                }))
            }
        }
    }

    fn choose(&mut self, index: usize) -> Option<Vec<Value>> {
        let field = self.fields.get(self.current)?.clone();
        if field.multiple && index == field.options.len() {
            return Some(self.submit());
        }
        let (value, ..) = field.options.get(index)?;
        if field.multiple {
            self.ticked[index] = !self.ticked[index];
            return Some(Vec::new());
        }
        Some(self.settle(&field.key, json!(value)).into_iter().collect())
    }

    /// Free text, either a field of its own or an alternative to the choices.
    fn other(&mut self, index: usize, text: &str) -> Option<Vec<Value>> {
        let field = self.fields.get(self.current)?.clone();
        if field.text {
            if index != 0 || text.trim().is_empty() {
                return None;
            }
            return Some(
                self.settle(&field.key, json!(text.trim()))
                    .into_iter()
                    .collect(),
            );
        }
        let custom = field.custom.as_ref()?;
        if field.multiple || index != field.options.len() || text.trim().is_empty() {
            return None;
        }
        if let Some(value) = &field.other_value {
            self.content.insert(field.key.clone(), json!(value));
        }
        Some(
            self.settle(custom, json!(text.trim()))
                .into_iter()
                .collect(),
        )
    }

    fn submit(&mut self) -> Vec<Value> {
        let Some(field) = self.fields.get(self.current).cloned() else {
            return Vec::new();
        };
        if !field.multiple {
            return Vec::new();
        }
        let picks: Vec<&String> = field
            .options
            .iter()
            .zip(&self.ticked)
            .filter(|(_, ticked)| **ticked)
            .map(|((value, ..), _)| value)
            .collect();
        self.settle(&field.key, json!(picks)).into_iter().collect()
    }
}

/// Where the work of a helper agent (a sub-agent) stands. The helper is a
/// session of its own, which reports its work.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Helper {
    /// What the call that started it says it is for.
    title: String,
    prompt: String,
    /// The parent lists it as working in the background.
    background: bool,
    parts: Vec<Part>,
    message_id: Option<String>,
    running: bool,
    /// An idle helper can still be waiting for its own background commands.
    background_terminals: HashSet<String>,
    /// Or for helpers of its own that work in the background.
    background_helpers: HashSet<String>,
    /// What it handed back, which becomes the result of the call.
    report: Option<String>,
    /// The agent lets the person stop it.
    pub cancelable: bool,
    /// The version of the state at its last change.
    pub rev: u64,
}

/// The steps of a helper the browser gets: the last ones. A helper can work for
/// a long time, and its whole work is one turn that goes again at each change;
/// the conversation has its own, larger window of turns.
const HELPER_PARTS: usize = 30;

/// The most steps one request for earlier steps of a helper gets.
const MAX_HELPER_RANGE: usize = 60;

/// The characters of a helper's prompt that come with its header.
const HEADER_PROMPT: usize = 200;

impl Helper {
    fn working(&self) -> bool {
        self.running || !self.background_terminals.is_empty() || !self.background_helpers.is_empty()
    }

    /// The steps from `from` to before `to`, at most [`MAX_HELPER_RANGE`] of them,
    /// for a page that scrolls up to what [`Helper::view`] leaves out.
    pub fn steps(&self, from: usize, to: usize) -> (usize, Vec<Part>) {
        let from = from.min(self.parts.len());
        let to = to
            .clamp(from, self.parts.len())
            .min(from + MAX_HELPER_RANGE);
        (from, super::model::limited_parts(&self.parts[from..to]))
    }

    /// What the browser needs of a helper it does not show: what it is and
    /// whether it works. The start of its prompt lets the page tell which call
    /// started it.
    pub fn header(&self) -> Value {
        let prompt: String = self.prompt.chars().take(HEADER_PROMPT).collect();
        json!({
            "title": self.title, "prompt": prompt, "working": self.working(),
            "background": self.background, "cancelable": self.cancelable,
        })
    }

    /// As the browser draws a helper: the prompt, then what it did.
    pub fn view(&self) -> Value {
        let prompt = Turn {
            role: Role::User,
            parts: vec![Part::Text {
                text: self.prompt.clone(),
            }],
        };
        // The long texts of its calls are cut, as in a conversation.
        let omitted = self.parts.len().saturating_sub(HELPER_PARTS);
        let parts = super::model::limited_parts(&self.parts[omitted..]);
        let work = Turn {
            role: Role::Assistant,
            parts: parts.clone(),
        };
        let (turns, draft) = if self.working() {
            (vec![prompt], parts)
        } else if self.parts.is_empty() {
            (vec![prompt], Vec::new())
        } else {
            (vec![prompt, work], Vec::new())
        };
        let mut view = self.header();
        view["turns"] = json!(turns);
        view["draft"] = json!(draft);
        view["omitted"] = json!(omitted);
        view
    }
}

/// How full the context is and what the session has cost, when the agent says.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub used: Option<u64>,
    pub size: Option<u64>,
    pub cost: Option<Value>,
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
    pub elicitation: Option<Elicitation>,
    permissions: VecDeque<Permission>,
    elicitations: VecDeque<Elicitation>,
    /// Helper agents by the id of the tool call that started them.
    pub helpers: HashMap<String, Helper>,
    pub commands: Vec<Value>,
    /// The MCP servers the configuration gives the session, in the form of the
    /// protocol. Set by the session before it takes what is due.
    pub servers: Vec<Value>,
    /// Whether the agent is signed in, and as whom, as it last said
    /// (`auth/status_update`).
    pub auth: Option<AuthStatus>,
    /// The page the person was sent to and the agent still waits for, with
    /// its instructions (a code to enter). It stays visible until the agent
    /// says it is done (`elicitation/complete`).
    pub page: Option<Page>,
    pub code: Option<CodeForm>,
    /// Why the last login of the person failed, until they are signed in.
    pub login_error: Option<String>,
    /// The `providers/set` requests of the configuration (their params).
    pub providers: Vec<Value>,
    /// Whether the agent has `providers`, and whether the requests were made.
    providers_supported: bool,
    providers_sent: bool,
    /// The kinds of MCP server (`stdio`, `http`) the agent said it accepts.
    mcp_kinds: Vec<&'static str>,
    pub modes: Vec<Mode>,
    pub mode: Option<String>,
    /// Bumped by every record, so a view knows something changed.
    pub version: u64,
    /// The version of the state at the last change of each turn, so a view
    /// sends only the turns that changed.
    turn_revs: Vec<u64>,
    next_id: u64,
    sent: HashMap<u64, Sent>,
    /// Requests of the agent we do not serve; each gets an error reply.
    refuse: Vec<Value>,
    /// Forms we cannot show; each gets a cancelled reply.
    cancel: Vec<Value>,
    /// Last mode requested in the log, including choices made while unlocked.
    pub(super) requested_mode: Option<String>,
    /// The settings the person may choose (model, effort…), as the agent
    /// last reported them.
    pub config: Vec<ConfigOption>,
    /// Whether the agent works, as its last `state_update` said.
    run: Run,
    /// The work that goes on in the background, as listed by the
    /// agent (terminals, helpers).
    background: Vec<Value>,
    /// The terminals the agent has listed as working in the background, in
    /// the order it listed them. They stay known after they end.
    terminal_history: Vec<String>,
    /// The terminals the agent reports.
    terminals: HashMap<String, Terminal>,
    /// The terminal of a tool call, by the id of the call.
    tool_terminals: HashMap<String, String>,
    /// The calls that run in a terminal, by the id of the terminal: a command
    /// prints in many pieces, and each finds its calls here.
    terminal_tools: HashMap<String, Vec<String>>,
    /// The helper a call belongs to, by the id of the call, so that finding it
    /// does not go through the whole conversation.
    tool_owners: HashMap<String, String>,
    /// The ids of the calls the conversation has, so that a new call is not
    /// looked for through the whole conversation first.
    calls: HashSet<String>,
    /// Messages of ours the agent has not echoed yet.
    echoes: usize,
    /// The messages of the person already shown, and the last
    /// message of someone else being written.
    echoed: HashSet<String>,
    foreign_message: Option<String>,
    /// The id of the message the draft is being written from.
    draft_message: Option<String>,
    /// The model and the effort of the configuration have been asked for.
    defaults_asked: bool,
    /// The copy `session/fork` made, until it is resumed.
    forked: Option<String>,
    /// How the agent says it can be logged in, from `initialize`.
    auth_methods: Vec<AuthMethod>,
    /// `authenticate` requests made so far, one per method tried in order.
    auth_attempts: usize,
    /// The agent refused to open the session before a login (`-32000`).
    login_required: bool,
    /// An `authenticate` was accepted.
    authenticated: bool,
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
            elicitation: None,
            permissions: VecDeque::new(),
            elicitations: VecDeque::new(),
            helpers: HashMap::new(),
            commands: Vec::new(),
            servers: Vec::new(),
            auth: None,
            page: None,
            code: None,
            login_error: None,
            providers: Vec::new(),
            providers_supported: false,
            providers_sent: false,
            mcp_kinds: Vec::new(),
            modes: Vec::new(),
            mode: None,
            version: 0,
            turn_revs: Vec::new(),
            next_id: 1,
            sent: HashMap::new(),
            refuse: Vec::new(),
            cancel: Vec::new(),
            requested_mode: None,
            config: Vec::new(),
            run: Run::Idle,
            background: Vec::new(),
            terminal_history: Vec::new(),
            terminals: HashMap::new(),
            tool_terminals: HashMap::new(),
            terminal_tools: HashMap::new(),
            tool_owners: HashMap::new(),
            calls: HashSet::new(),
            echoes: 0,
            echoed: HashSet::new(),
            foreign_message: None,
            draft_message: None,
            defaults_asked: false,
            forked: None,
            auth_methods: Vec::new(),
            auth_attempts: 0,
            login_required: false,
            authenticated: false,
        }
    }
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

impl State {
    pub fn contains_media(&self, media: &str) -> bool {
        self.turns
            .iter()
            .flat_map(|turn| &turn.parts)
            .chain(&self.draft)
            .chain(self.helpers.values().flat_map(|helper| &helper.parts))
            .any(|part| match part {
                Part::Image { image } => image.id == media,
                Part::Tool(tool) => tool
                    .output
                    .as_ref()
                    .is_some_and(|output| output.images.iter().any(|image| image.id == media)),
                _ => false,
            })
    }

    /// The agent replays an earlier conversation before it answers the
    /// request that takes it up: until then the conversation is not whole.
    pub fn replaying(&self) -> bool {
        self.phase == Phase::Opening
            && self
                .sent
                .values()
                .any(|kind| matches!(kind, Sent::ResumeSession))
    }

    pub fn working(&self) -> bool {
        self.run != Run::Idle
    }

    pub fn menu(&self) -> Option<Menu> {
        if let Some(form) = self.elicitation.as_ref().filter(|form| !form.answered) {
            return Some(form.menu());
        }
        self.permission
            .as_ref()
            .filter(|permission| !permission.answered)
            .map(Permission::menu)
    }

    /// What the agent says about its login (`auth/status_update`, or the
    /// answer to `auth/status`).
    fn auth_status(&mut self, params: &Value) {
        // `unknown` says nothing: keep what was known.
        if !matches!(
            params["state"].as_str(),
            Some("authenticated" | "unauthenticated")
        ) {
            return;
        }
        let account = params["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|account| account["active"] == true)
            .map(|account| {
                let label = str_of(account, "label");
                if label.is_empty() {
                    str_of(account, "email")
                } else {
                    label
                }
            })
            .unwrap_or("");
        self.end_sign_in();
        if params["state"] == "authenticated" {
            self.login_error = None;
        }
        self.auth = Some(AuthStatus {
            signed_in: params["state"] == "authenticated",
            account: account.to_string(),
        });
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
            (Some("auth/status_update"), None) => self.auth_status(&message["params"]),
            // The agent stops waiting for something it asked.
            (Some("$/cancel_request"), None) => {
                let id = &message["params"]["requestId"];
                if self.page.as_ref().is_some_and(|page| &page.request == id) {
                    self.page = None;
                }
                if self.code.as_ref().is_some_and(|code| &code.request == id) {
                    self.code = None;
                }
            }
            // The agent finished what it asked the person to do on a page.
            (Some("elicitation/complete"), None) => {
                let id = message["params"]["elicitationId"].as_str();
                if self
                    .page
                    .as_ref()
                    .is_some_and(|page| id.is_none() || page.id.as_deref() == id)
                {
                    self.end_sign_in();
                }
                self.elicitations
                    .retain(|form| id.is_none() || form.id.as_deref() != id);
                if self
                    .elicitation
                    .as_ref()
                    .is_some_and(|form| id.is_some() && form.id.as_deref() == id)
                {
                    self.elicitation = self.elicitations.pop_front();
                }
            }
            (Some("session/update"), None) => self.updated_v2(
                str_of(&message["params"], "sessionId"),
                &message["params"]["update"],
                media,
            ),
            _ => {}
        }
    }

    /// The agent's answer to one of our requests.
    fn answered(&mut self, id: &Value, message: &Value) {
        let Some(id) = id.as_u64() else { return };
        let Some(kind) = self.sent.remove(&id) else {
            return;
        };
        let failure = message.get("error").map(error_text);
        let auth_required = message["error"]["code"] == -32000;
        let result = &message["result"];
        match kind {
            Sent::Initialize => match failure {
                // Only protocol 2 is followed.
                None if result["protocolVersion"] != 2 => self
                    .fail("This agent does not speak ACP protocol 2: update its adapter.".into()),
                None => {
                    self.auth_methods = result["authMethods"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(AuthMethod::parse)
                        .collect();
                    self.providers_supported = result["capabilities"]["providers"].is_object();
                    // What kinds of MCP server the agent can be given.
                    let mcp = &result["capabilities"]["session"]["mcp"];
                    self.mcp_kinds = ["stdio", "http"]
                        .into_iter()
                        .filter(|kind| mcp[kind].is_object())
                        .collect();
                    self.phase = Phase::NeedSession;
                }
                Some(text) => self.fail(text),
            },
            Sent::ResumeSession => match failure {
                None => {
                    // The history came as updates before this answer.
                    self.config = ConfigOption::parse_all(&result["configOptions"]);
                    self.model = current_model(result);
                    self.modes_from_config();
                    self.set_commands(&result["availableCommands"]);
                    self.opened();
                    self.phase = Phase::Ready;
                }
                Some(_) if auth_required && !self.authenticated => self.next_login_or_fail(),
                Some(text) => self.fail(format!("The conversation could not be resumed: {text}")),
            },
            Sent::ForkSession => match failure {
                None => {
                    self.forked = Some(str_of(result, "sessionId").to_string());
                    self.phase = Phase::NeedSession;
                }
                Some(_) if auth_required && !self.authenticated => self.next_login_or_fail(),
                Some(text) => self.fail(format!("The conversation could not be forked: {text}")),
            },
            Sent::Provider => match failure {
                None => {
                    if self.phase == Phase::Configuring
                        && !self.sent.values().any(|kind| *kind == Sent::Provider)
                    {
                        self.phase = Phase::NeedSession;
                    }
                }
                Some(text) => self.fail(format!("The agent refused a provider setting: {text}")),
            },
            Sent::Login => match failure {
                None if self.phase == Phase::Authenticating => {
                    // Signed in before the session: it opens now.
                    self.authenticated = true;
                    self.notice = None;
                    self.end_login(id);
                    self.login_error = None;
                    self.phase = Phase::NeedSession;
                }
                None => {}
                // The person gave up: not an error.
                Some(_) if message["error"]["code"] == -32800 => {
                    self.end_login(id);
                    if self.phase == Phase::Authenticating
                        && !self.sent.values().any(|kind| *kind == Sent::Login)
                    {
                        self.phase = Phase::SignedOut;
                    }
                }
                // A login that ends once the session is open (signed in
                // elsewhere, or the person cancelled the page) is not news.
                Some(_) if !self.signed_out() => {
                    self.end_login(id);
                }
                Some(text) => {
                    self.end_login(id);
                    // Another login may still be waiting for the person.
                    if self.sent.values().any(|kind| *kind == Sent::Login) {
                        return;
                    }
                    self.login_error = Some(text);
                    if self.phase == Phase::Authenticating {
                        self.phase = Phase::SignedOut;
                    }
                }
            },
            Sent::Authenticate => match failure {
                None => {
                    self.authenticated = true;
                    self.phase = Phase::NeedSession;
                }
                Some(_) => self.next_login_or_fail(),
            },
            Sent::NewSession => match failure {
                None => {
                    self.session_id = Some(str_of(result, "sessionId").to_string());
                    self.config = ConfigOption::parse_all(&result["configOptions"]);
                    self.model = current_model(result);
                    self.modes_from_config();
                    self.set_commands(&result["availableCommands"]);
                    self.opened();
                    self.phase = Phase::Ready;
                }
                // The agent asks for a login (code -32000): try the ways it
                // offers that read the environment, in order.
                Some(_) if auth_required && !self.authenticated => self.next_login_or_fail(),
                Some(text) => self.fail(text),
            },
            Sent::Logout => match failure {
                Some(text) => self.notice = Some(text),
                // The agent says the same in a status update, when it knows.
                None => {
                    self.end_sign_in();
                    self.login_error = None;
                    self.auth = Some(AuthStatus {
                        signed_in: false,
                        account: String::new(),
                    });
                }
            },
            Sent::Other => {
                if let Some(text) = failure {
                    self.notice = Some(text);
                } else if result["configOptions"].is_array() {
                    // The answer to a change of setting: all of them, as now.
                    self.config = ConfigOption::parse_all(&result["configOptions"]);
                    self.follow_config(&result["configOptions"]);
                    self.modes_from_config();
                }
            }
            // The answer only says the message was taken. The work, and its
            // end, come as `state_update`s.
            Sent::Prompt => self.notice = failure,
        }
    }

    /// The mode is a setting like the others.
    fn modes_from_config(&mut self) {
        if let Some(option) = self.config.iter().find(|option| option.category == "mode") {
            self.modes = option
                .choices
                .iter()
                .map(|choice| Mode {
                    id: choice.value.clone(),
                    name: choice.name.clone(),
                    description: choice.description.clone(),
                })
                .collect();
            self.mode = Some(option.current.clone());
        }
    }

    /// What the session shows of its settings: the mode and the model in use.
    fn follow_config(&mut self, options: &Value) {
        if let Some(mode) = config_value(options, "mode") {
            self.mode = Some(mode);
        }
        if let Some(model) = current_model(&json!({"configOptions": options})) {
            self.model = Some(model);
        }
    }

    /// The model and the effort the configuration starts the session with,
    /// asked once the session is open. The person may choose others after.
    /// A value is the agent's own value or its name for it; one the agent
    /// does not offer leaves its default.
    pub fn take_defaults(&mut self, model: &str, effort: &str) -> Vec<Value> {
        if self.phase != Phase::Ready || self.defaults_asked {
            return Vec::new();
        }
        self.defaults_asked = true;
        let mut due = Vec::new();
        for (category, wanted) in [("model", model), ("thought_level", effort)] {
            if wanted.is_empty() {
                continue;
            }
            let found = self
                .config
                .iter()
                .find(|option| option.category == category)
                .and_then(|option| {
                    let choice = option.choices.iter().find(|choice| {
                        choice.value == wanted || choice.name.eq_ignore_ascii_case(wanted)
                    })?;
                    (option.current != choice.value)
                        .then(|| (option.id.clone(), choice.value.clone()))
                });
            if let Some((id, value)) = found {
                due.extend(self.set_config(&id, &value));
            }
        }
        due
    }

    /// The person chose a value for one of the settings.
    pub fn set_config(&mut self, id: &str, value: &str) -> Option<Value> {
        let session = self.session_id.clone()?;
        let known = self.config.iter().any(|option| {
            option.id == id && option.choices.iter().any(|choice| choice.value == value)
        });
        if self.phase != Phase::Ready || !known {
            return None;
        }
        let request = self.allocate(Sent::Other);
        Some(json!({
            "jsonrpc": "2.0", "id": request, "method": "session/set_config_option",
            // These settings are all lists of ids.
            "params": {"sessionId": session, "configId": id, "type": "id", "value": value}
        }))
    }

    /// The next way to log in, or the end of the session with what to do.
    fn next_login_or_fail(&mut self) {
        self.login_required = true;
        let tried = self.auth_attempts;
        if self.auth_methods.iter().filter(|method| method.env).count() > tried {
            self.phase = Phase::NeedAuth;
            return;
        }
        let vars: Vec<&str> = self
            .auth_methods
            .iter()
            .flat_map(|method| method.vars.iter().map(String::as_str))
            .collect();
        let others: Vec<&str> = self
            .auth_methods
            .iter()
            .filter(|method| !method.env)
            .map(|method| method.name.as_str())
            .collect();
        // A way the person can choose, which the agent runs.
        if self.auth_methods.iter().any(|method| method.agent) {
            self.notice = Some("Sign in to start the agent.".into());
            self.phase = Phase::SignedOut;
            return;
        }
        let mut text = String::from("The agent needs a login before it can start.");
        if !vars.is_empty() {
            text.push_str(&format!(
                " Set {} in the environment of its command.",
                vars.join(" or ")
            ));
        }
        if !others.is_empty() {
            text.push_str(&format!(
                " Or log in on the machine with the agent's own tools ({}).",
                others.join(", ")
            ));
        }
        self.fail(text);
    }

    fn fail(&mut self, text: String) {
        self.phase = Phase::Failed;
        self.notice = Some(text);
    }

    /// A request from the agent. Permission is the one we serve.
    fn requested(&mut self, id: &Value, method: &str, message: &Value) {
        if method == "elicitation/create" {
            let params = &message["params"];
            if let Some(login) = self.sign_in_request(params)
                && self.sign_in_prompt(id, params, login)
            {
                return;
            }
            match Elicitation::parse(id, &message["params"]) {
                Some(form) if self.elicitation.is_none() => self.elicitation = Some(form),
                Some(form) => self.elicitations.push_back(form),
                None => self.cancel.push(id.clone()),
            }
            return;
        }
        if method != "session/request_permission" {
            self.refuse.push(id.clone());
            return;
        }
        let params = &message["params"];
        // `subject` says what the request is about.
        let command_call;
        let call = match params["subject"]["type"].as_str() {
            Some("tool_call") => &params["subject"]["toolCall"],
            Some("command") => {
                command_call = json!({
                    "name": "Command", "title": params["title"],
                    "rawInput": {"command": params["subject"]["command"]},
                });
                &command_call
            }
            _ => &Value::Null,
        };
        // The call may be named by its id alone: what it does is in the call.
        let known;
        let call = match call["toolCallId"]
            .as_str()
            .and_then(|id| self.find_tool(id))
        {
            Some(tool) if call["rawInput"].is_null() => {
                let mut detail = call.clone();
                detail["rawInput"] = tool.input.clone();
                if detail["name"].is_null() {
                    detail["name"] = json!(tool.name);
                }
                if detail["title"].is_null() {
                    detail["title"] = json!(tool.summary);
                }
                known = detail;
                &known
            }
            _ => call,
        };
        let input = &call["rawInput"];
        let mut body = ["command", "file_path", "path", "url", "pattern", "query"]
            .iter()
            .find_map(|key| input.get(*key).and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        if body.is_empty() {
            body = str_of(call, "title").to_string();
        }
        // What the call would do: a plan to approve, the change of a file.
        let detail = permission_detail(call);
        if !detail.is_empty() {
            body.push_str("\n\n");
            body.push_str(&detail);
        }
        let tool = call["name"].as_str();
        let title = match tool {
            Some("ExitPlanMode") => "Ready to code?".to_string(),
            Some(tool) => format!("Allow {tool}?"),
            None => match str_of(params, "title") {
                "" => "Your permission is needed".to_string(),
                title => title.to_string(),
            },
        };
        let permission = Permission {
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
        };
        if self.permission.is_none() {
            self.permission = Some(permission);
        } else {
            self.permissions.push_back(permission);
        }
    }

    /// A message we sent, as the log shows it.
    fn sent_message(&mut self, message: &Value, media: &Media) {
        let id = message.get("id");
        match (message.get("method").and_then(Value::as_str), id) {
            // The person gave up a login.
            (Some("$/cancel_request"), None) => {
                let number = message["params"]["requestId"].as_u64();
                if let Some(number) =
                    number.filter(|number| self.sent.get(number) == Some(&Sent::Login))
                {
                    self.end_login(number);
                }
            }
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
                    "session/resume" => {
                        self.sent.insert(number, Sent::ResumeSession);
                        self.phase = Phase::Opening;
                        // The updates that replay the history name the session
                        // before the answer comes.
                        self.session_id = Some(str_of(&message["params"], "sessionId").to_string());
                        // The conversation keeps the model and the effort it had.
                        self.defaults_asked = true;
                    }
                    "session/fork" => {
                        self.sent.insert(number, Sent::ForkSession);
                        self.phase = Phase::Opening;
                        self.defaults_asked = true;
                    }
                    "providers/set" => {
                        self.sent.insert(number, Sent::Provider);
                        self.providers_sent = true;
                        if self.phase != Phase::Failed {
                            self.phase = Phase::Configuring;
                        }
                    }
                    // The person signing in, in a session that is open.
                    "auth/logout" => {
                        self.sent.insert(number, Sent::Logout);
                    }
                    "auth/login"
                        if self.auth_methods.iter().any(|known| {
                            known.agent && known.id == str_of(&message["params"], "methodId")
                        }) =>
                    {
                        // A retry can start in another tab before the first
                        // login finishes. Never pair its page with the old form.
                        if let Some(page) = self.page.take().filter(|page| !page.answered) {
                            self.cancel.push(page.request);
                        }
                        if let Some(code) = self.code.take() {
                            self.cancel.push(code.request);
                        }
                        self.sent.insert(number, Sent::Login);
                        self.login_error = None;
                        if self.phase == Phase::SignedOut {
                            self.phase = Phase::Authenticating;
                        }
                    }
                    "auth/login" => {
                        self.sent.insert(number, Sent::Authenticate);
                        self.auth_attempts += 1;
                        self.phase = Phase::Authenticating;
                    }
                    "session/set_config_option" => {
                        self.defaults_asked = true;
                        let id = str_of(&message["params"], "configId");
                        if self
                            .config
                            .iter()
                            .any(|option| option.id == id && option.category == "mode")
                        {
                            self.requested_mode =
                                Some(str_of(&message["params"], "value").to_owned());
                        }
                        self.sent.insert(number, Sent::Other);
                    }
                    "terminal/cancel" => {
                        self.sent.insert(number, Sent::Other);
                    }
                    "session/prompt" => {
                        self.sent.insert(number, Sent::Prompt);
                        // The agent echoes it: shown once.
                        self.echoes += 1;
                        self.draft_message = None;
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
                self.cancel.retain(|pending| pending != id);
                let action = &message["result"]["action"];
                if self.page.as_ref().is_some_and(|page| &page.request == id) {
                    if *action == "accept" {
                        if let Some(page) = self.page.as_mut() {
                            page.answered = true;
                        }
                    } else {
                        self.page = None;
                    }
                }
                if self.code.as_ref().is_some_and(|code| &code.request == id) {
                    self.code = None;
                    if let Some(page) = self.page.as_mut().filter(|_| *action == "accept") {
                        page.code_sent = true;
                    }
                }
                if let Some(form) = self.elicitation.as_ref().filter(|form| &form.request == id) {
                    // The log tells it, so it is still there after a restart.
                    if let Some(url) = &form.url
                        && *action == "accept"
                        && self.displayed_login().is_none()
                    {
                        self.page = Some(Page {
                            login: None,
                            url: url.clone(),
                            message: form.fields[0].question.clone(),
                            id: form.id.clone(),
                            request: id.clone(),
                            answered: true,
                            code_sent: false,
                            user_code: None,
                        });
                    }
                    self.elicitation = self.elicitations.pop_front();
                }
                if self
                    .permission
                    .as_ref()
                    .is_some_and(|permission| &permission.request == id)
                {
                    self.permission = self.permissions.pop_front();
                }
            }
            _ => {}
        }
    }

    fn exited(&mut self, record: &Value) {
        self.flush_draft();
        self.sent.clear();
        self.permission = None;
        self.elicitation = None;
        self.end_sign_in();
        self.permissions.clear();
        self.elicitations.clear();
        self.stop_helpers();
        self.run = Run::Idle;
        self.background.clear();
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
        self.turn_revs.push(self.version);
    }

    /// The turns that changed after `version`, with their positions.
    pub fn turns_changed_since(&self, version: u64) -> Vec<usize> {
        self.turn_revs
            .iter()
            .enumerate()
            .filter(|(_, rev)| **rev > version)
            .map(|(index, _)| index)
            .collect()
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

    /// The `session/update` notifications that are the same in every session.
    fn updated(&mut self, update: &Value) {
        match str_of(update, "sessionUpdate") {
            "usage_update" => {
                self.usage.used = update["used"].as_u64().or(self.usage.used);
                self.usage.size = update["size"].as_u64().or(self.usage.size);
                if let Some(cost) = update.get("cost") {
                    self.usage.cost = Some(cost.clone());
                }
            }
            "config_option_update" => {
                let options = &update["configOptions"];
                self.config = ConfigOption::parse_all(options);
                self.follow_config(options);
                self.modes_from_config();
            }
            "session_info_update" => {
                if let Some(title) = update["title"].as_str() {
                    self.title = Some(title.to_string());
                }
            }
            // The end of a replayed history: nothing to do, the turns are there.
            "replay_complete" => {}
            "available_commands_update" => self.set_commands(&update["availableCommands"]),
            _ => {}
        }
    }

    /// The commands of the agent: with the answer that opens the session, and
    /// again whenever they change. Each list replaces the last.
    fn set_commands(&mut self, commands: &Value) {
        if let Some(commands) = commands.as_array() {
            self.commands = commands.clone();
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

    fn tool_called(&mut self, update: &Value, media: &Media, owner: Option<&str>) {
        let id = str_of(update, "toolCallId");
        let mut part = tool_part(id, &tool_name(update), update["rawInput"].clone());
        if let Part::Tool(tool) = &mut part
            && tool.summary.is_empty()
        {
            tool.summary = str_of(update, "title").to_string();
        }
        if v2::is_final(update) {
            set_output(&mut part, output_of(update, media));
        }
        // Names are the agent's own; the kind of a tool call is the standard's.
        if let Part::Tool(tool) = &mut part
            && tool.kind == ToolKind::Other
            && let Some(kind) = v2::standard_kind(str_of(update, "kind"))
        {
            tool.kind = kind;
        }
        self.calls.insert(id.to_string());
        match owner {
            // A call of a helper agent belongs to it, not to the conversation.
            Some(parent) => {
                let version = self.version;
                let helper = self.ensure_child(parent);
                helper.parts.push(part);
                helper.rev = version;
            }
            None => self.draft.push(part),
        }
    }

    /// Puts what the helper reported as the result of the call that started it.
    fn apply_report(&mut self, id: &str) {
        let Some(report) = self
            .helpers
            .get(id)
            .and_then(|helper| helper.report.clone())
        else {
            return;
        };
        let Some(place) = self.place_of(id, None) else {
            return;
        };
        if let Some(Part::Tool(tool)) = self.part_at(&place, id)
            && let Some(output) = &mut tool.output
            && output.text != report
        {
            output.text = report;
            self.changed_at(&place);
        }
    }

    /// No helper works any more: the turn was cancelled, or the agent ended.
    fn stop_helpers(&mut self) {
        let version = self.version;
        for helper in self.helpers.values_mut().filter(|helper| helper.working()) {
            helper.running = false;
            helper.background_terminals.clear();
            helper.background_helpers.clear();
            helper.rev = version;
        }
    }

    /// A tool call shown so far, wherever it is.
    pub fn find_tool(&self, id: &str) -> Option<Tool> {
        self.draft
            .iter()
            .chain(self.turns.iter().flat_map(|turn| &turn.parts))
            .chain(self.helpers.values().flat_map(|helper| &helper.parts))
            .find_map(|part| match part {
                Part::Tool(tool) if tool.id == id => Some(tool.clone()),
                _ => None,
            })
    }

    fn place_of(&self, id: &str, parent: Option<&str>) -> Option<Place> {
        if !self.calls.contains(id) {
            return None;
        }
        let is_call = |part: &Part| match part {
            Part::Tool(tool) => tool.id == id,
            Part::Question(question) => question.id == id,
            _ => false,
        };
        // The latest calls are the ones updated: each search starts from the end.
        let in_helper = |key: &str| {
            self.helpers
                .get(key)
                .is_some_and(|helper| helper.parts.iter().rev().any(is_call))
        };
        let parent = parent.or_else(|| self.tool_owners.get(id).map(String::as_str));
        if let Some(parent) = parent.filter(|parent| in_helper(parent)) {
            return Some(Place::Helper(parent.to_string()));
        }
        if self.draft.iter().rev().any(is_call) {
            return Some(Place::Draft);
        }
        // In an earlier turn if a message of the person moved the draft there.
        if let Some(index) = self
            .turns
            .iter()
            .rposition(|turn| turn.parts.iter().rev().any(is_call))
        {
            return Some(Place::Turn(index));
        }
        self.helpers
            .keys()
            .find(|key| in_helper(key))
            .map(|key| Place::Helper(key.clone()))
    }

    fn part_at(&mut self, place: &Place, id: &str) -> Option<&mut Part> {
        let is_call = |part: &&mut Part| match part {
            Part::Tool(tool) => tool.id == id,
            Part::Question(question) => question.id == id,
            _ => false,
        };
        match place {
            Place::Draft => self.draft.iter_mut().rev().find(is_call),
            Place::Turn(index) => self.turns[*index].parts.iter_mut().rev().find(is_call),
            Place::Helper(key) => self
                .helpers
                .get_mut(key)?
                .parts
                .iter_mut()
                .rev()
                .find(is_call),
        }
    }

    /// Tells the views that a part changed where it is.
    fn changed_at(&mut self, place: &Place) {
        let version = self.version;
        match place {
            Place::Draft => {}
            Place::Turn(index) => self.turn_revs[*index] = version,
            Place::Helper(key) => {
                if let Some(helper) = self.helpers.get_mut(key) {
                    helper.rev = version;
                }
            }
        }
    }

    fn update_tool(&mut self, owner: Option<&str>, update: &Value, media: &Media) {
        let id = str_of(update, "toolCallId");
        let Some(place) = self.place_of(id, owner) else {
            return;
        };
        if let Some(part) = self.part_at(&place, id) {
            change_tool(part, update, media);
        }
        self.changed_at(&place);
    }

    fn set_plan_entries(&mut self, entries: &Value) {
        let todos: Vec<Value> = entries
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| json!({"content": entry["content"], "status": entry["status"]}))
                    .collect()
            })
            .unwrap_or_default();
        let part = tool_part("plan", "TodoWrite", json!({"todos": todos}));
        self.calls.insert("plan".into());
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

    /// The messages to send now: the opening exchange, the mode the
    /// configuration asks for, and a refusal for each
    /// request of the agent that we do not serve. Calling it again returns
    /// nothing new until the log changes.
    pub fn take_due(
        &mut self,
        cwd: &str,
        version: &str,
        configured_mode: &str,
        opening: &Opening,
    ) -> Vec<Value> {
        let mut due = Vec::new();
        match self.phase {
            Phase::NeedInitialize => {
                let id = self.allocate(Sent::Initialize);
                self.phase = Phase::Initializing;
                due.push(json!({
                    "jsonrpc": "2.0", "id": id, "method": "initialize",
                    // Forms and links for questions and sign-in; the agent uses
                    // its own tools.
                    "params": {
                        "protocolVersion": 2,
                        "info": {"name": "codeenv", "version": version},
                        "capabilities": {"elicitation": {"form": {}, "url": {}}},
                    }
                }));
            }
            Phase::NeedAuth => {
                // The methods that read the environment, one per request.
                let method = self
                    .auth_methods
                    .iter()
                    .filter(|method| method.env)
                    .nth(self.auth_attempts)
                    .map(|method| method.id.clone());
                match method {
                    Some(method) => {
                        let id = self.allocate(Sent::Authenticate);
                        self.phase = Phase::Authenticating;
                        due.push(json!({
                            "jsonrpc": "2.0", "id": id, "method": "auth/login",
                            "params": {"methodId": method}
                        }));
                    }
                    None => self.next_login_or_fail(),
                }
            }
            Phase::NeedSession
                if self.providers_supported
                    && !self.providers_sent
                    && !self.providers.is_empty() =>
            {
                // Before the session: it is made with these settings.
                self.providers_sent = true;
                self.phase = Phase::Configuring;
                for params in self.providers.clone() {
                    let id = self.allocate(Sent::Provider);
                    due.push(json!({
                        "jsonrpc": "2.0", "id": id, "method": "providers/set", "params": params
                    }));
                }
            }
            Phase::NeedSession => {
                // Only the servers of a kind the agent accepts: it refuses the
                // others, and the session would not open.
                let servers: Vec<&Value> = self
                    .servers
                    .iter()
                    .filter(|server| {
                        server["type"]
                            .as_str()
                            .is_some_and(|kind| self.mcp_kinds.contains(&kind))
                    })
                    .collect();
                // The history is replayed from its start: the log is the whole
                // conversation, as for any session.
                let resume = |session: &str| {
                    json!({"sessionId": session, "cwd": cwd, "mcpServers": servers,
                           "replayFrom": {"type": "start"}})
                };
                let (method, params, kind) = match (opening, self.forked.clone()) {
                    (Opening::New, _) => (
                        "session/new",
                        json!({"cwd": cwd, "mcpServers": servers}),
                        Sent::NewSession,
                    ),
                    (Opening::Resume(session), _) => {
                        ("session/resume", resume(session), Sent::ResumeSession)
                    }
                    (Opening::Fork(session), None) => (
                        "session/fork",
                        json!({"sessionId": session, "cwd": cwd, "mcpServers": servers}),
                        Sent::ForkSession,
                    ),
                    (Opening::Fork(_), Some(copy)) => {
                        ("session/resume", resume(&copy), Sent::ResumeSession)
                    }
                };
                let id = self.allocate(kind);
                self.phase = Phase::Opening;
                due.push(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
            }
            _ => {}
        }
        // A restart can lock a previously adjustable mode. Ask once, even
        // when the agent rejects the request or does not offer that mode.
        if self.phase == Phase::Ready
            && !configured_mode.is_empty()
            && self.requested_mode.as_deref() != Some(configured_mode)
        {
            self.requested_mode = Some(configured_mode.to_owned());
            if self.mode.as_deref() != Some(configured_mode) {
                due.extend(self.set_mode(configured_mode));
            }
        }
        for id in std::mem::take(&mut self.cancel) {
            due.push(json!({"jsonrpc": "2.0", "id": id, "result": {"action": "cancel"}}));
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
        if self.phase != Phase::Ready || !self.modes.iter().any(|known| known.id == mode) {
            return None;
        }
        // The mode is a setting.
        let id = self
            .config
            .iter()
            .find(|option| option.category == "mode")?
            .id
            .clone();
        self.set_config(&id, mode)
    }

    /// The person chose a way to sign in, which the agent announced.
    pub fn login(&mut self, method: &str, secret: Option<&str>) -> Option<Value> {
        // Also while a login waits for the person: they ask for a new code.
        if !matches!(
            self.phase,
            Phase::Ready | Phase::SignedOut | Phase::Authenticating
        ) || !self
            .auth_methods
            .iter()
            .any(|known| known.agent && known.id == method)
        {
            return None;
        }
        let takes_secret = self
            .auth_methods
            .iter()
            .any(|known| known.id == method && known.secret);
        let secret = secret.filter(|secret| takes_secret && !secret.is_empty());
        let id = self.allocate(Sent::Login);
        let mut params = json!({"methodId": method});
        if let Some(secret) = secret {
            // The daemon logs this request, including the key, in its private log.
            params["_meta"] = json!({ method: {"apiKey": secret} });
        }
        Some(json!({
            "jsonrpc": "2.0", "id": id, "method": "auth/login", "params": params
        }))
    }

    /// The page and the code the agent asked for are not wanted any more.
    fn end_sign_in(&mut self) {
        self.page = None;
        self.code = None;
    }

    /// A late reply to an older login must not dismiss the current prompt.
    fn end_login(&mut self, login: u64) {
        if self
            .page
            .as_ref()
            .is_some_and(|page| page.login == Some(login))
        {
            self.page = None;
        }
        if self.code.as_ref().is_some_and(|code| code.login == login) {
            self.code = None;
        }
    }

    pub fn displayed_login(&self) -> Option<u64> {
        self.code
            .as_ref()
            .map(|code| code.login)
            .or_else(|| self.page.as_ref().and_then(|page| page.login))
    }

    /// Session questions stay in the menu even while a login is pending.
    fn sign_in_request(&self, params: &Value) -> Option<u64> {
        if !params["sessionId"].is_null() {
            return None;
        }
        if !params["requestId"].is_null() {
            return params["requestId"]
                .as_u64()
                .filter(|id| self.sent.get(id) == Some(&Sent::Login));
        }
        // Older adapters omit the parent request. Only infer it when unambiguous.
        let mut logins = self.sent.iter().filter(|(_, kind)| **kind == Sent::Login);
        let (&id, _) = logins.next()?;
        logins.next().is_none().then_some(id)
    }

    /// A page or a code the agent asks for while the person signs in. Anything
    /// else goes to the menu.
    fn sign_in_prompt(&mut self, id: &Value, params: &Value, login: u64) -> bool {
        if self
            .sent
            .iter()
            .any(|(&id, kind)| id > login && *kind == Sent::Login)
        {
            self.cancel.push(id.clone());
            return true;
        }
        match params["mode"].as_str() {
            Some("url") => {
                let Some(url) = params["url"]
                    .as_str()
                    .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
                else {
                    return false;
                };
                // A new page replaces the old one, which is withdrawn.
                if let Some(old) = self.page.take().filter(|old| !old.answered) {
                    self.cancel.push(old.request);
                }
                self.page = Some(Page {
                    login: Some(login),
                    url: url.to_string(),
                    message: str_of(params, "message").to_string(),
                    id: params["elicitationId"].as_str().map(String::from),
                    request: id.clone(),
                    answered: false,
                    code_sent: false,
                    user_code: codex_user_code(str_of(params, "message")),
                });
                true
            }
            Some("form") => {
                let properties = params["requestedSchema"]["properties"].as_object();
                let text = properties
                    .filter(|properties| properties.len() == 1)
                    .and_then(|properties| {
                        properties.iter().find(|(_, schema)| {
                            schema["type"] == "string"
                                && schema.get("oneOf").is_none()
                                && schema.get("enum").is_none()
                        })
                    });
                let Some((key, schema)) = text else {
                    return false;
                };
                if let Some(old) = self.code.take() {
                    self.cancel.push(old.request);
                }
                self.code = Some(CodeForm {
                    login,
                    request: id.clone(),
                    key: key.clone(),
                    label: match str_of(schema, "title") {
                        "" => "Code".to_string(),
                        title => title.to_string(),
                    },
                    message: str_of(params, "message").to_string(),
                });
                true
            }
            _ => false,
        }
    }

    /// The person opened the page, or copied its link.
    pub fn login_page_opened(&mut self) -> Vec<Value> {
        match self.page.as_ref().filter(|page| !page.answered) {
            Some(page) => vec![json!({
                "jsonrpc": "2.0", "id": page.request, "result": {"action": "accept"}
            })],
            None => Vec::new(),
        }
    }

    /// The person gave the code the page shows.
    pub fn login_code(&mut self, text: &str) -> Vec<Value> {
        let text = text.trim();
        let Some((request, key)) = self
            .code
            .as_ref()
            .filter(|_| !text.is_empty())
            .map(|code| (code.request.clone(), code.key.clone()))
        else {
            return Vec::new();
        };
        // Giving the code means the page was used, whichever way it was opened.
        let mut messages = self.login_page_opened();
        messages.push(json!({
            "jsonrpc": "2.0", "id": request,
            "result": {"action": "accept", "content": {key: text}}
        }));
        messages
    }

    /// The person gave up signing in: the agent is told, by withdrawing what
    /// it asked and by cancelling the login.
    pub fn login_cancel(&mut self) -> Vec<Value> {
        let mut messages = Vec::new();
        for request in self
            .page
            .iter()
            .filter(|page| !page.answered)
            .map(|page| &page.request)
            .chain(self.code.iter().map(|code| &code.request))
        {
            messages.push(json!({
                "jsonrpc": "2.0", "id": request, "result": {"action": "cancel"}
            }));
        }
        let mut logins: Vec<u64> = self
            .sent
            .iter()
            .filter(|(_, kind)| **kind == Sent::Login)
            .map(|(number, _)| *number)
            .collect();
        logins.sort_unstable();
        for number in logins {
            messages.push(json!({
                "jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": number}
            }));
        }
        messages
    }

    /// A session opened. An agent that refused it before a login is signed in
    /// now, whatever it said before (a login made elsewhere, in another
    /// session, is not announced here). One that never refused says for itself:
    /// Claude's adapter opens a session without a login.
    fn opened(&mut self) {
        self.end_sign_in();
        self.notice = None;
        self.login_error = None;
        if let Some(auth) = self.auth.as_mut().filter(|_| self.login_required) {
            auth.signed_in = true;
        }
    }

    /// Whether the agent says it is signed out, or cannot start before the
    /// person signs in.
    pub fn signed_out(&self) -> bool {
        matches!(self.phase, Phase::SignedOut | Phase::Authenticating)
            || self.auth.as_ref().is_some_and(|auth| !auth.signed_in)
    }

    /// The ways to sign in that the agent runs itself. The person is offered
    /// them while signed out, and with `/login` to sign in again.
    pub fn login_methods(&self) -> Vec<LoginMethod<'_>> {
        self.auth_methods
            .iter()
            .filter(|method| method.agent)
            .map(|method| LoginMethod {
                id: &method.id,
                name: &method.name,
                description: &method.description,
                secret: method.secret,
            })
            .collect()
    }

    /// `auth/logout`, for an agent that has ways to sign in (`/logout`).
    pub fn logout(&mut self) -> Option<Value> {
        if !matches!(self.phase, Phase::Ready | Phase::SignedOut)
            || !self.auth_methods.iter().any(|method| method.agent)
        {
            return None;
        }
        let id = self.allocate(Sent::Logout);
        Some(json!({"jsonrpc": "2.0", "id": id, "method": "auth/logout", "params": {}}))
    }

    /// The person picked option `index` of the permission menu.
    pub fn choose(&mut self, index: usize) -> Option<Vec<Value>> {
        if let Some(form) = self.elicitation.as_mut().filter(|form| !form.answered) {
            return form.choose(index);
        }
        let permission = self.permission.as_mut().filter(|p| !p.answered)?;
        let option = permission.options.get(index)?;
        permission.answered = true;
        Some(vec![json!({
            "jsonrpc": "2.0", "id": permission.request,
            "result": {"outcome": {"outcome": "selected", "optionId": option.id}}
        })])
    }

    /// The person wrote an answer of their own to a question.
    pub fn other(&mut self, index: usize, text: &str) -> Option<Vec<Value>> {
        self.elicitation
            .as_mut()
            .filter(|form| !form.answered)?
            .other(index, text)
    }

    /// The person is done ticking the options of a question.
    pub fn submit(&mut self) -> Option<Vec<Value>> {
        Some(
            self.elicitation
                .as_mut()
                .filter(|form| !form.answered)?
                .submit(),
        )
    }

    /// Stops the turn: the pending permission is declined, then the agent is
    /// told to cancel.
    pub fn interrupt(&mut self) -> Vec<Value> {
        let mut messages = Vec::new();
        for form in self
            .elicitation
            .iter_mut()
            .chain(&mut self.elicitations)
            .filter(|form| !form.answered)
        {
            form.answered = true;
            messages.push(json!({
                "jsonrpc": "2.0", "id": form.request, "result": {"action": "cancel"}
            }));
        }
        for permission in self
            .permission
            .iter_mut()
            .chain(&mut self.permissions)
            .filter(|p| !p.answered)
        {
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

/// Where a tool call is: in the answer being written, in an earlier turn, or
/// in the work of a helper agent.
enum Place {
    Draft,
    Turn(usize),
    Helper(String),
}

/// Applies an update to a tool call: its better-known input, its title and,
/// once it ends, its output.
fn change_tool(part: &mut Part, update: &Value, media: &Media) {
    if let Part::Tool(tool) = part {
        if let Some(input) = update.get("rawInput").filter(|input| !input.is_null()) {
            match tool_part(&tool.id, &tool.name, input.clone()) {
                Part::Tool(mut fresh) => {
                    // What the name did not tell, the kind of the call did.
                    if fresh.kind == ToolKind::Other {
                        fresh.kind = tool.kind;
                    }
                    fresh.output = tool.output.take();
                    if fresh.summary.is_empty() {
                        fresh.summary = std::mem::take(&mut tool.summary);
                    }
                    *tool = fresh;
                }
                // The questions arrive after the call was first shown.
                question @ Part::Question(_) => {
                    *part = question;
                    if v2::is_final(update) {
                        set_output(part, output_of(update, media));
                    }
                    return;
                }
                _ => {}
            }
        }
        if tool.summary.is_empty()
            && let Some(title) = update["title"].as_str()
        {
            tool.summary = title.to_string();
        }
    }
    if v2::is_final(update) {
        set_output(part, output_of(update, media));
    }
}

/// What an error of the agent says: its message and, when it gives one, the
/// reason. "Internal error" alone leaves the person guessing.
fn error_text(error: &Value) -> String {
    let message = match str_of(error, "message") {
        "" => "The agent returned an error",
        message => message,
    };
    let detail = match &error["data"] {
        Value::String(text) => text.clone(),
        data => data["message"].as_str().unwrap_or("").to_string(),
    };
    // The reason may be the JSON a model's service returned.
    let detail = serde_json::from_str::<Value>(&detail)
        .ok()
        .and_then(|json| {
            json["error"]["message"]
                .as_str()
                .or_else(|| json["message"].as_str())
                .map(String::from)
        })
        .unwrap_or(detail);
    if detail.is_empty() || detail == message {
        message.to_string()
    } else {
        format!("{message}: {detail}")
    }
}

/// The setting of a kind (`mode`, `model`), by its category.
fn config_option<'a>(options: &'a Value, kind: &str) -> Option<&'a Value> {
    options
        .as_array()?
        .iter()
        .find(|option| option["category"] == kind)
}

fn config_value(options: &Value, kind: &str) -> Option<String> {
    config_option(options, kind)?["currentValue"]
        .as_str()
        .map(String::from)
}

fn current_model(result: &Value) -> Option<String> {
    let option = config_option(&result["configOptions"], "model")?;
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

/// The most of a permission request's description shown to the person.
const MAX_DETAIL: usize = 4000;

/// The text the agent attaches to a permission request: a plan, or the
/// change it wants to make to a file as a diff.
fn permission_detail(call: &Value) -> String {
    let mut detail = String::new();
    for item in call["content"].as_array().into_iter().flatten() {
        let text = match str_of(item, "type") {
            "content" => str_of(&item["content"], "text").to_string(),
            // The change is a patch.
            "diff" => str_of(&item["patch"], "text").to_string(),
            _ => String::new(),
        };
        if !text.is_empty() {
            if !detail.is_empty() {
                detail.push('\n');
            }
            detail.push_str(text.trim_end());
        }
    }
    match detail.char_indices().nth(MAX_DETAIL) {
        Some((end, _)) => format!("{}…", &detail[..end]),
        None => detail,
    }
}

fn tool_name(update: &Value) -> String {
    update["name"]
        .as_str()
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
    let mut text = String::new();
    let mut images = Vec::new();
    if let Some(raw) = update["rawOutput"].as_str() {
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
    // Some results come only as a list of text blocks.
    if text.is_empty() && images.is_empty() {
        let blocks: Vec<&str> = update["rawOutput"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect();
        text = blocks.join("\n");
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
    use super::super::model::ToolKind;
    use super::*;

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
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due[0]["method"], "initialize");
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due[0]["method"], "session/new");
        assert_eq!(due[0]["params"]["cwd"], "/work");
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(json!({"jsonrpc":"2.0","id":2,"result":{
                "sessionId":"s1",
                "configOptions":[{"configId":"model","category":"model","currentValue":"sonnet",
                    "options":[{"value":"opus","name":"Opus"},{"value":"sonnet","name":"Sonnet 5.5"}]}]}}))],
        );
    }

    fn ack(id: u64) -> Value {
        incoming(json!({"jsonrpc":"2.0","id":id,"result":{"messageId":"m1"}}))
    }

    fn state_update(state: &str, more: Value) -> Value {
        let mut body = json!({"sessionUpdate":"state_update","state":state,"background":[]});
        for (key, value) in more.as_object().into_iter().flatten() {
            body[key] = value.clone();
        }
        update(body)
    }

    /// A turn as an agent of protocol 2 reports it: a prompt, a shell tool
    /// call created and patched by its updates, and the answer.
    fn conversation() -> Vec<Value> {
        vec![
            out(
                json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"s1",
                "prompt":[{"type":"text","text":"Run echo hello"}]}}),
            ),
            ack(3),
            state_update("running", json!({})),
            update(json!({"sessionUpdate":"session_info_update","title":"Shell echo"})),
            update(
                json!({"sessionUpdate":"usage_update","used":23859,"size":1000000,
                "_meta":{"_claude/model":"claude-sonnet-5-5"}}),
            ),
            update(
                json!({"toolCallId":"t1","sessionUpdate":"tool_call_update","name":"Bash",
                "title":"Terminal","kind":"execute","status":"pending","rawInput":{}}),
            ),
            update(
                json!({"toolCallId":"t1","sessionUpdate":"tool_call_update","title":"echo hello",
                "rawInput":{"command":"echo hello","description":"Print hello"}}),
            ),
            update(
                json!({"toolCallId":"t1","sessionUpdate":"tool_call_update","status":"completed",
                "rawOutput":"hello"}),
            ),
            update(
                json!({"sessionUpdate":"agent_message_chunk","messageId":"a1","content":{"type":"text","text":"It printed `hel"}}),
            ),
            update(
                json!({"sessionUpdate":"agent_message_chunk","messageId":"a1","content":{"type":"text","text":"lo`."}}),
            ),
            update(
                json!({"sessionUpdate":"usage_update","used":27624,"size":1000000,
                "cost":{"amount":0.06,"currency":"USD"}}),
            ),
            state_update(
                "idle",
                json!({"stopReason":"end_turn","usage":{"inputTokens":4,"outputTokens":96}}),
            ),
        ]
    }

    #[test]
    fn the_opening_exchange_is_owed_once_and_ends_with_a_ready_session() {
        let (mut state, media) = (State::default(), Media::new(None));
        assert_eq!(state.phase, Phase::NeedInitialize);
        let first = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(first.len(), 1);
        // Nothing more is owed until the answer comes.
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
        feed(&mut state, &media, &[out(first[0].clone())]);
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
        open_from_initialize(&mut state, &media);
        assert_eq!(state.phase, Phase::Ready);
        assert_eq!(state.session_id.as_deref(), Some("s1"));
    }

    /// The state of an agent whose `initialize` was answered, owing the opening.
    fn initialized(opening: &Opening) -> (State, Media) {
        let (mut state, media) = (State::default(), Media::new(None));
        let first = state.take_due("/work", "1", "", opening);
        feed(&mut state, &media, &[out(first[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2}}),
            )],
        );
        (state, media)
    }

    #[test]
    fn the_providers_of_the_configuration_are_set_before_the_session_opens() {
        let (mut state, media) = (State::default(), Media::new(None));
        state.providers = vec![json!({"providerId":"main","apiType":"anthropic",
            "baseUrl":"https://gateway.test/v1","headers":{"X-Key":"k"}})];
        let first = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(first[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(json!({"jsonrpc":"2.0","id":1,"result":{
                "protocolVersion":2,"capabilities":{"providers":{}}}}))],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due.len(), 1, "the session waits for the settings");
        assert_eq!(due[0]["method"], "providers/set");
        assert_eq!(due[0]["params"]["baseUrl"], "https://gateway.test/v1");
        feed(&mut state, &media, &[out(due[0].clone())]);
        assert_eq!(state.phase, Phase::Configuring);
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
        feed(
            &mut state,
            &media,
            &[incoming(json!({"jsonrpc":"2.0","id":2,"result":{}}))],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due[0]["method"], "session/new");
    }

    #[test]
    fn a_refused_provider_setting_ends_the_session_with_the_reason() {
        let (mut state, media) = (State::default(), Media::new(None));
        state.providers = vec![
            json!({"providerId":"nope","apiType":"anthropic","baseUrl":"https://x","headers":{}}),
        ];
        let first = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(first[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,"capabilities":{"providers":{}}}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"Unknown provider"}}),
            )],
        );
        assert_eq!(state.phase, Phase::Failed);
        assert!(state.notice.unwrap().contains("Unknown provider"));
    }

    #[test]
    fn a_provider_failure_is_not_cleared_by_another_providers_success() {
        for interleaved in [false, true] {
            let (mut state, media) = initialized(&Opening::New);
            state.providers_supported = true;
            state.providers = vec![
                json!({"providerId":"first"}),
                json!({"providerId":"second"}),
            ];
            let due = state.take_due("/work", "1", "", &Opening::New);
            state.apply(&out(due[0].clone()), &media);
            if !interleaved {
                state.apply(&out(due[1].clone()), &media);
            }
            state.apply(
                &incoming(json!({"id":due[0]["id"],"error":{"code":-32602,"message":"Refused"}})),
                &media,
            );
            // The first refusal can precede the second outgoing request in the log.
            if interleaved {
                state.apply(&out(due[1].clone()), &media);
            }
            state.apply(&incoming(json!({"id":due[1]["id"],"result":{}})), &media);
            assert_eq!(state.phase, Phase::Failed);
            assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
        }
    }

    fn signing_in_state() -> (State, Media) {
        let (mut state, media) = ready_state();
        state.auth_methods = vec![AuthMethod::parse(
            &json!({"methodId":"device","type":"agent","name":"Device code"}),
        )];
        feed(
            &mut state,
            &media,
            &[out(json!({
                "jsonrpc":"2.0", "id":42, "method":"auth/login", "params":{"methodId":"device"}
            }))],
        );
        (state, media)
    }

    /// A page the agent asks the person to open, as Codex does for a sign-in:
    /// it is tied to the login request.
    fn page_request() -> Value {
        json!({"jsonrpc":"2.0","id":0,"method":"elicitation/create","params":{
            "mode":"url","requestId":42,"url":"https://auth.example.com/device",
            "message":"Sign in and enter this code: ABCD-1234","elicitationId":"e1"}})
    }

    /// The form of one text field that asks for the code of the page.
    fn code_request() -> Value {
        json!({"jsonrpc":"2.0","id":1,"method":"elicitation/create","params":{
            "mode":"form","requestId":42,"message":"Paste the code the page showed.",
            "requestedSchema":{"type":"object","required":["code"],
                "properties":{"code":{"type":"string","title":"Code"}}}}})
    }

    #[test]
    fn a_page_of_a_session_is_a_menu_with_a_link_and_is_answered_with_the_action() {
        let (mut state, media) = ready_state();
        // Tied to the session, as an MCP server's sign-in is: not a sign-in of the agent.
        let mut request = page_request();
        request["params"]["sessionId"] = json!("s1");
        request["params"]
            .as_object_mut()
            .unwrap()
            .remove("requestId");
        feed(&mut state, &media, &[incoming(request)]);
        let menu = state.menu().unwrap();
        assert_eq!(
            menu.link.as_deref(),
            Some("https://auth.example.com/device")
        );
        assert!(menu.question.contains("ABCD-1234"));
        assert_eq!(menu.options[0].label, "Open the page");
        let replies = state.choose(0).unwrap();
        assert_eq!(replies[0]["result"], json!({"action":"accept"}));
        feed(&mut state, &media, &[out(replies[0].clone())]);
        assert!(state.menu().is_none());
        assert!(state.page.as_ref().unwrap().answered);
    }

    #[test]
    fn a_new_login_page_cannot_submit_the_previous_code_form() {
        let (mut state, media) = signing_in_state();
        feed(
            &mut state,
            &media,
            &[incoming(page_request()), incoming(code_request())],
        );
        let login = state.login("device", None).unwrap();
        let mut page = page_request();
        page["id"] = json!(10);
        page["params"]["requestId"] = login["id"].clone();
        feed(&mut state, &media, &[out(login), incoming(page)]);
        assert!(state.login_code("previous code").is_empty());
        assert_eq!(state.page.as_ref().unwrap().request, 10);
        assert!(state.code.is_none());
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert!(
            due.iter()
                .any(|message| message["id"] == 1 && message["result"]["action"] == "cancel")
        );
    }

    #[test]
    fn cancelling_an_older_login_keeps_the_new_login_prompt() {
        let (mut state, media) = signing_in_state();
        feed(&mut state, &media, &[incoming(page_request())]);
        let login = state.login("device", None).unwrap();
        feed(&mut state, &media, &[out(login.clone())]);
        let mut page = page_request();
        page["id"] = json!(10);
        page["params"]["requestId"] = login["id"].clone();
        feed(&mut state, &media, &[incoming(page)]);
        feed(
            &mut state,
            &media,
            &[incoming(json!({
                "jsonrpc":"2.0", "id":42,
                "error":{"code":-32800,"message":"Cancelled"}
            }))],
        );
        assert_eq!(state.page.as_ref().unwrap().request, json!(10));
        assert!(state.login_error.is_none());
    }

    #[test]
    fn session_questions_are_not_login_codes() {
        let (mut state, media) = ready_state();
        state.sent.insert(42, Sent::Login);
        let mut request = code_request();
        request["params"]["sessionId"] = json!("s1");
        request["params"]
            .as_object_mut()
            .unwrap()
            .remove("requestId");
        feed(&mut state, &media, &[incoming(request)]);
        assert!(state.code.is_none());
        assert!(state.menu().unwrap().options[0].text);
    }

    #[test]
    fn a_prompt_request_is_not_a_login() {
        let (mut state, media) = ready_state();
        state.sent.insert(42, Sent::Prompt);
        let mut request = code_request();
        request["params"]["requestId"] = json!(42);
        feed(&mut state, &media, &[incoming(request)]);
        assert!(state.code.is_none());
        assert!(state.menu().unwrap().options[0].text);
    }

    #[test]
    fn the_code_of_codex_is_taken_from_its_words_and_no_other_is_guessed() {
        assert_eq!(
            codex_user_code("Sign in to ChatGPT and enter this code: WXYZ-98765"),
            Some("WXYZ-98765".to_string())
        );
        assert_eq!(
            codex_user_code("Sign in on this page. It shows a code."),
            None
        );
    }

    #[test]
    fn the_page_of_a_sign_in_is_shown_at_once_and_stays_until_the_agent_is_done() {
        let (mut state, media) = signing_in_state();
        feed(&mut state, &media, &[incoming(page_request())]);
        // No menu: the page is part of the sign-in, with its link and its words.
        assert!(state.menu().is_none());
        let page = state.page.clone().unwrap();
        assert_eq!(page.url, "https://auth.example.com/device");
        assert!(page.message.contains("ABCD-1234"));
        assert_eq!(page.user_code.as_deref(), Some("ABCD-1234"));
        assert!(!page.answered);
        // Opening it, or copying its link, answers the request.
        let replies = state.login_page_opened();
        assert_eq!(replies[0]["id"], 0);
        assert_eq!(replies[0]["result"], json!({"action":"accept"}));
        feed(&mut state, &media, &[out(replies[0].clone())]);
        assert!(state.page.as_ref().unwrap().answered);
        assert!(state.login_page_opened().is_empty(), "once is enough");
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","method":"elicitation/complete",
                "params":{"elicitationId":"e1"}}),
            )],
        );
        assert!(state.page.is_none());
        // A page that is not a web page is not shown.
        let mut other = page_request();
        other["params"]["url"] = json!("file:///etc/passwd");
        feed(&mut state, &media, &[incoming(other)]);
        assert!(state.page.is_none() && state.menu().is_none());
    }

    #[test]
    fn the_code_is_asked_with_the_page_and_given_back_in_the_form() {
        let (mut state, media) = signing_in_state();
        feed(
            &mut state,
            &media,
            &[incoming(page_request()), incoming(code_request())],
        );
        assert!(state.menu().is_none());
        assert_eq!(state.code.as_ref().unwrap().label, "Code");
        assert!(state.login_code("   ").is_empty(), "nothing to give");
        // The code comes first by the person, the page was used somewhere else.
        let replies = state.login_code(" abc-123 ");
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["result"], json!({"action":"accept"}));
        assert_eq!(replies[1]["id"], 1);
        assert_eq!(
            replies[1]["result"],
            json!({"action":"accept","content":{"code":"abc-123"}})
        );
        feed(
            &mut state,
            &media,
            &[out(replies[0].clone()), out(replies[1].clone())],
        );
        assert!(state.code.is_none());
        let page = state.page.as_ref().unwrap();
        assert!(page.answered && page.code_sent);
    }

    #[test]
    fn a_sign_in_can_be_given_up_also_after_the_page_was_opened_and_the_page_is_there_after_a_reload()
     {
        let (mut state, media) = signing_in_state();
        feed(
            &mut state,
            &media,
            &[incoming(page_request()), incoming(code_request())],
        );
        // What the browser shows comes from the log: a new view of the same
        // records shows the same page.
        let (mut again, again_media) = signing_in_state();
        feed(
            &mut again,
            &again_media,
            &[incoming(page_request()), incoming(code_request())],
        );
        assert_eq!(again.page, state.page);
        assert_eq!(again.code, state.code);
        let replies = state.login_cancel();
        assert_eq!(replies.len(), 3);
        assert!(
            replies[..2]
                .iter()
                .all(|reply| reply["result"] == json!({"action":"cancel"}))
        );
        feed(
            &mut state,
            &media,
            &replies.iter().cloned().map(out).collect::<Vec<_>>(),
        );
        assert!(state.page.is_none() && state.code.is_none());
    }

    #[test]
    fn giving_up_a_login_that_waits_for_the_person_cancels_the_login_request() {
        let (mut state, media) = ready_state();
        state.auth_methods = vec![AuthMethod::parse(
            &json!({"methodId":"device","type":"agent","name":"Device code"}),
        )];
        let login = state.login("device", None).unwrap();
        feed(&mut state, &media, &[out(login.clone())]);
        let mut page = page_request();
        page["params"]["requestId"] = login["id"].clone();
        feed(&mut state, &media, &[incoming(page)]);
        let opened = state.login_page_opened();
        feed(&mut state, &media, &[out(opened[0].clone())]);
        // The request is answered, and the agent still waits: only cancelling
        // the login tells it.
        let messages = state.login_cancel();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["method"], "$/cancel_request");
        assert_eq!(messages[0]["params"]["requestId"], login["id"]);
        feed(&mut state, &media, &[out(messages[0].clone())]);
        assert!(state.page.is_none());
        // The agent answers the login as cancelled: not an error to show.
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":login["id"],"error":{"code":-32800,"message":"Request cancelled: Signing in was cancelled"}}),
            )],
        );
        assert!(state.login_error.is_none());
    }

    #[test]
    fn signing_in_uses_a_way_the_agent_announced_while_it_says_it_is_signed_out() {
        // The methods of the real Codex adapter name themselves `methodId`.
        let (mut state, media) = (State::default(), Media::new(None));
        let first = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(first[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,
                "authMethods":[{"methodId":"api-key","type":"agent","name":"API Key"},
                    {"methodId":"chat-gpt-device-code","type":"agent","name":"ChatGPT (device code)"}]}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}),
            )],
        );
        assert_eq!(state.phase, Phase::Ready);
        assert!(!state.signed_out(), "nothing is said yet");
        let status = |state: &str| {
            incoming(
                json!({"jsonrpc":"2.0","method":"auth/status_update","params":{"state":state}}),
            )
        };
        feed(&mut state, &media, &[status("authenticated")]);
        assert!(!state.signed_out());
        feed(&mut state, &media, &[status("unauthenticated")]);
        assert_eq!(state.login_methods().len(), 2);
        assert!(state.login("nothing", None).is_none());
        let request = state.login("chat-gpt-device-code", None).unwrap();
        assert_eq!(request["method"], "auth/login");
        assert_eq!(request["params"]["methodId"], "chat-gpt-device-code");
        feed(&mut state, &media, &[out(request.clone())]);
        // The session stays open: it was not the login before it opened.
        assert_eq!(state.phase, Phase::Ready);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32603,"message":"Denied"}}),
            )],
        );
        // Told in the bar, not as a notice of the conversation, until signed in.
        assert_eq!(state.login_error.as_deref(), Some("Denied"));
        assert!(state.notice.is_none());
        feed(&mut state, &media, &[status("authenticated")]);
        assert!(state.login_error.is_none());
    }

    /// A turn of the person, and one of the agent that holds a call.
    fn turn_pair(state: &mut State, number: usize) {
        state.version += 1;
        state.push_turn(Turn {
            role: Role::User,
            parts: vec![Part::Text {
                text: format!("question {number}"),
            }],
        });
        state.version += 1;
        state.calls.insert(format!("call{number}"));
        state.push_turn(Turn {
            role: Role::Assistant,
            parts: vec![Part::Tool(Tool {
                id: format!("call{number}"),
                kind: crate::acp::model::ToolKind::Write,
                name: "Write".into(),
                summary: "file".into(),
                input: json!({"content": "x".repeat(30_000)}),
                output: None,
                truncated: None,
            })],
        });
    }

    #[test]
    fn a_view_sends_the_last_turns_and_then_only_the_ones_that_changed() {
        let (mut state, media) = ready_state();
        for number in 0..50 {
            turn_pair(&mut state, number);
        }
        // A browser that connects gets the end of the conversation, with long
        // calls cut, and where it starts.
        assert_eq!(state.turns.len(), 100);
        assert_eq!(crate::acp::view::first_shown(&state), 60);
        let sent_at = state.version;
        assert!(state.turns_changed_since(sent_at).is_empty());
        // A call that gets its result changes its own turn, wherever it is.
        state.version += 1;
        state.update_tool(
            None,
            &json!({"toolCallId":"call7","status":"completed","rawOutput":"done"}),
            &media,
        );
        assert_eq!(state.turns_changed_since(sent_at), vec![15]);
        // A new turn is a change too.
        state.version += 1;
        state.push_turn(Turn {
            role: Role::User,
            parts: vec![Part::Text {
                text: "more".into(),
            }],
        });
        assert_eq!(state.turns_changed_since(sent_at), vec![15, 100]);
        // A message of the person that comes in chunks changes the turn it
        // started, which is the last one.
        let sent_at = state.version;
        for text in ["first ", "second"] {
            feed(
                &mut state,
                &media,
                &[incoming(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{
                    "sessionId":"s1","update":{"sessionUpdate":"user_message_chunk",
                    "messageId":"m9","content":{"type":"text","text":text}}}}),
                )],
            );
        }
        assert_eq!(state.turns_changed_since(sent_at), vec![101]);
        let sent_at = state.version - 1;
        assert_eq!(
            state.turns_changed_since(sent_at),
            vec![101],
            "each chunk is a change"
        );
        // The turns asked for come in a range, cut, at most so many at a time.
        let range = crate::acp::view::range_json(&state, 10, 500);
        assert_eq!(range["from"], 10);
        assert_eq!(range["total"], 102);
        assert_eq!(range["turns"].as_array().unwrap().len(), 60);
        let call = &range["turns"][1]["parts"][0];
        assert!(call["truncated"].as_u64().unwrap() > 30_000);
        assert!(call["input"]["content"].as_str().unwrap().len() < 3_000);
        // The call whole is asked for apart.
        let whole = crate::acp::view::tool_json(&state, "call7");
        assert_eq!(
            whole["tool"]["input"]["content"].as_str().unwrap().len(),
            30_000
        );
        assert!(whole["tool"].get("truncated").is_none());
        // A range beyond the end is empty.
        assert!(
            crate::acp::view::range_json(&state, 200, 300)["turns"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_form_with_a_text_field_is_answered_in_words() {
        let (mut state, media) = ready_state();
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":77,"method":"elicitation/create","params":{
                "mode":"form","sessionId":"s1","message":"Paste the code the page showed.",
                "requestedSchema":{"type":"object","required":["code"],
                    "properties":{"code":{"type":"string","title":"Code"}}}}}),
            )],
        );
        let menu = state.menu().expect("the form is asked");
        assert_eq!(menu.title, "Code");
        assert_eq!(menu.question, "Paste the code the page showed.");
        assert_eq!(menu.options.len(), 1);
        assert!(menu.options[0].text);
        assert!(
            state.other(0, "   ").is_none(),
            "an empty answer is not one"
        );
        let reply = state.other(0, " abc-123 ").unwrap();
        assert_eq!(reply[0]["id"], 77);
        assert_eq!(
            reply[0]["result"],
            json!({"action": "accept", "content": {"code": "abc-123"}})
        );
    }

    #[test]
    fn logging_out_asks_the_agent_and_shows_the_login_again() {
        let (mut state, media) = (State::default(), Media::new(None));
        // An agent with no way to sign in has no logout either.
        assert!(state.logout().is_none());
        let first = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(first[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,
                "authMethods":[{"methodId":"device","type":"agent","name":"Device code"}]}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}),
            )],
        );
        assert!(!state.signed_out());
        let request = state.logout().unwrap();
        assert_eq!(request["method"], "auth/logout");
        feed(&mut state, &media, &[out(request.clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":request["id"],"result":{}}),
            )],
        );
        assert!(state.signed_out());
        // A refused logout is told, and nothing else changes.
        let (mut state, media) = ready_state();
        state.auth_methods = vec![AuthMethod::parse(
            &json!({"methodId":"device","type":"agent","name":"Device code"}),
        )];
        let request = state.logout().unwrap();
        feed(&mut state, &media, &[out(request.clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32601,"message":"No logout"}}),
            )],
        );
        assert_eq!(state.notice.as_deref(), Some("No logout"));
        assert!(!state.signed_out());
    }

    #[test]
    fn an_agent_that_wants_a_login_of_the_person_waits_for_it_then_opens_the_session() {
        let (mut state, media) = (State::default(), Media::new(None));
        let first = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(first[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,
                "authMethods":[{"methodId":"device","type":"agent","name":"Device code"}]}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"Authentication required"}}),
            )],
        );
        assert_eq!(state.phase, Phase::SignedOut);
        assert_eq!(state.login_methods().len(), 1);
        let login = state.login("device", None).unwrap();
        feed(&mut state, &media, &[out(login.clone())]);
        assert_eq!(state.phase, Phase::Authenticating);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":login["id"],"result":{}}),
            )],
        );
        assert_eq!(state.phase, Phase::NeedSession);
        assert!(state.notice.is_none());
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due[0]["method"], "session/new", "the session opens now");
    }

    #[test]
    fn a_new_code_can_be_asked_while_one_waits_and_a_login_made_elsewhere_reopens_the_session() {
        let (mut state, media) = (State::default(), Media::new(None));
        let first = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(first[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,
                "authMethods":[{"methodId":"device","type":"agent","name":"Device code"}]}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"Authentication required"}}),
            )],
        );
        let login = state.login("device", None).unwrap();
        feed(&mut state, &media, &[out(login)]);
        assert_eq!(state.phase, Phase::Authenticating);
        // The first code is not used: ask for another, in the same state.
        let again = state
            .login("device", None)
            .expect("a new code can be asked");
        feed(&mut state, &media, &[out(again.clone())]);
        assert_eq!(state.phase, Phase::Authenticating);
        // The old login ending does not end the waiting for the new one.
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":3,"error":{"code":-1,"message":"expired"}}),
            )],
        );
        assert_eq!(state.phase, Phase::Authenticating);
        // The new login succeeds: the session opens, and no error stays.
        feed(
            &mut state,
            &media,
            &[incoming(json!({"jsonrpc":"2.0","id":4,"result":{}}))],
        );
        assert_eq!(state.phase, Phase::NeedSession);
        assert!(state.login_error.is_none());
    }

    #[test]
    fn a_failed_login_before_opening_can_be_retried_without_an_auth_status() {
        let (mut state, media) = initialized(&Opening::New);
        state.auth_methods = vec![AuthMethod::parse(
            &json!({"methodId":"device", "type":"agent", "name":"Device code"}),
        )];
        let opening = state.take_due("/work", "1", "", &Opening::New);
        state.apply(&out(opening[0].clone()), &media);
        state.apply(&incoming(json!({"id":opening[0]["id"],"error":{"code":-32000,"message":"Authentication required"}})), &media);
        let login = state.login("device", None).unwrap();
        state.apply(&out(login.clone()), &media);
        assert_eq!(state.phase, Phase::Authenticating);
        assert_eq!(
            state.login_methods().len(),
            1,
            "a new code can be requested while waiting"
        );
        state.apply(
            &incoming(json!({"id":login["id"],"error":{"code":-32603,"message":"Code expired"}})),
            &media,
        );
        assert_eq!(state.phase, Phase::SignedOut);
        assert_eq!(state.login_error.as_deref(), Some("Code expired"));
        let retry = state.login("device", None).unwrap();
        state.apply(&out(retry.clone()), &media);
        state.apply(&incoming(json!({"id":retry["id"],"result":{}})), &media);
        assert_eq!(state.phase, Phase::NeedSession);
    }

    #[test]
    fn a_key_typed_by_the_person_goes_in_the_meta_of_the_method_that_announced_one() {
        let (mut state, media) = (State::default(), Media::new(None));
        let first = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(first[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,
                "authMethods":[
                  {"methodId":"api-key","type":"agent","name":"API Key","_meta":{"api-key":{"provider":"openai"}}},
                  {"methodId":"device","type":"agent","name":"Device code"}]}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"Authentication required"}}),
            )],
        );
        let methods = state.login_methods();
        assert!(methods.iter().any(|m| m.id == "api-key" && m.secret));
        assert!(methods.iter().any(|m| m.id == "device" && !m.secret));
        let login = state.login("api-key", Some("sk-test")).unwrap();
        assert_eq!(login["params"]["_meta"]["api-key"]["apiKey"], "sk-test");
        // A method that announced no such field is not given one.
        let other = state.login("device", Some("sk-test")).unwrap();
        assert!(other["params"].get("_meta").is_none());
    }

    #[test]
    fn the_commands_come_with_the_answer_that_opens_the_session() {
        // Both adapters list them there, not in an update.
        for file in ["acp-v2-claude.jsonl", "acp-v2-codex.jsonl"] {
            let state = replay(file, |_| false);
            assert!(
                state
                    .commands
                    .iter()
                    .any(|command| command["name"] == "mcp"),
                "{file}"
            );
        }
    }

    #[test]
    fn the_servers_of_the_configuration_go_to_the_session_if_the_agent_accepts_their_kind() {
        let (mut state, media) = (State::default(), Media::new(None));
        state.servers = vec![
            json!({"type":"stdio","name":"files","command":"/bin/files","args":[],"env":[]}),
            json!({"type":"http","name":"web","url":"https://x.test/mcp","headers":[]}),
        ];
        let first = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(first[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(json!({"jsonrpc":"2.0","id":1,"result":{
                "protocolVersion":2,"capabilities":{"session":{"mcp":{"http":{}}}}}}))],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        let servers = due[0]["params"]["mcpServers"].as_array().unwrap();
        assert_eq!(
            servers.len(),
            1,
            "a kind the agent did not announce is left out"
        );
        assert_eq!(servers[0]["name"], "web");
    }

    #[test]
    fn an_earlier_conversation_is_taken_up_with_a_resume_that_replays_it() {
        let opening = Opening::Resume("past-1".into());
        let (mut state, media) = initialized(&opening);
        let due = state.take_due("/work", "1", "", &opening);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0]["method"], "session/resume");
        assert_eq!(due[0]["params"]["sessionId"], "past-1");
        assert_eq!(due[0]["params"]["replayFrom"]["type"], "start");
        feed(&mut state, &media, &[out(due[0].clone())]);
        // The updates that replay the history name the session before the answer.
        assert_eq!(state.session_id.as_deref(), Some("past-1"));
        assert_eq!(state.phase, Phase::Opening);
        feed(
            &mut state,
            &media,
            &[
                incoming(json!({"jsonrpc":"2.0","method":"session/update","params":{
                    "sessionId":"past-1","update":{"sessionUpdate":"user_message_chunk",
                    "content":{"type":"text","text":"Earlier question"}}}})),
                incoming(json!({"jsonrpc":"2.0","method":"session/update","params":{
                    "sessionId":"past-1","update":{"sessionUpdate":"replay_complete"}}})),
                incoming(json!({"jsonrpc":"2.0","id":2,"result":{"configOptions":[]}})),
            ],
        );
        assert_eq!(state.phase, Phase::Ready);
        assert_eq!(state.session_id.as_deref(), Some("past-1"));
        // The conversation keeps its own model: nothing is asked of it.
        assert!(state.take_defaults("fast", "high").is_empty());
        assert!(state.take_due("/work", "1", "", &opening).is_empty());
    }

    #[test]
    fn a_copy_is_made_then_resumed_to_replay_it() {
        let opening = Opening::Fork("past-1".into());
        let (mut state, media) = initialized(&opening);
        let due = state.take_due("/work", "1", "", &opening);
        assert_eq!(due[0]["method"], "session/fork");
        assert_eq!(due[0]["params"]["sessionId"], "past-1");
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"copy-1","configOptions":[]}}),
            )],
        );
        // The copy is not the conversation yet: it is resumed to replay it.
        assert_eq!(state.phase, Phase::NeedSession);
        let due = state.take_due("/work", "1", "", &opening);
        assert_eq!(due[0]["method"], "session/resume");
        assert_eq!(due[0]["params"]["sessionId"], "copy-1");
        feed(&mut state, &media, &[out(due[0].clone())]);
        assert_eq!(state.session_id.as_deref(), Some("copy-1"));
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":3,"result":{"configOptions":[]}}),
            )],
        );
        assert_eq!(state.phase, Phase::Ready);
        assert_eq!(state.session_id.as_deref(), Some("copy-1"));
    }

    #[test]
    fn a_conversation_the_agent_refuses_to_resume_ends_the_session_with_a_notice() {
        for opening in [Opening::Resume("gone".into()), Opening::Fork("gone".into())] {
            let (mut state, media) = initialized(&opening);
            let due = state.take_due("/work", "1", "", &opening);
            feed(&mut state, &media, &[out(due[0].clone())]);
            feed(
                &mut state,
                &media,
                &[incoming(
                    json!({"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"No such conversation"}}),
                )],
            );
            assert_eq!(state.phase, Phase::Failed);
            let notice = state.notice.clone().unwrap();
            assert!(notice.contains("could not be"), "{notice}");
            assert!(notice.contains("No such conversation"), "{notice}");
        }
    }

    #[test]
    fn the_replay_of_a_real_conversation_is_rebuilt_once() {
        // Both agents repeat each message: a marker with its id, then its content.
        for (file, session, user, answer) in [
            (
                "acp-v2-codex-resume.jsonl",
                "01a24d12-ca69-7da1-be39-c2dec616f881",
                "Reply with the single word: ok",
                Some("ok"),
            ),
            (
                "acp-v2-claude-resume.jsonl",
                "70ec5a05-a723-416d-944b-d6daa3057b78",
                "/login",
                None,
            ),
        ] {
            // While the history comes, the conversation is not whole.
            let replaying = replay(file, |state| !state.turns.is_empty());
            assert!(replaying.replaying(), "{file}");
            let state = replay(file, |_| false);
            assert!(!state.replaying(), "{file}");
            assert_eq!(state.phase, Phase::Ready, "{file}");
            assert_eq!(state.session_id.as_deref(), Some(session));
            let people: Vec<&Turn> = state
                .turns
                .iter()
                .filter(|turn| turn.role == Role::User)
                .collect();
            assert_eq!(people.len(), 1, "{file}: {:?}", state.turns);
            let text = |turn: &Turn| {
                turn.parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("")
            };
            assert_eq!(text(people[0]), user, "{file}");
            let answers: Vec<String> = state
                .turns
                .iter()
                .filter(|turn| turn.role == Role::Assistant)
                .map(text)
                .collect();
            match answer {
                Some(answer) => assert_eq!(answers, [answer], "{file}"),
                None => assert!(answers.iter().all(String::is_empty), "{file}"),
            }
        }
    }

    #[test]
    fn an_opening_is_kept_as_text_and_only_a_sane_id_is_taken() {
        for opening in [
            Opening::New,
            Opening::Resume("a-b_c.d:1".into()),
            Opening::Fork("01a25bb8-d74f".into()),
        ] {
            assert_eq!(Opening::parse(&opening.encode()), opening);
        }
        assert_eq!(Opening::parse("resume:"), Opening::New);
        assert_eq!(Opening::parse("resume:two words"), Opening::New);
        assert_eq!(Opening::parse("jump:abc"), Opening::New);
        assert_eq!(Opening::Resume("x".into()).source(), Some("x"));
        assert_eq!(Opening::New.source(), None);
        assert!(!valid_session_id(&"a".repeat(201)));
    }

    fn open_from_initialize(state: &mut State, media: &Media) {
        feed(
            state,
            media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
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
        feed(&mut state, &media, &records[..6]);
        // While the agent works, the answer is a draft and the person's
        // message is already a turn.
        assert!(state.working());
        assert_eq!(state.turns.len(), 1);
        assert_eq!(state.turns[0].role, Role::User);
        assert_eq!(state.draft.len(), 1);
        feed(&mut state, &media, &records[6..]);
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
        assert_eq!(state.usage.used, Some(27624));
        assert_eq!(state.usage.last.as_ref().unwrap()["outputTokens"], 96);
    }

    #[test]
    fn reading_the_same_log_again_gives_the_same_conversation() {
        let media = Media::new(None);
        let mut log = vec![
            out(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})),
            incoming(json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2}})),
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
        assert!(
            replayed
                .take_due("/work", "1", "", &Opening::New)
                .is_empty()
        );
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
                "params":{"sessionId":"s1","title":"rm -rf build",
                    "subject":{"type":"tool_call","toolCall":{"toolCallId":"t9","title":"rm -rf build",
                        "name":"Bash","kind":"execute","rawInput":{"command":"rm -rf build"}}},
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
        let reply = state.choose(0).unwrap().remove(0);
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
                "params":{"sessionId":"s1","subject":{"type":"tool_call","toolCall":{"toolCallId":"t"}},
                    "options":[]}}),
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
                ack(3),
                state_update("running", json!({})),
                state_update("idle", json!({"stopReason":"cancelled"})),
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
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0]["id"], 4);
        assert_eq!(due[0]["error"]["code"], -32601);
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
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
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
    }

    #[test]
    fn an_agent_that_does_not_speak_protocol_2_ends_the_session() {
        let (mut state, media) = (State::default(), Media::new(None));
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due[0]["params"]["protocolVersion"], 2);
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}),
            )],
        );
        assert_eq!(state.phase, Phase::Failed);
        assert!(state.notice.as_deref().unwrap().contains("protocol 2"));
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
    }

    #[test]
    fn a_helper_works_until_its_own_state_says_it_is_idle_or_the_agent_ends() {
        let (mut state, media) = ready_state();
        let child = |body: Value| {
            incoming(json!({"jsonrpc":"2.0","method":"session/update",
                "params":{"sessionId":"s1","update":body}}))
        };
        feed(
            &mut state,
            &media,
            &[
                child(json!({"sessionUpdate":"subagent_update","sessionId":"h1","title":"Look"})),
                child(json!({"sessionUpdate":"subagent_update","sessionId":"h2","title":"Wait"})),
                child(json!({"sessionUpdate":"subagent_update","sessionId":"h1",
                    "state":{"state":"idle","stopReason":"end_turn"}})),
            ],
        );
        assert!(!state.helpers["h1"].working());
        assert!(state.helpers["h2"].working());
        assert_eq!(state.helpers["h1"].title, "Look");
        feed(
            &mut state,
            &media,
            &[json!({"d":"exit","code":1,"stderr":""})],
        );
        assert!(!state.helpers["h2"].working());
    }

    fn helper_update(body: Value) -> Value {
        incoming(json!({"jsonrpc":"2.0","method":"session/update",
            "params":{"sessionId":"h1","update":body}}))
    }

    fn idle_helper_with_commands(commands: Value) -> Value {
        update(json!({"sessionUpdate":"subagent_update","sessionId":"h1",
            "state":{"state":"idle","stopReason":"end_turn","background":commands}}))
    }

    #[test]
    fn a_helper_that_waits_for_its_commands_still_works() {
        let (mut state, media) = ready_state();
        feed(
            &mut state,
            &media,
            &[
                update(json!({"sessionUpdate":"subagent_update","sessionId":"h1","title":"Tests"})),
                idle_helper_with_commands(json!([{"type":"terminal","terminalId":"t1"}])),
                // Its own update does not list the commands.
                helper_update(json!({"sessionUpdate":"state_update","state":"idle"})),
            ],
        );
        assert!(state.helpers["h1"].working());
        feed(&mut state, &media, &[idle_helper_with_commands(json!([]))]);
        assert!(!state.helpers["h1"].working());
    }

    #[test]
    fn a_helper_finishes_when_its_last_background_terminal_exits() {
        let (mut state, media) = ready_state();
        let exit = |id: &str| {
            helper_update(json!({"sessionUpdate":"terminal_update",
                "terminalId":id,"exitStatus":{"exitCode":0}}))
        };
        let idle = idle_helper_with_commands(json!([
            {"type":"terminal","terminalId":"t1"},
            {"type":"terminal","terminalId":"t2"}
        ]));
        feed(&mut state, &media, &[idle.clone(), exit("t1")]);
        assert_eq!(state.helpers["h1"].view()["working"], true);
        feed(&mut state, &media, &[exit("t2")]);
        assert_eq!(state.helpers["h1"].view()["working"], false);
        // The parent can replay an older list after the exit.
        feed(&mut state, &media, &[idle]);
        assert_eq!(state.helpers["h1"].view()["working"], false);
    }

    #[test]
    fn a_helper_that_waits_for_a_helper_of_its_own_still_works() {
        let (mut state, media) = ready_state();
        let nested = |body: Value| {
            incoming(json!({"jsonrpc":"2.0","method":"session/update",
                "params":{"sessionId":"h2","update":body}}))
        };
        feed(
            &mut state,
            &media,
            &[
                update(json!({"sessionUpdate":"subagent_update","sessionId":"h1","title":"Lead"})),
                helper_update(
                    json!({"sessionUpdate":"subagent_update","sessionId":"h2","title":"Tests"}),
                ),
                idle_helper_with_commands(json!([
                    {"type":"subagent","sessionId":"h1"},
                    {"type":"subagent","sessionId":"h2"}
                ])),
            ],
        );
        assert_eq!(state.helpers["h2"].title, "Tests");
        // It waits for the helper it started, not for itself.
        assert!(state.helpers["h1"].working());
        feed(
            &mut state,
            &media,
            &[nested(
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
            )],
        );
        assert!(!state.helpers["h2"].working());
        assert!(!state.helpers["h1"].working());
        let finished = |id: &str| {
            state.draft.iter().any(
                |part| matches!(part, Part::Tool(tool) if tool.id == id && tool.output.is_some()),
            )
        };
        assert!(finished("h1") && finished("h2"));
    }

    #[test]
    fn a_parent_can_report_the_end_of_a_nested_helper() {
        let (mut state, media) = ready_state();
        feed(
            &mut state,
            &media,
            &[
                idle_helper_with_commands(json!([{"type":"subagent","sessionId":"h2"}])),
                helper_update(json!({"sessionUpdate":"subagent_update","sessionId":"h2",
                "state":{"state":"idle","stopReason":"end_turn"}})),
            ],
        );
        assert!(!state.helpers["h1"].working());
        assert!(!state.helpers["h2"].working());
    }

    #[test]
    fn an_error_or_cancellation_ends_the_wait_for_commands() {
        for reason in ["error", "cancelled"] {
            let (mut state, media) = ready_state();
            feed(
                &mut state,
                &media,
                &[
                    idle_helper_with_commands(json!([{"type":"terminal","terminalId":"t1"}])),
                    helper_update(
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":reason}),
                    ),
                ],
            );
            assert!(!state.helpers["h1"].working());
            let Part::Tool(tool) = &state.draft[0] else {
                panic!("expected helper call")
            };
            assert_eq!(tool.output.as_ref().unwrap().error, reason == "error");
        }
    }

    #[test]
    fn a_helper_the_agent_no_longer_sees_is_not_shown_as_working() {
        let (mut state, media) = ready_state();
        feed(
            &mut state,
            &media,
            &[
                update(
                    json!({"sessionUpdate":"subagent_update","sessionId":"h1","title":"Review",
                    "state":{"state":"running","background":[{"type":"terminal","terminalId":"t1"}]}}),
                ),
                update(json!({"sessionUpdate":"subagent_update","sessionId":"h1",
                    "state":{"state":"unknown"}})),
            ],
        );
        assert!(!state.helpers["h1"].working());
        assert!(state.helpers["h1"].background_terminals.is_empty());
        // A state of the agent's own leaves what was known.
        feed(
            &mut state,
            &media,
            &[update(
                json!({"sessionUpdate":"subagent_update","sessionId":"h1",
                "state":{"state":"running"}}),
            )],
        );
        feed(
            &mut state,
            &media,
            &[update(
                json!({"sessionUpdate":"subagent_update","sessionId":"h1",
                "state":{"state":"_paused"}}),
            )],
        );
        assert!(state.helpers["h1"].working());
    }

    #[test]
    fn a_failed_start_and_an_exit_leave_a_notice() {
        let (mut state, media) = (State::default(), Media::new(None));
        let due = state.take_due("/work", "1", "", &Opening::New);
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
                ack(3),
                state_update("running", json!({})),
                update(
                    json!({"sessionUpdate":"agent_message_chunk","messageId":"a","content":{"type":"text","text":"working"}}),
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
        open_with_modes(&mut state, &media);
        assert_eq!(state.mode.as_deref(), Some("auto"));
        assert_eq!(state.modes.len(), 2);
        assert!(state.set_mode("unknown").is_none());
        let message = state.set_mode("bypassPermissions").unwrap();
        assert_eq!(message["method"], "session/set_config_option");
        assert_eq!(message["params"]["configId"], "mode");
        assert_eq!(message["params"]["value"], "bypassPermissions");
        feed(&mut state, &media, &[out(message.clone())]);
        // The agent says the new mode, and the model, with the options.
        feed(
            &mut state,
            &media,
            &[update(
                json!({"sessionUpdate":"config_option_update","configOptions":[
                {"configId":"model","category":"model","currentValue":"opus",
                    "options":[{"value":"opus","name":"Opus 5.5"}]},
                {"configId":"mode","category":"mode","currentValue":"plan","options":[{"value":"plan"}]}]}),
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
                    json!({"sessionUpdate":"plan_update","plan":{"type":"items",
                        "entries":[{"content":"Do it","status":status,"priority":"high"}]}}),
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

    fn ask(id: u64, schema: Value, message: &str) -> Value {
        incoming(
            json!({"jsonrpc":"2.0","id":id,"method":"elicitation/create",
            "params":{"mode":"form","sessionId":"s1","message":message,"requestedSchema":schema}}),
        )
    }

    /// The form the Claude adapter builds for `AskUserQuestion`.
    fn two_questions() -> Value {
        json!({"type":"object","properties":{
            "question_0":{"type":"string","title":"Color","description":"Which color?",
                "oneOf":[{"const":"Red","title":"Red","description":"Warm"},
                         {"const":"Blue","title":"Blue"}]},
            "question_0_custom":{"type":"string","title":"Other"},
            "question_1":{"type":"array","title":"Extras","description":"Which extras?",
                "items":{"anyOf":[{"const":"A","title":"A"},{"const":"B","title":"B"}]}},
            "question_1_custom":{"type":"string","title":"Other"}}})
    }

    fn ready_state() -> (State, Media) {
        let (mut state, media) = (State::default(), Media::new(None));
        open(&mut state, &media);
        (state, media)
    }

    #[test]
    fn the_client_offers_forms_and_links_but_no_tools() {
        let mut state = State::default();
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(
            due[0]["params"]["capabilities"],
            json!({"elicitation": {"form": {}, "url": {}}})
        );
    }

    #[test]
    fn questions_are_asked_one_at_a_time_and_answered_in_one_reply() {
        let (mut state, media) = ready_state();
        feed(
            &mut state,
            &media,
            &[ask(
                7,
                two_questions(),
                "Please answer the following questions.",
            )],
        );
        let menu = state.menu().expect("a question is waiting");
        assert_eq!(menu.title, "Color");
        assert_eq!(menu.question, "Which color?");
        assert!(!menu.multiple);
        let labels: Vec<_> = menu.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Red", "Blue", "Other"]);
        assert_eq!(menu.options[0].detail, "Warm");

        // The first answer sends nothing yet: the form goes back whole.
        assert_eq!(state.choose(1), Some(vec![]));
        let menu = state.menu().unwrap();
        assert_eq!(menu.title, "Extras");
        assert!(menu.multiple);
        let labels: Vec<_> = menu.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["A", "B", "Submit"]);

        // Choosing ticks, and ticking twice unticks.
        assert_eq!(state.choose(0), Some(vec![]));
        assert_eq!(state.menu().unwrap().options[0].checked, Some(true));
        assert_eq!(state.choose(1), Some(vec![]));
        assert_eq!(state.choose(0), Some(vec![]));
        let reply = state.submit().unwrap();
        assert_eq!(
            reply,
            vec![json!({"jsonrpc":"2.0","id":7,"result":{"action":"accept",
                "content":{"question_0":"Blue","question_1":["B"]}}})]
        );
        assert!(state.menu().is_none());

        // The log shows our reply: the question is gone for good.
        feed(&mut state, &media, &[out(reply[0].clone())]);
        assert!(state.elicitation.is_none());
    }

    #[test]
    fn a_question_can_be_answered_in_words() {
        let (mut state, media) = ready_state();
        let one = json!({"type":"object","properties":{
            "question_0":{"type":"string","oneOf":[{"const":"Yes","title":"Yes"}]},
            "question_0_custom":{"type":"string","title":"Other"}}});
        feed(&mut state, &media, &[ask(8, one, "Continue?")]);
        let menu = state.menu().unwrap();
        // One question: it is the message.
        assert_eq!(menu.question, "Continue?");
        assert_eq!(
            state.other(0, "no"),
            None,
            "not the place of the free answer"
        );
        let reply = state.other(1, "  maybe  ").unwrap();
        assert_eq!(
            reply[0]["result"],
            json!({"action":"accept","content":{"question_0_custom":"maybe"}})
        );
    }

    #[test]
    fn interrupting_cancels_a_question() {
        let (mut state, media) = ready_state();
        feed(&mut state, &media, &[ask(9, two_questions(), "?")]);
        let messages = state.interrupt();
        assert_eq!(
            messages[0],
            json!({"jsonrpc":"2.0","id":9,"result":{"action":"cancel"}})
        );
        assert!(state.menu().is_none());
    }

    #[test]
    fn a_form_that_cannot_be_shown_is_cancelled_once() {
        let (mut state, media) = ready_state();
        // A number cannot be asked: only choices and words can.
        let number_field = json!({"type":"object","properties":{"age":{"type":"number"}}});
        feed(&mut state, &media, &[ask(5, number_field, "Age?")]);
        assert!(state.menu().is_none());
        let url = incoming(json!({"jsonrpc":"2.0","id":6,"method":"elicitation/create",
            "params":{"mode":"other","message":"Sign in"}}));
        feed(&mut state, &media, &[url]);
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due.len(), 2);
        assert_eq!(due[0]["result"], json!({"action":"cancel"}));
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
        // Replaying a log that holds our reply does not send it again.
        let (mut again, media) = ready_state();
        feed(
            &mut again,
            &media,
            &[
                ask(5, json!({"type":"object","properties":{}}), "x"),
                out(due[0].clone()),
            ],
        );
        assert!(again.take_due("/work", "1", "", &Opening::New).is_empty());
    }

    #[test]
    fn a_question_shown_before_its_input_is_known_becomes_a_question() {
        let (mut state, media) = ready_state();
        feed(
            &mut state,
            &media,
            &[
                update(json!({"toolCallId":"q1","name":"AskUserQuestion",
                "sessionUpdate":"tool_call_update","title":"AskUserQuestion","kind":"other","status":"pending","rawInput":{}})),
                update(json!({"toolCallId":"q1",
                "sessionUpdate":"tool_call_update","rawInput":{"questions":[{"header":"H","question":"Q?",
                    "multiSelect":false,"options":[{"label":"A","description":"a"}]}]}})),
            ],
        );
        assert!(
            matches!(&state.draft[0], Part::Question(question) if question.items[0].question == "Q?")
        );
        feed(
            &mut state,
            &media,
            &[update(
                json!({"toolCallId":"q1","sessionUpdate":"tool_call_update",
            "status":"completed","rawOutput":"User has answered your questions: \"Q?\"=\"A\"."}),
            )],
        );
        assert!(matches!(&state.draft[0], Part::Question(question) if question.answer.is_some()));
    }

    #[test]
    fn a_permission_shows_the_plan_or_the_diff_the_agent_attaches() {
        let (mut state, media) = ready_state();
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":4,"method":"session/request_permission",
            "params":{"sessionId":"s1","options":[{"optionId":"allow","name":"Yes","kind":"allow_once"}],
            "subject":{"type":"tool_call","toolCall":{"toolCallId":"t","name":"Edit","title":"Edit a.rs",
                "rawInput":{"file_path":"/a.rs"},
                "content":[{"type":"diff","patch":{"format":"git_patch","text":"- one\n+ 1"}}]}}}}),
            )],
        );
        assert_eq!(state.menu().unwrap().body, "/a.rs\n\n- one\n+ 1");
        feed(
            &mut state,
            &media,
            &[out(json!({"jsonrpc":"2.0","id":4,"result":{}}))],
        );
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":5,"method":"session/request_permission",
            "params":{"sessionId":"s1","options":[{"optionId":"allow","name":"Yes","kind":"allow_once"}],
            "subject":{"type":"tool_call","toolCall":{"toolCallId":"p","name":"ExitPlanMode",
                "title":"Approve Plan","rawInput":{},
                "content":[{"type":"content","content":{"type":"text","text":"1. Do it"}}]}}}}),
            )],
        );
        let menu = state.menu().unwrap();
        assert_eq!(menu.title, "Ready to code?");
        assert!(menu.body.ends_with("1. Do it"));
    }

    #[test]
    fn concurrent_permissions_and_forms_are_not_overwritten() {
        let (mut state, media) = ready_state();
        for id in [10, 11] {
            state.apply(
                &incoming(json!({"id":id,"method":"session/request_permission",
                "params":{"subject":{"type":"tool_call","toolCall":{"title":format!("tool {id}")}},
                    "options":[{"optionId":"allow","name":"Yes"}]}})),
                &media,
            );
        }
        assert_eq!(state.menu().unwrap().body, "tool 10");
        let reply = state.choose(0).unwrap().remove(0);
        assert_eq!(reply["id"], 10);
        state.apply(&out(reply), &media);
        assert_eq!(state.menu().unwrap().body, "tool 11");
        for id in [12, 13] {
            state.apply(&ask(id, two_questions(), "Questions"), &media);
        }
        assert!(state.choose(0).unwrap().is_empty());
        let reply = state.submit().unwrap().remove(0);
        assert_eq!(reply["id"], 12);
        state.apply(&out(reply), &media);
        assert_eq!(state.menu().unwrap().title, "Color");
        let cancelled = state.interrupt();
        assert_eq!(cancelled[0]["id"], 13);
        assert_eq!(cancelled[1]["id"], 11);
        for reply in cancelled {
            state.apply(&out(reply), &media);
        }
        assert!(state.menu().is_none());
        assert!(state.permissions.is_empty());
        assert!(state.elicitations.is_empty());
    }

    /// A session that offers two modes, opened and waiting for the log to be
    /// caught up.
    fn open_with_modes(state: &mut State, media: &Media) {
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(json!({"id":1,"result":{"protocolVersion":2}}))],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(
                json!({"id":2,"result":{"sessionId":"s1","configOptions":[
                {"configId":"mode","category":"mode","currentValue":"auto","options":[
                    {"value":"auto","name":"Auto"},
                    {"value":"bypassPermissions","name":"Bypass"}]}]}}),
            )],
        );
    }

    #[test]
    fn the_mode_of_the_configuration_is_asked_once_the_session_is_open() {
        let (mut state, media) = (State::default(), Media::new(None));
        open_with_modes(&mut state, &media);
        let due = state.take_due("/work", "1", "bypassPermissions", &Opening::New);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0]["method"], "session/set_config_option");
        assert_eq!(due[0]["params"]["configId"], "mode");
        assert_eq!(due[0]["params"]["value"], "bypassPermissions");
        // Once, however often the session asks what it owes.
        assert!(
            state
                .take_due("/work", "1", "bypassPermissions", &Opening::New)
                .is_empty()
        );

        // After a restart the log shows the request: it is not made again.
        let mut again = State::default();
        open_with_modes(&mut again, &media);
        feed(&mut again, &media, &[out(due[0].clone())]);
        assert!(
            again
                .take_due("/work", "1", "bypassPermissions", &Opening::New)
                .is_empty()
        );
    }

    #[test]
    fn a_mode_the_agent_does_not_offer_leaves_its_default() {
        let (mut state, media) = (State::default(), Media::new(None));
        open_with_modes(&mut state, &media);
        assert!(
            state
                .take_due("/work", "1", "nonsense", &Opening::New)
                .is_empty()
        );
        assert_eq!(state.mode.as_deref(), Some("auto"));
        // Nor is it asked later, if the agent started in the mode already.
        let mut same = State::default();
        open_with_modes(&mut same, &media);
        assert!(
            same.take_due("/work", "1", "auto", &Opening::New)
                .is_empty()
        );
    }

    #[test]
    fn without_a_mode_of_the_configuration_nothing_is_asked() {
        let (mut state, media) = (State::default(), Media::new(None));
        open_with_modes(&mut state, &media);
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
    }

    /// An agent that wants a login before it opens a session, as Codex does.
    fn open_needing_login(state: &mut State, media: &Media) -> Vec<Value> {
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(
                json!({"id":1,"result":{"protocolVersion":2,"authMethods":[
                {"id":"chatgpt","name":"Login with ChatGPT"},
                {"type":"env_var","id":"codex-api-key","name":"Use CODEX_API_KEY",
                    "vars":[{"name":"CODEX_API_KEY"}]},
                {"type":"env_var","id":"openai-api-key","name":"Use OPENAI_API_KEY",
                    "vars":[{"name":"OPENAI_API_KEY"}]}]}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due[0]["method"], "session/new");
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(
                json!({"id":2,"error":{"code":-32000,"message":"Authentication required"}}),
            )],
        );
        due
    }

    #[test]
    fn an_agent_that_wants_a_login_is_tried_with_its_environment_methods_in_order() {
        let (mut state, media) = (State::default(), Media::new(None));
        open_needing_login(&mut state, &media);
        assert_eq!(state.phase, Phase::NeedAuth);
        // The method that needs a person is skipped; the first of the
        // environment comes first.
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due[0]["method"], "auth/login");
        assert_eq!(due[0]["params"]["methodId"], "codex-api-key");
        assert!(
            state.take_due("/work", "1", "", &Opening::New).is_empty(),
            "asked once"
        );
        feed(&mut state, &media, &[out(due[0].clone())]);
        // The agent does not have that variable: the next one is tried.
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"id":3,"error":{"code":-32602,"message":"missing"}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due[0]["params"]["methodId"], "openai-api-key");
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(&mut state, &media, &[incoming(json!({"id":4,"result":{}}))]);
        // Accepted: the session is asked for again, and opens.
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert_eq!(due[0]["method"], "session/new");
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(json!({"id":5,"result":{"sessionId":"s1"}}))],
        );
        assert_eq!(state.phase, Phase::Ready);
    }

    #[test]
    fn a_login_nobody_can_give_ends_the_session_with_what_to_do() {
        let (mut state, media) = (State::default(), Media::new(None));
        open_needing_login(&mut state, &media);
        for (id, method) in [(3, "codex-api-key"), (4, "openai-api-key")] {
            let due = state.take_due("/work", "1", "", &Opening::New);
            assert_eq!(due[0]["params"]["methodId"], method);
            feed(&mut state, &media, &[out(due[0].clone())]);
            feed(
                &mut state,
                &media,
                &[incoming(
                    json!({"id":id,"error":{"code":-32602,"message":"missing"}}),
                )],
            );
        }
        assert_eq!(state.phase, Phase::Failed);
        let notice = state.notice.clone().unwrap();
        assert!(
            notice.contains("CODEX_API_KEY or OPENAI_API_KEY"),
            "{notice}"
        );
        assert!(notice.contains("Login with ChatGPT"), "{notice}");
    }

    #[test]
    fn a_login_that_does_not_help_is_not_tried_again_and_replays_the_same() {
        let (mut state, media) = (State::default(), Media::new(None));
        let records = |state: &mut State| {
            open_needing_login(state, &media);
            let due = state.take_due("/work", "1", "", &Opening::New);
            feed(state, &media, &[out(due[0].clone())]);
            feed(state, &media, &[incoming(json!({"id":3,"result":{}}))]);
            let due = state.take_due("/work", "1", "", &Opening::New);
            feed(state, &media, &[out(due[0].clone())]);
            // Logged in, and the agent still refuses: the end.
            feed(
                state,
                &media,
                &[incoming(
                    json!({"id":4,"error":{"code":-32000,"message":"Authentication required"}}),
                )],
            );
        };
        records(&mut state);
        assert_eq!(state.phase, Phase::Failed);
        assert_eq!(state.notice.as_deref(), Some("Authentication required"));
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
    }

    #[test]
    fn another_error_of_session_new_is_not_a_login() {
        let (mut state, media) = (State::default(), Media::new(None));
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"id":1,"result":{"protocolVersion":2,"authMethods":[
            {"type":"env_var","id":"k","name":"Key","vars":[{"name":"K"}]}]}}),
            )],
        );
        let due = state.take_due("/work", "1", "", &Opening::New);
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"id":2,"error":{"code":-32603,"message":"boom"}}),
            )],
        );
        assert_eq!(state.phase, Phase::Failed);
        assert_eq!(state.notice.as_deref(), Some("boom"));
    }

    fn settings() -> Value {
        json!([
            {"configId":"model","name":"Model","category":"model","type":"select","currentValue":"a",
             "options":[{"value":"a","name":"A","description":"first"},{"value":"b","name":"B"}]},
            {"configId":"effort","name":"Effort","category":"thought_level","currentValue":"low",
             "options":[{"group":"g","name":"Group","options":[{"value":"low","name":"Low"},{"value":"high","name":"High"}]}]},
            {"configId":"flag","name":"Flag","category":"other","type":"boolean","currentValue":true}
        ])
    }

    #[test]
    fn the_settings_of_a_session_are_kept_and_one_can_be_changed() {
        let (mut state, media) = ready_state();
        // A session that reports its settings when it opens.
        let due = state.take_due("/work", "1", "", &Opening::New);
        assert!(due.is_empty());
        state.apply(
            &update(json!({"sessionUpdate":"config_option_update","configOptions":settings()})),
            &media,
        );
        // Lists of values are kept (a group is flattened); other kinds are not.
        let ids: Vec<_> = state
            .config
            .iter()
            .map(|option| option.id.as_str())
            .collect();
        assert_eq!(ids, ["model", "effort"]);
        assert_eq!(state.config[1].choices.len(), 2);
        assert_eq!(state.config[0].current, "a");

        // A known value is asked for; anything else is refused.
        assert!(state.set_config("model", "nope").is_none());
        assert!(state.set_config("unknown", "a").is_none());
        let request = state.set_config("model", "b").unwrap();
        assert_eq!(request["method"], "session/set_config_option");
        assert_eq!(request["params"]["configId"], "model");
        assert_eq!(request["params"]["value"], "b");
        feed(&mut state, &media, &[out(request.clone())]);
        // The answer carries the settings as they are now.
        let mut changed = settings();
        changed[0]["currentValue"] = json!("b");
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"id":request["id"],"result":{"configOptions":changed}}),
            )],
        );
        assert_eq!(state.config[0].current, "b");
        assert_eq!(state.model.as_deref(), Some("B"));
    }

    #[test]
    fn the_reason_of_an_error_is_shown_with_its_message() {
        let plain = json!({"code":-1,"message":"Not allowed"});
        assert_eq!(error_text(&plain), "Not allowed");
        let text = json!({"code":-32603,"message":"Internal error","data":"model not found"});
        assert_eq!(error_text(&text), "Internal error: model not found");
        // Codex wraps the answer of the service in JSON.
        let wrapped = json!({"code":-32603,"message":"Internal error","data":{
            "message":"{\"error\":{\"message\":\"The model is not supported\"}}"}});
        assert_eq!(
            error_text(&wrapped),
            "Internal error: The model is not supported"
        );
        assert_eq!(error_text(&json!({})), "The agent returned an error");
    }

    #[test]
    fn the_model_and_the_effort_of_the_configuration_are_asked_once_and_may_change_after() {
        let (mut state, media) = ready_state();
        state.apply(
            &update(json!({"sessionUpdate":"config_option_update","configOptions":settings()})),
            &media,
        );
        // By value, or by the name the agent shows (whatever the case).
        let due = state.take_defaults("b", "HIGH");
        assert_eq!(due.len(), 2);
        assert_eq!(due[0]["params"]["configId"], "model");
        assert_eq!(due[0]["params"]["value"], "b");
        assert_eq!(due[1]["params"]["configId"], "effort");
        assert_eq!(due[1]["params"]["value"], "high");
        // Once.
        assert!(state.take_defaults("b", "high").is_empty());
        // After a restart the log shows the requests: not made again.
        let (mut again, media) = ready_state();
        again.apply(
            &update(json!({"sessionUpdate":"config_option_update","configOptions":settings()})),
            &media,
        );
        again.apply(&out(due[0].clone()), &media);
        assert!(again.take_defaults("b", "high").is_empty());
    }

    #[test]
    fn a_model_the_agent_does_not_offer_or_already_uses_is_not_asked() {
        let (mut state, media) = ready_state();
        state.apply(
            &update(json!({"sessionUpdate":"config_option_update","configOptions":settings()})),
            &media,
        );
        // "a" is in use, and "nonsense" is not offered: nothing to ask.
        assert!(state.take_defaults("a", "nonsense").is_empty());
        let (mut none, _) = ready_state();
        assert!(none.take_defaults("", "").is_empty());
    }

    /// Replays a trace captured from a real adapter, until
    /// `stop` says so (or to the end).
    fn replay(file: &str, mut stop: impl FnMut(&State) -> bool) -> State {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(file);
        let media = Media::new(None);
        let mut state = State::default();
        for line in std::fs::read_to_string(path).unwrap().lines() {
            state.apply(&serde_json::from_str::<Value>(line).unwrap(), &media);
            if stop(&state) {
                break;
            }
        }
        state
    }

    fn tool_named<'a>(state: &'a State, name: &str) -> Option<&'a Tool> {
        state
            .turns
            .iter()
            .flat_map(|turn| &turn.parts)
            .chain(&state.draft)
            .find_map(|part| match part {
                Part::Tool(tool) if tool.name == name => Some(tool),
                _ => None,
            })
    }

    #[test]
    fn a_real_session_of_the_claude_adapter_is_followed_to_its_end() {
        let state = replay("acp-v2-claude.jsonl", |_| false);
        assert_eq!(state.phase, Phase::Ready);
        assert!(!state.working(), "the agent says it is idle");
        assert!(state.permission.is_none() && state.elicitation.is_none());
        assert!(state.notice.is_none());
        // The mode is a setting in protocol 2, and the settings are kept.
        assert_eq!(state.modes.len(), 5);
        assert_eq!(state.mode.as_deref(), Some("bypassPermissions"));
        assert!(state.config.iter().any(|option| option.category == "model"));
        assert!(
            state
                .config
                .iter()
                .any(|option| option.category == "thought_level")
        );
        // Each message of the person is shown once, though the agent echoes it.
        let people = state
            .turns
            .iter()
            .filter(|turn| turn.role == Role::User)
            .count();
        assert_eq!(people, 5);
        // A call is created by its first update.
        let write = tool_named(&state, "Write").expect("the file was written");
        assert_eq!(write.kind, ToolKind::Write);
        assert!(write.output.is_some());
        // Two helpers, each a session of its own, each with the report it gave.
        assert_eq!(state.helpers.len(), 2);
        assert!(state.helpers.values().all(|helper| !helper.working()));
        let reports: Vec<String> = state
            .turns
            .iter()
            .flat_map(|turn| &turn.parts)
            .filter_map(|part| match part {
                Part::Tool(tool) if tool.kind == ToolKind::Agent => {
                    tool.output.as_ref().map(|output| output.text.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(reports.len(), 2);
        assert!(reports[0].contains("cowork1"), "{reports:?}");
        // The command that ran in the background printed and ended.
        assert!(state.terminals.values().any(|terminal| terminal.exited));
        // It is no longer listed as working, and it stays known as ended.
        let ended = state.background_terminals(|_| true);
        assert!(!ended.is_empty());
        assert!(
            ended
                .iter()
                .all(|entry| entry["listed"] == false && entry["running"] == false)
        );
        // Nothing is owed to the agent that the log does not show.
        let mut state = state;
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
    }

    #[test]
    fn a_command_in_the_background_is_listed_while_the_agent_is_idle() {
        // The agent is idle, and the command goes on: that is the state the
        // page lists it in.
        let state = replay("acp-v2-claude.jsonl", |state| {
            !state.working() && !state.background_terminals(|_| true).is_empty()
        });
        let listed = state.background_terminals(|_| true);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["command"], "sleep 8 && echo finished");
        assert_eq!(listed[0]["running"], true);
        assert_eq!(listed[0]["cancelable"], true);
        // The person can stop it, naming the session that reports it.
        let mut state = state;
        let request = state
            .cancel_terminal(listed[0]["id"].as_str().unwrap())
            .unwrap();
        assert_eq!(request["method"], "terminal/cancel");
        assert_eq!(
            request["params"]["sessionId"],
            state.session_id.clone().unwrap()
        );
        assert!(state.cancel_terminal("unknown").is_none());
    }

    #[test]
    fn a_command_that_ended_stays_known_with_what_it_printed() {
        let state = replay("acp-v2-claude.jsonl", |_| false);
        let ended = state.background_terminals(|_| true);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0]["command"], "sleep 8 && echo finished");
        assert_eq!(ended[0]["running"], false);
        assert!(ended[0]["output"].as_str().unwrap().contains("finished"));
        // A page that does not show it does not get its output.
        assert!(
            state.background_terminals(|_| false)[0]
                .get("output")
                .is_none()
        );
        // Nothing to stop any more.
        let mut state = state;
        assert!(
            state
                .cancel_terminal(ended[0]["id"].as_str().unwrap())
                .is_none()
        );
    }

    #[test]
    fn a_helper_is_shown_by_its_last_steps_only() {
        let steps = |count: usize| -> Vec<Part> {
            (0..count)
                .map(|n| Part::Text {
                    text: format!("step {n}"),
                })
                .collect()
        };
        let helper = |count: usize| Helper {
            title: "Look".into(),
            prompt: "Look around".into(),
            background: false,
            parts: steps(count),
            message_id: None,
            running: false,
            background_terminals: HashSet::new(),
            background_helpers: HashSet::new(),
            report: None,
            cancelable: false,
            rev: 1,
        };
        let short = helper(HELPER_PARTS).view();
        assert_eq!(short["omitted"], 0);
        let long = helper(HELPER_PARTS + 12).view();
        assert_eq!(long["omitted"], 12);
        let kept = long["turns"][1]["parts"].as_array().unwrap();
        assert_eq!(kept.len(), HELPER_PARTS);
        // A page that does not show it gets what it is, not its steps.
        let header = helper(HELPER_PARTS + 12).header();
        assert!(header.get("turns").is_none() && header.get("draft").is_none());
        assert_eq!(header["prompt"], "Look around");
        assert_eq!(header["title"], long["title"]);
        assert_eq!(kept[0]["text"], "step 12");
        // What the view leaves out is asked for in pieces, from the one before it.
        let helper = helper(200);
        let (from, steps) = helper.steps(100, 150);
        assert_eq!((from, steps.len()), (100, 50));
        let (from, steps) = helper.steps(0, 200);
        assert_eq!((from, steps.len()), (0, MAX_HELPER_RANGE));
        assert!(helper.steps(500, 600).1.is_empty());
    }

    #[test]
    fn helpers_are_known_though_the_agent_never_lists_them_in_the_background() {
        // Codex starts its helpers without listing them as background work; the
        // page still shows what each of them does.
        let state = replay("acp-v2-codex.jsonl", |_| false);
        assert!(!state.helpers.is_empty());
        assert!(state.helpers.values().all(|helper| !helper.background));
        assert!(
            state
                .helpers
                .values()
                .all(|helper| !helper.title.is_empty())
        );
    }

    #[test]
    fn a_helper_in_the_background_is_one_the_agent_lists_as_such() {
        let state = replay("acp-v2-claude.jsonl", |state| {
            state
                .helpers
                .values()
                .any(|helper| helper.working() && helper.background)
        });
        let (id, helper) = state
            .helpers
            .iter()
            .find(|(_, helper)| helper.background)
            .unwrap();
        assert_eq!(helper.title, "Run sleep then echo");
        // Its call is in the conversation, named by the helper's session.
        assert!(matches!(
            state.draft.iter().find(|part| matches!(part, Part::Tool(tool) if &tool.id == id)),
            Some(Part::Tool(tool)) if tool.kind == ToolKind::Agent
        ));
        // The person can stop it.
        assert!(helper.cancelable);
    }

    #[test]
    fn a_real_session_of_the_codex_adapter_is_followed_to_its_end() {
        let mut state = replay("acp-v2-codex.jsonl", |_| false);
        assert!(!state.working());
        // Its settings have their own names; the mode is found by its kind.
        let ids: Vec<&str> = state
            .config
            .iter()
            .map(|option| option.id.as_str())
            .collect();
        assert!(ids.contains(&"reasoning_effort"), "{ids:?}");
        assert_eq!(state.modes.len(), 4);
        // The session was put in read-only mode by the trace itself.
        assert_eq!(state.mode.as_deref(), Some("read-only"));
        // A helper is a session with a title, and its report is its result.
        assert_eq!(state.helpers.len(), 1);
        let helper = state.helpers.values().next().unwrap();
        assert_eq!(helper.title, "Hostname");
        assert!(!helper.working());
        assert!(state.terminals.values().any(|terminal| terminal.exited));
        assert!(state.take_due("/work", "1", "", &Opening::New).is_empty());
    }

    #[test]
    fn a_change_of_mode_is_a_change_of_setting() {
        let mut state = replay("acp-v2-claude.jsonl", |_| false);
        let request = state.set_mode("plan").unwrap();
        assert_eq!(request["method"], "session/set_config_option");
        assert_eq!(request["params"]["configId"], "mode");
        assert_eq!(request["params"]["type"], "id");
        assert_eq!(request["params"]["value"], "plan");
        assert!(state.set_mode("nonsense").is_none());
    }

    #[test]
    fn a_tool_the_name_does_not_tell_has_the_kind_the_standard_gives() {
        let (mut state, media) = (State::default(), Media::new(None));
        let call = |kind: &str| {
            update(
                json!({"sessionUpdate":"tool_call_update","toolCallId":kind,"name":"mystery",
                "title":"Do it","kind":kind,"status":"pending","rawInput":{"command":"ls"}}),
            )
        };
        for kind in ["execute", "read", "search", "other"] {
            state.apply(&call(kind), &media);
        }
        let kinds: Vec<ToolKind> = state
            .draft
            .iter()
            .filter_map(|part| match part {
                Part::Tool(tool) => Some(tool.kind),
                _ => None,
            })
            .collect();
        assert_eq!(
            kinds,
            [
                ToolKind::Shell,
                ToolKind::Read,
                ToolKind::Search,
                ToolKind::Other
            ]
        );
        // A later patch does not lose it.
        state.apply(
            &update(
                json!({"sessionUpdate":"tool_call_update","toolCallId":"execute",
                "rawInput":{"command":"ls -l"}}),
            ),
            &media,
        );
        assert!(matches!(&state.draft[0], Part::Tool(tool) if tool.kind == ToolKind::Shell));
    }

    /// The question Codex asked in the captured session.
    fn codex_question() -> Value {
        json!({"type":"object","properties":{
            "question_0":{"title":"Which do you prefer, tea or coffee?",
                "_meta":{"codex":{"isOther":true,"isSecret":false}},"type":"string",
                "oneOf":[{"const":"Tea","title":"Tea"},{"const":"Coffee","title":"Coffee"},
                    {"const":"None of the above","title":"None of the above",
                     "description":"Provide a different answer in the note field."}]},
            "question_0_note":{"type":"string","title":"Additional answer or note",
                "_meta":{"codex":{"questionId":"question_0","role":"user_note","isSecret":false}}}}})
    }

    #[test]
    fn a_question_of_codex_is_asked_with_its_title_and_a_note() {
        let (mut state, media) = ready_state();
        feed(
            &mut state,
            &media,
            &[ask(
                4,
                codex_question(),
                "Codex keeps working while you answer.",
            )],
        );
        let menu = state.menu().expect("the question is shown, not cancelled");
        // The title is the question, the "none of these" option is the Other
        // of the page, and the note is where its words go.
        assert_eq!(menu.question, "Which do you prefer, tea or coffee?");
        let labels: Vec<_> = menu.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Tea", "Coffee", "Other"]);
        // A listed answer is the value of the field alone.
        let chosen = state.choose(1).unwrap();
        assert_eq!(
            chosen[0]["result"],
            json!({"action":"accept","content":{"question_0":"Coffee"}})
        );
    }

    #[test]
    fn an_answer_in_words_to_codex_selects_its_other_option_and_fills_the_note() {
        let (mut state, media) = ready_state();
        feed(&mut state, &media, &[ask(4, codex_question(), "?")]);
        let reply = state.other(2, "  lemonade ").unwrap();
        assert_eq!(
            reply[0]["result"],
            json!({"action":"accept","content":{
                "question_0":"None of the above","question_0_note":"lemonade"}})
        );
    }
    #[test]
    fn background_status_can_arrive_before_the_helper() {
        let (mut state, media) = ready_state();
        state.apply(
            &state_update(
                "idle",
                json!({"background":[{"type":"subagent","sessionId":"child"}]}),
            ),
            &media,
        );
        state.apply(
            &update(json!({"sessionUpdate":"subagent_update","sessionId":"child","title":"Work"})),
            &media,
        );
        assert!(state.helpers["child"].background);
        state.apply(&state_update("idle", json!({"background":[]})), &media);
        assert!(!state.helpers["child"].background);
    }
    #[test]
    fn complete_messages_keep_all_text_blocks_without_duplicating_chunks() {
        let (mut state, media) = ready_state();
        let chunk = json!({"sessionUpdate":"agent_message_chunk","messageId":"answer","content":{"type":"text","text":"Hello"}});
        let whole = json!({"sessionUpdate":"agent_message","messageId":"answer","content":[{"type":"text","text":"Hello"},{"type":"text","text":" world"}]});
        for content in [&chunk, &whole] {
            state.apply(&update(content.clone()), &media);
        }
        assert_eq!(
            state.draft,
            vec![Part::Text {
                text: "Hello world".into()
            }]
        );
        for content in [&chunk, &whole] {
            state.updated_v2("child", content, &media);
        }
        assert_eq!(
            state.helpers["child"].parts,
            vec![Part::Text {
                text: "Hello world".into()
            }]
        );
        state.updated_v2("child", &json!({"sessionUpdate":"agent_message","messageId":"next","content":{"type":"text","text":"Next"}}), &media);
        assert_eq!(state.helpers["child"].parts.len(), 2);
    }

    #[test]
    fn a_permission_patch_is_preserved_when_input_comes_from_a_known_tool() {
        let (mut state, media) = ready_state();
        state.apply(&update(json!({"sessionUpdate":"tool_call_update","toolCallId":"edit","name":"Edit","rawInput":{"file_path":"file.txt"}})), &media);
        state.requested(&json!(100), "session/request_permission", &json!({"params":{
            "subject":{"type":"tool_call","toolCall":{"toolCallId":"edit","content":[{"type":"diff","patch":{"text":"- old\n+ new"}}]}},
            "options":[{"optionId":"allow","name":"Allow"}]
        }}));
        assert!(
            state
                .permission
                .as_ref()
                .unwrap()
                .body
                .contains("- old\n+ new")
        );
    }
}
