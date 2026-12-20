use crate::{State, app_server, process};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) fn codex_catalog(st: &State, cwd: &Path, refresh: bool) -> Result<Vec<Value>> {
    let params = json!({"cwds": [std::path::absolute(cwd)?], "forceReload": refresh});
    let result = process::runtime()?.block_on(async {
        let client = st
            .app_servers
            .connect(app_server::Config::new(&st.dir))
            .await?;
        client
            .request("skills/list", params, Duration::from_secs(15))
            .await
    })?;
    let skills = result["data"][0]["skills"]
        .as_array()
        .context("Codex 技能目录格式无效")?;
    Ok(skills
        .iter()
        .filter(|s| {
            s["enabled"] == true
                && s["path"].as_str().is_some_and(|p| {
                    let path = Path::new(p);
                    path.is_absolute()
                        && path
                            .file_name()
                            .is_some_and(|n| n.eq_ignore_ascii_case("SKILL.md"))
                })
        })
        .cloned()
        .collect())
}

const _FRONTEND_DESIGN_LICENSE: &str = include_str!("../skills/frontend-design/LICENSE.txt");

pub(crate) struct BuiltinSkill {
    pub name: &'static str,
    pub description: &'static str,
    pub markdown: &'static str,
}

pub(crate) const BUILTIN: &[BuiltinSkill] = &[
    BuiltinSkill {
        name: "frontend-design",
        description: "构建风格鲜明、生产级的高品质前端界面，避免千篇一律的通用生成感",
        markdown: include_str!("../skills/frontend-design/SKILL.md"),
    },
    BuiltinSkill {
        name: "grill-me",
        description: "围绕方案或设计沿决策树逐项追问澄清，给出推荐选项直至达成共识",
        markdown: include_str!("../skills/grill-me/SKILL.md"),
    },
    BuiltinSkill {
        name: "review",
        description: "按 P0-P3 优先级、仓库规则溯源与整体正确性结论审查代码改动",
        markdown: include_str!("../skills/review/SKILL.md"),
    },
    BuiltinSkill {
        name: "simplify",
        description: "从复用、精简、效率与根因深度四个维度审查并行为等价地简化改动代码",
        markdown: include_str!("../skills/simplify/SKILL.md"),
    },
];

const LOCAL_SKILL_DIRS: &[&str] = &[".agents/skills", ".codex/skills"];

pub(crate) fn is_builtin(name: &str) -> bool {
    BUILTIN.iter().any(|s| s.name == name)
}

pub(crate) fn sanitize_name(raw: &str) -> String {
    raw.trim().replace(
        |c: char| !(c.is_ascii_alphanumeric() || "_.:-".contains(c)),
        "-",
    )
}

pub(crate) fn strip_frontmatter(markdown: &str) -> &str {
    let clean = markdown.trim_start_matches('\u{feff}');
    if let Some(rest) = clean.strip_prefix("---\n")
        && let Some((_, body)) = rest.split_once("\n---")
    {
        return body
            .strip_prefix('\n')
            .or_else(|| body.strip_prefix("\r\n"))
            .unwrap_or(body)
            .trim();
    }
    if let Some(rest) = clean.strip_prefix("---\r\n")
        && let Some((_, body)) = rest.split_once("\r\n---")
    {
        return body
            .strip_prefix("\r\n")
            .or_else(|| body.strip_prefix('\n'))
            .unwrap_or(body)
            .trim();
    }
    clean.trim()
}

struct ParsedSkill {
    name: String,
    summary: TaskSkillSummary,
    body: String,
}

pub(crate) struct TaskSkillSummary {
    pub scope: String,
    pub constraints: String,
}

fn parse_skill_markdown(text: &str, fallback_name: &str) -> ParsedSkill {
    let normalized = text.replace("\r\n", "\n");
    let header = normalized
        .trim_start_matches('\u{feff}')
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---").map(|(h, _)| h));
    let meta: Value = header
        .and_then(|yaml| serde_saphyr::from_str(yaml).ok())
        .unwrap_or(Value::Null);
    let raw_name = meta["name"].as_str().unwrap_or(fallback_name);
    let name = sanitize_name(raw_name);
    let scope = meta["description"].as_str().unwrap_or("").trim().to_owned();
    let constraints = match &meta["constraints"] {
        Value::String(text) => text.trim().to_owned(),
        Value::Array(lines) => lines
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("；"),
        _ => String::new(),
    };
    let body = strip_frontmatter(&normalized).to_owned();
    ParsedSkill {
        name,
        summary: TaskSkillSummary { scope, constraints },
        body,
    }
}

pub(crate) fn scan_skills_dir(root: &Path) -> Result<Vec<Value>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path().join("SKILL.md");
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        let folder = entry.file_name();
        let fallback = folder.to_str().unwrap_or("");
        let skill = parse_skill_markdown(&text, fallback);
        if !skill.name.is_empty() {
            skills.push(json!({
                "name": skill.name,
                "description": skill.summary.scope,
                "path": path,
            }));
        }
    }
    Ok(skills)
}

pub(crate) fn repo_skill_roots(repo_root: &Path) -> Vec<PathBuf> {
    LOCAL_SKILL_DIRS
        .iter()
        .map(|rel| repo_root.join(rel))
        .collect()
}

pub(crate) fn is_repo_local(repo_root: &Path, skill_path: &Path) -> bool {
    let Ok(canon_root) = fs::canonicalize(repo_root).or_else(|_| std::path::absolute(repo_root))
    else {
        return false;
    };
    let Ok(canon_skill) = fs::canonicalize(skill_path).or_else(|_| std::path::absolute(skill_path))
    else {
        return false;
    };
    if cfg!(windows) {
        let root_str = canon_root.to_string_lossy().replace('\\', "/");
        let root_trimmed = root_str.trim_end_matches('/');
        let skill_str = canon_skill.to_string_lossy().replace('\\', "/");
        skill_str
            .get(..root_trimmed.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(root_trimmed))
            && skill_str
                .as_bytes()
                .get(root_trimmed.len())
                .is_some_and(|&b| b == b'/')
    } else {
        canon_skill.starts_with(&canon_root)
    }
}

fn find_skill(skills_dir: &Path, name: &str) -> Result<Option<(PathBuf, ParsedSkill)>> {
    let entries = match fs::read_dir(skills_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let dir = entry.path();
        let path = dir.join("SKILL.md");
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        let folder = entry.file_name();
        let fallback = folder.to_str().unwrap_or("");
        let skill = parse_skill_markdown(&text, fallback);
        if skill.name == name && !skill.body.is_empty() {
            return Ok(Some((dir, skill)));
        }
    }
    Ok(None)
}

pub(crate) fn find_in_root(skills_dir: &Path, name: &str) -> Result<Option<(PathBuf, String)>> {
    Ok(find_skill(skills_dir, name)?.map(|(dir, skill)| (dir, skill.body)))
}

pub(crate) fn resolve_task_summary(
    st: &State,
    repo: &Path,
    name: &str,
) -> Result<Option<TaskSkillSummary>> {
    for dir in repo_skill_roots(repo) {
        if let Some((_, skill)) = find_skill(&dir, name)? {
            return Ok(Some(skill.summary));
        }
    }
    if let Some(skill) = BUILTIN.iter().find(|skill| skill.name == name) {
        let constraints = match name {
            "simplify" => "派发隔离工作区任务简化指定范围并产出候选，保持行为等价。",
            "frontend-design" => "明确界面用途、受众、技术和无障碍约束。",
            _ => "",
        };
        return Ok(Some(TaskSkillSummary {
            scope: skill.description.to_owned(),
            constraints: constraints.to_owned(),
        }));
    }
    for dir in crate::files::user_skill_roots(Some(st)) {
        if let Some((_, skill)) = find_skill(&dir, name)? {
            return Ok(Some(skill.summary));
        }
    }
    Ok(None)
}

pub(crate) fn is_task_skill(name: &str) -> bool {
    !matches!(name, "grill-me" | "review")
}

pub(crate) fn builtin_body(name: &str) -> Option<String> {
    BUILTIN
        .iter()
        .find(|s| s.name == name)
        .map(|s| strip_frontmatter(s.markdown).to_owned())
}

/// Resolves a skill body with precedence: repo-local skill > client built-in skill.
pub(crate) fn resolve_body(roots: &[&Path], name: &str) -> Result<Option<String>> {
    for root in roots {
        for dir in repo_skill_roots(root) {
            if let Some((_, body)) = find_in_root(&dir, name)? {
                return Ok(Some(body));
            }
        }
    }
    Ok(builtin_body(name))
}

/// Extracts `$skill` mentions outside fenced code blocks, inline code, and escaped literals,
/// matching `shared/skills.ts` (`skillMentions`).
pub(crate) fn mentioned_names(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    while i < len {
        if bytes[i..].starts_with(b"```") {
            i += 3;
            while i < len && !bytes[i..].starts_with(b"```") {
                i += 1;
            }
            if i < len {
                i += 3;
            }
            continue;
        }
        if bytes[i] == b'`' {
            i += 1;
            while i < len && bytes[i] != b'`' && bytes[i] != b'\n' {
                i += 1;
            }
            if i < len && bytes[i] == b'`' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'$' {
            let prev_blocked = i > 0 && {
                let p = bytes[i - 1];
                p.is_ascii_alphanumeric() || matches!(p, b'_' | b'$' | b'\\')
            };
            if !prev_blocked && i + 1 < len && bytes[i + 1].is_ascii_alphanumeric() {
                let start = i + 1;
                let mut end = start + 1;
                while end < len
                    && (bytes[end].is_ascii_alphanumeric()
                        || matches!(bytes[end], b'_' | b'.' | b':' | b'-'))
                {
                    end += 1;
                }
                let raw = &text[start..end];
                let trimmed = raw.trim_end_matches(['.', ':']);
                if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                    out.push(trimmed.to_owned());
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}
