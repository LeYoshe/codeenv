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
use crate::{acp::uploads, files, ports, ptyd, search, transfer};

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
        .route("/api/fs/download", get(fs_download))
        .route("/api/fs/raw", get(fs_raw))
        .route("/api/search/text", get(search_text))
        .route("/api/search/files", get(search_files))
        .route("/api/terminals", get(terminals).post(create_terminal))
        .route("/api/acp/sessions", get(past_sessions))
        .route(
            "/api/terminals/{id}",
            patch(update_terminal).delete(kill_terminal),
        )
        .route("/api/ws", get(live))
        .route("/api/terminals/{id}/media/{media}", get(chat_media))
        .route(
            "/api/terminals/{id}/upload",
            axum::routing::post(chat_upload)
                .layer(axum::extract::DefaultBodyLimit::max(uploads::MAX_UPLOAD)),
        )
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
    /// The commands this user may run, from the configuration.
    global_buttons: Vec<Button>,
    /// Admins may open a plain shell and keep a terminal private.
    admin: bool,
    /// Subdomain template for port forwarding, or null when it is disabled.
    port_host_template: Option<String>,
}

async fn me(State(app): State<Arc<App>>, Extension(user): Extension<User>) -> ApiResult<UserInfo> {
    let admin = app.is_admin(&user.email);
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
        admin,
        port_host_template: app.host_template.as_ref().map(|t| t.template()),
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

/// The one WebSocket of a page: see `mux.rs`.
async fn live(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| crate::mux::serve(app, user.email, socket))
}

async fn terminals(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
) -> ApiResult<Vec<serde_json::Value>> {
    Ok(Json(
        app.pty
            .list_visible(&user.email)
            .await?
            .iter()
            .map(ptyd::TerminalInfo::public_info)
            .collect(),
    ))
}

#[derive(Deserialize)]
struct PastQuery {
    /// Id of the command, which must be one that speaks ACP.
    command: String,
    #[serde(default)]
    cwd: String,
}

#[derive(Serialize)]
struct PastSession {
    #[serde(flatten)]
    past: acp::past::Past,
    /// A session here holds this conversation now: it can be copied, not taken up.
    held: bool,
    /// The name of that session, when the person can see it.
    held_by: Option<String>,
}

#[derive(Serialize)]
struct PastSessions {
    sessions: Vec<PastSession>,
    /// Why there is no list, when the agent could not give one.
    error: Option<String>,
}

/// The earlier conversations of an agent, for starting a session from one.
async fn past_sessions(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Query(query): Query<PastQuery>,
) -> ApiResult<PastSessions> {
    let button = find_button(&app, &user, &query.command).await?;
    if button.mode != Mode::Acp {
        return Err(bad_request("this command does not speak ACP"));
    }
    let folder = if button.anywhere {
        &query.cwd
    } else {
        &button.cwd
    };
    let cwd = files::terminal_cwd(&app.root, &app.home, folder)
        .map_err(|e| bad_request(format!("{e:#}")))?;
    // A few agents may start at once, not as many as people can ask for.
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _slot = SLOTS
        .acquire()
        .await
        .map_err(|e| bad_request(e.to_string()))?;
    let command = button.command.replace("{name}", &shell_quote("session"));
    let asked = acp::past::list(
        app.pty.shell(),
        &command,
        &cwd,
        &user.email,
        env!("CARGO_PKG_VERSION"),
    )
    .await;
    let (found, error) = match asked {
        Ok(found) => (found, None),
        Err(e) => (Vec::new(), Some(format!("{e:#}"))),
    };
    let held = app.acp.held_conversations();
    let visible: std::collections::HashMap<String, String> = app
        .pty
        .list_visible(&user.email)
        .await?
        .into_iter()
        .map(|terminal| (terminal.id, terminal.title))
        .collect();
    let sessions = found
        .into_iter()
        .map(|past| {
            let holder = held.get(&past.id);
            PastSession {
                held: holder.is_some(),
                held_by: holder.and_then(|terminal| visible.get(terminal).cloned()),
                past,
            }
        })
        .collect();
    Ok(Json(PastSessions { sessions, error }))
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
    /// An agent session can take up an earlier conversation of the agent.
    #[serde(default)]
    resume: Option<ResumeRequest>,
}

#[derive(Deserialize)]
struct ResumeRequest {
    /// The agent's own id of the conversation, as `GET /api/acp/sessions` lists it.
    session: String,
    /// A copy to continue from, which leaves the conversation as it is.
    #[serde(default)]
    fork: bool,
}

/// The command a user asked to run. Users never send command text: only a
/// command from the configuration runs.
async fn find_button(app: &App, user: &User, id: &str) -> Result<Button, ApiError> {
    match app.config.buttons.iter().find(|button| button.id == id) {
        Some(button) if app.is_admin(&user.email) || !button.admin => Ok(button.clone()),
        Some(_) => Err(ApiError(
            StatusCode::FORBIDDEN,
            "this command is for admins".into(),
        )),
        None => Err(ApiError(StatusCode::NOT_FOUND, "no such command".into())),
    }
}

/// Single-quoted for a POSIX shell.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

async fn create_terminal(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Json(request): Json<CreateTerminal>,
) -> ApiResult<serde_json::Value> {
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
    let (command, mode, wanted) = match &button {
        Some(button) => (
            Some(button.command.replace("{name}", &shell_quote(&title))),
            button.mode,
            acp::Wanted {
                mode: button.acp_mode.clone(),
                mode_locked: button.acp_mode_locked,
                model: button.acp_model.clone(),
                effort: button.acp_effort.clone(),
                open: acp::state::Opening::New,
                mcp: button
                    .mcp
                    .iter()
                    .map(crate::config::McpServer::to_acp)
                    .collect(),
                providers: button
                    .providers
                    .iter()
                    .map(crate::config::Provider::to_acp)
                    .collect(),
            },
        ),
        None => (None, Mode::Terminal, acp::Wanted::default()),
    };
    // Checking a held conversation and registering its new session must be
    // atomic, as must checking the session count and creating a session.
    static CREATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _creation = CREATE_LOCK.lock().await;
    let acp = mode == Mode::Acp;
    // An earlier conversation of the agent: taken up, or copied when another
    // session here holds it (two sessions would write to the same one).
    let mut wanted = wanted;
    if let Some(resume) = &request.resume {
        if !acp {
            return Err(bad_request(
                "only a session with an agent can take up a conversation",
            ));
        }
        if !acp::state::valid_session_id(&resume.session) {
            return Err(bad_request("not a conversation of the agent"));
        }
        if !resume.fork && app.acp.held_conversations().contains_key(&resume.session) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "this conversation is open in another session: fork it instead".into(),
            ));
        }
        wanted.open = if resume.fork {
            acp::state::Opening::Fork(resume.session.clone())
        } else {
            acp::state::Opening::Resume(resume.session.clone())
        };
    }
    let acp_open = wanted.open.encode();
    let acp_mcp = serde_json::to_string(&wanted.mcp).unwrap_or_default();
    let acp_providers = serde_json::to_string(&wanted.providers).unwrap_or_default();
    if app.pty.count_owned(&user.email).await? >= app.config.max_terminals {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "limit of {} sessions reached; end some before starting more",
                app.config.max_terminals
            ),
        ));
    }
    // Terminals are shared unless the user is allowed to keep them private.
    let shared = request.shared || !app.is_admin(&user.email);
    let id = app
        .pty
        .create(NewTerminal {
            owner: &user.email,
            title: &title,
            cwd: &cwd,
            command: command.as_deref(),
            shared,
            acp,
            acp_mode: &wanted.mode,
            acp_model: &wanted.model,
            acp_effort: &wanted.effort,
            acp_open: &acp_open,
            acp_mcp: &acp_mcp,
            acp_providers: &acp_providers,
            button: button.as_ref().map_or("", |button| button.name.as_str()),
        })
        .await?;
    if acp {
        // Follow the session from its first record: the opening exchange
        // with the agent starts now.
        app.acp.open(&id, &cwd.to_string_lossy(), wanted);
    }
    let info = app
        .pty
        .get_visible(&user.email, &id)
        .await?
        .ok_or_else(not_found)?;
    Ok(Json(info.public_info()))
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
    Ok(Json(json!({})))
}

#[derive(Serialize)]
pub struct PortInfo {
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
    Ok(Json(ports_for(&app, &user.email).await?))
}

/// The listening ports the configuration allows, with the terminals of `user`
/// they were started from.
pub async fn ports_for(app: &App, user: &str) -> anyhow::Result<Vec<PortInfo>> {
    let terminals = app.pty.list_visible(user).await?;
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
    .await?;
    ports.retain(|port_info| crate::proxy::port_allowed(app, port_info.listener.port));
    for port_info in &mut ports {
        // A forwarding URL only exists when subdomain forwarding is configured.
        port_info.url = app
            .host_template
            .as_ref()
            .map(|template| format!("https://{}/", template.host_for(port_info.listener.port)));
    }
    Ok(ports)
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

async fn chat_media(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Path((id, media)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let terminal = visible_terminal(&app, &user, &id).await?;
    let found = if terminal.acp
        && app
            .acp
            .open(
                &id,
                &terminal.cwd,
                acp::Wanted::of(&terminal, &app.config.buttons),
            )
            .contains_media(&media)
    {
        app.acp.media().get(&media)
    } else {
        None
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

/// Stores a file the person attaches to a message and returns its path, for the
/// agent to read.
async fn chat_upload(
    State(app): State<Arc<App>>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(query): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> ApiResult<serde_json::Value> {
    let terminal = visible_terminal(&app, &user, &id).await?;
    if !terminal.acp {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "this session has no conversation".into(),
        ));
    }
    let path = uploads::save_upload(&app.data_dir, &id, &query.name, &body)
        .map_err(|e| bad_request(format!("{e:#}")))?;
    Ok(Json(json!({ "path": path })))
}
