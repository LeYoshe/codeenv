#![allow(dead_code)]
//! A client of the WebSocket of a page (`/api/ws`), for tests: it opens
//! channels and reads what the server sends, frame by frame. The tests of the
//! server and the tests of the whole program share it.

use std::collections::VecDeque;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

pub type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// What the server sent.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// `{"op":"opened","ch":N}`.
    Opened(u16),
    /// `{"op":"closed","ch":N,"reason":…}`.
    Closed(u16, String),
    /// `{"ch":N,"m":…}`.
    Message(u16, Value),
    /// A binary frame: the channel and its bytes.
    Binary(u16, Vec<u8>),
}

impl Frame {
    pub fn channel(&self) -> u16 {
        match self {
            Frame::Opened(ch)
            | Frame::Closed(ch, _)
            | Frame::Message(ch, _)
            | Frame::Binary(ch, _) => *ch,
        }
    }
}

pub struct Mux {
    pub socket: Socket,
    /// Frames read while waiting for another channel.
    stash: VecDeque<Frame>,
}

impl Mux {
    pub fn new(socket: Socket) -> Self {
        Self {
            socket,
            stash: VecDeque::new(),
        }
    }

    pub async fn send_json(&mut self, value: Value) {
        self.socket
            .send(Message::Text(value.to_string().into()))
            .await
            .unwrap();
    }

    pub async fn open(&mut self, ch: u16, kind: &str, params: Value) {
        let mut frame = json!({"op": "open", "ch": ch, "kind": kind});
        for (key, value) in params.as_object().cloned().unwrap_or_default() {
            frame[key] = value;
        }
        self.send_json(frame).await;
    }

    pub async fn close(&mut self, ch: u16) {
        self.send_json(json!({"op": "close", "ch": ch})).await;
    }

    pub async fn send(&mut self, ch: u16, message: Value) {
        self.send_json(json!({"ch": ch, "m": message})).await;
    }

    pub async fn send_binary(&mut self, ch: u16, bytes: &[u8]) {
        let mut frame = ch.to_be_bytes().to_vec();
        frame.extend_from_slice(bytes);
        self.socket
            .send(Message::Binary(frame.into()))
            .await
            .unwrap();
    }

    fn parse(message: Message) -> Option<Frame> {
        match message {
            Message::Text(text) => {
                let value: Value = serde_json::from_str(&text).unwrap();
                let ch = value["ch"].as_u64().unwrap() as u16;
                Some(match value["op"].as_str() {
                    Some("opened") => Frame::Opened(ch),
                    Some("closed") => {
                        Frame::Closed(ch, value["reason"].as_str().unwrap().to_string())
                    }
                    _ => Frame::Message(ch, value["m"].clone()),
                })
            }
            Message::Binary(bytes) => {
                let ch = u16::from_be_bytes([bytes[0], bytes[1]]);
                Some(Frame::Binary(ch, bytes[2..].to_vec()))
            }
            _ => None,
        }
    }

    /// The next frame of any channel, or `None` when the socket ended.
    pub async fn next(&mut self, wait: Duration) -> Option<Frame> {
        if let Some(frame) = self.stash.pop_front() {
            return Some(frame);
        }
        loop {
            let message = tokio::time::timeout(wait, self.socket.next())
                .await
                .expect("a frame")?;
            match message {
                Ok(message @ (Message::Text(_) | Message::Binary(_))) => {
                    return Self::parse(message);
                }
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    /// The next frame of one channel. The frames of the others wait.
    pub async fn next_for(&mut self, ch: u16, wait: Duration) -> Option<Frame> {
        if let Some(position) = self.stash.iter().position(|frame| frame.channel() == ch) {
            return self.stash.remove(position);
        }
        loop {
            let frame = self.next_new(wait).await?;
            if frame.channel() == ch {
                return Some(frame);
            }
            self.stash.push_back(frame);
        }
    }

    /// A frame read from the socket, not from the stash.
    async fn next_new(&mut self, wait: Duration) -> Option<Frame> {
        let kept = std::mem::take(&mut self.stash);
        let frame = self.next(wait).await;
        self.stash = kept;
        frame
    }

    /// Opens a channel and waits for its `opened`.
    pub async fn open_ok(&mut self, ch: u16, kind: &str, params: Value) {
        self.open(ch, kind, params).await;
        let frame = self.next_for(ch, Duration::from_secs(5)).await;
        assert_eq!(frame, Some(Frame::Opened(ch)), "opening {kind}");
    }

    /// The reason a channel was closed with, waiting for it.
    pub async fn closed_reason(&mut self, ch: u16) -> String {
        loop {
            match self.next_for(ch, Duration::from_secs(5)).await {
                Some(Frame::Closed(_, reason)) => return reason,
                Some(_) => {}
                None => panic!("the socket ended before channel {ch} closed"),
            }
        }
    }

    /// The next message (JSON) of a channel.
    pub async fn message(&mut self, ch: u16) -> Value {
        match self.next_for(ch, Duration::from_secs(5)).await {
            Some(Frame::Message(_, value)) => value,
            other => panic!("expected a message on channel {ch}: {other:?}"),
        }
    }
}
