//! Runs the real daemon binary with pipe sessions: a program that talks in
//! JSON lines, kept by the daemon across the web server's restarts and across
//! the daemon replacing itself.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const JSON: u8 = 1;
const DATA: u8 = 2;

fn send(stream: &mut UnixStream, kind: u8, payload: &[u8]) {
    let len = (payload.len() + 1) as u32;
    stream.write_all(&len.to_be_bytes()).unwrap();
    stream.write_all(&[kind]).unwrap();
    stream.write_all(payload).unwrap();
}

fn receive(stream: &mut UnixStream) -> Option<(u8, Vec<u8>)> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).ok()?;
    let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
    stream.read_exact(&mut body).ok()?;
    Some((body[0], body[1..].to_vec()))
}

fn request(socket: &Path, request: Value) -> Option<Value> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    send(&mut stream, JSON, request.to_string().as_bytes());
    let (_, payload) = receive(&mut stream)?;
    serde_json::from_slice(&payload).ok()
}

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_daemon(dir: &Path) -> (Daemon, Value) {
    std::fs::create_dir_all(dir).unwrap();
    let socket = dir.join("ptyd.sock");
    let daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_codeenv"))
            .args(["ptyd", "--socket"])
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(hello) = request(&socket, json!({"op":"hello"})) {
            return (daemon, hello);
        }
        assert!(Instant::now() < deadline, "ptyd did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn create(socket: &Path, command: &str) -> String {
    let created = request(
        socket,
        json!({"op":"create","owner":"a@example.com","title":"Agent","cwd":"/","shell":"/bin/sh",
               "env":[],"command":command,"shared":true,"acp":true,"cols":80,"rows":24}),
    )
    .unwrap();
    assert_eq!(created["ok"], true, "{created}");
    created["id"].as_str().unwrap().to_string()
}

/// An attached log stream. Frames may cut a line anywhere, so lines are
/// rebuilt here, and `offset` counts the bytes received (where to attach
/// again).
struct Log {
    stream: UnixStream,
    pending: Vec<u8>,
    offset: u64,
}

impl Log {
    fn attach(socket: &Path, id: &str, from: u64) -> Log {
        let mut stream = UnixStream::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        send(
            &mut stream,
            JSON,
            json!({"op":"pipe_attach","id":id,"from":from})
                .to_string()
                .as_bytes(),
        );
        let (kind, payload) = receive(&mut stream).unwrap();
        assert_eq!(kind, JSON);
        let answer: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(answer["ok"], true, "{answer}");
        assert!(answer["len"].as_u64().unwrap() >= from, "{answer}");
        Log {
            stream,
            pending: Vec::new(),
            offset: from,
        }
    }

    /// The next record, or None when the stream ended.
    fn next(&mut self) -> Option<Value> {
        loop {
            if let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=end).collect();
                self.offset += line.len() as u64;
                return Some(serde_json::from_slice(&line).unwrap());
            }
            match receive(&mut self.stream) {
                Some((DATA, data)) => self.pending.extend_from_slice(&data),
                Some(_) => {}
                None => return None,
            }
        }
    }
}

fn message(record: &Value) -> Value {
    record["m"].clone()
}

#[test]
fn messages_and_answers_are_logged_in_order_and_replayed_from_an_offset() {
    let dir = std::env::temp_dir().join(format!("ce-pipe1-{:x}", std::process::id()));
    let socket = dir.join("ptyd.sock");
    let (daemon, _) = start_daemon(&dir);
    // `cat` returns every message, so each one has an answer to wait for.
    let id = create(&socket, "cat");
    let listed = request(&socket, json!({"op":"list"})).unwrap();
    assert_eq!(listed["terminals"][0]["acp"], true);
    assert_eq!(listed["terminals"][0]["shared"], true);

    let mut log = Log::attach(&socket, &id, 0);
    let sent = request(
        &socket,
        json!({"op":"pipe_send","id":id,"message":{"id":1,"method":"initialize"}}),
    )
    .unwrap();
    assert_eq!(sent["ok"], true, "{sent}");
    let out = log.next().unwrap();
    assert_eq!(
        (out["d"].as_str(), message(&out)),
        (Some("out"), json!({"id":1,"method":"initialize"}))
    );
    let echoed = log.next().unwrap();
    assert_eq!(
        (echoed["d"].as_str(), message(&echoed)),
        (Some("in"), json!({"id":1,"method":"initialize"}))
    );
    let mark = log.offset;

    request(
        &socket,
        json!({"op":"pipe_send","id":id,"message":{"id":2}}),
    )
    .unwrap();
    assert_eq!(message(&log.next().unwrap()), json!({"id":2}));
    assert_eq!(message(&log.next().unwrap()), json!({"id":2}));

    // A client that attaches again from where it was gets only what is new.
    let mut again = Log::attach(&socket, &id, mark);
    assert_eq!(again.next().unwrap()["d"], "out");
    assert_eq!(again.next().unwrap()["d"], "in");
    // From 0, the whole history, in order.
    let mut all = Log::attach(&socket, &id, 0);
    let kinds: Vec<_> = (0..4)
        .map(|_| all.next().unwrap()["d"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["out", "in", "out", "in"]);

    request(&socket, json!({"op":"kill","id":id})).unwrap();
    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_line_that_is_not_json_is_kept_as_text_and_a_session_that_ended_stays_until_closed() {
    let dir = std::env::temp_dir().join(format!("ce-pipe2-{:x}", std::process::id()));
    let socket = dir.join("ptyd.sock");
    let (daemon, _) = start_daemon(&dir);
    let id = create(
        &socket,
        "echo '{\"hello\":1}'; echo not json; echo oops >&2; exit 3",
    );
    let mut log = Log::attach(&socket, &id, 0);
    let first = log.next().unwrap();
    assert_eq!(
        (first["d"].as_str(), message(&first)),
        (Some("in"), json!({"hello":1}))
    );
    let junk = log.next().unwrap();
    assert_eq!(
        (junk["d"].as_str(), junk["text"].as_str()),
        (Some("junk"), Some("not json"))
    );
    let exit = log.next().unwrap();
    assert_eq!(exit["d"], "exit");
    assert_eq!(exit["code"], 3);
    assert!(exit["stderr"].as_str().unwrap().contains("oops"), "{exit}");
    // The stream ends after the exit. The session stays, with its log, until
    // it is closed: the conversation is still worth reading.
    assert!(log.next().is_none());
    let listed = request(&socket, json!({"op":"list"})).unwrap();
    let terminals = listed["terminals"].as_array().unwrap();
    assert_eq!(terminals.len(), 1, "{listed}");
    assert_eq!(terminals[0]["command"], "ended");
    let mut again = Log::attach(&socket, &id, 0);
    let kinds: Vec<_> = std::iter::from_fn(|| again.next())
        .map(|record| record["d"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["in", "junk", "exit"]);
    let sent = request(
        &socket,
        json!({"op":"pipe_send","id":id,"message":{"late":true}}),
    )
    .unwrap();
    assert_eq!(sent["ok"], false, "{sent}");
    assert!(dir.join(format!("ptyd.pipes/{id}.log")).exists());

    // Closing it removes what was kept.
    request(&socket, json!({"op":"kill","id":id})).unwrap();
    let listed = request(&socket, json!({"op":"list"})).unwrap();
    assert!(
        listed["terminals"].as_array().unwrap().is_empty(),
        "{listed}"
    );
    assert!(!dir.join(format!("ptyd.pipes/{id}.log")).exists());
    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_session_survives_the_daemon_replacing_itself_with_its_log() {
    let dir = std::env::temp_dir().join(format!("ce-pipe3-{:x}", std::process::id()));
    let socket = dir.join("ptyd.sock");
    let (daemon, before) = start_daemon(&dir);
    let id = create(&socket, "cat");
    request(&socket, json!({"op":"pipe_send","id":id,"message":{"n":1}})).unwrap();
    let mut log = Log::attach(&socket, &id, 0);
    log.next().unwrap();
    log.next().unwrap();
    let mark = log.offset;
    let pid = request(&socket, json!({"op":"list"})).unwrap()["terminals"][0]["pid"].clone();

    let answer = request(
        &socket,
        json!({"op":"upgrade","exe":env!("CARGO_BIN_EXE_codeenv"),"scrollback":5000}),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(hello) = request(&socket, json!({"op":"hello"}))
            && hello["instance"] != before["instance"]
        {
            break;
        }
        assert!(Instant::now() < deadline, "ptyd did not come back");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The attached stream was cut by the switch.
    assert!(log.next().is_none());

    // Same session, same process, same attributes; the old records are there
    // and the program still answers.
    let listed = request(&socket, json!({"op":"list"})).unwrap();
    assert_eq!(listed["terminals"][0]["id"], id);
    assert_eq!(listed["terminals"][0]["pid"], pid);
    assert_eq!(listed["terminals"][0]["acp"], true);
    assert_eq!(listed["terminals"][0]["owner"], "a@example.com");
    let mut again = Log::attach(&socket, &id, 0);
    assert_eq!(message(&again.next().unwrap()), json!({"n":1}));
    assert_eq!(message(&again.next().unwrap()), json!({"n":1}));
    let mut tail = Log::attach(&socket, &id, mark);
    request(&socket, json!({"op":"pipe_send","id":id,"message":{"n":2}})).unwrap();
    assert_eq!(tail.next().unwrap()["d"], "out");
    assert_eq!(message(&tail.next().unwrap()), json!({"n":2}));
    assert!(!dir.join("ptyd.state").exists());

    request(&socket, json!({"op":"kill","id":id})).unwrap();
    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A program that prints while the daemon switches loses no line.
#[test]
fn lines_printed_during_the_switch_are_not_lost() {
    let dir = std::env::temp_dir().join(format!("ce-pipe4-{:x}", std::process::id()));
    let socket = dir.join("ptyd.sock");
    let (daemon, before) = start_daemon(&dir);
    let id = create(
        &socket,
        "i=1; while [ $i -le 300 ]; do echo \"{\\\"n\\\":$i}\"; i=$((i+1)); sleep 0.01; done; exec sleep 60",
    );
    let mut early = Log::attach(&socket, &id, 0);
    while message(&early.next().unwrap())["n"].as_u64() < Some(40) {}
    let answer = request(
        &socket,
        json!({"op":"upgrade","exe":env!("CARGO_BIN_EXE_codeenv"),"scrollback":5000}),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    let deadline = Instant::now() + Duration::from_secs(60);
    // A connection made while the daemon is switching would be cut, so wait
    // for the new one.
    loop {
        match request(&socket, json!({"op":"hello"})) {
            Some(hello) if hello["instance"] != before["instance"] => break,
            _ => {
                assert!(Instant::now() < deadline, "ptyd did not come back");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    let mut seen = Vec::new();
    let mut log = Log::attach(&socket, &id, 0);
    while Instant::now() < deadline {
        let record = log.next().expect("the stream ended early");
        if let Some(n) = message(&record)["n"].as_u64() {
            seen.push(n);
            if n == 300 {
                break;
            }
        }
    }
    let expected: Vec<u64> = (1..=300).collect();
    assert_eq!(seen, expected);
    request(&socket, json!({"op":"kill","id":id})).unwrap();
    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn closing_a_session_still_kills_it_after_a_daemon_upgrade() {
    let dir = std::env::temp_dir().join(format!("ce-pipe-close-{:x}", std::process::id()));
    let socket = dir.join("ptyd.sock");
    let (daemon, before) = start_daemon(&dir);
    let id = create(
        &socket,
        "trap '' TERM; echo '{\"ready\":true}'; exec sleep 60",
    );
    let mut log = Log::attach(&socket, &id, 0);
    assert_eq!(message(&log.next().unwrap())["ready"], true);
    let pid = request(&socket, json!({"op":"list"})).unwrap()["terminals"][0]["pid"]
        .as_i64()
        .unwrap() as libc::pid_t;
    request(&socket, json!({"op":"kill","id":id})).unwrap();
    let answer = request(
        &socket,
        json!({"op":"upgrade","exe":env!("CARGO_BIN_EXE_codeenv"),"scrollback":5000}),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(hello) = request(&socket, json!({"op":"hello"}))
            && hello["instance"] != before["instance"]
        {
            break;
        }
        assert!(Instant::now() < deadline, "ptyd did not come back");
        std::thread::sleep(Duration::from_millis(50));
    }
    loop {
        let listed = request(&socket, json!({"op":"list"})).unwrap();
        assert!(
            listed["terminals"].as_array().unwrap().is_empty(),
            "closed session reappeared: {listed}"
        );
        // SAFETY: signal zero only checks whether this child still exists.
        if unsafe { libc::kill(pid, 0) } == -1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "closed process survived the upgrade"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A daemon that replaces itself starts while the previous image still holds
/// the lock for a moment: it waits for it. One that does not replace another
/// leaves a daemon that really runs alone.
#[test]
fn a_replacing_daemon_waits_for_the_lock_of_the_previous_one() {
    use std::os::fd::AsRawFd;
    let dir = std::env::temp_dir().join(format!("ce-pipe-lock-{:x}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("ptyd.sock");
    let lock = std::fs::File::create(dir.join("ptyd.lock")).unwrap();
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) },
        0,
        "taking the lock"
    );
    let mut alone = Command::new(env!("CARGO_BIN_EXE_codeenv"))
        .args(["ptyd", "--socket"])
        .arg(&socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let status = alone.wait().unwrap();
    assert!(
        status.success(),
        "a daemon finds another one serving and leaves"
    );
    let replacing = Daemon(
        Command::new(env!("CARGO_BIN_EXE_codeenv"))
            .args(["ptyd", "--socket"])
            .arg(&socket)
            .arg("--restore")
            .arg(dir.join("ptyd.state"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    std::thread::sleep(Duration::from_millis(300));
    drop(lock);
    let deadline = Instant::now() + Duration::from_secs(10);
    while request(&socket, json!({"op":"hello"})).is_none() {
        assert!(
            Instant::now() < deadline,
            "the replacing daemon did not take over"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(replacing);
    let _ = std::fs::remove_dir_all(&dir);
}
