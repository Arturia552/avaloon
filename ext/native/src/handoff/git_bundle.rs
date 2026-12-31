use crate::{
    project::git,
    state::{State, id},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RepoIdentity {
    pub root: String,
    pub fingerprint: String,
    pub origin_url: String,
    pub root_commit: String,
}

/// Normalizes git HTTPS/SSH remote URLs so equivalent origins produce identical fingerprints.
pub(crate) fn normalize_git_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean_repo_path = |p: &str| -> String {
        let mut s = p.trim().trim_matches('/').replace('\\', "/");
        if let Some(stripped) = s.strip_suffix(".git") {
            s = stripped.trim_end_matches('/').to_owned();
        } else if let Some(stripped) = s.strip_suffix(".GIT") {
            s = stripped.trim_end_matches('/').to_owned();
        }
        s.to_ascii_lowercase()
    };

    if trimmed.contains("://") {
        let parsed = url::Url::parse(trimmed).ok()?;
        if !matches!(parsed.scheme(), "http" | "https" | "ssh" | "git") {
            return None;
        }
        let host = parsed.host_str()?.to_ascii_lowercase();
        let port = parsed
            .port()
            .filter(|&p| !matches!(p, 22 | 80 | 443))
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        let path = clean_repo_path(parsed.path());
        if path.is_empty() {
            return None;
        }
        return Some(format!("{host}{port}/{path}"));
    }

    // SCP-like SSH remote: [user@]host:org/repo(.git). Exclude Windows drive paths like C:\foo.
    if let Some((left, right)) = trimmed.split_once(':') {
        let host_part = left.rsplit_once('@').map_or(left, |(_, h)| h).trim();
        let looks_like_drive =
            host_part.len() == 1 && host_part.as_bytes()[0].is_ascii_alphabetic();
        if !looks_like_drive
            && !host_part.is_empty()
            && !host_part.contains(['/', '\\'])
            && !right.starts_with(['/', '\\'])
        {
            let path = clean_repo_path(right);
            if !path.is_empty() {
                return Some(format!("{}/{path}", host_part.to_ascii_lowercase()));
            }
        }
    }
    None
}

fn short_sha256(domain: &str, value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update(b"\n");
    hasher.update(value.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..16])
}

pub(crate) fn compute_repo_identity(root: &Path) -> Result<RepoIdentity> {
    let top = git(root, &["rev-parse", "--show-toplevel"])
        .with_context(|| format!("无法识别 Git 仓库 {}", root.display()))?;
    let repo_path = Path::new(&top);
    let raw_origin = git(
        repo_path,
        &[
            "config",
            "--local",
            "--default",
            "",
            "--get",
            "remote.origin.url",
        ],
    )
    .unwrap_or_default();
    let root_commit = git(repo_path, &["rev-list", "--max-parents=0", "HEAD"])
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    let norm_origin = normalize_git_origin(&raw_origin).unwrap_or_default();
    let fingerprint = if !norm_origin.is_empty() {
        short_sha256("avaloon-repo-origin", &norm_origin)
    } else if !root_commit.is_empty() {
        short_sha256("avaloon-repo-root", &root_commit)
    } else {
        short_sha256("avaloon-repo-local", &top.replace('\\', "/"))
    };
    Ok(RepoIdentity {
        root: top,
        fingerprint,
        origin_url: norm_origin,
        root_commit,
    })
}

pub(crate) fn ensure_repo_identity(st: &State, root: &Path) -> Result<RepoIdentity> {
    if let Some(root_str) = root.to_str()
        && let Ok(Some((fingerprint, origin_url, root_commit))) = st.read_snapshot(|db| {
            Ok(db
                .query_row(
                    "SELECT fingerprint, origin_url, root_commit FROM repo_identities WHERE root=?",
                    [root_str],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?)
        })
    {
        return Ok(RepoIdentity {
            root: root_str.to_owned(),
            fingerprint,
            origin_url,
            root_commit,
        });
    }
    refresh_repo_identity(st, root)
}

pub(crate) fn refresh_repo_identity(st: &State, root: &Path) -> Result<RepoIdentity> {
    let ident = compute_repo_identity(root)?;
    st.read(|db| {
        let tx = db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO projects(root) VALUES(?)",
            [&ident.root],
        )?;
        tx.execute(
            "INSERT INTO repo_identities(root,fingerprint,origin_url,root_commit) VALUES(?,?,?,?)
             ON CONFLICT(root) DO UPDATE SET
               fingerprint=excluded.fingerprint,
               origin_url=excluded.origin_url,
               root_commit=excluded.root_commit",
            params![
                ident.root,
                ident.fingerprint,
                ident.origin_url,
                ident.root_commit
            ],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    Ok(ident)
}

pub(crate) fn repo_has_commit(root: &Path, sha: &str) -> bool {
    !sha.trim().is_empty() && git(root, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok()
}

pub(crate) fn list_local_tips(root: &Path) -> Vec<String> {
    let raw = git(
        root,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/heads",
            "refs/tags",
        ],
    )
    .unwrap_or_default();
    let mut seen = BTreeSet::new();
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        seen.insert(line.to_owned());
    }
    seen.into_iter().collect()
}

struct TempRefsGuard<'a> {
    root: &'a Path,
    refs: Vec<String>,
}

impl Drop for TempRefsGuard<'_> {
    fn drop(&mut self) {
        for r in &self.refs {
            let _ = git(self.root, &["update-ref", "-d", r]);
        }
    }
}

/// Builds a minimal incremental `git bundle` covering `wants` while excluding commits reachable from `peer_haves`.
pub(crate) fn create_incremental_bundle(
    root: &Path,
    wants: &[String],
    peer_haves: &[String],
) -> Result<Vec<u8>> {
    let mut unique_wants = Vec::new();
    let mut seen_wants = HashSet::new();
    for sha in wants.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if repo_has_commit(root, sha) && seen_wants.insert(sha.to_owned()) {
            unique_wants.push(sha.to_owned());
        }
    }
    if unique_wants.is_empty() {
        return Ok(Vec::new());
    }

    let mut common_haves = Vec::new();
    let mut seen_haves = HashSet::new();
    for sha in peer_haves
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if repo_has_commit(root, sha) && seen_haves.insert(sha.to_owned()) {
            common_haves.push(sha.to_owned());
        }
    }

    let missing_wants: Vec<String> = if common_haves.is_empty() {
        unique_wants
    } else {
        let mut all_args = Vec::with_capacity(unique_wants.len() + common_haves.len() + 4);
        all_args.extend(["rev-list", "-n", "1"]);
        all_args.extend(unique_wants.iter().map(String::as_str));
        all_args.push("--not");
        all_args.extend(common_haves.iter().map(String::as_str));
        if git(root, &all_args)?.trim().is_empty() {
            return Ok(Vec::new());
        }
        if unique_wants.len() == 1 {
            unique_wants
        } else {
            unique_wants
                .into_iter()
                .filter(|want| {
                    if common_haves.iter().any(|h| h == want) {
                        return false;
                    }
                    let mut check_args = Vec::with_capacity(common_haves.len() + 5);
                    check_args.extend(["rev-list", "-n", "1", want.as_str(), "--not"]);
                    check_args.extend(common_haves.iter().map(String::as_str));
                    git(root, &check_args)
                        .map(|out| !out.trim().is_empty())
                        .unwrap_or(true)
                })
                .collect()
        }
    };
    if missing_wants.is_empty() {
        return Ok(Vec::new());
    }

    let token = id();
    let mut guard = TempRefsGuard {
        root,
        refs: Vec::with_capacity(missing_wants.len()),
    };
    for (idx, sha) in missing_wants.iter().enumerate() {
        let ref_name = format!("refs/workbench-bundle/{token}/w{idx}");
        git(root, &["update-ref", &ref_name, sha])?;
        guard.refs.push(ref_name);
    }

    let temp = tempfile::tempdir()?;
    let bundle_path = temp.path().join("delta.bundle");
    let bundle_str = bundle_path.to_str().context("临时 bundle 路径无效")?;
    let mut args: Vec<String> = vec!["bundle".into(), "create".into(), bundle_str.into()];
    args.extend(guard.refs.iter().cloned());
    for have in &common_haves {
        args.push(format!("^{have}"));
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    git(root, &arg_refs)?;
    drop(guard);
    Ok(fs::read(&bundle_path)?)
}

/// Imports a `git bundle` into `root`, initializing `branch` at `base` when `root` has no commits yet.
pub(crate) fn unbundle_into_repo(
    root: &Path,
    bundle_bytes: &[u8],
    branch: Option<&str>,
    base: Option<&str>,
) -> Result<()> {
    if !bundle_bytes.is_empty() {
        let temp = tempfile::tempdir()?;
        let bundle_path = temp.path().join("incoming.bundle");
        fs::write(&bundle_path, bundle_bytes)?;
        let bundle_str = bundle_path.to_str().context("临时 bundle 路径无效")?;
        git(root, &["bundle", "unbundle", bundle_str])?;
    }
    let has_head = git(root, &["rev-parse", "--verify", "HEAD"]).is_ok();
    if !has_head
        && let Some(base_sha) = base.map(str::trim).filter(|s| !s.is_empty())
        && repo_has_commit(root, base_sha)
    {
        let target_branch = branch
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .unwrap_or("main");
        git(root, &["checkout", "-f", "-B", target_branch, base_sha])?;
    }
    Ok(())
}

pub(crate) fn ensure_listed_repo_in_db(db: &Connection, raw_root: &str) -> Result<String> {
    let trimmed = raw_root.trim();
    ensure!(!trimmed.is_empty(), "仓库路径不能为空");
    if let Some(exact) = db
        .query_row(
            "SELECT root FROM listed_projects WHERE root = ?1",
            [trimmed],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(exact);
    }
    if let Ok(target_canon) = crate::files::canonicalize_local_path(Path::new(trimmed)) {
        let mut stmt = db.prepare_cached("SELECT root FROM listed_projects ORDER BY root")?;
        let roots = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for listed_root in roots {
            if let Ok(listed_canon) = crate::files::canonicalize_local_path(Path::new(&listed_root))
                && listed_canon == target_canon
            {
                return Ok(listed_root);
            }
        }
    }
    bail!("仓库不在桌面列表中")
}

pub(crate) fn ensure_listed_repo(st: &State, raw_root: &str) -> Result<String> {
    st.read_snapshot(|db| ensure_listed_repo_in_db(db, raw_root))
}

pub(crate) fn find_target_repo(
    st: &State,
    fingerprint: &str,
    root_commit: &str,
    preferred_root: Option<&str>,
) -> Result<PathBuf> {
    if let Some(pref) = preferred_root.map(str::trim).filter(|p| !p.is_empty()) {
        let listed_root = ensure_listed_repo(st, pref)
            .with_context(|| format!("目标仓库未在桌面仓库列表中登记: {pref}"))?;
        let path = PathBuf::from(&listed_root);
        ensure!(path.is_dir(), "目标仓库路径不存在: {listed_root}");
        let _ = refresh_repo_identity(st, &path);
        return Ok(path);
    }

    let known_roots: Vec<(String, Option<String>, Option<String>)> =
        st.read_snapshot(|db| {
            let mut stmt = db.prepare_cached(
                "SELECT lp.root, ri.fingerprint, ri.root_commit
                 FROM listed_projects lp
                 LEFT JOIN repo_identities ri ON ri.root = lp.root
                 ORDER BY lp.root",
            )?;
            let list = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(list)
        })?;

    for (candidate_root, stored_fp, stored_rc) in known_roots {
        let path = Path::new(&candidate_root);
        if !path.is_dir() {
            continue;
        }
        let cached_match = (!fingerprint.is_empty() && stored_fp.as_deref() == Some(fingerprint))
            || (!root_commit.is_empty()
                && stored_rc
                    .as_deref()
                    .is_some_and(|rc| !rc.is_empty() && rc == root_commit));
        if cached_match {
            return Ok(path.to_path_buf());
        }
        let Ok(ident) = refresh_repo_identity(st, path) else {
            continue;
        };
        if (!fingerprint.is_empty() && ident.fingerprint == fingerprint)
            || (!root_commit.is_empty()
                && !ident.root_commit.is_empty()
                && ident.root_commit == root_commit)
        {
            return Ok(PathBuf::from(candidate_root));
        }
    }

    bail!("目标电脑尚未添加匹配的本地 Git 仓库")
}
