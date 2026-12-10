//! codeenv's side of the PTY daemon: starts it if needed and talks to it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio::net::UnixStream;
use tokio::sync::broadcast;

use crate::ptyd::{self, CreateRequest, PROTOCOL, Request, Response, TerminalInfo};

/// What a new terminal runs, and for whom.
pub struct NewTerminal<'a> {
    pub owner: &'a str,
    pub title: &'a str,
    pub cwd: &'a Path,
    /// Run by the shell; the terminal ends with it. None: a plain shell.
    pub command: Option<&'a str>,
    pub shared: bool,
    /// An agent speaking ACP: it runs over pipes, without a terminal.
    pub acp: bool,
    /// The mode the agent is kept in, from the configuration. Empty: free.
    pub acp_mode: &'a str,
    /// The model and the effort an agent starts with, from the configuration.
    pub acp_model: &'a str,
    pub acp_effort: &'a str,
    /// How the session opens: empty for a new one, `resume:<id>` or `fork:<id>`
    /// to take up an earlier conversation of the agent.
    pub acp_open: &'a str,
    pub acp_mcp: &'a str,
    pub acp_providers: &'a str,
    /// The name of the command, for the lists. Empty for a shell.
    pub button: &'a str,
}

#[derive(Clone)]
pub struct PtyClient {
    socket: PathBuf,
    shell: String,
    /// Sent when a terminal is shared, made private or ended, so open views
    /// check their access again.
    access_changes: broadcast::Sender<()>,
}

/// sun_path is 104 bytes on macOS, 108 on Linux.
const MAX_SOCKET_PATH: usize = 100;

impl PtyClient {
    #[cfg(test)]
    pub(crate) fn for_test(socket: PathBuf) -> Self {
        Self {
            socket,
            shell: "/bin/bash".into(),
            access_changes: broadcast::channel(16).0,
        }
    }

    /// Connects to the daemon serving `data_dir`, starting it if none runs.
    pub async fn start(data_dir: &Path, shell: String, scrollback: usize) -> Result<Self> {
        let socket = data_dir.join("ptyd.sock");
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            bail!(
                "{} is too long for a Unix socket; use a shorter data_dir",
                socket.display()
            );
        }
        let client = Self {
            socket,
            shell,
            access_changes: broadcast::channel(16).0,
        };
        let mut hello = match client.request(&Request::Hello).await {
            Ok(response) => response,
            Err(_) => {
                spawn_daemon(&client.socket, data_dir, scrollback)?;
                client.wait_ready().await?
            }
        };
        if !is_current(&hello) {
            let protocol = hello.protocol.unwrap_or(0);
            let version = hello.version.clone().unwrap_or_default();
            // An older daemon that can replace itself keeps its terminals. A
            // newer one is a downgrade, which the state format does not cover.
            if !(ptyd::MIN_UPGRADABLE_PROTOCOL..=PROTOCOL).contains(&protocol) {
                bail!(
                    "the running ptyd (version {version}) speaks protocol {protocol}, this codeenv needs {PROTOCOL} \
                     and the daemon cannot replace itself. \
                     Stop it to upgrade — this ends all terminals: pkill -f 'codeenv ptyd'"
                );
            }
            tracing::info!(
                "replacing ptyd {version} with {}, keeping its terminals",
                env!("CARGO_PKG_VERSION")
            );
            hello = client.upgrade(&hello, scrollback).await?;
        }
        tracing::info!(
            "ptyd {} on {}",
            hello.version.unwrap_or_default(),
            client.socket.display()
        );
        Ok(client)
    }

    /// Asks the running daemon to replace itself with this binary and waits
    /// for the new one to answer.
    pub async fn upgrade(&self, before: &Response, scrollback: usize) -> Result<Response> {
        let exe = std::env::current_exe().context("locating the codeenv binary")?;
        self.request(&Request::Upgrade { exe, scrollback })
            .await
            .context("ptyd refused to upgrade")?;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            // Until the old process is gone, it still answers.
            if let Ok(hello) = self.request(&Request::Hello).await
                && hello.instance != before.instance
            {
                if is_current(&hello) {
                    return Ok(hello);
                }
                bail!(
                    "ptyd restarted as version {}, protocol {}",
                    hello.version.unwrap_or_default(),
                    hello.protocol.unwrap_or(0)
                );
            }
        }
        bail!("ptyd did not come back after the upgrade (see ptyd.log in data_dir)")
    }

    async fn wait_ready(&self) -> Result<Response> {
        let mut last_error = None;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            match self.request(&Request::Hello).await {
                Ok(response) => return Ok(response),
                Err(e) => last_error = Some(e),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("timeout")))
            .context("ptyd did not start (see ptyd.log in data_dir)")
    }

    pub fn shell(&self) -> &str {
        &self.shell
    }

    async fn connect(&self) -> Result<UnixStream> {
        UnixStream::connect(&self.socket)
            .await
            .with_context(|| format!("connecting to {}", self.socket.display()))
    }

    async fn request(&self, req: &Request) -> Result<Response> {
        let mut stream = self.connect().await?;
        ptyd::write_json(&mut stream, req).await?;
        let (kind, payload) = ptyd::read_frame(&mut stream)
            .await?
            .ok_or_else(|| anyhow!("ptyd closed the connection"))?;
        if kind != ptyd::KIND_JSON {
            bail!("unexpected frame from ptyd");
        }
        let response: Response = serde_json::from_slice(&payload)?;
        if !response.ok {
            bail!("{}", response.error.unwrap_or_else(|| "ptyd error".into()));
        }
        Ok(response)
    }

    pub async fn live_ids(&self) -> Result<Vec<String>> {
        Ok(self
            .request(&Request::List)
            .await?
            .terminals
            .unwrap_or_default()
            .into_iter()
            .map(|terminal| terminal.id)
            .collect())
    }

    /// Every terminal, whoever owns it. For the server's own bookkeeping, not
    /// for a user's request.
    pub async fn list_all(&self) -> Result<Vec<TerminalInfo>> {
        Ok(self
            .request(&Request::List)
            .await?
            .terminals
            .unwrap_or_default())
    }

    /// Terminals `user` may see and attach to: their own and shared ones.
    pub async fn list_visible(&self, user: &str) -> Result<Vec<TerminalInfo>> {
        let mut terminals: Vec<TerminalInfo> = self
            .request(&Request::List)
            .await?
            .terminals
            .unwrap_or_default()
            .into_iter()
            .filter(|terminal| terminal.shared || terminal.owner == user)
            .collect();
        terminals.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
        Ok(terminals)
    }

    /// Number of terminals `owner` created, shared or not.
    pub async fn count_owned(&self, owner: &str) -> Result<usize> {
        Ok(self
            .list_visible(owner)
            .await?
            .iter()
            .filter(|terminal| terminal.owner == owner)
            .count())
    }

    /// The terminal if `user` may attach to it.
    pub async fn get_visible(&self, user: &str, id: &str) -> Result<Option<TerminalInfo>> {
        Ok(self
            .list_visible(user)
            .await?
            .into_iter()
            .find(|terminal| terminal.id == id))
    }

    pub async fn create(&self, terminal: NewTerminal<'_>) -> Result<String> {
        let env = vec![
            ("TERM".into(), "xterm-256color".into()),
            ("COLORTERM".into(), "truecolor".into()),
            ("CODEENV".into(), "1".into()),
            ("CODEENV_USER".into(), terminal.owner.into()),
        ];
        let response = self
            .request(&Request::Create(Box::new(CreateRequest {
                owner: terminal.owner.into(),
                title: clean_title(terminal.title),
                cwd: terminal.cwd.into(),
                shell: self.shell.clone(),
                env,
                command: terminal.command.map(String::from),
                shared: terminal.shared,
                acp: terminal.acp,
                acp_mode: terminal.acp_mode.into(),
                acp_model: terminal.acp_model.into(),
                acp_effort: terminal.acp_effort.into(),
                acp_open: terminal.acp_open.into(),
                acp_mcp: terminal.acp_mcp.into(),
                acp_providers: terminal.acp_providers.into(),
                button: terminal.button.into(),
                cols: 120,
                rows: 32,
            })))
            .await?;
        // The list of sessions changed: the pages showing it are told at once.
        let _ = self.access_changes.send(());
        response.id.ok_or_else(|| anyhow!("ptyd returned no id"))
    }

    /// Types `data` into a terminal without attaching to it.
    pub async fn input(&self, id: &str, data: &str) -> Result<()> {
        self.request(&Request::Input {
            id: id.into(),
            data: data.into(),
        })
        .await
        .map(|_| ())
    }

    /// The text on a terminal's screen, one entry per row.
    pub async fn screen(&self, id: &str) -> Result<Vec<String>> {
        Ok(self
            .request(&Request::Screen { id: id.into() })
            .await?
            .screen
            .unwrap_or_default())
    }

    pub async fn rename(&self, id: &str, title: &str) -> Result<()> {
        self.request(&Request::Rename {
            id: id.into(),
            title: clean_title(title),
        })
        .await?;
        let _ = self.access_changes.send(());
        Ok(())
    }

    pub async fn share(&self, id: &str, shared: bool) -> Result<()> {
        self.request(&Request::Share {
            id: id.into(),
            shared,
        })
        .await?;
        let _ = self.access_changes.send(());
        Ok(())
    }

    pub async fn kill(&self, id: &str) -> Result<()> {
        self.request(&Request::Kill { id: id.into() }).await?;
        let _ = self.access_changes.send(());
        Ok(())
    }

    /// Sends one message to the program of a pipe session (an ACP agent).
    pub async fn pipe_send(&self, id: &str, message: &serde_json::Value) -> Result<()> {
        self.request(&Request::PipeSend {
            id: id.into(),
            message: message.clone(),
        })
        .await
        .map(|_| ())
    }

    /// The log of a pipe session from byte `from`, then live records.
    pub async fn pipe_attach(&self, id: &str, from: u64) -> Result<PipeLog> {
        let mut stream = self.connect().await?;
        ptyd::write_json(
            &mut stream,
            &Request::PipeAttach {
                id: id.into(),
                from,
            },
        )
        .await?;
        let (kind, payload) = ptyd::read_frame(&mut stream)
            .await?
            .ok_or_else(|| anyhow!("ptyd closed the connection"))?;
        if kind != ptyd::KIND_JSON {
            bail!("unexpected frame");
        }
        let response: Response = serde_json::from_slice(&payload)?;
        if !response.ok {
            bail!("{}", response.error.unwrap_or_default());
        }
        Ok(PipeLog {
            stream,
            len: response.len.unwrap_or(0),
        })
    }

    /// Receives a message whenever who may see a terminal can have changed.
    pub fn access_changes(&self) -> broadcast::Receiver<()> {
        self.access_changes.subscribe()
    }

    /// An attached stream: first frame is the snapshot, then live output.
    pub async fn attach(&self, id: &str, cols: u16, rows: u16) -> Result<UnixStream> {
        let mut stream = self.connect().await?;
        ptyd::write_json(
            &mut stream,
            &Request::Attach {
                id: id.into(),
                cols,
                rows,
            },
        )
        .await?;
        let (kind, payload) = ptyd::read_frame(&mut stream)
            .await?
            .ok_or_else(|| anyhow!("ptyd closed the connection"))?;
        let response: Response = if kind == ptyd::KIND_JSON {
            serde_json::from_slice(&payload)?
        } else {
            bail!("unexpected frame")
        };
        if !response.ok {
            bail!("{}", response.error.unwrap_or_default());
        }
        Ok(stream)
    }
}

/// An attached pipe session: frames of log records follow, and the client has
/// caught up with the log once it has received `len` bytes.
pub struct PipeLog {
    pub stream: UnixStream,
    pub len: u64,
}

/// Whether a daemon speaks this codeenv's protocol and runs its version.
fn is_current(hello: &Response) -> bool {
    hello.protocol == Some(PROTOCOL) && hello.version.as_deref() == Some(env!("CARGO_PKG_VERSION"))
}

/// `codeenv ptyd-upgrade`: replaces the running daemon with this binary, even
/// when the versions match, without ending any terminal.
pub async fn upgrade_daemon(socket: &Path, scrollback: usize) -> Result<()> {
    let client = PtyClient {
        socket: socket.to_path_buf(),
        shell: String::new(),
        access_changes: broadcast::channel(1).0,
    };
    let before = client
        .request(&Request::Hello)
        .await
        .context("no ptyd is running")?;
    let protocol = before.protocol.unwrap_or(0);
    if !(ptyd::MIN_UPGRADABLE_PROTOCOL..=PROTOCOL).contains(&protocol) {
        bail!("the running ptyd speaks protocol {protocol} and cannot replace itself");
    }
    let after = client.upgrade(&before, scrollback).await?;
    println!(
        "ptyd {} replaced by {}",
        before.version.unwrap_or_default(),
        after.version.unwrap_or_default()
    );
    Ok(())
}

/// Starts `codeenv ptyd` in its own session so that it survives codeenv
/// (restarts, upgrades, crashes) and is not hit by signals sent to it.
fn spawn_daemon(socket: &Path, data_dir: &Path, scrollback: usize) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().context("locating the codeenv binary")?;
    let log_path = data_dir.join("ptyd.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("opening {}", log_path.display()))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("ptyd")
        .arg("--socket")
        .arg(socket)
        .arg("--scrollback")
        .arg(scrollback.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().context("starting ptyd")?;
    tracing::info!("started ptyd (pid {})", child.id());
    // Reap it if it exits early (e.g. another daemon won the lock); a
    // long-lived daemon is simply never waited for.
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    Ok(())
}

/// Titles are shown in the UI; keep them short and printable.
fn clean_title(title: &str) -> String {
    let title: String = title.chars().filter(|c| !c.is_control()).take(80).collect();
    let title = title.trim();
    if title.is_empty() {
        "terminal".into()
    } else {
        title.into()
    }
}
