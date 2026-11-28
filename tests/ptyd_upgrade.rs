//! Runs the real daemon binary. The switch to a new process is an `exec`,
//! which cannot be tested inside this process; the same file checks the
//! operations the chat view relies on (typing into a terminal, reading its
//! screen, the `{id}` placeholder in environment values).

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

/// Reads terminal output from an attached stream until `needle` shows up.
/// The deadline only stops a hung test. A script that starts a process per
/// line, like the counting loop below, takes several seconds on a slow runner.
fn read_until(stream: &mut UnixStream, needle: &str) -> String {
    let mut seen = String::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        match receive(stream) {
            Some((DATA, data)) => {
                seen.push_str(&String::from_utf8_lossy(&data));
                if seen.contains(needle) {
                    return seen;
                }
            }
            Some(_) => {}
            None => break,
        }
    }
    panic!("{needle:?} not found in {seen:?}");
}

/// Removes `ESC [ … letter` sequences, which the screen snapshot uses for
/// colours and cursor moves.
fn strip_escapes(text: &str) -> String {
    let mut plain = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

fn attach(socket: &Path, id: &str) -> UnixStream {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let request = json!({"op":"attach","id":id,"cols":80,"rows":24});
    send(&mut stream, JSON, request.to_string().as_bytes());
    let (kind, payload) = receive(&mut stream).unwrap();
    assert_eq!(kind, JSON);
    assert_eq!(
        serde_json::from_slice::<Value>(&payload).unwrap()["ok"],
        true
    );
    stream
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

/// Upgrades the daemon and waits until another instance answers.
fn upgrade(socket: &Path, before: &Value) -> Value {
    let answer = request(
        socket,
        json!({"op":"upgrade","exe":env!("CARGO_BIN_EXE_codeenv"),"scrollback":5000}),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(hello) = request(socket, json!({"op":"hello"}))
            && hello["instance"] != before["instance"]
        {
            return hello;
        }
        assert!(Instant::now() < deadline, "ptyd did not come back");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn terminals_survive_the_daemon_replacing_itself() {
    let dir = std::env::temp_dir().join(format!("ce-up-{:x}", std::process::id()));
    let socket = dir.join("ptyd.sock");
    let (daemon, before) = start_daemon(&dir);
    let created = request(
        &socket,
        json!({"op":"create","owner":"a@example.com","title":"Deck","cwd":"/","shell":"/bin/sh",
               "env":[["TERM","xterm"]],"command":"echo printed-$((1+1)); exec /bin/sh","shared":true,"agent":true,
               "cols":80,"rows":24}),
    )
    .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let listed = |socket: &Path| -> Value {
        request(socket, json!({"op":"list"})).unwrap()["terminals"][0].clone()
    };
    let shell_pid = listed(&socket)["pid"].clone();
    // Output is on screen before the switch.
    read_until(&mut attach(&socket, &id), "printed-2");

    let after = upgrade(&socket, &before);
    assert_ne!(after["instance"], before["instance"]);

    // Same terminal, same shell process, same attributes.
    let terminal = listed(&socket);
    assert_eq!(terminal["id"], id);
    assert_eq!(terminal["pid"], shell_pid);
    assert_eq!(terminal["title"], "Deck");
    assert_eq!(terminal["owner"], "a@example.com");
    assert_eq!(terminal["shared"], true);
    assert_eq!(terminal["agent"], true);
    // The screen was carried over, and the shell still answers.
    let mut stream = attach(&socket, &id);
    read_until(&mut stream, "printed-2");
    send(&mut stream, DATA, b"echo after-$((20+22))\r");
    read_until(&mut stream, "after-42");
    // The state file is gone once it has been used.
    assert!(!dir.join("ptyd.state").exists());

    request(&socket, json!({"op":"kill","id":id})).unwrap();
    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A program printing while the daemon switches loses nothing: what it wrote
/// in between waits in the kernel's PTY buffer.
#[test]
fn output_written_during_the_switch_is_not_lost() {
    let dir = std::env::temp_dir().join(format!("ce-up2-{:x}", std::process::id()));
    let socket = dir.join("ptyd.sock");
    let (daemon, before) = start_daemon(&dir);
    let command = "i=1; while [ $i -le 300 ]; do echo L$i; i=$((i+1)); sleep 0.01; done; echo finished-$((2+3)); exec sleep 60";
    let created = request(
        &socket,
        json!({"op":"create","owner":"a@example.com","title":"Count","cwd":"/","shell":"/bin/sh",
               "env":[["TERM","xterm"]],"command":command,"cols":80,"rows":24}),
    )
    .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    // Let it count for a while, then switch in the middle of the run.
    read_until(&mut attach(&socket, &id), "L40");
    upgrade(&socket, &before);
    let seen = strip_escapes(&read_until(&mut attach(&socket, &id), "finished-5"));
    let missing: Vec<u32> = (1..=300)
        .filter(|number| {
            let tag = format!("L{number}");
            // The first line may follow the shell's prompt.
            !seen
                .lines()
                .any(|line| line.trim() == tag || line.trim().ends_with(&format!(" {tag}")))
        })
        .collect();
    assert!(
        missing.is_empty(),
        "missing: {missing:?}; screen starts with {:?}",
        &seen[..seen.len().min(300)]
    );
    request(&socket, json!({"op":"kill","id":id})).unwrap();
    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

/// When the new binary cannot start, the old daemon resumes: nothing is lost
/// and a later upgrade still works.
#[test]
fn a_failed_upgrade_leaves_the_daemon_serving() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("ce-up3-{:x}", std::process::id()));
    let socket = dir.join("ptyd.sock");
    let (daemon, before) = start_daemon(&dir);
    let created = request(
        &socket,
        json!({"op":"create","owner":"a@example.com","title":"Keep","cwd":"/","shell":"/bin/sh",
               "env":[["TERM","xterm"]],"cols":80,"rows":24}),
    )
    .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let mut stream = attach(&socket, &id);
    send(&mut stream, DATA, b"echo one-$((1+0))\r");
    read_until(&mut stream, "one-1");

    // Executable bit set, but not a program: exec fails after the terminals
    // were frozen.
    let broken = dir.join("broken");
    std::fs::write(&broken, [0u8, 1, 2, 3, 4, 5, 6, 7]).unwrap();
    std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o755)).unwrap();
    let answer = request(
        &socket,
        json!({"op":"upgrade","exe":broken,"scrollback":5000}),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    std::thread::sleep(Duration::from_millis(500));

    // Same process, still reading its terminals, accepting new ones.
    let mut daemon = daemon;
    let status = daemon.0.try_wait().unwrap();
    assert!(
        status.is_none(),
        "the daemon exited after a failed upgrade: {status:?}"
    );
    let hello = request(&socket, json!({"op":"hello"})).unwrap();
    assert_eq!(hello["instance"], before["instance"]);
    let mut stream = attach(&socket, &id);
    send(&mut stream, DATA, b"echo two-$((1+1))\r");
    read_until(&mut stream, "two-2");
    let created = request(
        &socket,
        json!({"op":"create","owner":"a@example.com","title":"New","cwd":"/","shell":"/bin/sh",
               "env":[["TERM","xterm"]],"cols":80,"rows":24}),
    )
    .unwrap();
    assert_eq!(created["ok"], true, "{created}");
    assert!(!dir.join("ptyd.state").exists());

    // And the real upgrade still works afterwards.
    let after = upgrade(&socket, &before);
    assert_ne!(after["instance"], before["instance"]);
    let mut stream = attach(&socket, &id);
    send(&mut stream, DATA, b"echo three-$((1+2))\r");
    read_until(&mut stream, "three-3");
    let listed = request(&socket, json!({"op":"list"})).unwrap();
    assert_eq!(listed["terminals"].as_array().unwrap().len(), 2);

    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn input_and_screen_work_without_attaching_and_env_knows_its_terminal() {
    let dir = std::env::temp_dir().join(format!("ce-up4-{:x}", std::process::id()));
    let socket = dir.join("ptyd.sock");
    let (daemon, _) = start_daemon(&dir);
    let created = request(
        &socket,
        json!({"op":"create","owner":"a@example.com","title":"Env","cwd":"/","shell":"/bin/sh",
               "env":[["TERM","xterm"],["GATEWAY","http://127.0.0.1:1/{id}/anthropic"]],
               "command":"echo gateway=$GATEWAY; exec /bin/sh","cols":80,"rows":24}),
    )
    .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let screen_text = |socket: &Path| -> String {
        let answer = request(socket, json!({"op":"screen","id":id})).unwrap();
        answer["screen"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row.as_str().unwrap().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let wait_for = |needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let screen = screen_text(&socket);
            if screen.contains(needle) {
                return screen;
            }
            assert!(
                Instant::now() < deadline,
                "{needle:?} not on screen: {screen}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    // `{id}` became the terminal's own id.
    wait_for(&format!("gateway=http://127.0.0.1:1/{id}/anthropic"));
    // Typing without attaching reaches the shell and does not resize it.
    let answer = request(
        &socket,
        json!({"op":"input","id":id,"data":"echo typed-$((3+4))\r"}),
    )
    .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    let screen = wait_for("typed-7");
    assert_eq!(
        request(&socket, json!({"op":"list"})).unwrap()["terminals"][0]["clients"],
        0
    );
    assert!(screen.lines().count() <= 24);
    // Unknown terminals are refused.
    assert_eq!(
        request(&socket, json!({"op":"input","id":"nope","data":"x"})).unwrap()["ok"],
        false
    );
    assert_eq!(
        request(&socket, json!({"op":"screen","id":"nope"})).unwrap()["ok"],
        false
    );
    request(&socket, json!({"op":"kill","id":id})).unwrap();
    drop(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}
