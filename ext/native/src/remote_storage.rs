use crate::{
    bridge,
    state::{State, field, now},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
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

enum AuthorizedPreview {
    StoredHandle,
    LocalFile(PathBuf),
}

fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    haystack
        .as_bytes()
        .windows(needle_lower.len())
        .any(|win| win.eq_ignore_ascii_case(needle_lower.as_bytes()))
}

fn haystack_may_contain_image_ext(haystack: &str) -> bool {
    ["png", "jpg", "jpeg", "gif", "bmp", "webp"]
        .iter()
        .any(|ext| contains_ascii_ci(haystack, ext))
}

fn build_image_reference_candidates(raw_path: &str, resolved: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |s: String| {
        if !s.is_empty() && !out.iter().any(|existing| existing == &s) {
            out.push(s);
        }
    };
    if let Some(native) = resolved.to_str() {
        push_unique(native.to_owned());
        let slash = native.replace('\\', "/");
        push_unique(slash.clone());
        if crate::files::is_windows_drive_absolute(&slash) {
            push_unique(format!("/{slash}"));
        }
        let trimmed_slash = slash.trim_start_matches('/');
        push_unique(format!("file:///{trimmed_slash}"));
        push_unique(format!("file://localhost/{trimmed_slash}"));
        if slash.contains(' ') {
            let space_encoded = slash.replace(' ', "%20");
            if crate::files::is_windows_drive_absolute(&space_encoded) {
                push_unique(format!("/{space_encoded}"));
            }
            let trimmed_enc = space_encoded.trim_start_matches('/');
            push_unique(format!("file:///{trimmed_enc}"));
            push_unique(format!("file://localhost/{trimmed_enc}"));
        }
    }
    if let Ok(file_url) = url::Url::from_file_path(resolved) {
        let encoded = file_url.as_str().to_owned();
        if let Some(rest) = encoded.strip_prefix("file:///") {
            push_unique(format!("file://localhost/{rest}"));
        }
        push_unique(encoded);
    }
    let raw_trimmed = raw_path.trim();
    if matches!(
        crate::files::parse_local_path(raw_trimmed),
        Ok(crate::files::ParsedLocalPath::Absolute(_))
    ) {
        push_unique(raw_trimmed.to_owned());
        let stripped = crate::files::strip_query_and_fragment(raw_trimmed);
        if !stripped.is_empty()
            && stripped != raw_trimmed
            && token_resolves_to_image(stripped, resolved)
        {
            push_unique(stripped.to_owned());
        }
    }
    out
}

fn match_has_path_boundaries(haystack: &str, start: usize, end: usize, needle: &str) -> bool {
    let before_ok = if start == 0 {
        true
    } else {
        let prev = haystack[..start].chars().next_back().unwrap_or(' ');
        if prev.is_alphanumeric() || matches!(prev, '_' | '-' | '.' | '%') {
            false
        } else if needle.starts_with('/')
            || needle.starts_with('\\')
            || needle
                .as_bytes()
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"file:"))
        {
            !matches!(prev, '/' | '\\' | ':')
        } else {
            !matches!(prev, '/' | '\\')
        }
    };
    if !before_ok {
        return false;
    }
    if end == haystack.len() {
        return true;
    }
    let mut chars = haystack[end..].chars();
    let next = chars.next().unwrap_or(' ');
    if next.is_alphanumeric() || matches!(next, '_' | '-' | '/' | '\\' | '%') {
        false
    } else if next == '.' {
        !chars.next().is_some_and(char::is_alphanumeric)
    } else {
        true
    }
}

fn contains_candidate_with_boundaries(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    #[cfg(windows)]
    {
        // ASCII case-folding preserves UTF-8 byte offsets 1-to-1.
        let hay_lower = haystack.to_ascii_lowercase();
        let needle_lower = needle.to_ascii_lowercase();
        let mut offset = 0;
        while let Some(rel) = hay_lower[offset..].find(&needle_lower) {
            let start = offset + rel;
            let end = start + needle_lower.len();
            if match_has_path_boundaries(haystack, start, end, needle) {
                return true;
            }
            offset = start + 1;
            while offset < hay_lower.len() && !hay_lower.is_char_boundary(offset) {
                offset += 1;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        let mut offset = 0;
        while let Some(rel) = haystack[offset..].find(needle) {
            let start = offset + rel;
            let end = start + needle.len();
            if match_has_path_boundaries(haystack, start, end, needle) {
                return true;
            }
            offset = start + 1;
            while offset < haystack.len() && !haystack.is_char_boundary(offset) {
                offset += 1;
            }
        }
        false
    }
}

fn parsed_abs_matches_resolved(parsed: crate::files::ParsedLocalPath, resolved: &Path) -> bool {
    let crate::files::ParsedLocalPath::Absolute(path) = parsed else {
        return false;
    };
    if !path.is_absolute() {
        return false;
    }
    if crate::files::canonical_paths_equal(&path, resolved) {
        return true;
    }
    crate::files::canonicalize_local_path(&path)
        .is_ok_and(|canon| crate::files::canonical_paths_equal(&canon, resolved))
}

fn token_resolves_to_image(token: &str, resolved: &Path) -> bool {
    let trimmed = token.trim().trim_end_matches([
        '.', ',', ';', '。', '，', '、', '；', '：', '）', '】', '」', '』', '”', '’',
    ]);
    if trimmed.is_empty() || !haystack_may_contain_image_ext(trimmed) {
        return false;
    }
    if crate::files::parse_local_path(trimmed)
        .is_ok_and(|parsed| parsed_abs_matches_resolved(parsed, resolved))
    {
        return true;
    }
    !trimmed
        .as_bytes()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file:"))
        && crate::files::parse_local_path_literal(trimmed)
            .is_ok_and(|parsed| parsed_abs_matches_resolved(parsed, resolved))
}

fn extracted_links_reference_image(haystack: &str, resolved: &Path) -> bool {
    let bytes = haystack.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b']' && bytes[i + 1] == b'(' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'<' {
                let start = j + 1;
                if let Some(close_rel) = bytes[start..]
                    .iter()
                    .position(|&b| b == b'>' || b == b'\n' || b == b'\r')
                {
                    let end = start + close_rel;
                    if bytes[end] == b'>'
                        && token_resolves_to_image(&haystack[start..end], resolved)
                    {
                        return true;
                    }
                    i = end + 1;
                    continue;
                }
            } else {
                let start = j;
                let mut depth = 0usize;
                let mut end = start;
                while end < bytes.len() {
                    match bytes[end] {
                        b'(' => depth += 1,
                        b')' => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                        }
                        b if b.is_ascii_whitespace() => break,
                        _ => {}
                    }
                    end += 1;
                }
                if end > start && token_resolves_to_image(&haystack[start..end], resolved) {
                    return true;
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    let mut pos = 0;
    while pos + 7 <= bytes.len() {
        if bytes[pos..pos + 7].eq_ignore_ascii_case(b"file://") {
            let mut end = pos + 7;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_whitespace()
                    || matches!(b, b')' | b']' | b'>' | b'"' | b'\'' | b'`' | b',' | b';')
                {
                    break;
                }
                end += 1;
            }
            if haystack.is_char_boundary(pos)
                && haystack.is_char_boundary(end)
                && token_resolves_to_image(&haystack[pos..end], resolved)
            {
                return true;
            }
            pos = end;
            continue;
        }
        pos += 1;
    }
    false
}

fn text_references_image(haystack: &str, candidates: &[String], resolved: &Path) -> bool {
    if haystack.is_empty() || !haystack_may_contain_image_ext(haystack) {
        return false;
    }
    candidates
        .iter()
        .any(|needle| contains_candidate_with_boundaries(haystack, needle))
        || extracted_links_reference_image(haystack, resolved)
}

fn json_value_references_image(value: &Value, candidates: &[String], resolved: &Path) -> bool {
    match value {
        Value::String(s) => text_references_image(s, candidates, resolved),
        Value::Array(items) => items
            .iter()
            .any(|item| json_value_references_image(item, candidates, resolved)),
        Value::Object(map) => map
            .values()
            .any(|val| json_value_references_image(val, candidates, resolved)),
        _ => false,
    }
}

fn json_or_text_references_image(raw: &str, candidates: &[String], resolved: &Path) -> bool {
    if raw.is_empty() || !haystack_may_contain_image_ext(raw) {
        return false;
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(value) => json_value_references_image(&value, candidates, resolved),
        Err(_) => text_references_image(raw, candidates, resolved),
    }
}

fn session_references_image(
    db: &Connection,
    requirement: &str,
    raw_path: &str,
    resolved: &Path,
) -> Result<bool> {
    // Imported handoff sessions cannot vouch for arbitrary host paths outside the repository.
    let Some((handoff_from_pc, analysis, question)) = db
        .query_row(
            "SELECT handoff_from_pc, analysis, question FROM sessions WHERE id=?",
            [requirement],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(false);
    };
    if handoff_from_pc.is_some() {
        return Ok(false);
    }

    let candidates = build_image_reference_candidates(raw_path, resolved);

    if analysis
        .as_deref()
        .is_some_and(|text| text_references_image(text, &candidates, resolved))
        || question
            .as_deref()
            .is_some_and(|text| text_references_image(text, &candidates, resolved))
    {
        return Ok(true);
    }

    // Exclude remote user messages (`author_device IS NOT NULL`) so a remote device cannot
    // self-vouch arbitrary host image paths outside the repository via `/coordinator` discuss.
    {
        let mut stmt = db.prepare_cached(
            "SELECT content, discussion FROM messages
             WHERE requirement=? AND NOT (role='user' AND author_device IS NOT NULL)
               AND (length(content)>0 OR (discussion IS NOT NULL AND length(discussion)>0))",
        )?;
        let mut rows = stmt.query([requirement])?;
        while let Some(row) = rows.next()? {
            let content: String = row.get(0)?;
            let discussion: Option<String> = row.get(1)?;
            if text_references_image(&content, &candidates, resolved)
                || discussion
                    .as_deref()
                    .is_some_and(|raw| json_or_text_references_image(raw, &candidates, resolved))
            {
                return Ok(true);
            }
        }
    }

    // Exclude user-authored board posts (e.g. remote `wake-task` notes) because `board_posts`
    // does not track `author_device`.
    {
        let mut stmt = db.prepare_cached(
            "SELECT body FROM board_posts
             WHERE requirement=? AND author_kind != 'user' AND length(body)>0",
        )?;
        let mut rows = stmt.query([requirement])?;
        while let Some(row) = rows.next()? {
            let body: String = row.get(0)?;
            if text_references_image(&body, &candidates, resolved) {
                return Ok(true);
            }
        }
    }

    {
        let mut stmt = db.prepare_cached(
            "SELECT event FROM timeline WHERE requirement=? AND length(event)>0",
        )?;
        let mut rows = stmt.query([requirement])?;
        while let Some(row) = rows.next()? {
            let event: String = row.get(0)?;
            if json_or_text_references_image(&event, &candidates, resolved) {
                return Ok(true);
            }
        }
    }

    {
        let mut stmt = db.prepare_cached(
            "SELECT content FROM timeline_outputs WHERE requirement=? AND length(content)>0",
        )?;
        let mut rows = stmt.query([requirement])?;
        while let Some(row) = rows.next()? {
            let content: String = row.get(0)?;
            if text_references_image(&content, &candidates, resolved) {
                return Ok(true);
            }
        }
    }

    {
        let mut stmt = db.prepare_cached(
            "SELECT error FROM tasks WHERE requirement=? AND error IS NOT NULL AND length(error)>0",
        )?;
        let mut rows = stmt.query([requirement])?;
        while let Some(row) = rows.next()? {
            let error: String = row.get(0)?;
            if text_references_image(&error, &candidates, resolved) {
                return Ok(true);
            }
        }
    }

    {
        let mut stmt = db.prepare_cached(
            "SELECT summary, findings FROM candidate_reviews WHERE requirement=?",
        )?;
        let mut rows = stmt.query([requirement])?;
        while let Some(row) = rows.next()? {
            let summary: Option<String> = row.get(0)?;
            let findings: String = row.get(1)?;
            if summary
                .as_deref()
                .is_some_and(|text| text_references_image(text, &candidates, resolved))
                || json_or_text_references_image(&findings, &candidates, resolved)
            {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

fn authorized_preview_path(
    db: &Connection,
    st: &State,
    body: &Value,
) -> Result<AuthorizedPreview> {
    let raw_path = field(body, "path")?;
    if let Some(board_id) = raw_path.strip_prefix(crate::repo::board::BOARD_FILE_PREFIX) {
        ensure!(!board_id.is_empty(), "无效的公告板附件标识");
        crate::repo::board::attachments::load_file_for_listed_project(db, board_id)?
            .context("无权读取公告板附件")?;
        return Ok(AuthorizedPreview::StoredHandle);
    }
    if let Some(id) = raw_path.strip_prefix(crate::uploads::REPO_FILE_PREFIX) {
        let slot = if let Some(reference) = id.strip_prefix("legacy/") {
            Some(reference.split_once('/').context("需要消息附件标识")?)
        } else if let Some(reference) = id.strip_prefix("legacy:") {
            Some(reference.split_once(':').context("需要消息附件标识")?)
        } else {
            None
        };
        if let Some((message, index)) = slot {
            let index: usize = index.parse().context("无效附件索引")?;
            // Only native desktop sends recorded local paths. Imported messages cannot vouch for a path on this host.
            let raw: String = db
                .query_row(
                    "SELECT m.attachments FROM messages m
                     JOIN sessions s ON s.id=m.requirement JOIN listed_projects USING(root)
                     WHERE m.id=? AND m.role='user' AND m.author_device IS NULL AND s.handoff_from_pc IS NULL",
                    [message.parse::<i64>()?],
                    |r| r.get(0),
                )
                .context("无权读取仓库附件")?;
            let attachments = crate::repo::viewmodel::parse_attachments(Some(&raw));
            let item = attachments.get(index).context("图片不可用")?;
            let path = field(item, "path")?;
            let local = Path::new(path);
            ensure!(
                local.is_absolute() && crate::files::image_mime(local).is_some(),
                "附件不是桌面图片"
            );
            return Ok(AuthorizedPreview::LocalFile(local.to_path_buf()));
        }
        db.query_row(
            "SELECT 1 FROM message_files f JOIN messages m ON m.id=f.message
             JOIN sessions s ON s.id=m.requirement JOIN listed_projects USING(root) WHERE f.id=?",
            [id],
            |_| Ok(()),
        )
        .context("无权读取仓库附件")?;
        return Ok(AuthorizedPreview::StoredHandle);
    }

    let canonical_root = authorized_root(db, field(body, "root")?)?;
    let requirement = crate::files::optional_non_empty_str(body, "requirement")?;
    if let Some(rid) = requirement {
        authorize_session(db, &canonical_root, rid)?;
    }

    let resolved = crate::files::resolve_local_path_in_db(
        db,
        st,
        raw_path,
        Some(&canonical_root),
        requirement,
    )?;
    ensure!(
        !crate::files::path_has_git_dir_component(&resolved),
        "禁止访问 .git 内部文件"
    );
    let meta = fs::metadata(&resolved).context("图片不存在或无法访问")?;
    ensure!(meta.is_file(), "目标不是普通文件");
    ensure!(crate::files::image_mime(&resolved).is_some(), "文件不是图片");

    let allowed_roots =
        crate::files::session_search_roots(db, st, &canonical_root, requirement)?;
    let in_allowed_root = allowed_roots
        .iter()
        .any(|base| crate::files::canonical_path_within(base, &resolved));
    let referenced_in_session = !in_allowed_root
        && match requirement {
            Some(rid) => session_references_image(db, rid, raw_path, &resolved)?,
            None => false,
        };
    ensure!(in_allowed_root || referenced_in_session, "无权读取图片");
    Ok(AuthorizedPreview::LocalFile(resolved))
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

/// Filters change notifications for an authenticated connection, including after revocation.
pub fn visible_topic(st: &State, device: &Device<'_>, topic: &str) -> Result<bool> {
    st.read_snapshot(|db| {
        let _ = authorize_grant(db, device)?;
        if matches!(
            topic,
            "attention"
                | "auth"
                | "quota"
                | crate::repo::predict::CONFIG_TOPIC
                | crate::repo::pet::TOPIC
                | "*"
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
    enum RemoteMediaSource {
        StagedFile {
            name: String,
            mime: String,
            path: std::path::PathBuf,
        },
        RepoDiskBlob {
            name: String,
            mime: String,
            content: String,
        },
    }
    let (grant, upload_image, preview_local_file, remote_media) = st.read_snapshot(|db| {
        let grant = authorize_grant(db, device)?;
        ensure!(body.is_object(), "请求格式无效");
        let mut preview_local = None;
        let mut remote_media = None;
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
                                | "set-reviewer-enabled"
                                | "set-reviewer-config"
                                | "rebase"
                                | "resolve"
                                | "diff"
                                | "wake-task"
                                | "commit-workspace"
                                | "rollback-direct-task"
                                | "promote-direct"
                                | "promote-queued"
                                | "recall-queued"
                                | "delete-queued"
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
            route if crate::repo::pet::is_route(route) => {
                let raw_root = body
                    .get("root")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let req_id = body
                    .get("requirement")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if route == crate::repo::pet::FORAGE_ROUTE {
                    let canonical = authorized_root(db, field(&body, "root")?)?;
                    body["root"] = json!(canonical);
                    if let Some(rid) = req_id.as_deref() {
                        authorize_session(db, &canonical, rid)?;
                    }
                } else if let Some(root_str) = raw_root.as_deref() {
                    let canonical = authorized_root(db, root_str)?;
                    body["root"] = json!(canonical);
                    if let Some(rid) = req_id.as_deref() {
                        authorize_session(db, &canonical, rid)?;
                    }
                } else if req_id.is_some() {
                    bail!("指定 requirement 时必须同时提供 root");
                }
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
            route if crate::repo::canvas::is_route(route) => {
                let canonical = authorized_root(db, field(&body, "root")?)?;
                body["root"] = json!(canonical);
                let rid = field(&body, "requirement")?.trim().to_owned();
                ensure!(!rid.is_empty(), "缺少字段 requirement");
                authorize_session(db, &canonical, &rid)?;
                body["requirement"] = json!(rid);
            }
            "/apk/start" | "/apk/status" | "/apk/chunk" | "/apk/received" => {}
            "/attachments/upload" | "/attachments/cancel" => {}
            "/attachments/preview" => {
                if body.get("handle").is_some() {
                    let img =
                        crate::uploads::read_image(db, st, device.id, field(&body, "handle")?)?;
                    return Ok((grant, Some(img), None, None));
                }
                if let AuthorizedPreview::LocalFile(local) = authorized_preview_path(db, st, &body)?
                {
                    preview_local = Some(local);
                }
            }
            "/attachments/media" => {
                ensure!(
                    binary && body["binary"] == true,
                    "远端媒体播放需要二进制传输通道"
                );
                if let Some(handle) = crate::files::optional_non_empty_str(&body, "handle")? {
                    let (name, mime, _size, path) =
                        crate::uploads::read_media(db, st, device.id, handle)?;
                    return Ok((
                        grant,
                        None,
                        None,
                        Some(RemoteMediaSource::StagedFile { name, mime, path }),
                    ));
                }
                let raw_path = field(&body, "path")?;
                let Some(fid) = raw_path.strip_prefix(crate::uploads::REPO_FILE_PREFIX) else {
                    bail!("远端禁止读取任意本地媒体路径");
                };
                ensure!(!fid.is_empty(), "仓库附件标识无效");
                let req_root = match crate::files::optional_non_empty_str(&body, "root")? {
                    Some(r) => Some(authorized_root(db, r)?),
                    None => None,
                };
                let req_session = crate::files::optional_non_empty_str(&body, "requirement")?;
                if let (Some(r), Some(sid)) = (req_root.as_deref(), req_session) {
                    authorize_session(db, r, sid)?;
                }
                let (name, mime, content, file_root, file_session): (
                    String,
                    String,
                    String,
                    String,
                    String,
                ) = if let Some(row) = db
                    .query_row(
                        "SELECT f.name, f.mime, f.content, s.root, s.id
                         FROM message_files f
                         JOIN messages m ON m.id = f.message
                         JOIN sessions s ON s.id = m.requirement
                         JOIN listed_projects USING(root)
                         WHERE f.id = ?",
                        [fid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()?
                {
                    row
                } else {
                    db.query_row(
                        "SELECT qf.name, qf.mime, qf.content, s.root, s.id
                         FROM native_queued_files qf
                         JOIN sessions s ON s.id = qf.requirement
                         JOIN listed_projects USING(root)
                         WHERE qf.id = ?",
                        [fid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .context("无权读取仓库媒体附件")?
                };
                if let Some(r) = req_root.as_deref() {
                    ensure!(file_root == r, "无权读取仓库媒体附件");
                }
                if let Some(sid) = req_session {
                    ensure!(file_session == sid, "无权读取仓库媒体附件");
                }
                ensure!(crate::uploads::is_media_mime(&mime), "文件不是音视频");
                remote_media = Some(RemoteMediaSource::RepoDiskBlob {
                    name,
                    mime,
                    content,
                });
            }
            _ => bail!("此操作仅限桌面"),
        }
        Ok((grant, None, preview_local, remote_media))
    })?;

    if let Some((mime, bytes)) = upload_image {
        return crate::files::image_response(&mime, &bytes, &body, binary);
    }
    if let Some(source) = remote_media {
        return match source {
            RemoteMediaSource::StagedFile { name, mime, path } => {
                crate::files::media_file_response(st, &path, &name, &mime, &body, true)
            }
            RemoteMediaSource::RepoDiskBlob {
                name,
                mime,
                content,
            } => {
                let disk_path = crate::uploads::disk_blob_path(st, &content)?;
                crate::files::media_file_response(st, &disk_path, &name, &mime, &body, true)
            }
        };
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
        if let Some(local) = preview_local_file {
            return crate::files::preview_local_file(&local, &body, binary);
        }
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
    fn remote_board_write_actions_rejected_and_memory_routes_enforce_auth() -> Result<()> {
        use crate::repo::board::{
            self, BoardAuthorKind, BoardCircuitLimits, BoardPostInput, BoardPostKind,
        };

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

        let post_id = st.write_silent(|db| {
            db.execute_batch(
                "INSERT INTO projects(root) VALUES('/repo/listed-a'),('/repo/listed-b'),('/repo/unlisted');
                 INSERT INTO listed_projects(root) VALUES('/repo/listed-a'),('/repo/listed-b');
                 INSERT INTO sessions(id,root,goal,state,rev,branch,base) VALUES
                   ('sa1','/repo/listed-a','A1','running',1,'main','base'),
                   ('sb1','/repo/listed-b','B1','running',1,'main','base'),
                   ('su1','/repo/unlisted','U1','running',1,'main','base');
                 INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at) VALUES
                   ('phone','Phone','pk-phone','mobile',1,1),
                   ('owner','Owner PC','pk-owner','owner_pc',1,1);",
            )?;
            let post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "sa1".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body: "协作契约正文".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            Ok(post.id)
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

        // 1. Remote board-post and board-pin are rejected for all remote devices.
        for device in [mobile, owner] {
            let post_err = request(
                &st,
                &device,
                "/coordinator",
                json!({
                    "root": root_a,
                    "requirement": "sa1",
                    "action": "board-post",
                    "kind": "notice",
                    "body": "远端发帖应被拒绝"
                }),
            )
            .unwrap_err();
            assert_eq!(post_err.to_string(), "此操作仅限桌面");

            let pin_err = request(
                &st,
                &device,
                "/coordinator",
                json!({
                    "root": root_a,
                    "requirement": "sa1",
                    "action": "board-pin",
                    "postId": post_id,
                    "pinned": true
                }),
            )
            .unwrap_err();
            assert_eq!(pin_err.to_string(), "此操作仅限桌面");
        }
        st.read(|db| {
            let posts = board::list_all_posts(db, "sa1")?;
            assert_eq!(posts.len(), 1);
            assert_eq!(posts[0].id, post_id);
            assert!(!posts[0].pinned);
            Ok(())
        })?;

        // 2. All /memory/* routes enforce device grant, listed_projects, and session ownership.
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

    #[test]
    fn remote_preview_authorizes_repo_worktree_and_session_referenced_images_while_blocking_unauthorized()
    -> Result<()> {
        use crate::repo::board::{
            self, BoardAuthorKind, BoardCircuitLimits, BoardPostInput, BoardPostKind,
        };
        use base64::{Engine, engine::general_purpose::STANDARD};
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let make_png = |r: u8, g: u8, b: u8| -> Result<Vec<u8>> {
            let mut out = Cursor::new(Vec::new());
            RgbImage::from_pixel(160, 100, Rgb([r, g, b])).write_to(&mut out, ImageFormat::Png)?;
            Ok(out.into_inner())
        };

        let base = tempfile::tempdir()?;
        let state_dir = base.path().join("state");
        let st = State::open(&state_dir)?;

        let listed_repo = base.path().join("listed-repo");
        let unlisted_repo = base.path().join("unlisted-repo");
        let cand_wt = base
            .path()
            .join(".worktrees")
            .join("listed-repo")
            .join("candidate-12345678");
        let outside = base.path().join("outside").join("agent output");
        fs::create_dir_all(listed_repo.join("assets"))?;
        fs::create_dir_all(listed_repo.join(".git"))?;
        fs::create_dir_all(listed_repo.join("src"))?;
        fs::create_dir_all(unlisted_repo.join("assets"))?;
        fs::create_dir_all(cand_wt.join("assets"))?;
        fs::create_dir_all(&outside)?;

        let repo_png = make_png(10, 20, 30)?;
        let wt_png = make_png(40, 50, 60)?;
        let msg_png = make_png(70, 80, 90)?;
        let board_png = make_png(100, 110, 120)?;
        let timeline_png = make_png(130, 140, 150)?;
        let other_png = make_png(160, 170, 180)?;
        let secret_png = make_png(190, 200, 210)?;

        fs::write(listed_repo.join("assets").join("repo.png"), &repo_png)?;
        fs::write(listed_repo.join(".git").join("hidden.png"), &secret_png)?;
        fs::write(listed_repo.join("src").join("lib.rs"), "pub fn hi() {}")?;
        fs::write(
            unlisted_repo.join("assets").join("unlisted.png"),
            &secret_png,
        )?;
        fs::write(cand_wt.join("assets").join("wt.png"), &wt_png)?;

        let msg_img = outside.join("会话 图.png");
        let board_img = outside.join("board.png");
        let timeline_img = outside.join("timeline.png");
        let other_img = outside.join("other_session.png");
        let secret_img = outside.join("unreferenced.png");
        let injected_img = outside.join("remote_injected.png");
        let outside_txt = outside.join("note.txt");
        fs::write(&msg_img, &msg_png)?;
        fs::write(&board_img, &board_png)?;
        fs::write(&timeline_img, &timeline_png)?;
        fs::write(&other_img, &other_png)?;
        fs::write(&secret_img, &secret_png)?;
        fs::write(&injected_img, &secret_png)?;
        fs::write(&outside_txt, "not an image")?;

        let listed_root = crate::files::canonicalize_local_path(&listed_repo)?
            .to_string_lossy()
            .into_owned();
        let unlisted_root = crate::files::canonicalize_local_path(&unlisted_repo)?
            .to_string_lossy()
            .into_owned();
        let cand_dir = crate::files::canonicalize_local_path(&cand_wt)?
            .to_string_lossy()
            .into_owned();
        let msg_canon = crate::files::canonicalize_local_path(&msg_img)?;
        let board_canon = crate::files::canonicalize_local_path(&board_img)?;
        let timeline_canon = crate::files::canonicalize_local_path(&timeline_img)?;
        let other_canon = crate::files::canonicalize_local_path(&other_img)?;
        let secret_canon = crate::files::canonicalize_local_path(&secret_img)?;
        let injected_canon = crate::files::canonicalize_local_path(&injected_img)?;
        let git_hidden_canon =
            crate::files::canonicalize_local_path(&listed_repo.join(".git").join("hidden.png"))?;
        let outside_txt_canon = crate::files::canonicalize_local_path(&outside_txt)?;

        let msg_file_url = url::Url::from_file_path(&msg_canon)
            .expect("msg file url")
            .to_string();
        let board_slash = board_canon.to_string_lossy().replace('\\', "/");
        let timeline_native = timeline_canon.to_string_lossy().into_owned();
        let other_url = url::Url::from_file_path(&other_canon)
            .expect("other file url")
            .to_string();
        let injected_url = url::Url::from_file_path(&injected_canon)
            .expect("injected file url")
            .to_string();
        let git_hidden_url = url::Url::from_file_path(&git_hidden_canon)
            .expect("git hidden url")
            .to_string();
        let outside_txt_url = url::Url::from_file_path(&outside_txt_canon)
            .expect("outside txt url")
            .to_string();

        st.write_silent(|db| {
            db.execute(
                "INSERT INTO projects(root) VALUES(?), (?)",
                params![&listed_root, &unlisted_root],
            )?;
            db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&listed_root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,dir) VALUES
                   ('s1',?,'listed-1','running',1,'main','base',?),
                   ('s2',?,'listed-2','running',1,'main','base',NULL),
                   ('su',?,'unlisted','running',1,'main','base',NULL)",
                params![&listed_root, &cand_dir, &listed_root, &unlisted_root],
            )?;
            db.execute(
                "INSERT INTO worktrees(id,requirement,dir,base,task) VALUES('wt1','s1',?,'base',NULL)",
                [&cand_dir],
            )?;
            db.execute_batch(
                "INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at) VALUES
                   ('phone','Phone','pk-phone','mobile',1,1),
                   ('owner','Owner PC','pk-owner','owner_pc',1,1);",
            )?;
            // Lead message referencing generated image, plus git/txt paths that must still stay blocked.
            let lead_md = format!(
                "已生成预览：![图]({msg_file_url}?v=1)\n内部：{git_hidden_url}\n文本：{outside_txt_url}"
            );
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s1','lead',?)",
                [&lead_md],
            )?;
            // Remote user message must not self-vouch arbitrary host image files.
            let remote_md = format!("请看 {injected_url}");
            db.execute(
                "INSERT INTO messages(requirement,role,content,author_device) VALUES('s1','user',?,'phone')",
                [&remote_md],
            )?;
            // Other session message referencing other_img.
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s2','lead',?)",
                [&format!("![other]({other_url})")],
            )?;
            // Board post referencing board_img.
            board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s1".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Worker,
                    author_task_id: None,
                    author_key: "ui-worker".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Handoff,
                    body: format!("截图已输出到 {board_slash}"),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            // Timeline JSON event referencing timeline_img (verifies JSON escaping decode).
            let evt = json!({
                "kind": "summary",
                "text": format!("saved screenshot to {timeline_native}"),
            })
            .to_string();
            db.execute(
                "INSERT INTO timeline(requirement,at,event) VALUES('s1',100,?)",
                [&evt],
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

        for device in [mobile, owner] {
            // (a) Repository relative image allowed.
            let repo_res = request(
                &st,
                &device,
                "/attachments/preview",
                json!({ "path": "assets/repo.png", "root": listed_root }),
            )?;
            assert_eq!(
                repo_res["dataUrl"],
                format!("data:image/png;base64,{}", STANDARD.encode(&repo_png))
            );

            // (a) Session managed worktree relative image allowed (and binary thumbnail works).
            let Response::Binary(packed) = request_response(
                &st,
                &device,
                "/attachments/preview",
                json!({
                    "path": "assets/wt.png",
                    "root": listed_root,
                    "requirement": "s1",
                    "maxDimension": 80,
                    "binary": true
                }),
                true,
            )?
            else {
                panic!("expected binary response");
            };
            let mime_len = usize::from(packed[0]);
            let decoded = image::load_from_memory(&packed[1 + mime_len..])?;
            assert!(decoded.width() <= 80 && decoded.height() <= 80);

            // (b) Session-referenced outside images in messages / board_posts / timeline allowed.
            for (path_val, expected_bytes) in [
                (format!("{msg_file_url}#L1"), &msg_png),
                (board_canon.to_string_lossy().into_owned(), &board_png),
                (timeline_native.clone(), &timeline_png),
            ] {
                let res = request(
                    &st,
                    &device,
                    "/attachments/preview",
                    json!({ "path": path_val, "root": listed_root, "requirement": "s1" }),
                )?;
                assert_eq!(
                    res["dataUrl"],
                    format!("data:image/png;base64,{}", STANDARD.encode(expected_bytes))
                );
            }

            // Rejections: unreferenced outside image, cross-session image, missing requirement for
            // outside image, remote-user self-vouched image, unlisted repo, mismatched requirement,
            // .git internals, parent traversal, and non-image files.
            for (label, body) in [
                (
                    "unreferenced outside",
                    json!({ "path": secret_canon.to_string_lossy(), "root": listed_root, "requirement": "s1" }),
                ),
                (
                    "other session image",
                    json!({ "path": other_url, "root": listed_root, "requirement": "s1" }),
                ),
                (
                    "outside image without requirement",
                    json!({ "path": msg_file_url, "root": listed_root }),
                ),
                (
                    "remote user self-vouched image",
                    json!({ "path": injected_url, "root": listed_root, "requirement": "s1" }),
                ),
                (
                    "unlisted repo",
                    json!({ "path": "assets/unlisted.png", "root": unlisted_root }),
                ),
                (
                    "cross-repo requirement",
                    json!({ "path": "assets/repo.png", "root": listed_root, "requirement": "su" }),
                ),
                (
                    "relative .git image",
                    json!({ "path": ".git/hidden.png", "root": listed_root, "requirement": "s1" }),
                ),
                (
                    "absolute .git image even if referenced",
                    json!({ "path": git_hidden_url, "root": listed_root, "requirement": "s1" }),
                ),
                (
                    "parent traversal",
                    json!({ "path": "../outside/agent output/board.png", "root": listed_root, "requirement": "s1" }),
                ),
                (
                    "non-image repo file",
                    json!({ "path": "src/lib.rs", "root": listed_root, "requirement": "s1" }),
                ),
                (
                    "non-image outside file even if referenced",
                    json!({ "path": outside_txt_url, "root": listed_root, "requirement": "s1" }),
                ),
            ] {
                assert!(
                    request(&st, &device, "/attachments/preview", body).is_err(),
                    "expected rejection for {label} ({})",
                    device.id
                );
            }

            // /open-local-path remains desktop-only and rejected over remote_storage.
            let open_err = request(
                &st,
                &device,
                "/open-local-path",
                json!({ "path": listed_root }),
            )
            .unwrap_err();
            assert_eq!(open_err.to_string(), "此操作仅限桌面");
        }

        Ok(())
    }

    #[test]
    fn remote_preview_blocks_user_board_posts_handoff_sessions_and_allows_discussion_and_hash_images()
    -> Result<()> {
        use crate::repo::board::{
            self, BoardAuthorKind, BoardCircuitLimits, BoardPostInput, BoardPostKind,
        };
        use base64::{Engine, engine::general_purpose::STANDARD};
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let make_png = |r: u8, g: u8, b: u8| -> Result<Vec<u8>> {
            let mut out = Cursor::new(Vec::new());
            RgbImage::from_pixel(96, 64, Rgb([r, g, b])).write_to(&mut out, ImageFormat::Png)?;
            Ok(out.into_inner())
        };

        let base = tempfile::tempdir()?;
        let st = State::open(&base.path().join("state"))?;

        let listed_repo = base.path().join("listed-repo");
        let handoff_wt = base
            .path()
            .join(".worktrees")
            .join("listed-repo")
            .join("candidate-87654321");
        let outside = base.path().join("outside");
        fs::create_dir_all(listed_repo.join("assets"))?;
        fs::create_dir_all(handoff_wt.join("assets"))?;
        fs::create_dir_all(&outside)?;

        let repo_png = make_png(11, 22, 33)?;
        let wt_png = make_png(44, 55, 66)?;
        let wake_png = make_png(77, 88, 99)?;
        let disc_png = make_png(111, 122, 133)?;
        let remote_disc_png = make_png(144, 155, 166)?;
        let handoff_outside_png = make_png(177, 188, 199)?;
        let hash_png = make_png(210, 120, 30)?;
        let unref_hash_png = make_png(30, 120, 210)?;

        fs::write(listed_repo.join("assets").join("in_repo.png"), &repo_png)?;
        fs::write(handoff_wt.join("assets").join("in_wt.png"), &wt_png)?;
        let wake_img = outside.join("user_post_wake.png");
        let disc_img = outside.join("discussion_shot.png");
        let remote_disc_img = outside.join("remote_discussion_shot.png");
        let handoff_outside_img = outside.join("handoff_outside.png");
        let hash_img = outside.join("file#1.png");
        let unref_hash_img = outside.join("file#2.png");
        fs::write(&wake_img, &wake_png)?;
        fs::write(&disc_img, &disc_png)?;
        fs::write(&remote_disc_img, &remote_disc_png)?;
        fs::write(&handoff_outside_img, &handoff_outside_png)?;
        fs::write(&hash_img, &hash_png)?;
        fs::write(&unref_hash_img, &unref_hash_png)?;

        let listed_root = crate::files::canonicalize_local_path(&listed_repo)?
            .to_string_lossy()
            .into_owned();
        let handoff_wt_dir = crate::files::canonicalize_local_path(&handoff_wt)?
            .to_string_lossy()
            .into_owned();
        let wake_canon = crate::files::canonicalize_local_path(&wake_img)?;
        let disc_canon = crate::files::canonicalize_local_path(&disc_img)?;
        let remote_disc_canon = crate::files::canonicalize_local_path(&remote_disc_img)?;
        let handoff_outside_canon = crate::files::canonicalize_local_path(&handoff_outside_img)?;
        let hash_canon = crate::files::canonicalize_local_path(&hash_img)?;
        let unref_hash_canon = crate::files::canonicalize_local_path(&unref_hash_img)?;

        let wake_url = url::Url::from_file_path(&wake_canon)
            .expect("wake url")
            .to_string();
        let disc_native = disc_canon.to_string_lossy().into_owned();
        let remote_disc_url = url::Url::from_file_path(&remote_disc_canon)
            .expect("remote disc url")
            .to_string();
        let handoff_outside_url = url::Url::from_file_path(&handoff_outside_canon)
            .expect("handoff outside url")
            .to_string();
        let hash_url = url::Url::from_file_path(&hash_canon)
            .expect("hash url")
            .to_string();
        let truncated_prefix = unref_hash_canon
            .parent()
            .expect("outside parent")
            .join("file");
        let truncated_prefix_str = truncated_prefix.to_string_lossy().replace('\\', "/");

        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&listed_root])?;
            db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&listed_root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,dir,handoff_from_pc) VALUES
                   ('s-local',?,'local','running',1,'main','base',NULL,NULL),
                   ('s-handoff',?,'imported','running',1,'main','base',?,'peer-pc-1')",
                params![&listed_root, &listed_root, &handoff_wt_dir],
            )?;
            db.execute(
                "INSERT INTO worktrees(id,requirement,dir,base,task)
                 VALUES('wt-ho','s-handoff',?,'base',NULL)",
                [&handoff_wt_dir],
            )?;
            db.execute_batch(
                "INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at) VALUES
                   ('phone','Phone','pk-phone','mobile',1,1),
                   ('owner','Owner PC','pk-owner','owner_pc',1,1);",
            )?;
            // 1. User-authored board post (as created by remote `wake-task`) must NOT vouch for outside images.
            board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-local".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::User,
                    author_task_id: None,
                    author_key: "user".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Notice,
                    body: format!("请查看 {wake_url}"),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            // 2. Lead message with empty `content` and discussion JSON referencing `disc_img`.
            let disc_json = json!({
                "round": {
                    "summary": format!("讨论摘要附图：![disc]({disc_native})"),
                }
            })
            .to_string();
            db.execute(
                "INSERT INTO messages(requirement,role,content,discussion) VALUES('s-local','lead','',?)",
                [&disc_json],
            )?;
            // 3. Remote user message with `discussion` must still be excluded.
            let remote_disc_json = json!({ "summary": remote_disc_url }).to_string();
            db.execute(
                "INSERT INTO messages(requirement,role,content,discussion,author_device)
                 VALUES('s-local','user','',?,'phone')",
                [&remote_disc_json],
            )?;
            // 4. Lead message referencing `%23`-encoded `file#1.png` and mentioning unrelated `<outside>/file`.
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s-local','lead',?)",
                [&format!("图：![h]({hash_url})；前缀：{truncated_prefix_str}")],
            )?;
            // 5. Imported handoff session referencing `handoff_outside_img` across messages, board_posts, and timeline.
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s-handoff','lead',?)",
                [&format!("![imported]({handoff_outside_url})")],
            )?;
            board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-handoff".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Notice,
                    body: format!("imported board ref: {handoff_outside_url}"),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            db.execute(
                "INSERT INTO timeline(requirement,at,event) VALUES('s-handoff',100,?)",
                [&json!({"kind": "summary", "text": handoff_outside_url}).to_string()],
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

        for device in [mobile, owner] {
            // Discussion JSON referenced image on native session is allowed.
            let disc_res = request(
                &st,
                &device,
                "/attachments/preview",
                json!({
                    "path": disc_native,
                    "root": listed_root,
                    "requirement": "s-local"
                }),
            )?;
            assert_eq!(
                disc_res["dataUrl"],
                format!("data:image/png;base64,{}", STANDARD.encode(&disc_png))
            );

            // `#` filename referenced as `file%231.png` works both via decoded bare path and file:// URL.
            for hash_req in [
                hash_canon.to_string_lossy().into_owned(),
                hash_url.clone(),
            ] {
                let res = request(
                    &st,
                    &device,
                    "/attachments/preview",
                    json!({
                        "path": hash_req,
                        "root": listed_root,
                        "requirement": "s-local"
                    }),
                )?;
                assert_eq!(
                    res["dataUrl"],
                    format!("data:image/png;base64,{}", STANDARD.encode(&hash_png))
                );
            }

            // Repo and managed worktree images remain allowed for handed-off sessions.
            for (rel_path, expected) in [
                ("assets/in_repo.png", &repo_png),
                ("assets/in_wt.png", &wt_png),
            ] {
                let res = request(
                    &st,
                    &device,
                    "/attachments/preview",
                    json!({
                        "path": rel_path,
                        "root": listed_root,
                        "requirement": "s-handoff"
                    }),
                )?;
                assert_eq!(
                    res["dataUrl"],
                    format!("data:image/png;base64,{}", STANDARD.encode(expected))
                );
            }

            // Rejections: user board_post (`wake-task`), remote user discussion, imported handoff
            // outside image, unreferenced `file#2.png`, and UNC/device paths.
            for (label, body) in [
                (
                    "user-authored board post wake-task bypass",
                    json!({ "path": wake_url, "root": listed_root, "requirement": "s-local" }),
                ),
                (
                    "remote user discussion self-vouch",
                    json!({ "path": remote_disc_url, "root": listed_root, "requirement": "s-local" }),
                ),
                (
                    "handoff imported session outside image",
                    json!({ "path": handoff_outside_url, "root": listed_root, "requirement": "s-handoff" }),
                ),
                (
                    "unreferenced file#2.png despite truncated prefix mention",
                    json!({
                        "path": unref_hash_canon.to_string_lossy(),
                        "root": listed_root,
                        "requirement": "s-local"
                    }),
                ),
                (
                    "UNC path",
                    json!({ "path": r"\\host\share\a.png", "root": listed_root, "requirement": "s-local" }),
                ),
                (
                    "protocol-relative path",
                    json!({ "path": "//cdn.example.com/a.png", "root": listed_root, "requirement": "s-local" }),
                ),
                (
                    "Windows device path",
                    json!({ "path": r"\\.\pipe\a.png", "root": listed_root, "requirement": "s-local" }),
                ),
            ] {
                assert!(
                    request(&st, &device, "/attachments/preview", body).is_err(),
                    "expected rejection for {label} ({})",
                    device.id
                );
            }
        }

        Ok(())
    }
}
