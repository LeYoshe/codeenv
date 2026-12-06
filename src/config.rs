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
    /// Experimental conversation view.
    #[serde(default)]
    pub chat: ChatConfig,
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

/// The conversation view shows what a coding agent says and does as a chat.
/// It needs the agent's API traffic, so new terminals point the agent at a
/// local gateway that relays the requests unchanged.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatConfig {
    /// Starts the gateway and offers the view. Off by default.
    #[serde(default)]
    pub enabled: bool,
    /// Writes conversations to `data_dir/conversations`, so they survive a
    /// restart of codeenv and are kept after their terminal ends. Off by
    /// default: conversations then live in memory only.
    #[serde(default)]
    pub keep: bool,
    /// Where the gateway listens. Loopback only; the port is chosen at start
    /// when it is 0.
    #[serde(default = "default_gateway_listen")]
    pub listen: String,
    /// Where requests are relayed, for a corporate proxy or a test.
    #[serde(default = "default_anthropic_upstream")]
    pub anthropic_upstream: String,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            keep: false,
            listen: default_gateway_listen(),
            anthropic_upstream: default_anthropic_upstream(),
        }
    }
}

fn default_gateway_listen() -> String {
    "127.0.0.1:0".into()
}
fn default_anthropic_upstream() -> String {
    "https://api.anthropic.com".into()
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
    /// What the command opens: a terminal, a terminal with the conversation
    /// view, or an agent that speaks ACP.
    #[serde(default)]
    pub mode: Mode,
    /// The name `mode = "chat"` had in 0.3.0. Still read, never written.
    #[serde(default, skip_serializing)]
    pub agent: bool,
    /// One line on what the command does, shown with it in the lists.
    #[serde(default)]
    pub description: String,
    /// Whether it can run in any folder of the explorer. Without it, it only
    /// runs in its own `cwd`.
    #[serde(default = "yes")]
    pub anywhere: bool,
    /// For `mode = "acp"`: the mode the agent is put in when the session
    /// starts, and stays in. The name is the agent's own (for Claude,
    /// `bypassPermissions`). If the agent does not offer it, the agent's own
    /// default applies. Empty: the person chooses.
    #[serde(default)]
    pub acp_mode: String,
    /// For `mode = "acp"`: the model the agent starts the session with, by its
    /// value or its name in the agent's list (for Codex, `gpt-5.4`). The person
    /// may choose another afterwards. One the agent does not offer is ignored.
    #[serde(default)]
    pub acp_model: String,
    /// For `mode = "acp"`: the effort (reasoning level) the session starts
    /// with, as the model is.
    #[serde(default)]
    pub acp_effort: String,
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
    /// A terminal that also has the experimental conversation view, drawn
    /// from the traffic of a coding agent (Claude Code) with the model.
    Chat,
    /// A coding agent that speaks the Agent Client Protocol. It has no
    /// terminal: the conversation is the session.
    Acp,
}

impl Button {
    /// Checks the fields and folds the old `agent` flag into `mode`.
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
        if std::mem::take(&mut self.agent) {
            if self.mode == Mode::Acp {
                bail!("`agent` and `mode = \"acp\"` cannot be combined");
            }
            self.mode = Mode::Chat;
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
    fn a_command_opens_as_a_terminal_unless_told_otherwise() {
        assert_eq!(button("").unwrap().mode, Mode::Terminal);
        assert_eq!(button("mode = \"chat\"").unwrap().mode, Mode::Chat);
        assert_eq!(button("mode = \"acp\"").unwrap().mode, Mode::Acp);
        assert!(toml::from_str::<Button>("name=\"a\"\ncommand=\"b\"\nmode=\"x\"").is_err());
    }

    #[test]
    fn the_old_agent_flag_means_chat_and_is_not_written_back() {
        let old = button("agent = true").unwrap();
        assert_eq!(old.mode, Mode::Chat);
        let written = serde_json::to_value(&old).unwrap();
        assert!(written.get("agent").is_none());
        assert_eq!(written["mode"], "chat");
        assert!(button("agent = true\nmode = \"acp\"").is_err());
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
        assert!(button_with("mode = \"chat\"\nacp_mode = \"plan\"").is_err());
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
