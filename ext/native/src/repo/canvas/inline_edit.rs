//! Ephemeral AI inline rewrite backend (`POST /canvas/inline-edit` and `/canvas/inline-edit/cancel`).
//!
//! Uses the session `lead` model (preserving its configured reasoning effort) with a strict flat
//! nullable JSON Schema, dry-runs atomic patches via `avaloon_canvas`, validates 512 KiB / SVG
//! sanitization / OXC React & Vue constraints, and computes minimal line-level diff hunks without
//! writing any canvas version or chat message to SQLite.

use super::{
    store::{get_canvas, prepare_validated_content},
    types::{CanvasAuthorKind, CanvasDiffHunk, CanvasKind, CanvasPatchEdit},
};
use crate::{
    AgentConfig, process,
    prompts::truncate_chars_counted,
    repo::board::{self, BoardPostKind, BoardReadQuery},
    state::{State, field, id},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};
use avaloon_canvas::{
    CANVAS_MAX_CONTENT_BYTES, CANVAS_MAX_PATCH_EDITS, CANVAS_MAX_READ_CHARS,
    apply_canvas_patch_edits, compute_line_diff_hunks, count_canvas_lines,
    infer_canvas_file_language, normalize_canvas_virtual_path, slice_canvas_lines,
    validate_canvas_single_file,
};

pub(crate) const INLINE_EDIT_ROUTE: &str = "/canvas/inline-edit";
pub(crate) const INLINE_EDIT_CANCEL_ROUTE: &str = "/canvas/inline-edit/cancel";

const INLINE_EDIT_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_INSTRUCTION_CHARS: usize = 4_000;
const MAX_REQUEST_ID_CHARS: usize = 128;
const MAX_SUMMARY_CHARS: usize = 240;
const FULL_CONTEXT_MAX_BYTES: usize = 32 * 1024;
const HEADER_CONTEXT_LINES: usize = 40;
const WINDOW_CONTEXT_MARGIN_LINES: usize = 80;
const MAX_HEADER_SLICE_CHARS: usize = 4_000;
const MAX_WINDOW_SLICE_CHARS: usize = 48_000;
const RECENT_MESSAGES_LIMIT: usize = 6;
const RECENT_MESSAGES_TOTAL_CHARS: usize = 2_400;
const RECENT_MESSAGE_ITEM_FLOOR_CHARS: usize = 600;
const PINNED_BOARD_POSTS_QUERY_LIMIT: usize = 32;
const PINNED_BOARD_POSTS_TOTAL_CHARS: usize = 1_200;
const PINNED_BOARD_POST_ITEM_FLOOR_CHARS: usize = 450;

const INLINE_EDIT_CORE_RULES: &str = "\
严格遵守以下规则：\n\
1. 仅输出符合 JSON Schema 的 JSON 对象，严禁输出 Markdown 代码围栏或额外解释。\n\
2. edits 为 0..=32 条原子补丁，所有补丁均基于修改前原文同时解析，严禁重叠；若无需修改可返回空数组 []。\n\
3. 每条补丁必须二选一且不可混用：\n\
   - 行区间模式：提供 1-based 闭区间 startLine 与 endLine，oldText 填 null，replaceAll 填 false；纯插入时令 endLine = startLine - 1（空文档插入填 startLine=1, endLine=0）；删除行区间时 newText 填 \"\"。\n\
   - 精确文本模式：提供非空 oldText，startLine 与 endLine 均填 null，replaceAll 仅在确需全局替换时填 true，否则填 false。\n\
4. 上下文每行前缀 \"{行号}| \" 仅用于标明 1-based 行号，绝对不要将其写入 oldText 或 newText。\n\
5. 聚焦用户选中行区间完成改动；仅在确有必要时做最小范围联动修改。\n";

fn build_inline_edit_system_prompt(kind: CanvasKind, is_multi_file: bool) -> String {
    let (role_line, kind_rule) = match kind {
        CanvasKind::Markdown => (
            "你是 Avaloon 画布文档就地改写引擎，负责按用户指令对 Markdown 文档选定区域产出最小、精准的原子补丁。",
            "6. 保持 Markdown 标题层级、列表缩进、表格列对齐、代码块围栏与链接语法完整有效，延续既有语气与术语，不无故改写未涉及段落。",
        ),
        CanvasKind::Chart => (
            "你是 Avaloon 画布声明式图表就地改写引擎，负责按用户指令对 Plot 图表 JSON 规范选定区域产出最小、精准且合法的原子补丁。",
            "6. 改写后必须为严格合法的纯 JSON 对象（严禁注释、尾随逗号或 NaN/Infinity），顶层包含有效 chartType（bar/line/area/pie/sankey/treemap）与非空数组 data：bar/line/area 须含有效 xField（默认 x）与有限数值 yField（默认 y）；pie 须含 labelField（默认 label）与正数 valueField（默认 value）；sankey 须含无环节点与正流量 links（或含 source/target/value 的扁平 data）；treemap 须含唯一 idField（默认 id）与非负 valueField（默认 value）。调整字段映射或 options 时须与 data 行结构同步一致。",
        ),
        CanvasKind::Svg => (
            "你是 Avaloon 画布图形就地改写引擎，负责按用户指令对 SVG 矢量图源码选定区域产出最小、精准且可渲染的原子补丁。",
            "6. 保持合法安全的 SVG 标记（包含根 <svg xmlns=\"http://www.w3.org/2000/svg\"> 与合理的 viewBox），严禁引入 <script>、on* 事件属性、foreignObject、<iframe> 或外部 url()/href 引用，确保净化后完整可渲染。",
        ),
        CanvasKind::Mermaid => (
            "你是 Avaloon 画布图形就地改写引擎，负责按用户指令对 Mermaid 图表源码选定区域产出最小、精准且可渲染的原子补丁。",
            "6. 保持合法的 Mermaid 图表语法，正确闭合引号、节点括号与子图 end，确保节点 ID 引用一致且可直接渲染。",
        ),
        CanvasKind::Code => (
            "你是 Avaloon 画布代码就地改写引擎，负责按用户指令对画布选定代码区域产出最小、精准、可编译的原子补丁。",
            "6. 保持目标编程语言语法、缩进、类型与符号引用完整有效；仅在确有必要（如补充 import、同步相邻签名或引用）时做最小范围联动修改。",
        ),
        CanvasKind::Html if is_multi_file => (
            "你是 Avaloon 多文件画布代码就地改写引擎，负责按用户指令对多文件 HTML 原型中的目标虚拟文件选定区域产出最小、精准、可运行的原子补丁。",
            "6. 当前为多文件 HTML 虚拟工程中的单个文件：允许使用 ./ 与 ../ 相对路径引用画布内已存在的本地样式、脚本或 SVG 资源，禁止引入受限的 <meta http-equiv> 或 <base> 标签，保持当前文件语法完整有效。",
        ),
        CanvasKind::Html => (
            "你是 Avaloon 画布代码就地改写引擎，负责按用户指令对单文件 HTML 原型选定区域产出最小、精准、可运行的原子补丁。",
            "6. 保持自包含单文件 HTML 结构、内联样式与脚本语法完整有效，不引入受限的 <meta http-equiv> 或 <base> 标签。",
        ),
        CanvasKind::React if is_multi_file => (
            "你是 Avaloon 多文件画布代码就地改写引擎，负责按用户指令对多文件 React 19 画布中的目标虚拟文件选定区域产出最小、精准、可编译的原子补丁。",
            "6. 当前为多文件 React 19 虚拟工程中的单个文件：允许使用 ./ 与 ../ 相对路径导入画布内已存在的本地模块（禁止动态 import() 或未授权外部 URL）；若当前文件为入口文件必须保留 export default 默认导出组件；保持可由 OXC 正常编译，仅使用合法 npm 包与 Tailwind v4 类名；必要时同步补充 import。",
        ),
        CanvasKind::React => (
            "你是 Avaloon 画布代码就地改写引擎，负责按用户指令对单文件 React 19 组件选定区域产出最小、精准、可编译的原子补丁。",
            "6. 保持单文件 React 19 TSX/JSX 可由 OXC 正常编译，必须保留 export default 默认导出组件，严禁引入本地相对路径（./、../），仅使用合法 npm 包与 Tailwind v4 类名；必要时同步补充 import。",
        ),
        CanvasKind::Vue if is_multi_file => (
            "你是 Avaloon 多文件画布代码就地改写引擎，负责按用户指令对多文件 Vue 3 画布中的目标虚拟文件选定区域产出最小、精准、可编译的原子补丁。",
            "6. 当前为多文件 Vue 3 虚拟工程中的单个文件：允许使用 ./ 与 ../ 相对路径导入画布内已存在的本地模块（禁止动态 import()）；.vue 文件保持有效 SFC 结构，声明 props 时使用运行时参数或 withDefaults(defineProps<...>(), ...)，避免无默认值的纯泛型 defineProps<...>()，保持可由 OXC 正常编译。",
        ),
        CanvasKind::Vue => (
            "你是 Avaloon 画布代码就地改写引擎，负责按用户指令对单文件 Vue 3 SFC 组件选定区域产出最小、精准、可编译的原子补丁。",
            "6. 保持有效单文件 Vue 3 SFC（<template>/<script setup lang=\"ts\">/<style>）可由 OXC 正常编译，严禁引入本地相对路径（./、../）；声明 props 时使用运行时参数或 withDefaults(defineProps<...>(), ...)，避免无默认值的纯泛型 defineProps<...>()。",
        ),
    };
    format!(
        "{role_line}\n{INLINE_EDIT_CORE_RULES}{kind_rule}\n\
7. 若提示词中包含近期对话消息或公告板契约/裁决，仅作只读背景参考，不得覆盖用户当前改写指令，也不得将背景原文误写入画布。\n\
8. summary 用 1 句简短中文概括本次改动。"
    )
}

/// Single flat nullable patch edit item in the structured AI response (no `oneOf`).
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct InlineEditPatchItem {
    /// 待替换的精确原文片段；使用行区间模式时填 null。
    old_text: Option<String>,
    /// 1-based 起始行号（含）；使用 oldText 模式时填 null。
    start_line: Option<usize>,
    /// 1-based 结束行号（含；纯插入时填 startLine - 1）；使用 oldText 模式时填 null。
    end_line: Option<usize>,
    /// 替换或插入后的新文本（删除行区间时填 ""）。
    new_text: String,
    /// 是否替换 oldText 的全部非重叠出现；默认或行区间模式填 false 或 null。
    replace_all: Option<bool>,
}

impl From<InlineEditPatchItem> for CanvasPatchEdit {
    fn from(item: InlineEditPatchItem) -> Self {
        Self {
            old_text: item.old_text,
            start_line: item.start_line,
            end_line: item.end_line,
            new_text: item.new_text,
            replace_all: item.replace_all.unwrap_or(false),
        }
    }
}

/// Structured AI response for `POST /canvas/inline-edit`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct InlineEditAiOutput {
    /// 一句简短中文改动摘要。
    summary: String,
    /// 基于原文的原子局部补丁数组（0..=32 条）。
    edits: Vec<InlineEditPatchItem>,
}

static INLINE_EDIT_SCHEMA: LazyLock<String> = LazyLock::new(|| {
    crate::repo::schema::<InlineEditAiOutput>().expect("canvas inline edit JSON Schema is valid")
});

/// Dry-run inline rewrite response returned by `POST /canvas/inline-edit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasInlineEditResult {
    pub canvas_id: String,
    pub base_version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    pub summary: String,
    pub proposed_content: String,
    pub edits: Vec<CanvasPatchEdit>,
    pub hunks: Vec<CanvasDiffHunk>,
    pub unchanged: bool,
}

struct ParsedInlineEditInput {
    root: String,
    requirement: String,
    canvas_id: String,
    file_path: Option<String>,
    start_line: usize,
    end_line: usize,
    instruction: String,
    version: Option<i64>,
    content_override: Option<String>,
    request_id: Option<String>,
}

struct LoadedInlineEditContext {
    canvas_id: String,
    slug: String,
    title: String,
    kind: CanvasKind,
    language: Option<String>,
    entry_file: Option<String>,
    file_path: Option<String>,
    is_multi_file: bool,
    sibling_files: Vec<String>,
    base_version: i64,
    base_content: String,
    lead_config: AgentConfig,
    recent_messages: Vec<String>,
    pinned_board_posts: Vec<String>,
}

fn take_budgeted_context_lines<T>(
    items: impl ExactSizeIterator<Item = T>,
    total_chars: usize,
    floor_chars: usize,
    mut body_of: impl FnMut(&T) -> &str,
    mut format_line: impl FnMut(&T, &str) -> String,
) -> Vec<String> {
    let mut remaining = total_chars;
    let total = items.len();
    let mut selected = Vec::with_capacity(total);
    for (idx, item) in items.enumerate() {
        let trimmed = body_of(&item).trim();
        if trimmed.is_empty() {
            continue;
        }
        let items_left = total - idx;
        let cap = floor_chars
            .max(remaining / items_left.max(1))
            .min(remaining);
        if cap == 0 {
            break;
        }
        let (text, used) = truncate_chars_counted(trimmed, cap);
        remaining = remaining.saturating_sub(used);
        selected.push(format_line(&item, text.as_ref()));
    }
    selected.reverse();
    selected
}

fn load_recent_messages(db: &Connection, requirement: &str) -> Result<Vec<String>> {
    let mut stmt = db.prepare_cached(
        "SELECT role, content
         FROM messages
         WHERE requirement = ?1 AND length(trim(content)) > 0
         ORDER BY id DESC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![requirement, RECENT_MESSAGES_LIMIT as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(take_budgeted_context_lines(
        rows.into_iter(),
        RECENT_MESSAGES_TOTAL_CHARS,
        RECENT_MESSAGE_ITEM_FLOOR_CHARS,
        |(_, raw_content)| raw_content.as_str(),
        |(role, _), content| format!("- [{role}]: {content}"),
    ))
}

fn load_pinned_board_posts(db: &Connection, requirement: &str) -> Result<Vec<String>> {
    let read = board::read_posts(
        db,
        requirement,
        &BoardReadQuery {
            kinds: vec![BoardPostKind::Contract, BoardPostKind::Decision],
            pinned_only: true,
            include_superseded: false,
            advance_cursor: false,
            limit: Some(PINNED_BOARD_POSTS_QUERY_LIMIT),
            ..BoardReadQuery::default()
        },
    )?;

    Ok(take_budgeted_context_lines(
        read.posts.into_iter().rev(),
        PINNED_BOARD_POSTS_TOTAL_CHARS,
        PINNED_BOARD_POST_ITEM_FLOOR_CHARS,
        |post| post.body.as_str(),
        |post, body| {
            format!(
                "- [#{} | {} | by {}]: {body}",
                post.id,
                post.kind.as_str(),
                post.author_key
            )
        },
    ))
}

fn required_nonempty<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    let val = field(body, key)?;
    let trimmed = val.trim();
    ensure!(!trimmed.is_empty(), "缺少字段 {key}");
    Ok(trimmed)
}

fn parse_optional_nonempty(body: &Value, key: &str) -> Result<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => bail!("字段 {key} 必须为字符串"),
    }
}

fn parse_optional_raw_string(body: &Value, key: &str) -> Result<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => bail!("字段 {key} 必须为字符串"),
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

fn parse_required_usize(body: &Value, key: &str) -> Result<usize> {
    let raw = body
        .get(key)
        .with_context(|| format!("缺少字段 {key}"))?
        .as_u64()
        .with_context(|| format!("字段 {key} 必须为非负整数"))?;
    usize::try_from(raw).with_context(|| format!("字段 {key} 超出范围"))
}

fn parse_inline_edit_input(body: &Value) -> Result<ParsedInlineEditInput> {
    ensure!(body.is_object(), "请求格式无效");
    let root = required_nonempty(body, "root")?.to_owned();
    let requirement = required_nonempty(body, "requirement")?.to_owned();
    let canvas_id = required_nonempty(body, "canvasId")?.to_owned();
    let file_path = parse_optional_nonempty(body, "filePath")?
        .map(|raw| normalize_canvas_virtual_path(&raw))
        .transpose()?;

    let start_line = parse_required_usize(body, "startLine")?;
    let end_line = parse_required_usize(body, "endLine")?;
    ensure!(start_line >= 1, "startLine 必须 >= 1");
    ensure!(
        end_line >= start_line,
        "endLine ({end_line}) 不能小于 startLine ({start_line})"
    );

    let instruction = required_nonempty(body, "instruction")?.to_owned();
    ensure!(
        instruction.chars().count() <= MAX_INSTRUCTION_CHARS,
        "改写指令超过 {MAX_INSTRUCTION_CHARS} 字符上限"
    );

    let version = parse_optional_i64(body, "version")?;
    if let Some(ver) = version {
        ensure!(ver >= 1, "字段 version 必须 >= 1");
    }

    let content_override = parse_optional_raw_string(body, "content")?;
    if let Some(raw) = content_override.as_deref() {
        ensure!(
            raw.len() <= CANVAS_MAX_CONTENT_BYTES,
            "画布内容超过 512 KiB 上限"
        );
    }

    let request_id = parse_optional_nonempty(body, "requestId")?;
    if let Some(req_id) = request_id.as_deref() {
        ensure!(
            req_id.chars().count() <= MAX_REQUEST_ID_CHARS
                && !req_id.chars().any(char::is_control),
            "字段 requestId 无效"
        );
    }

    Ok(ParsedInlineEditInput {
        root,
        requirement,
        canvas_id,
        file_path,
        start_line,
        end_line,
        instruction,
        version,
        content_override,
        request_id,
    })
}

fn slice_numbered_range(
    content: &str,
    start_line: usize,
    end_line: usize,
    max_total_chars: usize,
) -> Result<(String, Option<usize>, bool)> {
    if start_line == 0 || end_line < start_line {
        return Ok((String::new(), None, false));
    }

    let mut cur = start_line;
    let mut out = String::new();
    let mut used_chars = 0usize;
    let mut last_included: Option<usize> = None;
    let mut truncated = false;

    while cur <= end_line {
        let sep_chars = usize::from(!out.is_empty());
        let remaining = max_total_chars.saturating_sub(used_chars);
        if remaining <= sep_chars {
            truncated = true;
            break;
        }
        let chunk_budget = (remaining - sep_chars).min(CANVAS_MAX_READ_CHARS);
        let slice = slice_canvas_lines(
            content,
            Some(cur),
            Some(end_line),
            Some(true),
            Some(chunk_budget),
        )?;
        if slice.content.is_empty() {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
            used_chars += 1;
        }
        out.push_str(&slice.content);
        used_chars += slice.returned_chars;
        let slice_end = slice.end_line.unwrap_or(cur);
        last_included = Some(slice_end);

        if slice_end >= end_line {
            if slice_end == cur && slice.has_more && slice.next_line.is_none() {
                truncated = true;
            }
            break;
        }
        cur = slice_end + 1;
    }

    Ok((out, last_included, truncated))
}

fn build_inline_edit_prompt(
    ctx: &LoadedInlineEditContext,
    start_line: usize,
    end_line: usize,
    instruction: &str,
) -> Result<String> {
    let total_lines = count_canvas_lines(&ctx.base_content);
    let mut prompt = String::with_capacity(2048);

    let _ = writeln!(prompt, "画布信息：");
    let _ = writeln!(prompt, "- title: {}", ctx.title);
    let _ = writeln!(prompt, "- slug: {}", ctx.slug);
    let _ = writeln!(prompt, "- kind: {}", ctx.kind.as_str());
    if let Some(fp) = ctx.file_path.as_deref() {
        let _ = writeln!(prompt, "- filePath: {fp}");
    }
    if let Some(entry) = ctx.entry_file.as_deref()
        && ctx.is_multi_file
    {
        let _ = writeln!(prompt, "- entryFile: {entry}");
    }
    if let Some(lang) = ctx
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = writeln!(prompt, "- language: {lang}");
    }
    let _ = writeln!(prompt, "- baseVersion: v{}", ctx.base_version);
    let _ = writeln!(prompt, "- totalLines: {total_lines}");
    let _ = writeln!(prompt, "- selectedLines: L{start_line}-L{end_line}");
    if ctx.is_multi_file && !ctx.sibling_files.is_empty() {
        let _ = writeln!(prompt, "- virtualFiles: {}", ctx.sibling_files.join(", "));
    }
    let _ = writeln!(prompt);

    if !ctx.pinned_board_posts.is_empty() {
        let _ = writeln!(prompt, "活跃置顶公告板契约/裁决（只读背景参考）：");
        for line in &ctx.pinned_board_posts {
            let _ = writeln!(prompt, "{line}");
        }
        let _ = writeln!(prompt);
    }

    if !ctx.recent_messages.is_empty() {
        let _ = writeln!(prompt, "当前会话近期对话（只读背景参考，按时间从旧到新）：");
        for line in &ctx.recent_messages {
            let _ = writeln!(prompt, "{line}");
        }
        let _ = writeln!(prompt);
    }

    let _ = writeln!(prompt, "用户改写指令：");
    let _ = writeln!(prompt, "{instruction}");
    let _ = writeln!(prompt);

    if total_lines == 0 {
        let _ = writeln!(
            prompt,
            "画布当前为空（0 行）。请使用纯插入补丁（startLine=1, endLine=0, oldText=null）生成内容。"
        );
        return Ok(prompt);
    }

    if ctx.base_content.len() <= FULL_CONTEXT_MAX_BYTES {
        let (numbered, _, _) = slice_numbered_range(&ctx.base_content, 1, total_lines, usize::MAX)?;
        let _ = writeln!(
            prompt,
            "画布完整内容（1-based 行号，共 {total_lines} 行，聚焦选区 L{start_line}-L{end_line}）："
        );
        prompt.push_str(&numbered);
    } else {
        let header_end = HEADER_CONTEXT_LINES.min(total_lines);
        let win_start = start_line.saturating_sub(WINDOW_CONTEXT_MARGIN_LINES).max(1);
        let win_end = end_line
            .saturating_add(WINDOW_CONTEXT_MARGIN_LINES)
            .min(total_lines);

        let _ = writeln!(
            prompt,
            "画布体积较大（{} 字节，共 {total_lines} 行），以下提供文件头与选中区域（L{start_line}-L{end_line}）上下各 {WINDOW_CONTEXT_MARGIN_LINES} 行聚焦窗口（1-based 行号）：",
            ctx.base_content.len()
        );

        let append_window_tail =
            |prompt: &mut String, last_line: Option<usize>, truncated: bool| -> Result<()> {
                let reached = last_line.unwrap_or(0);
                if reached < start_line {
                    let (sel_text, sel_last, _) = slice_numbered_range(
                        &ctx.base_content,
                        start_line,
                        end_line,
                        MAX_WINDOW_SLICE_CHARS,
                    )?;
                    let omit_start = reached.saturating_add(1);
                    let omit_end = start_line.saturating_sub(1);
                    if omit_start <= omit_end {
                        let _ = writeln!(prompt, "\n... (省略第 {omit_start}..{omit_end} 行) ...");
                    } else {
                        prompt.push('\n');
                    }
                    prompt.push_str(&sel_text);
                    if let Some(last) = sel_last
                        && last < total_lines
                    {
                        let _ = write!(
                            prompt,
                            "\n... (后续省略第 {}..{total_lines} 行) ...",
                            last + 1
                        );
                    }
                } else if truncated || reached < total_lines {
                    let next_omitted = reached.saturating_add(1).min(total_lines);
                    let _ = write!(
                        prompt,
                        "\n... (后续省略第 {next_omitted}..{total_lines} 行) ..."
                    );
                }
                Ok(())
            };

        if win_start <= header_end.saturating_add(1) {
            let (window_text, last_line, truncated) =
                slice_numbered_range(&ctx.base_content, 1, win_end, MAX_WINDOW_SLICE_CHARS)?;
            prompt.push_str(&window_text);
            append_window_tail(&mut prompt, last_line, truncated)?;
        } else {
            let (header_text, header_last, _) =
                slice_numbered_range(&ctx.base_content, 1, header_end, MAX_HEADER_SLICE_CHARS)?;
            let _ = writeln!(prompt, "[文件头 L1-L{}]", header_last.unwrap_or(header_end));
            prompt.push_str(&header_text);
            let omitted_start = header_last.unwrap_or(header_end).saturating_add(1);
            let _ = writeln!(
                prompt,
                "\n... (省略第 {omitted_start}..{} 行) ...",
                win_start - 1
            );

            let (window_text, win_last, truncated) = slice_numbered_range(
                &ctx.base_content,
                win_start,
                win_end,
                MAX_WINDOW_SLICE_CHARS,
            )?;
            let _ = writeln!(
                prompt,
                "[聚焦窗口 L{win_start}-L{}（选区 L{start_line}-L{end_line}）]",
                win_last.unwrap_or(win_end)
            );
            prompt.push_str(&window_text);
            append_window_tail(&mut prompt, win_last, truncated)?;
        }
    }

    Ok(prompt)
}

fn strip_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some((open, rest)) = trimmed.split_once('\n') else {
        return trimmed;
    };
    if !open.trim_start().starts_with("```") {
        return trimmed;
    }
    let Some((body, close)) = rest.rsplit_once('\n') else {
        return trimmed;
    };
    if close.trim() == "```" {
        body.trim()
    } else {
        trimmed
    }
}

fn normalize_summary(raw: &str, unchanged: bool) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return if unchanged {
            "无需修改".to_owned()
        } else {
            "AI 内联改写".to_owned()
        };
    }
    if collapsed.chars().count() <= MAX_SUMMARY_CHARS {
        collapsed
    } else {
        collapsed.chars().take(MAX_SUMMARY_CHARS).collect()
    }
}

/// Runs an ephemeral AI inline rewrite dry-run for a canvas selection without persisting any canvas version or chat message.
pub(crate) async fn inline_edit_async(st: &Arc<State>, body: &Value) -> Result<Value> {
    let input = parse_inline_edit_input(body)?;

    let ctx = {
        let st = Arc::clone(st);
        let root = input.root.clone();
        let requirement = input.requirement.clone();
        let canvas_id = input.canvas_id.clone();
        let requested_file_path = input.file_path.clone();
        let version = input.version;
        let content_override = input.content_override;
        tokio::task::spawn_blocking(move || {
            st.read_snapshot(|db| {
                let detail = get_canvas(db, &root, &requirement, &canvas_id, version, None)?
                    .context("画布或指定版本不存在")?;
                let lead_config = crate::SessionRef::Repository(&requirement)
                    .read_agents(db)?
                    .lead;
                let recent_messages = load_recent_messages(db, &requirement)?;
                let pinned_board_posts = load_pinned_board_posts(db, &requirement)?;
                let is_multi_file = detail.files.as_ref().is_some_and(|f| !f.is_empty());
                let entry_file = detail
                    .summary
                    .entry_file
                    .clone()
                    .or_else(|| detail.summary.kind.default_entry_file().map(str::to_owned));
                let sibling_files: Vec<String> = detail
                    .files
                    .as_deref()
                    .map(|fs| fs.iter().map(|f| f.summary.path.clone()).collect())
                    .unwrap_or_default();
                let (resolved_file_path, stored_content, resolved_lang) =
                    if let Some(req_fp) = requested_file_path {
                        ensure!(
                            detail.summary.kind.supports_multi_file(),
                            "画布类型 '{}' 不支持多文件虚拟路径",
                            detail.summary.kind
                        );
                        let content = if let Some(files) = detail.files.as_deref() {
                            files
                                .iter()
                                .find(|f| f.summary.path == req_fp)
                                .map(|f| f.content.clone())
                                .with_context(|| format!("画布中不存在虚拟文件: {req_fp}"))?
                        } else {
                            ensure!(
                                entry_file.as_deref() == Some(req_fp.as_str()),
                                "画布中不存在虚拟文件: {req_fp}"
                            );
                            detail.content
                        };
                        let lang = Some(infer_canvas_file_language(&req_fp).to_owned());
                        (Some(req_fp), content, lang)
                    } else if is_multi_file {
                        let lang = entry_file
                            .as_deref()
                            .map(|ep| infer_canvas_file_language(ep).to_owned())
                            .or(detail.summary.language);
                        (entry_file.clone(), detail.content, lang)
                    } else {
                        (None, detail.content, detail.summary.language)
                    };
                let base_content = content_override.unwrap_or(stored_content);
                ensure!(
                    base_content.len() <= CANVAS_MAX_CONTENT_BYTES,
                    "画布内容超过 512 KiB 上限"
                );
                Ok(LoadedInlineEditContext {
                    canvas_id: detail.summary.id,
                    slug: detail.summary.slug,
                    title: detail.summary.title,
                    kind: detail.summary.kind,
                    language: resolved_lang,
                    entry_file,
                    file_path: resolved_file_path,
                    is_multi_file,
                    sibling_files,
                    base_version: detail.version,
                    base_content,
                    lead_config,
                    recent_messages,
                    pinned_board_posts,
                })
            })
        })
        .await
        .context("读取画布内联改写上下文任务异常退出")??
    };

    let total_lines = count_canvas_lines(&ctx.base_content);
    if total_lines == 0 {
        ensure!(
            input.start_line == 1 && input.end_line == 1,
            "空画布仅支持选中 L1-L1（收到 L{}-L{}）",
            input.start_line,
            input.end_line
        );
    } else {
        ensure!(
            input.start_line <= total_lines && input.end_line <= total_lines,
            "选中行区间 L{}-L{} 超出画布总行数 ({total_lines})",
            input.start_line,
            input.end_line
        );
    }

    let system_prompt =
        build_inline_edit_system_prompt(ctx.kind, ctx.is_multi_file || ctx.file_path.is_some());
    let prompt = build_inline_edit_prompt(&ctx, input.start_line, input.end_line, &input.instruction)?;
    let schema = INLINE_EDIT_SCHEMA.as_str();

    let attempt_id = match input.request_id.as_deref() {
        Some(req_id) => format!("canvas_inline_edit:{req_id}"),
        None => format!("canvas_inline_edit:{}", id()),
    };
    let slot_guard = st.begin_canvas_inline_edit(
        &input.root,
        &input.requirement,
        &ctx.canvas_id,
        input.request_id,
    );
    let cancel = slot_guard.cancellation();

    let deadline = tokio::time::Instant::now() + INLINE_EDIT_TIMEOUT;
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let exec_st = Arc::clone(st);
    let exec_cancel = cancel.clone();
    let exec_root = input.root.clone();
    let exec_req = input.requirement.clone();
    let lead_config = ctx.lead_config.clone();

    // Keep inner provider invocation un-aborted on cancel/timeout so CLI cleanup always finishes.
    tokio::spawn(async move {
        let options_dir = if Path::new(&exec_root).is_dir() {
            PathBuf::from(&exec_root)
        } else {
            exec_st.dir.clone()
        };
        let mut capture = process::UsageCapture::new().with_purpose("canvas_inline_edit");
        let res = exec_st
            .agent
            .run_composer_predict_with_events_async(
                &options_dir,
                lead_config,
                false,
                Some(system_prompt.as_str()),
                &prompt,
                schema,
                INLINE_EDIT_TIMEOUT,
                &exec_cancel,
                |event| capture.push(event),
            )
            .await;

        if capture.should_persist(res.is_ok(), exec_cancel.is_cancelled()) {
            let captured = capture.into_events();
            let persist_handle = tokio::task::spawn_blocking(move || {
                let _ = exec_st.write_silent(|db| {
                    for ev in &captured {
                        crate::repo::log(db, &exec_req, None, Some(&attempt_id), ev)?;
                    }
                    Ok(())
                });
            });
            if !exec_cancel.is_cancelled() {
                let _ = persist_handle.await;
            }
        }
        let _ = done_tx.send(res);
    });

    let raw_reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("ERR_CANVAS_INLINE_EDIT_CANCELLED: 已取消画布内联改写"),
        _ = tokio::time::sleep_until(deadline) => {
            cancel.cancel();
            bail!(
                "ERR_CANVAS_INLINE_EDIT_TIMEOUT: 画布内联改写超时（{} 秒）",
                INLINE_EDIT_TIMEOUT.as_secs()
            );
        }
        res = done_rx => match res {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) if cancel.is_cancelled() => {
                bail!("ERR_CANVAS_INLINE_EDIT_CANCELLED: 已取消画布内联改写");
            }
            Ok(Err(err)) => return Err(err.context("画布内联改写模型调用失败")),
            Err(_) => bail!("画布内联改写任务异常退出"),
        },
    };

    ensure!(
        !cancel.is_cancelled(),
        "ERR_CANVAS_INLINE_EDIT_CANCELLED: 已取消画布内联改写"
    );

    let parsed: InlineEditAiOutput = serde_json::from_str(strip_code_fence(&raw_reply))
        .context("画布内联改写模型返回结果无法解析为预期 JSON")?;
    ensure!(
        parsed.edits.len() <= CANVAS_MAX_PATCH_EDITS,
        "ERR_CANVAS_PATCH_INVALID: edits 数量超过上限 ({CANVAS_MAX_PATCH_EDITS})"
    );

    let edits: Vec<CanvasPatchEdit> = parsed.edits.into_iter().map(Into::into).collect();
    let (proposed_content, hunks, unchanged) = if edits.is_empty() {
        (ctx.base_content.clone(), Vec::new(), true)
    } else {
        let applied = apply_canvas_patch_edits(&ctx.base_content, &edits)?;
        let validated = if ctx.is_multi_file || ctx.file_path.is_some() {
            ensure!(
                applied.content.len() <= CANVAS_MAX_CONTENT_BYTES,
                "单文件内容超过 512 KiB 上限"
            );
            let target_path = ctx
                .file_path
                .as_deref()
                .or(ctx.entry_file.as_deref())
                .context("缺少目标虚拟文件路径")?;
            let check = validate_canvas_single_file(
                ctx.kind,
                target_path,
                &applied.content,
                ctx.entry_file.as_deref(),
            );
            if !check.ok {
                bail!(
                    "{}",
                    check
                        .error
                        .unwrap_or_else(|| "ERR_CANVAS_COMPILE: 单文件编译校验失败".to_owned())
                );
            }
            applied.content
        } else {
            prepare_validated_content(ctx.kind, CanvasAuthorKind::Native, &applied.content)?
        };
        let hunks = compute_line_diff_hunks(&ctx.base_content, &validated);
        let unchanged = hunks.is_empty() || validated == ctx.base_content;
        (validated, hunks, unchanged)
    };

    let summary = normalize_summary(&parsed.summary, unchanged);
    drop(slot_guard);

    Ok(serde_json::to_value(CanvasInlineEditResult {
        canvas_id: ctx.canvas_id,
        base_version: ctx.base_version,
        file_path: ctx.file_path,
        summary,
        proposed_content,
        edits,
        hunks,
        unchanged,
    })?)
}

/// Synchronous bridge entry point for `POST /canvas/inline-edit`.
pub(crate) fn handle_inline_edit(st: &Arc<State>, body: &Value) -> Result<Value> {
    process::runtime()?.block_on(inline_edit_async(st, body))
}

/// Cancels an active canvas inline edit request (`POST /canvas/inline-edit/cancel`).
pub(crate) fn handle_inline_edit_cancel(st: &State, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let root = required_nonempty(body, "root")?;
    let requirement = required_nonempty(body, "requirement")?;
    let canvas_id = parse_optional_nonempty(body, "canvasId")?;
    let request_id = parse_optional_nonempty(body, "requestId")?;
    let cancelled = st.cancel_canvas_inline_edit(
        root,
        requirement,
        canvas_id.as_deref(),
        request_id.as_deref(),
    );
    Ok(json!({ "cancelled": cancelled }))
}
