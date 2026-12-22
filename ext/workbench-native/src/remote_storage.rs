use crate::{
    bridge,
    state::{State, field, now},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, RwLock},
};

/// Identity verified by the encrypted transport, never taken from an RPC body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Device<'a> {
    pub id: &'a str,
    pub public_key: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeviceKind {
    Mobile,
    OwnerPc,
}

impl DeviceKind {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "mobile" => Ok(Self::Mobile),
            "owner_pc" => Ok(Self::OwnerPc),
            _ => bail!("未知设备角色 {raw}"),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Mobile => "mobile",
            Self::OwnerPc => "owner_pc",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DeviceGrant {
    pub name: String,
    pub kind: DeviceKind,
}

#[derive(Debug, Clone)]
struct CachedDeviceGrant {
    public_key: String,
    grant: DeviceGrant,
}

#[derive(Debug, Default)]
struct RemoteAuthCacheInner {
    devices: HashMap<String, CachedDeviceGrant>,
    devices_version: u64,
    listed_projects: Option<HashSet<String>>,
    listed_version: u64,
}

/// In-memory hot-path cache for device grants and `listed_projects` membership.
#[derive(Debug, Default)]
pub struct RemoteAuthCache {
    inner: RwLock<RemoteAuthCacheInner>,
}

impl RemoteAuthCache {
    /// Creates an empty remote authorization cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Invalidates the cached authorization entry for a single device.
    pub fn invalidate_device(&self, device_id: &str) {
        let mut inner = self.inner.write().expect("remote auth cache lock poisoned");
        inner.devices_version = inner.devices_version.wrapping_add(1);
        inner.devices.remove(device_id);
    }

    /// Invalidates all cached device authorization entries.
    pub fn invalidate_devices(&self) {
        let mut inner = self.inner.write().expect("remote auth cache lock poisoned");
        inner.devices_version = inner.devices_version.wrapping_add(1);
        inner.devices.clear();
    }

    /// Invalidates the cached `listed_projects` whitelist.
    pub fn invalidate_listed_projects(&self) {
        let mut inner = self.inner.write().expect("remote auth cache lock poisoned");
        inner.listed_version = inner.listed_version.wrapping_add(1);
        inner.listed_projects = None;
    }

    /// Invalidates all cached device grants and project whitelist state.
    pub fn invalidate_all(&self) {
        let mut inner = self.inner.write().expect("remote auth cache lock poisoned");
        inner.devices_version = inner.devices_version.wrapping_add(1);
        inner.devices.clear();
        inner.listed_version = inner.listed_version.wrapping_add(1);
        inner.listed_projects = None;
    }
}

/// Validates and refreshes `last_seen_at` during inbound `auth` handshake, rejecting expired grants.
pub(crate) fn authorize_handshake(
    db: &Connection,
    id: &str,
    public_key: &str,
) -> Result<DeviceKind> {
    let device = Device { id, public_key };
    let grant = authorize_grant(db, &device)?;
    let matched = db.execute(
        "UPDATE remote_devices SET last_seen_at=? WHERE id=? AND public_key=?",
        params![now(), id, public_key],
    )?;
    ensure!(matched == 1, "设备尚未授权");
    Ok(grant.kind)
}

pub(crate) fn authorize_grant(db: &Connection, device: &Device<'_>) -> Result<DeviceGrant> {
    let mut stmt = db.prepare_cached(
        "SELECT name, kind FROM remote_devices WHERE id=? AND public_key=?",
    )?;
    let row = stmt
        .query_row(params![device.id, device.public_key], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .optional()?;

    let Some((name, kind_raw)) = row else {
        bail!("设备尚未授权");
    };
    let kind = DeviceKind::parse(&kind_raw)?;
    Ok(DeviceGrant { name, kind })
}

pub(crate) fn authorize_grant_cached(st: &State, device: &Device<'_>) -> Result<DeviceGrant> {
    let version = {
        let inner = st
            .auth_cache
            .inner
            .read()
            .expect("remote auth cache lock poisoned");
        if let Some(cached) = inner.devices.get(device.id)
            && cached.public_key == device.public_key
        {
            return Ok(cached.grant.clone());
        }
        inner.devices_version
    };

    let grant = st.read_snapshot(|db| authorize_grant(db, device))?;
    let mut inner = st
        .auth_cache
        .inner
        .write()
        .expect("remote auth cache lock poisoned");
    if inner.devices_version == version {
        inner.devices.insert(
            device.id.to_owned(),
            CachedDeviceGrant {
                public_key: device.public_key.to_owned(),
                grant: grant.clone(),
            },
        );
    }
    Ok(grant)
}

fn is_project_listed_cached(st: &State, root: &str) -> Result<bool> {
    let version = {
        let inner = st
            .auth_cache
            .inner
            .read()
            .expect("remote auth cache lock poisoned");
        if let Some(listed) = &inner.listed_projects {
            return Ok(listed.contains(root));
        }
        inner.listed_version
    };

    let loaded: HashSet<String> = st.read_snapshot(|db| {
        let mut stmt = db.prepare_cached("SELECT root FROM listed_projects")?;
        let roots = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        Ok(roots)
    })?;
    let contains = loaded.contains(root);
    let mut inner = st
        .auth_cache
        .inner
        .write()
        .expect("remote auth cache lock poisoned");
    if inner.listed_version == version {
        inner.listed_projects = Some(loaded);
    }
    Ok(contains)
}

fn authorize_terminal_route(st: &State, device: &Device<'_>, body: &Value) -> Result<DeviceGrant> {
    let grant = authorize_grant_cached(st, device)?;
    ensure!(body.is_object(), "请求格式无效");
    let root = field(body, "root")?;
    ensure!(is_project_listed_cached(st, root)?, "仓库不在桌面列表中");
    Ok(grant)
}

fn listed(db: &Connection, root: &str) -> Result<String> {
    db.query_row(
        "SELECT root FROM listed_projects WHERE root=?",
        [root],
        |r| r.get(0),
    )
    .context("仓库不在桌面列表中")
}

fn session_belongs_to_root(db: &Connection, requirement: &str, root: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=? AND root=?)",
        params![requirement, root],
        |r| r.get::<_, bool>(0),
    )?)
}

fn authorized_root(db: &Connection, root: &str) -> Result<String> {
    listed(db, root)
}

fn authorize_session(
    db: &Connection,
    root: &str,
    requirement: &str,
) -> Result<()> {
    ensure!(
        session_belongs_to_root(db, requirement, root)?,
        "会话不属于此仓库"
    );
    Ok(())
}

fn root_visible(db: &Connection, root: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM listed_projects WHERE root=?)",
        [root],
        |r| r.get::<_, bool>(0),
    )?)
}

fn authorized_preview_path(
    db: &Connection,
    handle: &str,
) -> Result<Option<String>> {
    if let Some(board_id) = handle.strip_prefix(crate::repo::board::BOARD_FILE_PREFIX) {
        ensure!(!board_id.is_empty(), "无效的公告板附件标识");
        crate::repo::board::attachments::load_file_for_listed_project(db, board_id)?
            .context("无权读取公告板附件")?;
        return Ok(None);
    }
    let id = handle
        .strip_prefix("repo-file:")
        .context("需要仓库附件标识")?;
    let slot = if let Some(reference) = id.strip_prefix("legacy/") {
        Some(reference.split_once('/').context("需要消息附件标识")?)
    } else if let Some(reference) = id.strip_prefix("legacy:") {
        Some(reference.split_once(':').context("需要消息附件标识")?)
    } else {
        None
    };
    let path: Option<String> = if let Some((message, index)) = slot {
        let index: usize = index.parse().context("无效附件索引")?;
        // Only native desktop sends recorded local paths. Imported messages cannot vouch for a path on this host.
        let raw: String = db.query_row(
            "SELECT m.attachments FROM messages m
             JOIN sessions s ON s.id=m.requirement JOIN listed_projects USING(root)
             WHERE m.id=? AND m.role='user' AND m.author_device IS NULL AND s.handoff_from_pc IS NULL",
            [message.parse::<i64>()?],
            |r| r.get(0)
        ).context("无权读取仓库附件")?;
        let attachments = crate::repo::viewmodel::parse_attachments(Some(&raw));
        let item = attachments.get(index).context("图片不可用")?;
        let path = field(item, "path")?;
        let local = Path::new(path);
        ensure!(
            local.is_absolute() && crate::files::image_mime(local).is_some(),
            "附件不是桌面图片"
        );
        Some(path.to_owned())
    } else {
        db.query_row(
            "SELECT 1 FROM message_files f JOIN messages m ON m.id=f.message
             JOIN sessions s ON s.id=m.requirement JOIN listed_projects USING(root) WHERE f.id=?",
            [id],
            |_| Ok(None),
        )
        .context("无权读取仓库附件")?
    };
    Ok(path)
}

fn authorize_reused_repo_file(
    db: &Connection,
    root: &str,
    requirement: Option<&str>,
    fid: &str,
) -> Result<()> {
    ensure!(!fid.is_empty(), "复用附件标识无效");
    let target_session = requirement.context("复用附件仅限当前会话")?;
    let (file_session, file_root): (String, String) = db
        .query_row(
            "SELECT s.id,s.root FROM message_files f
             JOIN messages m ON m.id=f.message
             JOIN sessions s ON s.id=m.requirement
             JOIN listed_projects USING(root)
             WHERE f.id=?",
            [fid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .context("无权复用仓库附件")?;
    ensure!(
        file_root == root && file_session == target_session,
        "无权复用仓库附件"
    );
    Ok(())
}

fn authorize_discuss_attachments(
    db: &Connection,
    root: &str,
    requirement: Option<&str>,
    body: &Value,
) -> Result<()> {
    let Some(items) = body.get("attachments").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let items = items.as_array().context("附件句柄列表无效")?;
    for item in items {
        let raw = item.as_str().context("上传句柄无效")?;
        let Some(fid) = raw.strip_prefix(crate::uploads::REPO_FILE_PREFIX) else {
            continue;
        };
        authorize_reused_repo_file(db, root, requirement, fid)?;
    }
    Ok(())
}

fn authorize_board_post_attachments(
    db: &Connection,
    root: &str,
    requirement: Option<&str>,
    body: &Value,
) -> Result<()> {
    let Some(items) = body.get("attachments").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let items = items.as_array().context("附件句柄列表无效")?;
    for item in items {
        let raw = item.as_str().context("上传句柄无效")?;
        if let Some(fid) = raw.strip_prefix(crate::repo::board::BOARD_FILE_PREFIX) {
            ensure!(!fid.is_empty(), "复用公告板附件标识无效");
            let target_session = requirement.context("复用公告板附件仅限当前会话")?;
            let (file_session, file_root): (String, String) = db
                .query_row(
                    "SELECT s.id, s.root FROM board_post_files f
                     JOIN board_posts p ON p.id = f.post_id
                     JOIN sessions s ON s.id = p.requirement
                     JOIN listed_projects USING(root)
                     WHERE f.id = ?",
                    [fid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .context("无权复用公告板附件")?;
            ensure!(
                file_root == root && file_session == target_session,
                "无权复用公告板附件"
            );
        } else if let Some(fid) = raw.strip_prefix(crate::uploads::REPO_FILE_PREFIX) {
            authorize_reused_repo_file(db, root, requirement, fid)?;
        }
    }
    Ok(())
}

/// Filters change notifications for an authenticated connection, including after revocation.
pub fn visible_topic(st: &State, device: &Device<'_>, topic: &str) -> Result<bool> {
    st.read_snapshot(|db| {
        let _ = authorize_grant(db, device)?;
        if matches!(
            topic,
            "attention" | "auth" | "quota" | crate::repo::predict::CONFIG_TOPIC | "*"
        ) {
            return Ok(true);
        }
        root_visible(db, topic)
    })
}

/// Decrypted RPC reply payload ready for JSON or raw binary framing.
pub enum Response {
    Json(Value),
    Binary(Vec<u8>),
}

/// Dispatches one decrypted RPC after the handshake and local PC approval.
#[cfg(test)]
pub fn request(st: &Arc<State>, device: &Device<'_>, route: &str, body: Value) -> Result<Value> {
    match request_response(st, device, route, body, false)? {
        Response::Json(value) => Ok(value),
        Response::Binary(_) => unreachable!("binary disabled"),
    }
}

/// Dispatches one decrypted RPC with a gateway-trusted connection identifier in tests.
#[cfg(test)]
pub fn request_with_conn(
    st: &Arc<State>,
    device: &Device<'_>,
    route: &str,
    body: Value,
    conn_id: Option<&str>,
) -> Result<Value> {
    match request_response_with_conn(st, device, route, body, false, conn_id)? {
        Response::Json(value) => Ok(value),
        Response::Binary(_) => unreachable!("binary disabled"),
    }
}

/// Dispatches one decrypted RPC, returning raw binary bytes when negotiated and requested.
pub fn request_response(
    st: &Arc<State>,
    device: &Device<'_>,
    route: &str,
    body: Value,
    binary: bool,
) -> Result<Response> {
    request_response_with_conn(st, device, route, body, binary, None)
}

/// Dispatches one decrypted RPC with a gateway-trusted connection identifier, stripping any client-forged `_conn`.
pub fn request_response_with_conn(
    st: &Arc<State>,
    device: &Device<'_>,
    route: &str,
    mut body: Value,
    binary: bool,
    conn_id: Option<&str>,
) -> Result<Response> {
    if let Some(obj) = body.as_object_mut() {
        obj.remove("_conn");
    }
    if route == "/sessions/search" {
        return st.read_snapshot(|db| {
            let grant = authorize_grant(db, device)?;
            Ok(Response::Json(crate::repo::session_search::query(
                db,
                &body,
                Some(&grant),
            )?))
        });
    }
    if matches!(
        route,
        "/terminal/attach"
            | "/terminal/resume"
            | "/terminal/detach"
            | "/terminal/input"
            | "/terminal/resize"
            | "/terminal/restart"
            | "/terminal/close"
    ) {
        let grant = authorize_terminal_route(st, device, &body)?;
        body["_device"] = json!(device.id);
        body["_deviceName"] = json!(&grant.name);
        body["_deviceKind"] = json!(grant.kind.as_str());
        let dispatched = bridge::dispatch_with_conn(st, route, &body, Some(device.id), conn_id)?;
        return Ok(Response::Json(dispatched));
    }
    let (grant, upload_image) = st.read_snapshot(|db| {
        let grant = authorize_grant(db, device)?;
        ensure!(body.is_object(), "请求格式无效");
        match route {
            "/projects" => {}
            "/agent-options" => {
                if let Some(root) = bridge::optional_agent_options_root(&body)? {
                    let canonical = authorized_root(db, root)?;
                    body["root"] = json!(canonical);
                }
            }
            "/open" | "/snapshot" | "/coordinator" | "/skills" => {
                let key = if route == "/open" { "path" } else { "root" };
                if route != "/skills" || body[key].as_str().is_some_and(|p| !p.is_empty()) {
                    body[key] = json!(authorized_root(db, field(&body, key)?)?);
                }
                if route == "/coordinator" {
                    let action = field(&body, "action")?;
                    ensure!(
                        matches!(
                            action,
                            "discuss"
                                | "confirm-discussion"
                                | "plan-discussion"
                                | "submit-findings"
                                | "rename"
                                | "delete"
                                | "start"
                                | "stop"
                                | "pause"
                                | "resume"
                                | "stop-analysis"
                                | "stop-candidate"
                                | "stop-task"
                                | "retry"
                                | "new-task-session"
                                | "verify"
                                | "review"
                                | "stop-review"
                                | "simplify"
                                | "merge"
                                | "test-and-merge"
                                | "skip-test-and-merge"
                                | "set-skip-verification"
                                | "set-read-only"
                                | "set-reviewer-enabled"
                                | "set-reviewer-config"
                                | "apply"
                                | "rebase"
                                | "resolve"
                                | "diff"
                                | "board-post"
                                | "board-pin"
                                | "wake-task"
                        ),
                        "此操作仅限桌面"
                    );
                    let root_str = field(&body, "root")?;
                    let rid = body["requirement"].as_str().filter(|r| !r.is_empty());
                    if let Some(rid) = rid {
                        let already_deleted = action == "delete"
                            && !db
                                .prepare_cached("SELECT 1 FROM sessions WHERE id=?")?
                                .exists([rid])?;
                        if !already_deleted {
                            authorize_session(db, root_str, rid)?;
                        }
                    }
                    if action == "discuss" {
                        authorize_discuss_attachments(db, root_str, rid, &body)?;
                    } else if action == "board-post" {
                        authorize_board_post_attachments(db, root_str, rid, &body)?;
                    }
                }
            }
            "/files/list" | "/files/read" => {
                let canonical = authorized_root(db, field(&body, "root")?)?;
                body["root"] = json!(canonical);
                if route == "/files/read" {
                    let _ = field(&body, "path")?;
                }
            }
            "/source/read" | "/source/write" => {
                if route == "/source/write" {
                    let _ = field(&body, "content")?;
                }
                let canonical = authorized_root(db, field(&body, "root")?)?;
                body["root"] = json!(canonical);
                let _ = field(&body, "path")?;
                let rid = match body.get("requirement") {
                    None | Some(Value::Null) => None,
                    Some(v) => {
                        let s = v.as_str().context("字段 requirement 无效")?.trim();
                        (!s.is_empty()).then_some(s)
                    }
                };
                if let Some(rid) = rid {
                    authorize_session(db, &canonical, rid)?;
                }
            }
            "/review/submit" => {
                let canonical = authorized_root(db, field(&body, "root")?)?;
                body["root"] = json!(canonical);
                let rid = field(&body, "requirement")?;
                authorize_session(db, &canonical, rid)?;
            }
            "/peers/overview" => {}
            "/handoff/remote-trigger" | "/handoff/send-patch" | "/handoff/reclaim" => {
                if grant.kind != DeviceKind::OwnerPc
                    && let Some(root) = body["root"].as_str().filter(|s| !s.is_empty())
                {
                    let canonical = authorized_root(db, root)?;
                    if let Some(rid) = body["requirement"].as_str().filter(|s| !s.is_empty()) {
                        authorize_session(db, &canonical, rid)?;
                    }
                    body["root"] = json!(canonical);
                }
            }
            r if r.starts_with("/handoff/") => {
                ensure!(
                    grant.kind == DeviceKind::OwnerPc,
                    "此跨机内部接口仅限自有对等电脑"
                );
            }
            "/retrospective" => {
                match field(&body, "kind")? {
                    "repo" => {
                        let sid = field(&body, "id")?;
                        let _: String = db
                            .query_row(
                                "SELECT sessions.root FROM sessions
                                 JOIN listed_projects USING(root) WHERE sessions.id=?",
                                [sid],
                                |r| r.get(0),
                            )
                            .context("会话不在桌面仓库列表中")?;
                    }
                    _ => bail!("未知复盘类型"),
                }
            }
            "/system" | "/quota" => {}
            route if crate::auth::is_route(route) => {}
            crate::repo::predict::CONFIG_ROUTE | crate::repo::predict::CONFIGURE_ROUTE => {}
            crate::repo::predict::PREDICT_ROUTE | crate::repo::predict::CANCEL_ROUTE => {
                let canonical = authorized_root(db, field(&body, "root")?)?;
                body["root"] = json!(canonical);
                let rid = field(&body, "requirement")?;
                authorize_session(db, &canonical, rid)?;
            }
            route if crate::repo::memory_routes::is_route(route) => {
                let canonical = authorized_root(db, field(&body, "root")?)?;
                body["root"] = json!(canonical);
                if route == crate::repo::memory_routes::PROMOTE_BOARD_POST_ROUTE {
                    let rid = body
                        .get("requirement")
                        .filter(|v| !v.is_null())
                        .or_else(|| body.get("sessionId").filter(|v| !v.is_null()))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .context("缺少字段 requirement")?;
                    authorize_session(db, &canonical, rid)?;
                } else if matches!(
                    route,
                    crate::repo::memory_routes::CREATE_ROUTE
                        | crate::repo::memory_routes::SUPERSEDE_ROUTE
                ) && let Some(rid) = body
                    .get("sourceSessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    authorize_session(db, &canonical, rid)?;
                }
            }
            "/apk/start" | "/apk/status" | "/apk/chunk" | "/apk/received" => {}
            "/attachments/upload" | "/attachments/cancel" => {}
            "/attachments/preview" => {
                if body.get("handle").is_some() {
                    let img =
                        crate::uploads::read_image(db, st, device.id, field(&body, "handle")?)?;
                    return Ok((grant, Some(img)));
                }
                if let Some(local) = authorized_preview_path(db, field(&body, "path")?)? {
                    body["path"] = json!(local);
                }
            }
            _ => bail!("此操作仅限桌面"),
        }
        Ok((grant, None))
    })?;

    if let Some((mime, bytes)) = upload_image {
        return crate::files::image_response(&mime, &bytes, &body, binary);
    }
    if route.starts_with("/apk/") {
        if binary && route == "/apk/chunk" && body["binary"] == true {
            return Ok(Response::Binary(crate::apk::chunk_bytes(
                st, device, &body,
            )?));
        }
        return Ok(Response::Json(crate::apk::request(
            st, device, route, &body,
        )?));
    }
    if route == "/attachments/preview" {
        return crate::files::preview_response(st, &body, binary);
    }

    body["_device"] = json!(device.id);
    body["_deviceName"] = json!(&grant.name);
    body["_deviceKind"] = json!(grant.kind.as_str());

    let dispatched = bridge::dispatch_with_conn(st, route, &body, Some(device.id), conn_id)?;
    Ok(Response::Json(dispatched))
}

/// Dispatches a binary-framed upload RPC after transport authentication.
pub fn request_binary_upload(
    st: &Arc<State>,
    device: &Device<'_>,
    route: &str,
    meta: &Value,
    bytes: Vec<u8>,
) -> Result<Response> {
    let grant = st.read_snapshot(|db| {
        let grant = authorize_grant(db, device)?;
        ensure!(meta.is_object(), "请求格式无效");
        if route == "/attachments/upload" {
            // Allowed for all authorized personal devices.
        } else if route.starts_with("/handoff/") {
            ensure!(
                grant.kind == DeviceKind::OwnerPc,
                "此跨机内部接口仅限自有对等电脑"
            );
        } else {
            bail!("此操作仅限桌面");
        }
        Ok(grant)
    })?;
    if route == "/attachments/upload" {
        let name = field(meta, "name")?;
        let mime = match meta.get("mime") {
            None | Some(Value::Null) => "",
            Some(v) => v.as_str().context("附件类型无效")?,
        };
        return Ok(Response::Json(crate::uploads::upload_bytes(
            st, device.id, name, mime, bytes,
        )?));
    }
    let mut body = meta.clone();
    body["_device"] = json!(device.id);
    body["_deviceName"] = json!(grant.name);
    body["_deviceKind"] = json!(grant.kind.as_str());
    Ok(Response::Json(crate::dispatch_binary(
        st,
        route,
        &body,
        bytes,
        Some(device.id),
    )?))
}

fn list_roots(db: &Connection) -> Result<Vec<String>> {
    let mut stmt = db.prepare("SELECT root FROM listed_projects ORDER BY root")?;
    Ok(stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn listed_project_roots(st: &State) -> Result<Vec<String>> {
    st.read(list_roots)
}

pub(crate) fn projects(st: &State, route: &str, body: &Value) -> Result<Value> {
    match route {
        "/projects" => Ok(json!(listed_project_roots(st)?)),
        "/projects/migrate" => {
            let roots = body["repositories"].as_array().context("缺少旧仓库列表")?;
            let (imported, listed) = st.read(|db| {
                let tx = db.unchecked_transaction()?;
                let imported =
                    tx.execute("INSERT OR IGNORE INTO project_list_import VALUES(1)", [])? != 0;
                if imported {
                    tx.execute(
                        "INSERT OR IGNORE INTO listed_projects SELECT root FROM projects
                        WHERE root IN (SELECT value FROM json_each(?))",
                        [json!(roots)],
                    )?;
                    tx.commit()?;
                } else {
                    drop(tx);
                }
                Ok((imported, list_roots(db)?))
            })?;
            if imported {
                st.auth_cache.invalidate_listed_projects();
                st.terminals.prewarm_roots(&listed);
                st.notify("*");
            }
            Ok(json!(listed))
        }
        "/projects/remove" => {
            let root = field(body, "root")?.to_owned();
            let listed = st.write("*", |db| {
                db.execute("DELETE FROM listed_projects WHERE root=?", [&root])?;
                list_roots(db)
            })?;
            st.auth_cache.invalidate_listed_projects();
            st.terminals.close(&root);
            Ok(json!(listed))
        }
        _ => bail!("未知仓库列表操作"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_terminal_enforces_authorized_device_conn_stripping_and_project_remove()
    -> Result<()> {
        let state_dir = tempfile::tempdir()?;
        let repo_dir = tempfile::tempdir()?;
        let root = repo_dir.path().to_string_lossy().into_owned();
        let st = State::open(state_dir.path())?;

        st.read(|db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
            db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base) VALUES('s1',?,'','main','base')",
                [&root],
            )?;
            db.execute_batch(
                "INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at) VALUES
                    ('phone','Phone','pk','mobile',1,1),
                    ('owner','Owner PC','ok','owner_pc',1,1);",
            )?;
            Ok(())
        })?;

        let payloads = [
            (
                "/terminal/attach",
                json!({"root": root, "clientId": "c1", "cols": 80, "rows": 24}),
            ),
            ("/terminal/resume", json!({"root": root, "clientId": "c1"})),
            (
                "/terminal/input",
                json!({"root": root, "clientId": "c1", "data": "echo hi\r"}),
            ),
            (
                "/terminal/resize",
                json!({"root": root, "clientId": "c1", "cols": 80, "rows": 24}),
            ),
            ("/terminal/detach", json!({"root": root, "clientId": "c1"})),
            (
                "/terminal/restart",
                json!({"root": root, "clientId": "c1", "cols": 80, "rows": 24}),
            ),
            ("/terminal/close", json!({"root": root})),
        ];

        let unauthorized = Device {
            id: "unpaired",
            public_key: "uk",
        };
        for (route, body) in &payloads {
            assert!(request(&st, &unauthorized, route, body.clone()).is_err());
        }
        assert_eq!(st.active_terminals(), 0);

        let phone = Device {
            id: "phone",
            public_key: "pk",
        };
        let missing = request(
            &st,
            &phone,
            "/terminal/resume",
            json!({"root": root, "clientId": "phone-1"}),
        )?;
        assert!(missing.is_null());
        assert_eq!(st.active_terminals(), 0);
        let attached = request(
            &st,
            &phone,
            "/terminal/attach",
            json!({"root": root, "clientId": "phone-1", "cols": 80, "rows": 24, "_conn": "spoofed-conn"}),
        )?;
        assert_eq!(attached["status"], "running");
        assert_eq!(st.active_terminals(), 1);
        assert!(st.terminals.attached_connections(&root).is_empty());

        let owner = Device {
            id: "owner",
            public_key: "ok",
        };
        let attached_owner = request_with_conn(
            &st,
            &owner,
            "/terminal/attach",
            json!({"root": root, "clientId": "owner-1", "cols": 100, "rows": 30, "_conn": "spoofed-conn-2"}),
            Some("trusted-conn-1"),
        )?;
        assert_eq!(attached_owner["status"], "running");
        assert_eq!(
            st.terminals.attached_connections(&root),
            vec!["trusted-conn-1".to_owned()]
        );
        let resumed = request(
            &st,
            &phone,
            "/terminal/resume",
            json!({"root": root, "clientId": "phone-1", "focus": false,
                "generation": attached["generation"], "cursor": attached["cursor"]}),
        )?;
        assert_eq!(resumed["generation"], attached["generation"]);
        assert_eq!(resumed["startOffset"], attached["cursor"]);
        assert_eq!(resumed["activeClientId"], "owner-1");

        let remaining = projects(&st, "/projects/remove", &json!({"root": root}))?;
        assert_eq!(remaining, json!([]));
        assert_eq!(st.active_terminals(), 0);
        assert!(st.terminals.attached_connections(&root).is_empty());
        Ok(())
    }

    #[test]
    fn visible_topic_allows_auth_and_quota_for_authorized_personal_devices_only() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.read(|db| {
            db.execute_batch(
                "INSERT INTO projects(root) VALUES('/repo/a');
                 INSERT INTO listed_projects(root) VALUES('/repo/a');
                 INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at) VALUES
                    ('phone','Phone','pk-phone','mobile',1,1),
                    ('owner','Owner PC','pk-owner','owner_pc',1,1);",
            )?;
            Ok(())
        })?;

        let mobile = Device {
            id: "phone",
            public_key: "pk-phone",
        };
        let owner = Device {
            id: "owner",
            public_key: "pk-owner",
        };
        let unpaired = Device {
            id: "unpaired",
            public_key: "pk-unpaired",
        };
        let wrong_key = Device {
            id: "phone",
            public_key: "pk-wrong",
        };

        for topic in ["auth", "quota", "attention", "*", "/repo/a"] {
            assert!(visible_topic(&st, &mobile, topic)?, "mobile: {topic}");
            assert!(visible_topic(&st, &owner, topic)?, "owner: {topic}");
            assert!(
                visible_topic(&st, &unpaired, topic).is_err(),
                "unpaired: {topic}"
            );
            assert!(
                visible_topic(&st, &wrong_key, topic).is_err(),
                "wrong_key: {topic}"
            );
        }
        assert!(!visible_topic(&st, &mobile, "/repo/unlisted")?);
        assert!(!visible_topic(&st, &owner, "/repo/unlisted")?);

        st.write_silent(|db| {
            db.execute("DELETE FROM remote_devices WHERE id='phone'", [])?;
            Ok(())
        })?;
        st.auth_cache.invalidate_device("phone");
        for topic in ["auth", "quota", "attention", "*"] {
            assert!(
                visible_topic(&st, &mobile, topic).is_err(),
                "revoked mobile: {topic}"
            );
            assert!(visible_topic(&st, &owner, topic)?, "owner: {topic}");
        }
        Ok(())
    }

    #[test]
    fn remote_agent_options_allows_empty_root_and_enforces_whitelist_for_non_empty_root()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.read(|db| {
            db.execute_batch(
                "INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at) VALUES
                    ('phone','Phone','pk-phone','mobile',1,1),
                    ('owner','Owner PC','pk-owner','owner_pc',1,1);",
            )?;
            Ok(())
        })?;

        let mobile = Device {
            id: "phone",
            public_key: "pk-phone",
        };
        let owner = Device {
            id: "owner",
            public_key: "pk-owner",
        };
        let unpaired = Device {
            id: "unpaired",
            public_key: "pk-unpaired",
        };

        for body in [
            json!({"provider": "unknown"}),
            json!({"root": null, "provider": "unknown"}),
            json!({"root": "", "provider": "unknown"}),
            json!({"root": " \t\r\n ", "provider": "unknown"}),
        ] {
            let unauth_err = request(&st, &unpaired, "/agent-options", body.clone()).unwrap_err();
            assert_eq!(unauth_err.to_string(), "设备尚未授权", "unpaired {body}");

            for device in [mobile, owner] {
                let err = request(&st, &device, "/agent-options", body.clone()).unwrap_err();
                assert_eq!(
                    err.to_string(),
                    "不支持查询 unknown 的模型目录",
                    "device {} body {body}",
                    device.id
                );
            }
        }

        for invalid in [json!(123), json!(true), json!([]), json!({})] {
            let body = json!({"root": invalid, "provider": "unknown"});
            for device in [mobile, owner] {
                let err = request(&st, &device, "/agent-options", body.clone()).unwrap_err();
                assert_eq!(
                    err.to_string(),
                    "字段 root 无效",
                    "device {} body {body}",
                    device.id
                );
            }
        }

        for device in [mobile, owner] {
            let unlisted_err = request(
                &st,
                &device,
                "/agent-options",
                json!({"root": "/repo/unlisted", "provider": "unknown"}),
            )
            .unwrap_err();
            assert_eq!(
                unlisted_err.to_string(),
                "仓库不在桌面列表中",
                "device {} unlisted",
                device.id
            );
        }

        st.read(|db| {
            db.execute_batch(
                "INSERT INTO projects(root) VALUES('/repo/listed');
                 INSERT INTO listed_projects(root) VALUES('/repo/listed');",
            )?;
            Ok(())
        })?;

        for device in [mobile, owner] {
            let listed_err = request(
                &st,
                &device,
                "/agent-options",
                json!({"root": "/repo/listed", "provider": "unknown"}),
            )
            .unwrap_err();
            assert_eq!(
                listed_err.to_string(),
                "不支持查询 unknown 的模型目录",
                "device {} listed",
                device.id
            );

            let padded_err = request(
                &st,
                &device,
                "/agent-options",
                json!({"root": " /repo/listed ", "provider": "unknown"}),
            )
            .unwrap_err();
            assert_eq!(
                padded_err.to_string(),
                "仓库不在桌面列表中",
                "device {} padded",
                device.id
            );

            let unlisted_err = request(
                &st,
                &device,
                "/agent-options",
                json!({"root": "/repo/unlisted", "provider": "unknown"}),
            )
            .unwrap_err();
            assert_eq!(
                unlisted_err.to_string(),
                "仓库不在桌面列表中",
                "device {} still unlisted",
                device.id
            );
        }

        Ok(())
    }

    #[test]
    fn remote_board_file_preview_enforces_device_and_listed_project_auth_for_original_and_thumbnail()
    -> Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use crate::repo::board::{
            self, BoardAuthorKind, BoardCircuitLimits, BoardPostInput, BoardPostKind,
        };
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;

        let mut png_bytes = Cursor::new(Vec::new());
        RgbImage::from_pixel(300, 180, Rgb([10, 200, 110]))
            .write_to(&mut png_bytes, ImageFormat::Png)?;
        let png_bytes = png_bytes.into_inner();
        let png_att =
            board::attachments::validate_attachment_bytes("shot.png", "", png_bytes.clone())?;
        let txt_att =
            board::attachments::validate_attachment_bytes("note.txt", "", b"plain".to_vec())?;

        let (listed_img, listed_txt, unlisted_img) = st.write_silent(|db| {
            db.execute_batch(
                "INSERT INTO projects(root) VALUES('/repo/listed'),('/repo/unlisted');
                 INSERT INTO listed_projects(root) VALUES('/repo/listed');
                 INSERT INTO sessions(id,root,goal,state,rev,branch,base) VALUES
                   ('s-listed','/repo/listed','listed','running',1,'main','base'),
                   ('s-unlisted','/repo/unlisted','unlisted','running',1,'main','base');
                 INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at) VALUES
                   ('phone','Phone','pk-phone','mobile',1,1),
                   ('owner','Owner PC','pk-owner','owner_pc',1,1);",
            )?;
            let p_listed = board::create_post_with_attachments(
                db,
                &BoardPostInput {
                    requirement: "s-listed".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Notice,
                    body: "listed shot".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &[png_att.clone(), txt_att],
                &BoardCircuitLimits::default(),
            )?;
            let p_unlisted = board::create_post_with_attachments(
                db,
                &BoardPostInput {
                    requirement: "s-unlisted".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Notice,
                    body: "unlisted shot".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &[png_att],
                &BoardCircuitLimits::default(),
            )?;
            Ok((
                p_listed.attachments[0].path.clone(),
                p_listed.attachments[1].path.clone(),
                p_unlisted.attachments[0].path.clone(),
            ))
        })?;

        let mobile = Device {
            id: "phone",
            public_key: "pk-phone",
        };
        let owner = Device {
            id: "owner",
            public_key: "pk-owner",
        };
        let unpaired = Device {
            id: "stranger",
            public_key: "pk-stranger",
        };

        // Unpaired device rejected.
        let unauth_err = request(
            &st,
            &unpaired,
            "/attachments/preview",
            json!({"path": listed_img}),
        )
        .unwrap_err();
        assert_eq!(unauth_err.to_string(), "设备尚未授权");

        for device in [mobile, owner] {
            // Original JSON preview allowed for listed repo.
            let orig = request(
                &st,
                &device,
                "/attachments/preview",
                json!({"path": listed_img}),
            )?;
            assert_eq!(orig["mime"], "image/png");
            assert_eq!(
                orig["dataUrl"],
                format!("data:image/png;base64,{}", STANDARD.encode(&png_bytes))
            );

            // Binary thumbnail preview allowed and bounded by maxDimension.
            let Response::Binary(packed) = request_response(
                &st,
                &device,
                "/attachments/preview",
                json!({"path": listed_img, "maxDimension": 100, "binary": true}),
                true,
            )?
            else {
                panic!("expected binary thumbnail response");
            };
            let mime_len = usize::from(packed[0]);
            let decoded = image::load_from_memory(&packed[1 + mime_len..])?;
            assert!(decoded.width() <= 100 && decoded.height() <= 100);

            // Non-image board-file rejected.
            assert!(
                request(
                    &st,
                    &device,
                    "/attachments/preview",
                    json!({"path": listed_txt}),
                )
                .is_err()
            );

            // Unlisted repo board-file rejected.
            let err = request(
                &st,
                &device,
                "/attachments/preview",
                json!({"path": unlisted_img}),
            )
            .unwrap_err();
            assert_eq!(err.to_string(), "无权读取公告板附件");

            // Empty board-file handle and local path rejected.
            assert!(
                request(
                    &st,
                    &device,
                    "/attachments/preview",
                    json!({"path": "board-file:"}),
                )
                .is_err()
            );
            assert!(
                request(
                    &st,
                    &device,
                    "/attachments/preview",
                    json!({"path": "/etc/passwd"}),
                )
                .is_err()
            );
        }

        // Removing the repo from listed_projects immediately revokes board-file preview.
        projects(&st, "/projects/remove", &json!({"root": "/repo/listed"}))?;
        let revoked_err = request(
            &st,
            &mobile,
            "/attachments/preview",
            json!({"path": listed_img}),
        )
        .unwrap_err();
        assert_eq!(revoked_err.to_string(), "无权读取公告板附件");
        Ok(())
    }

    #[test]
    fn remote_board_post_attachments_rollback_pin_and_memory_routes_enforce_auth() -> Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        let root_a = "/repo/listed-a";
        let root_b = "/repo/listed-b";
        let root_unlisted = "/repo/unlisted";
        {
            let mut repos = st.repos.lock().expect("repos lock");
            repos.insert(root_a.into(), json!({"root": root_a, "branch": "main"}));
            repos.insert(root_b.into(), json!({"root": root_b, "branch": "main"}));
        }

        let mut png_bytes = Cursor::new(Vec::new());
        RgbImage::from_pixel(6, 4, Rgb([40, 150, 240]))
            .write_to(&mut png_bytes, ImageFormat::Png)?;
        let png_bytes = png_bytes.into_inner();

        st.write_silent(|db| {
            db.execute_batch(
                "INSERT INTO projects(root) VALUES('/repo/listed-a'),('/repo/listed-b'),('/repo/unlisted');
                 INSERT INTO listed_projects(root) VALUES('/repo/listed-a'),('/repo/listed-b');
                 INSERT INTO sessions(id,root,goal,state,rev,branch,base) VALUES
                   ('sa1','/repo/listed-a','A1','running',1,'main','base'),
                   ('sa2','/repo/listed-a','A2','running',1,'main','base'),
                   ('sb1','/repo/listed-b','B1','running',1,'main','base'),
                   ('su1','/repo/unlisted','U1','running',1,'main','base');
                 INSERT INTO messages(id,requirement,role,content) VALUES(10,'sa1','user','m');
                 INSERT INTO message_files(id,message,name,mime,content) VALUES('mf-1',10,'msg.txt','text/plain','from-msg');
                 INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at) VALUES
                   ('phone','Phone','pk-phone','mobile',1,1),
                   ('owner','Owner PC','pk-owner','owner_pc',1,1);",
            )?;
            Ok(())
        })?;

        let mobile = Device {
            id: "phone",
            public_key: "pk-phone",
        };
        let owner = Device {
            id: "owner",
            public_key: "pk-owner",
        };
        let stranger = Device {
            id: "stranger",
            public_key: "pk-stranger",
        };

        // 1. Mobile uploads image + text, posts to board, and consumes staged files.
        let up_png = request(
            &st,
            &mobile,
            "/attachments/upload",
            json!({"name": "mob.png", "mime": "image/png", "data": STANDARD.encode(&png_bytes)}),
        )?;
        let h_png = field(&up_png, "handle")?.to_owned();
        let staged_png = st.dir.join("uploaded-files").join(&h_png);
        assert!(staged_png.is_file());

        let up_txt = request(
            &st,
            &mobile,
            "/attachments/upload",
            json!({"name": "mob.txt", "mime": "text/plain", "data": STANDARD.encode("hello mobile")}),
        )?;
        let h_txt = field(&up_txt, "handle")?.to_owned();

        let posted = request(
            &st,
            &mobile,
            "/coordinator",
            json!({
                "root": root_a,
                "requirement": "sa1",
                "action": "board-post",
                "kind": "contract",
                "body": "移动端上传附件发帖",
                "attachments": [&h_png, &h_txt],
                "pinned": false
            }),
        )?;
        assert!(!staged_png.exists());
        let post_id = posted["post"]["id"].as_i64().context("post.id")?;
        let post_atts = posted["post"]["attachments"].as_array().context("atts")?;
        assert_eq!(post_atts.len(), 2);
        let bf_png = field(&post_atts[0], "path")?.to_owned();
        assert!(bf_png.starts_with(crate::repo::board::BOARD_FILE_PREFIX));
        assert_eq!(post_atts[0]["mime"], "image/png");
        assert_eq!(post_atts[1]["name"], "mob.txt");
        assert_eq!(post_atts[1]["bytes"], 12);

        // 2. Owner PC mixes a fresh upload with reused board-file + repo-file in sa1.
        let up_owner = request(
            &st,
            &owner,
            "/attachments/upload",
            json!({"name": "owner.txt", "mime": "text/plain", "data": STANDARD.encode("owner")}),
        )?;
        let h_owner = field(&up_owner, "handle")?.to_owned();
        let mixed = request(
            &st,
            &owner,
            "/coordinator",
            json!({
                "root": root_a,
                "requirement": "sa1",
                "action": "board-post",
                "kind": "notice",
                "body": "混发复用",
                "attachments": [&bf_png, &h_owner, "repo-file:mf-1"]
            }),
        )?;
        let mixed_atts = mixed["post"]["attachments"].as_array().unwrap();
        assert_eq!(mixed_atts.len(), 3);
        assert_ne!(field(&mixed_atts[0], "path")?, bf_png.as_str());
        assert_eq!(mixed_atts[1]["name"], "owner.txt");
        assert_eq!(mixed_atts[2]["name"], "msg.txt");

        // 3. Partial failure rolls back staged upload without unlinking file on disk.
        let up_rb = request(
            &st,
            &mobile,
            "/attachments/upload",
            json!({"name": "keep.txt", "mime": "text/plain", "data": STANDARD.encode("keep")}),
        )?;
        let h_rb = field(&up_rb, "handle")?.to_owned();
        let staged_rb = st.dir.join("uploaded-files").join(&h_rb);
        assert!(
            request(
                &st,
                &mobile,
                "/coordinator",
                json!({
                    "root": root_a,
                    "requirement": "sa1",
                    "action": "board-post",
                    "kind": "notice",
                    "body": "should rollback",
                    "attachments": [&h_rb, "board-file:missing"]
                }),
            )
            .is_err()
        );
        assert!(staged_rb.is_file());
        request(&st, &mobile, "/attachments/cancel", json!({"handle": h_rb}))?;
        assert!(!staged_rb.exists());

        // Cross-session and cross-repo board-file reuse must fail.
        assert!(
            request(
                &st,
                &mobile,
                "/coordinator",
                json!({
                    "root": root_a,
                    "requirement": "sa2",
                    "action": "board-post",
                    "kind": "notice",
                    "body": "cross session",
                    "attachments": [&bf_png]
                }),
            )
            .is_err()
        );
        assert!(
            request(
                &st,
                &mobile,
                "/coordinator",
                json!({
                    "root": root_b,
                    "requirement": "sb1",
                    "action": "board-post",
                    "kind": "notice",
                    "body": "cross repo",
                    "attachments": [&bf_png]
                }),
            )
            .is_err()
        );

        // Remote board-pin works for authorized devices.
        let pinned = request(
            &st,
            &mobile,
            "/coordinator",
            json!({
                "root": root_a,
                "requirement": "sa1",
                "action": "board-pin",
                "postId": post_id,
                "pinned": true
            }),
        )?;
        assert_eq!(pinned["post"]["pinned"], true);

        // 4. All /memory/* routes enforce device grant, listed_projects, and session ownership.
        let unauth = request(&st, &stranger, "/memory/list", json!({"root": root_a})).unwrap_err();
        assert_eq!(unauth.to_string(), "设备尚未授权");

        let unlisted =
            request(&st, &mobile, "/memory/list", json!({"root": root_unlisted})).unwrap_err();
        assert_eq!(unlisted.to_string(), "仓库不在桌面列表中");

        // Cross-repo sourceSessionId and promote-board-post requirement are rejected.
        let cross_src = request(
            &st,
            &mobile,
            "/memory/create",
            json!({
                "root": root_a,
                "kind": "decision",
                "title": "cross",
                "body": "body",
                "sourceSessionId": "sb1"
            }),
        )
        .unwrap_err();
        assert_eq!(cross_src.to_string(), "会话不属于此仓库");

        let cross_promote = request(
            &st,
            &mobile,
            "/memory/promote-board-post",
            json!({"root": root_b, "requirement": "sa1", "postId": post_id}),
        )
        .unwrap_err();
        assert_eq!(cross_promote.to_string(), "会话不属于此仓库");

        // Full /memory/* workflow over remote_storage succeeds for mobile and owner_pc.
        let mem = request(
            &st,
            &mobile,
            "/memory/create",
            json!({
                "root": root_a,
                "kind": "convention",
                "title": "远端创建记忆",
                "body": "初始正文",
                "status": "proposed",
                "tags": ["mobile"]
            }),
        )?;
        let mem_id = field(&mem, "id")?.to_owned();
        assert_eq!(mem["status"], "proposed");

        let activated = request(
            &st,
            &owner,
            "/memory/set-status",
            json!({"root": root_a, "id": mem_id, "status": "active"}),
        )?;
        assert_eq!(activated["status"], "active");

        let edited = request(
            &st,
            &mobile,
            "/memory/update",
            json!({"root": root_a, "id": mem_id, "body": "修订正文"}),
        )?;
        assert_eq!(edited["body"], "修订正文");

        let pinned_mem = request(
            &st,
            &mobile,
            "/memory/pin",
            json!({"root": root_a, "id": mem_id, "pinned": true}),
        )?;
        assert_eq!(pinned_mem["pinned"], true);

        let sup = request(
            &st,
            &owner,
            "/memory/supersede",
            json!({
                "root": root_a,
                "id": mem_id,
                "title": "远端创建记忆 v2",
                "body": "新版正文"
            }),
        )?;
        assert_eq!(sup["superseded"]["status"], "superseded");
        assert_eq!(sup["replacement"]["supersedesId"], mem_id);

        let promoted = request(
            &st,
            &mobile,
            "/memory/promote-board-post",
            json!({
                "root": root_a,
                "requirement": "sa1",
                "postId": post_id
            }),
        )?;
        assert_eq!(promoted["sourcePostId"], post_id);

        let list = request(
            &st,
            &mobile,
            "/memory/list",
            json!({"root": root_a, "statuses": ["active"]}),
        )?;
        assert_eq!(list.as_array().unwrap().len(), 2);

        let md = request(
            &st,
            &mobile,
            "/memory/export-markdown",
            json!({"root": root_a, "scope": "active_only"}),
        )?;
        assert!(field(&md, "markdown")?.contains("远端创建记忆 v2"));

        // Removing root_a from listed_projects immediately revokes /memory/* access.
        projects(&st, "/projects/remove", &json!({"root": root_a}))?;
        let revoked = request(&st, &mobile, "/memory/list", json!({"root": root_a})).unwrap_err();
        assert_eq!(revoked.to_string(), "仓库不在桌面列表中");
        Ok(())
    }
}
