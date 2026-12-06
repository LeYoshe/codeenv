//! Exercises the production router over TCP. Only the Access key cache is seeded
//! locally; signature verification and middleware are the production code.
use super::*;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{any, get};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, UnixListener};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

struct Server {
    url: String,
    task: JoinHandle<()>,
}
impl Server {
    async fn start(router: Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { url, task }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ce-test-{:016x}", rand::random::<u64>()));
        std::fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
async fn app(workspace: &Workspace) -> Arc<App> {
    app_with(workspace, "").await
}

/// `extra` holds top-level settings, placed before the tables.
async fn app_with(workspace: &Workspace, extra: &str) -> Arc<App> {
    let config: Config = toml::from_str(&format!(
        r#"
{extra}
hosts = ["workspace.test"]
[auth]
mode = "cloudflare_access"
team_domain = "tests"
audiences = ["codeenv-tests"]
[ports]
host_template = "p{{port}}.workspace.test"
deny = [22]
"#
    ))
    .unwrap();
    let pty = pty::PtyClient::for_test(workspace.0.join("ptyd.sock"));
    Arc::new(App {
        auth: auth::test_auth().await,
        acp: crate::acp::Acp::new(pty.clone()),
        pty,
        store: store::Store::new(&workspace.0).unwrap(),
        root: workspace.0.clone(),
        home: workspace.0.clone(),
        name: "Tests".into(),
        host_template: Some(HostTemplate::parse("p{port}.workspace.test").unwrap()),
        proxy: proxy::client(),
        own_port: 7681,
        data_dir: workspace.0.clone(),
        chat: None,
        config,
    })
}
fn token(email: &str) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some("test".into());
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    jsonwebtoken::encode(&header, &json!({"iss":"https://tests.cloudflareaccess.com", "aud":"codeenv-tests", "email":email, "exp":exp}),
        &jsonwebtoken::EncodingKey::from_rsa_pem(include_bytes!("testdata/access_test_key.pem")).unwrap()).unwrap()
}
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}
fn request(server: &Server, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
    client()
        .request(method, format!("{}{path}", server.url))
        .header("host", "workspace.test")
        .header(auth::JWT_HEADER, token("alice@example.com"))
}
fn websocket(server: &Server, path: &str, host: &str, origin: &str) -> axum::http::Request<()> {
    let mut req = format!("{}{path}", server.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    req.headers_mut().insert("host", host.parse().unwrap());
    req.headers_mut().insert("origin", origin.parse().unwrap());
    req.headers_mut().insert(
        auth::JWT_HEADER,
        token("alice@example.com").parse().unwrap(),
    );
    req
}
async fn ws_status(req: axum::http::Request<()>) -> StatusCode {
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(req),
    )
    .await
    .unwrap();
    match result {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => response.status(),
        other => panic!("expected rejected upgrade: {other:?}"),
    }
}

#[tokio::test]
async fn http_authentication_and_origin_enforcement() {
    let workspace = Workspace::new();
    let server = Server::start(router(app(&workspace).await)).await;
    for path in ["/", "/api/me", "/api/fs", "/api/fs/download?path=missing"] {
        for jwt in ["", "invalid.jwt.token"] {
            let response = client()
                .get(format!("{}{path}", server.url))
                .header("host", "workspace.test")
                .header(auth::JWT_HEADER, jwt)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        }
    }
    let response = request(&server, reqwest::Method::GET, "/api/me")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.text().await.unwrap().contains("alice@example.com"));
    assert_eq!(
        request(&server, reqwest::Method::GET, "/api/me")
            .headers(host_header("attacker.test"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::MISDIRECTED_REQUEST
    );
    for origin in [
        None,
        Some("null"),
        Some("https://attacker.test"),
        Some("https://p3000.workspace.test"),
    ] {
        let mut req = request(&server, reqwest::Method::PUT, "/api/buttons").json(&json!([]));
        if let Some(origin) = origin {
            req = req.header("origin", origin);
        }
        assert_eq!(req.send().await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        request(&server, reqwest::Method::PUT, "/api/buttons")
            .header("origin", "https://workspace.test")
            .json(&json!([]))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(&server, reqwest::Method::GET, "/api/fs")
            .header("sec-fetch-site", "cross-site")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn websocket_authentication_and_origin_enforcement() {
    let workspace = Workspace::new();
    let server = Server::start(router(app(&workspace).await)).await;
    let mut req = websocket(
        &server,
        "/api/terminals/other/ws",
        "workspace.test",
        "https://workspace.test",
    );
    req.headers_mut().remove(auth::JWT_HEADER);
    assert_eq!(ws_status(req).await, StatusCode::FORBIDDEN);
    for origin in [
        "null",
        "https://attacker.test",
        "https://p3000.workspace.test",
    ] {
        assert_eq!(
            ws_status(websocket(
                &server,
                "/api/terminals/other/ws",
                "workspace.test",
                origin
            ))
            .await,
            StatusCode::FORBIDDEN
        );
    }
    let mut req = websocket(
        &server,
        "/api/terminals/other/ws",
        "workspace.test",
        "https://workspace.test",
    );
    req.headers_mut().remove("origin");
    assert_eq!(ws_status(req).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn another_users_terminal_is_hidden_and_cannot_be_modified_or_attached() {
    let workspace = Workspace::new();
    let listener = UnixListener::bind(workspace.0.join("ptyd.sock")).unwrap();
    // The daemon fixture accepts only list requests. Any mutation fails the test.
    let daemon = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (_, bytes) = ptyd::read_frame(&mut stream).await.unwrap().unwrap();
            assert!(matches!(
                serde_json::from_slice::<ptyd::Request>(&bytes).unwrap(),
                ptyd::Request::List
            ));
            ptyd::write_json(&mut stream,&json!({"ok":true,"terminals":[{"id":"other","owner":"bob@example.com","title":"Private","created":0,"cwd":"/","command":"bash","clients":0,"activity":0}]})).await.unwrap();
        }
    });
    let server = Server::start(router(app(&workspace).await)).await;
    let response = request(&server, reqwest::Method::GET, "/api/terminals")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap(), json!([]));
    for method in [reqwest::Method::PATCH, reqwest::Method::DELETE] {
        let response = request(&server, method, "/api/terminals/other")
            .header("origin", "https://workspace.test")
            .json(&json!({"title":"Changed"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(
        ws_status(websocket(
            &server,
            "/api/terminals/other/ws",
            "workspace.test",
            "https://workspace.test"
        ))
        .await,
        StatusCode::NOT_FOUND
    );
    tokio::time::timeout(Duration::from_secs(5), daemon)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn anyone_may_rename_or_end_a_shared_terminal_but_only_its_owner_shares_it() {
    let workspace = Workspace::new();
    let listener = UnixListener::bind(workspace.0.join("ptyd.sock")).unwrap();
    // The fixture answers every request and records what was asked.
    let daemon = tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..6 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (_, bytes) = ptyd::read_frame(&mut stream).await.unwrap().unwrap();
            let request = serde_json::from_slice::<ptyd::Request>(&bytes).unwrap();
            let response = match &request {
                ptyd::Request::List => json!({"ok":true,"terminals":[
                    {"id":"open","owner":"bob@example.com","title":"Deck","created":0,"cwd":"/","command":"bash","clients":0,"activity":0,"shared":true},
                    {"id":"closed","owner":"bob@example.com","title":"Private","created":1,"cwd":"/","command":"bash","clients":0,"activity":0}
                ]}),
                _ => json!({"ok":true}),
            };
            seen.push(format!("{request:?}"));
            ptyd::write_json(&mut stream, &response).await.unwrap();
        }
        seen
    });
    let server = Server::start(router(app(&workspace).await)).await;
    let terminals = request(&server, reqwest::Method::GET, "/api/terminals")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let ids: Vec<&str> = terminals
        .as_array()
        .unwrap()
        .iter()
        .map(|terminal| terminal["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["open"]);
    let send = |method, body| {
        request(&server, method, "/api/terminals/open")
            .header("origin", "https://workspace.test")
            .json(&body)
            .send()
    };
    // Anyone who sees it may rename or end it.
    let response = send(reqwest::Method::PATCH, json!({"title":"Slides"}))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = send(reqwest::Method::DELETE, json!({})).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // Only the owner decides who sees it.
    let response = send(reqwest::Method::PATCH, json!({"shared":false}))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let seen = tokio::time::timeout(Duration::from_secs(5), daemon)
        .await
        .unwrap()
        .unwrap();
    assert!(seen.iter().any(|request| request.contains("Rename")));
    assert!(seen.iter().any(|request| request.contains("Kill")));
    assert!(!seen.iter().any(|request| request.contains("Share")));
}

#[tokio::test]
async fn terminals_are_shared_unless_the_user_is_an_admin() {
    let workspace = Workspace::new();
    let listener = UnixListener::bind(workspace.0.join("ptyd.sock")).unwrap();
    let daemon = tokio::spawn(async move {
        let mut created_shared = None;
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (_, bytes) = ptyd::read_frame(&mut stream).await.unwrap().unwrap();
            let response = match serde_json::from_slice::<ptyd::Request>(&bytes).unwrap() {
                ptyd::Request::Create(create) => {
                    created_shared = Some(create.shared);
                    json!({"ok":true,"id":"new"})
                }
                _ => json!({"ok":true,"terminals":[
                    {"id":"new","owner":"alice@example.com","title":"Deck","created":0,"cwd":"/","command":"bash","clients":0,"activity":0,"shared":true}
                ]}),
            };
            ptyd::write_json(&mut stream, &response).await.unwrap();
        }
        created_shared
    });
    // The test user is alice; only bob may keep a terminal private.
    let server = Server::start(router(
        app_with(
            &workspace,
            r#"admins = ["Bob@Example.com"]
buttons = [{id = "deck", name = "Deck", command = "true"}]"#,
        )
        .await,
    ))
    .await;
    let me = request(&server, reqwest::Method::GET, "/api/me")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(me["admin"], json!(false));
    let response = request(&server, reqwest::Method::POST, "/api/terminals")
        .header("origin", "https://workspace.test")
        .json(&json!({"title":"Deck","shared":false,"button":"deck"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let created_shared = tokio::time::timeout(Duration::from_secs(5), daemon)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created_shared, Some(true));
}

#[tokio::test]
async fn users_run_only_the_commands_they_are_allowed() {
    let workspace = Workspace::new();
    let listener = UnixListener::bind(workspace.0.join("ptyd.sock")).unwrap();
    let daemon = tokio::spawn(async move {
        let mut commands = Vec::new();
        // For the single command that is allowed: a count, a create, a lookup.
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (_, bytes) = ptyd::read_frame(&mut stream).await.unwrap().unwrap();
            let response = match serde_json::from_slice::<ptyd::Request>(&bytes).unwrap() {
                ptyd::Request::Create(create) => {
                    commands.push(create.command);
                    json!({"ok":true,"id":"new"})
                }
                _ => json!({"ok":true,"terminals":[
                    {"id":"new","owner":"alice@example.com","title":"x","created":0,"cwd":"/","command":"bash","clients":0,"activity":0,"shared":true}
                ]}),
            };
            ptyd::write_json(&mut stream, &response).await.unwrap();
        }
        commands
    });
    // The test user is alice, who is not an admin.
    let server = Server::start(router(
        app_with(
            &workspace,
            r#"admins = ["bob@example.com"]
buttons = [
  {id = "plain", name = "Plain", command = "echo {name}"},
  {id = "root", name = "Root", command = "id", admin = true},
]"#,
        )
        .await,
    ))
    .await;
    let me = request(&server, reqwest::Method::GET, "/api/me")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let listed: Vec<&str> = me["global_buttons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|button| button["id"].as_str().unwrap())
        .collect();
    assert_eq!(listed, ["plain"]);
    let create = |body: Value| {
        request(&server, reqwest::Method::POST, "/api/terminals")
            .header("origin", "https://workspace.test")
            .json(&body)
            .send()
    };
    // No free shell, no admin command, no command text.
    for body in [
        json!({"title":"a"}),
        json!({"title":"a","button":"root"}),
        json!({"title":"a","command":"id"}),
    ] {
        assert_eq!(
            create(body.clone()).await.unwrap().status(),
            StatusCode::FORBIDDEN,
            "{body}"
        );
    }
    assert_eq!(
        create(json!({"title":"a","button":"nope"}))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    // Personal commands are for admins.
    let response = request(&server, reqwest::Method::PUT, "/api/buttons")
        .header("origin", "https://workspace.test")
        .json(&json!([{"name":"Mine","command":"id"}]))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    // A listed command runs, with the session name quoted for the shell.
    let response = create(json!({"title":"it's","button":"plain"}))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let commands = tokio::time::timeout(Duration::from_secs(5), daemon)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(commands, [Some("echo 'it'\\''s'".to_string())]);
}

#[tokio::test]
async fn watcher_reports_changes_in_watched_folders_only() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let workspace = Workspace::new();
    let watched = workspace.0.join("deck");
    let other = workspace.0.join("other");
    std::fs::create_dir(&watched).unwrap();
    std::fs::create_dir(&other).unwrap();
    let server = Server::start(router(app(&workspace).await)).await;
    let (mut socket, _) = tokio_tungstenite::connect_async(websocket(
        &server,
        "/api/fs/watch",
        "workspace.test",
        "https://workspace.test",
    ))
    .await
    .unwrap();
    // The outside path must be ignored; the unwatched folder stays silent.
    let dirs = json!({"dirs": [watched.to_str().unwrap(), "/"]});
    socket
        .send(Message::Text(dirs.to_string().into()))
        .await
        .unwrap();
    // The subscription is applied asynchronously.
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(other.join("ignored.txt"), "x").unwrap();
    std::fs::write(watched.join("slide.html"), "<h1>1</h1>").unwrap();
    let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("a change notification")
        .unwrap()
        .unwrap();
    let message: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(message, json!({"changed": watched.to_str().unwrap()}));
    // A new folder changes the listing too.
    std::fs::create_dir(watched.join("assets")).unwrap();
    let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("a notification for the new folder")
        .unwrap()
        .unwrap();
    let message: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(message, json!({"changed": watched.to_str().unwrap()}));
}

#[tokio::test]
async fn the_internal_chat_gateway_cannot_be_forwarded() {
    let workspace = Workspace::new();
    let mut state = app(&workspace).await;
    Arc::get_mut(&mut state).unwrap().chat =
        Some(chat::Chat::new("http://127.0.0.1:19876".into(), None));
    assert!(!proxy::port_allowed(&state, 19876));
    let server = Server::start(router(state)).await;
    let response = request(&server, reqwest::Method::GET, "/")
        .headers(host_header("p19876.workspace.test"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn proxy_forwards_http_without_access_credentials_or_parent_domain_cookies() {
    let upstream = Server::start(Router::new().fallback(any(|headers: HeaderMap, uri: axum::http::Uri, body: String| async move {
        let response = json!({"headers":headers.iter().map(|(k,v)|(k.as_str().to_string(),v.to_str().unwrap().to_string())).collect::<std::collections::BTreeMap<_,_>>(),"uri":uri.to_string(),"body":body});
        ([("set-cookie","session=abc; Domain=workspace.test; Path=/; HttpOnly"),("connection","x-private"),("x-private","remove-me")],axum::Json(response))
    }))).await;
    let port = upstream.url.rsplit(':').next().unwrap().to_string();
    let workspace = Workspace::new();
    let server = Server::start(router(app(&workspace).await)).await;
    let response = request(&server, reqwest::Method::POST, "/echo?q=hello%20world")
        .headers(host_header(&format!("p{port}.workspace.test")))
        .header("cookie", "CF_Authorization=secret; app=keep")
        .header("x-forwarded-host", "attacker.test")
        .header("connection", "x-private")
        .header("x-private", "remove-me")
        .body("payload")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["set-cookie"],
        "session=abc; Path=/; HttpOnly"
    );
    assert!(!response.headers().contains_key("x-private"));
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(body["uri"], "/echo?q=hello%20world");
    assert_eq!(body["body"], "payload");
    assert_eq!(body["headers"]["host"], format!("localhost:{port}"));
    assert_eq!(
        body["headers"]["x-forwarded-host"],
        format!("p{port}.workspace.test")
    );
    assert_eq!(body["headers"]["cookie"], "app=keep");
    assert!(body["headers"].get(auth::JWT_HEADER).is_none());
    assert!(body["headers"].get("x-private").is_none());
    for forbidden in [22, 7681] {
        assert_eq!(
            request(&server, reqwest::Method::GET, "/")
                .headers(host_header(&format!("p{forbidden}.workspace.test")))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    drop(upstream);
    let response = request(&server, reqwest::Method::GET, "/")
        .headers(host_header(&format!("p{port}.workspace.test")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(response.headers()["cache-control"], "no-store");
}

#[tokio::test]
async fn proxy_websocket_exchanges_text_binary_and_close_frames() {
    let upstream = Server::start(Router::new().route(
        "/ws",
        get(|ws: axum::extract::WebSocketUpgrade| async {
            ws.on_upgrade(|mut socket| async move {
                while let Some(Ok(message)) = socket.recv().await {
                    let closing = matches!(message, axum::extract::ws::Message::Close(_));
                    if closing {
                        let _ = socket.close().await;
                        break;
                    }
                    if socket.send(message).await.is_err() {
                        break;
                    }
                }
            })
        }),
    ))
    .await;
    let port = upstream.url.rsplit(':').next().unwrap().to_string();
    let workspace = Workspace::new();
    let server = Server::start(router(app(&workspace).await)).await;
    let req = websocket(
        &server,
        "/ws",
        &format!("p{port}.workspace.test"),
        "https://workspace.test",
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    for message in [
        Message::Text("hello".into()),
        Message::Binary(vec![0, 1, 255].into()),
    ] {
        socket.send(message.clone()).await.unwrap();
        let echoed = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(echoed, message);
    }
    socket.close(None).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap();
    assert!(matches!(reply, Some(Ok(Message::Close(_)))));
}

fn upload_params(path: &str, id: &str, offset: u64, done: bool) -> transfer::UploadParams {
    transfer::UploadParams {
        dir: String::new(),
        path: path.into(),
        id: id.into(),
        offset,
        done,
        overwrite: false,
    }
}

#[tokio::test]
async fn interrupted_upload_can_retry_without_losing_previous_chunks() {
    use axum::body::{Body, Bytes};
    let workspace = Workspace::new();
    transfer::upload_chunk(
        &workspace.0,
        upload_params("file.txt", "retry", 0, false),
        Body::from("first"),
    )
    .await
    .unwrap();
    let stream = futures_util::stream::iter(vec![
        Ok(Bytes::from_static(b"partial")),
        Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "client disconnected",
        )),
    ]);
    assert!(
        transfer::upload_chunk(
            &workspace.0,
            upload_params("file.txt", "retry", 5, true),
            Body::from_stream(stream)
        )
        .await
        .is_err()
    );
    assert!(!workspace.0.join("file.txt").exists());
    transfer::upload_chunk(
        &workspace.0,
        upload_params("file.txt", "retry", 5, true),
        Body::from(" second"),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(workspace.0.join("file.txt")).unwrap(),
        b"first second"
    );
}

#[tokio::test]
async fn a_failed_first_upload_chunk_can_be_retried() {
    use axum::body::{Body, Bytes};
    let workspace = Workspace::new();
    let stream = futures_util::stream::iter(vec![
        Ok(Bytes::from_static(b"partial")),
        Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "disconnected",
        )),
    ]);
    assert!(
        transfer::upload_chunk(
            &workspace.0,
            upload_params("file.txt", "retry-first", 0, true),
            Body::from_stream(stream)
        )
        .await
        .is_err()
    );
    transfer::upload_chunk(
        &workspace.0,
        upload_params("file.txt", "retry-first", 0, true),
        Body::from("complete"),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(workspace.0.join("file.txt")).unwrap(),
        b"complete"
    );
}

#[tokio::test]
async fn cancelling_an_upload_preserves_destination_and_other_uploads() {
    use axum::body::Body;
    let workspace = Workspace::new();
    std::fs::write(workspace.0.join("file.txt"), "original").unwrap();
    for id in ["cancel", "keep"] {
        transfer::upload_chunk(
            &workspace.0,
            upload_params("file.txt", id, 0, false),
            Body::from(id),
        )
        .await
        .unwrap();
    }
    transfer::upload_abort(&workspace.0, &upload_params("file.txt", "cancel", 0, false))
        .await
        .unwrap();
    transfer::upload_abort(&workspace.0, &upload_params("file.txt", "cancel", 0, false))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(workspace.0.join("file.txt")).unwrap(),
        b"original"
    );
    assert!(!workspace.0.join(".file.txt.ce-upload-cancel").exists());
    let mut params = upload_params("file.txt", "keep", 4, true);
    params.overwrite = true;
    transfer::upload_chunk(&workspace.0, params, Body::from(" completed"))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(workspace.0.join("file.txt")).unwrap(),
        b"keep completed"
    );
}

#[tokio::test]
async fn parallel_uploads_create_shared_directories_without_mixing_contents() {
    use axum::body::Body;
    let workspace = Workspace::new();
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..12 {
        let root = workspace.0.clone();
        tasks.spawn(async move {
            let path = format!("shared/nested/{index}.txt");
            transfer::upload_chunk(
                &root,
                upload_params(&path, &format!("upload-{index}"), 0, true),
                Body::from(format!("content-{index}")),
            )
            .await
            .unwrap();
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    for index in 0..12 {
        assert_eq!(
            std::fs::read_to_string(workspace.0.join(format!("shared/nested/{index}.txt")))
                .unwrap(),
            format!("content-{index}")
        );
    }
}

#[tokio::test]
async fn concurrent_uploads_cannot_overwrite_a_destination_without_permission() {
    use axum::body::Body;
    let workspace = Workspace::new();
    let (first, second) = tokio::join!(
        transfer::upload_chunk(
            &workspace.0,
            upload_params("file.txt", "one", 0, true),
            Body::from("one")
        ),
        transfer::upload_chunk(
            &workspace.0,
            upload_params("file.txt", "two", 0, true),
            Body::from("two")
        ),
    );
    assert_ne!(
        first.is_ok(),
        second.is_ok(),
        "exactly one upload must succeed"
    );
    let expected = if first.is_ok() { "one" } else { "two" };
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("file.txt")).unwrap(),
        expected
    );
}

#[tokio::test]
async fn failed_upload_finalization_preserves_existing_directory() {
    use axum::body::Body;
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.0.join("destination")).unwrap();
    std::fs::write(workspace.0.join("destination/keep.txt"), "keep").unwrap();
    assert!(
        transfer::upload_chunk(
            &workspace.0,
            upload_params("destination", "fail", 0, true),
            Body::from("replacement")
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("destination/keep.txt")).unwrap(),
        "keep"
    );
    assert!(!workspace.0.join(".destination.ce-upload-fail").exists());
}

#[tokio::test]
async fn preferences_survive_reopening_and_reject_invalid_updates() {
    let workspace = Workspace::new();
    let store = store::Store::new(&workspace.0).unwrap();
    let button: config::Button =
        serde_json::from_value(json!({"name":" Test ","command":"cargo test"})).unwrap();
    let saved = store
        .set_buttons("alice@example.com", vec![button.clone()])
        .await
        .unwrap();
    assert_eq!(saved[0].name, "Test");
    assert!(!saved[0].id.is_empty());
    let mut invalid = button;
    invalid.command = " ".into();
    assert!(
        store
            .set_buttons("alice@example.com", vec![invalid])
            .await
            .is_err()
    );
    let reopened = store::Store::new(&workspace.0).unwrap();
    assert_eq!(
        reopened.load("alice@example.com").await.unwrap().buttons[0].id,
        saved[0].id
    );
    assert!(
        reopened
            .load("bob@example.com")
            .await
            .unwrap()
            .buttons
            .is_empty()
    );
    std::fs::write(
        workspace.0.join("users/alice@example.com.json"),
        "invalid JSON",
    )
    .unwrap();
    assert!(reopened.load("alice@example.com").await.is_err());
    assert!(
        reopened
            .set_buttons("alice@example.com", vec![])
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("users/alice@example.com.json")).unwrap(),
        "invalid JSON"
    );
}

fn host_header(host: &str) -> HeaderMap {
    HeaderMap::from_iter([(axum::http::header::HOST, host.parse().unwrap())])
}

#[tokio::test]
async fn concurrent_editor_saves_reject_stale_versions() {
    let workspace = Workspace::new();
    std::fs::write(workspace.0.join("note.txt"), "original").unwrap();
    let version = files::read_text(&workspace.0, "note.txt").unwrap().version;
    let barrier = Arc::new(std::sync::Barrier::new(8));
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..8 {
        let root = workspace.0.clone();
        let version = version.clone();
        let barrier = barrier.clone();
        tasks.spawn_blocking(move || {
            barrier.wait();
            let content = format!("editor-{index}");
            files::write_text(&root, "note.txt", &content, Some(&version)).map(|_| content)
        });
    }
    let mut winners = Vec::new();
    while let Some(result) = tasks.join_next().await {
        if let Ok(content) = result.unwrap() {
            winners.push(content);
        }
    }
    assert_eq!(
        winners.len(),
        1,
        "concurrent edits must not silently overwrite each other"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("note.txt")).unwrap(),
        winners[0]
    );
}

/// An agent talks to the model through the gateway; the chat view shows it,
/// and answers go back to the terminal. The model and ptyd are fixtures.
#[tokio::test]
async fn the_chat_view_follows_an_agent_through_the_gateway() {
    const ID: &str = "0123456789ab";
    // Normally installed at startup, before the first HTTP client is built.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let workspace = Workspace::new();
    // A model that answers with a stream and notes the credentials it got.
    let credentials = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = credentials.clone();
    let model = Server::start(Router::new().route(
        "/v1/messages",
        axum::routing::post(move |headers: HeaderMap| {
            let seen = seen.clone();
            async move {
                let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
                seen.lock().unwrap().push(auth.unwrap_or("").to_string());
                let stream = concat!(
                    "event: message_start\n",
                    "data: {\"type\":\"message_start\",\"message\":{\"model\":\"m1\"}}\n\n",
                    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello deck\"}}\n\n",
                );
                ([("content-type", "text/event-stream")], stream)
            }
        }),
    ))
    .await;
    let chat = chat::Chat::new("http://unused".into(), None);
    let gateway = Server::start(chat::gateway::router(chat.clone(), &model.url)).await;

    // ptyd: the terminal is shared and shows a menu; inputs are recorded.
    let listener = UnixListener::bind(workspace.0.join("ptyd.sock")).unwrap();
    let typed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let record = typed.clone();
    let shared = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let visibility = shared.clone();
    let daemon = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (_, bytes) = ptyd::read_frame(&mut stream).await.unwrap().unwrap();
            let response = match serde_json::from_slice::<ptyd::Request>(&bytes).unwrap() {
                ptyd::Request::List => json!({"ok":true,"terminals":[
                    {"id":ID,"owner":"bob@example.com","title":"Deck","created":0,"cwd":"/","command":"claude","clients":0,"activity":0,"shared":visibility.load(std::sync::atomic::Ordering::SeqCst),"agent":true}]}),
                ptyd::Request::Screen { .. } => json!({"ok":true,"screen":[
                    "Do you want to proceed?", "❯ 1. Yes", "  2. No", "Esc to cancel"]}),
                ptyd::Request::Input { data, .. } => {
                    record.lock().unwrap().push(data);
                    json!({"ok":true})
                }
                _ => json!({"ok":true}),
            };
            ptyd::write_json(&mut stream, &response).await.unwrap();
        }
    });
    let mut state = app(&workspace).await;
    Arc::get_mut(&mut state).unwrap().chat = Some(chat.clone());
    let server = Server::start(router(state.clone())).await;

    let (mut socket, _) = tokio_tungstenite::connect_async(websocket(
        &server,
        &format!("/api/terminals/{ID}/chat"),
        "workspace.test",
        "https://workspace.test",
    ))
    .await
    .unwrap();
    let next = async |socket: &mut tokio_tungstenite::WebSocketStream<_>| -> Value {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("a message")
            .unwrap()
            .unwrap();
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    };
    let first = next(&mut socket).await;
    assert_eq!(first["t"], "state");
    assert_eq!(first["turns"], json!([]));

    // The agent's request, with the person's text and a picture.
    let model_request = json!({
        "tools": [{"name": "Read"}],
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "Make the title bigger"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGVsbG8="}},
        ]}]
    });
    let answer = client()
        .post(format!("{}/{ID}/anthropic/v1/messages", gateway.url))
        .header("authorization", "Bearer subscription-token")
        .json(&model_request)
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    // The agent gets the model's stream untouched, with its own credentials
    // sent on.
    assert!(answer.text().await.unwrap().contains("Hello deck"));
    assert_eq!(*credentials.lock().unwrap(), ["Bearer subscription-token"]);

    // The view shows the request, the answer and the menu.
    let (mut turns, mut draft, mut finished, mut menu) = (None, None, false, None);
    while turns.is_none() || draft.is_none() || !finished || menu.is_none() {
        let message = next(&mut socket).await;
        match message["t"].as_str().unwrap() {
            "turns" => turns = Some(message["turns"].clone()),
            "draft" if message["parts"] != json!([]) => draft = Some(message["parts"].clone()),
            "working" if message["value"] == false => finished = true,
            "menu" => menu = Some(message["menu"].clone()),
            _ => {}
        }
    }
    let turns = turns.unwrap();
    assert_eq!(turns[0]["role"], "user");
    assert_eq!(turns[0]["parts"][0]["text"], "Make the title bigger");
    assert_eq!(turns[0]["parts"][1]["type"], "image");
    assert_eq!(draft.unwrap()[0]["text"], "Hello deck");
    assert_eq!(menu.unwrap()["options"][1]["label"], "No");

    // The picture can be fetched, by those who see the terminal.
    let image_id = turns[0]["parts"][1]["image"]["id"].as_str().unwrap();
    let picture = request_picture(&server, ID, image_id).await;
    assert_eq!(picture, b"hello");

    // Knowing another conversation's image id does not grant access to it.
    let unrelated = chat.media.put_base64("image/png", "cHJpdmF0ZQ==").unwrap();
    assert_eq!(
        request(
            &server,
            reqwest::Method::GET,
            &format!("/api/terminals/{ID}/media/{}", unrelated.id)
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );

    // Choosing the second option types its number into the terminal.
    socket
        .send(Message::Text(
            json!({"t":"choose","index":1}).to_string().into(),
        ))
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while *typed.lock().unwrap() != ["2"] {
        assert!(
            std::time::Instant::now() < deadline,
            "typed: {:?}",
            typed.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Removing sharing also closes an already established chat connection.
    shared.store(false, std::sync::atomic::Ordering::SeqCst);
    state.pty.share(ID, false).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(Ok(message)) = socket.next().await {
            if message.is_close() {
                break;
            }
        }
    })
    .await
    .expect("sharing revocation closes the socket");
    daemon.abort();
}

async fn request_picture(server: &Server, terminal: &str, image: &str) -> Vec<u8> {
    let response = request(
        server,
        reqwest::Method::GET,
        &format!("/api/terminals/{terminal}/media/{image}"),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    response.bytes().await.unwrap().to_vec()
}

/// The HTTP check succeeds, but sharing is revoked before the upgraded view
/// subscribes to changes. No notification is available to that new subscriber.
#[tokio::test]
async fn revoked_during_handshake_never_sends_a_snapshot() {
    for (view, acp) in [("chat", false), ("ws", false), ("chat", true)] {
        let workspace = Workspace::new();
        let listener = UnixListener::bind(workspace.0.join("ptyd.sock")).unwrap();
        let daemon = tokio::spawn(async move {
            let mut lists = 0;
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (_, bytes) = ptyd::read_frame(&mut stream).await.unwrap().unwrap();
                match serde_json::from_slice::<ptyd::Request>(&bytes).unwrap() {
                    ptyd::Request::List => {
                        lists += 1;
                        ptyd::write_json(&mut stream, &json!({"ok":true,"terminals":[
                            {"id":"0123456789ab","owner":"bob@example.com","title":"Private now","created":0,"cwd":"/","command":"claude","clients":0,"activity":0,"shared":lists == 1,"agent":true,"acp":acp}
                        ]})).await.unwrap();
                    }
                    ptyd::Request::Attach { .. } => {
                        ptyd::write_json(&mut stream, &json!({"ok":true}))
                            .await
                            .unwrap();
                        let _ = ptyd::write_frame(&mut stream, ptyd::KIND_DATA, b"private screen")
                            .await;
                    }
                    _ => {
                        let _ =
                            ptyd::write_json(&mut stream, &json!({"ok":true,"screen":[]})).await;
                    }
                }
            }
        });
        let mut state = app(&workspace).await;
        Arc::get_mut(&mut state).unwrap().chat =
            Some(chat::Chat::new("http://unused".into(), None));
        let server = Server::start(router(state)).await;
        let (mut socket, _) = tokio_tungstenite::connect_async(websocket(
            &server,
            &format!("/api/terminals/0123456789ab/{view}"),
            "workspace.test",
            "https://workspace.test",
        ))
        .await
        .unwrap();
        let next = tokio::time::timeout(Duration::from_secs(3), socket.next())
            .await
            .expect("revoked socket closes");
        assert!(
            !matches!(next, Some(Ok(Message::Text(_) | Message::Binary(_)))),
            "{view} leaked a snapshot: {next:?}"
        );
        daemon.abort();
    }
}

#[tokio::test]
async fn terminal_access_changes_close_an_idle_view_without_polling() {
    let workspace = Workspace::new();
    let listener = UnixListener::bind(workspace.0.join("ptyd.sock")).unwrap();
    let lists = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = lists.clone();
    let daemon = tokio::spawn(async move {
        let mut shared = true;
        let mut attachments = Vec::new();
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (_, bytes) = ptyd::read_frame(&mut stream).await.unwrap().unwrap();
            match serde_json::from_slice::<ptyd::Request>(&bytes).unwrap() {
                ptyd::Request::List => {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    ptyd::write_json(&mut stream, &json!({"ok":true,"terminals":[
                        {"id":"0123456789ab","owner":"bob@example.com","title":"Shared","created":0,"cwd":"/","command":"bash","clients":0,"activity":0,"shared":shared}
                    ]})).await.unwrap();
                }
                ptyd::Request::Attach { .. } => {
                    ptyd::write_json(&mut stream, &json!({"ok":true}))
                        .await
                        .unwrap();
                    ptyd::write_frame(&mut stream, ptyd::KIND_DATA, b"screen")
                        .await
                        .unwrap();
                    attachments.push(stream);
                }
                ptyd::Request::Share { shared: value, .. } => {
                    shared = value;
                    ptyd::write_json(&mut stream, &json!({"ok":true}))
                        .await
                        .unwrap();
                }
                other => panic!("unexpected request {other:?}"),
            }
        }
    });
    let state = app(&workspace).await;
    let server = Server::start(router(state.clone())).await;
    let (mut socket, _) = tokio_tungstenite::connect_async(websocket(
        &server,
        "/api/terminals/0123456789ab/ws",
        "workspace.test",
        "https://workspace.test",
    ))
    .await
    .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.into_data(), b"screen".as_slice());
    // Let the initial access check finish, then ensure idle views do not poll.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before = lists.load(std::sync::atomic::Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(lists.load(std::sync::atomic::Ordering::SeqCst), before);
    state.pty.share("0123456789ab", false).await.unwrap();
    let next = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .expect("revocation closes the idle view");
    assert!(!matches!(
        next,
        Some(Ok(Message::Text(_) | Message::Binary(_)))
    ));
    daemon.abort();
}
