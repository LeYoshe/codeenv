//! The conversations an agent already has, asked of a short-lived process of
//! its command (`session/list`). The agent keeps them on its own: this only
//! reads the list, so a person can take one up when starting a session.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// How long the whole question may take: some agents start slowly.
const TIMEOUT: Duration = Duration::from_secs(25);
/// Pages of the list that are read, and conversations that are kept.
const MAX_PAGES: usize = 5;
const MAX_KEPT: usize = 30;

/// One earlier conversation, as the agent names it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Past {
    pub id: String,
    pub title: String,
    /// RFC 3339, when the agent says it.
    pub updated_at: String,
}

/// The conversations of the agent that `command` starts, in `cwd`, the latest
/// first. An agent that keeps none, or that does not speak protocol 2, gives
/// an error: the person starts a new conversation then.
pub async fn list(
    shell: &str,
    command: &str,
    cwd: &Path,
    user: &str,
    version: &str,
) -> Result<Vec<Past>> {
    tokio::time::timeout(TIMEOUT, ask(shell, command, cwd, user, version))
        .await
        .context("the agent did not answer in time")?
}

/// Keep the process unreaped until its group has been stopped, including when
/// a timeout drops the request future. Killing only the shell leaves agents
/// and their helpers running.
struct ListingProcess(Child);

impl Drop for ListingProcess {
    fn drop(&mut self) {
        if let Some(pid) = self.0.id() {
            // SAFETY: this child started its own process group and has not been reaped.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
}

async fn ask(
    shell: &str,
    command: &str,
    cwd: &Path,
    user: &str,
    version: &str,
) -> Result<Vec<Past>> {
    // Match pipe sessions: the configured shell loads its startup files, but
    // service credentials are not inherited by a user-started command.
    let mut process = Command::new(shell);
    process.env_clear();
    for (key, value) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|key| crate::ptyd::ENV_ALLOW.contains(&key) || key.starts_with("LC_"))
        {
            process.env(key, value);
        }
    }
    process
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("CODEENV", "1")
        .env("CODEENV_USER", user);
    let mut child = ListingProcess(
        process
            .args(["-l", "-i", "-c"])
            // Disable job control after startup files, so pipelines and helpers
            // stay in the group that the listing cleans up.
            .arg(format!("set +m\n{command}"))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            // The process ends with the question, whatever the way out.
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .context("the agent did not start")?,
    );
    let mut input = child.0.stdin.take().context("no input")?;
    let mut output = BufReader::new(child.0.stdout.take().context("no output")?).lines();

    let initialized = call(
        &mut input,
        &mut output,
        1,
        "initialize",
        json!({
            "protocolVersion": 2,
            "info": {"name": "codeenv", "version": version},
            "capabilities": {"elicitation": {"form": {}}},
        }),
    )
    .await?;
    if initialized["protocolVersion"] != 2 {
        bail!("this agent does not speak ACP protocol 2");
    }
    // An agent that does not keep sessions has nothing to resume.
    if !initialized["capabilities"]["session"].is_object() {
        return Ok(Vec::new());
    }

    let wanted = cwd.to_string_lossy();
    let mut found = Vec::new();
    let mut cursor: Option<String> = None;
    for page in 0..MAX_PAGES {
        let mut params = json!({"cwd": wanted});
        if let Some(cursor) = &cursor {
            params["cursor"] = json!(cursor);
        }
        let result = call(
            &mut input,
            &mut output,
            2 + page as u64,
            "session/list",
            params,
        )
        .await?;
        found.extend(parse(&result, &wanted));
        match result["nextCursor"].as_str() {
            Some(next) if !next.is_empty() => cursor = Some(next.to_string()),
            _ => break,
        }
    }
    // Some agents list the sessions of other folders too.
    found.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    found.truncate(MAX_KEPT);
    Ok(found)
}

/// The sessions of one answer that are in `cwd`.
fn parse(result: &Value, cwd: &str) -> Vec<Past> {
    let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    result["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|session| same(session["cwd"].as_str().unwrap_or_default(), cwd))
        .filter_map(|session| {
            let id = session["sessionId"].as_str()?;
            super::state::valid_session_id(id).then(|| Past {
                id: id.to_string(),
                title: session["title"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                updated_at: session["updatedAt"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            })
        })
        .collect()
}

/// A request and its answer; what the agent sends meanwhile is not needed.
async fn call(
    input: &mut ChildStdin,
    output: &mut tokio::io::Lines<BufReader<ChildStdout>>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value> {
    let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    input.write_all(format!("{line}\n").as_bytes()).await?;
    input.flush().await?;
    while let Some(line) = output.next_line().await? {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message["id"] != id || message.get("method").is_some() {
            continue;
        }
        if let Some(error) = message.get("error") {
            bail!(
                "{}",
                error["message"].as_str().unwrap_or("the agent refused")
            );
        }
        return Ok(message["result"].clone());
    }
    bail!("the agent ended before it answered")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn listing_stops_the_commands_children() {
        for cancelled in [false, true] {
            let dir = std::env::temp_dir().join(format!("ce-past-child-{}", rand::random::<u64>()));
            std::fs::create_dir(&dir).unwrap();
            let command = format!(
                r#"(while :; do echo tick >> heartbeat; sleep 0.02; done) &
                echo $! > child.pid
                read request
                {}
                wait"#,
                if cancelled {
                    ":"
                } else {
                    r#"printf '%s\n' '{"id":1,"result":{"protocolVersion":1}}'"#
                }
            );
            let result = tokio::time::timeout(
                Duration::from_millis(300),
                list("/bin/sh", &command, &dir, "test@example.com", "1"),
            )
            .await;
            if cancelled {
                assert!(result.is_err());
            } else {
                assert!(result.unwrap().is_err());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            let length = || {
                std::fs::metadata(dir.join("heartbeat"))
                    .map(|m| m.len())
                    .unwrap_or(0)
            };
            let before = length();
            tokio::time::sleep(Duration::from_millis(150)).await;
            let after = length();
            if after != before {
                let pid: i32 = std::fs::read_to_string(dir.join("child.pid"))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                // SAFETY: this test's still-running child wrote this pid.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            let _ = std::fs::remove_dir_all(dir);
            assert_eq!(
                before, after,
                "the agent's child kept running after the listing ended"
            );
        }
    }

    #[tokio::test]
    async fn listing_uses_the_configured_shell_and_session_environment() {
        let dir = std::env::temp_dir().join(format!("ce-past-shell-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("shell.txt"), "#!/bin/sh\nprintf '%s\n' \"$1\" \"$2\" > shell-args\nexport LISTING_SHELL=1\nexec /bin/sh \"$@\"\n").unwrap();
        // A child process makes the script: while this process holds a file
        // open for writing, the processes other tests start inherit it until
        // they exec, and running the file fails with "Text file busy".
        let made = std::process::Command::new("/bin/sh")
            .args(["-c", "cp shell.txt shell && chmod 700 shell"])
            .current_dir(&dir)
            .status()
            .unwrap();
        assert!(made.success());
        let shell = dir.join("shell");
        let command = r#"test "$LISTING_SHELL:$CODEENV:$CODEENV_USER" = '1:1:reader@example.com' || exit 1
            read request
            printf '%s\n' '{"id":1,"result":{"protocolVersion":2,"capabilities":{}}}'"#;
        let result = list(
            shell.to_str().unwrap(),
            command,
            &dir,
            "reader@example.com",
            "1",
        )
        .await;
        let args = std::fs::read_to_string(dir.join("shell-args"));
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(result.unwrap(), Vec::new());
        assert_eq!(args.unwrap(), "-l\n-i\n");
    }

    #[test]
    fn only_the_conversations_of_the_folder_are_kept() {
        let result = json!({"sessions": [
            {"sessionId": "a", "cwd": "/work", "title": " First ", "updatedAt": "2026-01-02T00:00:00Z"},
            {"sessionId": "b", "cwd": "/elsewhere", "title": "Other"},
            {"sessionId": "c", "cwd": "/work/", "title": "Slash", "updatedAt": "2026-01-03T00:00:00Z"},
            {"sessionId": "bad id", "cwd": "/work"},
        ]});
        let kept = parse(&result, "/work");
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].title, "First");
        assert_eq!(kept[1].id, "c");
    }
}
