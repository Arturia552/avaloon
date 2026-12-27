use crate::{
    files,
    handoff::PeerTransport,
    process, remote_storage, repo, retro,
    state::{State, field},
};
use anyhow::{Context, Result};
use futures_util::future::BoxFuture;
use nsh_core::{
    element::{JsHost, JsIn, JsOwned, PropError, TsTypes},
    prelude::*,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
use tokio::sync::broadcast::error::RecvError;

static SERVICE: OnceLock<Arc<State>> = OnceLock::new();
static INIT: Mutex<()> = Mutex::new(());
static HEADLESS_STATE_DIR: OnceLock<tempfile::TempDir> = OnceLock::new();

/// Production [`PeerTransport`] backed by `gateway::PeerPool` (`peer_rpc`, `peer_upload_binary`,
/// `request_route`, and `online_owner_peers`).
#[derive(Debug, Default, Clone, Copy)]
pub struct GatewayPeerTransport;

impl PeerTransport for GatewayPeerTransport {
    fn peer_rpc(&self, st: &State, peer_id: &str, route: &str, body: Value) -> Result<Value> {
        crate::gateway::peer_rpc_for(st, peer_id, route, body)
    }

    fn peer_rpc_async<'a>(
        &'a self,
        st: &'a State,
        peer_id: &'a str,
        route: &'a str,
        body: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(crate::gateway::peer_rpc_for_async(st, peer_id, route, body))
    }

    fn peer_upload(
        &self,
        st: &State,
        peer_id: &str,
        route: &str,
        meta: Value,
        bytes: Vec<u8>,
    ) -> Result<Value> {
        crate::gateway::peer_upload_binary_for(st, peer_id, route, meta, bytes)
    }

    fn peer_upload_async<'a>(
        &'a self,
        st: &'a State,
        peer_id: &'a str,
        route: &'a str,
        meta: Value,
        bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(crate::gateway::peer_upload_binary_for_async(
            st, peer_id, route, meta, bytes,
        ))
    }

    fn gateway_route(&self, st: &State, route: &str, body: Value) -> Result<Value> {
        crate::gateway::request_route_for(st, route, body)
    }

    fn gateway_route_async<'a>(
        &'a self,
        st: &'a State,
        route: &'a str,
        body: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(crate::gateway::request_route_for_async(st, route, body))
    }

    fn online_owner_peers(&self, st: &State) -> Vec<Value> {
        crate::gateway::online_owner_peers(st)
    }
}

fn terminal_recv_to_value(
    event: std::result::Result<crate::terminal::TerminalEvent, RecvError>,
) -> Option<Value> {
    match event {
        Ok(evt) => serde_json::to_value(&evt).ok(),
        Err(RecvError::Lagged(_)) => serde_json::to_value(crate::terminal::TerminalEvent::Resync {
            root: "*".into(),
            generation: 0,
            peer_id: None,
        })
        .ok(),
        Err(RecvError::Closed) => None,
    }
}

fn register_current_host_runtime() {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        process::register_host_runtime(handle);
    }
}

fn service(dir: Option<PathBuf>, cache: Option<PathBuf>) -> Result<Arc<State>> {
    if let Some(s) = SERVICE.get() {
        s.configure_nsh_dirs(dir, cache);
        return Ok(s.clone());
    }
    let _guard = INIT.lock().expect("initialization lock poisoned");
    if let Some(s) = SERVICE.get() {
        s.configure_nsh_dirs(dir, cache);
        return Ok(s.clone());
    }
    let nsh_dir = dir.clone();
    let path = match std::env::var_os("WORKBENCH_STATE")
        .map(PathBuf::from)
        .or(dir)
    {
        Some(p) => p,
        None => {
            let tmp = HEADLESS_STATE_DIR
                .get_or_init(|| tempfile::tempdir().expect("headless state tempdir"));
            tmp.path().to_path_buf()
        }
    };
    let s = State::open(&path)?;
    s.configure_nsh_dirs(nsh_dir, cache);
    s.set_peer_transport(Arc::new(GatewayPeerTransport));
    register_current_host_runtime();
    crate::gateway::start(s.clone());
    let _ = SERVICE.set(s.clone());
    Ok(s)
}

pub(crate) fn shutdown_state(st: &State) {
    crate::gateway::shutdown();
    st.cancel_all_pets();
    st.auth.shutdown();
    st.watchdog.shutdown();
    st.board_mcp.shutdown();
    st.app_servers.close_all();
    st.acp_servers.close_all();
    st.terminals.close_all();
}

pub(crate) fn shutdown() {
    let _guard = INIT.lock().expect("initialization lock poisoned");
    if let Some(st) = SERVICE.get() {
        shutdown_state(st);
    } else {
        crate::gateway::shutdown();
    }
}
#[derive(Clone, Copy)]
enum SystemProbe {
    Codex,
    Git,
    Antigravity,
}

fn system_info(st: &Arc<State>) -> Value {
    system_info_with(st, |target| match target {
        SystemProbe::Codex => st.agent.command(process::Cli::Codex),
        SystemProbe::Git => std::process::Command::new("git"),
        SystemProbe::Antigravity => st.agent.command(process::Cli::Antigravity),
    })
}

fn system_info_with(
    st: &Arc<State>,
    command: impl Fn(SystemProbe) -> std::process::Command + Sync,
) -> Value {
    let probe = |target: SystemProbe, args: &[&str]| {
        process::probe_command(command(target), args).unwrap_or_default()
    };
    let (codex, git, antigravity) = std::thread::scope(|scope| {
        let codex = scope.spawn(|| {
            let version = probe(SystemProbe::Codex, &["--version"]);
            if version.trim().is_empty() {
                return (version, false, None);
            }
            let (ready, account) =
                crate::auth::probe_codex_account_sync(st, command(SystemProbe::Codex));
            (version, ready, account)
        });
        let git = scope.spawn(|| probe(SystemProbe::Git, &["--version"]));
        let antigravity = scope.spawn(|| {
            let (version, ready, output) =
                process::probe_antigravity_status(|| command(SystemProbe::Antigravity));
            let account = if ready {
                output
                    .as_deref()
                    .and_then(crate::auth::parse_agy_account_status)
            } else {
                None
            };
            (version, ready, account)
        });
        (
            codex.join().unwrap_or_default(),
            git.join().unwrap_or_default(),
            antigravity.join().unwrap_or_default(),
        )
    });
    let agy_version = antigravity.0.trim();
    let mut antigravity_obj = json!({
        "ready": antigravity.1,
        "version": agy_version,
        "minVersion": process::antigravity::MIN_CLI_VERSION,
    });
    if let Some(supported) = process::antigravity::is_version_supported(agy_version) {
        antigravity_obj["versionSupported"] = json!(supported);
    }
    if let Some(account) = antigravity.2
        && let Ok(value) = serde_json::to_value(account)
    {
        antigravity_obj["account"] = value;
    }
    let mut codex_obj = json!({
        "ready": codex.1,
        "version": codex.0.trim(),
    });
    if let Some(account) = codex.2
        && let Ok(value) = serde_json::to_value(account)
    {
        codex_obj["account"] = value;
    }
    json!({"release":env!("CARGO_PKG_VERSION"),"schema":crate::state::SCHEMA,
        "git":git,
        "antigravity":antigravity_obj,
        "codex":codex_obj,"state":st.dir,"active":st.active()})
}

pub(crate) fn optional_agent_options_root(body: &Value) -> Result<Option<&str>> {
    match body.get("root") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(root)) => Ok((!root.trim().is_empty()).then_some(root.as_str())),
        Some(_) => anyhow::bail!("字段 root 无效"),
    }
}

fn agent_options_dir<'a>(st: &'a State, body: &'a Value) -> Result<&'a Path> {
    Ok(optional_agent_options_root(body)?
        .map(Path::new)
        .unwrap_or(&st.dir))
}

pub(crate) fn dispatch(
    st: &Arc<State>,
    route: &str,
    body: &Value,
    device: Option<&str>,
) -> Result<Value> {
    dispatch_with_conn(st, route, body, device, None)
}

pub(crate) fn dispatch_with_conn(
    st: &Arc<State>,
    route: &str,
    body: &Value,
    device: Option<&str>,
    conn_id: Option<&str>,
) -> Result<Value> {
    match route {
        "/sessions/search" => st.read_snapshot(|db| repo::session_search::query(db, body, None)),
        "/projects" | "/projects/migrate" | "/projects/remove" => {
            remote_storage::projects(st, route, body)
        }
        "/attachments/upload" => crate::uploads::upload(st, device.context("缺少设备身份")?, body),
        "/attachments/cancel" => crate::uploads::discard(st, device.context("缺少设备身份")?, body),
        "/system" => Ok(system_info(st)),
        "/agent-options" => {
            let dir = agent_options_dir(st, body)?;
            match field(body, "provider")? {
                "codex" => st.agent.codex_options(dir, body["forceRefresh"] == true),
                "antigravity" => Ok(json!(st.agent.agy_options(
                    dir,
                    body["model"].as_str().filter(|m| *m != "default"),
                    body["forceRefresh"] == true,
                )?)),
                provider => anyhow::bail!("不支持查询 {provider} 的模型目录"),
            }
        }
        "/quota" => crate::quota::request(st, body),
        route if crate::auth::is_route(route) => crate::auth::request(st, route, body, device),
        route if repo::predict::is_route(route) => repo::predict::request(st, route, body),
        route if repo::pet::is_route(route) => repo::pet::request(st, route, body),
        route if repo::memory_routes::is_route(route) => {
            repo::memory_routes::handle_route(st, route, body)
        }
        route if repo::canvas::is_route(route) => repo::canvas::handle_route(st, route, body),
        "/source/question" => {
            let question = field(body, "question")?;
            let reference = field(&body["reference"], "text")?;
            Ok(json!({"answer": st.agent.answer_source_question(question, reference)?}))
        }
        "/source/read" => repo::source_read(st, body, device),
        "/source/write" => repo::source_write(st, body, device),
        "/skills" => {
            let dir = body["root"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(Path::new)
                .unwrap_or(&st.dir);
            Ok(json!(
                files::skills_for_state(Some(st), dir, body["refresh"] == true)?
                    .iter()
                    .map(|s| {
                        let mut entry = json!({"name": s["name"], "description": s["description"]});
                        if let Some(workflows) = s.get("workflows") {
                            entry["workflows"] = workflows.clone();
                        }
                        entry
                    })
                    .collect::<Vec<_>>()
            ))
        }
        "/files/list" => {
            let root = Path::new(field(body, "root")?);
            let rel = Path::new(body["path"].as_str().unwrap_or(""));
            files::list_directory_json(root, rel)
        }
        "/files/read" => {
            let root = Path::new(field(body, "root")?);
            let rel = Path::new(field(body, "path")?);
            files::read_file_json(root, rel)
        }
        "/peers/overview" => Ok(json!({
            "peers": crate::gateway::peers_overview(st, body["root"].as_str()),
        })),
        route if route.starts_with("/review/") => {
            repo::review::handle_route(st, route, body, device)
        }
        route if route.starts_with("/handoff/") => {
            crate::handoff::handle_route(st, route, body, device)
        }
        route if route.starts_with("/terminal/") => {
            crate::terminal::handle_route(st, route, body, conn_id)
        }
        route if route.starts_with("/retrospective") => retro::request(st, route, body),
        route if route.starts_with("/attachments") => files::attachment(st, route, body),
        _ => repo::request_for(st, route, body, device),
    }
}

/// Dispatches an inbound binary RPC upload (`/attachments/upload`, `/handoff/*`).
///
/// # Errors
/// Returns an error if the route is unsupported or payload validation fails.
pub fn dispatch_binary(
    st: &Arc<State>,
    route: &str,
    meta: &Value,
    bytes: Vec<u8>,
    device: Option<&str>,
) -> Result<Value> {
    match route {
        "/attachments/upload" => {
            let dev = device
                .or_else(|| meta["_device"].as_str())
                .context("缺少设备身份")?;
            let name = field(meta, "name")?;
            let mime = match meta.get("mime") {
                None | Some(Value::Null) => "",
                Some(v) => v.as_str().context("附件类型无效")?,
            };
            crate::uploads::upload_bytes(st, dev, name, mime, bytes)
        }
        r if r.starts_with("/handoff/") => crate::handoff::handle_binary_upload(st, r, meta, bytes),
        _ => anyhow::bail!("不支持的二进制请求路由 {route}"),
    }
}

fn error_code(code: &str, e: impl std::fmt::Display) -> JsError {
    JsError::Error(e.to_string()).with_code(code)
}

fn io_err_code(err: &std::io::Error) -> Option<&'static str> {
    match err.kind() {
        std::io::ErrorKind::NotFound => Some("ENOENT"),
        std::io::ErrorKind::PermissionDenied => Some("EACCES"),
        std::io::ErrorKind::AlreadyExists => Some("EEXIST"),
        std::io::ErrorKind::InvalidInput => Some("EINVAL"),
        std::io::ErrorKind::TimedOut => Some("ETIMEDOUT"),
        std::io::ErrorKind::WouldBlock => Some("EAGAIN"),
        std::io::ErrorKind::BrokenPipe => Some("EPIPE"),
        std::io::ErrorKind::ConnectionRefused => Some("ECONNREFUSED"),
        std::io::ErrorKind::ConnectionReset => Some("ECONNRESET"),
        _ => None,
    }
}

fn classify_error_code(msg: &str) -> Option<&'static str> {
    if msg.contains(crate::project::DELIVERY_CONFLICT_CODE) {
        Some(crate::project::DELIVERY_CONFLICT_CODE)
    } else if msg.contains("连接已断开")
        || msg.contains("连接已切换")
        || msg.contains("网络已断开")
        || msg.contains("连接已结束")
        || msg.contains("已离线")
        || msg.contains("候选运行已结束")
    {
        Some("ERR_SESSION_CLOSED")
    } else if msg.contains("离线只读") || msg.contains("未缓存") {
        Some("ERR_OFFLINE_UNCACHED")
    } else if msg.contains("公钥已更改") || msg.contains("公钥指纹") {
        Some("ERR_HOST_KEY_MISMATCH")
    } else if msg.contains("尚未授权")
        || msg.contains("未授权")
        || msg.contains("仅限本机操作")
        || msg.contains("需通过授权网关")
        || msg.contains("无权")
        || msg.contains("拒绝")
        || msg.contains("缺少设备身份")
    {
        Some("ERR_NOT_AUTHORIZED")
    } else if msg.contains("正忙") || msg.contains("正被占用") {
        Some("ERR_BUSY")
    } else if msg.contains("缺少字段")
        || msg.contains("无效")
        || msg.contains("不支持")
        || msg.contains("不能超过")
        || msg.contains("超过 ")
    {
        Some("ERR_INVALID_ARGUMENT")
    } else {
        None
    }
}

fn error(e: impl std::fmt::Display) -> JsError {
    let msg = e.to_string();
    match classify_error_code(&msg) {
        Some(code) => JsError::Error(msg).with_code(code),
        None => JsError::Error(msg),
    }
}

fn anyhow_error(e: anyhow::Error) -> JsError {
    let msg = e.to_string();
    for cause in e.chain() {
        if cause.is::<crate::project::DeliveryConflictError>() {
            return JsError::Error(msg).with_code(crate::project::DELIVERY_CONFLICT_CODE);
        }
    }
    if let Some(code) = classify_error_code(&msg) {
        return JsError::Error(msg).with_code(code);
    }
    for cause in e.chain() {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>()
            && let Some(code) = io_err_code(io_err)
        {
            return JsError::Error(msg).with_code(code);
        }
        if cause.is::<serde_json::Error>() {
            return JsError::Error(msg).with_code("ERR_INVALID_ARGUMENT");
        }
    }
    JsError::Error(msg)
}

async fn bridge_state() -> Result<Arc<State>, JsError> {
    let dir = data_dir();
    let cache = nsh_core::cache_dir();
    if let Some(st) = SERVICE.get() {
        st.configure_nsh_dirs(dir, cache);
        register_current_host_runtime();
        return Ok(st.clone());
    }
    register_current_host_runtime();
    blocking(move || service(dir, cache))
        .await
        .map_err(error)?
        .map_err(anyhow_error)
}

fn normalize_payload(payload: Value) -> Value {
    if payload.is_null() {
        json!({})
    } else {
        payload
    }
}

fn stop_candidate_value(body: &Value) -> Result<Value, JsError> {
    let st = SERVICE
        .get()
        .ok_or_else(|| error_code("ERR_SESSION_CLOSED", "候选运行已结束"))?;
    repo::stop_candidate(st, body).map_err(anyhow_error)
}

fn resolve_local_open_target(
    st: &State,
    body: &Value,
) -> Result<(PathBuf, files::LocalOpenAction)> {
    anyhow::ensure!(body.is_object(), "请求格式无效");
    let raw_path = field(body, "path")?;
    let root = files::optional_non_empty_str(body, "root")?;
    let requirement = files::optional_non_empty_str(body, "requirement")?;
    let target = files::resolve_local_path(st, raw_path, root, requirement)?;
    let action = files::classify_local_open_path(&target)?;
    Ok((target, action))
}

async fn open_local_path_value(payload: Value) -> Result<Value, JsError> {
    let body = normalize_payload(payload);
    let st = bridge_state().await?;
    let (target, action) = blocking(move || resolve_local_open_target(&st, &body))
        .await
        .map_err(error)?
        .map_err(anyhow_error)?;
    match action {
        files::LocalOpenAction::Open => {
            open_path(target.clone())
                .await
                .map_err(|e| error(format!("打开本地路径失败: {e}")))?;
        }
        files::LocalOpenAction::Reveal => {
            if let Err(reveal_err) = reveal_path(target.clone()).await {
                if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
                    open_path(parent.to_path_buf()).await.map_err(|e| {
                        error(format!(
                            "定位本地路径失败: {reveal_err}; 打开父目录失败: {e}"
                        ))
                    })?;
                } else {
                    return Err(error(format!("定位本地路径失败: {reveal_err}")));
                }
            }
        }
    }
    Ok(json!({
        "mode": action.mode_str(),
        "path": target.to_string_lossy(),
    }))
}

fn dispatch_local(st: &Arc<State>, path: &str, body: &Value) -> Result<Value> {
    #[cfg(windows)]
    match path {
        "/windows-update/check" => return crate::windows_update::check(body),
        "/windows-update/prepare" => {
            crate::windows_update::prepare(body)?;
            return Ok(Value::Null);
        }
        "/windows-update/install" => {
            crate::windows_update::install(body)?;
            return Ok(Value::Null);
        }
        _ => {}
    }
    dispatch(st, path, body, None)
}

async fn value_request(st: Arc<State>, path: String, mut body: Value) -> Result<Value, JsError> {
    if path == "/quota" {
        return crate::quota::request_async(&st, &body)
            .await
            .map_err(anyhow_error);
    }
    if crate::auth::is_route(&path) {
        return crate::auth::request_async(&st, &path, &body, None)
            .await
            .map_err(anyhow_error);
    }
    if repo::predict::is_route(&path) {
        return repo::predict::request_async(&st, &path, &body)
            .await
            .map_err(anyhow_error);
    }
    if repo::pet::is_route(&path) {
        return repo::pet::request_async(&st, &path, &body)
            .await
            .map_err(anyhow_error);
    }
    if path.starts_with("/remote/") || path.starts_with("/peers/") {
        let transport = st.peer_transport();
        let value = if path == "/peers/rpc" {
            let (peer_id, route, inner_body) =
                crate::gateway::peer_rpc_params(&mut body).map_err(anyhow_error)?;
            transport
                .peer_rpc_async(&st, peer_id, route, inner_body)
                .await
        } else {
            transport.gateway_route_async(&st, &path, body).await
        };
        return value.map_err(anyhow_error);
    }
    if path == "/handoff/transfer" {
        return crate::handoff::transfer_session_async(&st, &body)
            .await
            .map_err(anyhow_error);
    }
    blocking(move || dispatch_local(&st, &path, &body))
        .await
        .map_err(error)?
        .map_err(anyhow_error)
}

async fn json_request(st: Arc<State>, path: String, payload: String) -> Result<String, JsError> {
    if path == "/quota"
        || crate::auth::is_route(&path)
        || repo::predict::is_route(&path)
        || repo::pet::is_route(&path)
    {
        let body =
            serde_json::from_str(&payload).map_err(|e| error_code("ERR_INVALID_ARGUMENT", e))?;
        drop(payload);
        let value = value_request(st, path, body).await?;
        return serde_json::to_string(&value).map_err(error);
    }
    if path.starts_with("/remote/") || path.starts_with("/peers/") {
        let body =
            serde_json::from_str(&payload).map_err(|e| error_code("ERR_INVALID_ARGUMENT", e))?;
        drop(payload);
        let value = value_request(st, path, body).await?;
        return serde_json::to_string(&value).map_err(error);
    }
    if path == "/handoff/transfer" {
        let body =
            serde_json::from_str(&payload).map_err(|e| error_code("ERR_INVALID_ARGUMENT", e))?;
        drop(payload);
        let value = value_request(st, path, body).await?;
        return serde_json::to_string(&value).map_err(error);
    }
    blocking(move || -> Result<String> {
        let body = serde_json::from_str(&payload)?;
        let value = dispatch_local(&st, &path, &body)?;
        Ok(serde_json::to_string(&value)?)
    })
    .await
    .map_err(error)?
    .map_err(anyhow_error)
}

/// Named desktop service operation dispatched by [`Workbench::request_value`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PropEnum)]
pub enum Operation {
    /// Lists available `$skill` definitions for a repository or user directory.
    Skills,
    /// Lists or modifies registered repository roots.
    Projects,
    /// Migrates legacy project metadata into the local database.
    ProjectsMigrate,
    /// Removes a repository root from the project list.
    ProjectsRemove,
    /// Opens a repository and returns its initial view snapshot.
    RepoOpen,
    /// Reads the current snapshot or incremental delta for an open repository.
    RepoSnapshot,
    /// Dispatches a repository coordinator command.
    RepoCommand,
    /// Requests cancellation of the currently running candidate job.
    RepoStopCandidate,
    /// Answers an ad-hoc question grounded in a selected source code reference.
    SourceQuestion,
    /// Saves pasted image data as a temporary attachment.
    PasteImage,
    /// Captures and saves an image from the native clipboard.
    ClipboardImage,
    /// Loads a preview image or thumbnail for a staged attachment.
    ImagePreview,
    /// Validates whether attachment paths remain readable on disk.
    CheckAttachments,
    /// Reads saved retrospective data for a repository.
    Retrospective,
    /// Returns current remote gateway status, pairing state, and devices.
    RemoteStatus,
    /// Updates remote gateway configuration (relay URL, name, enabled flag).
    RemoteConfigure,
    /// Toggles background sleep-prevention settings for the remote gateway.
    RemoteBackground,
    /// Starts a new pairing invitation and QR/short-code session.
    RemotePair,
    /// Cancels an active pairing invitation.
    RemoteCancel,
    /// Approves a pending remote device pairing request.
    RemoteApprove,
    /// Rejects a pending remote device pairing request.
    RemoteReject,
    /// Revokes authorization for a paired remote device.
    RemoteRevoke,
    /// Probes local CLI tool versions, readiness, and host state metadata.
    System,
}
impl Operation {
    pub(crate) fn route(self) -> &'static str {
        match self {
            Self::Skills => "/skills",
            Self::Projects => "/projects",
            Self::ProjectsMigrate => "/projects/migrate",
            Self::ProjectsRemove => "/projects/remove",
            Self::RepoOpen => "/open",
            Self::RepoSnapshot => "/snapshot",
            Self::RepoCommand | Self::RepoStopCandidate => "/coordinator",
            Self::SourceQuestion => "/source/question",
            Self::PasteImage => "/attachments/paste",
            Self::ClipboardImage => "/attachments/paste-clipboard",
            Self::ImagePreview => "/attachments/preview",
            Self::CheckAttachments => "/attachments/check",
            Self::Retrospective => "/retrospective",
            Self::RemoteStatus => "/remote/status",
            Self::RemoteConfigure => "/remote/configure",
            Self::RemoteBackground => "/remote/background",
            Self::RemotePair => "/remote/pair",
            Self::RemoteCancel => "/remote/cancel",
            Self::RemoteApprove => "/remote/approve",
            Self::RemoteReject => "/remote/reject",
            Self::RemoteRevoke => "/remote/revoke",
            Self::System => "/system",
        }
    }
}
/// Live taskbar progress for the currently executing repository sessions.
#[derive(Debug, Clone, Default, JsObject)]
#[non_exhaustive]
pub struct Activity {
    /// Number of currently running agent, preparation, verification, or preview jobs.
    pub active: u32,
    /// Number of tasks in `artifact_ready` state across tracked sessions.
    pub completed: u32,
    /// Total enabled tasks across tracked sessions.
    pub total: u32,
    /// Whether any tracked task is currently in `failed` state.
    pub failed: bool,
}

/// A picker or clipboard object URL resolved in its originating VM. Cloning `ImageData` shares its bytes.
#[derive(Debug, Clone)]
pub struct PickedBlob {
    url: String,
    bytes: Option<nsh_core::ImageData>,
}

impl JsValue for PickedBlob {
    fn ts_type(types: &mut TsTypes) -> String {
        String::ts_type(types)
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        let url = String::from_js(value)?;
        let bytes = value.host().image_blob(&url).map(|(_, bytes)| bytes);
        Ok(Self { url, bytes })
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        self.url.to_js(host)
    }
}

fn save_picked_image_with(
    blob: PickedBlob,
    max_dimension: u32,
    open_state: impl FnOnce() -> Result<Arc<State>>,
) -> Result<Option<Value>> {
    let Some(bytes) = blob.bytes else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let st = open_state()?;
    files::save_bytes(&st, &bytes, max_dimension).map(Some)
}

fn picked_image_thumbnail_sync(
    blob: PickedBlob,
    max_dimension: u32,
) -> Option<files::ImageThumbnail> {
    let bytes = blob.bytes?;
    if bytes.is_empty() {
        return None;
    }
    files::image_thumbnail(&bytes, max_dimension)
}

fn collect_change(pending: &mut BTreeSet<String>, topic: String) {
    // A local wildcard refreshes the peer list, but not the peers' subscriptions.
    if topic == "*" {
        pending.retain(|queued| queued.starts_with("peer:"));
    } else if !topic.starts_with("peer:") && pending.contains("*") {
        return;
    }
    pending.insert(topic);
}

/// In-process commands, change notifications and native dialogs.
#[module]
pub struct Workbench;

#[module]
impl Workbench {
    /// Starts without a window when the Windows login item requested the tray.
    pub fn tray_launch() -> bool {
        std::env::args_os()
            .skip(1)
            .any(|arg| arg == "--workbench-tray")
    }

    /// Marks the login entry created by Application.setLaunchAtLogin.
    pub fn mark_login_launch() -> Result<(), JsError> {
        // Workaround for NSH upstream limitation: Application.setLaunchAtLogin does not accept
        // custom launch arguments, so we append `--workbench-tray` to the HKCU Run value directly.
        // TODO(longbridge/nsh): remove once setLaunchAtLogin supports passing launch arguments.
        #[cfg(windows)]
        {
            use winreg::{
                RegKey,
                enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE},
            };
            let key = RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey_with_flags(
                    r"Software\Microsoft\Windows\CurrentVersion\Run",
                    KEY_READ | KEY_SET_VALUE,
                )
                .map_err(JsError::from)?;
            let id = "dev.workbench.agent";
            let registered: String = key.get_value(id).map_err(JsError::from)?;
            let exe = nsh_core::restart::program_path().map_err(JsError::from)?;
            let expected = format!("\"{}\"", exe.display());
            let tray = format!("{expected} --workbench-tray");
            if registered != tray {
                if registered != expected || tray.encode_utf16().count() > 260 {
                    return Err(error_code(
                        "ERR_STORAGE_UNAVAILABLE",
                        "无法为当前安装设置托盘启动参数",
                    ));
                }
                key.set_value(id, &tray).map_err(JsError::from)?;
            }
        }
        Ok(())
    }

    /// @deprecated Use `requestValue` instead.
    ///
    /// Executes a command with a JSON snapshot as its payload.
    pub async fn request(operation: Operation, payload: String) -> Result<String, JsError> {
        if operation == Operation::RepoStopCandidate {
            let b: Value = serde_json::from_str(&payload)
                .map_err(|e| error_code("ERR_INVALID_ARGUMENT", e))?;
            return Ok(stop_candidate_value(&b)?.to_string());
        }
        json_request(bridge_state().await?, operation.route().to_owned(), payload).await
    }

    /// Executes a command with a JS value payload and returns a JS value directly.
    pub async fn request_value(operation: Operation, payload: Value) -> Result<Value, JsError> {
        let body = normalize_payload(payload);
        if operation == Operation::RepoStopCandidate {
            return stop_candidate_value(&body);
        }
        value_request(bridge_state().await?, operation.route().to_owned(), body).await
    }

    /// @deprecated Use `routeValue` instead.
    ///
    /// Dispatches an arbitrary JSON route (`/remote/*`, `/peers/*`, or local service routes).
    pub async fn route(path: String, payload: String) -> Result<String, JsError> {
        if path == "/coordinator" {
            let parsed: Value = serde_json::from_str(&payload)
                .map_err(|e| error_code("ERR_INVALID_ARGUMENT", e))?;
            if parsed["action"] == "stop-candidate" {
                return Ok(stop_candidate_value(&parsed)?.to_string());
            }
        }
        if path == "/open-local-path" {
            let parsed: Value = if payload.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&payload).map_err(|e| error_code("ERR_INVALID_ARGUMENT", e))?
            };
            let value = open_local_path_value(parsed).await?;
            return serde_json::to_string(&value).map_err(error);
        }
        let payload = if payload.trim().is_empty() {
            "{}".into()
        } else {
            payload
        };
        json_request(bridge_state().await?, path, payload).await
    }

    /// Dispatches an arbitrary route with a JS value payload and returns a JS value directly.
    pub async fn route_value(path: String, payload: Value) -> Result<Value, JsError> {
        let body = normalize_payload(payload);
        if path == "/coordinator" && body["action"] == "stop-candidate" {
            return stop_candidate_value(&body);
        }
        if path == "/open-local-path" {
            return open_local_path_value(body).await;
        }
        value_request(bridge_state().await?, path, body).await
    }

    /// @deprecated Use `peerUploadValue` instead.
    ///
    /// Uploads binary data with JSON metadata to a paired remote peer.
    pub async fn peer_upload(
        peer_id: String,
        route: String,
        meta: String,
        bytes: Vec<u8>,
    ) -> Result<String, JsError> {
        let meta = if meta.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&meta).map_err(|e| error_code("ERR_INVALID_ARGUMENT", e))?
        };
        let value = Self::peer_upload_value(peer_id, route, meta, bytes).await?;
        serde_json::to_string(&value).map_err(error)
    }

    /// Uploads binary data with structured metadata to a paired remote peer and returns a JS value.
    pub async fn peer_upload_value(
        peer_id: String,
        route: String,
        meta: Value,
        bytes: Vec<u8>,
    ) -> Result<Value, JsError> {
        let st = bridge_state().await?;
        st.peer_transport()
            .peer_upload_async(&st, &peer_id, &route, normalize_payload(meta), bytes)
            .await
            .map_err(anyhow_error)
    }

    /// @deprecated Use `pasteImageValue` instead.
    ///
    /// Saves pasted image bytes on the blocking pool and returns JSON with an optional thumbnail dataUrl.
    pub async fn paste_image(bytes: Vec<u8>, max_dimension: u32) -> Result<String, JsError> {
        let value = Self::paste_image_value(bytes, max_dimension).await?;
        serde_json::to_string(&value).map_err(error)
    }

    /// Saves pasted image bytes on the blocking pool and returns a JS value directly.
    pub async fn paste_image_value(bytes: Vec<u8>, max_dimension: u32) -> Result<Value, JsError> {
        let dir = data_dir();
        let cache = nsh_core::cache_dir();
        register_current_host_runtime();
        blocking(move || -> Result<Value> {
            let st = service(dir, cache)?;
            files::save_bytes(&st, &bytes, max_dimension)
        })
        .await
        .map_err(error)?
        .map_err(anyhow_error)
    }

    /// Saves a pasted image from a shared native blob handle on the blocking pool,
    /// returning `null` when the blob URL is unavailable or empty.
    pub async fn paste_picked_image_value(
        blob: PickedBlob,
        max_dimension: u32,
    ) -> Result<Option<Value>, JsError> {
        if blob.bytes.as_ref().is_none_or(|bytes| bytes.is_empty()) {
            return Ok(None);
        }
        let dir = data_dir();
        let cache = nsh_core::cache_dir();
        register_current_host_runtime();
        blocking(move || save_picked_image_with(blob, max_dimension, || service(dir, cache)))
            .await
            .map_err(error)?
            .map_err(anyhow_error)
    }

    /// Generates a compact image thumbnail with sniffed filename and MIME type on the blocking pool.
    pub async fn image_thumbnail(
        bytes: Vec<u8>,
        max_dimension: u32,
    ) -> Result<Option<files::ImageThumbnail>, JsError> {
        blocking(move || files::image_thumbnail(&bytes, max_dimension))
            .await
            .map_err(error)
    }

    /// Generates a compact image thumbnail from a shared native blob handle on the blocking pool.
    pub async fn picked_image_thumbnail(
        blob: PickedBlob,
        max_dimension: u32,
    ) -> Result<Option<files::ImageThumbnail>, JsError> {
        if blob.bytes.is_none() {
            return Ok(None);
        }
        blocking(move || picked_image_thumbnail_sync(blob, max_dimension))
            .await
            .map_err(error)
    }
    /// Subscribes to committed changes and job lifecycle events until stopped.
    ///
    /// Runs asynchronously after state commits (never re-entrantly during a call). Immediately
    /// posts an initial synthetic `"*"` topic upon subscribing, coalesces subsequent matching
    /// topics over a 60 ms batch window, and emits `"*"` if the broadcast channel lags.
    pub fn on(cx: CallCx, event: String, listener: Callback<String>) -> Stop {
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        cx.start(async move {
            let Ok(st) = bridge_state().await else {
                return;
            };
            let mut feed = st.events.subscribe();
            listener.post("*".into());
            let mut pending = BTreeSet::new();
            let mut flush_at: Option<tokio::time::Instant> = None;
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    _ = async {
                        if let Some(deadline) = flush_at {
                            tokio::time::sleep_until(deadline).await;
                        }
                    }, if flush_at.is_some() => {
                        flush_at = None;
                        for topic in std::mem::take(&mut pending) {
                            listener.post(topic);
                        }
                    }
                    change = feed.recv() => {
                        let topic = match change {
                            Ok(topic) => topic,
                            Err(RecvError::Lagged(_)) => "*".into(),
                            Err(RecvError::Closed) => break,
                        };
                        if event == "change" || event == topic {
                            collect_change(&mut pending, topic);
                            if flush_at.is_none() {
                                flush_at = Some(
                                    tokio::time::Instant::now()
                                        + std::time::Duration::from_millis(60),
                                );
                            }
                        }
                    }
                }
            }
        });
        Stop::new(move || {
            let _ = stop.send(());
        })
    }
    /// Subscribes to live terminal output, state, and close events with minimal latency.
    ///
    /// Runs asynchronously after PTY/terminal state updates without batching. If the broadcast
    /// channel lags, emits a synthetic `{ kind: "resync", root: "*", generation: 0 }` event so
    /// callers can re-attach.
    pub fn on_terminal(cx: CallCx, listener: Callback<Value>) -> Stop {
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let feed = SERVICE.get().map(|st| st.terminal_events.subscribe());
        cx.start(async move {
            let mut feed = match feed {
                Some(feed) => feed,
                None => {
                    let Ok(st) = bridge_state().await else { return };
                    st.terminal_events.subscribe()
                }
            };
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    event = feed.recv() => {
                        if matches!(event, Err(RecvError::Closed)) {
                            break;
                        }
                        if let Some(value) = terminal_recv_to_value(event) {
                            listener.post(value);
                        }
                    }
                }
            }
        });
        Stop::new(move || {
            let _ = stop.send(());
        })
    }
    /// Number of live agent, preparation, verification and preview jobs.
    pub fn active() -> u32 {
        SERVICE.get().map_or(0, |st| st.active() as u32)
    }
    /// Number of running, user-interacted host terminal sessions across all repositories.
    pub fn active_terminals() -> u32 {
        SERVICE
            .get()
            .map_or(0, |st| st.interacted_active_terminals() as u32)
    }
    /// Reads aggregate progress after a pushed change.
    pub async fn activity() -> Result<Activity, JsError> {
        let dir = data_dir();
        let cache = nsh_core::cache_dir();
        register_current_host_runtime();
        blocking(move || -> Result<Activity> {
            let st = service(dir, cache)?;
            let active = st.active() as u32;
            st.read_snapshot(|db| {
                Ok(db.query_row(
                    "SELECT count(*),coalesce(sum(t.state='artifact_ready'),0),coalesce(max(t.state='failed'),0)
                 FROM tasks t JOIN sessions s ON s.id=t.requirement
                 WHERE t.enabled AND (s.state IN ('running','building') OR (s.state='failed' AND s.id=(SELECT requirement FROM timeline ORDER BY id DESC LIMIT 1)))",
                    [],
                    |r| Ok(Activity { active, total: r.get(0)?, completed: r.get(1)?, failed: r.get(2)? }),
                )?)
            })
        })
        .await
        .map_err(error)?
        .map_err(anyhow_error)
    }
    /// Picks a local directory, or returns null on cancellation.
    pub async fn pick_directory() -> Result<Option<String>, JsError> {
        file_dialog()
            .open_folder()
            .await
            .map_err(error)?
            .map(|path| {
                path.into_os_string()
                    .into_string()
                    .map_err(|_| error("目录路径编码无效"))
            })
            .transpose()
    }
    /// Picks one or more files with the platform attachment dialog.
    pub async fn pick_files() -> Result<Vec<String>, JsError> {
        Ok(file_dialog()
            .open_files()
            .await
            .map_err(error)?
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect())
    }
    /// Opens a listed repository or one of its managed worktrees.
    pub async fn open_repo_directory(
        root: String,
        worktree: Option<String>,
    ) -> Result<(), JsError> {
        let st = bridge_state().await?;
        let dir = blocking(move || repo::repository_directory(&st, &root, worktree.as_deref()))
            .await
            .map_err(error)?
            .map_err(anyhow_error)?;
        open_path(dir)
            .await
            .map_err(|e| error(format!("打开目录失败: {e}")))
    }

    /// Stops the background remote gateway and closes managed app servers and terminals.
    pub async fn shutdown() -> Result<(), JsError> {
        blocking(crate::bridge::shutdown).await.map_err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_options_dir_falls_back_to_state_dir_for_absent_or_blank_root() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;

        for body in [
            json!({"provider": "unknown"}),
            json!({"root": null, "provider": "unknown"}),
            json!({"root": "", "provider": "unknown"}),
            json!({"root": " \t\r\n ", "provider": "unknown"}),
        ] {
            let resolved = agent_options_dir(&st, &body)?;
            assert_eq!(resolved, st.dir.as_path(), "body {body}");
            assert!(std::path::absolute(resolved).is_ok(), "body {body}");

            let err = dispatch(&st, "/agent-options", &body, None).unwrap_err();
            assert_eq!(
                err.to_string(),
                "不支持查询 unknown 的模型目录",
                "body {body}"
            );
        }

        let repo_path = dir.path().join("repo");
        let repo_str = repo_path.to_string_lossy().into_owned();
        assert_eq!(
            agent_options_dir(&st, &json!({"root": repo_str, "provider": "codex"}))?,
            repo_path.as_path()
        );
        assert_eq!(
            agent_options_dir(&st, &json!({"root": " /repo/a ", "provider": "codex"}))?,
            Path::new(" /repo/a ")
        );

        for invalid in [json!(123), json!(true), json!([]), json!({})] {
            let body = json!({"root": invalid, "provider": "codex"});
            let dir_err = agent_options_dir(&st, &body).unwrap_err();
            assert_eq!(dir_err.to_string(), "字段 root 无效", "body {body}");
            assert_eq!(
                classify_error_code(&dir_err.to_string()),
                Some("ERR_INVALID_ARGUMENT")
            );

            let dispatch_err = dispatch(&st, "/agent-options", &body, None).unwrap_err();
            assert_eq!(dispatch_err.to_string(), "字段 root 无效", "body {body}");
        }

        Ok(())
    }

    fn mock_system_probe_cmd(
        target: SystemProbe,
        agy_version: &str,
        agy_logged_in: bool,
    ) -> std::process::Command {
        let mut cmd = std::process::Command::new("node");
        match target {
            SystemProbe::Codex => {
                cmd.args(["-e", ""]);
            }
            SystemProbe::Git => {
                cmd.args(["-e", "process.stdout.write('git version 2.47.0\\n')"]);
            }
            SystemProbe::Antigravity => {
                cmd.args([
                    "-e",
                    "if (process.argv.includes('--version')) { process.stdout.write(process.env.MOCK_AGY_VERSION || ''); } else if (process.env.MOCK_AGY_LOGGED_IN === '1') { process.stdout.write('Logged in as dev@example.com\\n'); } else { process.exit(1); }",
                ])
                .env("MOCK_AGY_VERSION", agy_version)
                .env("MOCK_AGY_LOGGED_IN", if agy_logged_in { "1" } else { "0" });
            }
        }
        cmd
    }

    #[test]
    fn system_info_with_reports_antigravity_min_version_and_support_boundaries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;

        for (raw_version, logged_in, expected_ready, expected_supported) in [
            ("1.6.1\n", true, true, Some(false)),
            ("1.6.2\n", true, true, Some(true)),
            ("agy v1.6.3\n", false, false, Some(true)),
            ("", false, false, None),
            ("custom-dev-build\n", true, true, None),
        ] {
            let info = system_info_with(&st, |target| {
                mock_system_probe_cmd(target, raw_version, logged_in)
            });
            let agy = &info["antigravity"];
            assert_eq!(
                agy["version"],
                json!(raw_version.trim()),
                "raw={raw_version:?}"
            );
            assert_eq!(agy["ready"], json!(expected_ready), "raw={raw_version:?}");
            assert_eq!(
                agy["minVersion"],
                json!(process::antigravity::MIN_CLI_VERSION),
                "raw={raw_version:?}"
            );
            assert_eq!(
                agy.get("versionSupported"),
                expected_supported
                    .map(|supported| json!(supported))
                    .as_ref(),
                "raw={raw_version:?}"
            );
        }

        Ok(())
    }

    #[test]
    fn resolve_local_open_target_classifies_files_dirs_file_urls_and_worktree_relative_paths()
    -> Result<()> {
        let base = tempfile::tempdir()?;
        let st = State::open(&base.path().join("state"))?;

        let repo = base.path().join("proj");
        let cand_wt = base
            .path()
            .join(".worktrees")
            .join("proj")
            .join("candidate-abcdef01");
        let outside = base.path().join("outside");
        std::fs::create_dir_all(repo.join("docs"))?;
        std::fs::create_dir_all(repo.join(".git"))?;
        std::fs::create_dir_all(&cand_wt)?;
        std::fs::create_dir_all(&outside)?;

        std::fs::write(repo.join("README.md"), "# root")?;
        std::fs::write(cand_wt.join("README.md"), "# candidate")?;
        std::fs::write(repo.join(".git").join("config"), "[core]")?;
        std::fs::write(repo.join("run.sh"), "#!/bin/sh\necho hi\n")?;
        std::fs::write(repo.join("tool.py"), "print(1)\n")?;
        std::fs::write(repo.join("setup.ps1"), "Write-Host hi\n")?;
        std::fs::write(repo.join("app.exe"), b"MZ")?;
        std::fs::write(repo.join("blob.unknown"), b"data")?;
        std::fs::write(repo.join("Makefile"), "all:\n")?;
        let pdf_file = outside.join("report.pdf");
        std::fs::write(&pdf_file, b"%PDF-1.4")?;

        let repo_canon = files::canonicalize_local_path(&repo)?;
        let cand_canon = files::canonicalize_local_path(&cand_wt)?;
        let docs_canon = files::canonicalize_local_path(&repo.join("docs"))?;
        let pdf_canon = files::canonicalize_local_path(&pdf_file)?;
        let repo_str = repo_canon.to_string_lossy().into_owned();
        let cand_str = cand_canon.to_string_lossy().into_owned();

        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&repo_str])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,dir)
                 VALUES('s1',?,'open','running',1,'main','base',?)",
                rusqlite::params![&repo_str, &cand_str],
            )?;
            Ok(())
        })?;

        // Directory opens directly.
        let (dir_target, dir_action) =
            resolve_local_open_target(&st, &json!({ "path": "docs", "root": repo_str }))?;
        assert_eq!(dir_target, docs_canon);
        assert_eq!(dir_action, files::LocalOpenAction::Open);
        assert_eq!(dir_action.mode_str(), "opened");

        // Passive markdown with #L... fragment prefers candidate worktree and opens directly.
        let (md_target, md_action) = resolve_local_open_target(
            &st,
            &json!({ "path": "README.md#L10-L20", "root": repo_str, "requirement": "s1" }),
        )?;
        assert_eq!(
            md_target,
            files::canonicalize_local_path(&cand_wt.join("README.md"))?
        );
        assert_eq!(md_action, files::LocalOpenAction::Open);

        // Outside passive PDF via file:// URL with query & fragment opens directly.
        let pdf_url = format!(
            "{}?page=1#L2",
            url::Url::from_file_path(&pdf_canon).expect("pdf url")
        );
        let (pdf_target, pdf_action) = resolve_local_open_target(&st, &json!({ "path": pdf_url }))?;
        assert_eq!(pdf_target, pdf_canon);
        assert_eq!(pdf_action, files::LocalOpenAction::Open);

        // Executables, scripts, unknown extensions, and extensionless files are revealed only.
        for file_name in [
            "run.sh",
            "tool.py",
            "setup.ps1",
            "app.exe",
            "blob.unknown",
            "Makefile",
        ] {
            let (_, action) =
                resolve_local_open_target(&st, &json!({ "path": file_name, "root": repo_str }))?;
            assert_eq!(
                action,
                files::LocalOpenAction::Reveal,
                "expected reveal for {file_name}"
            );
            assert_eq!(action.mode_str(), "revealed");
        }

        // Missing path, traversal, .git, UNC/device/verbatim, and unsupported schemes are rejected.
        for bad in [
            json!({ "path": "missing.md", "root": repo_str }),
            json!({ "path": "../outside/report.pdf", "root": repo_str }),
            json!({ "path": ".git/config", "root": repo_str }),
            json!({ "path": "https://example.com" }),
            json!({ "path": "repo-file:abc" }),
            json!({ "path": r"\\host\share\report.pdf" }),
            json!({ "path": "//host/share/report.pdf" }),
            json!({ "path": "//cdn.example.com/report.pdf" }),
            json!({ "path": r"\\.\COM1" }),
            json!({ "path": r"\\?\D:\report.pdf" }),
            json!({}),
        ] {
            assert!(
                resolve_local_open_target(&st, &bad).is_err(),
                "expected error for {bad}"
            );
        }

        // Root-level file:line, nested :line:col, and decoded `#` filenames resolve and classify safely.
        std::fs::create_dir_all(repo.join("src"))?;
        std::fs::write(repo.join("src").join("main.rs"), "fn main() {}\n")?;
        let hash_pdf = outside.join("doc#1.pdf");
        std::fs::write(&hash_pdf, b"%PDF-1.4")?;
        let hash_pdf_canon = files::canonicalize_local_path(&hash_pdf)?;

        let (line_md_target, line_md_action) = resolve_local_open_target(
            &st,
            &json!({ "path": "README.md:42", "root": repo_str, "requirement": "s1" }),
        )?;
        assert_eq!(
            line_md_target,
            files::canonicalize_local_path(&cand_wt.join("README.md"))?
        );
        assert_eq!(line_md_action, files::LocalOpenAction::Open);

        let (line_mk_target, line_mk_action) =
            resolve_local_open_target(&st, &json!({ "path": "Makefile:8", "root": repo_str }))?;
        assert_eq!(
            line_mk_target,
            files::canonicalize_local_path(&repo.join("Makefile"))?
        );
        assert_eq!(line_mk_action, files::LocalOpenAction::Reveal);

        let (col_rs_target, col_rs_action) = resolve_local_open_target(
            &st,
            &json!({ "path": "src/main.rs:10:5", "root": repo_str }),
        )?;
        assert_eq!(
            col_rs_target,
            files::canonicalize_local_path(&repo.join("src").join("main.rs"))?
        );
        assert_eq!(col_rs_action, files::LocalOpenAction::Reveal);

        let (hash_pdf_target, hash_pdf_action) = resolve_local_open_target(
            &st,
            &json!({ "path": hash_pdf_canon.to_string_lossy() }),
        )?;
        assert_eq!(hash_pdf_target, hash_pdf_canon);
        assert_eq!(hash_pdf_action, files::LocalOpenAction::Open);

        Ok(())
    }

    #[test]
    fn resolve_local_open_target_blocks_absolute_and_file_url_git_paths_while_allowing_github_and_gitignore()
    -> Result<()> {
        let base = tempfile::tempdir()?;
        let st = State::open(&base.path().join("state"))?;

        let repo = base.path().join("active-repo");
        let other_repo = base.path().join("other-repo");
        std::fs::create_dir_all(repo.join(".git"))?;
        std::fs::create_dir_all(repo.join(".github").join("workflows"))?;
        std::fs::create_dir_all(other_repo.join(".git"))?;
        std::fs::create_dir_all(other_repo.join(".github"))?;

        std::fs::write(repo.join(".git").join("config"), "[core]\n")?;
        std::fs::write(repo.join(".git").join("description.txt"), "active\n")?;
        std::fs::write(
            repo.join(".github").join("workflows").join("ci.yml"),
            "name: CI\n",
        )?;
        std::fs::write(repo.join(".gitignore"), "target/\n")?;

        std::fs::write(other_repo.join(".git").join("config"), "[core]\n")?;
        std::fs::write(other_repo.join(".git").join("description.txt"), "other\n")?;
        std::fs::write(other_repo.join(".github").join("ci.yml"), "name: Other\n")?;
        std::fs::write(other_repo.join(".gitignore"), "dist/\n")?;

        let repo_canon = files::canonicalize_local_path(&repo)?;
        let repo_str = repo_canon.to_string_lossy().into_owned();

        let git_targets = [
            files::canonicalize_local_path(&repo.join(".git"))?,
            files::canonicalize_local_path(&repo.join(".git").join("config"))?,
            files::canonicalize_local_path(&repo.join(".git").join("description.txt"))?,
            files::canonicalize_local_path(&other_repo.join(".git"))?,
            files::canonicalize_local_path(&other_repo.join(".git").join("config"))?,
            files::canonicalize_local_path(&other_repo.join(".git").join("description.txt"))?,
        ];

        for target in &git_targets {
            let abs = target.to_string_lossy().into_owned();
            let file_url = url::Url::from_file_path(target)
                .expect("git target file url")
                .to_string();
            for body in [
                json!({ "path": abs }),
                json!({ "path": abs, "root": repo_str }),
                json!({ "path": file_url }),
                json!({ "path": file_url, "root": repo_str }),
            ] {
                let err = resolve_local_open_target(&st, &body).unwrap_err();
                assert!(
                    err.to_string().contains("禁止访问 .git 内部文件"),
                    "expected .git block for {body}, got: {err:#}"
                );
            }
        }

        // Symlink resolving into `.git` must also be blocked after canonicalization.
        let link_file = base.path().join("alias.txt");
        let symlink_created = {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(other_repo.join(".git").join("description.txt"), &link_file)
                    .is_ok()
            }
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_file(
                    other_repo.join(".git").join("description.txt"),
                    &link_file,
                )
                .is_ok()
            }
        };
        if symlink_created {
            let err = resolve_local_open_target(
                &st,
                &json!({ "path": link_file.to_string_lossy() }),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("禁止访问 .git 内部文件"),
                "expected symlink .git block, got: {err:#}"
            );
        }

        // Non-`.git` dot-paths (`.github`, `.gitignore`) remain allowed for relative, absolute,
        // and `file://` inputs both inside and outside the active repository.
        let allowed_cases = [
            (
                json!({ "path": ".github", "root": repo_str }),
                files::canonicalize_local_path(&repo.join(".github"))?,
                files::LocalOpenAction::Open,
            ),
            (
                json!({ "path": ".github/workflows/ci.yml", "root": repo_str }),
                files::canonicalize_local_path(&repo.join(".github").join("workflows").join("ci.yml"))?,
                files::LocalOpenAction::Open,
            ),
            (
                json!({ "path": ".gitignore", "root": repo_str }),
                files::canonicalize_local_path(&repo.join(".gitignore"))?,
                files::LocalOpenAction::Reveal,
            ),
            (
                json!({
                    "path": files::canonicalize_local_path(&other_repo.join(".github").join("ci.yml"))?
                        .to_string_lossy()
                }),
                files::canonicalize_local_path(&other_repo.join(".github").join("ci.yml"))?,
                files::LocalOpenAction::Open,
            ),
            (
                json!({
                    "path": url::Url::from_file_path(files::canonicalize_local_path(
                        &other_repo.join(".gitignore")
                    )?)
                    .expect("gitignore url")
                    .to_string()
                }),
                files::canonicalize_local_path(&other_repo.join(".gitignore"))?,
                files::LocalOpenAction::Reveal,
            ),
        ];
        for (body, expected_path, expected_action) in allowed_cases {
            let (resolved, action) = resolve_local_open_target(&st, &body)
                .with_context(|| format!("expected allowed for {body}"))?;
            assert_eq!(resolved, expected_path, "body {body}");
            assert_eq!(action, expected_action, "body {body}");
        }

        Ok(())
    }
}
