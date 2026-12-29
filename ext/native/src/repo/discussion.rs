use super::*;

pub(super) fn confirm_discussion(
    db: &Connection,
    s: &str,
    request: &Value,
    start: bool,
) -> Result<()> {
    let expected = request["discussionMessage"]
        .as_i64()
        .context("请重新查看当前摘要")?;
    let mut round: Value = db.query_row(
        "SELECT discussion FROM messages WHERE requirement=? AND id=? AND id=(SELECT max(id) FROM messages WHERE requirement=?) AND discussion IS NOT NULL",
        params![s, expected, s], |row| row.get(0),
    ).optional()?.context("讨论已更新，请重新查看摘要")?;
    if start && round["status"] == "confirmed" {
        db.execute(
            "UPDATE messages SET discussion=json_set(discussion,'$.started',json('true')),delivery_seq=(SELECT n+1 FROM sequence) WHERE id=?",
            [expected],
        )?;
        record_confirmed_discussion_value(db, s, expected, &round);
        return Ok(());
    }
    ensure!(
        round["status"] == "awaitingConfirmation",
        "当前没有待确认的摘要"
    );
    round["status"] = json!("confirmed");
    if start {
        round["started"] = json!(true);
    }
    let text = if start {
        "确认摘要并按计划开始开发"
    } else {
        "确认讨论摘要"
    };
    let (author_device, author_name) = resolve_author(db, request, None)?;
    db.execute(
        "INSERT INTO messages(requirement,role,content,discussion,author_device,author_name,created_at) VALUES(?,'user',?,?,?,?,?)",
        params![s, text, round, author_device, author_name, now()],
    )?;
    let msg_id = db.last_insert_rowid();
    record_confirmed_discussion_value(db, s, msg_id, &round);
    Ok(())
}

pub(super) fn prepare_plan_from_discussion(
    db: &Connection,
    r: &Value,
    request: &Value,
    device: Option<&str>,
) -> Result<i64> {
    let s = field(r, "id")?;
    ensure!(
        r["analyzing"] == 0 && r["plan"].is_null(),
        "请查看最新讨论或确认当前计划"
    );
    ensure!(
        !db.prepare("SELECT 1 FROM messages WHERE requirement=? AND analysis_state IS NOT NULL")?
            .exists([s])?,
        "当前还有排队中的协调员分析，请等待完成"
    );
    ensure!(
        !matches!(
            r["state"].as_str(),
            Some(
                "running"
                    | "building"
                    | "delivering"
                    | "delivery_interrupted"
                    | "integration_conflict"
                    | "deleting"
                    | "handing_off"
                    | "handed_off"
            )
        ),
        "当前会话处于活跃或阻塞状态，暂不能生成执行计划"
    );
    let expected = request["discussionMessage"]
        .as_i64()
        .context("请重新查看当前摘要")?;
    let row: Option<(String, String, Value)> = db
        .query_row(
            "SELECT role,content,discussion FROM messages
             WHERE requirement=? AND id=? AND target_task_id IS NULL
               AND id=(SELECT max(id) FROM messages WHERE requirement=?)
               AND discussion IS NOT NULL",
            params![s, expected, s],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (role, content, mut round) = row.context("讨论已更新，请重新查看摘要")?;
    ensure!(
        round["started"] != true && !(role == "user" && content == "确认摘要并按计划开始开发"),
        "该讨论方案已开始执行"
    );
    let (text, discussion) = match round["status"].as_str() {
        Some("awaitingConfirmation") => {
            ensure!(
                round["summary"]
                    .as_str()
                    .is_some_and(|summary| !summary.trim().is_empty()),
                "讨论摘要不能为空"
            );
            round["status"] = json!("confirmed");
            ("确认讨论摘要并生成执行计划", Some(round))
        }
        Some("confirmed") => {
            ensure!(
                round["summary"]
                    .as_str()
                    .is_some_and(|summary| !summary.trim().is_empty()),
                "讨论摘要不能为空"
            );
            ("根据已确认的讨论摘要生成执行计划", None)
        }
        _ => bail!("当前讨论尚未收敛到可生成计划的摘要"),
    };
    let (author_device, author_name) = resolve_author(db, request, device)?;
    db.execute(
        "INSERT INTO messages(requirement,role,content,discussion,author_device,author_name,created_at) VALUES(?,'user',?,?,?,?,?)",
        params![s, text, discussion, author_device, author_name, now()],
    )?;
    let msg_id = db.last_insert_rowid();
    if let Some(confirmed) = discussion.as_ref() {
        record_confirmed_discussion_value(db, s, msg_id, confirmed);
    }
    Ok(msg_id)
}

fn format_confirmed_discussion_observation(
    summary: &str,
    confirmed_items: &[String],
) -> Option<String> {
    let items: Vec<&str> = confirmed_items
        .iter()
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
        .collect();
    let summary = summary.trim();
    if items.is_empty() && summary.is_empty() {
        return None;
    }
    if !items.is_empty() && !summary.is_empty() {
        let excerpt = crate::prompts::truncate_chars_counted(summary, 280).0;
        Some(format!("已确认讨论共识：{} | 摘要：{}", items.join("；"), excerpt))
    } else if !items.is_empty() {
        Some(format!("已确认讨论共识：{}", items.join("；")))
    } else {
        Some(format!("已确认讨论摘要：{summary}"))
    }
}

fn record_confirmed_discussion_value(db: &Connection, s: &str, message_id: i64, round: &Value) {
    let summary = round["summary"].as_str().unwrap_or("");
    let confirmed_items: Vec<String> = round["confirmedItems"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    record_confirmed_discussion_observation(db, s, message_id, summary, &confirmed_items);
}

pub(super) fn record_confirmed_discussion_observation(
    db: &Connection,
    s: &str,
    message_id: i64,
    summary: &str,
    confirmed_items: &[String],
) {
    let Some(content) = format_confirmed_discussion_observation(summary, confirmed_items) else {
        return;
    };
    let input = capsule::RecordObservationInput {
        kind: capsule::ObservationKind::Decision,
        priority: capsule::ObservationPriority::High,
        source_type: capsule::ObservationSourceType::Message,
        source_ref: Some(format!("msg:{message_id}:discussion")),
        content,
    };
    if let Err(err) = capsule::record_observation(db, s, &input) {
        log::warn!("记录讨论确认观察条目失败: {err}");
    }
}

pub(super) fn record_plan_observation(db: &Connection, s: &str, source: i64, decision: &Decision) {
    let title = decision.title.trim();
    let tasks_desc: Vec<String> = decision
        .tasks
        .iter()
        .take(8)
        .map(|task| {
            let ws = match task.workspace {
                TaskWorkspace::Readonly => "readonly",
                TaskWorkspace::Direct => "direct",
                TaskWorkspace::Worktree => "worktree",
            };
            let task_title = task.title.trim();
            if task_title.is_empty() || task_title == task.key {
                format!("{}[{ws}]", task.key)
            } else {
                format!("{}({task_title})[{ws}]", task.key)
            }
        })
        .collect();
    let content = if !tasks_desc.is_empty() {
        let extra = if decision.tasks.len() > tasks_desc.len() {
            format!(" 等 {} 项", decision.tasks.len())
        } else {
            String::new()
        };
        if title.is_empty() {
            format!("提交待确认计划：{}{extra}", tasks_desc.join("、"))
        } else {
            format!("提交待确认计划「{title}」：{}{extra}", tasks_desc.join("、"))
        }
    } else {
        let msg = decision.message.trim();
        if title.is_empty() && msg.is_empty() {
            return;
        }
        if title.is_empty() {
            format!("提交待确认计划：{msg}")
        } else if msg.is_empty() {
            format!("提交待确认计划「{title}」")
        } else {
            format!("提交待确认计划「{title}」：{msg}")
        }
    };
    let input = capsule::RecordObservationInput {
        kind: capsule::ObservationKind::Decision,
        priority: capsule::ObservationPriority::Normal,
        source_type: capsule::ObservationSourceType::Message,
        source_ref: Some(format!("msg:{source}:plan")),
        content,
    };
    if let Err(err) = capsule::record_observation(db, s, &input) {
        log::warn!("记录计划观察条目失败: {err}");
    }
}

pub(super) fn compact_session_capsule(record: &capsule::SessionCapsuleRecord) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("version".into(), json!(record.version));
    map.insert("source".into(), json!(record.source));
    map.insert("watermarks".into(), json!(record.watermarks));
    map.insert("goal".into(), json!(record.capsule.goal));
    if !record.capsule.decisions.is_empty() {
        map.insert("decisions".into(), json!(record.capsule.decisions));
    }
    if !record.capsule.constraints.is_empty() {
        map.insert("constraints".into(), json!(record.capsule.constraints));
    }
    if !record.capsule.verified_facts.is_empty() {
        map.insert(
            "verifiedFacts".into(),
            json!(record.capsule.verified_facts),
        );
    }
    if !record.capsule.acceptance_criteria.is_empty() {
        map.insert(
            "acceptanceCriteria".into(),
            json!(record.capsule.acceptance_criteria),
        );
    }
    if !record.capsule.progress.is_empty() {
        map.insert("progress".into(), json!(record.capsule.progress));
    }
    if !record.capsule.pitfalls.is_empty() {
        map.insert("pitfalls".into(), json!(record.capsule.pitfalls));
    }
    if !record.capsule.open_items.is_empty() {
        map.insert("openItems".into(), json!(record.capsule.open_items));
    }
    map.insert("updatedAt".into(), json!(record.updated_at));
    Value::Object(map)
}

pub(super) fn compact_observation(obs: &capsule::SessionObservation) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".into(), json!(obs.id));
    map.insert("kind".into(), json!(obs.kind));
    if obs.priority != capsule::ObservationPriority::Normal {
        map.insert("priority".into(), json!(obs.priority));
    }
    map.insert("sourceType".into(), json!(obs.source_type));
    if let Some(source_ref) = &obs.source_ref {
        map.insert("sourceRef".into(), json!(source_ref));
    }
    map.insert("content".into(), json!(obs.content));
    Value::Object(map)
}

/// 派工依赖冲突时，协调员返回的下游任务替换方案。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewRepair {
    /// 需要随前置任务一并替换的下游任务定义列表。
    downstream: Vec<TaskSpec>,
    /// 向用户说明修正后的计划或派发结果的中文消息。
    message: String,
}

impl ReviewRepair {
    pub(super) fn apply(self, d: &mut Decision, dependencies: &[Value]) -> Result<()> {
        for task in self.downstream {
            let old = dependencies
                .iter()
                .find(|t| t["plan_key"] == task.key && t["downstream"] == 1)
                .with_context(|| format!("返修计划包含无关任务 {}", task.key))?;
            d.cancel_tasks.push(field(old, "id")?.to_owned());
            if let Some(original) = d.tasks.iter_mut().find(|t| t.key == task.key) {
                *original = task;
            } else {
                d.tasks.push(task);
            }
        }
        d.message = self.message;
        Ok(())
    }
}

pub(super) fn repair_dependencies(
    db: &Connection,
    s: &str,
    roots: &[String],
) -> Result<Vec<Value>> {
    rows(
        db,
        "WITH RECURSIVE active AS (
            SELECT id,plan_key,definition,current_attempt FROM tasks WHERE requirement=? AND enabled=1
        ), affected(plan_key) AS (
            SELECT plan_key FROM active WHERE id IN (SELECT value FROM json_each(?2))
            UNION
            SELECT t.plan_key FROM active t JOIN json_each(t.definition,'$.dependsOn') dep
            JOIN affected ON affected.plan_key=dep.value
        )
        SELECT id,plan_key,definition AS 'definition:json',current_attempt,
            plan_key IN affected AND id NOT IN (SELECT value FROM json_each(?2)) AS downstream
        FROM active ORDER BY plan_key",
        params![s, json!(roots)],
    )
}

pub(super) fn submit_findings(
    db: &Connection,
    r: &Value,
    b: &Value,
    device: Option<&str>,
) -> Result<Option<(i64, String)>> {
    let s = field(r, "id")?;
    let finding_arr = b
        .get("findingIds")
        .and_then(Value::as_array)
        .context("请勾选要提交的问题")?;
    let mut selected = BTreeSet::new();
    for id in finding_arr {
        let id = id
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .context("问题 ID 无效，请重新勾选")?;
        ensure!(selected.insert(id), "问题 ID 重复，请重新勾选");
    }
    ensure!(!selected.is_empty(), "请至少勾选一个问题");

    let review = review::current(db, r)?;
    review::require_ready_candidate(r, &review, b)?;
    let version = field(b, "candidateVersion")?.trim().to_owned();

    let (status, findings, previous): (String, Value, Option<Value>) = db
        .query_row(CURRENT_REVIEW, params![s, &version], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?
        .context(REVIEW_REPLACED)?;
    ensure!(status == "succeeded", "当前候选还没有可提交的审查结果");

    let mut issues = Vec::new();
    let mut remaining = selected.clone();
    for f in findings.as_array().context("审查结果无效")? {
        if remaining.remove(field(f, "id")?) {
            issues.push(review::format_finding(f)?);
        }
    }
    ensure!(remaining.is_empty(), "所选问题不在本次审查中，请重新勾选");

    let ids = json!(selected);
    if let Some(ref prev) = previous {
        ensure!(prev["findingIds"] == ids, "本次审查的问题已提交");
        if prev["status"] != "failed" {
            return Ok(None);
        }
        let source = prev["sourceMessage"]
            .as_i64()
            .context("缺少审查问题提交消息")?;
        db.execute(
            "UPDATE candidate_reviews SET submission=json_set(submission,'$.status','pending') WHERE version=?",
            [&version],
        )?;
        return Ok(Some((source, version)));
    }

    let candidate = field(r, "candidate")?;
    let content = format!(
        "请安排修复候选 `{candidate}` 中勾选的审查问题。\n\n{}",
        issues.join("\n\n")
    );
    let (author_device, author_name) = resolve_author(db, b, device)?;
    db.execute(
        "INSERT INTO messages(requirement,role,content,author_device,author_name,created_at) VALUES(?,'user',?,?,?,?)",
        params![s, content, author_device, author_name, now()],
    )?;
    let source = db.last_insert_rowid();
    db.execute(
        "UPDATE candidate_reviews SET submission=? WHERE version=?",
        params![
            json!({
                "sourceMessage": source,
                "findingIds": ids,
                "status": "pending",
            }),
            &version
        ],
    )?;
    log(
        db,
        s,
        None,
        None,
        &json!({
            "kind": "findings_submitted",
            "version": version,
            "candidate": candidate,
            "findingIds": ids,
            "sourceMessage": source,
        }),
    )?;
    Ok(Some((source, version)))
}

fn project_coordinator_session(r: &Value) -> Value {
    let plan = match &r["plan"] {
        Value::String(raw) => {
            serde_json::from_str::<Value>(raw).unwrap_or_else(|_| r["plan"].clone())
        }
        other => other.clone(),
    };
    json!({
        "id": r["id"],
        "goal": r["goal"],
        "state": r["state"],
        "rev": r["rev"],
        "branch": r["branch"],
        "base": r["base"],
        "candidate": r["candidate"],
        "error": r["error"],
        "plan": plan,
        "question": r["question"],
        "skip_module_verification": r["skip_module_verification"],
        "skip_full_verification": r["skip_full_verification"],
    })
}

fn compact_board_post(post: &board::BoardPost) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".into(), json!(post.id));
    map.insert("rev".into(), json!(post.rev));
    map.insert("authorKind".into(), json!(post.author_kind));
    map.insert("authorKey".into(), json!(post.author_key));
    map.insert("kind".into(), json!(post.kind));
    map.insert("body".into(), json!(post.body));
    if !post.mentions.is_empty() {
        map.insert("mentions".into(), json!(post.mentions));
    }
    if let Some(reply_to) = post.reply_to {
        map.insert("replyTo".into(), json!(reply_to));
    }
    if let Some(supersedes) = post.supersedes {
        map.insert("supersedes".into(), json!(supersedes));
    }
    if post.pinned {
        map.insert("pinned".into(), json!(true));
    }
    Value::Object(map)
}

fn load_board_post_by_id(
    db: &Connection,
    s: &str,
    post_id: i64,
) -> Result<Option<board::BoardPost>> {
    board::get_post(db, s, post_id)
}

fn build_coordinator_board_context(
    db: &Connection,
    s: &str,
    exclude_post_id: Option<i64>,
) -> Result<Option<Value>> {
    const COORDINATOR_RECENT_BOARD_POSTS_LIMIT: usize = 40;

    let latest_post_id = board::latest_post_id(db, s)?;
    let sleeping_tasks = rows(
        db,
        "SELECT c.task_id AS taskId,
                t.plan_key AS taskKey,
                c.sleep_after_post_id AS sleepAfterPostId,
                c.sleep_reason AS sleepReason,
                c.sleep_wait_for AS 'sleepWaitFor:json',
                c.wake_count AS wakeCount,
                c.rework_wake_count AS reworkWakeCount,
                c.ping_pong_count AS pingPongCount
         FROM board_cursors c
         LEFT JOIN tasks t ON t.id = c.task_id AND t.requirement = c.requirement
         WHERE c.requirement = ?1 AND c.sleep_after_post_id IS NOT NULL
         ORDER BY c.task_id ASC",
        [s],
    )?;
    if latest_post_id == 0 && sleeping_tasks.is_empty() {
        return Ok(None);
    }
    let active = board::read_posts(
        db,
        s,
        &board::BoardReadQuery {
            include_superseded: false,
            limit: Some(board::MAX_READ_LIMIT),
            ..Default::default()
        },
    )?;
    let mut active_contracts = Vec::new();
    let mut blockers = Vec::new();
    let mut other_posts = Vec::new();
    for post in active.posts {
        if exclude_post_id == Some(post.id) {
            continue;
        }
        match post.kind {
            board::BoardPostKind::Contract => active_contracts.push(compact_board_post(&post)),
            board::BoardPostKind::Blocker => blockers.push(compact_board_post(&post)),
            _ => other_posts.push(post),
        }
    }
    if other_posts.len() > COORDINATOR_RECENT_BOARD_POSTS_LIMIT {
        let keep_from = other_posts.len() - COORDINATOR_RECENT_BOARD_POSTS_LIMIT;
        other_posts.drain(..keep_from);
    }
    let posts: Vec<Value> = other_posts.iter().map(compact_board_post).collect();
    Ok(Some(json!({
        "latestPostId": latest_post_id,
        "activeContracts": active_contracts,
        "blockers": blockers,
        "posts": posts,
        "sleepingTasks": sleeping_tasks,
    })))
}

fn collect_inlined_board_post_ids(
    board: Option<&Value>,
    trigger_post: Option<&board::BoardPost>,
) -> HashSet<i64> {
    let mut ids = HashSet::new();
    if let Some(board) = board {
        for bucket in crate::prompts::context::INLINED_BOARD_BUCKETS {
            for item in board[bucket].as_array().into_iter().flatten() {
                if let Some(id) = item["id"].as_i64() {
                    ids.insert(id);
                }
            }
        }
    }
    if let Some(post) = trigger_post
        && !post.body.trim().is_empty()
    {
        ids.insert(post.id);
    }
    ids
}

pub(super) fn build_coordinator_context(
    db: &Connection,
    s: &str,
    r: &Value,
    source: i64,
    kind: &AnalysisKind,
) -> Result<Value> {
    let is_escalation = kind.is_board_escalation();
    let previous: Option<Value> = match kind {
        AnalysisKind::ReviewFindings(_) | AnalysisKind::BoardEscalation { .. } => None,
        AnalysisKind::Normal => db
            .query_row(
                "SELECT discussion FROM messages WHERE requirement=? AND id<? AND target_task_id IS NULL
                 AND interrupted=0
                 AND (role!='user' OR discussion IS NOT NULL) ORDER BY id DESC LIMIT 1",
                params![s, source],
                |row| row.get(0),
            )
            .optional()?
            .flatten(),
        AnalysisKind::PlanFromDiscussion => db
            .query_row(
                "SELECT discussion FROM messages WHERE requirement=? AND id<=? AND target_task_id IS NULL
                 AND discussion IS NOT NULL ORDER BY id DESC LIMIT 1",
                params![s, source],
                |row| row.get(0),
            )
            .optional()?
            .flatten(),
    };
    let session_capsule = capsule::load_capsule(db, s)?;
    let active_observations = capsule::load_active_observations(db, s)?;
    let wm_message_id = session_capsule
        .as_ref()
        .map_or(0, |rec| rec.watermarks.message_id);
    let message_limit = match kind {
        AnalysisKind::ReviewFindings(_) => 1,
        AnalysisKind::BoardEscalation { .. } => 6,
        AnalysisKind::Normal | AnalysisKind::PlanFromDiscussion => 8,
    };
    let history_sql_cap = (crate::prompts::HISTORY_MESSAGE_MAX_CHARS + 1) as i64;
    let latest_lead_id: Option<i64> = if message_limit > 1 && source > 0 {
        if is_escalation {
            db.query_row(
                "SELECT id FROM messages
                 WHERE requirement=? AND id<=? AND id>? AND role!='user'
                   AND interrupted=0
                   AND target_task_id IS NULL
                 ORDER BY id DESC LIMIT 1",
                params![s, source, wm_message_id],
                |row| row.get(0),
            )
            .optional()?
        } else {
            db.query_row(
                "SELECT id FROM messages
                 WHERE requirement=? AND id<? AND id>? AND role!='user'
                   AND interrupted=0
                   AND (target_task_id IS NULL OR target_task_id=(SELECT target_task_id FROM messages WHERE id=?))
                 ORDER BY id DESC LIMIT 1",
                params![s, source, wm_message_id, source],
                |row| row.get(0),
            )
            .optional()?
        }
    } else {
        None
    };
    let mut messages = if source > 0 {
        if is_escalation {
            rows(
                db,
                "SELECT id,role,content,attachments AS 'attachments:json',target_task_id AS targetTaskId
                 FROM (SELECT id,role,CASE WHEN id=? THEN content ELSE substr(content,1,?) END AS content,attachments,target_task_id
                       FROM messages WHERE requirement=? AND id<=? AND target_task_id IS NULL
                       ORDER BY id DESC LIMIT ?)
                 ORDER BY id",
                params![
                    latest_lead_id,
                    history_sql_cap,
                    s,
                    source,
                    message_limit
                ],
            )?
        } else {
            rows(
                db,
                "SELECT id,role,content,attachments AS 'attachments:json',target_task_id AS targetTaskId
                 FROM (SELECT id,role,CASE WHEN id=? OR id=? THEN content ELSE substr(content,1,?) END AS content,attachments,target_task_id
                       FROM messages WHERE requirement=? AND id<=? AND
                            (target_task_id IS NULL OR target_task_id=(SELECT target_task_id FROM messages WHERE id=?))
                       ORDER BY id DESC LIMIT ?)
                 ORDER BY id",
                params![
                    source,
                    latest_lead_id,
                    history_sql_cap,
                    s,
                    source,
                    source,
                    message_limit
                ],
            )?
        }
    } else {
        Vec::new()
    };
    let current_id = (!is_escalation && source > 0).then_some(source);
    crate::prompts::truncate_history_messages(
        &mut messages,
        current_id,
        crate::prompts::HISTORY_MESSAGE_MAX_CHARS,
        crate::prompts::LATEST_LEAD_MESSAGE_MAX_CHARS,
        crate::prompts::HISTORY_MESSAGES_TOTAL_CHARS,
    );
    let raw_verification = rows(
        db,
        "SELECT id,at,event AS 'event:json'
         FROM (SELECT id,at,event FROM timeline
               WHERE requirement=?
                 AND json_extract(event,'$.kind') IN ('verification','verification_decision','integration_conflict')
               ORDER BY id DESC LIMIT 6)
         ORDER BY id",
        [s],
    )?;
    let verification = crate::prompts::truncate_verification_logs(
        &raw_verification,
        crate::prompts::COORDINATOR_VERIFICATION_ITEM_MAX_CHARS,
        crate::prompts::COORDINATOR_VERIFICATION_TOTAL_CHARS,
    );
    let mut tasks = rows(
        db,
        "WITH latest_summary AS (
             SELECT task, json_extract(event,'$.text') AS summary,
                    ROW_NUMBER() OVER (PARTITION BY task ORDER BY id DESC) AS rn
             FROM timeline
             WHERE requirement=?1 AND task IS NOT NULL AND json_extract(event,'$.kind')='summary'
         )
         SELECT t.id,t.plan_key,t.state,t.stage,t.current_attempt,t.error,
                EXISTS(SELECT 1 FROM task_runs WHERE attempt=t.current_attempt) AS canResume,
                ls.summary AS summary,
                t.definition AS 'definition:json'
         FROM tasks t
         LEFT JOIN latest_summary ls ON ls.task=t.id AND ls.rn=1
         WHERE t.requirement=?1 AND (t.enabled=1 OR t.id=(SELECT target_task_id FROM messages WHERE id=?2))
         ORDER BY t.ordinal,t.rowid",
        params![s, current_id],
    )?;
    let target = if !is_escalation
        && let Some(id) = messages.last().and_then(|m| m["targetTaskId"].as_str())
    {
        let index = tasks
            .iter()
            .position(|task| task["id"] == id)
            .context("目标任务不属于当前会话")?;
        tasks.remove(index)
    } else {
        Value::Null
    };
    let mut context = json!({});
    context["session"] = project_coordinator_session(r);
    context["targetTask"] = target;
    context["previousDiscussion"] = previous.unwrap_or(Value::Null);
    context["messages"] = Value::Array(messages);
    context["verification"] = Value::Array(verification);
    context["tasks"] = Value::Array(tasks);
    if let Some(record) = session_capsule.as_ref() {
        context["sessionCapsule"] = compact_session_capsule(record);
    }
    let trigger_post = match kind {
        AnalysisKind::BoardEscalation {
            post_id: Some(pid), ..
        } => load_board_post_by_id(db, s, *pid)?,
        _ => None,
    };
    let excluded_escalation_post_id = trigger_post
        .as_ref()
        .filter(|post| !post.body.trim().is_empty())
        .map(|post| post.id);
    if let Some(board_ctx) = build_coordinator_board_context(db, s, excluded_escalation_post_id)? {
        context["board"] = board_ctx;
    }
    if let AnalysisKind::BoardEscalation {
        trigger, post_id, ..
    } = kind
    {
        context["escalation"] = json!({
            "trigger": trigger,
            "postId": post_id,
            "post": trigger_post.as_ref().map(compact_board_post),
        });
    }
    if !active_observations.is_empty() {
        let inlined_post_ids =
            collect_inlined_board_post_ids(context.get("board"), trigger_post.as_ref());
        let superseded_post_ids = capsule::load_superseded_board_post_ids(db, s)?;
        let observations: Vec<Value> = active_observations
            .iter()
            .filter(|obs| {
                let is_superseded_post =
                    obs.source_type == capsule::ObservationSourceType::BoardPost
                        && capsule::parse_board_post_ref_id(obs.source_ref.as_deref())
                            .is_some_and(|pid| superseded_post_ids.contains(&pid));
                !is_superseded_post
                    && !crate::prompts::context::is_inlined_board_post_observation(
                        obs.source_type.as_str(),
                        obs.source_ref.as_deref(),
                        &inlined_post_ids,
                    )
            })
            .map(compact_observation)
            .collect();
        if !observations.is_empty() {
            context["observations"] = Value::Array(observations);
        }
    }
    Ok(context)
}

pub(super) fn insert_analysis_reply(
    db: &Connection,
    r: &Value,
    message: &str,
    discussion: Option<Value>,
    target: Option<&str>,
) -> Result<i64> {
    let s = field(r, "id")?;
    let created_at = now();
    let duration_ms = r["analysis_started_at"]
        .as_i64()
        .map(|started_at| created_at.saturating_sub(started_at).max(0));
    let steps = viewmodel::completed_analysis_steps(db, s, r["analysis"].as_str())?;
    db.execute(
        "INSERT INTO messages(requirement,role,content,discussion,target_task_id,created_at,analysis_duration_ms,analysis_steps)
         VALUES(?,'lead',?,?,?,?,?,?)",
        params![s, message, discussion, target, created_at, duration_ms, steps],
    )?;
    Ok(db.last_insert_rowid())
}

pub(super) fn insert_interrupted_reply(
    db: &Connection,
    r: &Value,
    partial_reply: &str,
) -> Result<Option<i64>> {
    let s = field(r, "id")?;
    let steps = viewmodel::completed_analysis_steps(db, s, r["analysis"].as_str())?;
    let trimmed = partial_reply.trim();
    if trimmed.is_empty() && steps.is_none() {
        return Ok(None);
    }
    let content = if trimmed.is_empty() {
        ""
    } else {
        partial_reply.trim_end()
    };
    let created_at = now();
    let duration_ms = r["analysis_started_at"]
        .as_i64()
        .map(|started_at| created_at.saturating_sub(started_at).max(0));
    db.execute(
        "INSERT INTO messages(requirement,role,content,created_at,analysis_duration_ms,analysis_steps,interrupted)
         VALUES(?1,'lead',?2,?3,?4,?5,1)",
        params![s, content, created_at, duration_ms, steps],
    )?;
    Ok(Some(db.last_insert_rowid()))
}

pub(super) fn insert_native_input_to_message(
    db: &Connection,
    input: &native_queue::EnqueueInput,
    analysis_state: native_queue::PromotedAnalysisState,
) -> Result<i64> {
    let queued = native_queue::enqueue(db, input)?;
    let promoted =
        native_queue::promote_to_message(db, &input.requirement, queued.id, analysis_state)?
            .context("原生对话消息写入失败")?;
    Ok(promoted.message_id)
}

pub(super) fn push_front_native_queue(
    db: &Connection,
    input: &native_queue::EnqueueInput,
    remap_queue_id: Option<i64>,
) -> Result<(native_queue::QueuedNativeMessage, Option<i64>)> {
    struct ExistingQueuedRow {
        id: i64,
        content: String,
        attachments: String,
        author_device: Option<String>,
        author_name: Option<String>,
        target_task_id: Option<String>,
        created_at: i64,
    }

    let existing: Vec<ExistingQueuedRow> = {
        let mut stmt = db.prepare_cached(
            "SELECT id, content, attachments, author_device, author_name, target_task_id, created_at
             FROM native_queued_messages
             WHERE requirement = ?1
             ORDER BY id ASC",
        )?;
        stmt.query_map([&input.requirement], |row| {
            Ok(ExistingQueuedRow {
                id: row.get(0)?,
                content: row.get(1)?,
                attachments: row.get(2)?,
                author_device: row.get(3)?,
                author_name: row.get(4)?,
                target_task_id: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let head = native_queue::enqueue(db, input)?;
    let mut remapped = remap_queue_id;
    for row in existing {
        db.execute(
            "INSERT INTO native_queued_messages(requirement, content, attachments, author_device, author_name, target_task_id, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                input.requirement,
                row.content,
                row.attachments,
                row.author_device,
                row.author_name,
                row.target_task_id,
                row.created_at
            ],
        )?;
        let new_id = db.last_insert_rowid();
        db.execute(
            "UPDATE native_queued_files SET queue_id = ?1 WHERE queue_id = ?2 AND requirement = ?3",
            params![new_id, row.id, input.requirement],
        )?;
        let deleted = db.execute(
            "DELETE FROM native_queued_messages WHERE id = ?1 AND requirement = ?2",
            params![row.id, input.requirement],
        )?;
        ensure!(deleted == 1, "待发送队列状态已变化");
        if remapped == Some(row.id) {
            remapped = Some(new_id);
        }
    }
    Ok((head, remapped))
}

fn wake_task_for_instruction(
    db: &Connection,
    s: &str,
    r: &Value,
    target: &str,
    task: &Value,
    decision: &Decision,
) -> Result<Vec<String>> {
    let mut stop = Vec::new();
    let rev = match field(task, "state")? {
        "artifact_ready" => {
            let (task_state, stage, session_state) = match field(r, "state")? {
                state @ ("paused" | "stopped") => ("stopped", "已停止", state),
                _ => ("waiting", "等待依赖", "running"),
            };
            db.execute(
                "UPDATE tasks SET state=?,stage=? WHERE id=?",
                params![task_state, stage, target],
            )?;
            for dep in repair_dependencies(db, s, &[target.to_owned()])? {
                if dep["downstream"] != 1 {
                    continue;
                }
                let dep_id = field(&dep, "id")?;
                let retained = db.execute(
                    "UPDATE tasks SET state=?,stage=?,error=NULL WHERE id=? AND fresh_session=0
                     AND EXISTS(SELECT 1 FROM task_runs WHERE attempt=tasks.current_attempt AND provider='codex')",
                    params![task_state, stage, dep_id],
                )? == 1;
                let changed = retained || db.execute(
                    "UPDATE tasks SET state=?,stage=?,current_attempt=NULL,artifact=NULL,dir=NULL,error=NULL,
                        fresh_session=1,definition=json_set(definition,'$.reuseAttempt',NULL,'$.reusePaths',json('[]'))
                     WHERE id=? AND (current_attempt IS NOT NULL OR artifact IS NOT NULL
                        OR definition->>'$.reuseAttempt' IS NOT NULL)",
                    params![task_state, stage, dep_id],
                )? == 1;
                if changed && let Some(attempt) = dep["current_attempt"].as_str() {
                    stop.push(attempt.to_owned());
                }
            }
            let rev = db.query_row(
                "UPDATE sessions SET rev=rev+1,state=?,candidate=NULL,candidate_run=NULL,dir=NULL,error=NULL,
                    question=CASE WHEN question->>'$.mergeCandidate'=candidate THEN NULL ELSE question END
                 WHERE id=? RETURNING rev",
                params![session_state, s],
                |row| row.get(0),
            )?;
            inherit_simplification(db, s, rev)?;
            stop.push("candidate".to_owned());
            rev
        }
        state @ ("sleeping" | "failed" | "stopped" | "resume_failed") => {
            if state == "sleeping" {
                board::clear_sleep_state(db, s, target)?;
            }
            let session_state = field(r, "state")?;
            if session_state == "paused" && state != "resume_failed" {
                db.execute(
                    "UPDATE tasks SET state='stopped',stage='已停止',error=NULL WHERE id=?",
                    [target],
                )?;
            } else {
                db.execute(
                    "UPDATE tasks SET state='waiting',stage='等待依赖',error=NULL WHERE id=?",
                    [target],
                )?;
                if session_state != "running" {
                    db.execute(
                        "UPDATE sessions SET state='running',error=NULL WHERE id=?",
                        [s],
                    )?;
                }
            }
            r["rev"].as_i64().context("缺少会话版本")?
        }
        "waiting" => {
            if matches!(field(r, "state")?, "failed" | "stopped") {
                db.execute(
                    "UPDATE sessions SET state='running',error=NULL WHERE id=?",
                    [s],
                )?;
            }
            r["rev"].as_i64().context("缺少会话版本")?
        }
        _ => r["rev"].as_i64().context("缺少会话版本")?,
    };
    record_verification_requests(db, s, decision, rev)?;
    Ok(stop)
}

pub(super) fn route_escalation_task_message(
    db: &Connection,
    s: &str,
    target: &str,
    decision: &Decision,
) -> Result<(Vec<String>, i64)> {
    ensure!(
        !decision.changes_tasks() && decision.discussion.is_none(),
        "指定任务指令不能派发、撤回任务或确认讨论摘要"
    );
    decision.validate_payload()?;
    ensure!(
        matches!(decision.intent, Intent::Supplement | Intent::Intervene),
        "公告板升级定向指令只支持 supplement 或 intervene"
    );
    ensure!(
        decision.target_task_id.as_deref() == Some(target),
        "目标任务不匹配"
    );
    let r = session(db, s)?;
    let task = one(
        db,
        "SELECT state,enabled FROM tasks WHERE requirement=? AND id=?",
        params![s, target],
    )?;
    ensure!(task["enabled"] == 1, "目标任务已被替换");
    ensure!(!session_closed_for_tasks(&r), "当前会话无法继续执行任务");
    let correction = (decision.intent == Intent::Intervene)
        .then(|| json!({"retryCount": 0, "missedAttempts": [], "sourceMessages": []}));
    let created_at = now();
    let duration_ms = r["analysis_started_at"]
        .as_i64()
        .map(|started_at| created_at.saturating_sub(started_at).max(0));
    let steps = viewmodel::completed_analysis_steps(db, s, r["analysis"].as_str())?;
    db.execute(
        "INSERT INTO messages(
            requirement, role, content, target_task_id, delivery_status,
            task_instruction, correction, delivery_seq, created_at,
            analysis_duration_ms, analysis_steps
         ) VALUES (
            ?1, 'lead', ?2, ?3, 'queuedForNextRun',
            ?2, ?4, (SELECT n+1 FROM sequence), ?5, ?6, ?7
         )",
        params![
            s,
            decision.message,
            target,
            correction,
            created_at,
            duration_ms,
            steps,
        ],
    )?;
    let msg_id = db.last_insert_rowid();
    let stop = wake_task_for_instruction(db, s, &r, target, &task, decision)?;
    db.execute(
        "UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL WHERE id=?",
        [s],
    )?;
    Ok((stop, msg_id))
}

#[cfg(test)]
pub(super) fn route_task_message(
    db: &Connection,
    s: &str,
    source: i64,
    target: &str,
    decision: &Decision,
) -> Result<Vec<String>> {
    Ok(route_task_message_returning_reply_id(db, s, source, target, decision)?.0)
}

pub(super) fn route_task_message_returning_reply_id(
    db: &Connection,
    s: &str,
    source: i64,
    target: &str,
    decision: &Decision,
) -> Result<(Vec<String>, i64)> {
    ensure!(
        !decision.changes_tasks() && decision.discussion.is_none(),
        "指定任务消息不能派发、撤回任务或确认讨论摘要"
    );
    decision.validate_payload()?;
    let mut stop = Vec::new();
    let r = session(db, s)?;
    let question = &r["question"];
    let from_main = decision.target_task_id.is_some();
    let prior: Option<Value> = if from_main {
        ensure!(
            decision.target_task_id.as_deref() == Some(target),
            "目标任务不匹配"
        );
        question
            .get("sourceMessages")
            .filter(|_| question["targetTaskId"].is_null())
            .cloned()
    } else {
        db.query_row(
            "SELECT event->'$.sourceMessages' FROM timeline WHERE requirement=? AND task=?
         AND event->>'$.kind'='clarification_answer' AND event->>'$.answerMessage'=?",
            params![s, target, source],
            |row| row.get(0),
        )
        .optional()?
    };
    let answered_question = (from_main && prior.is_some())
        || question["targetTaskId"] == target
            && (question["sourceMessages"].is_null()
                || prior.as_ref() == question.get("sourceMessages"));
    let mut sources: Vec<i64> = prior
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    sources.push(source);
    match decision.intent {
        Intent::Reply => {
            if answered_question && question["mergeCandidate"].is_null() {
                db.execute("UPDATE sessions SET question=NULL WHERE id=?", [s])?;
            }
        }
        Intent::Clarify => {
            let mut question = json!(decision.question);
            question["targetTaskId"] = json!(target);
            question["sourceMessages"] = json!(sources);
            db.execute(
                "UPDATE sessions SET question=? WHERE id=?",
                params![question, s],
            )?;
        }
        Intent::Execute | Intent::Supplement | Intent::Intervene => {
            let task = one(
                db,
                "SELECT state,enabled FROM tasks WHERE requirement=? AND id=?",
                params![s, target],
            )?;
            ensure!(task["enabled"] == 1, "目标任务已被替换");
            ensure!(!session_closed_for_tasks(&r), "当前会话无法继续执行任务");
            let source_ids = serde_json::to_string(&sources)?;
            if from_main {
                db.execute(
                    "UPDATE messages SET target_task_id=?1,delivery_status='coordinatorReceived'
                     WHERE requirement=?2 AND role='user' AND target_task_id IS NULL AND delivery_status IS NULL
                     AND id<=?3 AND id IN (SELECT value FROM json_each(?4))",
                    params![target, s, source, source_ids],
                )?;
            }
            let valid: bool = db.query_row("SELECT count(*)=json_array_length(?3) FROM messages WHERE requirement=?1 AND target_task_id=?2
                AND role='user' AND id IN (SELECT value FROM json_each(?3)) AND (id!=?4 OR delivery_status='coordinatorReceived')",
                params![s, target, source_ids, source], |row| row.get(0))?;
            ensure!(valid, "澄清来源消息已更新");
            let correction = (decision.intent == Intent::Intervene).then(|| {
                json!({"retryCount":0,"missedAttempts":[],"sourceMessages":&sources[..sources.len()-1]})
            });
            db.execute(
                "UPDATE messages SET delivery_status='queuedForNextRun',task_instruction=CASE WHEN id=?1 THEN ?2 END,
                    correction=CASE WHEN id=?1 THEN ?3 END,
                    delivery_seq=(SELECT n+1 FROM sequence) WHERE id IN (SELECT value FROM json_each(?4))
                    AND requirement=? AND target_task_id=? AND role='user' AND delivery_status='coordinatorReceived'",
                params![source, decision.message, correction, source_ids, s, target],
            )?;
            if answered_question {
                db.execute("UPDATE sessions SET question=NULL WHERE id=?", [s])?;
            }
            stop = wake_task_for_instruction(db, s, &r, target, &task, decision)?;
        }
        _ => bail!("指定任务消息需要回复、澄清或补充要求"),
    }
    db.execute(
        "UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL WHERE id=?",
        [s],
    )?;
    let answer = match decision.intent {
        Intent::Intervene => "修正指令已记录，已请求即时干预。",
        Intent::Execute | Intent::Supplement => "补充要求已加入指定任务的下一轮输入。",
        _ => &decision.message,
    };
    let reply_id = insert_analysis_reply(db, &r, answer, None, Some(target))?;
    Ok((stop, reply_id))
}

pub(super) fn next_pending_analysis(st: &Arc<State>, s: &str, root: &str) -> Result<()> {
    next_pending_analysis_with_native_queue(st, s, root, false)
}

pub(super) fn next_pending_analysis_with_native_queue(
    st: &Arc<State>,
    s: &str,
    root: &str,
    drain_native_queue: bool,
) -> Result<()> {
    let gate = st.gate("session", s);
    let _guard = gate.lock().expect("session lock poisoned");
    let pending_message = st.read(|db| {
        let pending = db.query_row("SELECT m.id FROM messages m JOIN sessions s ON s.id=m.requirement
            WHERE m.requirement=? AND m.analysis_state='queued' AND s.analyzing=0
            AND s.state NOT IN ('deleting','handed_off','handing_off','delivering') ORDER BY m.id LIMIT 1",
            [s], |r| r.get::<_, i64>(0)).optional()?;
        if let Some(source) = pending {
            return Ok((!task_analysis_paused(&session(db, s)?)).then_some(source));
        }
        Ok(None)
    })?;
    if let Some(source) = pending_message {
        let runtime = process::runtime()?;
        let token = id();
        st.write(root, |db| {
            db.execute("UPDATE messages SET analysis_state='running',delivery_seq=(SELECT n+1 FROM sequence) WHERE id=?", [source])?;
            db.execute("UPDATE sessions SET analyzing=1,analysis=?,analysis_started_at=?,error=NULL WHERE id=?", params![token, now(), s])?;
            Ok(())
        })?;
        coordinator::analyze(
            st,
            &runtime,
            s.to_owned(),
            root.to_owned(),
            token,
            source,
            AnalysisKind::Normal,
        );
        return Ok(());
    }

    if drain_native_queue {
        let has_native_queued = st.read(|db| {
            let Some(r) = rows(
                db,
                "SELECT *, question AS 'question:json' FROM sessions
                 WHERE id=? AND analyzing=0
                   AND state NOT IN ('deleting','handed_off','handing_off','delivering')",
                [s],
            )?
            .pop() else {
                return Ok(false);
            };
            if task_analysis_paused(&r) {
                return Ok(false);
            }
            Ok(db
                .prepare_cached(
                    "SELECT 1 FROM native_queued_messages WHERE requirement=?1 LIMIT 1",
                )?
                .exists([s])?)
        })?;
        if has_native_queued {
            let runtime = process::runtime()?;
            let token = id();
            let promoted_source = st.write(root, |db| {
                let r = session(db, s)?;
                if r["analyzing"] != 0
                    || matches!(
                        r["state"].as_str(),
                        Some("deleting" | "handed_off" | "handing_off" | "delivering")
                    )
                    || task_analysis_paused(&r)
                {
                    return Ok(None);
                }
                let Some(promoted) = native_queue::pop_head_to_message(
                    db,
                    s,
                    native_queue::PromotedAnalysisState::Running,
                )?
                else {
                    return Ok(None);
                };
                db.execute(
                    "UPDATE sessions SET analyzing=1,analysis=?,analysis_started_at=?,error=NULL WHERE id=?",
                    params![token, now(), s],
                )?;
                Ok(Some(promoted.message_id))
            })?;
            if let Some(source) = promoted_source {
                coordinator::analyze(
                    st,
                    &runtime,
                    s.to_owned(),
                    root.to_owned(),
                    token,
                    source,
                    AnalysisKind::Normal,
                );
                return Ok(());
            }
        }
    }

    let has_pending_escalation = st.read(|db| {
        db.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM timeline e
                 JOIN sessions s ON s.id = e.requirement
                 WHERE e.requirement = ?1 AND e.task IS NULL
                   AND s.analyzing = 0
                   AND json_extract(e.event, '$.kind') = 'board_escalation'
                   AND json_extract(e.event, '$.status') = 'queued'
             )",
            [s],
            |r| r.get::<_, bool>(0),
        )
        .map_err(anyhow::Error::from)
    })?;
    if has_pending_escalation {
        let runtime = process::runtime()?;
        let token = id();
        let started = st.write(root, |db| {
            let r = session(db, s)?;
            if r["analyzing"] == 1 {
                return Ok(None);
            }
            let queued: Vec<(i64, Value)> = db
                .prepare_cached(
                    "SELECT id, event FROM timeline
                     WHERE requirement = ?1 AND task IS NULL
                       AND json_extract(event, '$.kind') = 'board_escalation'
                       AND json_extract(event, '$.status') = 'queued'
                     ORDER BY id ASC",
                )?
                .query_map([s], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, Value>(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if queued.is_empty() {
                return Ok(None);
            }
            let selected = {
                let mut skip_stmt = db.prepare_cached(
                    "UPDATE timeline SET event = json_set(event, '$.status', 'skipped') WHERE id = ?",
                )?;
                if !board_escalation_eligible(&r) {
                    for (event_id, _) in &queued {
                        skip_stmt.execute([event_id])?;
                    }
                    None
                } else {
                    let mut chosen = None;
                    for (event_id, event) in queued {
                        if r["rev"] != event["rev"] {
                            skip_stmt.execute([event_id])?;
                            continue;
                        }
                        chosen = Some((event_id, event));
                        break;
                    }
                    chosen
                }
            };
            let Some((event_id, event)) = selected else {
                return Ok(None);
            };
            let trigger = event["trigger"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .unwrap_or("board_escalation")
                .to_owned();
            let post_id = event["postId"].as_i64();
            let source: i64 = db.query_row(
                "SELECT coalesce(max(id), 0) FROM messages WHERE requirement = ?",
                [s],
                |row| row.get(0),
            )?;
            let updated = db.execute(
                "UPDATE sessions SET analyzing=1,analysis=?1,analysis_started_at=?2,error=NULL
                 WHERE id=?3 AND analyzing=0",
                params![token, now(), s],
            )?;
            if updated == 0 {
                return Ok(None);
            }
            db.execute(
                "UPDATE timeline SET attempt=?1, event=json_set(event, '$.status', 'running', '$.token', ?1)
                 WHERE id=?2",
                params![token, event_id],
            )?;
            Ok(Some((event_id, source, trigger, post_id)))
        })?;
        if let Some((event_id, source, trigger, post_id)) = started {
            coordinator::analyze(
                st,
                &runtime,
                s.to_owned(),
                root.to_owned(),
                token,
                source,
                AnalysisKind::BoardEscalation {
                    trigger,
                    post_id,
                    event_id,
                },
            );
        }
    }
    Ok(())
}

pub(super) fn coordinator_skill_references(
    st: &State,
    repo: &Path,
    current: &[String],
    grill_active: bool,
) -> Result<Vec<crate::prompts::SkillReference>> {
    use crate::{prompts::SkillReference, skills};

    let mut refs = Vec::new();
    if grill_active && let Some(body) = skills::resolve_body(&[repo], "grill-me")? {
        refs.push(SkillReference::new("grill-me", body));
    }
    if current.iter().any(|name| name == "review")
        && let Some(body) = skills::resolve_body(&[repo], "review")?
    {
        refs.push(SkillReference::new("review", body));
    }
    for name in current {
        if skills::is_task_skill(name)
            && let Some(summary) = skills::resolve_task_summary(st, repo, name)?
        {
            refs.push(SkillReference::task_summary(name, summary));
        }
    }
    Ok(refs)
}
