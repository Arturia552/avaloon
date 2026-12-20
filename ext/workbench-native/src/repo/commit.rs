use super::*;
use crate::{AgentConfig, prompts};

pub(crate) const SEPARATOR: &str = "---COMMIT---";
pub(crate) const CORRECTIONS: &str = "---CORRECTIONS---";
pub(crate) const TITLE_LIMIT: usize = 72;

pub(super) const TEST_SELECTION: &str = "按审查结果移除候选测试用例";
pub(super) const SIMPLIFICATION: &str = "简化候选改动";

pub(super) fn validate(text: &str) -> Result<&str> {
    let text = text.trim_end_matches('\n');
    ensure!(!text.is_empty(), "缺少提交文本");
    let (title, rest) = text.split_once('\n').unwrap_or((text, ""));
    ensure!(
        matches!(
            title.chars().next(),
            Some('\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
        ),
        "提交标题须以中文开头"
    );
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
                    |_| {},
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
}
