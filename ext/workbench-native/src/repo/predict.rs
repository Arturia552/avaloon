use crate::{
    AgentConfig, process, prompts,
    state::{State, field, id, json_hash, one, rows},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

pub(crate) const CONFIG_ROUTE: &str = "/composer/predict/config";
pub(crate) const CONFIGURE_ROUTE: &str = "/composer/predict/configure";
pub(crate) const PREDICT_ROUTE: &str = "/composer/predict";
pub(crate) const CANCEL_ROUTE: &str = "/composer/predict/cancel";
pub(crate) const CONFIG_TOPIC: &str = "composer-predict-config";

const PREDICT_TIMEOUT: Duration = Duration::from_secs(20);
const PREDICT_MESSAGES_LIMIT: i64 = 8;
const PREDICT_OLDER_MESSAGE_SQL_CAP: i64 = 1_201;
const PREDICT_VERIFICATION_LIMIT: i64 = 3;
const PREDICT_SUGGESTION_MAX_CHARS: usize = 200;

pub(crate) fn is_route(path: &str) -> bool {
    matches!(
        path,
        CONFIG_ROUTE | CONFIGURE_ROUTE | PREDICT_ROUTE | CANCEL_ROUTE
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ComposerPredictConfig {
    pub enabled: bool,
    pub model: Option<AgentConfig>,
}

impl Default for ComposerPredictConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            model: None,
        }
    }
}

/// 输入框下一句预测结果。
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PredictOutput {
    /// 预测用户下一步最可能发送的一句简短消息；无合适预测时填 null。
    suggestion: Option<String>,
}

static PREDICT_SCHEMA: LazyLock<String> = LazyLock::new(|| {
    super::schema::<PredictOutput>().expect("composer predict JSON Schema is valid")
});

fn normalize_optional_token(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s != "default")
}

fn normalize_agent_config(mut config: AgentConfig) -> Result<AgentConfig> {
    let provider = config.provider.trim().to_owned();
    let _ = process::Cli::try_from(provider.as_str())?;
    config.provider = provider;
    config.model = normalize_optional_token(config.model);
    config.effort = normalize_optional_token(config.effort);
    if let Some(model) = &config.model {
        ensure!(
            model.chars().count() <= 256 && !model.chars().any(char::is_control),
            "预测模型名称无效"
        );
    }
    if let Some(effort) = &config.effort {
        ensure!(
            effort.chars().count() <= 64 && !effort.chars().any(char::is_control),
            "预测推理强度无效"
        );
    }
    Ok(config)
}

fn parse_optional_string(body: &Value, key: &str) -> Result<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => bail!("字段 {key} 无效"),
    }
}

fn read_config_in(db: &Connection) -> Result<ComposerPredictConfig> {
    let row: Option<(i64, Option<String>)> = db
        .query_row(
            "SELECT enabled, model_config FROM composer_predict_config WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((enabled, raw_model)) = row else {
        return Ok(ComposerPredictConfig::default());
    };
    let model = raw_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(serde_json::from_str::<AgentConfig>)
        .transpose()
        .context("读取预测模型配置失败")?
        .map(normalize_agent_config)
        .transpose()?;
    Ok(ComposerPredictConfig {
        enabled: enabled != 0,
        model,
    })
}

fn config_sync(st: &State) -> Result<Value> {
    let config = st.read_snapshot(read_config_in)?;
    Ok(serde_json::to_value(config)?)
}

fn configure_sync(st: &State, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let next_enabled = match body.get("enabled") {
        None => None,
        Some(v) => Some(v.as_bool().context("字段 enabled 必须为布尔值")?),
    };
    let next_model = match body.get("model") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => {
            let parsed: AgentConfig =
                serde_json::from_value(v.clone()).context("预测模型配置格式无效")?;
            Some(Some(normalize_agent_config(parsed)?))
        }
    };

    let saved = st.write(CONFIG_TOPIC, |db| {
        let mut current = read_config_in(db)?;
        if let Some(enabled) = next_enabled {
            current.enabled = enabled;
        }
        if let Some(model) = next_model {
            current.model = model;
        }
        let raw_model = current.model.as_ref().map(serde_json::to_string).transpose()?;
        db.execute(
            "INSERT INTO composer_predict_config(id, enabled, model_config)
             VALUES(1, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                 enabled = excluded.enabled,
                 model_config = excluded.model_config",
            params![i64::from(current.enabled), raw_model],
        )?;
        Ok(current)
    })?;
    if !saved.enabled {
        st.cancel_all_predicts();
    }
    Ok(serde_json::to_value(saved)?)
}

fn cancel_sync(st: &State, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let root = field(body, "root")?.trim();
    ensure!(!root.is_empty(), "缺少字段 root");
    let requirement = field(body, "requirement")?.trim();
    ensure!(!requirement.is_empty(), "缺少字段 requirement");
    let request_id = parse_optional_string(body, "requestId")?;
    let cancelled = st.cancel_predict(root, requirement, request_id.as_deref());
    Ok(json!({ "cancelled": cancelled }))
}

struct PredictSnapshot {
    config: ComposerPredictConfig,
    session_for_prompt: Value,
    lead_config: AgentConfig,
    messages: Vec<Value>,
    tasks: Vec<Value>,
    verification: Vec<Value>,
    review: Option<Value>,
    discussion: Option<Value>,
    eligible: bool,
    server_fingerprint: String,
}

fn compute_session_fingerprint(
    session: &Value,
    has_pending_analysis: bool,
    messages: &[Value],
    tasks: &[Value],
    verification: &[Value],
    review: Option<&Value>,
) -> Result<String> {
    let latest_message = messages.last().map(|m| {
        json!({
            "id": m["id"],
            "role": m["role"],
            "contentLen": m["content"].as_str().map_or(0, str::len),
            "discussion": m["discussion"],
        })
    });
    let task_states: Vec<Value> = tasks
        .iter()
        .map(|t| {
            json!({
                "id": t["id"],
                "state": t["state"],
                "stage": t["stage"],
                "error": t["error"],
                "summaryLen": t["summary"].as_str().map_or(0, str::len),
            })
        })
        .collect();
    let review_state = review.map(|r| {
        json!({
            "version": r["version"],
            "status": r["status"],
            "submission": r["submission"]["status"],
        })
    });
    let latest_verification_id = verification.last().map(|v| &v["id"]);
    json_hash(&json!({
        "id": session["id"],
        "state": session["state"],
        "rev": session["rev"],
        "analyzing": session["analyzing"],
        "plan": session["plan"],
        "question": session["question"],
        "error": session["error"],
        "candidate": session["candidate"],
        "readOnly": session["read_only"],
        "hasPendingAnalysis": has_pending_analysis,
        "messageCount": messages.len(),
        "latestMessage": latest_message,
        "tasks": task_states,
        "review": review_state,
        "latestVerificationId": latest_verification_id,
    }))
}

fn is_ineligible_session_state(state: Option<&str>) -> bool {
    matches!(
        state,
        Some("deleting" | "handing_off" | "handed_off" | "delivering" | "merged" | "applied")
    )
}

fn load_predict_snapshot(
    db: &Connection,
    root: &str,
    requirement: &str,
) -> Result<PredictSnapshot> {
    let config = read_config_in(db)?;
    let session = one(
        db,
        "SELECT id, root, goal, state, rev, analyzing, plan, error,
                question AS 'question:json', candidate, branch, base,
                read_only, lead_config,
                skip_module_verification, skip_full_verification, reviewer_enabled
         FROM sessions WHERE id=?",
        [requirement],
    )
    .context("会话不存在")?;
    ensure!(session["root"] == root, "会话不属于此仓库");

    let has_pending_analysis: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE requirement=?1 AND analysis_state IS NOT NULL)
             OR EXISTS(SELECT 1 FROM native_queued_messages WHERE requirement=?1)",
        [requirement],
        |r| r.get(0),
    )?;

    let messages = rows(
        db,
        "SELECT id, role, content, attachments AS 'attachments:json',
                discussion AS 'discussion:json', target_task_id AS targetTaskId
         FROM (
             SELECT id, role,
                    CASE WHEN id=(SELECT max(id) FROM messages WHERE requirement=?1)
                         THEN content
                         ELSE substr(content, 1, ?2)
                    END AS content,
                    attachments, discussion, target_task_id
             FROM messages
             WHERE requirement=?1
             ORDER BY id DESC
             LIMIT ?3
         )
         ORDER BY id ASC",
        params![requirement, PREDICT_OLDER_MESSAGE_SQL_CAP, PREDICT_MESSAGES_LIMIT],
    )?;

    let discussion: Option<Value> = db
        .query_row(
            "SELECT discussion FROM messages
             WHERE requirement=? AND discussion IS NOT NULL
             ORDER BY id DESC LIMIT 1",
            [requirement],
            |r| r.get(0),
        )
        .optional()?
        .flatten();

    let tasks = rows(
        db,
        "WITH latest_summary AS (
             SELECT task, json_extract(event,'$.text') AS summary,
                    ROW_NUMBER() OVER (PARTITION BY task ORDER BY id DESC) AS rn
             FROM timeline
             WHERE requirement=?1 AND task IS NOT NULL AND json_extract(event,'$.kind')='summary'
         )
         SELECT t.id, t.plan_key, t.state, t.stage, t.error,
                ls.summary AS summary,
                t.definition AS 'definition:json'
         FROM tasks t
         LEFT JOIN latest_summary ls ON ls.task=t.id AND ls.rn=1
         WHERE t.requirement=?1 AND t.enabled=1
         ORDER BY t.ordinal, t.rowid",
        [requirement],
    )?;

    let verification = rows(
        db,
        "SELECT id,
                json_extract(event,'$.kind') kind,
                coalesce(json_extract(event,'$.text'), json_extract(event,'$.error')) reason,
                json_extract(event,'$.command') command,
                json_extract(event,'$.status') status,
                json_extract(event,'$.firstFailedCase') firstFailedCase
         FROM (
             SELECT id, event FROM timeline
             WHERE requirement=?1
               AND json_extract(event,'$.kind') IN ('verification','verification_decision','integration_conflict')
             ORDER BY id DESC
             LIMIT ?2
         )
         ORDER BY id ASC",
        params![requirement, PREDICT_VERIFICATION_LIMIT],
    )?;

    let review = {
        let current = super::review::current(db, &session)?;
        (!current.is_null()).then_some(current)
    };

    let server_fingerprint = compute_session_fingerprint(
        &session,
        has_pending_analysis,
        &messages,
        &tasks,
        &verification,
        review.as_ref(),
    )?;

    // Completed non-worktree sessions remain eligible for follow-up questions and new tasks.
    let terminal_or_busy = session["analyzing"] == 1
        || has_pending_analysis
        || messages.is_empty()
        || is_ineligible_session_state(session["state"].as_str());

    let lead_config = session["lead_config"]
        .as_str()
        .and_then(|raw| serde_json::from_str::<AgentConfig>(raw).ok())
        .and_then(|cfg| normalize_agent_config(cfg).ok())
        .unwrap_or_default();

    let session_for_prompt = json!({
        "goal": session["goal"],
        "state": session["state"],
        "readOnly": session["read_only"] == 1,
        "plan": session["plan"],
        "question": session["question"],
        "error": session["error"],
        "hasCandidate": session["candidate"].as_str().is_some_and(|c| !c.trim().is_empty()),
        "skipModuleVerification": session["skip_module_verification"] == 1,
        "skipFullVerification": session["skip_full_verification"] == 1,
        "reviewerEnabled": session["reviewer_enabled"] == 1,
    });

    Ok(PredictSnapshot {
        config,
        session_for_prompt,
        lead_config,
        messages,
        tasks,
        verification,
        review,
        discussion,
        eligible: !terminal_or_busy,
        server_fingerprint,
    })
}

fn check_still_fresh(
    db: &Connection,
    root: &str,
    requirement: &str,
    expected_fp: &str,
) -> Result<(bool, bool)> {
    let config = read_config_in(db)?;
    if !config.enabled {
        return Ok((false, false));
    }
    let Ok(snapshot) = load_predict_snapshot(db, root, requirement) else {
        return Ok((true, false));
    };
    Ok((
        true,
        snapshot.eligible && snapshot.server_fingerprint == expected_fp,
    ))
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

fn parse_suggestion(reply: &str) -> Option<String> {
    let candidate = strip_code_fence(reply);
    let parsed: PredictOutput = serde_json::from_str(candidate).ok()?;
    let raw = parsed.suggestion?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty()
        || collapsed.eq_ignore_ascii_case("null")
        || collapsed.eq_ignore_ascii_case("none")
        || collapsed.chars().count() > PREDICT_SUGGESTION_MAX_CHARS
    {
        return None;
    }
    Some(collapsed)
}

async fn predict_async(st: &Arc<State>, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let root = field(body, "root")?.trim().to_owned();
    ensure!(!root.is_empty(), "缺少字段 root");
    let requirement = field(body, "requirement")?.trim().to_owned();
    ensure!(!requirement.is_empty(), "缺少字段 requirement");
    let request_id = parse_optional_string(body, "requestId")?;
    let client_fingerprint = parse_optional_string(body, "fingerprint")?;

    let snapshot = {
        let st = Arc::clone(st);
        let root = root.clone();
        let requirement = requirement.clone();
        tokio::task::spawn_blocking(move || {
            st.read_snapshot(|db| load_predict_snapshot(db, &root, &requirement))
        })
        .await
        .context("读取预测上下文任务异常退出")??
    };

    let response_fingerprint = client_fingerprint.unwrap_or_else(|| snapshot.server_fingerprint.clone());
    if !snapshot.config.enabled {
        st.cancel_predict_session(&requirement);
        return Ok(json!({
            "suggestion": Value::Null,
            "fingerprint": response_fingerprint,
            "disabled": true,
        }));
    }
    if !snapshot.eligible {
        st.cancel_predict_session(&requirement);
        return Ok(json!({
            "suggestion": Value::Null,
            "fingerprint": response_fingerprint,
        }));
    }

    let predict_attempt = match request_id.as_deref() {
        Some(req_id) => format!("predict:{req_id}"),
        None => format!("predict:{}", id()),
    };
    let slot_guard = st.begin_predict(&root, &requirement, request_id);
    let cancel = slot_guard.cancellation();

    let resolve_lowest_effort = snapshot.config.model.is_none();
    let effective_config = match snapshot.config.model {
        Some(configured) => configured,
        None => AgentConfig {
            provider: snapshot.lead_config.provider,
            model: snapshot.lead_config.model,
            effort: None,
        },
    };

    let prompt_input = prompts::ComposerPredictPrompt {
        session: &snapshot.session_for_prompt,
        messages: &snapshot.messages,
        tasks: &snapshot.tasks,
        verification: &snapshot.verification,
        review: snapshot.review.as_ref(),
        discussion: snapshot.discussion.as_ref(),
    };
    let (system_prompt, prompt) =
        prompts::composer_predict_invocation_prompt(&effective_config.provider, &prompt_input);
    let schema = PREDICT_SCHEMA.as_str();

    let deadline = tokio::time::Instant::now() + PREDICT_TIMEOUT;
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let exec_st = Arc::clone(st);
    let exec_cancel = cancel.clone();
    let exec_root = root.clone();
    let exec_req = requirement.clone();
    // Keep the inner execution un-aborted on timeout/cancel so provider cleanup always finishes.
    tokio::spawn(async move {
        let options_dir = if Path::new(&exec_root).is_dir() {
            PathBuf::from(&exec_root)
        } else {
            exec_st.dir.clone()
        };
        let mut captured = Vec::new();
        let mut has_valid_usage = false;
        let res = exec_st
            .agent
            .run_composer_predict_with_events_async(
                &options_dir,
                effective_config,
                resolve_lowest_effort,
                system_prompt.as_deref(),
                &prompt,
                schema,
                PREDICT_TIMEOUT,
                &exec_cancel,
                |event| {
                    if matches!(event["kind"].as_str(), Some("usage" | "turn_status")) {
                        if event["kind"] == "usage"
                            && (event["input"].is_u64()
                                || event["cached"].is_u64()
                                || event["output"].is_u64())
                        {
                            has_valid_usage = true;
                        }
                        captured.push(event);
                    }
                },
            )
            .await;
        let should_persist = has_valid_usage
            || (!exec_cancel.is_cancelled() && res.is_ok() && !captured.is_empty());
        if should_persist {
            let persist_handle = tokio::task::spawn_blocking(move || {
                let _ = exec_st.write_silent(|db| {
                    for ev in &captured {
                        super::log(db, &exec_req, None, Some(&predict_attempt), ev)?;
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

    enum Outcome {
        Replied(String),
        Cancelled,
        TimedOut,
        Failed(anyhow::Error),
    }

    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => Outcome::Cancelled,
        _ = tokio::time::sleep_until(deadline) => {
            cancel.cancel();
            Outcome::TimedOut
        }
        res = done_rx => match res {
            Ok(Ok(reply)) => Outcome::Replied(reply),
            Ok(Err(_)) if cancel.is_cancelled() => Outcome::Cancelled,
            Ok(Err(err)) => Outcome::Failed(err),
            Err(_) => Outcome::Failed(anyhow::anyhow!("输入框预测任务异常退出")),
        },
    };

    let reply = match outcome {
        Outcome::Replied(reply) => reply,
        Outcome::Cancelled => {
            return Ok(json!({
                "suggestion": Value::Null,
                "fingerprint": response_fingerprint,
            }));
        }
        Outcome::TimedOut => {
            log::warn!(
                "输入框预测超时（{} 秒）: session={requirement}",
                PREDICT_TIMEOUT.as_secs()
            );
            return Ok(json!({
                "suggestion": Value::Null,
                "fingerprint": response_fingerprint,
            }));
        }
        Outcome::Failed(err) => {
            log::warn!("输入框预测失败: session={requirement}: {err:#}");
            return Ok(json!({
                "suggestion": Value::Null,
                "fingerprint": response_fingerprint,
            }));
        }
    };

    let suggestion = parse_suggestion(&reply);
    if suggestion.is_none() || cancel.is_cancelled() {
        return Ok(json!({
            "suggestion": Value::Null,
            "fingerprint": response_fingerprint,
        }));
    }

    let (enabled, fresh) = {
        let st = Arc::clone(st);
        let root = root.clone();
        let requirement = requirement.clone();
        let expected_fp = snapshot.server_fingerprint;
        tokio::task::spawn_blocking(move || {
            st.read_snapshot(|db| check_still_fresh(db, &root, &requirement, &expected_fp))
        })
        .await
        .context("校验预测结果新鲜度任务异常退出")??
    };
    if !enabled {
        return Ok(json!({
            "suggestion": Value::Null,
            "fingerprint": response_fingerprint,
            "disabled": true,
        }));
    }
    if !fresh || cancel.is_cancelled() {
        return Ok(json!({
            "suggestion": Value::Null,
            "fingerprint": response_fingerprint,
        }));
    }

    drop(slot_guard);
    Ok(json!({
        "suggestion": suggestion,
        "fingerprint": response_fingerprint,
    }))
}

pub(crate) async fn request_async(st: &Arc<State>, route: &str, body: &Value) -> Result<Value> {
    match route {
        CONFIG_ROUTE => {
            let st = Arc::clone(st);
            tokio::task::spawn_blocking(move || config_sync(&st))
                .await
                .context("读取预测配置任务异常退出")?
        }
        CONFIGURE_ROUTE => {
            let st = Arc::clone(st);
            let body = body.clone();
            tokio::task::spawn_blocking(move || configure_sync(&st, &body))
                .await
                .context("保存预测配置任务异常退出")?
        }
        PREDICT_ROUTE => predict_async(st, body).await,
        CANCEL_ROUTE => cancel_sync(st, body),
        _ => bail!("不支持的预测路由 {route}"),
    }
}

pub(crate) fn request(st: &Arc<State>, route: &str, body: &Value) -> Result<Value> {
    match route {
        CONFIG_ROUTE => config_sync(st),
        CONFIGURE_ROUTE => configure_sync(st, body),
        CANCEL_ROUTE => cancel_sync(st, body),
        PREDICT_ROUTE => process::runtime()?.block_on(predict_async(st, body)),
        _ => bail!("不支持的预测路由 {route}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[tokio::test]
    async fn predict_resolves_lowest_effort_only_when_following_lead_model() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let captured = Arc::new(Mutex::new(Vec::<(Option<String>, Option<String>)>::new()));
        let seen = Arc::clone(&captured);

        let mut st = State::open(&tmp.path().join("state"))?;
        let runner = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        runner.mock_models = Some(json!([{
            "model": "fixture-predict",
            "displayName": "Predict",
            "hidden": false,
            "isDefault": true,
            "defaultReasoningEffort": "medium",
            "inputModalities": ["text"],
            "supportedReasoningEfforts": [
                { "reasoningEffort": "low", "description": "Low" },
                { "reasoningEffort": "medium", "description": "Medium" },
                { "reasoningEffort": "high", "description": "High" }
            ]
        }]));
        runner.mock = Some(Box::new(move |config, _args, _cancel| {
            seen.lock()
                .expect("captured predict config lock poisoned")
                .push((config.model.clone(), config.effort.clone()));
            Ok(json!({ "suggestion": "继续检查" }).to_string())
        }));

        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES(?1)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, branch, base, lead_config)
                 VALUES('s1', ?1, '测试', 'main', 'main', ?2)",
                params![
                    &root,
                    json!({
                        "provider": "codex",
                        "model": "fixture-predict",
                        "effort": "high"
                    })
                    .to_string(),
                ],
            )?;
            db.execute(
                "INSERT INTO messages(id, requirement, role, content)
                 VALUES(1, 's1', 'user', '请检查改动')",
                [],
            )?;
            Ok(())
        })?;

        let follow = request_async(
            &st,
            PREDICT_ROUTE,
            &json!({ "root": &root, "requirement": "s1" }),
        )
        .await?;
        assert_eq!(follow["suggestion"], "继续检查");

        request_async(
            &st,
            CONFIGURE_ROUTE,
            &json!({
                "enabled": true,
                "model": {
                    "provider": "codex",
                    "model": "fixture-predict",
                    "effort": null
                }
            }),
        )
        .await?;
        let explicit_default = request_async(
            &st,
            PREDICT_ROUTE,
            &json!({ "root": &root, "requirement": "s1" }),
        )
        .await?;
        assert_eq!(explicit_default["suggestion"], "继续检查");

        request_async(
            &st,
            CONFIGURE_ROUTE,
            &json!({
                "enabled": true,
                "model": {
                    "provider": "codex",
                    "model": "fixture-predict",
                    "effort": "high"
                }
            }),
        )
        .await?;
        let explicit_high = request_async(
            &st,
            PREDICT_ROUTE,
            &json!({ "root": &root, "requirement": "s1" }),
        )
        .await?;
        assert_eq!(explicit_high["suggestion"], "继续检查");

        let seen = captured
            .lock()
            .expect("captured predict config lock poisoned")
            .clone();
        assert_eq!(
            seen,
            vec![
                (Some("fixture-predict".to_owned()), Some("low".to_owned())),
                (Some("fixture-predict".to_owned()), None),
                (Some("fixture-predict".to_owned()), Some("high".to_owned())),
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn predict_allows_completed_non_worktree_sessions_and_tracks_mode_changes() -> Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let captured_prompts = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&captured_prompts);

        let mut st = State::open(&tmp.path().join("state"))?;
        let runner = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        runner.mock_models = Some(json!([{
            "model": "fixture-predict",
            "displayName": "Predict",
            "hidden": false,
            "isDefault": true,
            "defaultReasoningEffort": "medium",
            "inputModalities": ["text"],
            "supportedReasoningEfforts": [
                { "reasoningEffort": "low", "description": "Low" }
            ]
        }]));
        runner.mock = Some(Box::new(move |_config, args, _cancel| {
            seen.lock()
                .expect("captured predict prompt lock poisoned")
                .push(args.prompt.to_owned());
            Ok(json!({ "suggestion": "继续追问改动细节" }).to_string())
        }));

        let task_def = json!({
            "key": "patch",
            "title": "原地修改",
            "delivery": "原地修改配置",
            "dependsOn": [],
            "paths": ["app.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "direct"
        });
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES(?1)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, branch, base, read_only)
                 VALUES('s_done', ?1, '测试完成态', 'completed', 'main', 'base', 0)",
                [&root],
            )?;
            db.execute(
                "INSERT INTO messages(requirement, role, content)
                 VALUES('s_done', 'user', '请直接改 app.txt'),
                       ('s_done', 'lead', '已派发直改任务')",
                [],
            )?;
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, stage)
                 VALUES('t_patch', 's_done', 'patch', ?1, 0, 'artifact_ready', '已完成')",
                [task_def.to_string()],
            )?;
            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event)
                 VALUES('s_done', 't_patch', 'att-1', 1, ?1)",
                [json!({"kind": "summary", "text": "已原地更新 app.txt"}).to_string()],
            )?;
            Ok(())
        })?;

        let completed_snap = st.read_snapshot(|db| load_predict_snapshot(db, &root, "s_done"))?;
        assert!(completed_snap.eligible);
        assert_eq!(completed_snap.session_for_prompt["state"], "completed");
        assert_eq!(completed_snap.session_for_prompt["hasCandidate"], false);
        assert_eq!(completed_snap.tasks.len(), 1);
        assert_eq!(completed_snap.tasks[0]["summary"], "已原地更新 app.txt");
        assert_eq!(completed_snap.tasks[0]["definition"]["workspace"], "direct");

        let reply = request_async(
            &st,
            PREDICT_ROUTE,
            &json!({ "root": &root, "requirement": "s_done" }),
        )
        .await?;
        assert_eq!(reply["suggestion"], "继续追问改动细节");
        {
            let prompts = captured_prompts
                .lock()
                .expect("captured predict prompt lock poisoned");
            assert_eq!(prompts.len(), 1);
            assert!(prompts[0].contains("\"state\":\"completed\""));
            assert!(prompts[0].contains("已原地更新 app.txt"));
        }

        st.write_silent(|db| {
            db.execute("UPDATE sessions SET read_only=1 WHERE id='s_done'", [])?;
            Ok(())
        })?;
        let native_snap = st.read_snapshot(|db| load_predict_snapshot(db, &root, "s_done"))?;
        assert!(native_snap.eligible);
        assert_ne!(
            completed_snap.server_fingerprint,
            native_snap.server_fingerprint
        );

        for terminal in ["merged", "applied"] {
            st.write_silent(|db| {
                db.execute(
                    "UPDATE sessions SET state=?1, candidate='sha-1' WHERE id='s_done'",
                    [terminal],
                )?;
                Ok(())
            })?;
            let snap = st.read_snapshot(|db| load_predict_snapshot(db, &root, "s_done"))?;
            assert!(!snap.eligible, "{terminal} must be ineligible");
            let skipped = request_async(
                &st,
                PREDICT_ROUTE,
                &json!({ "root": &root, "requirement": "s_done" }),
            )
            .await?;
            assert!(skipped["suggestion"].is_null());
        }
        assert_eq!(
            captured_prompts
                .lock()
                .expect("captured predict prompt lock poisoned")
                .len(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn predict_meters_usage_on_success_failure_and_cancel_without_poisoning_empty_cancels()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let seq = Arc::new(Mutex::new(0_usize));
        let seq_seen = Arc::clone(&seq);

        let mut st = State::open(&tmp.path().join("state"))?;
        let runner = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        runner.mock_models = Some(json!([{
            "model": "fixture-predict",
            "displayName": "Predict",
            "hidden": false,
            "isDefault": true,
            "defaultReasoningEffort": "low",
            "inputModalities": ["text"],
            "supportedReasoningEfforts": [
                { "reasoningEffort": "low", "description": "Low" }
            ]
        }]));
        runner.mock_session = Some(Box::new(move |_config, _args, _, _, _, cancel, emit| {
            let call_no = {
                let mut guard = seq_seen.lock().expect("seq lock poisoned");
                *guard += 1;
                *guard
            };
            match call_no {
                1 => {
                    emit(json!({
                        "kind": "usage",
                        "input": 1_200,
                        "cached": 900,
                        "output": 40
                    }));
                    emit(json!({
                        "kind": "turn_status",
                        "thread": "th-pred-1",
                        "turnId": "turn-pred-1",
                        "status": "completed"
                    }));
                    Ok(json!({ "suggestion": "运行验证" }).to_string())
                }
                2 => {
                    emit(json!({
                        "kind": "usage_partial",
                        "input": 800,
                        "cached": null,
                        "output": 20
                    }));
                    emit(json!({
                        "kind": "turn_status",
                        "thread": "th-pred-2",
                        "turnId": "turn-pred-2",
                        "status": "failed"
                    }));
                    Err(anyhow::anyhow!("模拟预测调用失败"))
                }
                _ => {
                    cancel.cancel();
                    emit(json!({
                        "kind": "turn_status",
                        "thread": "th-pred-3",
                        "turnId": "turn-pred-3",
                        "status": "interrupted"
                    }));
                    Err(anyhow::anyhow!("已停止"))
                }
            }
        }));

        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES(?1)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, branch, base, lead_config)
                 VALUES('s_pred_meter', ?1, '测试预测计量', 'main', 'main', ?2)",
                params![
                    &root,
                    json!({
                        "provider": "codex",
                        "model": "fixture-predict",
                        "effort": "low"
                    })
                    .to_string(),
                ],
            )?;
            db.execute(
                "INSERT INTO messages(id, requirement, role, content)
                 VALUES(1, 's_pred_meter', 'user', '测试消息')",
                [],
            )?;
            Ok(())
        })?;

        let ok_res = request_async(
            &st,
            PREDICT_ROUTE,
            &json!({ "root": &root, "requirement": "s_pred_meter", "requestId": "req-ok" }),
        )
        .await?;
        assert_eq!(ok_res["suggestion"], "运行验证");

        let fail_res = request_async(
            &st,
            PREDICT_ROUTE,
            &json!({ "root": &root, "requirement": "s_pred_meter", "requestId": "req-fail" }),
        )
        .await?;
        assert!(fail_res["suggestion"].is_null());

        let cancel_res = request_async(
            &st,
            PREDICT_ROUTE,
            &json!({ "root": &root, "requirement": "s_pred_meter", "requestId": "req-empty-cancel" }),
        )
        .await?;
        assert!(cancel_res["suggestion"].is_null());

        let retro = crate::retro::request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s_pred_meter"}),
        )?;
        assert_eq!(retro["metrics"]["leadMs"], 0);
        assert_eq!(retro["spans"].as_array().unwrap().len(), 0);

        let summary = &retro["metrics"]["tokens"]["breakdown"]["summary"];
        assert_eq!(summary["records"], 2);
        assert_eq!(summary["input"], 2_000);
        assert_eq!(summary["output"], 60);
        assert_eq!(summary["total"], 2_060);
        assert!(summary["cached"].is_null());
        assert!(summary["cacheHitRate"].is_null());
        assert_eq!(summary["knownCached"], 900);
        assert_eq!(summary["cachedRecords"], 1);
        assert_eq!(summary["pairedCacheHitRate"], 0.75);

        let by_role = retro["metrics"]["tokens"]["breakdown"]["byRole"]
            .as_array()
            .unwrap();
        assert_eq!(by_role.len(), 1);
        assert_eq!(by_role[0]["role"], "predict");

        let by_attempt = retro["metrics"]["tokens"]["breakdown"]["byAttempt"]
            .as_array()
            .unwrap();
        assert_eq!(by_attempt.len(), 2);
        assert_eq!(by_attempt[0]["attempt"], "predict:req-fail");
        assert_eq!(by_attempt[1]["attempt"], "predict:req-ok");
        Ok(())
    }
}
