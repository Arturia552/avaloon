//! Strictly read-only deterministic repository foraging scanner for `POST /pet/forage`.
//!
//! Scans bounded slices of a canonicalized Git repository (dusty TODO/FIXME markers,
//! recent/anniversary git commits, large hotspot files, and pinned board contracts or
//! active repo memories) without ever modifying files or escaping the repository root.

use super::types::{ForageCandidate, PetGiftKind};
use crate::project::git;
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

const MAX_SCAN_FILES: usize = 200;
const MAX_SCAN_DEPTH: usize = 6;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const HOTSPOT_MIN_LINES: usize = 500;
const CHURN_MIN_COMMITS: usize = 2;
const MAX_LINE_EXCERPT_CHARS: usize = 140;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".nsh",
    ".next",
    ".venv",
    "venv",
    "__pycache__",
];

const SOURCE_EXTENSIONS: &[(&str, &str)] = &[
    ("rs", "Rust"),
    ("ts", "TypeScript"),
    ("tsx", "TypeScript"),
    ("js", "JavaScript"),
    ("jsx", "JavaScript"),
    ("py", "Python"),
    ("go", "Go"),
    ("java", "Java"),
    ("kt", "Kotlin"),
    ("c", "C"),
    ("cc", "C++"),
    ("cpp", "C++"),
    ("h", "C/C++"),
    ("sql", "SQL"),
    ("wgsl", "WGSL"),
];

fn short_fingerprint(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    hex::encode(&digest[..8])
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut out = String::new();
    for (idx, ch) in trimmed.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn canonical_repo_root(root: &Path) -> Result<PathBuf> {
    ensure!(root.is_absolute(), "仓库根目录必须是绝对路径");
    let top = git(root, &["rev-parse", "--show-toplevel"])
        .with_context(|| format!("无法定位仓库 {}", root.display()))?;
    let canon_root = fs::canonicalize(root)?;
    let canon_top = fs::canonicalize(top)?;
    ensure!(canon_top == canon_root, "请选择仓库根目录");
    Ok(canon_root)
}

fn load_existing_fingerprints(db: &Connection, root: &str) -> Result<HashSet<String>> {
    let mut stmt = db.prepare(
        "SELECT fingerprint FROM pet_gifts
         WHERE root=?1 AND length(fingerprint)>0
         ORDER BY created_at DESC LIMIT 80",
    )?;
    let mut set = HashSet::new();
    for row in stmt.query_map([root], |r| r.get::<_, String>(0))? {
        set.insert(row?);
    }
    Ok(set)
}

fn collect_source_files(root: &Path) -> (Vec<(PathBuf, String)>, String) {
    let mut files = Vec::new();
    let mut lang_counts: HashMap<&'static str, usize> = HashMap::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_SCAN_DEPTH || files.len() >= MAX_SCAN_FILES {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<_> = entries.filter_map(Result::ok).collect();
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            if files.len() >= MAX_SCAN_FILES {
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            // Refuse symlinks outright to keep scanning strictly within the repo sandbox.
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if ft.is_dir() {
                if !IGNORED_DIRS.contains(&name_str) {
                    stack.push((entry.path(), depth + 1));
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let ext = Path::new(name_str)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            let Some((_, lang)) = SOURCE_EXTENSIONS
                .iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(ext))
            else {
                continue;
            };
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() == 0 || meta.len() > MAX_FILE_BYTES {
                continue;
            }
            let entry_path = entry.path();
            let Ok(rel) = entry_path.strip_prefix(root) else {
                continue;
            };
            let rel_str = rel
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            *lang_counts.entry(*lang).or_default() += 1;
            files.push((entry_path, rel_str));
        }
    }

    let dominant_lang = lang_counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(lang, _)| lang.to_owned())
        .unwrap_or_default();
    (files, dominant_lang)
}

fn scan_todos_and_hotspots(
    files: &[(PathBuf, String)],
    language_hint: &str,
) -> Vec<ForageCandidate> {
    let mut todos = Vec::new();
    let mut hotspots: Vec<(usize, String)> = Vec::new();

    for (abs_path, rel_path) in files {
        let Ok(file) = fs::File::open(abs_path) else {
            continue;
        };
        let reader = BufReader::new(file);
        let mut line_count = 0usize;
        let mut file_todo_added = false;
        for (idx, line_res) in reader.lines().enumerate() {
            let Ok(line) = line_res else {
                break;
            };
            line_count = idx + 1;
            if !file_todo_added {
                let upper = line.to_ascii_uppercase();
                let marker = ["FIXME", "TODO", "HACK", "XXX"]
                    .into_iter()
                    .find(|tag| upper.contains(tag));
                if let Some(tag) = marker {
                    let excerpt = truncate_chars(&line, MAX_LINE_EXCERPT_CHARS);
                    let line_no = (idx + 1) as i64;
                    let fp = short_fingerprint(&format!("todo:{rel_path}:{line_no}:{excerpt}"));
                    todos.push(ForageCandidate {
                        kind: PetGiftKind::Todo,
                        fallback_title: format!("在 {rel_path} 翻到一条 {tag}"),
                        fallback_note: format!("第 {line_no} 行还留着一条 {tag}：{excerpt}"),
                        file_path: Some(rel_path.clone()),
                        line: Some(line_no),
                        quote_text: Some(excerpt.clone()),
                        raw_context: format!("{rel_path}:{line_no} -> {excerpt}"),
                        fingerprint: fp,
                        legacy_fingerprint: None,
                        language_hint: language_hint.to_owned(),
                    });
                    file_todo_added = true;
                }
            }
        }
        if line_count >= HOTSPOT_MIN_LINES {
            hotspots.push((line_count, rel_path.clone()));
        }
    }

    hotspots.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (lines, rel_path) in hotspots.into_iter().take(4) {
        let fp = short_fingerprint(&format!("hotspot:{rel_path}"));
        todos.push(ForageCandidate {
            kind: PetGiftKind::Hotspot,
            fallback_title: format!("发现大块头源码 {rel_path}"),
            fallback_note: format!("这个文件已经有 {lines} 行了，猫灵差点在里面迷路，要顺手瞧一眼吗？"),
            file_path: Some(rel_path.clone()),
            line: Some(1),
            quote_text: Some(format!("{rel_path} ({lines} 行)")),
            raw_context: format!("大文件 {rel_path} 共 {lines} 行"),
            fingerprint: fp,
            legacy_fingerprint: None,
            language_hint: language_hint.to_owned(),
        });
    }
    todos
}

fn scan_git_commits(root: &Path, language_hint: &str) -> Vec<ForageCandidate> {
    let Ok(output) = git(root, &["log", "-n", "24", "--format=%H%x1f%cs%x1f%s"]) else {
        return Vec::new();
    };
    let today_iso = Timestamp::now().to_string();
    let today_date = today_iso.get(..10).unwrap_or("");
    let (today_year, today_md) = today_date.split_once('-').unwrap_or(("", ""));
    let mut out = Vec::new();
    for line in output.lines() {
        let mut parts = line.split('\x1f');
        let Some(hash) = parts.next().filter(|s| s.len() >= 7) else {
            continue;
        };
        let Some(commit_date) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(subject) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let short_hash = &hash[..7];
        let is_anniversary = commit_date
            .split_once('-')
            .is_some_and(|(year, md)| !today_year.is_empty() && year < today_year && md == today_md);
        let excerpt = truncate_chars(subject, MAX_LINE_EXCERPT_CHARS);
        let fp = short_fingerprint(&format!("commit:{hash}"));
        let (title, note) = if is_anniversary {
            (
                format!("历史提交纪念日 {short_hash}"),
                format!("往年今日你写下提交 {short_hash}：{excerpt}"),
            )
        } else {
            (
                format!("叼回近期提交 {short_hash}"),
                format!("刚巡逻过提交记录 {short_hash}：{excerpt}"),
            )
        };
        out.push(ForageCandidate {
            kind: PetGiftKind::Commit,
            fallback_title: title,
            fallback_note: note,
            file_path: None,
            line: None,
            quote_text: Some(format!("{short_hash} {excerpt}")),
            raw_context: format!("commit {short_hash} (anniversary={is_anniversary}): {excerpt}"),
            fingerprint: fp,
            legacy_fingerprint: None,
            language_hint: language_hint.to_owned(),
        });
        if out.len() >= 6 {
            break;
        }
    }
    out
}

fn scan_board_and_memories(
    db: &Connection,
    root: &str,
    language_hint: &str,
) -> Result<Vec<ForageCandidate>> {
    let mut out = Vec::new();
    let mut mem_stmt = db.prepare(
        "SELECT id, kind, title, body
         FROM repo_memories
         WHERE root=?1 AND status='active'
         ORDER BY pinned DESC, updated_at DESC LIMIT 4",
    )?;
    for row in mem_stmt.query_map([root], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        let (mem_id, mem_kind, title, body) = row?;
        let excerpt = truncate_chars(&body, MAX_LINE_EXCERPT_CHARS);
        let fp = format!("memory:{mem_id}");
        let legacy_fp = short_fingerprint(&fp);
        out.push(ForageCandidate {
            kind: PetGiftKind::Memory,
            fallback_title: format!("翻出一份仓库记忆：{}", truncate_chars(&title, 18)),
            fallback_note: format!("记住这条 {mem_kind} 约定：{excerpt}"),
            file_path: None,
            line: None,
            quote_text: Some(format!("{title}\n{excerpt}")),
            raw_context: format!("repo_memory[{mem_kind}] {title}: {excerpt}"),
            fingerprint: fp,
            legacy_fingerprint: Some(legacy_fp),
            language_hint: language_hint.to_owned(),
        });
    }

    let mut post_stmt = db.prepare(
        "SELECT bp.id, bp.requirement, bp.kind, bp.body
         FROM board_posts bp
         JOIN sessions s ON s.id = bp.requirement
         WHERE s.root=?1
           AND bp.pinned=1
           AND bp.kind IN ('contract','decision')
           AND NOT EXISTS (
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = bp.requirement AND newer.supersedes = bp.id
           )
         ORDER BY bp.created_at DESC LIMIT 3",
    )?;
    for row in post_stmt.query_map([root], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        let (post_id, req_id, post_kind, body) = row?;
        let excerpt = truncate_chars(&body, MAX_LINE_EXCERPT_CHARS);
        let fp = format!("contract:{post_id}:{req_id}");
        let legacy_fp = short_fingerprint(&format!("contract:{post_id}"));
        out.push(ForageCandidate {
            kind: PetGiftKind::Contract,
            fallback_title: format!("公告板置顶契约 #{post_id}"),
            fallback_note: format!("猫灵路过公告板记下这条 {post_kind}：{excerpt}"),
            file_path: None,
            line: None,
            quote_text: Some(excerpt.clone()),
            raw_context: format!("board_post #{post_id} [{post_kind}]: {excerpt}"),
            fingerprint: fp,
            legacy_fingerprint: Some(legacy_fp),
            language_hint: language_hint.to_owned(),
        });
    }
    Ok(out)
}

fn scan_active_canvases(
    db: &Connection,
    root: &str,
    language_hint: &str,
) -> Result<Vec<ForageCandidate>> {
    let mut out = Vec::new();
    let mut stmt = db.prepare(
        "SELECT id, slug, title, kind, current_version
         FROM session_canvases
         WHERE root=?1
           AND archived=0
           AND slug NOT IN ('pet-repo-digest', 'pet-activity-chart')
         ORDER BY pinned DESC, updated_at DESC LIMIT 4",
    )?;
    for row in stmt.query_map([root], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })? {
        let (canvas_id, slug, title, kind, version) = row?;
        let short_title = truncate_chars(&title, 18);
        let fp = format!("canvas:{canvas_id}:v{version}");
        let legacy_fp = short_fingerprint(&fp);
        out.push(ForageCandidate {
            kind: PetGiftKind::Insight,
            fallback_title: format!("巡逻到一份活跃画布：{short_title}"),
            fallback_note: format!(
                "画布 [{kind}] {} 已更新至 v{version}，要不要打开画布看看最新进展？",
                truncate_chars(&title, 32)
            ),
            file_path: None,
            line: None,
            quote_text: Some(format!("[{kind}] {title} (v{version}, slug={slug})")),
            raw_context: format!("session_canvas[{kind}] slug={slug} v{version}: {title}"),
            fingerprint: fp,
            legacy_fingerprint: Some(legacy_fp),
            language_hint: language_hint.to_owned(),
        });
    }
    Ok(out)
}

fn scan_recent_churn_hotspots(root: &Path, language_hint: &str) -> Vec<ForageCandidate> {
    let Ok(output) = git(
        root,
        &[
            "log",
            "-n",
            "80",
            "--since=7 days ago",
            "--name-only",
            "--pretty=format:",
        ],
    ) else {
        return Vec::new();
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    for raw_line in output.lines() {
        let rel = raw_line.trim().replace('\\', "/");
        if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
            continue;
        }
        if rel
            .split('/')
            .any(|seg| IGNORED_DIRS.contains(&seg))
        {
            continue;
        }
        let ext = Path::new(&rel)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        if !SOURCE_EXTENSIONS
            .iter()
            .any(|(candidate, _)| candidate.eq_ignore_ascii_case(ext))
        {
            continue;
        }
        let abs = root.join(&rel);
        let Ok(meta) = fs::symlink_metadata(&abs) else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        *counts.entry(rel).or_default() += 1;
    }

    let mut ranked: Vec<(usize, String)> = counts
        .into_iter()
        .filter(|(_, count)| *count >= CHURN_MIN_COMMITS)
        .map(|(path, count)| (count, path))
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    ranked
        .into_iter()
        .take(4)
        .map(|(count, rel_path)| {
            let fp = short_fingerprint(&format!("churn7d:{rel_path}:{count}"));
            ForageCandidate {
                kind: PetGiftKind::Hotspot,
                fallback_title: format!("近 7 天高频改动 {rel_path}"),
                fallback_note: format!(
                    "最近一周这个文件在 {count} 次提交里被频繁打磨，是当前仓库最热闹的领地。"
                ),
                file_path: Some(rel_path.clone()),
                line: Some(1),
                quote_text: Some(format!("{rel_path} (近 7 天改动 {count} 次)")),
                raw_context: format!("近 7 天高频改动文件 {rel_path}（{count} 次提交涉及）"),
                fingerprint: fp,
                legacy_fingerprint: None,
                language_hint: language_hint.to_owned(),
            }
        })
        .collect()
}

/// Strictly read-only foraging scan selecting one fresh discovery from `root`.
pub(super) fn scan_repository(
    db: &Connection,
    root: &str,
    cursor: i64,
) -> Result<Option<ForageCandidate>> {
    let canon = canonical_repo_root(Path::new(root))?;
    let existing = load_existing_fingerprints(db, root)?;
    let (files, lang_hint) = collect_source_files(&canon);

    let mut pool = Vec::new();
    pool.extend(scan_todos_and_hotspots(&files, &lang_hint));
    pool.extend(scan_recent_churn_hotspots(&canon, &lang_hint));
    pool.extend(scan_git_commits(&canon, &lang_hint));
    pool.extend(scan_board_and_memories(db, root, &lang_hint)?);
    pool.extend(scan_active_canvases(db, root, &lang_hint)?);

    if pool.is_empty() {
        return Ok(None);
    }

    let fresh: Vec<ForageCandidate> = pool
        .iter()
        .filter(|c| {
            !existing.contains(&c.fingerprint)
                && !c
                    .legacy_fingerprint
                    .as_deref()
                    .is_some_and(|legacy| existing.contains(legacy))
        })
        .cloned()
        .collect();
    let chosen_pool = if fresh.is_empty() { &pool } else { &fresh };
    let idx = usize::try_from(cursor.max(0)).unwrap_or(0) % chosen_pool.len();
    Ok(Some(chosen_pool[idx].clone()))
}
