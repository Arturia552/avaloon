use super::*;

pub(crate) const SEPARATOR: &str = "---COMMIT---";
pub(crate) const CORRECTIONS: &str = "---CORRECTIONS---";
pub(crate) const TITLE_LIMIT: usize = 72;
pub(crate) const TYPES: &[&str] = &[
    "feat", "fix", "refactor", "perf", "docs", "test", "style", "build", "ci", "chore", "revert",
];

pub(super) const TEST_SELECTION: &str = "按审查结果移除候选测试用例";
pub(super) const SIMPLIFICATION: &str = "简化候选改动";

pub(super) enum Operation {
    Add,
    Delete,
    Update,
    Simplify,
    RemoveTests,
    Edit,
}

fn trim_trailing_punct(text: &str) -> &str {
    text.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '。' | '.' | '！' | '!' | '？' | '?')
    })
}

pub(super) fn validate(text: &str) -> Result<&str> {
    static HEADER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"\A([a-z]+)(?:\([a-zA-Z][a-zA-Z0-9]*(?:[._/-][a-zA-Z0-9]+)*\))?: (\p{Han}.*)\z",
        )
        .expect("valid commit header")
    });
    let text = text.trim_end_matches('\n');
    let (title, rest) = text.split_once('\n').unwrap_or((text, ""));
    ensure!(
        title.chars().count() <= TITLE_LIMIT,
        "提交标题超过 {TITLE_LIMIT} 个字符"
    );
    let header = HEADER
        .captures(title)
        .context("提交标题须为 type(scope): 中文描述")?;
    let kind = &header[1];
    ensure!(TYPES.contains(&kind), "不支持的提交类型");
    ensure!(
        trim_trailing_punct(title) == title,
        "提交标题末尾不能有空白或句末标点"
    );
    ensure!(
        rest.is_empty()
            || rest.strip_prefix('\n').is_some_and(|body| {
                body.split('\n').all(|line| {
                    line.strip_prefix("- ")
                        .is_some_and(|item| !item.trim().is_empty())
                })
            }),
        "正文须与标题空一行并以 - 分点说明"
    );
    ensure!(
        !text.contains(SEPARATOR)
            && !text.contains(CORRECTIONS)
            && !text.contains("```")
            && !text.chars().any(|c| c.is_control() && c != '\n'),
        "提交文本不能包含分隔符、代码围栏或控制字符"
    );
    ensure!(
        !std::iter::once(&header[2])
            .chain(rest.lines().filter_map(|line| line.strip_prefix("- ")))
            .any(|line| matches!(line, SIMPLIFICATION | TEST_SELECTION)
                || line.starts_with("转正直改任务")),
        "提交文本不能包含内部操作记录"
    );
    Ok(text)
}

fn primary_scope(paths: &[&str]) -> Option<String> {
    let mut counts = HashMap::new();
    for path in paths {
        let module = path
            .split('/')
            .find(|part| !matches!(*part, "src" | "packages" | "crates" | "apps" | "ext"))
            .unwrap_or(path);
        let scope = module
            .trim_start_matches('.')
            .split('.')
            .next()
            .unwrap_or_default()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .to_ascii_lowercase();
        let scope = if scope.starts_with(|c: char| c.is_ascii_alphabetic()) {
            scope
                .chars()
                .take(24)
                .collect::<String>()
                .trim_end_matches('-')
                .to_owned()
        } else {
            "repo".to_owned()
        };
        *counts.entry(scope).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .find_map(|(scope, count)| (count > paths.len() / 2).then_some(scope))
}

pub(super) fn message(draft: &str, paths: &[&str], operation: Operation) -> String {
    let draft = draft.replace("\r\n", "\n");
    let scope = primary_scope(paths)
        .map(|s| format!("({s})"))
        .unwrap_or_default();
    if let Ok(valid) = validate(&draft) {
        let (kind, rest) = valid.split_once(':').expect("validated header");
        if kind.contains('(') || scope.is_empty() {
            return valid.to_owned();
        }
        let scoped = format!("{kind}{scope}:{rest}");
        if validate(&scoped).is_ok() {
            return scoped;
        }
    }
    let kind = match operation {
        Operation::Simplify => "refactor",
        Operation::RemoveTests => "test",
        _ if !paths.is_empty()
            && paths
                .iter()
                .all(|p| p.ends_with(".md") || p.starts_with("docs/")) =>
        {
            "docs"
        }
        _ => "chore",
    };
    let verb = match operation {
        Operation::Add => "新增",
        Operation::Delete => "删除",
        Operation::Simplify => "简化",
        Operation::RemoveTests => "移除测试用例",
        Operation::Update | Operation::Edit => "更新",
    };
    let mut names = paths
        .iter()
        .take(2)
        .map(|p| p.rsplit('/').next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("、")
        .replace(SEPARATOR, "")
        .replace(CORRECTIONS, "")
        .replace("```", "");
    names.retain(|c| !c.is_control());
    let target = match paths.len() {
        0 => return "chore: 无净改动".to_owned(),
        1 | 2 => names,
        count => format!("{names} 等 {count} 个文件"),
    };
    let title = format!("{kind}{scope}: {verb} {target}");
    let title = title.chars().take(TITLE_LIMIT).collect::<String>();
    validate(trim_trailing_punct(&title))
        .unwrap_or("chore(repo): 更新仓库文件")
        .to_owned()
}

pub(super) fn message_from_diff(draft: &str, name_status: &str) -> String {
    let fields = name_status.split_terminator('\0');
    let mut statuses = fields.clone().step_by(2);
    let operation = match statuses.next() {
        Some("A") if statuses.all(|s| s == "A") => Operation::Add,
        Some("D") if statuses.all(|s| s == "D") => Operation::Delete,
        _ => Operation::Update,
    };
    let paths = fields.skip(1).step_by(2).collect::<Vec<_>>();
    message(draft, &paths, operation)
}

pub(super) fn squash_fallback(
    messages: &str,
    files: &str,
    load_summaries: impl FnOnce() -> Vec<String>,
) -> String {
    let title = message_from_diff("", files);
    if files.is_empty() {
        return title;
    }
    let mut details = Vec::new();
    for message in messages.split('\0') {
        let subject = message.lines().next().unwrap_or_default();
        if let Ok(valid) = validate(subject)
            && let Some((_, text)) = valid.split_once(": ")
            && valid != title
            && !details.contains(&text)
        {
            details.push(text);
            if details.len() == 4 {
                break;
            }
        }
    }
    let summaries;
    if details.is_empty() {
        summaries = load_summaries();
        for summary in &summaries {
            let text = summary.trim().lines().next().unwrap_or_default();
            let text = trim_trailing_punct(text.trim_start_matches("- "));
            if validate(&format!("chore: {text}")).is_ok() && !details.contains(&text) {
                details.push(text);
                if details.len() == 4 {
                    break;
                }
            }
        }
    }
    if details.is_empty() {
        return title;
    }
    message_from_diff(&format!("{title}\n\n- {}", details.join("\n- ")), files)
}

pub(super) fn split_reply(reply: &str) -> (&str, &str) {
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
    dir: &Path,
    before: &str,
    reply: &str,
    cancel: &Cancellation,
) -> Result<String> {
    let reply = reply.replace("\r\n", "\n");
    let (summary, draft) = split_reply(&reply);
    let git = |args: &[&str]| project::git_cancellable(dir, args, cancel);
    let excluded = before
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(|p| format!(":(exclude,literal){p}"))
        .collect::<Vec<_>>();
    let mut args = vec!["add", "-A", "--", "."];
    args.extend(excluded.iter().map(String::as_str));
    git(&args)?;
    let files = git(&[
        "diff",
        "--cached",
        "--name-status",
        "--no-renames",
        "-z",
        "--",
    ])?;
    if !files.is_empty() {
        let text = message_from_diff(draft, &files);
        git(&["commit", "-m", &text])?;
    }
    Ok(summary.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_message_sanitizes_illegal_markers_and_control_chars() -> Result<()> {
        let paths = ["src/board/---COMMIT---events\x07```.rs"];
        let msg = message(
            "修复\t```rust\n构建\x07问题```。",
            &paths,
            Operation::Update,
        );
        assert!(!msg.contains(SEPARATOR));
        assert!(!msg.contains("```"));
        assert!(!msg.chars().any(|c| c.is_control() && c != '\n'));
        assert_eq!(msg, "chore(board): 更新 events.rs");
        validate(&msg)?;
        Ok(())
    }
}
