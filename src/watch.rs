//! Tells a browser when a folder shown in its explorer changes.
//!
//! Protocol over one WebSocket, as text frames carrying JSON:
//!   client → server  {"dirs":["/a","/a/b"]}   the folders on screen (replaces the last list)
//!   server → client  {"changed":"/a"}         something in that folder changed
//!
//! Only the listed folders are watched, not their subfolders, so the cost
//! follows what the user can see.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde::Deserialize;
use tokio::sync::mpsc;

use crate::{App, files};

/// Folders one browser may watch at once.
const MAX_DIRS: usize = 256;

/// Changes arriving closer together than this are sent as one message.
const QUIET: Duration = Duration::from_millis(150);

#[derive(Deserialize)]
struct Subscribe {
    dirs: Vec<String>,
}

pub async fn serve(app: Arc<App>, mut ws: WebSocket) {
    let (events_tx, mut events) = mpsc::unbounded_channel::<PathBuf>();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        if event.kind.is_access() {
            return;
        }
        for path in event.paths {
            // A changed entry changes its parent's listing. The folder itself
            // being removed or renamed is reported through its parent, which
            // is watched when it is on screen.
            let _ = events_tx.send(path);
        }
    });
    let mut watcher: RecommendedWatcher = match watcher {
        Ok(watcher) => watcher,
        Err(e) => {
            tracing::warn!("file watcher: {e}");
            return;
        }
    };
    // Resolved folder → the path string the browser asked for.
    let mut watched: HashMap<PathBuf, String> = HashMap::new();
    let mut pending: HashSet<String> = HashSet::new();

    let mut flush = tokio::time::interval(QUIET);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            message = ws.recv() => match message {
                Some(Ok(Message::Text(text))) => {
                    let Ok(subscribe) = serde_json::from_str::<Subscribe>(&text) else { continue };
                    subscribe_to(&app, &mut watcher, &mut watched, subscribe.dirs);
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            },
            Some(path) = events.recv() => {
                // Folders in `watched` are keyed by resolved path, so compare
                // against the event's parent as notify reports it.
                if let Some(requested) = path.parent().and_then(|parent| watched.get(parent)) {
                    pending.insert(requested.clone());
                }
            }
            _ = flush.tick() => {
                for dir in pending.drain() {
                    let message = serde_json::json!({ "changed": dir }).to_string();
                    if ws.send(Message::Text(message.into())).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

fn subscribe_to(
    app: &App,
    watcher: &mut RecommendedWatcher,
    watched: &mut HashMap<PathBuf, String>,
    dirs: Vec<String>,
) {
    let mut wanted: HashMap<PathBuf, String> = HashMap::new();
    for dir in dirs.into_iter().take(MAX_DIRS) {
        // Same confinement as the explorer: a folder outside the root, or a
        // symlink leading out of it, is not watched.
        if let Ok(resolved) = files::resolve(&app.root, &dir)
            && resolved.is_dir()
        {
            wanted.insert(resolved, dir);
        }
    }
    watched.retain(|resolved, _| {
        let keep = wanted.contains_key(resolved);
        if !keep {
            let _ = watcher.unwatch(resolved);
        }
        keep
    });
    for (resolved, requested) in wanted {
        let already = watched.contains_key(&resolved);
        if already
            || watcher
                .watch(&resolved, RecursiveMode::NonRecursive)
                .is_ok()
        {
            watched.insert(resolved, requested);
        }
    }
}
