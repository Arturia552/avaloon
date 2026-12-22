use crate::{
    files,
    process::{self, Cancellation},
    project::{self, git},
    state::{State, field, id, now, one, rows},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt, fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

pub(crate) mod board;
mod candidate;
pub(crate) mod commit;
pub(crate) mod coordinator;
pub(crate) mod corrections;
mod delivery;
pub(crate) mod diff;
mod discussion;
pub(crate) mod merge;
mod planning;
pub(crate) mod predict;
pub(crate) mod review;
mod routes;
pub(crate) mod session_search;
mod snapshots;
mod source;
mod timeline;
mod typecheck;
pub(crate) mod verification;
pub(crate) mod viewmodel;
mod worker;
mod worktrees;

#[cfg(test)]
mod tests;

use candidate::*;
pub(crate) use candidate::{
    cleanup_delivery, stop_candidate, trigger_verify, validate_merge_request,
};
#[allow(unused_imports)]
pub(crate) use coordinator::{
    BOARD_ESCALATION_COOLDOWN_MS, BOARD_ESCALATION_MAX_PER_REV, enqueue_board_escalation,
};
use discussion::*;
use planning::*;
#[cfg(test)]
pub use routes::request;
pub(crate) use routes::request_for;
#[cfg(test)]
pub(crate) use snapshots::snapshot;
use snapshots::truncate_remote_diff;
pub(crate) use snapshots::snapshot_response;
pub(crate) use source::{source_read, source_write};
pub(crate) use timeline::{log, sanitize_agent_event};
use timeline::{log_agent_event, log_context_usage, skip_agent_event};
pub(crate) use verification::failure_observations;
use verification::{CandidateTests, run_verification};
use worker::{can_resume_tasks, schedule};
use worktrees::{delete_worktree_rows, is_managed_worktree_dir, query_spaces, remove_worktree_dir};
pub(crate) use worktrees::{repository_directory, worktree_dir};

pub(crate) const MAX_CONCURRENCY: usize = 6;
/// Remote JSON payload budget leaving headroom below [`workbench_protocol::STREAM_BYTES`] for RPC framing.
const REMOTE_PAYLOAD_BYTES: usize = workbench_protocol::STREAM_BYTES - 256 * 1024;
const REMOTE_DIFF_TRUNCATED_SUFFIX: &str = "\n\n[diff 超过远程传输上限，已截断]";
const COMPACT_TIMELINE_FILTER: &str = "coalesce(json_extract(e.event,'$.kind'),'') NOT IN ('usage','acp','thread','codex_fork','turn_status','coordinator_call','coordinator_analysis')";
const DESKTOP_TIMELINE_ROWS: usize = 2048;
const DESKTOP_TIMELINE_FILTER: &str = "coalesce(json_extract(e.event,'$.kind'),'') != 'acp'";
const MAX_REPLY_EXCERPT_CHARS: usize = 80;

pub(crate) fn reply_excerpt(message: &str) -> Option<String> {
    const KEEP: usize = MAX_REPLY_EXCERPT_CHARS - 3;
    let mut out = String::new();
    let mut chars = 0usize;
    let mut cut_byte = 0usize;
    let mut truncated = false;

    'tokens: for token in message.split_whitespace() {
        if !out.is_empty() {
            if chars == MAX_REPLY_EXCERPT_CHARS {
                truncated = true;
                break;
            }
            out.push(' ');
            chars += 1;
            if chars == KEEP {
                cut_byte = out.len();
            }
        }
        let mut iter = token.chars().peekable();
        while let Some(ch) = iter.next() {
            if chars == MAX_REPLY_EXCERPT_CHARS {
                truncated = true;
                break 'tokens;
            }
            out.push(ch);
            chars += 1;
            if chars == KEEP {
                cut_byte = out.len();
            }
            if matches!(ch, '。' | '！' | '？' | '!' | '?') || (ch == '.' && iter.peek().is_none())
            {
                break 'tokens;
            }
        }
    }

    if out.is_empty() {
        return None;
    }
    if truncated {
        out.truncate(cut_byte);
        let trimmed_len = out.trim_end().len();
        out.truncate(trimmed_len);
        out.push_str("...");
    }
    Some(out)
}

/// 单个任务的工作区执行模式：readonly 只读、direct 主工作区原地读写、worktree 隔离工作区。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TaskWorkspace {
    Readonly,
    Direct,
    #[default]
    Worktree,
}

/// 协调员派发给子代理的单个任务定义。
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct TaskSpec {
    /// 任务在当前会话内的唯一短标识。
    pub(crate) key: String,
    /// 简洁的任务中文标题。
    pub(crate) title: String,
    /// 本任务需要完成的具体交付内容与验收边界。
    pub(crate) delivery: String,
    /// 本任务交付所依赖的前置任务 key 列表，独立任务填空数组。
    pub(crate) depends_on: Vec<String>,
    /// 本任务主要涉及的仓库相对路径或共享文件列表。
    pub(crate) paths: Vec<String>,
    /// 从原任务产物中恢复部分文件时列出的相对路径；继续原会话或新任务填空数组。
    pub(crate) reuse_paths: Vec<String>,
    /// 返修复用原任务时的原 current_attempt 标识；无需复用时填 null。
    pub(crate) reuse_attempt: Option<String>,
    /// 本会话用户通过 $技能名 显式指定且适用于本任务的技能名称列表。
    #[serde(default)]
    pub(crate) skills: Vec<String>,
    /// 任务工作区执行模式，省略时默认 worktree。
    #[serde(default)]
    pub(crate) workspace: TaskWorkspace,
}

/// 协调员通过 Decision 在会话公告板发布的帖子类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DecisionBoardPostKind {
    Contract,
    Decision,
    Answer,
    Request,
    Notice,
}

impl From<DecisionBoardPostKind> for board::BoardPostKind {
    fn from(kind: DecisionBoardPostKind) -> Self {
        match kind {
            DecisionBoardPostKind::Contract => Self::Contract,
            DecisionBoardPostKind::Decision => Self::Decision,
            DecisionBoardPostKind::Answer => Self::Answer,
            DecisionBoardPostKind::Request => Self::Request,
            DecisionBoardPostKind::Notice => Self::Notice,
        }
    }
}

/// 协调员在 Decision 中发布的会话级公告板帖子（契约、裁决、答复、要求或更新通知）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct DecisionBoardPost {
    /// 帖子类别：contract、decision、answer、request 或 notice。
    pub(crate) kind: DecisionBoardPostKind,
    /// 帖子正文。
    pub(crate) body: String,
    /// 需要 @提及 的任务 key 列表，无定向提及时填空数组。
    pub(crate) mentions: Vec<String>,
    /// 回复的目标帖子 ID，无回复时填 null。
    pub(crate) reply_to: Option<i64>,
    /// 替代（更新）的既有帖子 ID，新建帖填 null。
    pub(crate) supersedes: Option<i64>,
    /// 是否置顶。
    pub(crate) pinned: bool,
}

const MAX_DECISION_BOARD_POSTS: usize = 16;

impl DecisionBoardPost {
    pub(crate) fn validate(&self) -> Result<()> {
        let body = self.body.trim();
        ensure!(!body.is_empty(), "公告板帖子内容不能为空");
        ensure!(
            body.chars().count() <= board::MAX_POST_BODY_CHARS,
            "公告板帖子内容超过字数上限 ({})",
            board::MAX_POST_BODY_CHARS
        );
        board::normalize_mentions(&self.mentions, Some(board::COORDINATOR_KEY))?;
        if let Some(reply_to) = self.reply_to {
            ensure!(reply_to > 0, "无效的 replyTo 帖子编号");
        }
        if let Some(supersedes) = self.supersedes {
            ensure!(supersedes > 0, "无效的 supersedes 帖子编号");
        }
        Ok(())
    }
}

impl TaskSpec {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.workspace == TaskWorkspace::Worktree || self.reuse_paths.is_empty(),
            "仅隔离工作区任务支持 reusePaths"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
enum Intent {
    Reply,
    Clarify,
    ClarifyTarget,
    Intervene,
    Supplement,
    Plan,
    Execute,
    Merge,
}

/// 选择题作答模式：single 表示单选，multiple 表示多选。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ChoiceMode {
    Single,
    Multiple,
}

/// 协调员在 clarify 阶段向用户发起的结构化选择题。
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Choice {
    /// 向用户提问的简明中文题干。
    pub prompt: String,
    /// 作答模式，仅允许 single 或 multiple。
    pub mode: ChoiceMode,
    /// 供用户选择的 2 到 8 个非空选项文案。
    pub options: Vec<String>,
    /// 推荐选项在 options 中从 0 开始的索引，无推荐时填 null。
    pub recommended_index: Option<usize>,
    /// 推荐 options[recommendedIndex] 的理由，无推荐时填 null。
    pub recommendation: Option<String>,
}
impl Choice {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.prompt.trim().is_empty()
                && (2..=8).contains(&self.options.len())
                && self.options.iter().all(|s| !s.trim().is_empty()),
            "选择题格式无效"
        );
        match (self.recommended_index, &self.recommendation) {
            (Some(index), Some(reason)) => {
                ensure!(index < self.options.len(), "推荐选项索引越界");
                ensure!(!reason.trim().is_empty(), "推荐理由不能为空");
            }
            (None, None) => {}
            _ => bail!("推荐选项索引和理由必须同时提供或同时为 null"),
        }
        Ok(())
    }
}

/// grill-me 讨论阶段状态：awaitingAnswer 等待回答问题、awaitingConfirmation 等待确认摘要、confirmed 已确认摘要。
#[derive(Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
enum DiscussionStatus {
    AwaitingAnswer,
    AwaitingConfirmation,
    Confirmed,
}

/// grill-me 结构化讨论状态与共识摘要。
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Discussion {
    /// 当前讨论所处的阶段状态。
    status: DiscussionStatus,
    /// 用户截至本轮已明确确认的全部事项列表。
    confirmed_items: Vec<String>,
    /// 讨论收敛后的完整共识方案 Markdown 正文；追问阶段留空字符串。
    summary: String,
    /// 用户明确同意按已展示的讨论计划开始开发时，在 confirmed 回复中填 true，tasks 和 cancelTasks 留空。仅认可摘要或暂缓执行时填 false。
    #[serde(skip_serializing_if = "Option::is_none")]
    started: Option<bool>,
}

/// 仓库协调员单轮分析的结构化决策输出。
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Decision {
    /// 本轮处理意图。
    intent: Intent,
    #[serde(rename = "targetTaskId", skip_serializing_if = "Option::is_none")]
    target_task_id: Option<String>,
    /// 是否要求本次执行全量测试，默认 false 或 null。
    #[serde(rename = "fullTest")]
    full_test: Option<bool>,
    /// 是否要求在候选阶段审查清理过时测试用例，默认 false 或 null。
    #[serde(rename = "reviewTests")]
    review_tests: Option<bool>,
    /// 会话简短中文标题。
    title: String,
    /// 返回给用户的中文 Markdown 回复正文。
    message: String,
    /// 澄清时向用户提出的选择题，其余意图填 null。
    question: Option<Choice>,
    /// grill-me 讨论状态对象，未激活 grill-me 时填 null。
    discussion: Option<Discussion>,
    /// 本轮明确撤回或替换的既有任务 ID 列表。
    #[serde(rename = "cancelTasks")]
    cancel_tasks: Vec<String>,
    /// 本轮新增或替换派发的子任务定义列表。
    tasks: Vec<TaskSpec>,
    /// 本轮同步发布到会话公告板的契约、裁决、答复或更新帖列表；无需发帖时填空数组。
    #[serde(rename = "boardPosts")]
    board_posts: Vec<DecisionBoardPost>,
}

impl Decision {
    fn changes_tasks(&self) -> bool {
        !self.tasks.is_empty() || !self.cancel_tasks.is_empty()
    }

    fn validate_payload(&self) -> Result<()> {
        ensure!(
            self.board_posts.len() <= MAX_DECISION_BOARD_POSTS,
            "单轮发布的公告板帖子数量超过上限 ({MAX_DECISION_BOARD_POSTS})"
        );
        for post in &self.board_posts {
            post.validate()?;
        }
        if matches!(self.intent, Intent::Intervene | Intent::Supplement) {
            ensure!(!self.message.trim().is_empty(), "缺少任务指令");
            ensure!(!self.changes_tasks(), "任务指令不能增撤任务");
        } else {
            ensure!(self.target_task_id.is_none(), "本轮意图不能指定任务");
        }
        if matches!(self.intent, Intent::Clarify | Intent::ClarifyTarget) {
            let question = self.question.as_ref().context("缺少选择题")?;
            if self.intent == Intent::ClarifyTarget {
                ensure!(!self.changes_tasks(), "目标不明确时不能增撤任务");
                ensure!(self.board_posts.is_empty(), "目标不明确时不能发布公告板帖子");
                ensure!(question.mode == ChoiceMode::Single, "请选择唯一目标任务");
            }
            question.validate()?;
        } else {
            ensure!(self.question.is_none(), "只有澄清时可以提交选择题");
            if matches!(self.intent, Intent::Reply | Intent::Merge) {
                ensure!(!self.changes_tasks(), "回复或合并不能派发或撤回任务");
            }
            if self.intent == Intent::Merge {
                ensure!(self.board_posts.is_empty(), "合并候选时不能发布公告板帖子");
            }
        }
        for task in &self.tasks {
            task.validate()?;
        }
        Ok(())
    }

    fn prepare(&mut self, kind: &AnalysisKind, previous: &Value, grill_active: bool) -> Result<()> {
        let changes = self.changes_tasks();
        match kind {
            AnalysisKind::PlanFromDiscussion => {
                self.discussion = None;
                ensure!(
                    self.intent != Intent::Merge,
                    "从讨论生成执行计划时不能直接合并"
                );
                if self.intent == Intent::Execute {
                    self.question = None;
                    self.intent = if changes { Intent::Plan } else { Intent::Reply };
                }
            }
            AnalysisKind::ReviewFindings(_) => {
                ensure!(self.discussion.is_none(), "审查返修不能确认讨论摘要");
                ensure!(self.intent != Intent::Merge, "请由用户确认交付当前候选");
                if self.intent == Intent::Execute {
                    ensure!(
                        !self.tasks.is_empty(),
                        "协调员未安排返修任务: {}",
                        self.message
                    );
                }
            }
            AnalysisKind::BoardEscalation { .. } => {
                ensure!(self.discussion.is_none(), "公告板升级处理不能包含讨论摘要");
                ensure!(
                    self.intent != Intent::Merge,
                    "公告板升级处理严禁自动合并候选"
                );
                ensure!(
                    self.intent != Intent::ClarifyTarget,
                    "公告板升级处理不支持目标消歧，请直接指定任务或转问用户"
                );
                if self.intent == Intent::Execute && !changes && !self.board_posts.is_empty() {
                    self.intent = Intent::Reply;
                }
            }
            AnalysisKind::Normal if grill_active => {
                ensure!(self.discussion.is_some(), "缺少本轮讨论结果，请重试");
            }
            AnalysisKind::Normal => ensure!(self.discussion.is_none(), "本轮未激活讨论"),
        }
        self.validate_payload()?;
        if self.intent == Intent::Clarify && changes {
            ensure!(
                matches!(kind, AnalysisKind::Normal) && !grill_active,
                "本轮澄清不能派发或撤回任务"
            );
        }
        if let Some(round) = &mut self.discussion {
            ensure!(
                round.started != Some(true)
                    || (round.status == DiscussionStatus::Confirmed && !changes),
                "只能按已确认的原计划开始执行"
            );
            match round.status {
                DiscussionStatus::AwaitingAnswer => {
                    ensure!(
                        self.intent == Intent::Clarify,
                        "本轮讨论需要一个待回答的问题"
                    );
                    round.summary.clear();
                }
                DiscussionStatus::AwaitingConfirmation | DiscussionStatus::Confirmed => {
                    ensure!(
                        matches!(self.intent, Intent::Reply | Intent::Plan),
                        "请先确认讨论摘要"
                    );
                    if round.status == DiscussionStatus::Confirmed {
                        ensure!(
                            matches!(
                                previous["status"].as_str(),
                                Some("awaitingConfirmation" | "confirmed")
                            ),
                            "请先展示待确认的摘要"
                        );
                        round.summary = field(previous, "summary")?.to_owned();
                        round.confirmed_items =
                            serde_json::from_value(previous["confirmedItems"].clone())?;
                    }
                    ensure!(!round.summary.trim().is_empty(), "讨论摘要不能为空");
                    self.intent = if changes { Intent::Plan } else { Intent::Reply };
                }
            }
        }
        Ok(())
    }

    fn verify_existing(&self, session: &Value) -> bool {
        !session_read_only(session)
            && self.full_test == Some(true)
            && !self.changes_tasks()
            && session["candidate"].is_string()
            && session["dir"].is_string()
            && matches!(
                session["state"].as_str(),
                Some("artifact_ready" | "failed" | "stopped" | "paused")
            )
    }
}

pub fn schema<T: JsonSchema>() -> Result<String> {
    fn distinct_kinds(variants: &[Value]) -> bool {
        let mut kinds = HashSet::new();
        variants.iter().all(|variant| {
            variant["type"] == "object"
                && variant["properties"]["kind"]["const"]
                    .as_str()
                    .is_some_and(|kind| kinds.insert(kind))
        })
    }

    fn strict(v: &mut Value) {
        if let Some(obj) = v.as_object_mut() {
            if obj.get("$ref").is_some_and(Value::is_string) {
                obj.retain(|k, _| k == "$ref");
                return;
            }
            if let Some(props) = obj.get("properties").and_then(Value::as_object) {
                let keys = props.keys().cloned().collect::<Vec<_>>();
                obj.insert("required".into(), json!(keys));
                obj.insert("additionalProperties".into(), json!(false));
            }
            for v in obj.values_mut() {
                strict(v)
            }
            // Strict branches require kind, so distinct constants make anyOf equivalent.
            if !obj.contains_key("anyOf")
                && let Some(variants) = obj.get("oneOf").and_then(Value::as_array)
                && distinct_kinds(variants)
            {
                let variants = obj.remove("oneOf").unwrap();
                obj.insert("anyOf".into(), variants);
            }
        } else if let Some(arr) = v.as_array_mut() {
            for v in arr {
                strict(v)
            }
        }
    }
    let mut value = serde_json::to_value(schemars::schema_for!(T))?;
    strict(&mut value);
    Ok(value.to_string())
}

pub(crate) fn session(db: &Connection, s: &str) -> Result<Value> {
    one(
        db,
        "SELECT *,question AS 'question:json' FROM sessions WHERE id=?",
        [s],
    )
}

pub(crate) fn session_read_only(r: &Value) -> bool {
    r["read_only"] == 1
}

pub(crate) fn refresh_meta(st: &State, path: &str) -> Result<Value> {
    let meta = project::inspect(Path::new(path))?;
    st.repos
        .lock()
        .expect("repository cache lock poisoned")
        .insert(field(&meta, "root")?.to_owned(), meta.clone());
    Ok(meta)
}

pub(crate) fn resolve_author(
    db: &Connection,
    b: &Value,
    device: Option<&str>,
) -> Result<(Option<String>, Option<String>)> {
    let author_device = b
        .get("_device")
        .and_then(Value::as_str)
        .or(device)
        .or_else(|| b.get("authorDevice").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let explicit_name = b
        .get("_deviceName")
        .and_then(Value::as_str)
        .or_else(|| b.get("authorName").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let author_name = match explicit_name {
        Some(name) => Some(name),
        None => match author_device.as_deref() {
            Some(dev_id) => db
                .query_row(
                    "SELECT name FROM remote_devices WHERE id=?",
                    [dev_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?,
            None => None,
        },
    };
    Ok((author_device, author_name))
}

fn save_message_file(
    db: &Connection,
    message: i64,
    name: &str,
    mime: &str,
    content: &str,
    bytes: i64,
) -> Result<Value> {
    let fid = id();
    db.execute(
        "INSERT INTO message_files(id,message,name,mime,content) VALUES(?,?,?,?,?)",
        params![fid, message, name, mime, content],
    )?;
    Ok(json!({"path":format!("repo-file:{fid}"),"name":name,"mime":mime,"bytes":bytes}))
}

fn prepare_attachments(
    st: &State,
    message: &mut Value,
    dir: &Path,
    source_message: bool,
) -> Result<Vec<String>> {
    let mut images = Vec::new();
    let message_id = message["id"].as_i64().context("缺少消息 ID")?;
    for attachment in message["attachments"].as_array_mut().into_iter().flatten() {
        if let Some(id) = field(attachment, "path")?.strip_prefix("repo-file:") {
            let (mime, content): (String, String) = st.read(|db| {
                Ok(db.query_row(
                    "SELECT mime,content FROM message_files WHERE id=? AND message=?",
                    params![id, message_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })?;
            let ext = Path::new(field(attachment, "name")?)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("txt");
            let path = dir.join(id).with_extension(if mime.starts_with("image/") {
                ext
            } else {
                "txt"
            });
            if mime.starts_with("image/") {
                fs::write(&path, STANDARD.decode(content)?)?;
                images.push(path.to_string_lossy().into_owned());
            } else {
                fs::write(&path, content)?;
            }
            attachment["path"] = json!(path);
            continue;
        }
        let path = Path::new(field(attachment, "path")?);
        if source_message && files::image_mime(path).is_some() {
            let copy = dir
                .join(images.len().to_string())
                .with_extension(path.extension().unwrap_or_default());
            fs::copy(path, &copy).with_context(|| format!("无法读取图片 {}", path.display()))?;
            files::validate_image_file(&copy, path)?;
            images.push(copy.to_string_lossy().into_owned());
        }
    }
    Ok(images)
}
const REVIEW_REPLACED: &str = "候选已替换，请查看新候选的审查结果后重新勾选问题";
const CURRENT_REVIEW: &str = "SELECT cr.status,cr.findings,cr.submission FROM candidate_reviews cr
    JOIN sessions s ON s.id=cr.requirement AND s.rev=cr.rev AND s.base=cr.base AND s.candidate=cr.candidate
    WHERE s.id=? AND cr.version=?";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AnalysisKind {
    Normal,
    ReviewFindings(String),
    PlanFromDiscussion,
    BoardEscalation {
        trigger: String,
        post_id: Option<i64>,
        event_id: i64,
    },
}

impl AnalysisKind {
    fn review_version(&self) -> Option<&str> {
        match self {
            Self::ReviewFindings(version) => Some(version.as_str()),
            Self::Normal | Self::PlanFromDiscussion | Self::BoardEscalation { .. } => None,
        }
    }

    fn coordinator_mode(&self) -> crate::prompts::CoordinatorMode {
        match self {
            Self::Normal => crate::prompts::CoordinatorMode::Normal,
            Self::ReviewFindings(_) => crate::prompts::CoordinatorMode::ReviewFindings,
            Self::PlanFromDiscussion => crate::prompts::CoordinatorMode::PlanFromDiscussion,
            Self::BoardEscalation { .. } => crate::prompts::CoordinatorMode::BoardEscalation,
        }
    }

    fn is_board_escalation(&self) -> bool {
        matches!(self, Self::BoardEscalation { .. })
    }

    fn escalation_event_id(&self) -> Option<i64> {
        match self {
            Self::BoardEscalation { event_id, .. } => Some(*event_id),
            Self::Normal | Self::ReviewFindings(_) | Self::PlanFromDiscussion => None,
        }
    }
}

fn analysis_session(
    db: &Connection,
    s: &str,
    analysis: &str,
    kind: &AnalysisKind,
) -> Result<Value> {
    let r = session(db, s)?;
    ensure!(r["analysis"] == analysis, "分析已被替换");
    if session_read_only(&r) {
        ensure!(matches!(kind, AnalysisKind::Normal), "原生对话会话不支持该分析模式");
    }
    if let AnalysisKind::ReviewFindings(version) = kind {
        ensure!(
            db.prepare(CURRENT_REVIEW)?.exists(params![s, version])?,
            REVIEW_REPLACED
        );
        ensure!(
            !matches!(
                r["state"].as_str(),
                Some(
                    "delivering"
                        | "merged"
                        | "applied"
                        | "delivery_interrupted"
                        | "deleting"
                        | "handing_off"
                        | "handed_off"
                )
            ),
            "候选已进入交付或清理流程，审查问题派工已停止"
        );
    }
    if kind.is_board_escalation() {
        ensure!(r["plan"].is_null(), "当前已有待确认计划，公告板升级分析已停止");
        ensure!(
            !matches!(
                r["state"].as_str(),
                Some(
                    "delivering"
                        | "merged"
                        | "applied"
                        | "delivery_interrupted"
                        | "deleting"
                        | "handing_off"
                        | "handed_off"
                )
            ),
            "当前会话已进入交付或清理流程，公告板升级分析已停止"
        );
    }
    Ok(r)
}

#[cfg(test)]
mod task_spec_tests {
    use super::*;

    fn spec(workspace: TaskWorkspace, reuse_paths: Vec<&str>, reuse_attempt: Option<&str>) -> TaskSpec {
        TaskSpec {
            key: "t1".into(),
            title: "测试任务".into(),
            delivery: "交付内容".into(),
            depends_on: Vec::new(),
            paths: Vec::new(),
            reuse_paths: reuse_paths.into_iter().map(str::to_owned).collect(),
            reuse_attempt: reuse_attempt.map(str::to_owned),
            skills: Vec::new(),
            workspace,
        }
    }

    #[test]
    fn validate_restricts_non_empty_reuse_paths_to_worktree_tasks() {
        for ws in [TaskWorkspace::Readonly, TaskWorkspace::Direct] {
            let err = spec(ws, vec!["src/lib.rs"], Some("prev-att"))
                .validate()
                .expect_err("non-worktree task with reusePaths must fail");
            assert!(
                err.to_string().contains("仅隔离工作区任务支持 reusePaths"),
                "unexpected error for {ws:?}: {err}"
            );
            spec(ws, vec![], None).validate().expect("empty reusePaths ok");
            spec(ws, vec![], Some("prev-att"))
                .validate()
                .expect("reuseAttempt without reusePaths ok");
        }

        spec(TaskWorkspace::Worktree, vec!["src/lib.rs"], Some("prev-att"))
            .validate()
            .expect("worktree task with reusePaths ok");
    }
}
