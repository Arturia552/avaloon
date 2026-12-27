use super::{TaskSpec, board, log, rows};
use crate::{
    AgentConfig, State,
    process::{self, Cancellation},
    project::{self, git_cancellable},
    prompts,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Read,
    path::Path,
    process::Command,
    sync::{Arc, LazyLock, Mutex, MutexGuard, TryLockError, Weak},
};

const RESOLUTION_REF: &str = "refs/worktree/workbench-resolution-v2";

const MAX_CORRECTIONS: usize = 2;
const DIFF_CHARS_PER_SIDE: usize = 4_000;

/// 协调员对冲突文件暂存结果的只读复核结论。
#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CandidateMergeReview {
    /// 本次解决是否正确保留双方需求。
    approved: bool,
    /// 拒绝时说明具体问题、路径及纠正要求。
    reason: String,
}

fn rejection(
    db: &Connection,
    session: &str,
    conflict: &Value,
    tree: Option<&str>,
) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT event->'$.feedback' FROM timeline
             WHERE requirement=?1 AND task IS NULL AND event->>'$.kind'='merge_rejected'
               AND event->'$.conflict'=?2 AND (?3 IS NULL OR event->>'$.tree'=?3)
             ORDER BY id DESC LIMIT 1",
            params![session, conflict, tree],
            |row| row.get(0),
        )
        .optional()?)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MergeOutcome {
    pub head: String,
    pub resolved_paths: Vec<String>,
}

impl MergeOutcome {
    pub fn resolved(&self) -> bool {
        !self.resolved_paths.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CandidateContext<'a> {
    pub session: &'a str,
    pub run: &'a str,
}

struct Candidate {
    session: String,
    root: String,
    run: String,
    goal: String,
    lead: AgentConfig,
    require_dir: bool,
}

impl Candidate {
    fn load(st: &State, dir: &Path, context: Option<CandidateContext<'_>>) -> Result<Option<Self>> {
        st.read_snapshot(|db| {
            let row = match context {
                Some(ctx) => Some(
                    db.query_row(
                        "SELECT id,root,candidate_run,goal FROM sessions
                         WHERE id=?1 AND state='building' AND candidate_run=?2",
                        params![ctx.session, ctx.run],
                        |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?
                    .context("候选已替换")?,
                ),
                None => db
                    .query_row(
                        "SELECT id,root,candidate_run,goal FROM sessions
                         WHERE dir=? AND state='building' AND candidate_run IS NOT NULL",
                        [dir.to_str()],
                        |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?,
            };
            let Some((session, root, run, goal)) = row else {
                return Ok(None);
            };
            let lead = crate::SessionRef::Repository(&session).read_agents(db)?.lead;
            Ok(Some(Self {
                session,
                root,
                run,
                goal,
                lead,
                require_dir: context.is_none(),
            }))
        })
    }

    fn check(&self, db: &Connection, dir: &Path, cancel: &Cancellation) -> Result<()> {
        let r = super::session(db, &self.session)?;
        ensure!(
            !cancel.is_cancelled()
                && r["state"] == "building"
                && (!self.require_dir || r["dir"].as_str() == dir.to_str())
                && r["candidate_run"] == self.run,
            "候选已替换"
        );
        Ok(())
    }
}

struct Merge<'a> {
    before: &'a str,
    incoming: &'a str,
    paths: &'a [String],
    original: &'a Snapshot,
    cancel: &'a Cancellation,
    candidate: Option<&'a Candidate>,
    conflict: Value,
}

enum Resolution {
    Accepted(String),
    Rejected { tree: String, feedback: Value },
}

impl Merge<'_> {
    fn diff_from(&self, dir: &Path, parent: &str, tree: &str) -> Result<String> {
        let mut args = vec![
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            "-U2",
            parent,
            tree,
            "--",
        ];
        args.extend(self.paths.iter().map(String::as_str));
        let diff = project::git_bytes_cancellable(dir, &args, self.cancel)?;
        Ok(prompts::truncate_verification_log(
            &String::from_utf8_lossy(&diff),
            DIFF_CHARS_PER_SIDE,
        ))
    }
}

const MERGE_BOARD_CONTRACTS_TOTAL_CHARS: usize = 6_000;

fn board_contract_entry(post: &board::BoardPost, body: &str) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("boardPostId".into(), json!(post.id));
    map.insert("kind".into(), json!(post.kind));
    map.insert("authorKey".into(), json!(post.author_key));
    map.insert("body".into(), json!(body));
    if !post.mentions.is_empty() {
        map.insert("mentions".into(), json!(post.mentions));
    }
    if post.pinned {
        map.insert("pinned".into(), json!(true));
    }
    Value::Object(map)
}

pub(crate) fn task_contract(task: &TaskSpec) -> Value {
    json!({
        "key": task.key, "title": task.title, "delivery": task.delivery,
        "dependsOn": task.depends_on, "paths": task.paths,
        "workspace": task.workspace
    })
}

pub(crate) fn contracts(
    st: &State,
    session: &str,
    inputs: &[String],
    task: Option<&TaskSpec>,
) -> Result<Vec<Value>> {
    if task.is_some() && inputs.is_empty() {
        return Ok(Vec::new());
    }
    // Parallel consumers of the same dependencies share the same resolution prompt.
    let consumers = task
        .filter(|t| !t.depends_on.is_empty() && inputs.len() == t.depends_on.len())
        .map(|t| json!(t.depends_on));
    let (mut contracts, enabled_task_ids, board_posts) = st.read_snapshot(|db| {
        let task_rows = rows(
            db,
            "WITH inputs AS (SELECT value FROM json_each(?2))
             SELECT plan_key AS key, definition->>'$.title' AS title,
                    definition->>'$.delivery' AS delivery,
                    definition->'$.dependsOn' AS 'dependsOn:json', definition->'$.paths' AS 'paths:json',
                    coalesce(definition->>'$.workspace', 'worktree') AS workspace
             FROM tasks t WHERE requirement=?1 AND (
                (enabled=1 AND (?3 OR definition->'$.dependsOn'=?4)) OR artifact IN inputs
                OR id IN (SELECT task FROM worktrees WHERE requirement=?1 AND artifact IN inputs)
                OR id IN (SELECT task FROM task_runs WHERE expected_head IN inputs)
             ) ORDER BY ordinal,rowid",
            params![session, json!(inputs), task.is_none(), consumers],
        )?;
        let enabled_ids: HashSet<String> = db
            .prepare_cached("SELECT id FROM tasks WHERE requirement=?1 AND enabled=1")?
            .query_map([session], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let board_read = board::read_posts(
            db,
            session,
            &board::BoardReadQuery {
                kinds: vec![
                    board::BoardPostKind::Contract,
                    board::BoardPostKind::Decision,
                    board::BoardPostKind::Handoff,
                ],
                include_superseded: false,
                limit: Some(board::MAX_READ_LIMIT),
                ..Default::default()
            },
        )?;
        Ok((task_rows, enabled_ids, board_read.posts))
    })?;
    if let Some(task) = task {
        let current = task_contract(task);
        if !contracts.contains(&current) {
            contracts.push(current);
        }
    }
    let mut task_keys = HashSet::new();
    for row in &contracts {
        if let Some(key) = row["key"].as_str()
            && let Ok(Some(norm)) = board::normalize_key(key)
        {
            task_keys.insert(norm);
        }
    }
    if let Some(task) = task {
        if let Ok(Some(norm)) = board::normalize_key(&task.key) {
            task_keys.insert(norm);
        }
        for dep in &task.depends_on {
            if let Ok(Some(norm)) = board::normalize_key(dep) {
                task_keys.insert(norm);
            }
        }
    }
    let relevant_posts: Vec<_> = board_posts
        .into_iter()
        .filter(|post| match post.kind {
            board::BoardPostKind::Contract | board::BoardPostKind::Decision => true,
            board::BoardPostKind::Handoff => {
                let enabled_author = post
                    .author_task_id
                    .as_deref()
                    .is_none_or(|tid| enabled_task_ids.contains(tid));
                enabled_author && (task.is_none() || task_keys.contains(post.author_key.as_str()))
            }
            _ => false,
        })
        .collect();
    let mut remaining = MERGE_BOARD_CONTRACTS_TOTAL_CHARS;
    let mut kept_rev = Vec::with_capacity(relevant_posts.len());
    for post in relevant_posts.iter().rev() {
        if remaining == 0 {
            break;
        }
        let body = post.body.trim();
        if body.is_empty() {
            continue;
        }
        let cap = prompts::BOARD_POST_ITEM_MAX_CHARS.min(remaining);
        let (clipped, used) = prompts::truncate_head_tail_counted(body, cap);
        if used == 0 {
            continue;
        }
        remaining = remaining.saturating_sub(used);
        kept_rev.push(board_contract_entry(post, &clipped));
    }
    kept_rev.reverse();
    contracts.extend(kept_rev);
    Ok(contracts)
}

pub(crate) struct Resolver<'a> {
    pub st: &'a State,
    pub worker: &'a AgentConfig,
    pub contracts: &'a [Value],
    pub candidate: Option<CandidateContext<'a>>,
    pub stage: &'a (dyn Fn(&str) -> Result<()> + Sync),
    pub event: &'a (dyn Fn(Value) + Sync),
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct MergeReview {
    files: Vec<FileReview>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct FileReview {
    path: String,
    preserved: bool,
    reason: String,
}

pub(crate) struct Integration<'a> {
    pub st: &'a State,
    pub worktree: Option<&'a str>,
    pub stage: &'a dyn Fn(&str) -> Result<()>,
}

fn digest(value: Value) -> String {
    hex::encode(Sha256::digest(value.to_string()))
}

impl Integration<'_> {
    fn lookup(&self, key: &str, policy: Option<&str>) -> Result<Option<(String, String, String)>> {
        // Only clean merges are eligible when resolution is not authorized.
        self.st.read_snapshot(|db| {
            Ok(db
                .query_row(
                    "SELECT resolution,head,checksum FROM integration_results
                     WHERE fingerprint=? AND resolution IN ('',?)
                       AND (expires_at IS NULL OR expires_at>?) ORDER BY resolution LIMIT 1",
                    params![key, policy, crate::state::now()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
        })
    }

    fn invalidate(&self, key: &str, resolution: &str) -> Result<()> {
        self.st.write_silent(|db| {
            db.execute(
                "DELETE FROM integration_results WHERE fingerprint=? AND resolution=?",
                params![key, resolution],
            )?;
            Ok(())
        })
    }

    fn publish(
        &self,
        key: &str,
        resolution: &str,
        head: &str,
        cancel: &Cancellation,
    ) -> Result<()> {
        let checksum = digest(json!([key, resolution, head]));
        self.st.write_silent(|db| {
            let expires = if self.worktree.is_none() {
                const INTEGRATION_CACHE_TTL_MS: i64 = 30 * 60 * 1000;
                let now = crate::state::now();
                db.execute(
                    "DELETE FROM integration_results WHERE worktree IS NULL AND expires_at<=?",
                    [now],
                )?;
                Some(now + INTEGRATION_CACHE_TTL_MS)
            } else {
                None
            };
            db.execute(
                "INSERT OR REPLACE INTO integration_results(fingerprint,resolution,head,checksum,worktree,expires_at)
                 VALUES(?,?,?,?,?,?)",
                params![key, resolution, head, checksum, self.worktree, expires],
            )?;
            ensure!(!cancel.is_cancelled(), "合并已取消");
            Ok(())
        })
    }
}

fn integration_key(
    dir: &Path,
    common: &str,
    identity: &str,
    cancel: &Cancellation,
) -> Result<String> {
    let config = project::git_bytes_cancellable(
        dir,
        &[
            "config",
            "--null",
            "--get-regexp",
            r"^(core|merge|rerere|diff|filter|submodule|checkout|commit|extensions)\.",
        ],
        cancel,
    )?;
    let attributes = attribute_digest(&Path::new(common).join("info/attributes"), cancel)?;
    let git_attributes = |name| -> Result<_> {
        let path = git_cancellable(dir, &["var", name], cancel)?;
        ensure!(
            !path.is_empty() && !path.contains(['\r', '\n']),
            "Git 属性路径无效"
        );
        let hash = attribute_digest(&dir.join(&path), cancel)?;
        Ok((path, hash))
    };
    let global = git_attributes("GIT_ATTR_GLOBAL")?;
    let system = git_attributes("GIT_ATTR_SYSTEM")?;
    let replacements = git_cancellable(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/replace/",
        ],
        cancel,
    )?;
    Ok(digest(json!([
        "ordered-linear-v3",
        identity,
        hex::encode(Sha256::digest(config)),
        attributes,
        global,
        system,
        replacements
    ])))
}

fn attribute_digest(path: &Path, cancel: &Cancellation) -> Result<Option<Vec<u8>>> {
    match fs::canonicalize(path) {
        Ok(target) => fingerprint(&target, cancel),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn is_oid(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

struct Pick {
    input: usize,
    sha: String,
    parent: String,
    origin: String,
    metadata: Vec<u8>,
}

fn commit_bytes(dir: &Path, sha: &str, cancel: &Cancellation) -> Result<Vec<u8>> {
    project::git_bytes_cancellable(
        dir,
        &["--no-replace-objects", "cat-file", "commit", sha],
        cancel,
    )
}

impl Pick {
    fn read(dir: &Path, input: usize, sha: &str, cancel: &Cancellation) -> Result<Self> {
        let raw = commit_bytes(dir, sha, cancel)?;
        let split = raw
            .windows(2)
            .position(|s| s == b"\n\n")
            .context("提交头无效")?;
        let mut parent = None;
        let mut origin = sha;
        let mut metadata = Vec::new();
        for line in raw[..split].split(|b| *b == b'\n') {
            if let Some(id) = line.strip_prefix(b"parent ") {
                ensure!(parent.is_none(), "无法线性重放多父提交 {sha}");
                parent = Some(std::str::from_utf8(id)?.to_owned());
            } else if let Some(id) = line.strip_prefix(b"workbench-origin ") {
                origin = std::str::from_utf8(id)?;
                ensure!(is_oid(origin), "提交来源无效 {sha}");
            } else if line.starts_with(b"author ")
                || line.starts_with(b"committer ")
                || line.starts_with(b"encoding ")
            {
                metadata.extend_from_slice(line);
                metadata.push(b'\n');
            }
        }
        // Keep provenance across bundles without changing a single byte of the message.
        metadata.extend_from_slice(format!("workbench-origin {origin}").as_bytes());
        metadata.extend_from_slice(&raw[split..]);
        Ok(Self {
            input,
            sha: sha.to_owned(),
            parent: parent.context("输入与基线没有共同历史")?,
            origin: origin.to_owned(),
            metadata,
        })
    }

    fn object(&self, before: &str, tree: &str) -> Vec<u8> {
        let mut raw = format!("tree {tree}\nparent {before}\n").into_bytes();
        raw.extend_from_slice(&self.metadata);
        raw
    }

    fn write(&self, dir: &Path, before: &str, tree: &str, cancel: &Cancellation) -> Result<String> {
        let mut cmd = Command::new("git");
        cmd.current_dir(dir)
            .args(["hash-object", "-t", "commit", "-w", "--stdin"]);
        let result =
            process::run(cmd, Some(&self.object(before, tree)), cancel, None)?.checked()?;
        let head = result.trim();
        ensure!(is_oid(head), "变基提交写入失败");
        Ok(head.to_owned())
    }

    fn apply(
        &self,
        dir: &Path,
        before: &str,
        cancel: &Cancellation,
    ) -> Result<(String, Vec<String>)> {
        let mut cmd = Command::new("git");
        cmd.current_dir(dir).args([
            "--no-replace-objects",
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            &format!("--merge-base={}", self.parent),
            before,
            &self.sha,
        ]);
        let mut stdout = String::new();
        let output = process::run(cmd, None, cancel, Some(&mut |s| stdout.push_str(s)))?;
        ensure!(
            matches!(output.code, 0 | 1),
            "重放 {} 失败: {}",
            self.sha,
            output.log
        );
        let mut fields = stdout.split_terminator('\0');
        let tree = fields.next().context("变基结果缺少文件树")?;
        let mut paths = fields
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        ensure!(
            is_oid(tree) && paths.is_empty() == (output.code == 0),
            "变基结果无效: {}",
            output.log
        );
        Ok((tree.to_owned(), paths))
    }

    fn verify(
        &self,
        dir: &Path,
        before: &str,
        head: &str,
        cancel: &Cancellation,
    ) -> Result<Vec<String>> {
        if self.parent == before {
            ensure!(self.sha == head, "原提交 {} 已改变", self.sha);
            return Ok(Vec::new());
        }
        let raw = commit_bytes(dir, head, cancel)?;
        let tree = raw
            .split(|b| *b == b'\n')
            .next()
            .and_then(|s| s.strip_prefix(b"tree "))
            .context("无效提交树")?;
        let tree = std::str::from_utf8(tree)?;
        ensure!(
            is_oid(tree) && raw == self.object(before, tree),
            "变基提交来源、顺序或文本不匹配: {}",
            self.sha
        );
        let (expected, paths) = self.apply(dir, before, cancel)?;
        if paths.is_empty() {
            ensure!(tree == expected, "变基提交内容不匹配: {}", self.sha);
        } else {
            let changed = git_cancellable(
                dir,
                &[
                    "--no-replace-objects",
                    "diff",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    &expected,
                    tree,
                    "--",
                ],
                cancel,
            )?;
            ensure!(
                changed
                    .split_terminator('\0')
                    .all(|p| paths.iter().any(|f| f == p)),
                "变基提交破坏了自动合并结果"
            );
            let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
            let resolved = tree_blob_entries(dir, tree, &path_refs, cancel)?;
            for (name, meta) in &resolved {
                ensure!(
                    (meta.starts_with("100644 blob ") || meta.starts_with("100755 blob "))
                        && paths.iter().any(|p| p == name),
                    "冲突文件索引异常: {name}"
                );
            }
            let missing: Vec<&str> = paths
                .iter()
                .map(String::as_str)
                .filter(|p| !resolved.contains_key(*p))
                .collect();
            if !missing.is_empty() {
                let ours = tree_blob_entries(dir, before, &missing, cancel)?;
                let theirs = tree_blob_entries(dir, &self.sha, &missing, cancel)?;
                for path in missing {
                    ensure!(
                        !ours.contains_key(path) || !theirs.contains_key(path),
                        "变基提交删除了冲突文件"
                    );
                }
            }
            let mut args = vec![
                "--no-replace-objects",
                "--literal-pathspecs",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-renames",
                "--text",
                "-U0",
                before,
                tree,
                "--",
            ];
            args.extend(paths.iter().map(String::as_str));
            ensure!(
                !has_added_marker(&project::git_bytes_cancellable(dir, &args, cancel)?),
                "变基提交仍有冲突标记"
            );
        }
        Ok(paths)
    }
}

fn plan(dir: &Path, base: &str, inputs: &[String], cancel: &Cancellation) -> Result<Vec<Pick>> {
    let mut seen = HashSet::new();
    let mut picks = Vec::new();
    for (i, input) in inputs.iter().enumerate() {
        ensure!(is_oid(input), "无效的输入提交 {input}");
        let commits = git_cancellable(
            dir,
            &[
                "--no-replace-objects",
                "rev-list",
                "--reverse",
                "--topo-order",
                input,
                "--not",
                base,
            ],
            cancel,
        )
        .with_context(|| format!("无法读取输入提交 {input}"))?;
        if commits.is_empty() {
            continue;
        }
        // The target can already contain a rewritten copy of a dependency.
        let target = project::git_bytes_cancellable(
            dir,
            &[
                "--no-replace-objects",
                "log",
                "--format=raw",
                "--no-color",
                "--no-notes",
                "--no-show-signature",
                "--no-decorate",
                "--no-patch",
                base,
                "--not",
                input,
            ],
            cancel,
        )?;
        for line in target.split(|b| *b == b'\n') {
            if let Some(id) = line
                .strip_prefix(b"commit ")
                .or_else(|| line.strip_prefix(b"workbench-origin "))
            {
                seen.insert(std::str::from_utf8(id)?.to_owned());
            }
        }
        for sha in commits.lines() {
            if seen.contains(sha) {
                continue;
            }
            let pick = Pick::read(dir, i, sha, cancel)?;
            if seen.insert(pick.origin.clone()) {
                picks.push(pick);
            }
            seen.insert(sha.to_owned());
        }
    }
    Ok(picks)
}

fn linear_history(
    dir: &Path,
    base: &str,
    head: &str,
    cancel: &Cancellation,
) -> Result<Vec<String>> {
    ensure!(is_oid(base) && is_oid(head), "无效的基线或产物提交");
    let log = git_cancellable(
        dir,
        &[
            "--no-replace-objects",
            "rev-list",
            "--parents",
            "--reverse",
            head,
            "--not",
            base,
        ],
        cancel,
    )?;
    let mut before = base;
    let mut commits = Vec::new();
    for line in log.lines() {
        let (sha, parents) = line.split_once(' ').context("产物提交未包含基线")?;
        ensure!(parents == before, "产物历史未从基线线性延续");
        commits.push(sha.to_owned());
        before = sha;
    }
    ensure!(before == head, "产物提交未包含基线");
    Ok(commits)
}

fn verify_prefix(
    dir: &Path,
    base: &str,
    picks: &[Pick],
    history: &[String],
    resuming: bool,
    cancel: &Cancellation,
) -> Result<Vec<String>> {
    let mut before = base;
    let mut resolved_paths = Vec::new();
    for (pick, sha) in picks.iter().zip(history) {
        let paths = pick.verify(dir, before, sha, cancel)?;
        if !paths.is_empty() {
            if resuming {
                ensure!(
                    resolution_head(dir, &pick.sha, cancel)? == *sha,
                    "已复核的冲突提交已改变"
                );
            }
            resolved_paths.extend(paths);
        }
        before = sha;
    }
    resolved_paths.sort();
    resolved_paths.dedup();
    Ok(resolved_paths)
}

pub(crate) fn check_history(
    dir: &Path,
    base: &str,
    inputs: &[String],
    head: &str,
    cancel: &Cancellation,
) -> Result<()> {
    let history = linear_history(dir, base, head, cancel)?;
    let picks = plan(dir, base, inputs, cancel)?;
    ensure!(history.len() >= picks.len(), "产物缺少输入提交");
    verify_prefix(dir, base, &picks, &history, false, cancel)?;
    Ok(())
}

pub(crate) fn check_result(
    dir: &Path,
    base: &str,
    inputs: &[String],
    head: &str,
    cancel: &Cancellation,
) -> Result<Vec<String>> {
    let history = linear_history(dir, base, head, cancel)?;
    let picks = plan(dir, base, inputs, cancel)?;
    ensure!(history.len() == picks.len(), "变基提交数量不符");
    verify_prefix(dir, base, &picks, &history, false, cancel)
}

pub(super) fn inputs_head(
    dir: &Path,
    base: &str,
    inputs: &[String],
    head: &str,
    cancel: &Cancellation,
) -> Result<String> {
    if inputs.is_empty() || base == head {
        return Ok(base.to_owned());
    }
    let resolve = || -> Result<Option<String>> {
        let history = linear_history(dir, base, head, cancel)?;
        let picks = plan(dir, base, inputs, cancel)?;
        if picks.is_empty() {
            return Ok(Some(base.to_owned()));
        }
        if history.len() < picks.len() {
            return Ok(None);
        }
        verify_prefix(dir, base, &picks, &history, false, cancel)?;
        Ok(history.get(picks.len() - 1).cloned())
    };
    match resolve() {
        Ok(Some(boundary)) => Ok(boundary),
        Ok(None) => Ok(base.to_owned()),
        Err(err) if cancel.is_cancelled() => Err(err),
        Err(_) => Ok(base.to_owned()),
    }
}

const BUSY: &[&str] = &[
    "MERGE_HEAD",
    "REVERT_HEAD",
    "REBASE_HEAD",
    "rebase-apply",
    "rebase-merge",
    "sequencer",
];

pub(super) fn check_admin(admin: &Path, head: &str, incoming: Option<&str>) -> Result<()> {
    ensure!(
        fs::read_to_string(admin.join("HEAD"))?.trim() == head,
        "工作区 HEAD 或分支已改变"
    );
    for name in BUSY {
        ensure!(
            !admin.join(name).try_exists()?,
            "工作区有未完成的合并或变基: {name}"
        );
    }
    let path = admin.join("CHERRY_PICK_HEAD");
    if let Some(sha) = incoming {
        ensure!(
            fs::read_to_string(path)
                .context("变基已被中止或提交")?
                .trim()
                == sha,
            "待重放提交已改变"
        );
    } else {
        ensure!(!path.try_exists()?, "工作区有未完成的合并或变基");
    }
    Ok(())
}

fn check_workspace(dir: &Path, head: &str, cancel: &Cancellation) -> Result<()> {
    let admin = git_cancellable(dir, &["rev-parse", "--absolute-git-dir"], cancel)?;
    check_admin(Path::new(&admin), head, None)?;
    ensure!(
        git_cancellable(
            dir,
            &[
                "status",
                "--porcelain",
                "--untracked-files=no",
                "--ignore-submodules=none"
            ],
            cancel
        )?
        .is_empty(),
        "工作区有未提交修改: {}",
        dir.display()
    );
    Ok(())
}

fn pause(dir: &Path, incoming: &str, cancel: &Cancellation) -> Result<anyhow::Error> {
    ensure!(!cancel.is_cancelled(), "变基已取消");
    // Leave Git's index and CHERRY_PICK_HEAD intact for a later retry.
    let err = project::git(
        dir,
        &[
            "--no-replace-objects",
            "-c",
            "rerere.enabled=false",
            "cherry-pick",
            "--no-edit",
            incoming,
        ],
    )
    .err()
    .context("未能重现变基冲突")?;
    ensure!(
        git_cancellable(dir, &["rev-parse", "--verify", "CHERRY_PICK_HEAD"], cancel)
            .as_deref()
            .ok()
            == Some(incoming),
        "重放提交 {incoming} 失败: {err:#}"
    );
    Ok(err)
}

fn replay(
    dir: &Path,
    mut head: String,
    picks: &[Pick],
    cancel: &Cancellation,
    progress: impl Fn(usize) -> Result<()>,
    resolver: Option<&Resolver<'_>>,
) -> Result<MergeOutcome> {
    let mut resolved_paths = Vec::new();
    let mut last = None;
    for pick in picks {
        ensure!(!cancel.is_cancelled(), "变基已取消");
        if last != Some(pick.input) {
            progress(pick.input)?;
            last = Some(pick.input);
        }
        let next = if pick.parent == head {
            pick.sha.clone()
        } else {
            let (tree, paths) = pick.apply(dir, &head, cancel)?;
            if !paths.is_empty() {
                let err = pause(dir, &pick.sha, cancel)?;
                let files = paths.join("\n");
                let Some(resolver) = resolver else {
                    bail!(
                        "候选合并冲突（{} 个文件），重放提交 {}\n{files}\n{err}",
                        paths.len(),
                        pick.sha
                    );
                };
                head = resolver.resolve_pick(dir, &head, &pick.sha, &paths, cancel)?;
                resolved_paths.extend(paths);
                continue;
            }
            pick.write(dir, &head, &tree, cancel)?
        };
        ensure!(!cancel.is_cancelled(), "变基已取消");
        project::git(
            dir,
            &[
                "--no-replace-objects",
                "checkout",
                "--detach",
                "--no-overwrite-ignore",
                &next,
            ],
        )?;
        head = next;
    }
    check_workspace(dir, &head, cancel)?;
    resolved_paths.sort();
    resolved_paths.dedup();
    Ok(MergeOutcome {
        head,
        resolved_paths,
    })
}

pub(crate) fn paused_conflict(
    dir: &Path,
    base: &str,
    inputs: &[String],
    cancel: &Cancellation,
) -> Result<Vec<String>> {
    let head = git_cancellable(dir, &["rev-parse", "HEAD"], cancel)?;
    let history = linear_history(dir, base, &head, cancel)?;
    let picks = plan(dir, base, inputs, cancel)?;
    let pick = picks.get(history.len()).context("没有待重放提交")?;
    let admin = git_cancellable(dir, &["rev-parse", "--absolute-git-dir"], cancel)?;
    check_admin(Path::new(&admin), &head, Some(&pick.sha))?;
    verify_prefix(dir, base, &picks, &history, true, cancel)?;
    let paths = conflict_paths(dir, cancel)?;
    let (_, expected) = pick.apply(dir, &head, cancel)?;
    ensure!(!paths.is_empty() && paths == expected, "冲突列表已改变");
    Ok(paths)
}

pub(crate) fn resume(
    dir: &Path,
    base: &str,
    inputs: &[String],
    resolver: &Resolver<'_>,
    cancel: &Cancellation,
) -> Result<MergeOutcome> {
    let mut head = git_cancellable(dir, &["rev-parse", "HEAD"], cancel)?;
    let history = linear_history(dir, base, &head, cancel)?;
    let picks = plan(dir, base, inputs, cancel)?;
    ensure!(history.len() <= picks.len(), "变基工作区含有额外提交");
    verify_prefix(dir, base, &picks, &history, true, cancel)?;
    let mut remaining = &picks[history.len()..];
    let admin = git_cancellable(dir, &["rev-parse", "--absolute-git-dir"], cancel)?;
    if Path::new(&admin).join("CHERRY_PICK_HEAD").try_exists()? {
        let (pick, rest) = remaining.split_first().context("没有待重放提交")?;
        let (_, paths) = pick.apply(dir, &head, cancel)?;
        head = resolver.resolve_pick(dir, &head, &pick.sha, &paths, cancel)?;
        remaining = rest;
    } else {
        check_workspace(dir, &head, cancel)?;
    }
    let outcome = replay(dir, head, remaining, cancel, |_| Ok(()), Some(resolver))?;
    let resolved_paths = check_result(dir, base, inputs, &outcome.head, cancel)?;
    Ok(MergeOutcome {
        head: outcome.head,
        resolved_paths,
    })
}

struct IntegrationGateGuard<'a> {
    guard: Option<MutexGuard<'a, ()>>,
    notify: Arc<tokio::sync::Notify>,
}

impl Drop for IntegrationGateGuard<'_> {
    fn drop(&mut self) {
        // Drop the mutex guard before waking waiters so they observe it unlocked.
        self.guard.take();
        self.notify.notify_waiters();
    }
}

fn integration_notify(gate: &Arc<Mutex<()>>) -> Arc<tokio::sync::Notify> {
    static SIGNALS: LazyLock<Mutex<HashMap<usize, Weak<tokio::sync::Notify>>>> =
        LazyLock::new(Default::default);
    let mut signals = SIGNALS
        .lock()
        .expect("integration signal registry poisoned");
    let key = Arc::as_ptr(gate) as usize;
    if let Some(notify) = signals.get(&key).and_then(Weak::upgrade) {
        return notify;
    }
    signals.retain(|_, weak| weak.strong_count() != 0);
    let notify = Arc::new(tokio::sync::Notify::new());
    signals.insert(key, Arc::downgrade(&notify));
    notify
}

fn acquire_integration_gate<'a>(
    gate: &'a Arc<Mutex<()>>,
    cancel: &Cancellation,
    on_wait: impl FnOnce() -> Result<()>,
) -> Result<IntegrationGateGuard<'a>> {
    ensure!(!cancel.is_cancelled(), "合并已取消");
    let notify = integration_notify(gate);
    match gate.try_lock() {
        Ok(guard) => {
            return Ok(IntegrationGateGuard {
                guard: Some(guard),
                notify,
            });
        }
        Err(TryLockError::Poisoned(_)) => panic!("integration lock poisoned"),
        Err(TryLockError::WouldBlock) => {}
    }
    on_wait()?;
    let guard = process::runtime()?.block_on(async {
        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            ensure!(!cancel.is_cancelled(), "合并已取消");
            match gate.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(_)) => panic!("integration lock poisoned"),
                Err(TryLockError::WouldBlock) => {}
            }
            tokio::select! {
                biased;
                _ = &mut cancelled => bail!("合并已取消"),
                _ = &mut notified => {}
            }
        }
    })?;
    Ok(IntegrationGateGuard {
        guard: Some(guard),
        notify,
    })
}

pub(crate) fn ordered(
    integration: Integration<'_>,
    dir: &Path,
    inputs: &[String],
    cancel: &Cancellation,
    progress: impl Fn(usize) -> Result<()>,
    resolver: Option<&Resolver<'_>>,
) -> Result<MergeOutcome> {
    let git = |args: &[&str]| git_cancellable(dir, args, cancel);
    let base = git(&["rev-parse", "HEAD"])?;
    if inputs.is_empty() {
        check_workspace(dir, &base, cancel)?;
        return Ok(MergeOutcome {
            head: base,
            resolved_paths: Vec::new(),
        });
    }
    for sha in inputs {
        ensure!(is_oid(sha), "无效的合并提交 {sha}");
    }
    let common = git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let identity = digest(json!([common, base, inputs]));
    let policy = if let Some(r) = resolver {
        Some(match Candidate::load(r.st, dir, r.candidate)? {
            Some(c) => digest(json!([r.worker, r.contracts, c.lead, c.goal])),
            None => digest(json!([r.worker, r.contracts])),
        })
    } else {
        None
    };
    let gate = integration.st.gate("integration", &identity);
    let _guard = acquire_integration_gate(&gate, cancel, || {
        (integration.stage)("正在等待相同输入的集成结果")
    })?;
    // Older Git versions cannot report the effective attributes paths.
    let key = integration_key(dir, &common, &identity, cancel).ok();
    ensure!(!cancel.is_cancelled(), "合并已取消");
    check_workspace(dir, &base, cancel)?;
    if let Some(key) = key.as_deref()
        && let Some((resolution, head, checksum)) = integration.lookup(key, policy.as_deref())?
    {
        let checkout = || -> Result<Vec<String>> {
            ensure!(
                is_oid(&head) && checksum == digest(json!([key, resolution, head])),
                "集成记录不匹配"
            );
            git(&["cat-file", "-e", &format!("{head}^{{tree}}")])?;
            let resolved_paths = check_result(dir, &base, inputs, &head, cancel)?;
            ensure!(
                !resolved_paths.is_empty() == !resolution.is_empty(),
                "集成冲突策略不匹配"
            );
            ensure!(
                integration_key(dir, &common, &identity, cancel)? == key,
                "集成配置已改变"
            );
            git(&[
                "--no-replace-objects",
                "checkout",
                "--detach",
                "--no-overwrite-ignore",
                &head,
            ])?;
            check_workspace(dir, &head, cancel)?;
            Ok(resolved_paths)
        };
        match checkout() {
            Ok(resolved_paths) => {
                (integration.stage)(&format!("已复用集成结果 {head}"))?;
                ensure!(!cancel.is_cancelled(), "合并已取消");
                return Ok(MergeOutcome {
                    head,
                    resolved_paths,
                });
            }
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(_) => {
                integration.invalidate(key, &resolution)?;
                check_workspace(dir, &base, cancel)?;
                (integration.stage)("集成结果校验失败，正在重新变基")?;
            }
        }
    }
    let picks = plan(dir, &base, inputs, cancel)?;
    let outcome = replay(dir, base.clone(), &picks, cancel, progress, resolver)?;
    let history = linear_history(dir, &base, &outcome.head, cancel)?;
    ensure!(
        history.len() == picks.len()
            && verify_prefix(dir, &base, &picks, &history, true, cancel)? == outcome.resolved_paths,
        "变基结果不匹配"
    );
    let resolution = if outcome.resolved() {
        policy.as_deref().expect("resolved rebase")
    } else {
        ""
    };
    if let Some(key) = key.as_deref()
        && integration_key(dir, &common, &identity, cancel)
            .ok()
            .as_deref()
            == Some(key)
    {
        integration.publish(key, resolution, &outcome.head, cancel)?;
        if cancel.is_cancelled() {
            integration.invalidate(key, resolution)?;
            bail!("合并已取消");
        }
    }
    ensure!(!cancel.is_cancelled(), "合并已取消");
    Ok(outcome)
}

pub(crate) fn conflict_paths(dir: &Path, cancel: &Cancellation) -> Result<Vec<String>> {
    let entries = git_cancellable(dir, &["ls-files", "--unmerged", "-z"], cancel)?;
    let mut paths = Vec::new();
    for entry in entries.split_terminator('\0') {
        let (_, path) = entry.split_once('\t').context("冲突索引路径无效")?;
        if paths.last().map(String::as_str) != Some(path) {
            paths.push(path.to_owned());
        }
    }
    Ok(paths)
}

fn resolution_head(dir: &Path, incoming: &str, cancel: &Cancellation) -> Result<String> {
    ensure!(is_oid(incoming), "无效的冲突提交");
    git_cancellable(
        dir,
        &[
            "rev-parse",
            "--verify",
            &format!("{RESOLUTION_REF}/{incoming}"),
        ],
        cancel,
    )
}

pub(super) fn check_resolution(
    dir: &Path,
    before: &str,
    incoming: &str,
    cancel: &Cancellation,
) -> Result<MergeOutcome> {
    let head = git_cancellable(dir, &["rev-parse", "HEAD"], cancel)?;
    check_workspace(dir, &head, cancel)?;
    let history = linear_history(dir, before, &head, cancel)?;
    let picks = plan(dir, before, &[incoming.to_owned()], cancel)?;
    ensure!(
        history.len() == picks.len(),
        "冲突工作区与已校验的变基提交不一致"
    );
    let resolved_paths = verify_prefix(dir, before, &picks, &history, true, cancel)?;
    ensure!(
        !resolved_paths.is_empty(),
        "冲突工作区与已校验的变基提交不一致"
    );
    Ok(MergeOutcome {
        head,
        resolved_paths,
    })
}

impl Resolver<'_> {
    pub(crate) fn resolve(
        &self,
        dir: &Path,
        before: &str,
        incoming: &str,
        paths: &[String],
        cancel: &Cancellation,
    ) -> Result<MergeOutcome> {
        ensure!(conflict_paths(dir, cancel)? == paths, "冲突列表已改变");
        resume(dir, before, &[incoming.to_owned()], self, cancel)
    }

    fn resolve_pick(
        &self,
        dir: &Path,
        before: &str,
        incoming: &str,
        paths: &[String],
        cancel: &Cancellation,
    ) -> Result<String> {
        self.resolve_inner(dir, before, incoming, paths, cancel)
            .map_err(|e| {
                anyhow::anyhow!(
                    "解决合并冲突失败，工作区 {}，提交 {before} + {incoming}\n{}\n{e:#}",
                    dir.display(),
                    paths.join("\n")
                )
            })
    }

    fn resolve_inner(
        &self,
        dir: &Path,
        before: &str,
        incoming: &str,
        paths: &[String],
        cancel: &Cancellation,
    ) -> Result<String> {
        let git = |args: &[&str]| git_cancellable(dir, args, cancel);
        let original = Snapshot::read(dir, before, incoming, paths, cancel)?;
        ensure!(
            !paths.is_empty()
                && original.index.conflicts.len() == paths.len()
                && original.index.conflicts.keys().all(|p| paths.contains(p)),
            "冲突列表已改变"
        );
        let candidate = Candidate::load(self.st, dir, self.candidate)?;
        let merge = Merge {
            before,
            incoming,
            paths,
            original: &original,
            cancel,
            candidate: candidate.as_ref(),
            conflict: json!({"head":before,"incoming":incoming,"paths":paths}),
        };
        let mut feedback = match &candidate {
            Some(c) => self
                .st
                .read_snapshot(|db| rejection(db, &c.session, &merge.conflict, None))?,
            None => None,
        };
        let mut round = 0;
        let head = loop {
            ensure!(!cancel.is_cancelled(), "合并已取消");
            if round > 0 {
                (self.stage)(&format!("正在纠正冲突解决结果 {round}/{MAX_CORRECTIONS}"))?;
            } else if feedback.is_some() {
                (self.stage)("正在解决合并冲突，已恢复上次失败反馈")?;
            } else {
                (self.stage)(&format!("正在解决合并冲突（{} 个文件）", paths.len()))?;
            }
            let prompt = prompts::merge_conflict_prompt(
                paths,
                before,
                incoming,
                self.contracts,
                candidate.as_ref().map(|c| c.goal.as_str()),
                feedback.as_ref(),
            );

            // Reproduce the original conflict for each attempt, even after a staged rejection.
            let temp = tempfile::tempdir()?;
            let scratch = temp.path().join("resolve");
            let path = scratch.to_str().context("临时工作区路径无效")?;
            git(&[
                "--no-replace-objects",
                "worktree",
                "add",
                "--detach",
                path,
                before,
            ])?;
            let result = self.run_agent(&scratch, &merge, &prompt);
            let _ = project::git(dir, &["worktree", "remove", "--force", path]);
            let (tree, rejected) = match result? {
                Resolution::Accepted(head) => break head,
                Resolution::Rejected { tree, feedback } => (tree, feedback),
            };
            let c = candidate.as_ref().context("缺少候选会话")?;
            let reason = crate::state::field(&rejected, "reason")?;
            self.st.write(&c.root, |db| {
                c.check(db, dir, cancel)?;
                log(
                    db,
                    &c.session,
                    None,
                    Some(&format!("build:{}", c.run)),
                    &json!({
                        "kind":"merge_rejected","conflict":merge.conflict,"tree":tree,
                        "round":round,"feedback":rejected,"text":reason
                    }),
                )
            })?;
            ensure!(
                round < MAX_CORRECTIONS,
                "已自动纠正 {MAX_CORRECTIONS} 次，仍未通过。{reason}"
            );
            feedback = Some(rejected);
            round += 1;
        };
        if let Some(c) = &candidate {
            self.st.read_snapshot(|db| c.check(db, dir, cancel))?;
        }
        git(&[
            "update-ref",
            "--no-deref",
            &format!("{RESOLUTION_REF}/{incoming}"),
            &head,
        ])?;
        ensure!(
            Snapshot::read(dir, before, incoming, paths, cancel)? == original,
            "原冲突工作区已改变"
        );
        // Do not interrupt Git between updating the index and moving detached HEAD.
        ensure!(!cancel.is_cancelled(), "合并已取消");
        project::git(dir, &["--no-replace-objects", "reset", "--merge", &head])?;
        check_workspace(dir, &head, cancel)?;
        Ok(head)
    }

    fn run_agent(
        &self,
        dir: &Path,
        merge: &Merge<'_>,
        prompt: &str,
    ) -> Result<Resolution> {
        let (before, incoming, paths) = (merge.before, merge.incoming, merge.paths);
        let (original, cancel) = (merge.original, merge.cancel);
        let git = |args: &[&str]| git_cancellable(dir, args, cancel);
        let err = pause(dir, incoming, cancel)?;
        let start = Snapshot::read(dir, before, incoming, paths, cancel)
            .with_context(|| format!("无法重现原合并: {err}"))?;
        let expected = &original.index;
        ensure!(start.index == *expected, "重现合并的索引与原工作区不一致");
        ensure!(
            start.files == original.files,
            "原冲突文件已有修改，已保留现场"
        );
        let commands = crate::validation::WorkerCommands::prepare(dir, before, cancel)?;
        self.st.agent.run_session(
            self.worker.clone(),
            process::Invocation {
                dir,
                system_prompt: None,
                prompt,
                schema: None,
                images: &[],
            },
            process::AgentSession::Ephemeral,
            Some(&commands),
            process::CodexPolicy::Worker(process::Subagents::Disabled),
            cancel,
            self.metering_report(self.worker, MergeEventMode::WithProgress, "merge_resolve"),
        )?;
        ensure!(!cancel.is_cancelled(), "合并已取消");
        (self.stage)("正在校验冲突解决结果")?;
        let end = Snapshot::read(dir, before, incoming, paths, cancel)?;
        ensure!(start.state == end.state, "代理改变了合并状态或提交历史");
        check_unchanged(&start.untracked, &end.untracked, "未跟踪文件")?;
        check_unchanged(
            &expected.other,
            &end.index.other,
            "冲突范围外的索引或自动合并结果",
        )?;

        let mut unfinished = None;
        let mut add = vec!["--literal-pathspecs", "add", "--"];
        let mut remove = vec!["--literal-pathspecs", "rm", "-f", "--"];
        for (path, stages) in &end.index.conflicts {
            ensure!(
                expected.conflicts.get(path) == Some(stages),
                "冲突索引已改变: {path}"
            );
            if start.files[path] == end.files[path] {
                // Only the disposable index may capture an unfinished tree for feedback.
                ensure!(merge.candidate.is_some(), "冲突文件尚未解决: {path}");
                unfinished = Some(path);
            }
            if end.files[path].is_some() {
                add.push(path);
            } else {
                remove.push(path);
            }
        }
        if add.len() > 3 {
            git(&add)?;
        }
        if remove.len() > 4 {
            git(&remove)?;
        }
        let index = Index::read(dir, paths, cancel)?;
        ensure!(index.conflicts.is_empty(), "索引仍有未解决的冲突");
        ensure!(index.other == expected.other, "暂存破坏了自动合并结果");
        git(&["diff", "--quiet", "--ignore-submodules=none", "--"]).context("仍有未暂存修改")?;
        let tree = git(&["write-tree"])?;
        if let Some(c) = merge.candidate
            && let Some(previous) = self
                .st
                .read_snapshot(|db| rejection(db, &c.session, &merge.conflict, Some(&tree)))?
        {
            bail!(
                "重复提交已拒绝的解决结果，已停止纠正。{}",
                crate::state::field(&previous, "reason")?
            );
        }
        let staged = Snapshot::read(dir, before, incoming, paths, cancel)?;
        let check_review = || -> Result<()> {
            ensure!(git(&["write-tree"])? == tree, "复核期间暂存内容已改变");
            ensure!(
                Snapshot::read(dir, before, incoming, paths, cancel)? == staged,
                "复核期间工作区已改变"
            );
            Ok(())
        };
        let mut reason = if let Some(path) = unfinished {
            Some(format!("冲突文件尚未解决: {path}"))
        } else {
            match self.validate(dir, merge, &index) {
                Err(error) => Some(format!("{error:#}")),
                Ok(single_side) if !single_side.is_empty() => {
                    let reason =
                        self.review_resolution(dir, before, incoming, &single_side, cancel)?;
                    check_review()?;
                    reason
                }
                Ok(_) => None,
            }
        };
        if let Some(c) = merge.candidate {
            let diff = json!({
                "head": merge.diff_from(dir, before, &tree)?,
                "incoming": merge.diff_from(dir, incoming, &tree)?,
            });
            if reason.is_none() {
                (self.stage)("协调员正在复核冲突解决结果")?;
                let context = json!({
                    "goal":c.goal,"conflict":merge.conflict,"tasks":self.contracts
                });
                let prompt = prompts::candidate_merge_review_prompt(&context, &diff);
                let answer = self.st.agent.call(
                    c.lead.clone(),
                    process::Invocation {
                        dir,
                        system_prompt: None,
                        prompt: &prompt,
                        schema: Some(&super::schema::<CandidateMergeReview>()?),
                        images: &[],
                    },
                    cancel,
                    self.metering_report(&c.lead, MergeEventMode::WithProgress, "merge_review"),
                )?;
                check_review()?;
                let review: CandidateMergeReview = serde_json::from_str(&answer)?;
                reason = (!review.approved).then_some(review.reason);
            }
            if let Some(reason) = reason {
                ensure!(!reason.trim().is_empty(), "协调员未说明拒绝原因");
                let reason = prompts::truncate_verification_log(
                    &reason,
                    prompts::VERIFICATION_LOG_MAX_CHARS,
                );
                return Ok(Resolution::Rejected {
                    tree,
                    feedback: json!({"reason":reason,"diff":diff}),
                });
            }
        } else if let Some(reason) = reason {
            bail!("{reason}");
        }
        ensure!(!cancel.is_cancelled(), "合并已取消");
        let pick = Pick::read(dir, 0, incoming, cancel)?;
        let head = pick.write(dir, before, &tree, cancel)?;
        ensure!(
            !pick.verify(dir, before, &head, cancel)?.is_empty(),
            "未能重现变基冲突"
        );
        Ok(Resolution::Accepted(head))
    }

    fn validate<'a>(
        &self,
        dir: &Path,
        merge: &Merge<'a>,
        index: &Index,
    ) -> Result<Vec<&'a str>> {
        let (before, paths) = (merge.before, merge.paths);
        let (expected, cancel) = (&merge.original.index, merge.cancel);
        let git = |args: &[&str]| git_cancellable(dir, args, cancel);
        let mut single_side = Vec::new();
        for path in paths {
            let result = index.resolved.get(path);
            let [base, ours, theirs] = &expected.conflicts[path];
            if result.is_none() {
                ensure!(
                    ours.is_none() || theirs.is_none(),
                    "冲突文件被删除: {path}"
                );
            }
            if ours != theirs {
                ensure!(
                    result != base.as_ref(),
                    "冲突文件被还原到共同基线: {path}"
                );
                if (result == ours.as_ref() && theirs != base)
                    || (result == theirs.as_ref() && ours != base)
                {
                    ensure!(
                        base.is_some() && (ours.is_some() || theirs.is_some()),
                        "整份单侧覆盖会丢失另一方成果: {path}"
                    );
                    single_side.push(path.as_str());
                }
            }
            let added = project::git_bytes_cancellable(
                dir,
                &[
                    "--literal-pathspecs",
                    "diff",
                    "--cached",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--no-color",
                    "--text",
                    "--unified=0",
                    before,
                    "--",
                    path,
                ],
                cancel,
            )?;
            ensure!(!has_added_marker(&added), "仍有冲突标记: {path}");
        }
        let mut check = vec![
            "--literal-pathspecs",
            "-c",
            "core.whitespace=-trailing-space,-space-before-tab",
            "diff",
            "--cached",
            "--check",
            before,
            "--",
        ];
        check.extend(paths.iter().map(String::as_str));
        git(&check).context("冲突解决结果未通过检查")?;
        Ok(single_side)
    }

    fn review_resolution(
        &self,
        dir: &Path,
        before: &str,
        incoming: &str,
        paths: &[&str],
        cancel: &Cancellation,
    ) -> Result<Option<String>> {
        (self.stage)("正在复核单侧文件是否保留双方改动")?;
        let prompt = crate::prompts::merge_review_prompt(paths, before, incoming, self.contracts);
        let answer = self.st.agent.call(
            self.worker.clone(),
            process::Invocation {
                dir,
                system_prompt: None,
                prompt: &prompt,
                schema: Some(&super::schema::<MergeReview>()?),
                images: &[],
            },
            cancel,
            self.metering_report(self.worker, MergeEventMode::UsageOnly, "merge_review"),
        )?;
        let review: MergeReview = serde_json::from_str(&answer).context("单侧文件复核结果无效")?;
        ensure!(review.files.len() == paths.len(), "单侧文件复核数量不符");
        for path in paths {
            let file = review
                .files
                .iter()
                .find(|f| f.path == *path)
                .with_context(|| format!("单侧文件未复核: {path}"))?;
            ensure!(
                !file.reason.trim().is_empty(),
                "单侧文件缺少复核依据: {path}"
            );
            if !file.preserved {
                return Ok(Some(format!(
                    "整份单侧覆盖会丢失另一方成果: {path}\n{}",
                    file.reason
                )));
            }
        }
        Ok(None)
    }

    fn metering_report(
        &self,
        config: &AgentConfig,
        mode: MergeEventMode,
        purpose: &'static str,
    ) -> impl FnMut(Value) + Send + '_ {
        let mut normalizer = process::UsageNormalizer::from_agent_config(config);
        let event_sink = self.event;
        move |event: Value| {
            if process::UsageNormalizer::is_metering_event(&event) {
                if let Some(norm) = normalizer.as_mut()
                    && let Some(usage) = norm.normalize_counted_usage(event, purpose)
                {
                    event_sink(usage);
                }
                return;
            }
            if matches!(mode, MergeEventMode::WithProgress)
                && !matches!(event["kind"].as_str(), Some("files" | "codex_fork" | "acp"))
            {
                event_sink(event);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum MergeEventMode {
    WithProgress,
    UsageOnly,
}

fn tree_blob_entries(
    dir: &Path,
    rev: &str,
    paths: &[&str],
    cancel: &Cancellation,
) -> Result<BTreeMap<String, String>> {
    let mut args = vec![
        "--no-replace-objects",
        "--literal-pathspecs",
        "ls-tree",
        "-rz",
        rev,
        "--",
    ];
    args.extend_from_slice(paths);
    let raw = git_cancellable(dir, &args, cancel)?;
    let mut entries = BTreeMap::new();
    for entry in raw.split_terminator('\0') {
        let (meta, name) = entry
            .split_once('\t')
            .with_context(|| format!("冲突文件索引异常: {entry}"))?;
        entries.insert(name.to_owned(), meta.to_owned());
    }
    Ok(entries)
}

fn check_unchanged<T: PartialEq>(
    before: &BTreeMap<String, T>,
    after: &BTreeMap<String, T>,
    kind: &str,
) -> Result<()> {
    if before != after
        && let Some(path) = before
            .keys()
            .chain(after.keys())
            .find(|p| before.get(*p) != after.get(*p))
    {
        bail!("代理改变了{kind}: {path}");
    }
    Ok(())
}

fn has_added_marker(diff: &[u8]) -> bool {
    diff.split(|b| *b == b'\n').any(|line| {
        let Some(line) = line.strip_prefix(b"+") else {
            return false;
        };
        let line = line.trim_ascii_start();
        line.starts_with(b"<<<<<<<")
            || line.starts_with(b"|||||||")
            || line.starts_with(b">>>>>>>")
            || line.trim_ascii_end() == b"======="
    })
}

#[derive(Default, PartialEq)]
struct Index {
    other: BTreeMap<String, String>,
    conflicts: BTreeMap<String, [Option<String>; 3]>,
    resolved: BTreeMap<String, String>,
}

impl Index {
    fn read(dir: &Path, paths: &[String], cancel: &Cancellation) -> Result<Self> {
        let raw = git_cancellable(dir, &["ls-files", "-v", "--stage", "-z"], cancel)?;
        let mut index = Self::default();
        for entry in raw.split_terminator('\0') {
            let (meta, path) = entry.split_once('\t').context("索引路径无效")?;
            let mut fields = meta.split_whitespace();
            let (Some(flag), Some(mode), Some(blob), Some(stage)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                bail!("索引条目无效: {path}");
            };
            if stage != "0" {
                let slot = match stage {
                    "1" => 0,
                    "2" => 1,
                    "3" => 2,
                    _ => bail!("索引阶段无效: {path}"),
                };
                index.conflicts.entry(path.into()).or_default()[slot] = Some(blob.into());
            } else if paths.iter().any(|p| p == path) {
                ensure!(
                    flag == "H" && matches!(mode, "100644" | "100755"),
                    "冲突路径索引类型异常: {path}"
                );
                index.resolved.insert(path.into(), blob.into());
            } else {
                index.other.insert(path.into(), meta.into());
            }
        }
        Ok(index)
    }
}

#[derive(PartialEq)]
struct Snapshot {
    state: Vec<Option<Vec<u8>>>,
    index: Index,
    files: BTreeMap<String, Option<Vec<u8>>>,
    untracked: BTreeMap<String, Option<Vec<u8>>>,
}

fn fingerprint(path: &Path, cancel: &Cancellation) -> Result<Option<Vec<u8>>> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut hash = Sha256::new();
    if meta.is_symlink() {
        hash.update(b"link");
        hash.update(fs::read_link(path)?.as_os_str().as_encoded_bytes());
    } else {
        ensure!(meta.is_file(), "无法安全检查文件: {}", path.display());
        let mut file = fs::File::open(path)?;
        let mut buf = [0; 16384];
        loop {
            ensure!(!cancel.is_cancelled(), "合并已取消");
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
    }
    Ok(Some(hash.finalize().to_vec()))
}

impl Snapshot {
    fn read(
        dir: &Path,
        before: &str,
        incoming: &str,
        paths: &[String],
        cancel: &Cancellation,
    ) -> Result<Self> {
        let git = |args: &[&str]| git_cancellable(dir, args, cancel);
        let admin = git(&["rev-parse", "--absolute-git-dir"])?;
        let admin = Path::new(&admin);
        check_admin(admin, before, Some(incoming))?;
        let state = [
            "MERGE_MSG",
            "MERGE_MODE",
            "MERGE_AUTOSTASH",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "ORIG_HEAD",
            "AUTO_MERGE",
            "logs/HEAD",
        ]
        .iter()
        .map(|name| fingerprint(&admin.join(name), cancel))
        .collect::<Result<_>>()?;
        let index = Index::read(dir, paths, cancel)?;
        let dirty = git(&[
            "diff",
            "--no-renames",
            "--name-only",
            "--ignore-submodules=none",
            "-z",
            "--",
        ])?;
        for path in dirty.split_terminator('\0') {
            ensure!(
                index.conflicts.contains_key(path),
                "越界或未暂存修改: {path}"
            );
        }
        let mut files = BTreeMap::new();
        for path in index.conflicts.keys() {
            files.insert(path.clone(), fingerprint(&dir.join(path), cancel)?);
        }
        let mut untracked = BTreeMap::new();
        for path in git(&["ls-files", "--others", "-z"])?.split_terminator('\0') {
            ensure!(!cancel.is_cancelled(), "合并已取消");
            untracked.insert(path.to_owned(), fingerprint(&dir.join(path), cancel)?);
        }
        Ok(Self {
            state,
            index,
            files,
            untracked,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::git;

    const SHARED: &str = "shared [1].txt";

    fn commit(dir: &Path, files: &[(&str, &str)]) -> Result<String> {
        for (name, text) in files {
            fs::write(dir.join(name), text)?;
            git(dir, &["--literal-pathspecs", "add", "--", name])?;
        }
        git(dir, &["commit", "-m", "fixture"])?;
        git(dir, &["rev-parse", "HEAD"])
    }

    fn inputs(dir: &Path) -> Result<Vec<String>> {
        fs::create_dir(dir)?;
        git(dir, &["init"])?;
        let base = commit(dir, &[(SHARED, "base\n"), ("keep", "keep\n")])?;
        let ours = commit(dir, &[(SHARED, "ours\n")])?;
        git(dir, &["checkout", "--detach", &base])?;
        let theirs = commit(dir, &[(SHARED, "theirs\n"), ("auto", "automatic\n")])?;
        git(dir, &["checkout", "--detach", &base])?;
        let tail = commit(dir, &[("tail", "last\n")])?;
        git(dir, &["checkout", "--detach", &base])?;
        Ok(vec![ours, theirs, tail])
    }

    fn integration(st: &State) -> Integration<'_> {
        Integration {
            st,
            worktree: None,
            stage: &|_| Ok(()),
        }
    }

    fn run(dir: &Path, inputs: &[String], mock: process::MockAgent) -> Result<MergeOutcome> {
        let db = tempfile::tempdir()?;
        let mut st = State::open(db.path())?;
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(mock);
        let resolver = Resolver {
            st: &st,
            worker: &AgentConfig {
                provider: "antigravity".into(),
                ..Default::default()
            },
            contracts: &[json!({"delivery":"接口","boardPostId":1,"kind":"contract","body":"约束"})],
            candidate: None,
            stage: &|_| Ok(()),
            event: &|_| {},
        };
        ordered(
            integration(&st),
            dir,
            inputs,
            &Cancellation::default(),
            |_| Ok(()),
            Some(&resolver),
        )
    }

    #[test]
    fn rejected_agent_changes_leave_original_conflict_retryable() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("repo");
        let inputs = inputs(&dir)?;
        for (mode, diagnostic) in [
            ("unstaged", "keep"),
            ("staged", "索引"),
            ("untracked", "未跟踪"),
            ("ours", "单侧"),
            ("theirs", "单侧"),
            ("markers", "冲突标记"),
            ("untouched", "尚未解决"),
            ("commit", "HEAD"),
            ("abort", "中止"),
            ("cancel", "取消"),
        ] {
            let err = run(
                &dir,
                &inputs,
                Box::new(move |_, inv, cancel| {
                    if inv.schema.is_some() && mode == "ours" {
                        return Ok(json!({"files":[{"path":SHARED,"preserved":false,"reason":"缺失待合并内容"}]}).to_string());
                    }
                    let dir = inv.dir;
                    match mode {
                        "untouched" => return Ok(String::new()),
                        "abort" => {
                            git(dir, &["cherry-pick", "--abort"])?;
                            return Ok(String::new());
                        }
                        "unstaged" => fs::write(dir.join("keep"), "lost")?,
                        "staged" => {
                            git(dir, &["rm", "-f", "auto"])?;
                        }
                        "untracked" => fs::write(dir.join("extra"), "extra")?,
                        "cancel" => cancel.cancel(),
                        _ => {}
                    }
                    let text = match mode {
                        "ours" => "ours\n",
                        "theirs" => "theirs\n",
                        "markers" => "merged\n  ||||||| base\n",
                        _ => "merged\n",
                    };
                    fs::write(dir.join(SHARED), text)?;
                    git(dir, &["--literal-pathspecs", "add", "--", SHARED])?;
                    if mode == "commit" {
                        git(dir, &["commit", "--no-edit"])?;
                    }
                    Ok(String::new())
                }),
            )
            .unwrap_err();
            assert!(err.to_string().contains(diagnostic), "{mode}: {err:#}");
            assert_eq!(git(&dir, &["rev-parse", "HEAD"])?, inputs[0]);
            assert_eq!(git(&dir, &["rev-parse", "CHERRY_PICK_HEAD"])?, inputs[1]);
            assert_eq!(
                conflict_paths(&dir, &Cancellation::default())?,
                vec![SHARED]
            );
            assert_eq!(git(&dir, &["show", ":auto"])?, "automatic");
            git(&dir, &["cherry-pick", "--abort"])?;
        }
        Ok(())
    }

    #[test]
    fn shared_dependencies_keep_order_messages_and_empty_commits() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("repo");
        let st = State::open(&tmp.path().join("state"))?;
        let cancel = Cancellation::default();
        let sources = inputs(&dir)?;
        let base = git(&dir, &["rev-parse", "HEAD"])?;
        git(&dir, &["checkout", "--detach", &sources[2]])?;
        git(
            &dir,
            &[
                "commit",
                "--allow-empty",
                "--cleanup=verbatim",
                "-m",
                "同名标题\n\n# 正文\n\nSigned-off-by: A <a@example.org>",
            ],
        )?;
        let empty = git(&dir, &["rev-parse", "HEAD"])?;
        git(&dir, &["checkout", "--detach", &base])?;
        let deps = vec![sources[0].clone(), empty.clone()];
        let integrate =
            |inputs: &[String]| ordered(integration(&st), &dir, inputs, &cancel, |_| Ok(()), None);
        let integrated = integrate(&deps)?;
        assert!(!integrated.resolved());
        assert_eq!(integrate(&deps)?, integrated);
        let left = commit(&dir, &[("left", "left")])?;
        git(&dir, &["checkout", "--detach", &empty])?;
        let right = commit(&dir, &[("right", "right")])?;
        git(&dir, &["checkout", "--detach", &base])?;
        let tasks = vec![left.clone(), right.clone(), empty.clone(), left.clone()];
        let outcome = integrate(&tasks)?;
        assert!(!outcome.resolved());
        let commits = linear_history(&dir, &base, &outcome.head, &cancel)?;
        assert_eq!(commits.len(), 5);
        assert_eq!(commits[0], sources[0]);
        assert_eq!(commits[2], integrated.head);
        assert_eq!(commits[3], left);
        assert_eq!(
            git(&dir, &["show", "-s", "--format=%B", &commits[2]])?,
            git(&dir, &["show", "-s", "--format=%B", &empty])?
        );
        assert_eq!(git(&dir, &["show", "HEAD:right"])?, "right");
        check_history(&dir, &base, &deps, &outcome.head, &cancel)?;
        assert!(check_result(&dir, &base, &deps, &outcome.head, &cancel).is_err());
        assert!(check_history(&dir, &base, &tasks, &left, &cancel).is_err());
        assert!(check_history(&dir, &base, &[right, left], &outcome.head, &cancel).is_err());
        let wrong_tree = git(&dir, &["rev-parse", "HEAD^{tree}"])?;
        let wrong = Pick::read(&dir, 1, &sources[2], &cancel)?.write(
            &dir,
            &sources[0],
            &wrong_tree,
            &cancel,
        )?;
        assert!(
            check_history(
                &dir,
                &base,
                &[sources[0].clone(), sources[2].clone()],
                &wrong,
                &cancel
            )
            .is_err()
        );
        git(&dir, &["checkout", "--detach", &base])?;
        let reused = std::cell::Cell::new(false);
        let stage = |text: &str| {
            reused.set(text.contains("已复用"));
            Ok(())
        };
        let cached = ordered(
            Integration {
                st: &st,
                worktree: None,
                stage: &stage,
            },
            &dir,
            &tasks,
            &cancel,
            |_| Ok(()),
            None,
        )?;
        assert_eq!(cached, outcome);
        assert!(!cached.resolved());
        if git(&dir, &["var", "GIT_ATTR_GLOBAL"]).is_ok()
            && git(&dir, &["var", "GIT_ATTR_SYSTEM"]).is_ok()
        {
            assert!(reused.get());
        }
        Ok(())
    }

    #[test]
    fn resume_verifies_the_prefix_and_continues_after_consecutive_conflicts() -> Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("repo");
        let sources = inputs(&dir)?;
        git(&dir, &["checkout", "--detach", &sources[1]])?;
        let second = commit(&dir, &[(SHARED, "second\n")])?;
        let tail = commit(&dir, &[("after", "tail")])?;
        let base = &sources[0];
        git(&dir, &["checkout", "--detach", base])?;
        let inputs = [tail];
        let cancel = Cancellation::default();
        let mut st = State::open(&tmp.path().join("state"))?;
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, inv, _| {
            let text = match count.fetch_add(1, Ordering::SeqCst) {
                0 => "first resolved\n",
                1 => bail!("second failed"),
                2 => "both resolved\n",
                _ => panic!("repeated resolution"),
            };
            fs::write(inv.dir.join(SHARED), text)?;
            Ok(String::new())
        }));
        let resolver = Resolver {
            st: &st,
            worker: &AgentConfig {
                provider: "antigravity".into(),
                ..Default::default()
            },
            contracts: &[],
            candidate: None,
            stage: &|_| Ok(()),
            event: &|_| {},
        };
        assert!(ordered(integration(&st), &dir, &inputs, &cancel, |_| Ok(()), None).is_err());
        assert_eq!(paused_conflict(&dir, base, &inputs, &cancel)?, vec![SHARED]);
        assert_eq!(git(&dir, &["rev-parse", "CHERRY_PICK_HEAD"])?, sources[1]);
        let err = resolver
            .resolve(&dir, base, &inputs[0], &[SHARED.to_owned()], &cancel)
            .unwrap_err();
        assert!(err.to_string().contains("second failed"), "{err:#}");
        assert_eq!(git(&dir, &["rev-parse", "CHERRY_PICK_HEAD"])?, second);
        let first = git(&dir, &["rev-parse", "HEAD"])?;
        assert_eq!(
            git(&dir, &["show", &format!("HEAD:{SHARED}")])?,
            "first resolved"
        );
        assert!(resume(&dir, base, &sources[2..], &resolver, &cancel).is_err());
        assert_eq!(git(&dir, &["rev-parse", "HEAD"])?, first);
        let outcome = resume(&dir, base, &inputs, &resolver, &cancel)?;
        assert!(outcome.resolved());
        assert_eq!(outcome.resolved_paths, vec![SHARED.to_owned()]);
        assert_eq!(
            git(&dir, &["show", &format!("HEAD:{SHARED}")])?,
            "both resolved"
        );
        assert_eq!(git(&dir, &["show", "HEAD:after"])?, "tail");
        assert_eq!(linear_history(&dir, base, &outcome.head, &cancel)?.len(), 3);
        assert_eq!(check_resolution(&dir, base, &inputs[0], &cancel)?, outcome);
        assert_eq!(resume(&dir, base, &inputs, &resolver, &cancel)?, outcome);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        Ok(())
    }

    #[test]
    fn task_contract_and_contracts_include_active_board_posts_without_handoff() -> Result<()> {
        use super::super::TaskWorkspace;

        let spec = TaskSpec {
            key: "direct-task".into(),
            title: "直改任务".into(),
            delivery: "在主工作区修改".into(),
            depends_on: vec!["audit".into()],
            paths: vec!["src/lib.rs".into()],
            reuse_paths: vec![],
            reuse_attempt: None,
            fork_from: None,
            skills: vec![],
            workspace: TaskWorkspace::Direct,
        };
        assert_eq!(
            task_contract(&spec),
            json!({
                "key": "direct-task",
                "title": "直改任务",
                "delivery": "在主工作区修改",
                "dependsOn": ["audit"],
                "paths": ["src/lib.rs"],
                "workspace": "direct"
            })
        );

        let tmp = tempfile::tempdir()?;
        let st = State::open(&tmp.path().join("state"))?;
        let limits = board::BoardCircuitLimits::default();
        let (contract_v2_id, decision_id, audit_handoff_id, other_handoff_id) =
            st.write_silent(|db| {
                db.execute("INSERT INTO projects VALUES('root')", [])?;
                db.execute(
                    "INSERT INTO sessions(id,root,goal,branch,base) VALUES('s','root','','main','base')",
                    [],
                )?;
                db.execute(
                    "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,enabled) VALUES
                     ('t-legacy','s','legacy',?1,0,1),
                     ('t-direct','s','direct-task',?2,1,1),
                     ('t-audit','s','audit',?3,2,1),
                     ('t-other','s','other',?4,3,1),
                     ('t-disabled','s','old-audit',?5,4,0)",
                    params![
                        json!({
                            "key": "legacy",
                            "title": "旧任务",
                            "delivery": "无 workspace 字段",
                            "dependsOn": [],
                            "paths": []
                        })
                        .to_string(),
                        serde_json::to_string(&spec)?,
                        json!({
                            "key": "audit",
                            "title": "调研",
                            "delivery": "调研结论",
                            "dependsOn": [],
                            "paths": [],
                            "workspace": "readonly"
                        })
                        .to_string(),
                        json!({
                            "key": "other",
                            "title": "无关并行任务",
                            "delivery": "无关",
                            "dependsOn": [],
                            "paths": [],
                            "workspace": "worktree"
                        })
                        .to_string(),
                        json!({
                            "key": "old-audit",
                            "title": "已禁用任务",
                            "delivery": "已替换",
                            "dependsOn": [],
                            "paths": [],
                            "workspace": "readonly"
                        })
                        .to_string(),
                    ],
                )?;

                let c1 = board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Coordinator,
                        author_task_id: None,
                        author_key: String::new(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Contract,
                        body: "旧契约 v1".into(),
                        mentions: vec![],
                        reply_to: None,
                        supersedes: None,
                        pinned: true,
                    },
                    &limits,
                )?;
                let c2 = board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Coordinator,
                        author_task_id: None,
                        author_key: String::new(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Contract,
                        body: "有效契约 v2".into(),
                        mentions: vec!["direct-task".into()],
                        reply_to: None,
                        supersedes: Some(c1.id),
                        pinned: true,
                    },
                    &limits,
                )?;
                let dec = board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Coordinator,
                        author_task_id: None,
                        author_key: String::new(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Decision,
                        body: "保留两方新增字段".into(),
                        mentions: vec![],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &limits,
                )?;
                let h_audit = board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Worker,
                        author_task_id: Some("t-audit".into()),
                        author_key: "audit".into(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Handoff,
                        body: "audit 交接说明".into(),
                        mentions: vec!["direct-task".into()],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &limits,
                )?;
                let h_other = board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Worker,
                        author_task_id: Some("t-other".into()),
                        author_key: "other".into(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Handoff,
                        body: "other 交接说明".into(),
                        mentions: vec![],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &limits,
                )?;
                let _h_disabled = board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Worker,
                        author_task_id: Some("t-disabled".into()),
                        author_key: "old-audit".into(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Handoff,
                        body: "已禁用任务的过期交接".into(),
                        mentions: vec![],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &limits,
                )?;
                let _noise = board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Worker,
                        author_task_id: Some("t-audit".into()),
                        author_key: "audit".into(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Status,
                        body: "普通进度帖不应进入合并契约".into(),
                        mentions: vec![],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &limits,
                )?;
                Ok((c2.id, dec.id, h_audit.id, h_other.id))
            })?;

        let all = contracts(&st, "s", &[], None)?;
        assert_eq!(all[0]["key"], "legacy");
        assert_eq!(all[0]["workspace"], "worktree");
        assert!(all[0].get("handoff").is_none());
        assert_eq!(all[1], task_contract(&spec));
        let all_board_ids: Vec<i64> = all
            .iter()
            .filter_map(|v| v["boardPostId"].as_i64())
            .collect();
        assert_eq!(
            all_board_ids,
            vec![contract_v2_id, decision_id, audit_handoff_id, other_handoff_id]
        );

        // Passing Some(&spec) includes session contract/decision + dependent audit handoff, excludes unrelated other handoff.
        let scoped = contracts(&st, "s", &["sha-audit".into()], Some(&spec))?;
        assert_eq!(scoped[0], task_contract(&spec));
        let scoped_board_ids: Vec<i64> = scoped
            .iter()
            .filter_map(|v| v["boardPostId"].as_i64())
            .collect();
        assert_eq!(
            scoped_board_ids,
            vec![contract_v2_id, decision_id, audit_handoff_id]
        );
        Ok(())
    }

    #[test]
    fn inputs_head_finds_upstream_boundary_and_falls_back_to_base_on_mismatch() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        project::git(&repo, &["init", "-b", "main"])?;
        let base = commit(&repo, &[("base.txt", "base\n")])?;

        // Two independent upstream commits on base.
        project::git(&repo, &["checkout", "--detach", &base])?;
        let up_a = commit(&repo, &[("up_a.txt", "a\n")])?;
        project::git(&repo, &["checkout", "--detach", &base])?;
        let up_b = commit(&repo, &[("up_b.txt", "b\n")])?;

        // Replay both inputs linearly onto a fresh worktree and add a task commit on top.
        let wt = tmp.path().join("wt");
        project::git(&repo, &["worktree", "add", "--detach", wt.to_str().unwrap(), &base])?;
        let st = State::open(&tmp.path().join("db"))?;
        let cancel = Cancellation::default();
        let stage = |_: &str| Ok(());
        let outcome = ordered(
            Integration {
                st: &st,
                worktree: None,
                stage: &stage,
            },
            &wt,
            &[up_a.clone(), up_b.clone()],
            &cancel,
            |_| Ok(()),
            None,
        )?;
        let task_head = commit(&wt, &[("task.txt", "task\n")])?;

        // Empty inputs or base == head return base.
        assert_eq!(inputs_head(&wt, &base, &[], &task_head, &cancel)?, base);
        assert_eq!(
            inputs_head(&wt, &base, &[up_a.clone()], &base, &cancel)?,
            base
        );

        // Matching upstream prefix returns the exact boundary right before task commits.
        assert_eq!(
            inputs_head(&wt, &base, &[up_a.clone(), up_b.clone()], &task_head, &cancel)?,
            outcome.head
        );

        // Prefix mismatch (wrong input order or unrelated commit) falls back safely to base.
        assert_eq!(
            inputs_head(&wt, &base, &[up_b.clone(), up_a.clone()], &task_head, &cancel)?,
            base
        );
        project::git(&repo, &["checkout", "--detach", &base])?;
        let unrelated = commit(&repo, &[("other.txt", "x\n")])?;
        assert_eq!(
            inputs_head(&repo, &base, &[up_a, up_b], &unrelated, &cancel)?,
            base
        );
        Ok(())
    }
}
