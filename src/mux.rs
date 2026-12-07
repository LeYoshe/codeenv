//! One WebSocket per page, carrying every live exchange of the page as
//! numbered channels: terminals, conversations, the file watcher, and the
//! lists of sessions and ports. The reference is in `docs/api.md`.
//!
//! Text frames hold JSON. The client opens and closes channels
//! (`{"op":"open","ch":1,"kind":"terminal",…}`, `{"op":"close","ch":1}`) and
//! sends a message to one as `{"ch":1,"m":…}`; the server answers with
//! `opened`, `closed` and the same message form. A binary frame is a channel
//! number (two bytes, big endian) followed by the bytes for that channel.
//!
//! Each channel runs the code that used to serve a WebSocket of its own,
//! through a [`Channel`] that has the same few methods. The server checks the
//! access of the person for each channel, when it opens and again when access
//! changes.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use serde_json::value::RawValue;
use tokio::sync::{broadcast::error::RecvError, mpsc};
use tokio::task::JoinHandle;

use crate::App;

/// Channels one connection may have open.
pub const MAX_CHANNELS: usize = 64;

/// Frames waiting for the browser, for all the channels together. A channel
/// that fills it waits, which slows the connection instead of growing memory.
const OUTBOX: usize = 64;

/// Messages waiting for one channel.
const INBOX: usize = 256;

/// The sessions are read from the daemon this often: a program's activity, its
/// foreground command and its title change without any notice.
const SESSIONS_EVERY: Duration = Duration::from_secs(2);

const PORTS_EVERY: Duration = Duration::from_secs(5);

/// The page went away, or the channel was closed.
#[derive(Debug)]
pub struct Closed;

impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the channel is closed")
    }
}

impl std::error::Error for Closed {}

/// What a channel sends to the browser.
#[derive(Clone)]
pub struct ChannelSink {
    number: u16,
    outbox: mpsc::Sender<Message>,
}

impl ChannelSink {
    /// A text message must be JSON: it goes into the frame as it is.
    pub async fn send(&self, message: Message) -> Result<(), Closed> {
        let frame = match message {
            Message::Text(text) => {
                debug_assert!(serde_json::from_str::<&RawValue>(&text).is_ok());
                Message::Text(format!(r#"{{"ch":{},"m":{}}}"#, self.number, text).into())
            }
            Message::Binary(bytes) => {
                let mut frame = Vec::with_capacity(2 + bytes.len());
                frame.extend_from_slice(&self.number.to_be_bytes());
                frame.extend_from_slice(&bytes);
                Message::Binary(frame.into())
            }
            _ => return Ok(()),
        };
        self.outbox.send(frame).await.map_err(|_| Closed)
    }
}

/// What the browser sent to a channel.
pub struct ChannelStream<'a> {
    inbox: &'a mut mpsc::Receiver<Message>,
}

impl ChannelStream<'_> {
    pub async fn next(&mut self) -> Option<Result<Message, Closed>> {
        self.inbox.recv().await.map(Ok)
    }
}

/// One channel, as the code that serves it sees it: the same calls as a
/// WebSocket of its own. It ends when the browser closes the channel or the
/// connection, which is `None` from `recv`.
pub struct Channel {
    sink: ChannelSink,
    inbox: mpsc::Receiver<Message>,
}

impl Channel {
    pub async fn send(&mut self, message: Message) -> Result<(), Closed> {
        self.sink.send(message).await
    }

    pub async fn recv(&mut self) -> Option<Result<Message, Closed>> {
        self.inbox.recv().await.map(Ok)
    }

    /// The two directions apart, to use them at the same time.
    pub fn split(&mut self) -> (ChannelSink, ChannelStream<'_>) {
        (
            self.sink.clone(),
            ChannelStream {
                inbox: &mut self.inbox,
            },
        )
    }
}

/// What a frame of the browser can be, whatever its kind.
#[derive(Deserialize)]
struct Incoming<'a> {
    #[serde(default)]
    op: Option<String>,
    ch: u16,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
    #[serde(default, borrow)]
    m: Option<&'a RawValue>,
}

struct Entry {
    serial: u64,
    kind: String,
    inbox: mpsc::Sender<Message>,
    task: JoinHandle<()>,
}

struct Connection {
    app: Arc<App>,
    user: String,
    outbox: mpsc::Sender<Message>,
    channels: HashMap<u16, Entry>,
    serial: u64,
    /// A channel that ended by itself: its number and serial.
    ended: mpsc::UnboundedSender<(u16, u64, &'static str)>,
}

/// Why a channel could not open.
struct Refused(&'static str, String);

fn refuse(reason: &'static str, message: &str) -> Refused {
    Refused(reason, message.into())
}

pub async fn serve(app: Arc<App>, user: String, socket: WebSocket) {
    let (mut browser_writer, mut browser_reader) = socket.split();
    let (outbox, mut queue) = mpsc::channel::<Message>(OUTBOX);
    let (ended, mut ended_rx) = mpsc::unbounded_channel();
    let mut connection = Connection {
        app,
        user,
        outbox,
        channels: HashMap::new(),
        serial: 0,
        ended,
    };
    let writer = async {
        while let Some(frame) = queue.recv().await {
            if browser_writer.send(frame).await.is_err() {
                return;
            }
        }
    };
    let reader = async {
        loop {
            tokio::select! {
                // A channel that ended is forgotten before anything else is
                // read, so its number can be reused at once.
                biased;
                Some((number, serial, reason)) = ended_rx.recv() => {
                    if connection.channels.get(&number).is_some_and(|entry| entry.serial == serial) {
                        connection.channels.remove(&number);
                        connection.closed(number, reason, "").await;
                    }
                },
                frame = browser_reader.next() => match frame {
                    Some(Ok(Message::Text(text))) => connection.text(&text).await,
                    Some(Ok(Message::Binary(bytes))) => connection.binary(&bytes).await,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                    Some(Ok(_)) => {}
                },
            }
        }
    };
    tokio::select! {
        () = writer => {}
        () = reader => {}
    }
    // The terminals and the agents keep running: only the views end.
    for entry in connection.channels.values() {
        entry.task.abort();
    }
}

impl Connection {
    async fn tell(&self, value: serde_json::Value) {
        let _ = self
            .outbox
            .send(Message::Text(value.to_string().into()))
            .await;
    }

    async fn closed(&self, number: u16, reason: &str, message: &str) {
        self.tell(json!({"op": "closed", "ch": number, "reason": reason, "message": message}))
            .await;
    }

    async fn text(&mut self, text: &str) {
        let Ok(frame) = serde_json::from_str::<Incoming>(text) else {
            tracing::warn!("ws: bad frame");
            return;
        };
        match (frame.op.as_deref(), frame.m) {
            (Some("open"), _) => self.open(&frame).await,
            (Some("close"), _) => {
                if let Some(entry) = self.channels.remove(&frame.ch) {
                    entry.task.abort();
                }
            }
            (None, Some(message)) => {
                self.forward(frame.ch, Message::Text(message.get().into()))
                    .await;
            }
            _ => tracing::warn!("ws: unknown frame for channel {}", frame.ch),
        }
    }

    async fn binary(&mut self, bytes: &[u8]) {
        let Some((number, payload)) = bytes.split_first_chunk::<2>() else {
            tracing::warn!("ws: short binary frame");
            return;
        };
        let number = u16::from_be_bytes(*number);
        self.forward(number, Message::Binary(payload.to_vec().into()))
            .await;
    }

    async fn forward(&mut self, number: u16, message: Message) {
        if self
            .channels
            .get(&number)
            .is_some_and(|entry| entry.inbox.try_send(message).is_err())
        {
            // A stalled consumer must not prevent other channels or a close
            // request from being read from the shared socket.
            if let Some(entry) = self.channels.remove(&number) {
                entry.task.abort();
            }
            self.closed(number, "error", "the channel stopped reading")
                .await;
        }
    }

    async fn open(&mut self, frame: &Incoming<'_>) {
        let number = frame.ch;
        if let Some(entry) = self.channels.remove(&number) {
            let open = !entry.task.is_finished();
            entry.task.abort();
            if open {
                // Both sides must agree on what is open: it ends, and so does the new one.
                self.closed(number, "error", "the channel is already open")
                    .await;
                return;
            }
        }
        if self.channels.len() >= MAX_CHANNELS {
            self.closed(number, "error", "too many channels").await;
            return;
        }
        let kind = frame.kind.clone().unwrap_or_default();
        let id = frame.id.clone().unwrap_or_default();
        let serving = match self.prepare(&kind, &id).await {
            Ok(serving) => serving,
            Err(Refused(reason, message)) => {
                self.closed(number, reason, &message).await;
                return;
            }
        };
        let (inbox_tx, inbox) = mpsc::channel(INBOX);
        let channel = Channel {
            sink: ChannelSink {
                number,
                outbox: self.outbox.clone(),
            },
            inbox,
        };
        self.tell(json!({"op": "opened", "ch": number})).await;
        self.serial += 1;
        let serial = self.serial;
        let app = self.app.clone();
        let user = self.user.clone();
        let ended = self.ended.clone();
        let (cols, rows) = (frame.cols.unwrap_or(120), frame.rows.unwrap_or(32));
        let task = tokio::spawn(async move {
            serving
                .run(app.clone(), user.clone(), channel, cols, rows)
                .await;
            // Say why the view ended: its terminal is gone or no longer shown
            // to this person, or it simply ended.
            let reason =
                if id.is_empty() || matches!(app.pty.get_visible(&user, &id).await, Ok(Some(_))) {
                    "ended"
                } else {
                    "not_found"
                };
            // The connection queues the close and frees the number together,
            // before it can read another open for that number.
            let _ = ended.send((number, serial, reason));
        });
        self.channels.insert(
            number,
            Entry {
                serial,
                kind,
                inbox: inbox_tx,
                task,
            },
        );
    }

    /// Checks that the channel may open, and what it will serve.
    async fn prepare(&self, kind: &str, id: &str) -> Result<Serving, Refused> {
        match kind {
            "terminal" | "chat" => {
                let found = self.app.pty.get_visible(&self.user, id).await;
                let terminal = match found {
                    Ok(Some(terminal)) => terminal,
                    Ok(None) => return Err(refuse("not_found", "no such session")),
                    Err(e) => return Err(Refused("error", format!("{e:#}"))),
                };
                if kind == "terminal" {
                    return Ok(Serving::Terminal { id: id.into() });
                }
                if terminal.acp {
                    return Ok(Serving::Acp {
                        id: id.into(),
                        cwd: terminal.cwd.clone(),
                        wanted: crate::acp::Wanted::from(&terminal),
                    });
                }
                if self.app.chat.is_none() || !terminal.agent {
                    return Err(refuse(
                        "forbidden",
                        "the conversation view is not enabled for this session",
                    ));
                }
                Ok(Serving::Chat { id: id.into() })
            }
            "fs" => {
                if self.channels.values().any(|entry| entry.kind == "fs") {
                    return Err(refuse("error", "the files are already watched"));
                }
                Ok(Serving::Files)
            }
            "sessions" => Ok(Serving::Sessions),
            "ports" => Ok(Serving::Ports),
            _ => Err(refuse("error", "unknown kind of channel")),
        }
    }
}

/// What a channel serves, once it is known that it may.
enum Serving {
    Terminal {
        id: String,
    },
    Acp {
        id: String,
        cwd: String,
        wanted: crate::acp::Wanted,
    },
    Chat {
        id: String,
    },
    Files,
    Sessions,
    Ports,
}

impl Serving {
    async fn run(self, app: Arc<App>, user: String, channel: Channel, cols: u16, rows: u16) {
        match self {
            Serving::Terminal { id } => {
                crate::terminal::serve(app, user, id, channel, cols, rows).await
            }
            Serving::Acp { id, cwd, wanted } => {
                crate::acp::view::serve(app, user, id, cwd, wanted, channel).await
            }
            Serving::Chat { id } => crate::chat::view::serve(app, user, id, channel).await,
            Serving::Files => crate::watch::serve(app, channel).await,
            Serving::Sessions => sessions(app, user, channel).await,
            Serving::Ports => ports(app, user, channel).await,
        }
    }
}

/// Tells the page the list of its sessions when it changes.
async fn sessions(app: Arc<App>, user: String, mut channel: Channel) {
    // Subscribe before the first read, so a change in between is not missed.
    let mut access = app.pty.access_changes();
    let mut every = tokio::time::interval(SESSIONS_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last = String::new();
    loop {
        match app.pty.list_visible(&user).await {
            Ok(list) => {
                let text = json!({"terminals": list}).to_string();
                if text != last {
                    if channel
                        .send(Message::Text(text.clone().into()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    last = text;
                }
            }
            Err(e) => tracing::warn!("sessions: {e:#}"),
        }
        tokio::select! {
            _ = every.tick() => {}
            change = access.recv() => {
                if matches!(change, Err(RecvError::Closed)) { return; }
            }
            message = channel.recv() => {
                if matches!(message, None | Some(Ok(Message::Close(_)))) { return; }
            }
        }
    }
}

/// Tells the page the list of listening ports when it changes.
async fn ports(app: Arc<App>, user: String, mut channel: Channel) {
    let mut every = tokio::time::interval(PORTS_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last = String::new();
    loop {
        match crate::api::ports_for(&app, &user).await {
            Ok(list) => {
                let text = json!({"ports": list}).to_string();
                if text != last {
                    if channel
                        .send(Message::Text(text.clone().into()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    last = text;
                }
            }
            Err(e) => tracing::warn!("ports: {e:#}"),
        }
        tokio::select! {
            _ = every.tick() => {}
            message = channel.recv() => {
                if matches!(message, None | Some(Ok(Message::Close(_)))) { return; }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(number: u16, queue: usize) -> (Channel, mpsc::Receiver<Message>) {
        let (outbox, frames) = mpsc::channel(queue);
        let (_, inbox) = mpsc::channel(1);
        (
            Channel {
                sink: ChannelSink { number, outbox },
                inbox,
            },
            frames,
        )
    }

    #[tokio::test]
    async fn a_message_names_its_channel_and_bytes_are_prefixed_by_it() {
        let (mut channel, mut frames) = channel(0x0102, 4);
        channel
            .send(Message::Text(r#"{"type":"exit"}"#.into()))
            .await
            .unwrap();
        channel
            .send(Message::Binary(vec![9, 8].into()))
            .await
            .unwrap();
        assert_eq!(
            frames.recv().await,
            Some(Message::Text(r#"{"ch":258,"m":{"type":"exit"}}"#.into()))
        );
        assert_eq!(
            frames.recv().await,
            Some(Message::Binary(vec![1, 2, 9, 8].into()))
        );
    }

    #[tokio::test]
    async fn a_channel_that_fills_the_queue_waits_instead_of_growing_it() {
        let (mut channel, mut frames) = channel(1, 2);
        for _ in 0..2 {
            channel.send(Message::Binary(vec![0].into())).await.unwrap();
        }
        // The browser does not read: the third frame does not go in.
        let third = channel.send(Message::Binary(vec![0].into()));
        assert!(
            tokio::time::timeout(Duration::from_millis(200), third)
                .await
                .is_err()
        );
        // It goes in when the browser reads.
        frames.recv().await;
        channel.send(Message::Binary(vec![0].into())).await.unwrap();
        // A browser that went away ends the sender.
        drop(frames);
        assert!(channel.send(Message::Binary(vec![0].into())).await.is_err());
    }
    #[tokio::test]
    async fn a_stalled_incoming_channel_does_not_block_another_channel() {
        let workspace = crate::integration_tests::Workspace::new();
        let (outbox, mut frames) = mpsc::channel(8);
        let (ended, _) = mpsc::unbounded_channel();
        let mut connection = Connection {
            app: crate::integration_tests::app(&workspace).await,
            user: "alice@example.com".into(),
            outbox,
            ended,
            channels: HashMap::new(),
            serial: 0,
        };
        let (blocked, _unread) = mpsc::channel(1);
        blocked.try_send(Message::Binary(vec![1].into())).unwrap();
        let task = tokio::spawn(std::future::pending());
        let aborted = task.abort_handle();
        connection.channels.insert(
            1,
            Entry {
                serial: 1,
                kind: "terminal".into(),
                inbox: blocked,
                task,
            },
        );
        let (healthy, mut received) = mpsc::channel(1);
        connection.channels.insert(
            2,
            Entry {
                serial: 2,
                kind: "terminal".into(),
                inbox: healthy,
                task: tokio::spawn(std::future::pending()),
            },
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            connection.binary(&[0, 1, 2]).await;
            connection
                .text(r#"{"ch":2,"m":{"type":"resize","cols":80,"rows":24}}"#)
                .await;
        })
        .await
        .expect("the blocked channel must not stall the socket reader");
        assert!(!connection.channels.contains_key(&1));
        let closed = frames.recv().await.unwrap();
        assert!(matches!(closed, Message::Text(text) if text.contains("stopped reading")));
        assert!(matches!(received.recv().await, Some(Message::Text(_))));
        tokio::task::yield_now().await;
        assert!(aborted.is_finished());
        for entry in connection.channels.values() {
            entry.task.abort();
        }
    }
}
