//! JSON API used by the web UI.

use std::sync::Arc;

use axum::extract::{Path, Query, Request, State, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::http::header::{self, HeaderValue};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::{Extension, Json, Router, middleware};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::App;
use crate::acp;
use crate::auth::{User, same_origin};
use crate::config::{Button, Mode};
use crate::pty::NewTerminal;
use crate::{chat, files, ports, ptyd, search, transfer};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/me", get(me))
        .route("/api/fs", get(fs_list))
        .route(
            "/api/fs/file",
            get(fs_read)
                .put(fs_write)
                .layer(axum::extract::DefaultBodyLimit::max(
                    (files::MAX_EDIT_SIZE as usize) * 2 + 4096,
                )),
        )
        .route("/api/fs/create", axum::routing::post(fs_create))
        .route("/api/fs/mkdirs", axum::routing::post(fs_mkdirs))
        .route("/api/fs/rename", axum::routing::post(fs_rename))
        .route("/api/fs/delete", axum::routing::post(fs_delete))
        .route(
            "/api/fs/upload",
            axum::routing::put(fs_upload).delete(fs_upload_abort),
        )
        .route("/api/fs/watch", get(fs_watch))
        .route("/api/fs/download", get(fs_download))
        .route("/api/fs/raw", get(fs_raw))
        .route("/api/search/text", get(search_text))
        .route("/api/search/files", get(search_files))
        .route("/api/terminals", get(terminals).post(create_terminal))
        .route(
            "/api/terminals/{id}",
            patch(update_terminal).delete(kill_terminal),
        )
        .route("/api/terminals/{id}/ws", get(terminal_ws))
        .route("/api/terminals/{id}/chat", get(chat_ws))
        .route("/api/terminals/{id}/media/{media}", get(chat_media))
        .route(
            "/api/terminals/{id}/upload",
            axum::routing::post(chat_upload)
                .layer(axum::extract::DefaultBodyLimit::max(chat::view::MAX_UPLOAD)),
        )
        .route("/api/buttons", axum::routing::put(set_buttons))
        .route("/api/ports", get(list_ports))
        // Harden every API response, then reject cross-site callers. Order:
        // headers is added last, so it is the outer layer and also covers the
        // rejections produced by same_origin.
        .layer(middleware::from_fn(same_origin))
        .layer(middleware::from_fn(api_headers))
}

/// Prevents caching, MIME sniffing and cross-origin use of API responses.
async fn api_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        if let Some(http_error) = e.downcast_ref::<files::HttpError>() {
            return ApiError(http_error.0, http_error.1.clone());
        }
        tracing::warn!("api error: {e:#}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

fn bad_request(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

fn not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "terminal not found".into())
}

type ApiResult<T> = Result<Json<T>, ApiError>;

#[derive(Serialize)]
struct UserInfo {
    email: String,
    name: String,
    root: String,
    home: String,
    shell: String,
    /// The commands this user may run, shared by everyone.
    global_buttons: Vec<Button>,
    /// Personal commands. Only admins have them.
    buttons: Vec<Button>,
    /// Admins may open a plain shell, add commands and keep a terminal
    /// private.
    admin: bool,
    /// Subdomain template for port forwarding, or null when it is disabled.
    port_host_template: Option<String>,
    /// Whether the experimental conversation view is available.
    chat: bool,
}

async fn me(State(app): State<Arc<App>>, Extension(user): Extension<User>) -> ApiResult<UserInfo> {
    let admin = app.is_admin(&user.email);
    let buttons = if admin {
        app.store.load(&user.email).await?.buttons
    } else {
        Vec::new()
    };
    Ok(Json(UserInfo {
        email: user.email,
        name: app.name.clone(),
        root: app.root.to_string_lossy().into_owned(),
        home: app.home.to_string_lossy().into_owned(),
        shell: app.pty.shell().to_string(),
        global_buttons: app
            .config
            .buttons
            .iter()
            .filter(|button| admin || !button.admin)
            .cloned()
            .collect(),
        buttons,
        admin,
        port_host_template: app.host_template.as_ref().map(|t| t.template()),
        chat: app.chat.is_some(),
    }))
}

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
}

async fn fs_list(
    State(app): State<Arc<App>>,
    Query(query): Query<PathQuery>,
) -> ApiResult<files::Listing> {
    let root = app.root.clone();
    let listing = tokio::task::spawn_blocking(move || files::list(&root, &query.path))
        .await
        .map_err(|e| anyhow::anyhow!(e))?
        .map_err(|e| bad_request(format!("{e:#}")))?;
    Ok(Json(listing))
}

async fn fs_watch(State(app): State<Arc<App>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| crate::watch::serve(app, socket))
}

async fn terminals(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
) -> ApiResult<Vec<ptyd::TerminalInfo>> {
    Ok(Json(app.pty.list_visible(&user.email).await?))
}

#[derive(Deserialize)]
struct CreateTerminal {
    #[serde(default)]
    title: String,
    #[serde(default)]
    cwd: String,
    /// Id of the command to run. Admins may leave it out to open a shell.
    button: Option<String>,
    #[serde(default)]
    shared: bool,
}

/// The command a user asked to run. Users never send command text: only a
/// command from the configuration (or, for an admin, one of their own) runs.
async fn find_button(app: &App, user: &User, id: &str) -> Result<Button, ApiError> {
    let admin = app.is_admin(&user.email);
    let denied = || ApiError(StatusCode::FORBIDDEN, "this command is for admins".into());
    if let Some(button) = app.config.buttons.iter().find(|button| button.id == id) {
        return if admin || !button.admin {
            Ok(button.clone())
        } else {
            Err(denied())
        };
    }
    if admin
        && let Some(button) = app
            .store
            .load(&user.email)
            .await?
            .buttons
            .into_iter()
            .find(|button| button.id == id)
    {
        return Ok(button);
    }
    Err(ApiError(StatusCode::NOT_FOUND, "no such command".into()))
}

/// Single-quoted for a POSIX shell.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

async fn create_terminal(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Json(request): Json<CreateTerminal>,
) -> ApiResult<ptyd::TerminalInfo> {
    let button = match &request.button {
        Some(id) => Some(find_button(&app, &user, id).await?),
        None if app.is_admin(&user.email) => None,
        None => {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "pick one of the commands".into(),
            ));
        }
    };
    // A command that does not run anywhere has its own folder: the one asked
    // for is ignored, as the interface would not offer another.
    let folder = match &button {
        Some(button) if !button.anywhere => &button.cwd,
        _ => &request.cwd,
    };
    let cwd = files::terminal_cwd(&app.root, &app.home, folder)
        .map_err(|e| bad_request(format!("{e:#}")))?;
    let title = if request.title.trim().is_empty() {
        cwd.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into())
    } else {
        request.title
    };
    // {name} stands for the session's name.
    let (command, mode, acp_mode) = match &button {
        Some(button) => (
            Some(button.command.replace("{name}", &shell_quote(&title))),
            button.mode,
            button.acp_mode.clone(),
        ),
        None => (None, Mode::Terminal, String::new()),
    };
    let agent = mode == Mode::Chat;
    let acp = mode == Mode::Acp;
    // Keep the count and creation together across concurrent requests.
    static CREATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _creation = CREATE_LOCK.lock().await;
    if app.pty.count_owned(&user.email).await? >= app.config.max_terminals {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "limit of {} terminals reached; close some before opening more",
                app.config.max_terminals
            ),
        ));
    }
    // Terminals are shared unless the user is allowed to keep them private.
    let shared = request.shared || !app.is_admin(&user.email);
    // Agents are pointed at the gateway, for the chat view. Other commands are
    // not: they have no chat view.
    let chat_env = match &app.chat {
        Some(chat) if agent => chat.terminal_env(),
        _ => Vec::new(),
    };
    let id = app
        .pty
        .create(NewTerminal {
            owner: &user.email,
            title: &title,
            cwd: &cwd,
            command: command.as_deref(),
            shared,
            agent: agent && app.chat.is_some(),
            acp,
            acp_mode: &acp_mode,
            env: chat_env,
        })
        .await?;
    if acp {
        // Follow the session from its first record: the opening exchange
        // with the agent starts now.
        app.acp.open(&id, &cwd.to_string_lossy(), &acp_mode);
    }
    let info = app
        .pty
        .get_visible(&user.email, &id)
        .await?
        .ok_or_else(not_found)?;
    Ok(Json(info))
}

#[derive(Deserialize)]
struct UpdateTerminal {
    title: Option<String>,
    shared: Option<bool>,
}

/// A terminal the user can see. Anyone who sees a terminal may rename or end
/// it; only its owner decides whether it is shared.
async fn visible_terminal(
    app: &App,
    user: &User,
    id: &str,
) -> Result<ptyd::TerminalInfo, ApiError> {
    app.pty
        .get_visible(&user.email, id)
        .await?
        .ok_or_else(not_found)
}

async fn update_terminal(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(request): Json<UpdateTerminal>,
) -> ApiResult<serde_json::Value> {
    let terminal = visible_terminal(&app, &user, &id).await?;
    if request.shared.is_some() && terminal.owner != user.email {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("only {} can change who sees this terminal", terminal.owner),
        ));
    }
    if request.shared == Some(false) && !app.is_admin(&user.email) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "terminals of this workspace are shared with everyone".into(),
        ));
    }
    if let Some(title) = request.title {
        app.pty.rename(&id, &title).await?;
    }
    if let Some(shared) = request.shared {
        app.pty.share(&id, shared).await?;
    }
    Ok(Json(json!({})))
}

async fn kill_terminal(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> ApiResult<serde_json::Value> {
    visible_terminal(&app, &user, &id).await?;
    app.pty.kill(&id).await?;
    if let Some(chat) = &app.chat {
        chat.forget(&id);
    }
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
struct TerminalSize {
    cols: Option<u16>,
    rows: Option<u16>,
}

async fn terminal_ws(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(query): Query<TerminalSize>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    app.pty
        .get_visible(&user.email, &id)
        .await?
        .ok_or_else(not_found)?;
    let (cols, rows) = (query.cols.unwrap_or(120), query.rows.unwrap_or(32));
    Ok(
        ws.on_upgrade(move |socket| {
            crate::terminal::serve(app, user.email, id, socket, cols, rows)
        }),
    )
}

async fn set_buttons(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Json(buttons): Json<Vec<Button>>,
) -> ApiResult<Vec<Button>> {
    if !app.is_admin(&user.email) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "only admins can add commands".into(),
        ));
    }
    let saved = app
        .store
        .set_buttons(&user.email, buttons)
        .await
        .map_err(|e| bad_request(format!("{e:#}")))?;
    Ok(Json(saved))
}

#[derive(Serialize)]
struct PortInfo {
    #[serde(flatten)]
    listener: ports::Listener,
    /// Public forwarding URL, or null when port forwarding is not configured.
    url: Option<String>,
    /// Full command line of the listening process.
    cmdline: String,
    /// Its working directory (usually the project).
    cwd: String,
    /// The user's terminal it was started from, if any.
    terminal: Option<PortTerminal>,
}

#[derive(Serialize)]
struct PortTerminal {
    id: String,
    title: String,
}

async fn list_ports(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
) -> ApiResult<Vec<PortInfo>> {
    let terminals = app.pty.list_visible(&user.email).await?;
    let mut ports: Vec<PortInfo> = tokio::task::spawn_blocking(move || {
        ports::listeners()
            .into_iter()
            .map(|listener| {
                let (cmdline, cwd, terminal) = if listener.pid == 0 {
                    (String::new(), String::new(), None)
                } else {
                    // The environment survives a server that detaches from its
                    // shell; the process tree is the fallback (macOS).
                    let from_env = crate::procinfo::env_var(listener.pid, ptyd::TERMINAL_ENV)
                        .and_then(|id| terminals.iter().find(|terminal| terminal.id == id));
                    let terminal = from_env
                        .or_else(|| {
                            terminals.iter().find(|terminal| {
                                terminal.pid != 0
                                    && crate::procinfo::descends_from(listener.pid, terminal.pid)
                            })
                        })
                        .map(|terminal| PortTerminal {
                            id: terminal.id.clone(),
                            title: terminal.title.clone(),
                        });
                    (
                        crate::procinfo::cmdline(listener.pid).unwrap_or_default(),
                        crate::procinfo::cwd(listener.pid)
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        terminal,
                    )
                };
                PortInfo {
                    url: None,
                    listener,
                    cmdline,
                    cwd,
                    terminal,
                }
            })
            .collect()
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))?;
    ports.retain(|port_info| crate::proxy::port_allowed(&app, port_info.listener.port));
    for port_info in &mut ports {
        // A forwarding URL only exists when subdomain forwarding is configured.
        port_info.url = app
            .host_template
            .as_ref()
            .map(|template| format!("https://{}/", template.host_for(port_info.listener.port)));
    }
    Ok(Json(ports))
}

async fn fs_read(
    State(app): State<Arc<App>>,
    Query(query): Query<PathQuery>,
) -> ApiResult<files::TextFile> {
    let root = app.root.clone();
    Ok(Json(
        tokio::task::spawn_blocking(move || files::read_text(&root, &query.path))
            .await
            .map_err(anyhow::Error::from)??,
    ))
}

#[derive(Deserialize)]
struct WriteFile {
    path: String,
    content: String,
    /// Version read by the editor; omitted to overwrite unconditionally.
    version: Option<String>,
}

async fn fs_write(
    State(app): State<Arc<App>>,
    Json(request): Json<WriteFile>,
) -> ApiResult<serde_json::Value> {
    let root = app.root.clone();
    let version = tokio::task::spawn_blocking(move || {
        files::write_text(
            &root,
            &request.path,
            &request.content,
            request.version.as_deref(),
        )
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(json!({ "version": version })))
}

#[derive(Deserialize)]
struct CreateEntry {
    path: String,
    #[serde(default)]
    dir: bool,
}

async fn fs_create(
    State(app): State<Arc<App>>,
    Json(request): Json<CreateEntry>,
) -> ApiResult<serde_json::Value> {
    let path = files::create(&app.root, &request.path, request.dir)?;
    Ok(Json(json!({ "path": path })))
}

async fn fs_upload(
    State(app): State<Arc<App>>,
    Query(query): Query<transfer::UploadParams>,
    body: axum::body::Body,
) -> ApiResult<transfer::UploadResult> {
    Ok(Json(transfer::upload_chunk(&app.root, query, body).await?))
}

async fn fs_upload_abort(
    State(app): State<Arc<App>>,
    Query(query): Query<transfer::UploadParams>,
) -> ApiResult<serde_json::Value> {
    transfer::upload_abort(&app.root, &query).await?;
    Ok(Json(json!({})))
}

async fn fs_raw(
    State(app): State<Arc<App>>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    Ok(transfer::raw(&app.root, &query.path).await?)
}

async fn fs_download(
    State(app): State<Arc<App>>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    Ok(transfer::download(&app.root, &query.path).await?)
}

#[derive(Deserialize)]
struct Mkdirs {
    dir: String,
    /// "a/b/c", relative to `dir`.
    path: String,
}

async fn fs_mkdirs(
    State(app): State<Arc<App>>,
    Json(request): Json<Mkdirs>,
) -> ApiResult<serde_json::Value> {
    let dir = files::resolve(&app.root, &request.dir)?;
    let parts: Vec<&str> = request.path.split('/').filter(|s| !s.is_empty()).collect();
    let directory = transfer::ensure_dirs(&app.root, dir, &parts).await?;
    Ok(Json(json!({ "path": directory.to_string_lossy() })))
}

#[derive(Deserialize)]
struct RenameEntry {
    from: String,
    to: String,
}

async fn fs_rename(
    State(app): State<Arc<App>>,
    Json(request): Json<RenameEntry>,
) -> ApiResult<serde_json::Value> {
    let root = app.root.clone();
    let path =
        tokio::task::spawn_blocking(move || files::rename(&root, &request.from, &request.to))
            .await
            .map_err(anyhow::Error::from)??;
    Ok(Json(json!({ "path": path })))
}

async fn fs_delete(
    State(app): State<Arc<App>>,
    Json(request): Json<PathQuery>,
) -> ApiResult<serde_json::Value> {
    let root = app.root.clone();
    tokio::task::spawn_blocking(move || files::delete(&root, &request.path))
        .await
        .map_err(anyhow::Error::from)??;
    Ok(Json(json!({})))
}

/// At most this many content searches run at once, across all users: each
/// one can fan out to every CPU, so unbounded concurrency is a DoS.
static SEARCHES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// NDJSON stream of matches, file by file; ends with a `{"done":true}` line.
async fn search_text(
    State(app): State<Arc<App>>,
    Query(query): Query<search::TextQuery>,
) -> Result<Response, ApiError> {
    let dir = files::resolve(&app.root, &query.dir)?;
    let matcher = search::build_matcher(&query)?;
    let permit = SEARCHES.try_acquire().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many concurrent searches, try again".into(),
        )
    })?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
    tokio::task::spawn_blocking(move || {
        let _permit = permit; // released when the search ends
        search::search_text(dir, matcher, tx)
    });
    // Dropping the body (client aborted) closes the channel and stops the walk.
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|chunk| (Ok::<_, std::convert::Infallible>(chunk), rx))
    });
    let mut response = axum::body::Body::from_stream(stream).into_response();
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/x-ndjson"),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

#[derive(Deserialize)]
struct NameQuery {
    #[serde(default)]
    dir: String,
    #[serde(rename = "q")]
    text: String,
}

async fn search_files(
    State(app): State<Arc<App>>,
    Query(query): Query<NameQuery>,
) -> ApiResult<Vec<search::NameHit>> {
    let dir = files::resolve(&app.root, &query.dir)?;
    let hits = tokio::task::spawn_blocking(move || search::search_names(&dir, &query.text, 50))
        .await
        .map_err(anyhow::Error::from)?;
    Ok(Json(hits))
}

async fn chat_ws(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let terminal = visible_terminal(&app, &user, &id).await?;
    if terminal.acp {
        return Ok(ws.on_upgrade(move |socket| {
            acp::view::serve(app, user.email, id, terminal.cwd, terminal.acp_mode, socket)
        }));
    }
    if app.chat.is_none() || !terminal.agent {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "the conversation view is not enabled".into(),
        ));
    }
    Ok(ws.on_upgrade(move |socket| chat::view::serve(app, user.email, id, socket)))
}

async fn chat_media(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Path((id, media)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let terminal = visible_terminal(&app, &user, &id).await?;
    let found = if terminal.acp {
        Some(&app.acp)
            .filter(|acp| {
                acp.open(&id, &terminal.cwd, &terminal.acp_mode)
                    .contains_media(&media)
            })
            .and_then(|acp| acp.media().get(&media))
    } else {
        app.chat
            .as_ref()
            .filter(|_| terminal.agent)
            .filter(|chat| {
                chat.conversation(&id)
                    .is_some_and(|conversation| conversation.contains_media(&media))
            })
            .and_then(|chat| chat.media.get(&media))
    };
    let (mime, bytes) =
        found.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "picture not found".into()))?;
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox".to_string(),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
struct UploadQuery {
    #[serde(default)]
    name: String,
}

/// Stores a file the person attaches in the chat view and returns its path,
/// which is then typed into the terminal for the agent to read.
async fn chat_upload(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(query): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> ApiResult<serde_json::Value> {
    let terminal = visible_terminal(&app, &user, &id).await?;
    if !terminal.acp && (app.chat.is_none() || !terminal.agent) {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "the conversation view is not enabled for this terminal".into(),
        ));
    }
    let path = chat::view::save_upload(&app.data_dir, &id, &query.name, &body)
        .map_err(|e| bad_request(format!("{e:#}")))?;
    Ok(Json(json!({ "path": path })))
}
