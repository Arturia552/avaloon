use crate::{
    repo::{
        board::BoardAuthorKind,
        memory::{
            self, CreateRepoMemoryInput, MemoryExportScope, PromoteBoardPostInput, RepoMemoryKind,
            RepoMemoryQuery, RepoMemoryStatus, SupersedeRepoMemoryInput, UpdateRepoMemoryInput,
        },
    },
    state::{State, field},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::str::FromStr;

pub(crate) const LIST_ROUTE: &str = "/memory/list";
pub(crate) const CREATE_ROUTE: &str = "/memory/create";
pub(crate) const UPDATE_ROUTE: &str = "/memory/update";
pub(crate) const SET_STATUS_ROUTE: &str = "/memory/set-status";
pub(crate) const PIN_ROUTE: &str = "/memory/pin";
pub(crate) const SUPERSEDE_ROUTE: &str = "/memory/supersede";
pub(crate) const PROMOTE_BOARD_POST_ROUTE: &str = "/memory/promote-board-post";
pub(crate) const EXPORT_MARKDOWN_ROUTE: &str = "/memory/export-markdown";

pub(crate) fn is_route(path: &str) -> bool {
    matches!(
        path,
        LIST_ROUTE
            | CREATE_ROUTE
            | UPDATE_ROUTE
            | SET_STATUS_ROUTE
            | PIN_ROUTE
            | SUPERSEDE_ROUTE
            | PROMOTE_BOARD_POST_ROUTE
            | EXPORT_MARKDOWN_ROUTE
    )
}

fn required_root(body: &Value) -> Result<&str> {
    let root = field(body, "root")?;
    ensure!(!root.trim().is_empty(), "缺少字段 root");
    Ok(root)
}

fn required_str_any<'a>(body: &'a Value, keys: &[&str], primary: &str) -> Result<&'a str> {
    for &key in keys {
        if let Some(val) = body.get(key).filter(|v| !v.is_null()) {
            let s = val
                .as_str()
                .with_context(|| format!("字段 {key} 无效"))?
                .trim();
            ensure!(!s.is_empty(), "缺少字段 {primary}");
            return Ok(s);
        }
    }
    bail!("缺少字段 {primary}")
}

fn parse_enum<T: FromStr>(raw: &str, label: &str) -> Result<T> {
    raw.trim()
        .parse::<T>()
        .map_err(|_| anyhow::anyhow!("无效的{label}: {raw}"))
}

fn parse_optional_enum<T: FromStr>(
    body: &Value,
    key: &str,
    label: &str,
) -> Result<Option<T>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => Ok(Some(parse_enum(raw, label)?)),
        Some(_) => bail!("字段 {key} 无效"),
    }
}

fn parse_enum_vec<T: FromStr>(
    body: &Value,
    plural: &str,
    singular: &str,
    label: &str,
) -> Result<Vec<T>> {
    if let Some(val) = body.get(plural).filter(|v| !v.is_null()) {
        let arr = val
            .as_array()
            .with_context(|| format!("字段 {plural} 必须为字符串数组"))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let raw = item
                .as_str()
                .with_context(|| format!("字段 {plural} 元素必须为字符串"))?;
            out.push(parse_enum(raw, label)?);
        }
        return Ok(out);
    }
    if let Some(single) = parse_optional_enum(body, singular, label)? {
        return Ok(vec![single]);
    }
    Ok(Vec::new())
}

fn parse_optional_string(body: &Value, key: &str) -> Result<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => bail!("字段 {key} 无效"),
    }
}

fn parse_optional_bool(body: &Value, key: &str) -> Result<Option<bool>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_bool()
                .with_context(|| format!("字段 {key} 必须为布尔值"))?,
        )),
    }
}

fn parse_optional_i64(body: &Value, key: &str) -> Result<Option<i64>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_i64()
                .with_context(|| format!("字段 {key} 必须为整数"))?,
        )),
    }
}

fn parse_optional_usize(body: &Value, key: &str) -> Result<Option<usize>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let raw = v
                .as_u64()
                .with_context(|| format!("字段 {key} 必须为非负整数"))?;
            Ok(Some(
                usize::try_from(raw).with_context(|| format!("字段 {key} 超出范围"))?,
            ))
        }
    }
}

fn parse_optional_string_vec(body: &Value, key: &str) -> Result<Option<Vec<String>>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .with_context(|| format!("字段 {key} 元素必须为字符串"))
            })
            .collect::<Result<Vec<_>>>()
            .map(Some),
        Some(_) => bail!("字段 {key} 必须为字符串数组"),
    }
}

fn parse_export_scope(body: &Value) -> Result<MemoryExportScope> {
    match body.get("scope") {
        None | Some(Value::Null) => Ok(MemoryExportScope::ActiveOnly),
        Some(Value::String(raw)) => match raw.trim() {
            "" | "active_only" | "activeOnly" | "active" => Ok(MemoryExportScope::ActiveOnly),
            "active_and_proposed" | "activeAndProposed" => {
                Ok(MemoryExportScope::ActiveAndProposed)
            }
            "all" => Ok(MemoryExportScope::All),
            other => bail!("无效的导出范围: {other}"),
        },
        Some(_) => bail!("字段 scope 无效"),
    }
}

pub(crate) fn handle_route(st: &State, route: &str, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let root = required_root(body)?;
    match route {
        LIST_ROUTE => {
            let query = RepoMemoryQuery {
                statuses: parse_enum_vec(body, "statuses", "status", "仓库记忆状态")?,
                kinds: parse_enum_vec(body, "kinds", "kind", "仓库记忆类型")?,
                tag: parse_optional_string(body, "tag")?,
                search: parse_optional_string(body, "search")?,
                pinned_only: parse_optional_bool(body, "pinnedOnly")?.unwrap_or(false),
                limit: parse_optional_usize(body, "limit")?,
            };
            let items = st.read_snapshot(|db| memory::list(db, root, &query))?;
            Ok(serde_json::to_value(items)?)
        }
        CREATE_ROUTE => {
            let kind: RepoMemoryKind = parse_enum(field(body, "kind")?, "仓库记忆类型")?;
            let input = CreateRepoMemoryInput {
                kind,
                title: field(body, "title")?.to_owned(),
                body: field(body, "body")?.to_owned(),
                tags: parse_optional_string_vec(body, "tags")?.unwrap_or_default(),
                pinned: parse_optional_bool(body, "pinned")?.unwrap_or(false),
                status: parse_optional_enum(body, "status", "仓库记忆状态")?,
                source_session_id: parse_optional_string(body, "sourceSessionId")?,
                source_post_id: parse_optional_i64(body, "sourcePostId")?,
                supersedes_id: parse_optional_string(body, "supersedesId")?,
                author_kind: parse_optional_enum::<BoardAuthorKind>(
                    body,
                    "authorKind",
                    "记忆作者角色",
                )?,
                author_key: parse_optional_string(body, "authorKey")?,
            };
            let created = st.write(root, |db| memory::create(db, root, &input))?;
            Ok(serde_json::to_value(created)?)
        }
        UPDATE_ROUTE => {
            let memory_id = required_str_any(body, &["id", "memoryId"], "id")?;
            let input = UpdateRepoMemoryInput {
                kind: parse_optional_enum(body, "kind", "仓库记忆类型")?,
                title: parse_optional_string(body, "title")?,
                body: parse_optional_string(body, "body")?,
                tags: parse_optional_string_vec(body, "tags")?,
                pinned: parse_optional_bool(body, "pinned")?,
            };
            let updated = st.write(root, |db| memory::update(db, root, memory_id, &input))?;
            Ok(serde_json::to_value(updated)?)
        }
        SET_STATUS_ROUTE => {
            let memory_id = required_str_any(body, &["id", "memoryId"], "id")?;
            let status: RepoMemoryStatus = parse_enum(field(body, "status")?, "仓库记忆状态")?;
            let updated = st.write(root, |db| memory::set_status(db, root, memory_id, status))?;
            Ok(serde_json::to_value(updated)?)
        }
        PIN_ROUTE => {
            let memory_id = required_str_any(body, &["id", "memoryId"], "id")?;
            let pinned = body
                .get("pinned")
                .and_then(Value::as_bool)
                .context("字段 pinned 必须为布尔值")?;
            let updated = st.write(root, |db| memory::set_pinned(db, root, memory_id, pinned))?;
            Ok(serde_json::to_value(updated)?)
        }
        SUPERSEDE_ROUTE => {
            let target_id =
                required_str_any(body, &["id", "targetId", "supersedesId"], "id")?;
            let input = SupersedeRepoMemoryInput {
                kind: parse_optional_enum(body, "kind", "仓库记忆类型")?,
                title: field(body, "title")?.to_owned(),
                body: field(body, "body")?.to_owned(),
                tags: parse_optional_string_vec(body, "tags")?,
                pinned: parse_optional_bool(body, "pinned")?,
                source_session_id: parse_optional_string(body, "sourceSessionId")?,
                source_post_id: parse_optional_i64(body, "sourcePostId")?,
                author_kind: parse_optional_enum::<BoardAuthorKind>(
                    body,
                    "authorKind",
                    "记忆作者角色",
                )?,
                author_key: parse_optional_string(body, "authorKey")?,
            };
            let outcome = st.write(root, |db| memory::supersede(db, root, target_id, &input))?;
            Ok(serde_json::to_value(outcome)?)
        }
        PROMOTE_BOARD_POST_ROUTE => {
            let requirement =
                required_str_any(body, &["requirement", "sessionId"], "requirement")?;
            let post_id = body
                .get("postId")
                .and_then(Value::as_i64)
                .context("缺少有效的 postId")?;
            let input = PromoteBoardPostInput {
                kind: parse_optional_enum(body, "kind", "仓库记忆类型")?,
                title: parse_optional_string(body, "title")?,
                body: parse_optional_string(body, "body")?,
                tags: parse_optional_string_vec(body, "tags")?.unwrap_or_default(),
                pinned: parse_optional_bool(body, "pinned")?,
                status: parse_optional_enum(body, "status", "仓库记忆状态")?,
                author_kind: parse_optional_enum::<BoardAuthorKind>(
                    body,
                    "authorKind",
                    "记忆作者角色",
                )?,
                author_key: parse_optional_string(body, "authorKey")?,
            };
            let promoted = st.write(root, |db| {
                memory::promote_board_post(db, root, requirement, post_id, &input)
            })?;
            Ok(serde_json::to_value(promoted)?)
        }
        EXPORT_MARKDOWN_ROUTE => {
            let scope = parse_export_scope(body)?;
            let markdown = st.read_snapshot(|db| memory::export_markdown(db, root, scope))?;
            Ok(json!({ "markdown": markdown }))
        }
        _ => bail!("未知仓库记忆操作 {route}"),
    }
}
