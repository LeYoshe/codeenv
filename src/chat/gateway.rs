//! The gateway: relays an agent's requests to the model and reads them.
//!
//! It listens on loopback only, on its own port, so nothing that reaches
//! codeenv through the tunnel can use it. A path starts with the terminal the
//! agent runs in: `/<terminal>/anthropic/v1/messages`. The agent's
//! credentials travel in the request headers and are passed on untouched; the
//! gateway has none of its own and logs no headers.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::Stream;
use serde_json::Value;

use super::{Chat, Conversation, Kind, StreamDecoder, anthropic};

/// Largest request relayed. Conversations with pictures are large.
const MAX_REQUEST: usize = 256 << 20;

/// How much of an error response is kept to explain it.
const MAX_ERROR_BODY: usize = 16 << 10;

#[derive(Clone)]
struct Gateway {
    chat: Arc<Chat>,
    http: reqwest::Client,
    anthropic_upstream: Arc<str>,
}

pub fn router(chat: Arc<Chat>, anthropic_upstream: &str) -> Router {
    let gateway = Gateway {
        chat,
        http: reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            // Responses stream for minutes: no overall timeout.
            .build()
            .expect("building the gateway's HTTP client"),
        anthropic_upstream: anthropic_upstream.trim_end_matches('/').into(),
    };
    Router::new()
        .route("/{terminal}/anthropic/{*path}", axum::routing::any(forward))
        .with_state(gateway)
}

/// Headers that describe one connection, not the message.
fn hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

async fn forward(
    State(gateway): State<Gateway>,
    Path((terminal, path)): Path<(String, String)>,
    request: Request,
) -> Response {
    let (head, body) = request.into_parts();
    let body = match axum::body::to_bytes(body, MAX_REQUEST).await {
        Ok(body) => body,
        Err(_) => return (StatusCode::PAYLOAD_TOO_LARGE, "request too large").into_response(),
    };

    // What the chat shows. Failing to read a request never stops it.
    let conversation = gateway.chat.conversation(&terminal);
    let mut kind = Kind::Other;
    let mut turns = None;
    if conversation.is_some()
        && head.method == Method::POST
        && !body.is_empty()
        && !has_encoding(&head.headers)
    {
        let chat = gateway.chat.clone();
        let headers = head.headers.clone();
        let path = path.clone();
        let bytes = body.clone();
        let parsed = tokio::task::spawn_blocking(move || {
            let request: Value = serde_json::from_slice(&bytes).ok()?;
            let kind = anthropic::classify(&path, &headers, &request);
            let turns = (kind != Kind::Other).then(|| anthropic::turns(&request, &chat.media));
            Some((kind, turns))
        })
        .await;
        if let Ok(Some((found, found_turns))) = parsed {
            kind = found;
            turns = found_turns;
        }
    }
    // Pairs with the `finish` in the exchange's drop, however this ends.
    let mut exchange = conversation.map(|conversation| {
        conversation.begin(&kind, turns);
        Exchange {
            conversation,
            chat: gateway.chat.clone(),
            kind: kind.clone(),
            decoder: None,
            status: 0,
            error_body: Vec::new(),
            done: false,
        }
    });

    let mut url = format!("{}/{}", gateway.anthropic_upstream, path);
    if let Some(query) = head.uri.query() {
        url.push('?');
        url.push_str(query);
    }
    let mut upstream_request = gateway.http.request(head.method.clone(), url);
    for (name, value) in &head.headers {
        // The body is sent as is, but the client frames it and negotiates
        // encodings itself; the response is read as plain text.
        if hop_by_hop(name)
            || name == header::HOST
            || name == header::CONTENT_LENGTH
            || name == header::ACCEPT_ENCODING
        {
            continue;
        }
        upstream_request = upstream_request.header(name, value);
    }
    let upstream = match upstream_request.body(body).send().await {
        Ok(upstream) => upstream,
        Err(e) => {
            if let Some(exchange) = &mut exchange {
                exchange.status = 502;
                exchange.error_body =
                    format!("{{\"error\":{{\"message\":{:?}}}}}", e.to_string()).into_bytes();
            }
            return (StatusCode::BAD_GATEWAY, format!("upstream: {e}")).into_response();
        }
    };

    let status = upstream.status();
    let mut response = Response::builder().status(status);
    for (name, value) in upstream.headers() {
        if !hop_by_hop(name) && name != header::CONTENT_LENGTH {
            response = response.header(name, value);
        }
    }
    let streaming = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"));
    let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
        Box::pin(upstream.bytes_stream());
    let body = match exchange {
        Some(mut exchange) => {
            exchange.status = status.as_u16();
            if streaming && status.is_success() && exchange.kind != Kind::Other {
                exchange.decoder = Some(Box::new(anthropic::Stream::default()));
            }
            Body::from_stream(Tap {
                inner: stream,
                exchange,
            })
        }
        None => Body::from_stream(stream),
    };
    response
        .body(body)
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

fn has_encoding(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| !value.is_empty() && !value.eq_ignore_ascii_case("identity"))
}

struct Exchange {
    conversation: Arc<Conversation>,
    chat: Arc<Chat>,
    kind: Kind,
    decoder: Option<Box<dyn StreamDecoder>>,
    status: u16,
    error_body: Vec<u8>,
    done: bool,
}

struct Tap<S> {
    inner: S,
    exchange: Exchange,
}

impl<S> Stream for Tap<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    type Item = Result<Bytes, reqwest::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let polled = Pin::new(&mut self.inner).poll_next(cx);
        if let Poll::Ready(Some(Ok(chunk))) = &polled {
            self.exchange.chunk(chunk);
        }
        polled
    }
}

impl Exchange {
    fn chunk(&mut self, chunk: &[u8]) {
        if self.status >= 400 {
            let room = MAX_ERROR_BODY.saturating_sub(self.error_body.len());
            self.error_body
                .extend_from_slice(&chunk[..chunk.len().min(room)]);
        } else if let Some(decoder) = &mut self.decoder {
            decoder.feed(chunk);
            self.conversation
                .progress(&self.kind, decoder.as_ref(), &self.chat.media);
        }
    }

    fn finish(&mut self) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        // A response the agent stopped reading (Esc) is not an error.
        let problem = if self.status >= 400 {
            Some(explain_error(self.status, &self.error_body))
        } else {
            self.decoder
                .as_ref()
                .and_then(|decoder| decoder.error())
                .map(String::from)
        };
        self.conversation.finish(&self.kind, problem);
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        // Dropped before the end of the body: the agent gave up on it.
        self.finish();
    }
}

fn explain_error(status: u16, body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .map(|message| format!("{message} (HTTP {status})"))
        .unwrap_or_else(|| format!("The model answered HTTP {status}"))
}
