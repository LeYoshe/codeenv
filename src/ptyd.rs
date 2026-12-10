//! Owns the shells independently of the web server.
//!
//! A Unix socket carries requests and terminal bytes. A vt100 parser keeps
//! screen state for reconnecting clients. See docs/protocol.md for the format.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::ptyd_pipe;
use anyhow::{Context, Result, anyhow, bail};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;

/// Bumped on any incompatible change of the messages below.
pub const PROTOCOL: u32 = 8;

/// The first protocol whose daemon can replace itself with a newer binary
/// (`upgrade`). Older daemons have to be stopped, which ends their terminals.
pub const MIN_UPGRADABLE_PROTOCOL: u32 = 2;

pub const KIND_JSON: u8 = 1;
pub const KIND_DATA: u8 = 2;
const MAX_FRAME: usize = 16 << 20;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Hello,
    List,
    Create(Box<CreateRequest>),
    Kill {
        id: String,
    },
    Rename {
        id: String,
        title: String,
    },
    /// Lets every signed-in user see and attach to the terminal, or not.
    Share {
        id: String,
        shared: bool,
    },
    Attach {
        id: String,
        cols: u16,
        rows: u16,
    },
    /// Replace the daemon with the binary at `exe`, keeping every terminal.
    Upgrade {
        exe: PathBuf,
        scrollback: usize,
    },
    /// Types `data` into the terminal, as if from an attached client but
    /// without attaching (so without resizing it).
    Input {
        id: String,
        data: String,
    },
    /// The text on the visible screen, one entry per row.
    Screen {
        id: String,
    },
    /// Sends a message to the program of a pipe session (see `ptyd_pipe`).
    PipeSend {
        id: String,
        message: serde_json::Value,
    },
    /// Streams the log of a pipe session from byte `from`, then new records.
    PipeAttach {
        id: String,
        from: u64,
    },
    /// Only valid on an attached stream.
    Resize {
        cols: u16,
        rows: u16,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CreateRequest {
    pub owner: String,
    pub title: String,
    pub cwd: PathBuf,
    pub shell: String,
    /// Values may contain `{id}`, which becomes the terminal's id.
    pub env: Vec<(String, String)>,
    /// Run by the shell (`-c`) instead of an interactive session. The
    /// terminal ends with the command.
    pub command: Option<String>,
    #[serde(default)]
    pub shared: bool,
    /// The command speaks over pipes, not a terminal (ACP). `cols` and `rows`
    /// are ignored.
    #[serde(default)]
    pub acp: bool,
    /// The mode the agent is put in at the start and stays in, set by the
    /// configuration. Empty: the person chooses.
    #[serde(default)]
    pub acp_mode: String,
    /// The model and the effort an agent starts with, from the configuration.
    #[serde(default)]
    pub acp_model: String,
    #[serde(default)]
    pub acp_effort: String,
    /// How an agent session opens: empty for a new one, `resume:<id>` or
    /// `fork:<id>` for an earlier conversation of the agent.
    #[serde(default)]
    pub acp_open: String,
    /// The MCP servers of the session, as a JSON array in the form of the protocol.
    #[serde(default)]
    pub acp_mcp: String,
    /// The provider settings of the session (`providers/set` params), a JSON array.
    #[serde(default)]
    pub acp_providers: String,
    /// The name of the command that started it, for the lists.
    #[serde(default)]
    pub button: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub owner: String,
    pub created: u64,
    /// Working directory of the foreground process.
    pub cwd: String,
    /// Name of the foreground process (e.g. "zsh", "node", "vim").
    pub command: String,
    /// Number of attached clients (browser tabs).
    pub clients: u32,
    /// Last output, in Unix seconds.
    pub activity: u64,
    /// Pid of the shell. Defaulted so a ptyd that predates it still parses.
    #[serde(default)]
    pub pid: u32,
    /// Visible to, and attachable by, every user.
    #[serde(default)]
    pub shared: bool,
    /// A pipe session: an agent speaking ACP, without a terminal.
    #[serde(default)]
    pub acp: bool,
    /// The mode fixed by the configuration, for a pipe session.
    #[serde(default)]
    pub acp_mode: String,
    /// The model and the effort the configuration starts an agent with.
    #[serde(default)]
    pub acp_model: String,
    #[serde(default)]
    pub acp_effort: String,
    /// How an agent session opens: empty for a new one, `resume:<id>` or
    /// `fork:<id>` for an earlier conversation of the agent.
    #[serde(default)]
    pub acp_open: String,
    /// The MCP servers of the session, as a JSON array in the form of the protocol.
    #[serde(default)]
    pub acp_mcp: String,
    #[serde(default)]
    pub acp_providers: String,
    /// The name of the command that started it. Empty for a shell, and for a
    /// session started before this was kept.
    #[serde(default)]
    pub button: String,
}

impl TerminalInfo {
    /// Browser metadata excludes settings that can contain credentials. The
    /// daemon's serialization keeps them so sessions survive server restarts.
    pub fn public_info(&self) -> serde_json::Value {
        let mut info = serde_json::to_value(self).expect("terminal metadata serializes");
        let fields = info.as_object_mut().unwrap();
        fields.remove("acp_mcp");
        fields.remove("acp_providers");
        info
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Random per process start; changes when the daemon replaces itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminals: Option<Vec<TerminalInfo>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Rows of text on the screen, answering `Screen`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<Vec<String>>,
    /// Sent on an attached stream when the terminal's program has exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// Length in bytes of a pipe session's log when a client attached: the
    /// client has caught up once it has received this many bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub len: Option<u64>,
}

impl Response {
    pub(crate) fn ok() -> Self {
        Self {
            ok: true,
            ..Default::default()
        }
    }
    fn err(e: impl std::fmt::Display) -> Self {
        Self {
            ok: false,
            error: Some(e.to_string()),
            ..Default::default()
        }
    }
}

// ---------------------------------------------------------------- framing

pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    payload: &[u8],
) -> Result<()> {
    let len = u32::try_from(payload.len() + 1).context("frame too large")?;
    let mut buf = Vec::with_capacity(payload.len() + 5);
    buf.extend_from_slice(&len.to_be_bytes());
    buf.push(kind);
    buf.extend_from_slice(payload);
    writer.write_all(&buf).await?;
    Ok(())
}

pub async fn write_json<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<()> {
    write_frame(writer, KIND_JSON, &serde_json::to_vec(value)?).await
}

/// `Ok(None)` on a clean end of stream.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<(u8, Vec<u8>)>> {
    let mut len = [0u8; 4];
    if reader.read(&mut len[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut len[1..]).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_FRAME {
        bail!("bad frame length {len}");
    }
    let kind = reader.read_u8().await?;
    let mut payload = vec![0u8; len - 1];
    reader.read_exact(&mut payload).await?;
    Ok(Some((kind, payload)))
}

// ----------------------------------------------------------------- daemon

enum TerminalEvent {
    Data(Arc<[u8]>),
    Exit,
}

struct Screen {
    parser: vt100::Parser,
    clients: Vec<mpsc::Sender<TerminalEvent>>,
    /// Set while the daemon prepares to replace itself: the reader thread
    /// stops, so what is left unread stays in the kernel's PTY buffer.
    frozen: bool,
    /// Identifies the current reader thread; a stale one exits quietly.
    epoch: u64,
}

struct Session {
    id: String,
    owner: String,
    button: String,
    title: Mutex<String>,
    shared: AtomicBool,
    created: u64,
    /// The PTY master. Kept as a plain descriptor so that it can be passed
    /// to the next daemon across `exec`.
    master: OwnedFd,
    writer: Mutex<File>,
    screen: Mutex<Screen>,
    activity: AtomicU64,
    pid: Option<u32>,
    /// Cleared after the child is reaped; checked before delayed SIGKILL.
    alive: AtomicBool,
}

impl Session {
    /// Process group in the foreground of the terminal.
    fn foreground_group(&self) -> Option<libc::pid_t> {
        // SAFETY: tcgetpgrp only reads from an open descriptor.
        let group = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        (group > 0).then_some(group)
    }

    fn set_size(&self, size: PtySize) -> std::io::Result<()> {
        let window = libc::winsize {
            ws_row: size.rows,
            ws_col: size.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TIOCSWINSZ reads a winsize from the pointer.
        let status =
            unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &window) };
        if status < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

type Sessions = Arc<Mutex<HashMap<String, Arc<Session>>>>;

/// A client that falls this many output chunks behind is disconnected; the
/// browser reconnects and gets a fresh snapshot instead of a stalled stream.
const CLIENT_QUEUE: usize = 1024;

pub async fn run(socket: &Path, scrollback: usize, restore_from: Option<&Path>) -> Result<()> {
    // One daemon per socket: the lock is held for the life of the process.
    let lock_path = socket.with_extension("lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    use std::os::fd::AsRawFd;
    // A daemon that replaces itself with `exec` is started while the previous
    // image is still letting go of its descriptors: its lock is taken a few
    // milliseconds later. Wait for that, but not for a daemon that really runs.
    let started = std::time::Instant::now();
    // SAFETY: valid fd owned by `lock`, which lives until the end of `run`.
    while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        if restore_from.is_none() {
            tracing::info!("another ptyd already serves {}", socket.display());
            return Ok(());
        }
        if started.elapsed() > Duration::from_secs(5) {
            bail!(
                "the daemon this one replaces still holds {}",
                lock_path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));
    ptyd_pipe::init(socket)?;
    // Terminals handed over by the daemon this one replaces. They are adopted
    // before the socket exists, so no request can see a half-restored daemon.
    if let Some(path) = restore_from {
        match restore(path, &sessions, scrollback) {
            Ok(count) => tracing::info!("restored {count} terminal(s) from the previous ptyd"),
            Err(e) => tracing::error!("restoring terminals from {}: {e:#}", path.display()),
        }
    }
    ptyd_pipe::forget_stale_files();
    // We hold the lock, so an existing socket file is a leftover.
    let _ = std::fs::remove_file(socket);
    // Create the socket with no group/other access from the start (not after a
    // bind-then-chmod window): tighten the umask around bind.
    let prev_umask = unsafe { libc::umask(0o077) };
    let listener = UnixListener::bind(socket);
    unsafe { libc::umask(prev_umask) };
    let listener = listener.with_context(|| format!("binding {}", socket.display()))?;
    std::fs::set_permissions(socket, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    tracing::info!(
        "ptyd {} (protocol {PROTOCOL}) listening on {}",
        env!("CARGO_PKG_VERSION"),
        socket.display()
    );

    let socket: Arc<PathBuf> = Arc::new(socket.to_path_buf());
    loop {
        let (stream, _) = listener.accept().await?;
        let sessions = sessions.clone();
        let socket = socket.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(stream, sessions, scrollback, socket).await {
                tracing::debug!("ptyd connection: {e:#}");
            }
        });
    }
}

/// The uid of the process on the other end of a Unix socket, if obtainable.
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let fd = stream.as_raw_fd();
    #[cfg(target_os = "linux")]
    {
        let mut credentials = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: credentials/len are valid for SO_PEERCRED on a connected socket.
        let status = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        (status == 0).then_some(credentials.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut uid, mut gid) = (0u32, 0u32);
        // SAFETY: getpeereid writes the peer's uid/gid for a connected socket.
        let status = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) };
        (status == 0).then_some(uid)
    }
}

async fn handle(
    mut stream: UnixStream,
    sessions: Sessions,
    scrollback: usize,
    socket: Arc<PathBuf>,
) -> Result<()> {
    // Only our own uid may drive the daemon. The socket is already 0600, but
    // this also rejects a root process and makes the trust boundary explicit:
    // whoever connects controls every terminal.
    let daemon_uid = unsafe { libc::geteuid() };
    match peer_uid(&stream) {
        Some(uid) if uid == daemon_uid => {}
        other => {
            tracing::warn!("ptyd: rejected connection from uid {other:?} (expected {daemon_uid})");
            return Ok(());
        }
    }
    let Some((kind, payload)) = read_frame(&mut stream).await? else {
        return Ok(());
    };
    if kind != KIND_JSON {
        bail!("expected a request");
    }
    let req: Request = serde_json::from_slice(&payload)?;
    let resp = match req {
        Request::Hello => Response {
            protocol: Some(PROTOCOL),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            instance: Some(instance().into()),
            ..Response::ok()
        },
        Request::List => {
            let list: Vec<Arc<Session>> = sessions.lock().unwrap().values().cloned().collect();
            let mut terminals: Vec<TerminalInfo> =
                list.iter().map(|session| terminal_info(session)).collect();
            terminals.extend(ptyd_pipe::list());
            Response {
                terminals: Some(terminals),
                ..Response::ok()
            }
        }
        Request::Create(request) => match if request.acp {
            ptyd_pipe::create(*request)
        } else {
            create(&sessions, *request, scrollback)
        } {
            Ok(id) => Response {
                id: Some(id),
                ..Response::ok()
            },
            Err(e) => Response::err(format!("{e:#}")),
        },
        Request::Kill { id } => {
            let session = sessions.lock().unwrap().get(&id).cloned();
            if let Some(session) = session {
                hang_up(&session);
                Response::ok()
            } else if let Some(pipe) = ptyd_pipe::get(&id) {
                pipe.hang_up();
                Response::ok()
            } else {
                Response::err("no such terminal")
            }
        }
        Request::Rename { id, title } => {
            if let Some(session) = sessions.lock().unwrap().get(&id) {
                *session.title.lock().unwrap() = title;
                Response::ok()
            } else if let Some(pipe) = ptyd_pipe::get(&id) {
                pipe.rename(title);
                Response::ok()
            } else {
                Response::err("no such terminal")
            }
        }
        Request::Share { id, shared } => {
            if let Some(session) = sessions.lock().unwrap().get(&id) {
                session.shared.store(shared, Ordering::Relaxed);
                Response::ok()
            } else if let Some(pipe) = ptyd_pipe::get(&id) {
                pipe.share(shared);
                Response::ok()
            } else {
                Response::err("no such terminal")
            }
        }
        Request::PipeSend { id, message } => match ptyd_pipe::get(&id) {
            // The write can block on a program that is not reading.
            Some(pipe) => match tokio::task::spawn_blocking(move || pipe.send(&message)).await? {
                Ok(()) => Response::ok(),
                Err(e) => Response::err(format!("{e:#}")),
            },
            None => Response::err("no such terminal"),
        },
        Request::PipeAttach { id, from } => {
            return match ptyd_pipe::get(&id) {
                Some(pipe) => ptyd_pipe::attach(stream, pipe, from).await,
                None => write_json(&mut stream, &Response::err("no such terminal")).await,
            };
        }
        Request::Attach { id, cols, rows } => {
            let session = sessions.lock().unwrap().get(&id).cloned();
            return match session {
                Some(session) => attach(stream, session, cols, rows).await,
                None => write_json(&mut stream, &Response::err("no such terminal")).await,
            };
        }
        Request::Upgrade {
            exe,
            scrollback: new_scrollback,
        } => return upgrade(stream, sessions, &socket, exe, new_scrollback).await,
        Request::Input { id, data } => match sessions.lock().unwrap().get(&id).cloned() {
            Some(session) => match session.writer.lock().unwrap().write_all(data.as_bytes()) {
                Ok(()) => Response::ok(),
                Err(e) => Response::err(format!("writing to the terminal: {e}")),
            },
            None => Response::err("no such terminal"),
        },
        Request::Screen { id } => match sessions.lock().unwrap().get(&id).cloned() {
            Some(session) => {
                let screen = session.screen.lock().unwrap();
                let cols = screen.parser.screen().size().1.get();
                Response {
                    screen: Some(screen.parser.screen().rows(0, cols).collect()),
                    ..Response::ok()
                }
            }
            None => Response::err("no such terminal"),
        },
        Request::Resize { .. } => Response::err("resize outside of attach"),
    };
    write_json(&mut stream, &resp).await
}

/// Identifies this process. A daemon that replaces itself keeps its pid, so
/// clients tell the new one apart by this value.
fn instance() -> &'static str {
    static INSTANCE: OnceLock<String> = OnceLock::new();
    INSTANCE.get_or_init(new_id)
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn new_id() -> String {
    let bytes: [u8; 6] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// vt100 refuses a size of zero; a saved state could hold one.
fn non_zero(size: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(size).unwrap_or(std::num::NonZeroU16::MIN)
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    // Caps bound per-terminal scrollback memory (≈ rows × cols × 32 B × history).
    PtySize {
        rows: rows.clamp(2, 400),
        cols: cols.clamp(2, 500),
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Environment variables a login shell legitimately needs, inherited from
/// ptyd's own environment. Everything else (including any `Environment=`
/// secrets of the systemd service, and codeenv's own vars) is dropped.
pub(crate) const ENV_ALLOW: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PATH",
    "LANG",
    "LANGUAGE",
    "TZ",
    "XDG_RUNTIME_DIR",
    "SSH_AUTH_SOCK",
];

/// Name of the environment variable that holds the terminal id.
pub const TERMINAL_ENV: &str = "CODEENV_TERMINAL";

/// Set once the daemon starts preparing to replace itself. New terminals are
/// refused from then on, so none is lost in the switch.
pub(crate) static UPGRADING: AtomicBool = AtomicBool::new(false);

fn create(sessions: &Sessions, request: CreateRequest, scrollback: usize) -> Result<String> {
    if UPGRADING.load(Ordering::SeqCst) {
        bail!("ptyd is restarting; try again");
    }
    let id = new_id();
    let dimensions = pty_size(request.cols, request.rows);
    let pair = native_pty_system().openpty(dimensions).context("openpty")?;
    let mut cmd = CommandBuilder::new(&request.shell);
    cmd.arg("-l");
    if let Some(command) = request
        .command
        .as_deref()
        .filter(|command| !command.trim().is_empty())
    {
        // Interactive, so that the shell reads the same startup files as in a
        // plain terminal and the command finds the same PATH.
        cmd.arg("-i");
        cmd.arg("-c");
        cmd.arg(command);
    }
    cmd.cwd(&request.cwd);
    // Start from a clean environment, keep only what a shell needs, then add
    // the per-terminal vars the client asked for.
    cmd.env_clear();
    for (key, value) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|key| ENV_ALLOW.contains(&key) || key.starts_with("LC_"))
        {
            cmd.env(key, value);
        }
    }
    for (key, value) in &request.env {
        cmd.env(key, value.replace("{id}", &id));
    }
    // Inherited by everything started here, even a server that detaches from
    // the shell. The ports panel reads it to find the terminal of a listener.
    cmd.env(TERMINAL_ENV, &id);
    let child = pair
        .slave
        .spawn_command(cmd)
        .with_context(|| format!("starting {}", request.shell))?;
    let pid = child.process_id();
    // The child is reaped by `wait_for_exit`, which only needs the pid. Unlike
    // the handle, the pid can be saved and used again by the next daemon.
    drop(child);
    drop(pair.slave);
    let master = own_master(pair.master.as_ref())?;
    drop(pair.master);
    let writer = File::from(master.try_clone().context("dup PTY master")?);

    let session = Arc::new(Session {
        id: id.clone(),
        owner: request.owner,
        button: request.button,
        title: Mutex::new(request.title),
        shared: AtomicBool::new(request.shared),
        created: now(),
        pid,
        master,
        writer: Mutex::new(writer),
        screen: Mutex::new(Screen {
            parser: vt100::Parser::new(
                non_zero(dimensions.rows),
                non_zero(dimensions.cols),
                scrollback,
            ),
            clients: Vec::new(),
            frozen: false,
            epoch: 0,
        }),
        activity: AtomicU64::new(now()),
        alive: AtomicBool::new(true),
    });
    sessions.lock().unwrap().insert(id.clone(), session.clone());
    if UPGRADING.load(Ordering::SeqCst) {
        // The upgrade listed the sessions before this one was added.
        hang_up(&session);
        bail!("ptyd is restarting; try again");
    }
    spawn_reader(session, sessions.clone(), 0)?;
    Ok(id)
}

/// Reads the terminal's output into its screen and to its clients, then
/// cleans up after the program exits.
///
/// Reading happens under the screen lock, after `poll` reports data. A
/// snapshot taken under the same lock therefore never misses bytes that were
/// read but not yet processed, which the upgrade relies on.
fn spawn_reader(session: Arc<Session>, sessions: Sessions, epoch: u64) -> Result<()> {
    let mut reader = File::from(session.master.try_clone().context("dup PTY master")?);
    let name = format!("pty-{}", session.id);
    std::thread::Builder::new().name(name).spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            wait_readable(&reader);
            let bytes_read = {
                let mut screen = session.screen.lock().unwrap();
                if screen.frozen || screen.epoch != epoch {
                    // Handed over to the next daemon, or replaced by a newer
                    // reader after an upgrade was abandoned.
                    return;
                }
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => 0,
                    Ok(bytes_read) => {
                        let data: Arc<[u8]> = Arc::from(&buf[..bytes_read]);
                        session.activity.store(now(), Ordering::Relaxed);
                        // Parse and fan out under one lock, so an attaching client
                        // gets a snapshot and then exactly the bytes after it.
                        screen.parser.process(&data);
                        screen.clients.retain(|client| {
                            client.try_send(TerminalEvent::Data(data.clone())).is_ok()
                        });
                        bytes_read
                    }
                }
            };
            if bytes_read == 0 {
                break;
            }
        }
        // All slave fds are closed: the program and everything it started
        // on this terminal are gone.
        if let Some(pid) = session.pid {
            wait_for_exit(pid);
        }
        // Reaped: the pid may now be reused, so forbid any later SIGKILL.
        session.alive.store(false, Ordering::SeqCst);
        sessions.lock().unwrap().remove(&session.id);
        for client in session.screen.lock().unwrap().clients.drain(..) {
            let _ = client.try_send(TerminalEvent::Exit);
        }
        tracing::info!("terminal {} exited", session.id);
    })?;
    Ok(())
}

/// Blocks until the descriptor has data to read or has hung up.
pub(crate) fn wait_readable(file: &File) {
    let mut poll = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `poll` is a valid pollfd and the count is 1.
        let status = unsafe { libc::poll(&mut poll, 1, -1) };
        if status >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
        {
            return;
        }
    }
}

/// Collects the exit status of the shell, which is our child.
fn wait_for_exit(pid: u32) {
    let mut status = 0;
    loop {
        // SAFETY: waitpid writes the status through a valid pointer.
        let result = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
        if result >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
        {
            return;
        }
    }
}

/// Like closing a terminal window: SIGHUP to the shell and to the foreground
/// job; the shell forwards it to its other jobs.
fn hang_up(session: &Arc<Session>) {
    let foreground_group = session.foreground_group();
    // SAFETY: plain signal sends to pids/process groups of this terminal.
    unsafe {
        if let Some(pid) = session.pid {
            libc::kill(pid as libc::pid_t, libc::SIGHUP);
        }
        if let Some(group_id) = foreground_group {
            libc::kill(-group_id, libc::SIGHUP);
        }
    }
    // Escalate to SIGKILL after three seconds if the child has not been reaped.
    let session = session.clone();
    let id = session.id.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("kill-{id}"))
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            if !session.alive.load(Ordering::SeqCst) {
                return;
            }
            let foreground_group = session.foreground_group();
            unsafe {
                if let Some(group_id) = foreground_group {
                    libc::kill(-group_id, libc::SIGKILL);
                }
                if let Some(pid) = session.pid {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
        });
    // SIGHUP has already been sent even if the follow-up thread fails.
    if let Err(e) = spawned {
        tracing::warn!("ptyd: could not schedule SIGKILL for {id}: {e}");
    }
}

fn terminal_info(session: &Session) -> TerminalInfo {
    let foreground_pid = session.foreground_group().map(|p| p as u32).or(session.pid);
    let clients = session.screen.lock().unwrap().clients.len() as u32;
    TerminalInfo {
        id: session.id.clone(),
        title: session.title.lock().unwrap().clone(),
        owner: session.owner.clone(),
        created: session.created,
        cwd: foreground_pid
            .and_then(crate::procinfo::cwd)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        command: foreground_pid
            .and_then(crate::procinfo::name)
            .unwrap_or_default(),
        clients,
        activity: session.activity.load(Ordering::Relaxed),
        pid: session.pid.unwrap_or(0),
        shared: session.shared.load(Ordering::Relaxed),
        acp: false,
        acp_mode: String::new(),
        acp_model: String::new(),
        acp_effort: String::new(),
        acp_open: String::new(),
        acp_mcp: String::new(),
        acp_providers: String::new(),
        button: session.button.clone(),
    }
}

async fn attach(stream: UnixStream, session: Arc<Session>, cols: u16, rows: u16) -> Result<()> {
    resize(&session, cols, rows);
    let (tx, mut rx) = mpsc::channel(CLIENT_QUEUE);
    let screen_bytes = {
        let mut screen = session.screen.lock().unwrap();
        let screen_bytes = snapshot(&mut screen.parser);
        screen.clients.push(tx);
        screen_bytes
    };
    let (mut reader, mut writer) = stream.into_split();
    write_json(&mut writer, &Response::ok()).await?;
    // The snapshot of a large, heavily-coloured scrollback can be tens of MB;
    // send it as bounded frames so it never exceeds the client's frame limit.
    for chunk in screen_bytes.chunks(256 * 1024) {
        write_frame(&mut writer, KIND_DATA, chunk).await?;
    }

    let output = async {
        while let Some(event) = rx.recv().await {
            match event {
                TerminalEvent::Data(data) => write_frame(&mut writer, KIND_DATA, &data).await?,
                TerminalEvent::Exit => {
                    write_json(
                        &mut writer,
                        &Response {
                            event: Some("exit".into()),
                            ..Response::ok()
                        },
                    )
                    .await?;
                    break;
                }
            }
        }
        anyhow::Ok(())
    };
    let input = async {
        while let Some((kind, payload)) = read_frame(&mut reader).await? {
            match kind {
                // Keystrokes are tiny and the PTY write returns at once; doing
                // it inline avoids spawning a task per frame.
                KIND_DATA => {
                    session.writer.lock().unwrap().write_all(&payload)?;
                }
                KIND_JSON => match serde_json::from_slice::<Request>(&payload)? {
                    Request::Resize { cols, rows } => resize(&session, cols, rows),
                    other => bail!("unexpected {other:?} on attached stream"),
                },
                kind => bail!("unknown frame kind {kind}"),
            }
        }
        anyhow::Ok(())
    };
    // Either side ending ends the attachment.
    let result = tokio::select! {
        result = output => result,
        result = input => result,
    };
    // Unsubscribe now rather than on the next output, so the client count
    // shown in the UI is right even for an idle terminal.
    drop(rx);
    session
        .screen
        .lock()
        .unwrap()
        .clients
        .retain(|c| !c.is_closed());
    result
}

/// The terminal takes the size of the most recent client to attach or resize.
fn resize(session: &Session, cols: u16, rows: u16) {
    let dimensions = pty_size(cols, rows);
    if let Err(e) = session.set_size(dimensions) {
        tracing::warn!("terminal {}: resize: {e}", session.id);
    }
    session
        .screen
        .lock()
        .unwrap()
        .parser
        .screen_mut()
        .set_size(non_zero(dimensions.rows), non_zero(dimensions.cols));
}

/// Bytes that bring a freshly reset terminal to the state of `parser`:
/// scrollback (normal screen only), screen contents, cursor, input modes.
pub fn snapshot(parser: &mut vt100::Parser) -> Vec<u8> {
    let screen = parser.screen_mut();
    let (rows, cols) = screen.size();
    let mut bytes = Vec::new();
    if screen.alternate_screen() {
        // Save the hidden normal screen too: leaving a full-screen program
        // after an upgrade must restore the shell and its history. Work on a
        // copy so the live parser (including an incomplete escape) is untouched.
        let mut normal = vt100::Parser::new(rows, cols, 0);
        *normal.screen_mut() = screen.clone();
        normal.process(b"\x1b[?1049l");
        bytes.extend_from_slice(&snapshot(&mut normal));
        bytes.extend_from_slice(b"\x1b[?1049h");
    } else {
        screen.set_scrollback(usize::MAX);
        let history_rows = screen.scrollback();
        let mut offset = history_rows;
        while offset > 0 {
            screen.set_scrollback(offset);
            let page_rows = offset.min(usize::from(rows.get()));
            for row in screen.rows_formatted(0, cols.get()).take(page_rows) {
                bytes.extend_from_slice(row.as_bytes());
                bytes.extend_from_slice(b"\x1b[0m\r\n");
            }
            offset -= page_rows;
        }
        screen.set_scrollback(0);
        if history_rows > 0 {
            // Scroll the last page of history off-screen before the screen
            // is redrawn over it.
            bytes.extend(std::iter::repeat_n(b'\n', usize::from(rows.get())));
        }
    }
    bytes.extend_from_slice(screen.state_formatted().as_bytes());
    bytes
}

/// A private duplicate of the PTY master that the daemon owns.
///
/// It is not `take_writer()` or the original descriptor: the writer's Drop
/// writes "\n" + VEOF into the terminal, i.e. sends EOF to the program.
fn own_master(master: &dyn MasterPty) -> Result<OwnedFd> {
    let fd = master
        .as_raw_fd()
        .ok_or_else(|| anyhow!("PTY master has no file descriptor"))?;
    // SAFETY: `fd` is open and owned by `master`; the duplicate is owned by
    // the returned OwnedFd.
    let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(std::io::Error::last_os_error()).context("dup PTY master");
    }
    Ok(unsafe { OwnedFd::from_raw_fd(dup) })
}

// ---------------------------------------------------------------- upgrade
//
// The daemon replaces itself without ending any terminal. The old process
// stops reading, writes what it knows about each terminal to a state file,
// and `exec`s the new binary. `exec` keeps the pid, so the shells stay its
// children, and it keeps the PTY master descriptors that were left open. The
// kernel buffers whatever the programs print in between.

const STATE_MAGIC: &[u8; 8] = b"CEPTYD\0\x01";
const STATE_VERSION: u32 = 2;
/// The oldest state file this daemon reads. Version 1 had no pipe sessions.
const OLDEST_STATE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct SavedState {
    version: u32,
    sessions: Vec<SavedSession>,
    #[serde(default)]
    pipes: Vec<ptyd_pipe::SavedPipe>,
}

/// What the previous daemon left for this one.
struct Handover {
    terminals: Vec<(SavedSession, Vec<u8>)>,
    pipes: Vec<ptyd_pipe::SavedPipe>,
}

#[derive(Serialize, Deserialize)]
struct SavedSession {
    id: String,
    owner: String,
    #[serde(default)]
    button: String,
    title: String,
    shared: bool,
    created: u64,
    activity: u64,
    pid: Option<u32>,
    /// The PTY master, inherited through `exec`.
    fd: i32,
    rows: u16,
    cols: u16,
    /// Length of this terminal's screen bytes in the state file.
    screen_len: u64,
}

/// Layout: magic, JSON length (u32, big-endian), JSON, then the screen bytes
/// of each terminal, one after the other, in the order of the JSON.
fn write_state(
    path: &Path,
    sessions: Vec<(SavedSession, Vec<u8>)>,
    pipes: Vec<ptyd_pipe::SavedPipe>,
) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let (saved, screens): (Vec<_>, Vec<_>) = sessions.into_iter().unzip();
    let json = serde_json::to_vec(&SavedState {
        version: STATE_VERSION,
        sessions: saved,
        pipes,
    })?;
    let temp = path.with_extension("state.tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)
        .with_context(|| format!("creating {}", temp.display()))?;
    file.write_all(STATE_MAGIC)?;
    file.write_all(&u32::try_from(json.len())?.to_be_bytes())?;
    file.write_all(&json)?;
    for screen in screens {
        file.write_all(&screen)?;
    }
    file.sync_all()?;
    std::fs::rename(&temp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

fn read_state(path: &Path) -> Result<Handover> {
    let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let rest = data
        .strip_prefix(STATE_MAGIC)
        .ok_or_else(|| anyhow!("not a ptyd state file"))?;
    let (len, rest) = rest
        .split_first_chunk::<4>()
        .ok_or_else(|| anyhow!("truncated state file"))?;
    let len = u32::from_be_bytes(*len) as usize;
    if rest.len() < len {
        bail!("truncated state file");
    }
    let (json, mut screens) = rest.split_at(len);
    let state: SavedState = serde_json::from_slice(json)?;
    if !(OLDEST_STATE_VERSION..=STATE_VERSION).contains(&state.version) {
        bail!("state version {} is not supported", state.version);
    }
    let mut sessions = Vec::new();
    for saved in state.sessions {
        let len = usize::try_from(saved.screen_len)?;
        if screens.len() < len {
            bail!("truncated state file");
        }
        let (screen, tail) = screens.split_at(len);
        sessions.push((saved, screen.to_vec()));
        screens = tail;
    }
    Ok(Handover {
        terminals: sessions,
        pipes: state.pipes,
    })
}

pub(crate) fn set_inheritable(fd: i32, inheritable: bool) -> std::io::Result<()> {
    // SAFETY: fcntl on a descriptor number; failure is reported by the result.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let flags = if inheritable {
            flags & !libc::FD_CLOEXEC
        } else {
            flags | libc::FD_CLOEXEC
        };
        if libc::fcntl(fd, libc::F_SETFD, flags) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Adopts the terminals of the previous daemon.
fn restore(path: &Path, sessions: &Sessions, scrollback: usize) -> Result<usize> {
    let Handover {
        terminals: saved,
        pipes,
    } = read_state(path)?;
    let mut count = ptyd_pipe::restore(pipes);
    // Back to close-on-exec first: shells started from now on must not
    // inherit the masters of other terminals.
    for (saved, _) in &saved {
        if let Err(e) = set_inheritable(saved.fd, false) {
            tracing::warn!("terminal {}: descriptor {}: {e}", saved.id, saved.fd);
        }
    }
    for (saved, screen_bytes) in saved {
        // SAFETY: the previous daemon left this descriptor open for us and
        // nothing else in this process uses it.
        let master = unsafe { OwnedFd::from_raw_fd(saved.fd) };
        let writer = match master.try_clone() {
            Ok(duplicate) => File::from(duplicate),
            Err(e) => {
                tracing::warn!("terminal {}: lost its PTY: {e}", saved.id);
                continue;
            }
        };
        let mut parser = vt100::Parser::new(non_zero(saved.rows), non_zero(saved.cols), scrollback);
        parser.process(&screen_bytes);
        let session = Arc::new(Session {
            id: saved.id,
            owner: saved.owner,
            button: saved.button,
            title: Mutex::new(saved.title),
            shared: AtomicBool::new(saved.shared),
            created: saved.created,
            master,
            writer: Mutex::new(writer),
            screen: Mutex::new(Screen {
                parser,
                clients: Vec::new(),
                frozen: false,
                epoch: 0,
            }),
            activity: AtomicU64::new(saved.activity),
            pid: saved.pid,
            alive: AtomicBool::new(true),
        });
        sessions
            .lock()
            .unwrap()
            .insert(session.id.clone(), session.clone());
        spawn_reader(session, sessions.clone(), 0)?;
        count += 1;
    }
    std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
    Ok(count)
}

/// Stops reading every terminal, writes the state file and lets the
/// descriptors cross `exec`. Undoes everything if any step fails.
fn prepare_upgrade(sessions: &Sessions, state_path: &Path) -> Result<Vec<Arc<Session>>> {
    // A terminal created after this point sees the flag and refuses itself.
    let list: Vec<Arc<Session>> = sessions.lock().unwrap().values().cloned().collect();
    let prepared = (|| {
        let mut saved = Vec::new();
        for session in &list {
            let mut screen = session.screen.lock().unwrap();
            screen.frozen = true;
            let (rows, cols) = screen.parser.screen().size();
            let screen_bytes = snapshot(&mut screen.parser);
            drop(screen);
            saved.push((
                SavedSession {
                    id: session.id.clone(),
                    owner: session.owner.clone(),
                    button: session.button.clone(),
                    title: session.title.lock().unwrap().clone(),
                    shared: session.shared.load(Ordering::Relaxed),
                    created: session.created,
                    activity: session.activity.load(Ordering::Relaxed),
                    pid: session.pid,
                    fd: session.master.as_raw_fd(),
                    rows: rows.get(),
                    cols: cols.get(),
                    screen_len: screen_bytes.len() as u64,
                },
                screen_bytes,
            ));
        }
        let pipes = ptyd_pipe::freeze()?;
        write_state(state_path, saved, pipes)?;
        for session in &list {
            set_inheritable(session.master.as_raw_fd(), true)?;
        }
        anyhow::Ok(())
    })();
    match prepared {
        Ok(()) => Ok(list),
        Err(e) => {
            cancel_upgrade(sessions, &list, state_path);
            Err(e)
        }
    }
}

/// The new daemon did not start: go on serving as before.
fn cancel_upgrade(sessions: &Sessions, list: &[Arc<Session>], state_path: &Path) {
    let _ = std::fs::remove_file(state_path);
    ptyd_pipe::unfreeze();
    for session in list {
        let _ = set_inheritable(session.master.as_raw_fd(), false);
        let epoch = {
            let mut screen = session.screen.lock().unwrap();
            screen.frozen = false;
            screen.epoch += 1;
            screen.epoch
        };
        // A reader that was waiting when the terminal froze sees the new
        // epoch and exits; this one takes over.
        if let Err(e) = spawn_reader(session.clone(), sessions.clone(), epoch) {
            tracing::error!("terminal {}: cannot resume reading: {e:#}", session.id);
        }
    }
    UPGRADING.store(false, Ordering::SeqCst);
}

async fn upgrade(
    mut stream: UnixStream,
    sessions: Sessions,
    socket: &Path,
    exe: PathBuf,
    scrollback: usize,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let runnable = std::fs::metadata(&exe)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0);
    if !runnable {
        let message = format!("{} is not an executable file", exe.display());
        return write_json(&mut stream, &Response::err(message)).await;
    }
    if UPGRADING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return write_json(&mut stream, &Response::err("an upgrade is already running")).await;
    }
    let state_path = socket.with_extension("state");
    let prepared = {
        let (sessions, state_path) = (sessions.clone(), state_path.clone());
        tokio::task::spawn_blocking(move || prepare_upgrade(&sessions, &state_path)).await?
    };
    let list = match prepared {
        Ok(list) => list,
        Err(e) => return write_json(&mut stream, &Response::err(format!("{e:#}"))).await,
    };
    // The answer goes out before the process is replaced: the connection
    // closes during `exec`.
    if let Err(e) = write_json(&mut stream, &Response::ok()).await {
        cancel_upgrade(&sessions, &list, &state_path);
        return Err(e);
    }
    let error = exec_daemon(&exe, socket, scrollback, &state_path);
    tracing::error!("starting {}: {error}; keeping this daemon", exe.display());
    cancel_upgrade(&sessions, &list, &state_path);
    Ok(())
}

/// Replaces this process. Only returns, with the error, when that fails.
///
/// Calls `execv` itself. `Command::exec` goes through `execvp`, which runs a
/// file that is not a program with `/bin/sh`: the daemon would then turn into
/// a shell that exits at once, taking every terminal with it.
fn exec_daemon(exe: &Path, socket: &Path, scrollback: usize, state_path: &Path) -> std::io::Error {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let arguments = [
        exe.as_os_str().to_owned(),
        "ptyd".into(),
        "--socket".into(),
        socket.as_os_str().to_owned(),
        "--scrollback".into(),
        scrollback.to_string().into(),
        "--restore".into(),
        state_path.as_os_str().to_owned(),
    ];
    let Ok(arguments) = arguments
        .iter()
        .map(|argument| CString::new(argument.as_bytes()))
        .collect::<Result<Vec<_>, _>>()
    else {
        return std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in an argument");
    };
    let mut argv: Vec<*const libc::c_char> = arguments.iter().map(|a| a.as_ptr()).collect();
    argv.push(std::ptr::null());
    // SAFETY: argv is a NULL-terminated array of valid C strings that outlive
    // the call. On success this does not return.
    unsafe { libc::execv(arguments[0].as_ptr(), argv.as_ptr()) };
    std::io::Error::last_os_error()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_handle_fragmentation_and_truncated_input() {
        let (mut writer, mut reader) = tokio::io::duplex(1);
        let sent = tokio::spawn(async move {
            write_frame(&mut writer, KIND_DATA, b"hello").await.unwrap();
            write_frame(&mut writer, KIND_JSON, b"{}").await.unwrap();
        });
        assert_eq!(
            read_frame(&mut reader).await.unwrap(),
            Some((KIND_DATA, b"hello".to_vec()))
        );
        assert_eq!(
            read_frame(&mut reader).await.unwrap(),
            Some((KIND_JSON, b"{}".to_vec()))
        );
        assert!(read_frame(&mut reader).await.unwrap().is_none());
        sent.await.unwrap();

        for bytes in [&b"\0\0"[..], &b"\0\0\0\x04\x02hi"[..], &b"\0\0\0\0"[..]] {
            assert!(read_frame(&mut &*bytes).await.is_err());
        }
    }

    /// The daemon being replaced can be one that predates pipe sessions: its
    /// state file is version 1, without any list of them.
    #[test]
    fn a_state_file_from_before_pipe_sessions_is_still_read() {
        let json = br#"{"version":1,"sessions":[{"id":"abc","owner":"a@example.com","title":"T","shared":true,"created":1,"activity":2,"pid":3,"fd":9,"rows":24,"cols":80,"screen_len":2}]}"#;
        let path = std::env::temp_dir().join(format!("ce-state-{:x}", std::process::id()));
        let mut file = STATE_MAGIC.to_vec();
        file.extend_from_slice(&(json.len() as u32).to_be_bytes());
        file.extend_from_slice(json);
        file.extend_from_slice(b"hi");
        std::fs::write(&path, file).unwrap();
        let handover = read_state(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(handover.terminals.len(), 1);
        assert_eq!(handover.terminals[0].0.id, "abc");
        assert_eq!(handover.terminals[0].1, b"hi");
        assert!(handover.pipes.is_empty());
    }

    /// Replaying a snapshot into a fresh terminal reproduces scrollback,
    /// screen and input modes.
    #[test]
    fn snapshot_roundtrip() {
        let mut original = vt100::Parser::new(non_zero(5), non_zero(20), 100);
        for i in 0..12 {
            original.process(format!("\x1b[31mline {i}\x1b[0m\r\n").as_bytes());
        }
        original.process(b"$ \x1b[?1000h\x1b[?1006h\x1b[?2004h");
        let screen_bytes = snapshot(&mut original);
        assert_eq!(original.screen().scrollback(), 0);

        let mut restored = vt100::Parser::new(non_zero(5), non_zero(20), 100);
        restored.process(&screen_bytes);
        assert_eq!(restored.screen().contents(), original.screen().contents());
        assert_eq!(
            restored.screen().cursor_position(),
            original.screen().cursor_position()
        );
        assert_eq!(
            restored.screen().mouse_protocol_mode(),
            vt100::MouseProtocolMode::PressRelease
        );
        assert_eq!(
            restored.screen().mouse_protocol_encoding(),
            vt100::MouseProtocolEncoding::Sgr
        );
        assert!(restored.screen().bracketed_paste());
        assert_eq!(
            restored.screen().cell(0, 0).unwrap().fgcolor(),
            original.screen().cell(0, 0).unwrap().fgcolor()
        );
        // Whole history present above the screen.
        restored.screen_mut().set_scrollback(usize::MAX);
        let history = restored.screen().contents();
        assert!(history.starts_with("line 0"), "{history:?}");

        // Both screen buffers survive, including returning to the shell.
        let mut original = vt100::Parser::new(non_zero(5), non_zero(20), 100);
        original.process(b"history\r\n\x1b[?1049h\x1b[2;3Hvim");
        let mut restored = vt100::Parser::new(non_zero(5), non_zero(20), 100);
        restored.process(&snapshot(&mut original));
        assert!(restored.screen().alternate_screen());
        assert_eq!(restored.screen().contents(), original.screen().contents());
        original.process(b"\x1b[?1049l");
        restored.process(b"\x1b[?1049l");
        assert_eq!(restored.screen().contents(), original.screen().contents());
        assert!(restored.screen().contents().contains("history"));
    }
}
