//! Sessions of a program that talks over pipes instead of a terminal, such as
//! an agent speaking ACP (JSON messages, one per line).
//!
//! The daemon only relays and remembers. Every line the program prints and
//! every message a client sends is appended to a log file, in order, as one
//! JSON record per line. A client attaches from a byte offset: it gets the
//! log from there, then live records. After a restart of the web server, it
//! attaches from 0 and replays the log to rebuild what it knew. The program
//! is a child of the daemon, so it survives restarts of the web server and,
//! like terminals, the daemon replacing itself with a newer binary.
//!
//! Records: `{"d":"in","m":<message>}` for a line the program printed,
//! `{"d":"out","m":<message>}` for a message sent to it,
//! `{"d":"junk","text":"…"}` for a line that is not JSON and
//! `{"d":"exit","code":N,"stderr":"…"}` when the program ended.
//!
//! A session whose program ended on its own stays listed (as `ended`), with
//! its log, until a client closes it: its conversation is still worth reading.
//! Closing a running session removes it as soon as the program is gone. An
//! upgrade of the daemon does not carry ended sessions over.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::ptyd::{
    CreateRequest, ENV_ALLOW, KIND_DATA, Response, TERMINAL_ENV, TerminalInfo, UPGRADING, new_id,
    now, read_frame, set_inheritable, wait_readable, write_frame, write_json,
};

/// A client that falls this many records behind is disconnected; it attaches
/// again from the offset it reached.
const CLIENT_QUEUE: usize = 1024;

/// How much of the program's error output is kept for the exit record.
const STDERR_TAIL: u64 = 4000;

static PIPES: LazyLock<Mutex<HashMap<String, Arc<Pipe>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static DIR: OnceLock<PathBuf> = OnceLock::new();

pub struct Pipe {
    id: String,
    owner: String,
    /// The mode the configuration keeps the agent in. Empty: free.
    acp_mode: String,
    /// The model and the effort the configuration starts the agent with.
    acp_model: String,
    acp_effort: String,
    /// How the session opens (`resume:<id>`, `fork:<id>`, or empty for a new one).
    acp_open: String,
    acp_mcp: String,
    acp_providers: String,
    /// The name of the command that started it.
    button: String,
    title: Mutex<String>,
    shared: AtomicBool,
    cwd: String,
    created: u64,
    pid: u32,
    stdin: Mutex<File>,
    /// The program's output. Kept as a plain descriptor so that it can be
    /// passed to the next daemon across `exec`.
    stdout: OwnedFd,
    log: Mutex<Log>,
    activity: AtomicU64,
    /// Cleared after the program is reaped; checked before a delayed SIGKILL.
    alive: AtomicBool,
    /// The program was asked to end. A session that ended on its own stays,
    /// with its log, until it is closed: the conversation is still worth
    /// reading.
    closing: AtomicBool,
}

struct Log {
    file: File,
    len: u64,
    /// The start of a line that has not ended yet.
    partial: Vec<u8>,
    clients: Vec<mpsc::Sender<Arc<[u8]>>>,
    /// Set while the daemon prepares to replace itself: the reader thread
    /// stops, so what is left unread stays in the kernel's pipe buffer.
    frozen: bool,
    /// Identifies the current reader thread; a stale one exits quietly.
    epoch: u64,
}

impl Log {
    fn append(&mut self, record: &Value) {
        let mut line = record.to_string().into_bytes();
        line.push(b'\n');
        if let Err(e) = self.file.write_all(&line) {
            tracing::error!("pipe log: {e}");
            return;
        }
        self.len += line.len() as u64;
        let line: Arc<[u8]> = Arc::from(line);
        self.clients
            .retain(|client| client.try_send(line.clone()).is_ok());
    }
}

/// Where the logs live: next to the daemon's socket.
pub fn init(socket: &Path) -> Result<()> {
    let dir = socket.with_extension("pipes");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    let _ = DIR.set(dir);
    Ok(())
}

/// Removes the files of sessions that no longer exist, which a daemon that
/// stopped without a handover leaves behind. Run after `restore`.
pub fn forget_stale_files() {
    let Some(dir) = DIR.get() else { return };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let live = PIPES.lock().unwrap();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let id = name.split('.').next().unwrap_or("");
        if !live.contains_key(id) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn dir() -> Result<&'static Path> {
    DIR.get()
        .map(PathBuf::as_path)
        .context("pipe sessions are not initialised")
}

fn log_path(id: &str) -> Result<PathBuf> {
    Ok(dir()?.join(format!("{id}.log")))
}

fn stderr_path(id: &str) -> Result<PathBuf> {
    Ok(dir()?.join(format!("{id}.err")))
}

pub fn get(id: &str) -> Option<Arc<Pipe>> {
    PIPES.lock().unwrap().get(id).cloned()
}

/// The sessions that are open. One that is being closed is gone for the
/// clients at once, even if its program takes a moment to end: nothing would
/// tell them later.
pub fn list() -> Vec<TerminalInfo> {
    let pipes: Vec<Arc<Pipe>> = PIPES.lock().unwrap().values().cloned().collect();
    pipes
        .iter()
        .filter(|pipe| !pipe.closing.load(Ordering::SeqCst))
        .map(|pipe| pipe.info())
        .collect()
}

pub fn create(request: CreateRequest) -> Result<String> {
    if UPGRADING.load(Ordering::SeqCst) {
        bail!("ptyd is restarting; try again");
    }
    let Some(command) = request
        .command
        .as_deref()
        .filter(|command| !command.trim().is_empty())
    else {
        bail!("an ACP session needs a command");
    };
    let id = new_id();
    let log_file = std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .mode(0o600)
        .open(log_path(&id)?)
        .context("creating the log")?;
    let stderr = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(stderr_path(&id)?)
        .context("creating the error log")?;
    let mut cmd = Command::new(&request.shell);
    // As for a terminal: the same startup files, so the command finds the
    // same PATH.
    cmd.args(["-l", "-i", "-c", command]);
    cmd.current_dir(&request.cwd);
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
    cmd.env(TERMINAL_ENV, &id);
    // Its own process group, so that ending the session reaches what the
    // program started.
    cmd.process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr));
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            let _ = std::fs::remove_file(log_path(&id)?);
            let _ = std::fs::remove_file(stderr_path(&id)?);
            return Err(e).with_context(|| format!("starting {}", request.shell));
        }
    };
    let stdin = child.stdin.take().context("no stdin")?;
    let stdout = child.stdout.take().context("no stdout")?;
    let pid = child.id();
    // Reaped by the reader once the output ends; only the pid is needed.
    drop(child);
    let pipe = Arc::new(Pipe {
        id: id.clone(),
        owner: request.owner,
        acp_mode: request.acp_mode,
        acp_model: request.acp_model,
        acp_effort: request.acp_effort,
        acp_open: request.acp_open,
        acp_mcp: request.acp_mcp,
        acp_providers: request.acp_providers,
        button: request.button,
        title: Mutex::new(request.title),
        shared: AtomicBool::new(request.shared),
        cwd: request.cwd.to_string_lossy().into_owned(),
        created: now(),
        pid,
        stdin: Mutex::new(File::from(OwnedFd::from(stdin))),
        stdout: OwnedFd::from(stdout),
        log: Mutex::new(Log {
            file: log_file,
            len: 0,
            partial: Vec::new(),
            clients: Vec::new(),
            frozen: false,
            epoch: 0,
        }),
        activity: AtomicU64::new(now()),
        alive: AtomicBool::new(true),
        closing: AtomicBool::new(false),
    });
    PIPES.lock().unwrap().insert(id.clone(), pipe.clone());
    if UPGRADING.load(Ordering::SeqCst) {
        // The upgrade listed the sessions before this one was added.
        pipe.hang_up();
        bail!("ptyd is restarting; try again");
    }
    spawn_reader(pipe, 0)?;
    Ok(id)
}

impl Pipe {
    pub fn info(&self) -> TerminalInfo {
        TerminalInfo {
            id: self.id.clone(),
            title: self.title.lock().unwrap().clone(),
            owner: self.owner.clone(),
            created: self.created,
            cwd: self.cwd.clone(),
            // Where a terminal shows its foreground program.
            command: if self.alive.load(Ordering::SeqCst) {
                "acp"
            } else {
                "ended"
            }
            .into(),
            clients: self.log.lock().unwrap().clients.len() as u32,
            activity: self.activity.load(Ordering::Relaxed),
            pid: self.pid,
            shared: self.shared.load(Ordering::Relaxed),
            acp: true,
            acp_mode: self.acp_mode.clone(),
            acp_model: self.acp_model.clone(),
            acp_effort: self.acp_effort.clone(),
            acp_open: self.acp_open.clone(),
            acp_mcp: self.acp_mcp.clone(),
            acp_providers: self.acp_providers.clone(),
            button: self.button.clone(),
        }
    }

    pub fn rename(&self, title: String) {
        *self.title.lock().unwrap() = title;
    }

    pub fn share(&self, shared: bool) {
        self.shared.store(shared, Ordering::Relaxed);
    }

    /// Sends one message to the program. It is logged first: the program
    /// cannot answer before it has read the message, and the log has to show
    /// the message before its answer.
    pub fn send(&self, message: &Value) -> Result<()> {
        if !self.alive.load(Ordering::SeqCst) {
            bail!("The agent has stopped");
        }
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        // One writer at a time keeps messages whole. The log lock is not held
        // while writing: a program that is not reading must not stop us from
        // reading what it prints.
        let mut stdin = self.stdin.lock().unwrap();
        {
            let mut log = self.log.lock().unwrap();
            if log.frozen {
                bail!("ptyd is restarting; try again");
            }
            log.append(&json!({"d": "out", "m": message}));
        }
        stdin.write_all(&line).context("writing to the program")
    }

    /// Ends the program: SIGTERM to its process group, SIGKILL if it is still
    /// there after three seconds.
    pub fn hang_up(self: &Arc<Self>) {
        self.closing.store(true, Ordering::SeqCst);
        if !self.alive.load(Ordering::SeqCst) {
            // It ended earlier: closing it removes what was kept.
            forget(self);
            return;
        }
        // SAFETY: plain signal send to the process group of this session.
        unsafe { libc::kill(-(self.pid as libc::pid_t), libc::SIGTERM) };
        let pipe = self.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("kill-{}", self.id))
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                if pipe.alive.load(Ordering::SeqCst) {
                    // SAFETY: as above; `alive` guards against a reused pid.
                    unsafe { libc::kill(-(pipe.pid as libc::pid_t), libc::SIGKILL) };
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("ptyd: could not schedule SIGKILL for {}: {e}", self.id);
        }
    }
}

/// Reads the program's output into the log and to its clients, then cleans up
/// after the program exits.
///
/// Reading happens under the log lock, after `poll` reports data, so that the
/// state saved for an upgrade never misses bytes that were read but not yet
/// logged.
fn spawn_reader(pipe: Arc<Pipe>, epoch: u64) -> Result<()> {
    let mut reader = File::from(pipe.stdout.try_clone().context("dup stdout")?);
    std::thread::Builder::new()
        .name(format!("pipe-{}", pipe.id))
        .spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                wait_readable(&reader);
                let mut log = pipe.log.lock().unwrap();
                if log.frozen || log.epoch != epoch {
                    return;
                }
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        pipe.activity.store(now(), Ordering::Relaxed);
                        split_lines(&mut log, &buf[..count]);
                    }
                }
            }
            loop {
                let mut log = pipe.log.lock().unwrap();
                if log.frozen || log.epoch != epoch {
                    return;
                }
                // Reap and record the exit under the same lock as freeze.
                // A child still running after closing stdout must not hold
                // that lock while we wait for it.
                let Some(code) = reap(pipe.pid) else {
                    drop(log);
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                pipe.alive.store(false, Ordering::SeqCst);
                let stderr = tail_of(&stderr_path(&pipe.id).unwrap_or_default());
                log.append(&json!({"d": "exit", "code": code, "stderr": stderr}));
                log.clients.clear();
                break;
            }
            tracing::info!("pipe session {} exited", pipe.id);
            if pipe.closing.load(Ordering::SeqCst) {
                forget(&pipe);
            }
        })?;
    Ok(())
}

/// Removes a session that ended, with its files.
fn forget(pipe: &Pipe) {
    PIPES.lock().unwrap().remove(&pipe.id);
    let _ = std::fs::remove_file(log_path(&pipe.id).unwrap_or_default());
    let _ = std::fs::remove_file(stderr_path(&pipe.id).unwrap_or_default());
}

/// Appends a record for each complete line in what was read.
fn split_lines(log: &mut Log, bytes: &[u8]) {
    for part in bytes.split_inclusive(|byte| *byte == b'\n') {
        log.partial.extend_from_slice(part);
        if part.last() != Some(&b'\n') {
            continue;
        }
        let line = std::mem::take(&mut log.partial);
        let line = line.trim_ascii();
        if line.is_empty() {
            continue;
        }
        let record = match serde_json::from_slice::<Value>(line) {
            Ok(message) => json!({"d": "in", "m": message}),
            Err(_) => json!({"d": "junk", "text": String::from_utf8_lossy(line)}),
        };
        log.append(&record);
    }
}

/// Collects the exit status without waiting. None means it is still running;
/// Some(None) means the status could not be collected.
fn reap(pid: u32) -> Option<Option<i32>> {
    let mut status = 0;
    loop {
        // SAFETY: waitpid writes the status through a valid pointer.
        let result = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
        if result == 0 {
            return None;
        }
        if result > 0 {
            return Some(
                libc::WIFEXITED(status)
                    .then(|| libc::WEXITSTATUS(status))
                    .or_else(|| libc::WIFSIGNALED(status).then(|| 128 + libc::WTERMSIG(status))),
            );
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Some(None);
        }
    }
}

fn tail_of(path: &Path) -> String {
    let Ok(file) = File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let start = len.saturating_sub(STDERR_TAIL);
    let mut bytes = vec![0; (len - start) as usize];
    if file.read_exact_at(&mut bytes, start).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Sends the log from `from`, then each new record, until the client leaves,
/// falls behind or the program exits.
pub async fn attach(stream: UnixStream, pipe: Arc<Pipe>, from: u64) -> Result<()> {
    let (tx, mut rx) = mpsc::channel(CLIENT_QUEUE);
    // A session that ended has nothing more to tell after its log.
    let (end, alive) = {
        let mut log = pipe.log.lock().unwrap();
        let alive = pipe.alive.load(Ordering::SeqCst);
        if alive {
            log.clients.push(tx);
        }
        (log.len, alive)
    };
    let (mut reader, mut writer) = stream.into_split();
    let answer = Response {
        len: Some(end),
        ..Response::ok()
    };
    write_json(&mut writer, &answer).await?;
    // The log may be read while it grows: records after `end` come through
    // the channel.
    if from < end {
        let file = File::open(log_path(&pipe.id)?).context("opening the log")?;
        let mut offset = from;
        while offset < end {
            let size = (end - offset).min(256 * 1024) as usize;
            let mut chunk = vec![0; size];
            file.read_exact_at(&mut chunk, offset)?;
            write_frame(&mut writer, KIND_DATA, &chunk).await?;
            offset += size as u64;
        }
    }
    if !alive {
        return Ok(());
    }
    let output = async {
        while let Some(record) = rx.recv().await {
            write_frame(&mut writer, KIND_DATA, &record).await?;
        }
        anyhow::Ok(())
    };
    // Nothing is expected from the client; its leaving ends the attachment.
    let input = async {
        while read_frame(&mut reader).await?.is_some() {}
        anyhow::Ok(())
    };
    let result = tokio::select! {
        result = output => result,
        result = input => result,
    };
    drop(rx);
    pipe.log.lock().unwrap().clients.retain(|c| !c.is_closed());
    result
}

// ---------------------------------------------------------- daemon upgrade

#[derive(Debug, Serialize, Deserialize)]
pub struct SavedPipe {
    id: String,
    #[serde(default)]
    closing: bool,
    owner: String,
    /// Absent in the state of a daemon that predates it.
    #[serde(default)]
    acp_mode: String,
    #[serde(default)]
    acp_model: String,
    #[serde(default)]
    acp_effort: String,
    #[serde(default)]
    acp_open: String,
    #[serde(default)]
    acp_mcp: String,
    #[serde(default)]
    acp_providers: String,
    #[serde(default)]
    button: String,
    title: String,
    shared: bool,
    cwd: String,
    created: u64,
    activity: u64,
    pid: u32,
    /// The descriptors of the program's input and output, inherited through
    /// `exec`.
    stdin_fd: i32,
    stdout_fd: i32,
    log_len: u64,
    partial: Vec<u8>,
}

/// The sessions whose program runs. Those that ended are not handed over:
/// they hold no descriptors worth keeping, and their files are removed.
fn live() -> Vec<Arc<Pipe>> {
    let pipes = PIPES.lock().unwrap();
    pipes
        .values()
        .filter(|pipe| pipe.alive.load(Ordering::SeqCst))
        .cloned()
        .collect()
}

/// Stops reading every session and lets the descriptors cross `exec`. Undoes
/// what it did if a step fails.
pub fn freeze() -> Result<Vec<SavedPipe>> {
    let pipes = live();
    let mut saved = Vec::new();
    let result = (|| {
        for pipe in &pipes {
            // A blocked writer must not stall the upgrade. Once frozen, new
            // sends fail before changing the saved log length.
            let stdin = pipe
                .stdin
                .try_lock()
                .map_err(|_| anyhow::anyhow!("a pipe send is still in progress"))?;
            let mut log = pipe.log.lock().unwrap();
            log.frozen = true;
            let (log_len, partial) = (log.len, log.partial.clone());
            drop(log);
            let stdin_fd = stdin.as_raw_fd();
            let stdout_fd = pipe.stdout.as_raw_fd();
            set_inheritable(stdin_fd, true)?;
            set_inheritable(stdout_fd, true)?;
            saved.push(SavedPipe {
                closing: pipe.closing.load(Ordering::SeqCst),
                id: pipe.id.clone(),
                owner: pipe.owner.clone(),
                acp_mode: pipe.acp_mode.clone(),
                acp_model: pipe.acp_model.clone(),
                acp_effort: pipe.acp_effort.clone(),
                acp_open: pipe.acp_open.clone(),
                acp_mcp: pipe.acp_mcp.clone(),
                acp_providers: pipe.acp_providers.clone(),
                button: pipe.button.clone(),
                title: pipe.title.lock().unwrap().clone(),
                shared: pipe.shared.load(Ordering::Relaxed),
                cwd: pipe.cwd.clone(),
                created: pipe.created,
                activity: pipe.activity.load(Ordering::Relaxed),
                pid: pipe.pid,
                stdin_fd,
                stdout_fd,
                log_len,
                partial,
            });
        }
        anyhow::Ok(())
    })();
    if let Err(e) = result {
        unfreeze();
        return Err(e);
    }
    Ok(saved)
}

/// The new daemon did not start: go on serving as before.
pub fn unfreeze() {
    let pipes = live();
    for pipe in pipes {
        if !pipe.log.lock().unwrap().frozen {
            continue;
        }
        let _ = set_inheritable(pipe.stdin.lock().unwrap().as_raw_fd(), false);
        let _ = set_inheritable(pipe.stdout.as_raw_fd(), false);
        let epoch = {
            let mut log = pipe.log.lock().unwrap();
            log.frozen = false;
            log.epoch += 1;
            log.epoch
        };
        // A reader that was waiting when the session froze sees the new epoch
        // and exits; this one takes over.
        if let Err(e) = spawn_reader(pipe.clone(), epoch) {
            tracing::error!("pipe session {}: cannot resume reading: {e:#}", pipe.id);
        }
    }
}

/// Adopts the sessions of the previous daemon.
pub fn restore(saved: Vec<SavedPipe>) -> usize {
    let mut count = 0;
    for saved in saved {
        match adopt(saved) {
            Ok(()) => count += 1,
            Err(e) => tracing::warn!("a pipe session could not be restored: {e:#}"),
        }
    }
    count
}

fn adopt(saved: SavedPipe) -> Result<()> {
    // Back to close-on-exec: programs started from now on must not inherit
    // the pipes of other sessions.
    set_inheritable(saved.stdin_fd, false)?;
    set_inheritable(saved.stdout_fd, false)?;
    // SAFETY: the previous daemon left these descriptors open for us and
    // nothing else in this process uses them.
    let (stdin, stdout) = unsafe {
        (
            OwnedFd::from_raw_fd(saved.stdin_fd),
            OwnedFd::from_raw_fd(saved.stdout_fd),
        )
    };
    let file = std::fs::OpenOptions::new()
        .append(true)
        .open(log_path(&saved.id)?)
        .context("opening the log")?;
    if file.metadata()?.len() != saved.log_len {
        bail!("the log of {} changed during the handover", saved.id);
    }
    let pipe = Arc::new(Pipe {
        id: saved.id.clone(),
        owner: saved.owner,
        acp_mode: saved.acp_mode,
        acp_model: saved.acp_model,
        acp_effort: saved.acp_effort,
        acp_open: saved.acp_open,
        acp_mcp: saved.acp_mcp,
        acp_providers: saved.acp_providers,
        button: saved.button,
        title: Mutex::new(saved.title),
        shared: AtomicBool::new(saved.shared),
        cwd: saved.cwd,
        created: saved.created,
        pid: saved.pid,
        stdin: Mutex::new(File::from(stdin)),
        stdout,
        log: Mutex::new(Log {
            file,
            len: saved.log_len,
            partial: saved.partial,
            clients: Vec::new(),
            frozen: false,
            epoch: 0,
        }),
        activity: AtomicU64::new(saved.activity),
        alive: AtomicBool::new(true),
        closing: AtomicBool::new(saved.closing),
    });
    PIPES.lock().unwrap().insert(saved.id, pipe.clone());
    spawn_reader(pipe.clone(), 0)?;
    if saved.closing {
        // exec discarded the old daemon's delayed SIGKILL thread.
        pipe.hang_up();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freezing_refuses_busy_writers_and_prevents_later_log_writes() {
        let path = std::env::temp_dir().join(format!("ce-freeze-{}", rand::random::<u64>()));
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let pipe = Arc::new(Pipe {
            id: "freeze-test".into(),
            owner: "test".into(),
            acp_mode: String::new(),
            acp_model: String::new(),
            acp_effort: String::new(),
            acp_open: String::new(),
            acp_mcp: String::new(),
            acp_providers: String::new(),
            button: String::new(),
            title: Mutex::new("test".into()),
            shared: AtomicBool::new(false),
            cwd: "/".into(),
            created: 0,
            pid: 0,
            stdin: Mutex::new(file.try_clone().unwrap()),
            stdout: file.try_clone().unwrap().into(),
            log: Mutex::new(Log {
                file,
                len: 0,
                partial: Vec::new(),
                clients: Vec::new(),
                frozen: false,
                epoch: 0,
            }),
            activity: AtomicU64::new(0),
            alive: AtomicBool::new(true),
            closing: AtomicBool::new(false),
        });
        PIPES.lock().unwrap().insert(pipe.id.clone(), pipe.clone());
        let writer = pipe.stdin.lock().unwrap();
        assert!(freeze().is_err());
        assert!(!pipe.log.lock().unwrap().frozen);
        drop(writer);
        let saved = freeze().unwrap();
        assert_eq!(saved.len(), 1);
        assert!(pipe.send(&json!({"message":"late"})).is_err());
        assert_eq!(
            pipe.log.lock().unwrap().file.metadata().unwrap().len(),
            saved[0].log_len
        );
        set_inheritable(saved[0].stdin_fd, false).unwrap();
        set_inheritable(saved[0].stdout_fd, false).unwrap();
        PIPES.lock().unwrap().remove(&pipe.id);
        std::fs::remove_file(path).unwrap();
    }
}
