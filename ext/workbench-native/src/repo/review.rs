use super::*;

pub(super) fn require_ready_candidate(r: &Value, review: &Value, request: &Value) -> Result<()> {
    ensure!(
        !matches!(
            r["state"].as_str(),
            Some("merged" | "applied" | "handing_off" | "handed_off")
        ),
        "候选已交付，无法提交审查问题"
    );
    ensure!(
        r["state"] == "artifact_ready"
            && r["analyzing"] == 0
            && r["plan"].is_null()
            && review["submission"]["status"] != "pending",
        "当前候选尚不可提交审查发现"
    );
    let rev = request.get("expectedRev").unwrap_or(&request["rev"]);
    ensure!(
        rev.as_i64().is_some()
            && rev == &r["rev"]
            && field(request, "candidate")? == field(r, "candidate")?
            && field(request, "candidateVersion")? == field(review, "version")?
            && review["status"] == "succeeded"
            && review["findings"]
                .as_array()
                .is_some_and(|items| !items.is_empty()),
        REVIEW_REPLACED
    );
    Ok(())
}

pub(super) struct AdvisoryRun {
    pub(super) version: String,
    pub(super) dir: Option<PathBuf>,
    pub(super) base: String,
    pub(super) sha: String,
}

impl AdvisoryRun {
    pub(super) fn spawn(self, st: &Arc<State>, root: &str, session: &str) {
        spawn_advisory(st, root, session, self.version, self.dir, self.base, self.sha);
    }
}

fn session_advisory_target(r: &Value) -> Result<(Option<PathBuf>, String, String)> {
    let base = field(r, "base")?.to_owned();
    let sha = r["candidate"]
        .as_str()
        .filter(|sha| !sha.trim().is_empty())
        .context("当前候选不可审查")?
        .to_owned();
    let dir = r["dir"].as_str().map(PathBuf::from);
    Ok((dir, base, sha))
}

pub(super) fn claim(db: &Connection, session: &str, attempt: &str) -> Result<Option<String>> {
    let version = id();
    let inserted = db.execute(
        "INSERT INTO candidate_reviews(version,requirement,rev,base,candidate,status,step,started_at)
         SELECT ?,id,rev,base,candidate,'running','正在启动审查员',? FROM sessions
         WHERE id=? AND reviewer_enabled=1 AND candidate IS NOT NULL AND candidate<>''
         AND NOT EXISTS(SELECT 1 FROM candidate_reviews WHERE requirement=sessions.id AND rev=sessions.rev AND base=sessions.base AND candidate=sessions.candidate)
         ON CONFLICT(requirement,rev,base,candidate) DO NOTHING",
        params![version, now(), session],
    )?;
    if inserted == 0 {
        return Ok(None);
    }
    log(
        db,
        session,
        None,
        Some(attempt),
        &json!({
            "kind":"stage","phase":"candidate_ready","text":"全部任务已合成总候选","version":version
        }),
    )?;
    Ok(Some(version))
}

pub(super) fn claim_auto(db: &Connection, session: &str) -> Result<Option<AdvisoryRun>> {
    let version = id();
    let inserted = db.execute(
        "INSERT INTO candidate_reviews(version,requirement,rev,base,candidate,status,step,started_at)
         SELECT ?,id,rev,base,candidate,'running','正在启动审查员',? FROM sessions
         WHERE id=? AND reviewer_enabled=1 AND read_only=0 AND state='artifact_ready'
           AND candidate IS NOT NULL AND trim(candidate)<>''
           AND NOT EXISTS(
               SELECT 1 FROM candidate_reviews
               WHERE requirement=sessions.id AND rev=sessions.rev
                 AND base=sessions.base AND candidate=sessions.candidate
           )
         ON CONFLICT(requirement,rev,base,candidate) DO NOTHING",
        params![version, now(), session],
    )?;
    if inserted == 0 {
        return Ok(None);
    }
    let r = super::session(db, session)?;
    let (dir, base, sha) = session_advisory_target(&r)?;
    Ok(Some(AdvisoryRun {
        version,
        dir,
        base,
        sha,
    }))
}

pub(super) fn claim_manual(db: &Connection, r: &Value) -> Result<AdvisoryRun> {
    ensure!(!session_read_only(r), "原生对话会话不支持候选审查");
    ensure!(
        !matches!(
            r["state"].as_str(),
            Some("merged" | "applied" | "handing_off" | "handed_off")
        ),
        "候选已交付，无法审查"
    );
    ensure!(
        r["state"] == "artifact_ready"
            && r["plan"].is_null()
            && r["analyzing"] == 0
            && r["candidate"]
                .as_str()
                .is_some_and(|sha| !sha.trim().is_empty()),
        "当前候选不可审查"
    );
    let existing = current(db, r)?;
    ensure!(
        existing["submission"]["status"] != "pending",
        "请等待协调员处理当前候选的审查问题"
    );
    ensure!(existing["status"] != "running", "当前候选正在审查中");
    let session_id = field(r, "id")?;
    let rev = r["rev"].as_i64().context("缺少会话版本")?;
    let (dir, base, sha) = session_advisory_target(r)?;
    if !existing.is_null() {
        db.execute(
            "DELETE FROM candidate_reviews WHERE requirement=? AND rev=? AND base=? AND candidate=?",
            params![session_id, rev, base, sha],
        )?;
    }
    let version = id();
    db.execute(
        "INSERT INTO candidate_reviews(version,requirement,rev,base,candidate,status,step,started_at)
         VALUES(?,?,?,?,?,'running','正在启动审查员',?)",
        params![version, session_id, rev, base, sha, now()],
    )?;
    Ok(AdvisoryRun {
        version,
        dir,
        base,
        sha,
    })
}

pub(super) fn stop_running(
    db: &Connection,
    r: &Value,
    expected_version: Option<&str>,
) -> Result<()> {
    ensure!(!session_read_only(r), "原生对话会话不支持候选审查");
    let current_review = current(db, r)?;
    ensure!(
        current_review["status"] == "running",
        "当前没有进行中的候选审查"
    );
    let version = field(&current_review, "version")?;
    if let Some(expected) = expected_version {
        ensure!(expected == version, "候选审查已更新");
    }
    let updated = db.execute(
        "UPDATE candidate_reviews SET status='failed',error='候选审查已停止',finished_at=?
         WHERE version=? AND status='running'",
        params![now(), version],
    )?;
    ensure!(updated == 1, "当前没有进行中的候选审查");
    Ok(())
}

pub(super) fn current(db: &Connection, r: &Value) -> Result<Value> {
    if r["candidate"].is_null() {
        return Ok(Value::Null);
    }
    Ok(db
        .prepare_cached(
            "SELECT json_object('version',version,'rev',rev,'base',base,'candidate',candidate,
            'status',status,'error',error,'summary',summary,'findings',json(findings),
            'step',step,'startedAt',started_at,'finishedAt',finished_at,'submission',json(submission))
         FROM candidate_reviews WHERE requirement=? AND rev=? AND base=? AND candidate=?",
        )?
        .query_row(
            params![
                field(r, "id")?,
                r["rev"].as_i64(),
                field(r, "base")?,
                field(r, "candidate")?
            ],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(Value::Null))
}

pub(super) fn allows_delivery(_state: &Value, review: &Value) -> bool {
    review["submission"]["status"] != "pending"
}

pub(super) fn require_finished(db: &Connection, r: &Value) -> Result<()> {
    ensure!(
        allows_delivery(&r["state"], &current(db, r)?),
        "请等待协调员处理当前候选的审查问题后再交付"
    );
    Ok(())
}

pub(super) fn require_processed(db: &Connection, r: &Value) -> Result<()> {
    ensure!(
        current(db, r)?["submission"]["status"] != "pending",
        "请等待协调员处理当前候选的审查问题"
    );
    Ok(())
}

pub(crate) fn handle_route(
    st: &Arc<State>,
    route: &str,
    b: &Value,
    device: Option<&str>,
) -> Result<Value> {
    match route {
        "/review/submit" => {
            ensure!(b.is_object(), "请求格式无效");
            let mut req = b.clone();
            if let Some(obj) = req.as_object_mut() {
                obj.insert("action".to_owned(), json!("submit-findings"));
            }
            super::routes::request_for(st, "/coordinator", &req, device)
        }
        _ => bail!("未知审查操作 {route}"),
    }
}

pub(super) fn format_finding(finding: &Value) -> Result<String> {
    Ok(format!(
        "{}\n`{}:{}-{}`\n{}",
        field(finding, "title")?,
        field(finding, "path")?,
        finding["startLine"],
        finding["endLine"],
        field(finding, "body")?
    ))
}

/// 审查问题的严重程度优先级：P0 阻塞构建、发布或核心流程；P1 合并前应立即修复的缺陷或回归；P2 常规缺陷或边界失效；P3 低优先级但具体的正确性、可维护性或规则问题。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
enum Priority {
    P0,
    P1,
    P2,
    P3,
}

impl Priority {
    const fn tag(self) -> &'static str {
        match self {
            Self::P0 => "[P0]",
            Self::P1 => "[P1]",
            Self::P2 => "[P2]",
            Self::P3 => "[P3]",
        }
    }
}

/// 候选改动的整体正确性结论：correct 表示不会破坏现有代码与测试且无阻塞缺陷（可含非阻塞的 P3 建议），incorrect 表示存在需修复的缺陷。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Correct,
    Incorrect,
}

/// 单条符合判定标准的候选审查问题。
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReviewFinding {
    /// 问题严重程度优先级（P0 最高，P3 最低）。
    priority: Priority,
    /// 简明祈使句中文标题（不含优先级前缀），保留必要的代码标识符，不超过 80 字符。
    title: String,
    /// 单段简体中文纯文本说明，包含触发条件、影响及适用的仓库规则文件与行号，不得包含 Markdown 链接或代码块围栏。
    body: String,
    /// 相对仓库根目录的 Unix 风格文件路径。
    path: String,
    /// 问题起始行号（从 1 开始，紧贴本次候选改动行）。
    start_line: u32,
    /// 问题结束行号（不小于 startLine，紧贴本次候选改动行）。
    end_line: u32,
}

/// 候选代码审查的结构化结果报告。
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReviewReport {
    /// 整体正确性结论；无阻塞缺陷时填 correct，否则填 incorrect。
    verdict: Verdict,
    /// 用 1-3 句简体中文说明得出整体正确性结论的理由。
    justification: String,
    /// 按 P0 到 P3 排序的审查问题列表；无符合标准的问题时填空数组。
    findings: Vec<ReviewFinding>,
}

fn strip_priority_prefix(title: &str) -> &str {
    for prefix in ["[P0]", "[P1]", "[P2]", "[P3]"] {
        if let Some(rest) = title.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    title
}

fn findings(text: &str, version: &str, dir: &Path) -> Result<(String, Vec<Value>)> {
    let text = text.trim();
    ensure!(!text.is_empty(), "审查员未返回审查结果");
    let mut report: ReviewReport =
        serde_json::from_str(text).context("无法解析结构化候选审查结果")?;
    report.findings.sort_by_key(|f| f.priority);
    let mut items = Vec::with_capacity(report.findings.len());
    for finding in report.findings {
        let clean_title = strip_priority_prefix(finding.title.trim());
        ensure!(!clean_title.is_empty(), "审查意见缺少标题");
        let title = format!("{} {clean_title}", finding.priority.tag());
        let path = Path::new(finding.path.trim());
        let path = path
            .strip_prefix(dir)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let path = path.trim_start_matches("./").trim().to_owned();
        ensure!(!path.is_empty(), "审查意见缺少文件路径");
        ensure!(
            finding.start_line >= 1 && finding.end_line >= finding.start_line,
            "审查意见行号范围无效"
        );
        let body = finding.body.trim().to_owned();
        ensure!(!body.is_empty(), "审查意见缺少说明正文");
        items.push(json!({
            "id": format!("{version}:{}", items.len() + 1),
            "title": title,
            "body": body,
            "path": path,
            "startLine": finding.start_line,
            "endLine": finding.end_line,
        }));
    }
    let verdict = match report.verdict {
        Verdict::Correct => "整体结论: 正确",
        Verdict::Incorrect => "整体结论: 存在缺陷",
    };
    let justification = report.justification.trim();
    let summary = if justification.is_empty() {
        verdict.to_owned()
    } else {
        format!("{verdict} - {justification}")
    };
    Ok((summary, items))
}

pub(crate) fn build_prompt_and_schema(roots: &[&Path], base: &str) -> Result<(String, String)> {
    let skill = crate::skills::resolve_body(roots, "review")?.context("缺少内置 review 技能")?;
    let schema = super::schema::<ReviewReport>()?;
    let prompt = crate::prompts::candidate_review_prompt(&crate::prompts::CandidateReviewPrompt {
        base,
        skill_body: &skill,
    });
    Ok((prompt, schema))
}

struct CompletedReview {
    version: String,
    result: Result<(String, Vec<Value>)>,
}

impl CompletedReview {
    fn save(self, db: &Connection) -> Result<bool> {
        let (status, summary, items, error) = match self.result {
            Ok((summary, items)) => ("succeeded", Some(summary), items, None),
            Err(e) => ("failed", None, Vec::new(), Some(format!("{e:#}"))),
        };
        let updated = db.execute(
            "UPDATE candidate_reviews SET status=?,summary=?,findings=?,error=?,finished_at=? WHERE version=? AND status='running'",
            params![status, summary, json!(items), error, now(), self.version],
        )?;
        Ok(updated > 0)
    }
}

fn ensure_review_worktree(
    st: &State,
    root: &str,
    session_id: &str,
    version: &str,
    dir: Option<PathBuf>,
    base: &str,
    sha: &str,
    cancel: &Cancellation,
) -> Result<PathBuf> {
    let missing = dir.as_deref().is_none_or(|p| {
        p.to_str().is_some_and(|s| s.trim().is_empty()) || !p.is_dir()
    });
    if !missing {
        return Ok(dir.expect("checked present dir"));
    }
    ensure!(!cancel.is_cancelled(), "候选审查已取消");
    ensure!(
        !sha.trim().is_empty()
            && !sha.starts_with('-')
            && project::git_cancellable(
                Path::new(root),
                &[
                    "--no-replace-objects",
                    "cat-file",
                    "-e",
                    &format!("{sha}^{{commit}}"),
                ],
                cancel,
            )
            .is_ok(),
        "候选提交不存在，无法恢复工作区"
    );
    let restored = worktree_dir(st, Path::new(root), "review", "review", version);
    let restored_str = restored.to_str().context("候选工作区路径无效")?;
    fs::create_dir_all(restored.parent().context("缺少工作区父目录")?)?;
    project::git_cancellable(
        Path::new(root),
        &["worktree", "add", "--detach", restored_str, sha],
        cancel,
    )?;
    let old_dir = dir.as_ref().and_then(|p| p.to_str());
    let registered = st.write(root, |db| {
        let still_running = db
            .prepare("SELECT 1 FROM candidate_reviews WHERE version=? AND status='running'")?
            .exists([version])?;
        if cancel.is_cancelled() || !still_running {
            return Ok(false);
        }
        db.execute(
            "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES(?,?,?,?,?)",
            params![version, session_id, restored_str, base, sha],
        )?;
        db.execute(
            "UPDATE sessions SET dir=?1
             WHERE id=?2
               AND state='artifact_ready'
               AND rev=(SELECT rev FROM candidate_reviews WHERE version=?3 AND status='running')
               AND base=?4
               AND candidate=?5
               AND (dir IS ?6 OR (?6 IS NULL AND trim(coalesce(dir,''))=''))",
            params![restored_str, session_id, version, base, sha, old_dir],
        )?;
        Ok(true)
    });
    match registered {
        Ok(true) => Ok(restored),
        Ok(false) => {
            let _ = remove_worktree_dir(st, Path::new(root), &restored);
            bail!("候选审查已取消")
        }
        Err(err) => {
            let _ = remove_worktree_dir(st, Path::new(root), &restored);
            Err(err)
        }
    }
}

pub(super) fn spawn_advisory(
    st: &Arc<State>,
    root: &str,
    session: &str,
    version: String,
    dir: impl Into<Option<PathBuf>>,
    base: String,
    sha: String,
) {
    let dir = dir.into();
    let root = root.to_owned();
    let session_id = session.to_owned();
    st.launch(session, "candidate-review", move |st, cancel| {
        let result = (|| {
            let dir = ensure_review_worktree(
                &st,
                &root,
                &session_id,
                &version,
                dir,
                &base,
                &sha,
                &cancel,
            )?;
            project::check_candidate(&dir, &sha, &cancel)?;
            let reviewer =
                st.read(|db| crate::SessionRef::Repository(&session_id).effective_reviewer(db))?;
            let (prompt, schema) = build_prompt_and_schema(&[&dir, Path::new(&root)], &base)?;
            let text = st
                .agent
                .review(reviewer, &dir, &base, &prompt, &schema, &cancel, |step| {
                    st.write(&root, |db| {
                        db.execute(
                            "UPDATE candidate_reviews SET step=? WHERE version=? AND status='running'",
                            params![step, version],
                        )?;
                        Ok(())
                    })
                })?;
            project::check_candidate(&dir, &sha, &cancel)?;
            findings(&text, &version, &dir)
        })();
        if cancel.is_cancelled() {
            let _ = st.write(&root, |db| {
                db.execute(
                    "UPDATE candidate_reviews SET status='failed',error=coalesce(error,'候选审查已取消'),finished_at=?
                     WHERE version=? AND status='running'",
                    params![now(), version],
                )?;
                Ok(())
            });
            return;
        }
        let completed = CompletedReview { version, result };
        if st.write(&root, |db| completed.save(db)).unwrap_or(false) {
            st.notify("attention");
        }
    });
}
