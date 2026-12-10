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
pub async fn list(command: &str, cwd: &Path, version: &str) -> Result<Vec<Past>> {
    tokio::time::timeout(TIMEOUT, ask(command, cwd, version))
        .await
        .context("the agent did not answer in time")?
}

async fn ask(command: &str, cwd: &Path, version: &str) -> Result<Vec<Past>> {
    let mut child: Child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // The process ends with the question, whatever the way out.
        .kill_on_drop(true)
        .spawn()
        .context("the agent did not start")?;
    let mut input = child.stdin.take().context("no input")?;
    let mut output = BufReader::new(child.stdout.take().context("no output")?).lines();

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
