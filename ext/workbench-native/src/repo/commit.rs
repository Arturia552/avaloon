use super::*;
use crate::{AgentConfig, prompts};

pub(crate) const SEPARATOR: &str = "---COMMIT---";
pub(crate) const CORRECTIONS: &str = "---CORRECTIONS---";
pub(crate) const TITLE_LIMIT: usize = 72;

pub(super) const TEST_SELECTION: &str = "按审查结果移除候选测试用例";
pub(super) const SIMPLIFICATION: &str = "简化候选改动";
const DEFAULT_SQUASH_TITLE: &str = "合并候选改动";
const PLACEHOLDER_GOALS: &[&str] = &["新仓库会话", "未命名会话"];

fn starts_with_cjk(text: &str) -> bool {
    matches!(
        text.chars().next(),
        Some('\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
    )
}

fn trim_trailing_punct(text: &str) -> &str {
    text.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '。' | '.' | '！' | '!' | '？' | '?')
    })
}

fn sanitize_fragment(raw: &str) -> String {
    let without_markers = raw.replace(SEPARATOR, " ").replace("```", " ");
    let cleaned: String = without_markers
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    trim_trailing_punct(&collapsed).to_owned()
}

pub(super) fn build_squash_message(goal: Option<&str>, subjects: &[String]) -> Result<String> {
    let cleaned_goal = goal
        .map(sanitize_fragment)
        .filter(|s| !s.is_empty() && !PLACEHOLDER_GOALS.contains(&s.as_str()));

    let mut cleaned_subjects = Vec::new();
    let mut seen = HashSet::new();
    for raw in subjects {
        let cleaned = sanitize_fragment(raw);
        if !cleaned.is_empty() && seen.insert(cleaned.clone()) {
            cleaned_subjects.push(cleaned);
        }
    }

    let mut title = cleaned_goal
        .or_else(|| {
            cleaned_subjects
                .iter()
                .find(|s| s.as_str() != SIMPLIFICATION && s.as_str() != TEST_SELECTION)
                .cloned()
        })
        .or_else(|| cleaned_subjects.first().cloned())
        .unwrap_or_else(|| DEFAULT_SQUASH_TITLE.to_owned());

    if !starts_with_cjk(&title) {
        title = format!("合并：{title}");
    }
    let truncated: String = title.chars().take(TITLE_LIMIT).collect();
    let trimmed = trim_trailing_punct(&truncated);
    let title = if trimmed.is_empty() {
        DEFAULT_SQUASH_TITLE.to_owned()
    } else {
        trimmed.to_owned()
    };

    let message = if cleaned_subjects.is_empty()
        || (cleaned_subjects.len() == 1 && cleaned_subjects[0] == title)
    {
        title
    } else {
        let body = cleaned_subjects
            .iter()
            .map(|subject| format!("- {subject}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("{title}\n\n{body}")
    };
    validate(&message)?;
    Ok(message)
}

pub(super) fn validate(text: &str) -> Result<&str> {
    let text = text.trim_end_matches('\n');
    ensure!(!text.is_empty(), "缺少提交文本");
    let (title, rest) = text.split_once('\n').unwrap_or((text, ""));
    ensure!(starts_with_cjk(title), "提交标题须以中文开头");
    ensure!(
        title.chars().count() <= TITLE_LIMIT,
        "提交标题超过 {TITLE_LIMIT} 个字符"
    );
    ensure!(
        title.trim_end() == title && !title.ends_with(['。', '.', '！', '!', '？', '?']),
        "提交标题末尾不能有空白或句末标点"
    );
    ensure!(
        rest.is_empty()
            || rest
                .strip_prefix('\n')
                .is_some_and(|body| !body.starts_with('\n') && !body.trim().is_empty()),
        "提交标题和正文之间须空一行"
    );
    ensure!(
        !text.contains(SEPARATOR)
            && !text.contains("```")
            && !text.chars().any(|c| c.is_control() && c != '\n'),
        "提交文本不能包含分隔符、代码围栏或控制字符"
    );
    Ok(text)
}

#[derive(Debug)]
pub(crate) struct Pause {
    pub(crate) summary: String,
    pub(crate) reason: String,
}

impl fmt::Display for Pause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for Pause {}

fn split_reply(reply: &str) -> (&str, &str) {
    split_section(reply, SEPARATOR)
}

fn split_section<'a>(reply: &'a str, marker: &str) -> (&'a str, &'a str) {
    let mut offset = 0;
    for line in reply.split_inclusive('\n') {
        if line.trim() == marker {
            return (reply[..offset].trim(), &reply[offset + line.len()..]);
        }
        offset += line.len();
    }
    (reply.trim(), "")
}

pub(super) fn take_reports(reply: &mut String) -> HashMap<i64, Value> {
    let (summary, commit) = split_reply(reply);
    let (text, data) = split_section(summary, CORRECTIONS);
    let mut reports = HashMap::new();
    if summary == text {
        return reports;
    }
    let mut seen = HashSet::new();
    for item in serde_json::from_str::<Vec<Value>>(data).unwrap_or_default() {
        let Some(id) = item["id"].as_i64() else {
            continue;
        };
        if !seen.insert(id) {
            reports.remove(&id);
        } else if matches!(item["status"].as_str(), Some("applied" | "blocked"))
            && let Some(text) = item["summary"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            reports.insert(id, json!({"status":item["status"],"summary":text}));
        }
    }
    *reply = if commit.is_empty() {
        text.to_owned()
    } else {
        format!("{text}\n{SEPARATOR}\n{commit}")
    };
    reports
}

pub(crate) fn finish_task(
    st: &State,
    worker: &AgentConfig,
    dir: &Path,
    before: &str,
    reply: &str,
    cancel: &Cancellation,
    mut on_usage: impl FnMut(Value) + Send,
) -> Result<String> {
    let reply = reply.replace("\r\n", "\n");
    let (summary, message) = split_reply(&reply);
    let git = |args: &[&str]| project::git_cancellable(dir, args, cancel);
    let excluded = before
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(|p| format!(":(exclude,literal){p}"))
        .collect::<Vec<_>>();
    let mut args = vec!["add", "-A", "--", "."];
    args.extend(excluded.iter().map(String::as_str));
    git(&args)?;
    let files = git(&["diff", "--cached", "--name-only"])?;
    if files.is_empty() {
        return Ok(summary.to_owned());
    }
    let corrected;
    let message = match validate(message) {
        Ok(text) => text,
        Err(error) => {
            let prompt = prompts::commit_correction_prompt(&reply, &files, &error.to_string());
            let pause = |e: anyhow::Error| Pause {
                summary: summary.to_owned(),
                reason: format!("提交文本修正一次后仍无法提交，任务已暂停。{e:#}"),
            };
            let scratch = tempfile::tempdir()
                .context("无法创建修正工作区")
                .map_err(pause)?;
            let mut normalizer = process::UsageNormalizer::from_agent_config(worker);
            corrected = st
                .agent
                .call(
                    worker.clone(),
                    process::Invocation {
                        dir: scratch.path(),
                        system_prompt: None,
                        prompt: &prompt,
                        schema: None,
                        images: &[],
                    },
                    cancel,
                    |event| {
                        if let Some(norm) = normalizer.as_mut()
                            && let Some(usage) =
                                norm.normalize_counted_usage(event, "commit_correction")
                        {
                            on_usage(usage);
                        }
                    },
                )
                .map_err(pause)?
                .replace("\r\n", "\n");
            validate(&corrected).map_err(pause)?
        }
    };
    git(&["commit", "-m", message])?;
    Ok(summary.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_numbered_reports_from_summary_and_commit() {
        let mut reply = "摘要\r\n---CORRECTIONS---\r\n[
            {\"id\":4,\"status\":\"applied\",\"summary\":\"已更新\"},
            {\"id\":2,\"status\":\"applied\",\"summary\":\"重复\"},
            {\"id\":2,\"status\":\"applied\",\"summary\":\"重复\"},
            {\"id\":5,\"status\":\"applied\",\"summary\":\" \"},
            {\"id\":6,\"status\":\"unknown\",\"summary\":\"未处理\"}
        ]\r\n---COMMIT---\r\n修正导出\r\n\r\n保留原列名"
            .to_owned();
        let reports = take_reports(&mut reply);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[&4], json!({"status":"applied","summary":"已更新"}));
        assert_eq!(split_reply(&reply), ("摘要", "修正导出\r\n\r\n保留原列名"));
        let mut invalid = "摘要\n---CORRECTIONS---\ninvalid".to_owned();
        assert!(take_reports(&mut invalid).is_empty());
        assert_eq!(invalid, "摘要");
    }

    #[test]
    fn build_squash_message_formats_multi_commit_with_goal() -> Result<()> {
        let subjects = vec![
            "新增 commit-tree 封装。".into(),
            "实现单提交压缩合并".into(),
            SIMPLIFICATION.into(),
        ];
        let msg = build_squash_message(Some("统一交付压缩合并。"), &subjects)?;
        assert_eq!(
            msg,
            "统一交付压缩合并\n\n- 新增 commit-tree 封装\n- 实现单提交压缩合并\n- 简化候选改动"
        );
        validate(&msg)?;
        Ok(())
    }

    #[test]
    fn build_squash_message_falls_back_from_placeholder_goals() -> Result<()> {
        let subjects = vec![
            SIMPLIFICATION.into(),
            TEST_SELECTION.into(),
            "修复工作区路径解析。".into(),
            "补充单元测试".into(),
        ];
        let from_new = build_squash_message(Some("新仓库会话"), &subjects)?;
        assert_eq!(
            from_new,
            "修复工作区路径解析\n\n- 简化候选改动\n- 按审查结果移除候选测试用例\n- 修复工作区路径解析\n- 补充单元测试"
        );

        let only_internal = vec![SIMPLIFICATION.into(), TEST_SELECTION.into()];
        let from_unnamed = build_squash_message(Some("未命名会话！"), &only_internal)?;
        assert_eq!(
            from_unnamed,
            "简化候选改动\n\n- 简化候选改动\n- 按审查结果移除候选测试用例"
        );

        let single_internal = vec![SIMPLIFICATION.into()];
        assert_eq!(
            build_squash_message(None, &single_internal)?,
            "简化候选改动"
        );

        assert_eq!(build_squash_message(Some("   "), &[])?, "合并候选改动");
        Ok(())
    }

    #[test]
    fn build_squash_message_prefixes_non_cjk_title() -> Result<()> {
        let subjects = vec!["add commit_tree helper".into(), "wire squash merge".into()];
        let msg = build_squash_message(Some("Squash merge delivery!"), &subjects)?;
        assert_eq!(
            msg,
            "合并：Squash merge delivery\n\n- add commit_tree helper\n- wire squash merge"
        );

        let single_en = vec!["fix race condition".into()];
        let fallback_en = build_squash_message(Some("新仓库会话"), &single_en)?;
        assert_eq!(fallback_en, "合并：fix race condition\n\n- fix race condition");
        Ok(())
    }

    #[test]
    fn build_squash_message_truncates_title_to_limit_and_trims_punct() -> Result<()> {
        let mut long_zh = "测".repeat(70);
        long_zh.push_str(" 。后续超出内容");
        let msg = build_squash_message(Some(&long_zh), &["子提交一".into(), "子提交二".into()])?;
        let title = msg.lines().next().expect("title line");
        assert_eq!(title, "测".repeat(70));
        assert!(title.chars().count() <= TITLE_LIMIT);
        validate(&msg)?;

        let long_en = format!("{}! trailing words", "a".repeat(68));
        let msg_en = build_squash_message(Some(&long_en), &["实现变更".into()])?;
        let title_en = msg_en.lines().next().expect("en title line");
        assert_eq!(title_en, format!("合并：{}", "a".repeat(68)));
        assert!(title_en.chars().count() <= TITLE_LIMIT);
        validate(&msg_en)?;
        Ok(())
    }

    #[test]
    fn build_squash_message_deduplicates_subjects_and_omits_single_identical_body() -> Result<()> {
        let dup_subjects = vec![
            "修复路径".into(),
            "补充测试。".into(),
            "修复路径！".into(),
            "  补充测试  ".into(),
            "更新文档".into(),
        ];
        let msg = build_squash_message(Some("统一交付压缩"), &dup_subjects)?;
        assert_eq!(msg, "统一交付压缩\n\n- 修复路径\n- 补充测试\n- 更新文档");

        let single_dup = vec!["修复登录问题。".into(), "修复登录问题!".into()];
        let omitted = build_squash_message(Some("修复登录问题"), &single_dup)?;
        assert_eq!(omitted, "修复登录问题");
        Ok(())
    }

    #[test]
    fn build_squash_message_sanitizes_illegal_markers_and_control_chars() -> Result<()> {
        let raw_goal = "  ---COMMIT--- 修复\t```rust\n构建\x07问题```  。! ";
        let subjects = vec![
            "---COMMIT---".into(),
            "```rust\n实现功能\x07```。".into(),
            "清理\x00冗余   空格\r\n\t代码？".into(),
        ];
        let msg = build_squash_message(Some(raw_goal), &subjects)?;
        assert!(!msg.contains(SEPARATOR));
        assert!(!msg.contains("```"));
        assert!(!msg.chars().any(|c| c.is_control() && c != '\n'));
        assert_eq!(
            msg,
            "修复 rust 构建 问题\n\n- rust 实现功能\n- 清理 冗余 空格 代码"
        );
        validate(&msg)?;
        Ok(())
    }
}
