//! Coordinator, discussion, composer-prediction, capsule extraction, and ACP prompt builders.

use super::{
    context,
    rules::{
        COMPOSER_PREDICT_PREFIX, COORDINATOR_BOARD_ESCALATION_NOTICE, COORDINATOR_CANDIDATE_RULES,
        COORDINATOR_CANVAS_ORCHESTRATION_RULES, COORDINATOR_CANVAS_RULES,
        COORDINATOR_GRILL_DISCUSSION_PROTOCOL, COORDINATOR_GRILL_PLAN,
        COORDINATOR_HISTORY_RULES,
        COORDINATOR_INCREMENTAL_NOTICE, COORDINATOR_INTERVENTION_RULES,
        COORDINATOR_MEMORY_DISTILL_RULES, COORDINATOR_MEMORY_RULES,
        COORDINATOR_NORMAL_RULES, COORDINATOR_PLAN_FROM_DISCUSSION_NOTICE,
        COORDINATOR_RECALL_RULES, COORDINATOR_REVIEW_MODE_NOTICE, COORDINATOR_ROUTE_RULES,
        COORDINATOR_SLIM_RESUME_HEADER, COORDINATOR_STATIC_PREFIX, COORDINATOR_TARGET_TASK_RULES,
        COORDINATOR_TASK_RULES, COORDINATOR_TEST_RULES, DATA_BOUNDARY,
        PREDICT_DISCUSSION_MAX_CHARS, PREDICT_ERROR_MAX_CHARS, PREDICT_GOAL_MAX_CHARS,
        PREDICT_LATEST_MESSAGE_MAX_CHARS, PREDICT_MESSAGE_MAX_CHARS,
        PREDICT_MESSAGES_TOTAL_CHARS, PREDICT_PLAN_MAX_CHARS,
        PREDICT_REVIEW_FINDING_TITLE_MAX_CHARS, PREDICT_REVIEW_FINDINGS_MAX_ITEMS,
        PREDICT_REVIEW_SUMMARY_MAX_CHARS, PREDICT_TASKS_TOTAL_CHARS,
        PREDICT_VERIFICATION_ITEM_MAX_CHARS, PREDICT_VERIFICATION_TOTAL_CHARS, READ_ONLY_RULES,
        READ_ONLY_VERIFICATION,
    },
    truncate::{
        PromptSections, SkillReference, append_skills, budget_definition, budget_discussion,
        budget_history, budget_plan, budget_question, budget_task, budget_tasks, cap_field,
        escape_prompt_tags, is_non_user_message, truncate_chars_counted,
        truncate_head_tail_counted, truncate_verification_log, truncate_verification_logs,
    },
};
use serde_json::{Map, Value, json};
use std::{collections::HashSet, fmt::Write as _};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CoordinatorMode {
    #[default]
    Normal,
    ReviewFindings,
    PlanFromDiscussion,
    BoardEscalation,
}

#[derive(Debug, Clone)]
pub(crate) struct CoordinatorPrompt<'a> {
    pub mode: CoordinatorMode,
    pub grill_active: bool,
    pub session_task_skills: &'a [String],
    pub skills: &'a [SkillReference],
    pub handoff_section: &'a str,
    pub context: &'a Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoordinatorScene {
    Discussion,
    Planning,
    TargetTask,
    ReviewFindings,
    PlanFromDiscussion,
    Grill,
    CandidateDelivery,
    Full,
    BoardEscalation,
}

impl CoordinatorScene {
    pub(crate) fn allows_tasks(self) -> bool {
        !matches!(
            self,
            Self::Discussion | Self::TargetTask | Self::CandidateDelivery
        )
    }

    pub(crate) fn allows_board_posts(self) -> bool {
        self.allows_tasks()
    }

    pub(crate) fn allows_verification(self) -> bool {
        self.allows_tasks() || self == Self::TargetTask
    }
}

impl CoordinatorPrompt<'_> {
    pub(crate) fn scene(&self) -> CoordinatorScene {
        use CoordinatorScene::*;
        match self.mode {
            CoordinatorMode::ReviewFindings => return ReviewFindings,
            CoordinatorMode::PlanFromDiscussion => return PlanFromDiscussion,
            CoordinatorMode::BoardEscalation => return BoardEscalation,
            CoordinatorMode::Normal => {}
        }
        if self.context["targetTask"]["id"].is_string() {
            return TargetTask;
        }
        if self.grill_active {
            return Grill;
        }

        let session = &self.context["session"];
        let current = self.context["messages"].as_array().and_then(|m| m.last());
        // Only standalone requests can narrow a normal turn. Mixed requests may still dispatch.
        if let Some(message) = current
            && message["role"] == "user"
            && (message["attachments"].is_null()
                || message["attachments"].as_array().is_some_and(Vec::is_empty))
            && session["question"].is_null()
            && session["plan"].is_null()
            && let Some(text) = message["content"].as_str()
        {
            if matches!(text.trim(), "$review" | "只讨论" | "只讨论，不派工") {
                return Discussion;
            }
            if self.has_candidate()
                && crate::repo::validate_merge_request(text, session, session).is_ok()
            {
                return CandidateDelivery;
            }
        }
        if session.get("candidate").is_some_and(Value::is_null) {
            Planning
        } else {
            Full
        }
    }

    fn has_candidate(&self) -> bool {
        self.context["session"]["candidate"]
            .as_str()
            .is_some_and(|candidate| !candidate.trim().is_empty())
    }

    pub(crate) fn has_history(&self) -> bool {
        !self.context["tasks"].as_array().is_some_and(Vec::is_empty)
            || self.context["omittedTasks"].as_u64().is_some_and(|n| n > 0)
    }

    pub(crate) fn routable_tasks(&self, scene: CoordinatorScene) -> &[Value] {
        match (scene, &self.context["tasks"]) {
            (
                CoordinatorScene::Planning
                | CoordinatorScene::Full
                | CoordinatorScene::BoardEscalation,
                Value::Array(tasks),
            ) => tasks,
            _ => &[],
        }
    }

    pub(crate) fn decision_options(
        &self,
        scene: CoordinatorScene,
    ) -> (Vec<&'static str>, Option<Vec<Value>>) {
        use CoordinatorScene::*;
        let mut intents = match scene {
            Discussion => vec!["reply", "clarify"],
            TargetTask => vec!["reply", "clarify", "execute", "intervene"],
            CandidateDelivery => vec!["reply", "clarify", "merge"],
            Grill | PlanFromDiscussion => vec!["reply", "clarify", "plan"],
            BoardEscalation => vec!["noop", "reply", "clarify", "plan", "execute"],
            ReviewFindings | Planning => vec!["reply", "clarify", "plan", "execute"],
            Full => vec!["reply", "clarify", "plan", "execute", "merge"],
        };
        let tasks = self.routable_tasks(scene);
        if tasks.is_empty() {
            return (intents, None);
        }
        intents.extend(["intervene", "supplement"]);
        if scene != BoardEscalation {
            intents.push("clarifyTarget");
        }
        let mut ids = vec![Value::Null];
        ids.extend(
            tasks
                .iter()
                .filter_map(|task| task["id"].as_str().map(Value::from)),
        );
        (intents, Some(ids))
    }

    pub(crate) fn task_skills(&self, scene: CoordinatorScene) -> &[String] {
        if scene.allows_tasks()
            && !matches!(
                scene,
                CoordinatorScene::ReviewFindings | CoordinatorScene::BoardEscalation
            )
        {
            self.session_task_skills
        } else {
            &[]
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ReviewRepairPrompt<'a> {
    pub original_plan: &'a Value,
    pub dependencies: &'a [Value],
    pub conflicts: &'a str,
}

#[derive(Debug, Clone)]
pub(crate) struct ComposerPredictPrompt<'a> {
    pub session: &'a Value,
    pub messages: &'a [Value],
    pub tasks: &'a [Value],
    pub verification: &'a [Value],
    pub review: Option<&'a Value>,
    pub discussion: Option<&'a Value>,
}

fn append_coordinator_skills(
    prefix_and_skills: &mut String,
    task_skills: &[String],
    skills: &[SkillReference],
    allow_review: bool,
) -> String {
    if !task_skills.is_empty() {
        let _ = write!(
            prefix_and_skills,
            "\n用户显式指定的可用任务技能：{}。摘要仅供拆分任务，task.skills 只填适用的名称，否则填 []。",
            task_skills.join(", ")
        );
        if task_skills.iter().any(|name| name == "simplify") {
            prefix_and_skills
                .push_str("用户要求 $simplify 时，将简化工作安排为隔离工作区子任务并产出候选。");
        }
    }

    let mut rules = format!(
        "- 范围：{READ_ONLY_RULES}不得直接执行子任务。遵守本轮的意图、讨论和派工规则。\n- 输出格式：严格按 JSON Schema 返回 Decision，title 用简短中文，message 用中文 Markdown。仅澄清时填 question，提供 2 到 8 个非空选项，其余填 null。\
         保持 options 原始顺序。推荐时 recommendedIndex 填从 0 开始的整数索引，recommendation 写明推荐 options[recommendedIndex] 的具体理由。无推荐时 recommendedIndex 和 recommendation 均填 null。\n- 验证禁令：{READ_ONLY_VERIFICATION}"
    );
    if allow_review
        && skills
            .iter()
            .any(|s| s.name == "review" && !s.body.trim().is_empty())
    {
        rules.push_str("\n- $review：用户未指定范围且主工作区干净、session.candidate 非空时，审查 `git diff <session.base> <session.candidate> --`。独立审查返回 intent=\"reply\"，message 写完整 Markdown 报告，不增撤任务。");
    }
    append_skills(prefix_and_skills, skills, &rules)
}

fn coordinator_rule_sections(
    input: &CoordinatorPrompt<'_>,
    incremental: bool,
) -> (String, String) {
    use CoordinatorScene::*;
    let scene = input.scene();
    let mode_rules = match scene {
        Discussion => "仅讨论或审查，返回 reply，关键歧义返回 clarify。不得派工或交付。",
        TargetTask => COORDINATOR_TARGET_TASK_RULES,
        ReviewFindings => COORDINATOR_REVIEW_MODE_NOTICE,
        PlanFromDiscussion => COORDINATOR_PLAN_FROM_DISCUSSION_NOTICE,
        BoardEscalation => COORDINATOR_BOARD_ESCALATION_NOTICE,
        Grill => COORDINATOR_GRILL_DISCUSSION_PROTOCOL,
        CandidateDelivery => {
            "仅当用户明确要求合并当前就绪候选到目标分支且无待确认计划时返回 merge，否则 reply 或 clarify。不得派工。"
        }
        Planning | Full => COORDINATOR_NORMAL_RULES,
    };

    let mut prefix_and_skills = format!("{COORDINATOR_STATIC_PREFIX}\n{mode_rules}");
    if scene == Grill {
        prefix_and_skills.push_str(COORDINATOR_GRILL_PLAN);
    }
    let show_route_rules = scene != BoardEscalation && !input.routable_tasks(scene).is_empty();
    if show_route_rules {
        prefix_and_skills.push_str(COORDINATOR_ROUTE_RULES);
    }
    if scene == TargetTask || show_route_rules {
        prefix_and_skills.push_str(COORDINATOR_INTERVENTION_RULES);
    }
    if scene.allows_verification() {
        prefix_and_skills.push('\n');
        prefix_and_skills.push_str(COORDINATOR_TEST_RULES);
    }
    if scene.allows_tasks() {
        prefix_and_skills.push('\n');
        prefix_and_skills.push_str(COORDINATOR_TASK_RULES);
        if input.has_history() {
            prefix_and_skills.push('\n');
            prefix_and_skills.push_str(COORDINATOR_HISTORY_RULES);
        }
    }
    if scene == Full && input.has_candidate() {
        prefix_and_skills.push('\n');
        prefix_and_skills.push_str(COORDINATOR_CANDIDATE_RULES);
    }
    if scene != CandidateDelivery {
        prefix_and_skills.push('\n');
        prefix_and_skills.push_str(COORDINATOR_MEMORY_RULES);
        if scene.allows_board_posts() {
            prefix_and_skills.push('\n');
            prefix_and_skills.push_str(COORDINATOR_MEMORY_DISTILL_RULES);
        }
        prefix_and_skills.push('\n');
        prefix_and_skills.push_str(COORDINATOR_RECALL_RULES);
        prefix_and_skills.push('\n');
        prefix_and_skills.push_str(COORDINATOR_CANVAS_RULES);
        if scene.allows_tasks() {
            prefix_and_skills.push('\n');
            prefix_and_skills.push_str(COORDINATOR_CANVAS_ORCHESTRATION_RULES);
        }
    }

    if incremental {
        prefix_and_skills.push_str(COORDINATOR_INCREMENTAL_NOTICE);
    }
    let host_constraints = append_coordinator_skills(
        &mut prefix_and_skills,
        input.task_skills(scene),
        input.skills,
        matches!(scene, Discussion | Planning | Full),
    );
    (prefix_and_skills, host_constraints)
}

pub(crate) fn coordinator_system_digest(input: &CoordinatorPrompt<'_>) -> String {
    let (prefix_and_skills, host_constraints) = coordinator_rule_sections(input, false);
    crate::state::json_hash(&[prefix_and_skills.as_str(), host_constraints.as_str()])
        .expect("coordinator rule sections are serializable")
}

fn coordinator_slim_resume_prefix() -> String {
    format!(
        "{COORDINATOR_SLIM_RESUME_HEADER}{COORDINATOR_INCREMENTAL_NOTICE}\n{DATA_BOUNDARY}\n\
         - 范围：{READ_ONLY_RULES}不得直接执行子任务。\n\
         - 输出格式：严格按本线程已确认的 Decision JSON Schema 输出纯 JSON 对象，不加说明或代码围栏，字符串中的双引号、反斜杠和换行须转义。\n\
         - 验证禁令：{READ_ONLY_VERIFICATION}"
    )
}

pub(super) fn coordinator_sections(
    input: &CoordinatorPrompt<'_>,
    model: &context::ModelContext,
) -> PromptSections {
    let (prefix_and_skills, host_constraints) = if model.slim_resume {
        (coordinator_slim_resume_prefix(), String::new())
    } else {
        coordinator_rule_sections(input, model.payload["incremental"] == true)
    };

    let mut user = String::new();
    let has_handoff = !model.handoff.is_empty();
    if has_handoff {
        user.push_str(&model.handoff);
        user.push('\n');
    }
    let _ = write!(user, "{}", model.payload);

    PromptSections {
        prefix_and_skills,
        host_constraints,
        user,
        has_handoff,
    }
}

impl context::ModelContext {
    #[must_use]
    pub(crate) fn invocation_prompt(
        &self,
        provider: &str,
        input: &CoordinatorPrompt<'_>,
    ) -> (Option<String>, String, Value) {
        let sections = coordinator_sections(input, self);
        let prefix = sections.prefix_and_skills.len();
        let constraints = sections.host_constraints.len();
        let (system, prompt) = sections.into_invocation(provider);
        let total = system.as_ref().map_or(0, String::len) + prompt.len();
        let bytes = json!({
            "prefixAndSkills":prefix,
            "hostConstraints":constraints,
            "contextAndHandoff":total - prefix - constraints
        });
        (system, prompt, bytes)
    }
}

/// Builds the coordinator correction prompt for schedule dependency conflicts.
#[must_use]
pub(crate) fn review_repair_prompt(input: &ReviewRepairPrompt<'_>) -> String {
    let cancelled: HashSet<_> = input.original_plan["cancelTasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut removed = Vec::new();
    let mut downstream = Vec::new();
    for task in input.dependencies {
        if task["downstream"] == 1 {
            let mut item = task.clone();
            budget_task(&mut item, 1_200);
            downstream.push(item);
        } else if task["id"].as_str().is_some_and(|id| cancelled.contains(id)) {
            removed.push(&task["plan_key"]);
        }
    }
    let mut tasks = input.original_plan["tasks"].clone();
    if let Some(items) = tasks.as_array_mut() {
        for item in items {
            budget_definition(item, 400);
        }
    }
    let (conflicts, _) = truncate_chars_counted(input.conflicts, 1_200);
    let data = json!({
        "intent": input.original_plan["intent"], "conflicts": conflicts,
        "removedKeys": removed, "tasks": tasks, "downstream": downstream
    });
    format!(
        "{COORDINATOR_STATIC_PREFIX}修正本次派工计划的依赖冲突。保留 removedKeys 的撤回和 tasks 的新增。只为 downstream 中每项返回一次完整替换定义，沿用 plan_key，修正 dependsOn，保留无关依赖。前置产物改变时用新会话，reuseAttempt 填 null，reusePaths 填 []。message 说明修正后的计划或派发结果，intent 为 plan 时仍需用户确认。按 JSON Schema 输出，不要执行任务。{READ_ONLY_RULES}{READ_ONLY_VERIFICATION}\n{DATA_BOUNDARY}\n{}",
        escape_prompt_tags(&data.to_string())
    )
}

fn predict_attachment_summary(attachments: &Value) -> Option<String> {
    let names: Vec<&str> = attachments
        .as_array()?
        .iter()
        .filter_map(|item| {
            item["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .take(6)
        .collect();
    (!names.is_empty()).then(|| format!("附件：{}", names.join("、")))
}

fn budget_predict_review(review: &Value) -> Value {
    let mut out = Map::new();
    if let Some(status) = review.get("status").and_then(Value::as_str) {
        out.insert("status".into(), json!(status));
    }
    if let Some(summary) = review
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (capped, _) = truncate_head_tail_counted(summary, PREDICT_REVIEW_SUMMARY_MAX_CHARS);
        out.insert("summary".into(), json!(capped));
    }
    if let Some(error) = review
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (capped, _) = truncate_head_tail_counted(error, PREDICT_REVIEW_SUMMARY_MAX_CHARS);
        out.insert("error".into(), json!(capped));
    }
    if let Some(status) = review
        .get("submission")
        .and_then(|s| s.get("status"))
        .and_then(Value::as_str)
    {
        out.insert("submissionStatus".into(), json!(status));
    }
    if let Some(findings) = review.get("findings").and_then(Value::as_array)
        && !findings.is_empty()
    {
        out.insert("totalFindings".into(), json!(findings.len()));
        let compact: Vec<Value> = findings
            .iter()
            .take(PREDICT_REVIEW_FINDINGS_MAX_ITEMS)
            .map(|item| {
                let mut entry = Map::new();
                if let Some(priority) = item.get("priority").and_then(Value::as_str) {
                    entry.insert("priority".into(), json!(priority));
                }
                if let Some(title) = item.get("title").and_then(Value::as_str) {
                    let (capped, _) =
                        truncate_chars_counted(title.trim(), PREDICT_REVIEW_FINDING_TITLE_MAX_CHARS);
                    entry.insert("title".into(), json!(capped));
                }
                if let Some(path) = item.get("path").and_then(Value::as_str) {
                    entry.insert("path".into(), json!(path));
                }
                Value::Object(entry)
            })
            .collect();
        out.insert("findings".into(), Value::Array(compact));
    }
    Value::Object(out)
}

fn budget_composer_predict_context(input: &ComposerPredictPrompt<'_>) -> Value {
    let previous_discussion = input.discussion.unwrap_or(&Value::Null);
    let mut session = input.session.clone();
    if session.is_object() {
        cap_field(&mut session, "goal", PREDICT_GOAL_MAX_CHARS);
        if let Some(Value::String(error)) = session.get_mut("error") {
            *error = truncate_verification_log(error, PREDICT_ERROR_MAX_CHARS);
        }
        if let Some(question) = session.get_mut("question") {
            budget_question(question);
        }
        if let Some(plan) = session.get_mut("plan") {
            if let Some(raw) = plan.as_str()
                && let Ok(parsed) = serde_json::from_str::<Value>(raw)
            {
                *plan = parsed;
            }
            if plan.is_object() {
                budget_plan(plan, previous_discussion, PREDICT_DISCUSSION_MAX_CHARS);
                budget_tasks(plan, &Value::Null, PREDICT_PLAN_MAX_CHARS, |_| true);
            } else {
                cap_field(&mut session, "plan", PREDICT_PLAN_MAX_CHARS);
            }
        }
    }

    let mut messages: Vec<Value> = input
        .messages
        .iter()
        .map(|msg| {
            let mut item = Map::new();
            item.insert("role".into(), msg["role"].clone());
            let raw_content = msg["content"].as_str().unwrap_or("");
            let content = if raw_content.trim().is_empty() {
                predict_attachment_summary(&msg["attachments"]).unwrap_or_default()
            } else {
                raw_content.to_owned()
            };
            item.insert("content".into(), Value::String(content));
            if let Some(target) = msg.get("targetTaskId").filter(|v| !v.is_null()) {
                item.insert("targetTaskId".into(), target.clone());
            }
            Value::Object(item)
        })
        .collect();
    let latest_lead = messages.iter().rposition(is_non_user_message);
    budget_history(
        &mut messages,
        None,
        latest_lead,
        PREDICT_MESSAGE_MAX_CHARS,
        PREDICT_LATEST_MESSAGE_MAX_CHARS,
        PREDICT_MESSAGES_TOTAL_CHARS,
    );

    let mut payload = json!({
        "session": session,
        "messages": messages,
    });

    if let Some(discussion) = input.discussion
        && discussion.is_object()
    {
        let mut budgeted = discussion.clone();
        budget_discussion(&mut budgeted, PREDICT_DISCUSSION_MAX_CHARS);
        payload["discussion"] = budgeted;
    }

    if !input.tasks.is_empty() {
        let compact_tasks: Vec<Value> = input
            .tasks
            .iter()
            .map(|task| {
                let mut item = Map::new();
                for key in ["plan_key", "state", "stage", "error", "summary"] {
                    if let Some(val) = task.get(key).filter(|v| !v.is_null()) {
                        item.insert(key.into(), val.clone());
                    }
                }
                if let Some(def) = task.get("definition").and_then(Value::as_object) {
                    let mut compact_def = Map::new();
                    for key in ["title", "delivery", "workspace", "canvasSlug"] {
                        if let Some(val) = def.get(key).filter(|v| !v.is_null()) {
                            compact_def.insert(key.into(), val.clone());
                        }
                    }
                    if !compact_def.is_empty() {
                        item.insert("definition".into(), Value::Object(compact_def));
                    }
                }
                Value::Object(item)
            })
            .collect();
        payload["tasks"] = Value::Array(compact_tasks);
        budget_tasks(&mut payload, &Value::Null, PREDICT_TASKS_TOTAL_CHARS, |_| true);
    }

    if !input.verification.is_empty() {
        let verification = truncate_verification_logs(
            input.verification,
            PREDICT_VERIFICATION_ITEM_MAX_CHARS,
            PREDICT_VERIFICATION_TOTAL_CHARS,
        );
        if !verification.is_empty() {
            payload["verification"] = Value::Array(verification);
        }
    }

    if let Some(review) = input.review
        && review.is_object()
    {
        let compact = budget_predict_review(review);
        if compact.as_object().is_some_and(|obj| !obj.is_empty()) {
            payload["review"] = compact;
        }
    }

    payload
}

/// Builds the budgeted composer-prediction prompt, split for providers with system prompts.
#[must_use]
pub(crate) fn composer_predict_invocation_prompt(
    provider: &str,
    input: &ComposerPredictPrompt<'_>,
) -> (Option<String>, String) {
    let mut prefix_and_skills = COMPOSER_PREDICT_PREFIX.to_owned();
    let rules = format!(
        "- 范围与只读约束：{READ_ONLY_RULES}\n- 验证禁令：{READ_ONLY_VERIFICATION}\n- 输出格式：严格按 JSON Schema 返回对象，只包含 suggestion 字段。"
    );
    let host_constraints = append_skills(&mut prefix_and_skills, &[], &rules);
    let user = budget_composer_predict_context(input).to_string();
    PromptSections {
        prefix_and_skills,
        host_constraints,
        user,
        has_handoff: false,
    }
    .into_invocation(provider)
}

/// Builds the warm-thread structured handoff capsule extraction prompt sent before 75% rebuild.
#[must_use]
pub(crate) fn session_capsule_extract_prompt(
    watermarks: crate::repo::capsule::CapsuleWatermarks,
    native: bool,
) -> String {
    let role_hint = if native {
        "当前为原生对话会话，请提炼本线程迄今已讨论的目标、已确认结论、硬性约束、已验证事实、验收状态、已排查错误路径/踩坑、已完成进展与待办事项。"
    } else {
        "当前为仓库协调员会话，请提炼本线程迄今的目标、已确认决策、硬性约束与契约、已验证事实、验收条件与验证状态、已排查错误路径或阻塞、已完成进展以及待办事项。"
    };
    format!(
        "当前会话上下文即将达到重建阈值，系统将在新线程中接续对话。\n\
         {role_hint}\n\
         要求：\n\
         - 仅基于当前线程已有上下文提炼，不要调用任何工具、命令、MCP、插件、联网搜索或读取/修改工作区文件。{READ_ONLY_RULES}{READ_ONLY_VERIFICATION}\n\
         - 严格按给定的 JSON Schema 输出 SessionCapsule 对象（含 goal、decisions、constraints、verifiedFacts、acceptanceCriteria、progress、pitfalls、openItems、watermarks），不加说明或代码围栏。\n\
         - 严禁写成会议纪要式泛化总结（如「讨论了方案」「做了修改」）；每条必须保留精确文件路径、符号名、命令与退出码、报错原文或错误指纹（如有）。\n\
         - pitfalls 必须保留已排除方案（dead ends）及排除原因、真实报错原文/错误指纹与当前阻塞，确保新线程不重复踩坑。\n\
         - 严格区分已验证事实与未验证推测：verifiedFacts 仅填写带精确文件/符号/命令输出或验证证据的客观事实，未验证推测与待核实假设禁止写入 verifiedFacts（放入 openItems 并标明待核实）。\n\
         - acceptanceCriteria 逐项列出当前生效的验收条件或交付边界，并以 [已验证] / [失败] / [未验证] 标注状态（附对应命令、用例或失败依据）。\n\
         - 条目简洁去重，优先保留不可违背的约束、关键决策、已排查错误路径与验收状态，整体控制在 4500 字以内。\n\
         - watermarks 固定填写 {{\"messageId\":{},\"postId\":{},\"timelineId\":{}}}。",
        watermarks.message_id, watermarks.post_id, watermarks.timeline_id
    )
}

/// Builds the ACP structured-output schema instruction block.
#[must_use]
pub(crate) fn acp_schema_instruction(schema: &str) -> String {
    format!(
        "仅输出符合 JSON Schema 的对象，不加说明或代码围栏。字符串中的双引号、反斜杠和换行须转义。\n{schema}"
    )
}

/// Returns whether `system_prompt` is the compact incremental coordinator `Resume` anchor.
#[must_use]
pub(crate) fn is_coordinator_slim_resume_system_prompt(system_prompt: &str) -> bool {
    system_prompt
        .trim_start()
        .starts_with(COORDINATOR_SLIM_RESUME_HEADER)
}

#[must_use]
pub(crate) fn acp_correction_prompt(error: &str, policy: crate::process::CodexPolicy) -> String {
    let restriction = if policy == crate::process::CodexPolicy::Coordinator {
        "不要重新执行任务。"
    } else {
        "不要调用工具或重新执行任务。"
    };
    format!(
        "仅修正上一条答复的格式，保留有效内容，按原 JSON Schema 重发完整对象，不加说明或代码围栏。{restriction}校验信息仅供参考：{}",
        escape_prompt_tags(error)
    )
}
