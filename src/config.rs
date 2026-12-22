use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Address the HTTP server binds to. cloudflared connects here.
    #[serde(default = "default_listen")]
    pub listen: String,
    /// Display name of this machine in the UI (defaults to the hostname).
    pub name: Option<String>,
    /// Root of the file explorer (defaults to $HOME).
    pub root: Option<PathBuf>,
    /// Where the daemon's socket, the logs of ACP sessions, uploads and saved
    /// conversations are kept.
    pub data_dir: Option<PathBuf>,
    /// Shell started in new terminals (defaults to $SHELL, then /bin/bash).
    pub shell: Option<String>,
    /// Allowed UI hostnames. Empty accepts any host in Access mode.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Lines of history kept per terminal and replayed to a browser that
    /// (re)attaches.
    #[serde(default = "default_scrollback")]
    pub scrollback: usize,
    /// Emails allowed to keep a terminal private. Everyone else's terminals
    /// are shared. Empty means no restriction: anyone may keep one private.
    #[serde(default)]
    pub admins: Vec<String>,
    /// Maximum number of live terminals per user.
    #[serde(default = "default_max_terminals")]
    pub max_terminals: usize,
    pub auth: AuthConfig,
    #[serde(default)]
    pub ports: PortsConfig,
    /// The commands users can run. Only admins can also open a plain shell
    /// or add their own.
    #[serde(default)]
    pub buttons: Vec<Button>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuthConfig {
    /// Every request must carry a valid Cloudflare Access JWT
    /// (`Cf-Access-Jwt-Assertion`), signed by the team's keys and issued for
    /// one of `audiences` (the "Application Audience (AUD) Tag").
    CloudflareAccess {
        /// e.g. "myteam" or "myteam.cloudflareaccess.com"
        team_domain: String,
        audiences: Vec<String>,
    },
    /// No authentication: every request is treated as `user`. Only for local
    /// development — never expose this through a tunnel.
    Insecure { user: String },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortsConfig {
    /// Public hostname per port, e.g. "p{port}-vps1.example.com".
    /// Forwarding is disabled when absent. Requires matching DNS and ingress.
    pub host_template: Option<String>,
    /// Send `Host: localhost:{port}` upstream instead of the public host.
    /// Dev servers (Vite, webpack, …) reject unknown hosts by default.
    #[serde(default = "default_rewrite_host")]
    pub rewrite_host: bool,
    /// Ports that may never be forwarded.
    #[serde(default)]
    pub deny: Vec<u16>,
}

impl Default for PortsConfig {
    fn default() -> Self {
        Self {
            host_template: None,
            rewrite_host: true,
            deny: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Button {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub command: String,
    /// Working directory. Absolute, `~/…`, or relative to the explorer root.
    /// Empty: the folder currently selected in the explorer.
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub color: String,
    /// Only admins see and run it. Without this, every user can.
    #[serde(default)]
    pub admin: bool,
    /// What the command opens: a terminal, or an agent that speaks ACP.
    #[serde(default)]
    pub mode: Mode,
    /// One line on what the command does, shown with it in the lists.
    #[serde(default)]
    pub description: String,
    /// Whether it can run in any folder of the explorer. Without it, it only
    /// runs in its own `cwd`.
    #[serde(default = "yes")]
    pub anywhere: bool,
    /// For `mode = "acp"`: the mode the agent is put in when the session
    /// starts. It stays in that mode by default. Use the agent's name (for Claude,
    /// `bypassPermissions`). If the agent does not offer it, the agent's own
    /// default applies. Empty: the person chooses.
    #[serde(default)]
    pub acp_mode: String,
    /// For `mode = "acp"`: whether the session stays in `acp_mode`. With
    /// `false`, `acp_mode` is only the mode it starts in, and the person may
    /// choose another.
    #[serde(default = "yes")]
    pub acp_mode_locked: bool,
    /// For `mode = "acp"`: the model the agent starts the session with, by its
    /// value or its name in the agent's list (for Codex, `gpt-5.4`). The person
    /// may choose another afterwards. One the agent does not offer is ignored.
    #[serde(default)]
    pub acp_model: String,
    /// For `mode = "acp"`: the effort (reasoning level) the session starts
    /// with, as the model is.
    #[serde(default)]
    pub acp_effort: String,
    /// For `mode = "acp"`: MCP servers given to every session of the command.
    /// Never sent to the browser: they may hold tokens.
    #[serde(default, skip_serializing)]
    pub mcp: Vec<McpServer>,
    /// For `mode = "acp"`: where the agent sends its model requests (a gateway
    /// of the company, say), set before each session opens. Never sent to the
    /// browser: the headers may hold keys.
    #[serde(default, skip_serializing)]
    pub providers: Vec<Provider>,
}

/// One provider of the agent, as `providers/list` names it (`main` for
/// Claude, `openai` for Codex).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    /// `anthropic`, `openai`, `azure`, `vertex` or `bedrock`: one the agent
    /// lists as supported for it.
    pub api_type: String,
    pub base_url: String,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
}

impl Provider {
    fn check(&self) -> Result<()> {
        if self.id.trim().is_empty() || self.api_type.trim().is_empty() {
            bail!("a provider needs an `id` and an `api_type`");
        }
        if !(self.base_url.starts_with("https://") || self.base_url.starts_with("http://")) {
            bail!("provider `{}`: `base_url` must be http or https", self.id);
        }
        Ok(())
    }

    /// The params of `providers/set`.
    pub fn to_acp(&self) -> serde_json::Value {
        serde_json::json!({"providerId": self.id, "apiType": self.api_type,
            "baseUrl": self.base_url, "headers": self.headers})
    }
}

/// An MCP server for an agent: a program it starts (`command`) or one it
/// reaches by `url`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServer {
    pub name: String,
    /// An absolute path: the agent starts it with its own working directory.
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
}

impl McpServer {
    fn check(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            bail!("an MCP server needs a `name`");
        }
        match (self.command.is_empty(), self.url.is_empty()) {
            (false, true) => {
                if !Path::new(&self.command).is_absolute() {
                    bail!(
                        "MCP server `{}`: `command` must be an absolute path",
                        self.name
                    );
                }
                if !self.headers.is_empty() {
                    bail!("MCP server `{}`: `headers` go with `url`", self.name);
                }
            }
            (true, false) => {
                if !(self.url.starts_with("https://") || self.url.starts_with("http://")) {
                    bail!("MCP server `{}`: `url` must be http or https", self.name);
                }
                if !self.args.is_empty() || !self.env.is_empty() {
                    bail!(
                        "MCP server `{}`: `args` and `env` go with `command`",
                        self.name
                    );
                }
            }
            _ => bail!("MCP server `{}`: give either `command` or `url`", self.name),
        }
        Ok(())
    }

    /// The server as the protocol describes it.
    pub fn to_acp(&self) -> serde_json::Value {
        let pairs = |map: &std::collections::BTreeMap<String, String>| {
            map.iter()
                .map(|(name, value)| serde_json::json!({"name": name, "value": value}))
                .collect::<Vec<_>>()
        };
        if self.command.is_empty() {
            serde_json::json!({"type": "http", "name": self.name, "url": self.url,
                "headers": pairs(&self.headers)})
        } else {
            serde_json::json!({"type": "stdio", "name": self.name, "command": self.command,
                "args": self.args, "env": pairs(&self.env)})
        }
    }
}

fn yes() -> bool {
    true
}

/// What a command opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// A terminal, nothing else.
    #[default]
    Terminal,
    /// A coding agent that speaks the Agent Client Protocol. It has no
    /// terminal: the conversation is the session.
    Acp,
}

impl Button {
    /// Checks the fields.
    pub fn normalize(&mut self) -> Result<()> {
        self.name = self.name.trim().to_string();
        if self.name.is_empty() || self.command.trim().is_empty() {
            bail!("name and command are required");
        }
        self.description = self.description.trim().to_string();
        self.acp_mode = self.acp_mode.trim().to_string();
        if !self.anywhere && self.cwd.trim().is_empty() {
            bail!("a command that does not run anywhere needs a `cwd`");
        }
        self.acp_model = self.acp_model.trim().to_string();
        self.acp_effort = self.acp_effort.trim().to_string();
        let acp_only = [&self.acp_mode, &self.acp_model, &self.acp_effort];
        if self.mode != Mode::Acp && acp_only.iter().any(|setting| !setting.is_empty()) {
            bail!("`acp_mode`, `acp_model` and `acp_effort` only apply to `mode = \"acp\"`");
        }
        if self.mode != Mode::Acp && !(self.mcp.is_empty() && self.providers.is_empty()) {
            bail!("`mcp` and `providers` only apply to `mode = \"acp\"`");
        }
        let mut ids = std::collections::HashSet::new();
        for provider in &self.providers {
            provider.check()?;
            if !ids.insert(provider.id.as_str()) {
                bail!("two providers are named `{}`", provider.id);
            }
        }
        let mut names = std::collections::HashSet::new();
        for server in &self.mcp {
            server.check()?;
            if !names.insert(server.name.as_str()) {
                bail!("two MCP servers are named `{}`", server.name);
            }
        }
        Ok(())
    }
}

fn default_listen() -> String {
    "127.0.0.1:7681".into()
}
fn default_scrollback() -> usize {
    5000
}
fn default_max_terminals() -> usize {
    50
}
fn default_rewrite_host() -> bool {
    true
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let mut config: Config =
            toml::from_str(&text).with_context(|| format!("parsing config {}", path.display()))?;
        if let Some(template) = &config.ports.host_template {
            HostTemplate::parse(template)?;
        }
        // Normalize the host allowlist: lowercase, no port, no scheme.
        for host in &mut config.hosts {
            *host = host_name(
                host.trim()
                    .trim_start_matches("https://")
                    .trim_end_matches('/'),
            )
            .to_ascii_lowercase();
            if host.is_empty() || host.contains('/') {
                bail!("hosts: {host:?} is not a hostname");
            }
        }
        for (i, button) in config.buttons.iter_mut().enumerate() {
            button
                .normalize()
                .with_context(|| format!("buttons[{i}]"))?;
            if button.id.is_empty() {
                button.id = format!("global-{i}");
            }
        }
        Ok(config)
    }
}

/// The hostname part of a Host header, without the port.
/// `[::1]:8080` → `[::1]`, `VPS1.example.com:443` → `VPS1.example.com`.
pub fn host_name(host: &str) -> &str {
    let host = host.trim();
    // IPv6 literal in brackets: the colons inside are not a port separator.
    if host.starts_with('[') {
        return host.find(']').map(|end| &host[..=end]).unwrap_or(host);
    }
    match host.rsplit_once(':') {
        Some((name, port))
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            name
        }
        _ => host,
    }
}

/// Whether `host` denotes the local machine (loopback or "localhost").
pub fn is_loopback_host(host: &str) -> bool {
    let name = host_name(host);
    if name.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let ip = name
        .strip_prefix('[')
        .and_then(|name| name.strip_suffix(']'))
        .unwrap_or(name);
    ip.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// A hostname of the form `<prefix>{port}<suffix>`.
#[derive(Debug, Clone)]
pub struct HostTemplate {
    prefix: String,
    suffix: String,
}

impl HostTemplate {
    pub fn parse(template: &str) -> Result<Self> {
        let template = template.trim().to_ascii_lowercase();
        let Some((prefix, suffix)) = template.split_once("{port}") else {
            bail!("ports.host_template must contain {{port}}: {template:?}");
        };
        if suffix.contains("{port}") {
            bail!("ports.host_template must contain {{port}} only once: {template:?}");
        }
        if !suffix.contains('.') {
            bail!("ports.host_template must end with a domain after {{port}}: {template:?}");
        }
        if template.contains("://") || template.contains('/') || template.contains(':') {
            bail!("ports.host_template is a hostname, not a URL: {template:?}");
        }
        Ok(Self {
            prefix: prefix.into(),
            suffix: suffix.into(),
        })
    }

    /// Returns the port if `host` (as sent in the Host header) matches.
    pub fn match_host(&self, host: &str) -> Option<u16> {
        let host = host_name(host).to_ascii_lowercase();
        let middle = host
            .strip_prefix(&self.prefix)?
            .strip_suffix(&self.suffix)?;
        if middle.is_empty() || !middle.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        middle.parse().ok().filter(|p| *p != 0)
    }

    pub fn template(&self) -> String {
        format!("{}{{port}}{}", self.prefix, self.suffix)
    }

    pub fn host_for(&self, port: u16) -> String {
        format!("{}{}{}", self.prefix, port, self.suffix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(extra: &str) -> Result<Button> {
        let mut button: Button =
            toml::from_str(&format!("name = \"a\"\ncommand = \"b\"\n{extra}")).unwrap();
        button.normalize()?;
        Ok(button)
    }

    #[test]
    fn mcp_servers_are_checked_and_written_as_the_protocol_has_them() {
        let ok = button(
            "mode = \"acp\"\n[[mcp]]\nname = \"files\"\ncommand = \"/bin/files\"\nargs = [\"-v\"]\nenv = { K = \"v\" }\n\
             [[mcp]]\nname = \"web\"\nurl = \"https://x.test/mcp\"\nheaders = { Authorization = \"Bearer t\" }\n",
        )
        .unwrap();
        assert_eq!(
            ok.mcp[0].to_acp(),
            serde_json::json!({"type":"stdio","name":"files","command":"/bin/files",
                "args":["-v"],"env":[{"name":"K","value":"v"}]})
        );
        assert_eq!(ok.mcp[1].to_acp()["headers"][0]["value"], "Bearer t");
        for wrong in [
            "mode = \"acp\"\n[[mcp]]\nname = \"a\"\ncommand = \"relative\"\n",
            "mode = \"acp\"\n[[mcp]]\nname = \"a\"\n",
            "mode = \"acp\"\n[[mcp]]\nname = \"a\"\ncommand = \"/x\"\nurl = \"https://x\"\n",
            "mode = \"acp\"\n[[mcp]]\nname = \"a\"\nurl = \"ftp://x\"\n",
            "mode = \"acp\"\n[[mcp]]\nname = \"a\"\nurl = \"https://x\"\n[[mcp]]\nname = \"a\"\nurl = \"https://y\"\n",
            "[[mcp]]\nname = \"a\"\nurl = \"https://x\"\n",
        ] {
            assert!(button(wrong).is_err(), "{wrong}");
        }
        // They hold tokens: the page never receives them.
        assert!(!serde_json::to_string(&ok).unwrap().contains("Bearer"));
    }

    #[test]
    fn providers_are_checked_and_never_sent_to_the_page() {
        let ok = button(
            "mode = \"acp\"\n[[providers]]\nid = \"main\"\napi_type = \"anthropic\"\nbase_url = \"https://g.test/v1\"\nheaders = { Authorization = \"Bearer t\" }\n",
        )
        .unwrap();
        assert_eq!(
            ok.providers[0].to_acp()["headers"]["Authorization"],
            "Bearer t"
        );
        assert!(!serde_json::to_string(&ok).unwrap().contains("Bearer"));
        for wrong in [
            "mode = \"acp\"\n[[providers]]\nid = \"main\"\napi_type = \"anthropic\"\nbase_url = \"g.test\"\n",
            "[[providers]]\nid = \"main\"\napi_type = \"anthropic\"\nbase_url = \"https://g.test\"\n",
        ] {
            assert!(button(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_command_opens_as_a_terminal_unless_told_otherwise() {
        assert_eq!(button("").unwrap().mode, Mode::Terminal);
        // The conversation view of a terminal (`mode = "chat"`) is gone.
        for old in ["mode = \"chat\"", "agent = true"] {
            let text = format!("name = \"a\"\ncommand = \"b\"\n{old}");
            assert!(toml::from_str::<Button>(&text).is_err(), "{old}");
        }
        assert_eq!(button("mode = \"acp\"").unwrap().mode, Mode::Acp);
        assert!(toml::from_str::<Button>("name=\"a\"\ncommand=\"b\"\nmode=\"x\"").is_err());
    }

    #[test]
    fn a_command_runs_anywhere_unless_it_has_one_folder() {
        assert!(button("").unwrap().anywhere);
        let fixed = button("anywhere = false\ncwd = \"~/work\"").unwrap();
        assert!(!fixed.anywhere);
        // With nowhere to run, it could not start.
        assert!(button("anywhere = false").is_err());
    }

    #[test]
    fn the_mode_of_an_agent_only_applies_to_an_acp_command() {
        let button_with = |extra: &str| button(extra);
        let fixed = button_with("mode = \"acp\"\nacp_mode = \"  bypassPermissions \"").unwrap();
        assert_eq!(fixed.acp_mode, "bypassPermissions");
        assert_eq!(button_with("mode = \"acp\"").unwrap().acp_mode, "");
        assert!(button_with("acp_mode = \"plan\"").is_err());
    }

    #[test]
    fn the_mode_of_an_agent_is_locked_unless_the_command_says_otherwise() {
        let locked = button("mode = \"acp\"\nacp_mode = \"plan\"").unwrap();
        assert!(locked.acp_mode_locked);
        let free = button("mode = \"acp\"\nacp_mode = \"plan\"\nacp_mode_locked = false").unwrap();
        assert!(!free.acp_mode_locked);
    }

    #[test]
    fn host_template() {
        let template = HostTemplate::parse("p{port}-vps1.example.com").unwrap();
        assert_eq!(template.match_host("p5173-vps1.example.com"), Some(5173));
        assert_eq!(
            template.match_host("P5173-VPS1.example.com:443"),
            Some(5173)
        );
        assert_eq!(template.match_host("p-vps1.example.com"), None);
        assert_eq!(template.match_host("p99999-vps1.example.com"), None);
        assert_eq!(template.match_host("px1-vps1.example.com"), None);
        assert_eq!(template.match_host("vps1.example.com"), None);
        assert_eq!(template.host_for(3000), "p3000-vps1.example.com");
        assert!(HostTemplate::parse("example.com").is_err());
        assert!(HostTemplate::parse("https://{port}.example.com").is_err());
    }

    #[test]
    fn host_parsing() {
        assert_eq!(host_name("vps1.example.com:443"), "vps1.example.com");
        assert_eq!(host_name("VPS1.example.com"), "VPS1.example.com");
        assert_eq!(host_name("[::1]:8080"), "[::1]");
        assert_eq!(host_name("[::1]"), "[::1]");
        assert_eq!(host_name("[::1"), "[::1");
        assert_eq!(host_name("127.0.0.1:7681"), "127.0.0.1");
        assert!(is_loopback_host("localhost:7681"));
        assert!(is_loopback_host("127.0.0.1:7681"));
        assert!(is_loopback_host("[::1]:7681"));
        assert!(!is_loopback_host("evil.example.com:7681"));
        assert!(!is_loopback_host("127evil.com"));
        assert!(!is_loopback_host("127.example.com"));
        assert!(!is_loopback_host("127.0.0.1.example.com"));
        assert!(!is_loopback_host("127.999.0.1"));
        assert!(is_loopback_host("127.12.34.56:7681"));
    }
}
