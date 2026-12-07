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

use crate::chat::anthropic::tool_part;
use crate::chat::menu::{Menu, MenuOption};
use crate::chat::model::{Event, EventKind, Media, Output, Part, Role, Tool, ToolKind, Turn};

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

/// Where the opening exchange (`initialize`, then `session/new`) stands.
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
    Authenticate,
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

/// A way to log in to the agent. Only the ones that read the environment of
/// the agent's own process can be tried by this client: the others need a
/// person with a browser or the agent's own tools.
#[derive(Debug, Clone, PartialEq)]
struct AuthMethod {
    id: String,
    name: String,
    /// The variables the agent reads, for a method of the environment.
    vars: Vec<String>,
    env: bool,
}

impl AuthMethod {
    fn parse(method: &Value) -> Self {
        Self {
            id: str_of(method, "id").to_string(),
            name: str_of(method, "name").to_string(),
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

/// The label of the option that lets the person write an answer.
pub const OTHER: &str = "Other";
const SUBMIT: &str = "Submit";

impl Elicitation {
    /// A form the client can show. Anything else is cancelled.
    fn parse(request: &Value, params: &Value) -> Option<Self> {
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
            })
            .collect();
        let extra = |label: &str| MenuOption {
            label: label.into(),
            detail: String::new(),
            checked: None,
            number: None,
            selected: false,
        };
        if field.multiple {
            options.push(extra(SUBMIT));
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
        }
    }

    /// Settles the current field with `value` and moves to the next. The
    /// reply, once there is no field left.
    fn settle(&mut self, key: &str, value: Value) -> Option<Value> {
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

    /// The person wrote an answer where the menu offers `Other`.
    fn other(&mut self, index: usize, text: &str) -> Option<Vec<Value>> {
        let field = self.fields.get(self.current)?.clone();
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
    pub working: bool,
    /// What it handed back, which becomes the result of the call.
    report: Option<String>,
    /// The agent lets the person stop it.
    pub cancelable: bool,
    /// The version of the state at its last change.
    pub rev: u64,
}

impl Helper {
    /// As the browser draws a helper: the prompt, then what it did.
    pub fn view(&self) -> Value {
        let prompt = Turn {
            role: Role::User,
            parts: vec![Part::Text {
                text: self.prompt.clone(),
            }],
        };
        let work = Turn {
            role: Role::Assistant,
            parts: self.parts.clone(),
        };
        let (turns, draft) = if self.working {
            (vec![prompt], self.parts.clone())
        } else if self.parts.is_empty() {
            (vec![prompt], Vec::new())
        } else {
            (vec![prompt, work], Vec::new())
        };
        json!({
            "turns": turns, "draft": draft, "working": self.working,
            "title": self.title, "background": self.background,
            "cancelable": self.cancelable,
        })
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
    /// Forms we cannot show; each gets a cancelled reply.
    cancel: Vec<Value>,
    /// A mode of the session has been requested, by the configuration or by
    /// the person.
    mode_asked: bool,
    /// The settings the person may choose (model, effort…), as the agent
    /// last reported them.
    pub config: Vec<ConfigOption>,
    /// Whether the agent works, as its last `state_update` said.
    run: Run,
    /// The work that goes on in the background, as listed by the
    /// agent (terminals, helpers).
    background: Vec<Value>,
    /// The terminals the agent reports.
    terminals: HashMap<String, Terminal>,
    /// The terminal of a tool call, by the id of the call.
    tool_terminals: HashMap<String, String>,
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
    /// How the agent says it can be logged in, from `initialize`.
    auth_methods: Vec<AuthMethod>,
    /// `authenticate` requests made so far, one per method tried in order.
    auth_attempts: usize,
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
            modes: Vec::new(),
            mode: None,
            version: 0,
            turns_rev: 0,
            next_id: 1,
            sent: HashMap::new(),
            refuse: Vec::new(),
            cancel: Vec::new(),
            mode_asked: false,
            config: Vec::new(),
            run: Run::Idle,
            background: Vec::new(),
            terminals: HashMap::new(),
            tool_terminals: HashMap::new(),
            echoes: 0,
            echoed: HashSet::new(),
            foreign_message: None,
            draft_message: None,
            defaults_asked: false,
            auth_methods: Vec::new(),
            auth_attempts: 0,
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
        let Some(kind) = id.as_u64().and_then(|id| self.sent.remove(&id)) else {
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
                    self.phase = Phase::NeedSession;
                }
                Some(text) => self.fail(text),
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
                    self.phase = Phase::Ready;
                }
                // The agent asks for a login (code -32000): try the ways it
                // offers that read the environment, in order.
                Some(_) if auth_required && !self.authenticated => self.next_login_or_fail(),
                Some(text) => self.fail(text),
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
                            self.mode_asked = true;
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
                if self
                    .elicitation
                    .as_ref()
                    .is_some_and(|form| &form.request == id)
                {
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
        for helper in self.helpers.values_mut().filter(|helper| helper.working) {
            helper.working = false;
            helper.rev = version;
        }
    }

    /// A tool call shown so far, wherever it is.
    fn find_tool(&self, id: &str) -> Option<Tool> {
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
        let is_call = |part: &Part| match part {
            Part::Tool(tool) => tool.id == id,
            Part::Question(question) => question.id == id,
            _ => false,
        };
        let in_helper = |key: &str| {
            self.helpers
                .get(key)
                .is_some_and(|helper| helper.parts.iter().any(is_call))
        };
        if let Some(parent) = parent.filter(|parent| in_helper(parent)) {
            return Some(Place::Helper(parent.to_string()));
        }
        if self.draft.iter().any(is_call) {
            return Some(Place::Draft);
        }
        // In an earlier turn if a message of the person moved the draft there.
        if self.turns.iter().any(|turn| turn.parts.iter().any(is_call)) {
            return Some(Place::Turns);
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
            Place::Turns => self
                .turns
                .iter_mut()
                .rev()
                .flat_map(|turn| turn.parts.iter_mut().rev())
                .find(is_call),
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
            Place::Turns => self.turns_rev += 1,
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
    pub fn take_due(&mut self, cwd: &str, version: &str, fixed_mode: &str) -> Vec<Value> {
        let mut due = Vec::new();
        match self.phase {
            Phase::NeedInitialize => {
                let id = self.allocate(Sent::Initialize);
                self.phase = Phase::Initializing;
                due.push(json!({
                    "jsonrpc": "2.0", "id": id, "method": "initialize",
                    // Nothing is offered but forms, for the questions the agent
                    // asks: it uses its own tools.
                    "params": {
                        "protocolVersion": 2,
                        "info": {"name": "codeenv", "version": version},
                        "capabilities": {"elicitation": {"form": {}}},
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
        // The mode the configuration keeps the session in, asked once the
        // session is open. One the agent does not offer leaves its default.
        if self.phase == Phase::Ready && !self.mode_asked && !fixed_mode.is_empty() {
            self.mode_asked = true;
            if self.mode.as_deref() != Some(fixed_mode) {
                due.extend(self.set_mode(fixed_mode));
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
    Turns,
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
        let due = state.take_due("/work", "1", "");
        assert_eq!(due[0]["method"], "initialize");
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2}}),
            )],
        );
        let due = state.take_due("/work", "1", "");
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
        let first = state.take_due("/work", "1", "");
        assert_eq!(first.len(), 1);
        // Nothing more is owed until the answer comes.
        assert!(state.take_due("/work", "1", "").is_empty());
        feed(&mut state, &media, &[out(first[0].clone())]);
        assert!(state.take_due("/work", "1", "").is_empty());
        open_from_initialize(&mut state, &media);
        assert_eq!(state.phase, Phase::Ready);
        assert_eq!(state.session_id.as_deref(), Some("s1"));
    }

    fn open_from_initialize(state: &mut State, media: &Media) {
        feed(
            state,
            media,
            &[incoming(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2}}),
            )],
        );
        let due = state.take_due("/work", "1", "");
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
        assert!(replayed.take_due("/work", "1", "").is_empty());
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
        let due = state.take_due("/work", "1", "");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0]["id"], 4);
        assert_eq!(due[0]["error"]["code"], -32601);
        assert!(state.take_due("/work", "1", "").is_empty());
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
        assert!(state.take_due("/work", "1", "").is_empty());
    }

    #[test]
    fn an_agent_that_does_not_speak_protocol_2_ends_the_session() {
        let (mut state, media) = (State::default(), Media::new(None));
        let due = state.take_due("/work", "1", "");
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
        assert!(state.take_due("/work", "1", "").is_empty());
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
        assert!(!state.helpers["h1"].working);
        assert!(state.helpers["h2"].working);
        assert_eq!(state.helpers["h1"].title, "Look");
        feed(
            &mut state,
            &media,
            &[json!({"d":"exit","code":1,"stderr":""})],
        );
        assert!(!state.helpers["h2"].working);
    }

    #[test]
    fn a_failed_start_and_an_exit_leave_a_notice() {
        let (mut state, media) = (State::default(), Media::new(None));
        let due = state.take_due("/work", "1", "");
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
    fn the_client_offers_forms_and_nothing_else() {
        let mut state = State::default();
        let due = state.take_due("/work", "1", "");
        assert_eq!(
            due[0]["params"]["capabilities"],
            json!({"elicitation": {"form": {}}})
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
        let text_field = json!({"type":"object","properties":{"name":{"type":"string"}}});
        feed(&mut state, &media, &[ask(5, text_field, "Name?")]);
        assert!(state.menu().is_none());
        let url = incoming(json!({"jsonrpc":"2.0","id":6,"method":"elicitation/create",
            "params":{"mode":"url","url":"https://example.com","message":"Sign in"}}));
        feed(&mut state, &media, &[url]);
        let due = state.take_due("/work", "1", "");
        assert_eq!(due.len(), 2);
        assert_eq!(due[0]["result"], json!({"action":"cancel"}));
        assert!(state.take_due("/work", "1", "").is_empty());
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
        assert!(again.take_due("/work", "1", "").is_empty());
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
        let due = state.take_due("/work", "1", "");
        feed(state, media, &[out(due[0].clone())]);
        feed(
            state,
            media,
            &[incoming(json!({"id":1,"result":{"protocolVersion":2}}))],
        );
        let due = state.take_due("/work", "1", "");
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
        let due = state.take_due("/work", "1", "bypassPermissions");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0]["method"], "session/set_config_option");
        assert_eq!(due[0]["params"]["configId"], "mode");
        assert_eq!(due[0]["params"]["value"], "bypassPermissions");
        // Once, however often the session asks what it owes.
        assert!(state.take_due("/work", "1", "bypassPermissions").is_empty());

        // After a restart the log shows the request: it is not made again.
        let mut again = State::default();
        open_with_modes(&mut again, &media);
        feed(&mut again, &media, &[out(due[0].clone())]);
        assert!(again.take_due("/work", "1", "bypassPermissions").is_empty());
    }

    #[test]
    fn a_mode_the_agent_does_not_offer_leaves_its_default() {
        let (mut state, media) = (State::default(), Media::new(None));
        open_with_modes(&mut state, &media);
        assert!(state.take_due("/work", "1", "nonsense").is_empty());
        assert_eq!(state.mode.as_deref(), Some("auto"));
        // Nor is it asked later, if the agent started in the mode already.
        let mut same = State::default();
        open_with_modes(&mut same, &media);
        assert!(same.take_due("/work", "1", "auto").is_empty());
    }

    #[test]
    fn without_a_mode_of_the_configuration_nothing_is_asked() {
        let (mut state, media) = (State::default(), Media::new(None));
        open_with_modes(&mut state, &media);
        assert!(state.take_due("/work", "1", "").is_empty());
    }

    /// An agent that wants a login before it opens a session, as Codex does.
    fn open_needing_login(state: &mut State, media: &Media) -> Vec<Value> {
        let due = state.take_due("/work", "1", "");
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
        let due = state.take_due("/work", "1", "");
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
        let due = state.take_due("/work", "1", "");
        assert_eq!(due[0]["method"], "auth/login");
        assert_eq!(due[0]["params"]["methodId"], "codex-api-key");
        assert!(state.take_due("/work", "1", "").is_empty(), "asked once");
        feed(&mut state, &media, &[out(due[0].clone())]);
        // The agent does not have that variable: the next one is tried.
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"id":3,"error":{"code":-32602,"message":"missing"}}),
            )],
        );
        let due = state.take_due("/work", "1", "");
        assert_eq!(due[0]["params"]["methodId"], "openai-api-key");
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(&mut state, &media, &[incoming(json!({"id":4,"result":{}}))]);
        // Accepted: the session is asked for again, and opens.
        let due = state.take_due("/work", "1", "");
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
            let due = state.take_due("/work", "1", "");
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
            let due = state.take_due("/work", "1", "");
            feed(state, &media, &[out(due[0].clone())]);
            feed(state, &media, &[incoming(json!({"id":3,"result":{}}))]);
            let due = state.take_due("/work", "1", "");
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
        assert!(state.take_due("/work", "1", "").is_empty());
    }

    #[test]
    fn another_error_of_session_new_is_not_a_login() {
        let (mut state, media) = (State::default(), Media::new(None));
        let due = state.take_due("/work", "1", "");
        feed(&mut state, &media, &[out(due[0].clone())]);
        feed(
            &mut state,
            &media,
            &[incoming(
                json!({"id":1,"result":{"protocolVersion":2,"authMethods":[
            {"type":"env_var","id":"k","name":"Key","vars":[{"name":"K"}]}]}}),
            )],
        );
        let due = state.take_due("/work", "1", "");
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
        let due = state.take_due("/work", "1", "");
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
        assert!(state.helpers.values().all(|helper| !helper.working));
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
        assert!(state.background_terminals().is_empty());
        // Nothing is owed to the agent that the log does not show.
        let mut state = state;
        assert!(state.take_due("/work", "1", "").is_empty());
    }

    #[test]
    fn a_command_in_the_background_is_listed_while_the_agent_is_idle() {
        // The agent is idle, and the command goes on: that is the state the
        // page lists it in.
        let state = replay("acp-v2-claude.jsonl", |state| {
            !state.working() && !state.background_terminals().is_empty()
        });
        let listed = state.background_terminals();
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
    fn a_helper_in_the_background_is_one_the_agent_lists_as_such() {
        let state = replay("acp-v2-claude.jsonl", |state| {
            state
                .helpers
                .values()
                .any(|helper| helper.working && helper.background)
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
        assert!(!helper.working);
        assert!(state.terminals.values().any(|terminal| terminal.exited));
        assert!(state.take_due("/work", "1", "").is_empty());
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
