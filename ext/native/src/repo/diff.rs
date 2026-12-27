use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::path::{Component, Path};
use workbench_protocol::diff::{self as protocol_diff, DiffFileStat, DiffStats};

pub(crate) fn validate_file_path(file: &str) -> Result<&str> {
    ensure!(!file.trim().is_empty(), "文件路径不能为空");
    ensure!(!file.contains('\0'), "文件路径不能包含空字节");
    ensure!(
        !file.starts_with('/') && !file.starts_with('\\'),
        "文件路径必须为相对路径"
    );
    ensure!(
        !file.split(['/', '\\']).any(|seg| seg == ".."),
        "文件路径不能包含父目录穿越"
    );
    for comp in Path::new(file).components() {
        ensure!(
            !matches!(
                comp,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            ),
            "文件路径非法"
        );
    }
    Ok(file)
}

pub(crate) fn parse_numstat_z(bytes: &[u8]) -> DiffStats {
    let mut stats = DiffStats::default();
    let mut parts = bytes.split(|&b| b == 0);
    while let Some(record) = parts.next() {
        if record.is_empty() {
            continue;
        }
        let Some(first_tab) = record.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let after_first = &record[first_tab + 1..];
        let Some(second_rel) = after_first.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let added_bytes = &record[..first_tab];
        let removed_bytes = &after_first[..second_rel];
        let path_bytes = &after_first[second_rel + 1..];

        let resolved_bytes = if path_bytes.is_empty() {
            let old_path = parts.next().unwrap_or_default();
            let new_path = parts.next().unwrap_or_default();
            if !new_path.is_empty() {
                new_path
            } else {
                old_path
            }
        } else {
            path_bytes
        };
        if resolved_bytes.is_empty() {
            continue;
        }
        let path = String::from_utf8_lossy(resolved_bytes).into_owned();
        let (added, removed, binary) = if added_bytes == b"-" && removed_bytes == b"-" {
            (0, 0, true)
        } else {
            let added = parse_ascii_usize(added_bytes);
            let removed = parse_ascii_usize(removed_bytes);
            (added, removed, false)
        };
        stats.total_added = stats.total_added.saturating_add(added);
        stats.total_removed = stats.total_removed.saturating_add(removed);
        let mut stat = DiffFileStat::default();
        stat.path = path;
        stat.added = added;
        stat.removed = removed;
        stat.binary = binary;
        stats.files.push(stat);
    }
    stats
}

pub(crate) fn parse_diff_stats(diff: &str) -> DiffStats {
    protocol_diff::parse_patch_stats(diff)
}

pub(crate) fn empty_response(file: Option<&str>) -> Value {
    let mut out = json!({
        "diff": "",
        "files": [],
        "totalAdded": 0,
        "totalRemoved": 0,
        "truncated": false
    });
    if let Some(path) = file {
        out["file"] = json!(path);
    }
    out
}

pub(crate) fn build_response(
    diff: String,
    stats: DiffStats,
    file: Option<&str>,
    remote_budget: Option<usize>,
    truncate_fn: impl FnOnce(String, usize) -> Result<String>,
) -> Result<Value> {
    let mut out = json!({
        "diff": diff,
        "files": stats.files,
        "totalAdded": stats.total_added,
        "totalRemoved": stats.total_removed,
        "truncated": false
    });
    if let Some(path) = file {
        out["file"] = json!(path);
    }
    let Some(budget) = remote_budget else {
        return Ok(out);
    };
    if serde_json::to_vec(&out)?.len() <= budget {
        return Ok(out);
    }
    let full_diff = match out["diff"].take() {
        Value::String(s) => s,
        _ => String::new(),
    };
    out["diff"] = json!("");
    out["truncated"] = json!(true);
    let overhead = serde_json::to_vec(&out)?.len();
    let empty_wrapper_len = r#"{"diff":""}"#.len();
    let raw_diff_len = serde_json::to_vec(&json!({"diff": &full_diff}))?.len();
    let diff_budget = budget
        .saturating_sub(overhead.saturating_sub(empty_wrapper_len))
        .min(raw_diff_len.saturating_sub(1));
    let truncated = truncate_fn(full_diff, diff_budget)?;
    out["diff"] = Value::String(truncated);
    Ok(out)
}

fn parse_ascii_usize(bytes: &[u8]) -> usize {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_numstat_z_handles_renames_and_binaries() {
        let raw = b"3\t1\tsrc/main.rs\0-\t-\tlogo.png\x000\t0\t\0old.rs\0new.rs\0";
        let stats = parse_numstat_z(raw);
        assert_eq!(stats.total_added, 3);
        assert_eq!(stats.total_removed, 1);
        let file_stat = |path: &str, added: usize, removed: usize, binary: bool| {
            let mut stat = DiffFileStat::default();
            stat.path = path.into();
            stat.added = added;
            stat.removed = removed;
            stat.binary = binary;
            stat
        };
        assert_eq!(
            stats.files,
            vec![
                file_stat("src/main.rs", 3, 1, false),
                file_stat("logo.png", 0, 0, true),
                file_stat("new.rs", 0, 0, false),
            ]
        );
    }
}
