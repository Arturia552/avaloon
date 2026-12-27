use super::*;

fn worktrees_root(st: &State, root: &Path) -> PathBuf {
    let abs = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    match (abs.parent(), abs.file_name()) {
        (Some(parent), Some(name)) => parent.join(".worktrees").join(name),
        _ => st.dir.join("worktrees"),
    }
}
fn worktree_slug(label: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
        if out.len() >= 24 {
            break;
        }
    }
    let trimmed = out.trim_matches(['-', '_']);
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}
pub(crate) fn worktree_dir(
    st: &State,
    root: &Path,
    label: &str,
    fallback: &str,
    token: &str,
) -> PathBuf {
    let slug = worktree_slug(label, fallback);
    let short = &token[..token.len().min(8)];
    worktrees_root(st, root).join(format!("{slug}-{short}"))
}
pub(super) fn is_managed_worktree_dir(st: &State, root: &Path, dir: &Path) -> bool {
    if dir
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
        || dir.file_name().is_none()
    {
        return false;
    }
    let abs = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let Some(parent) = abs.parent() else {
        return false;
    };
    let repo_root = worktrees_root(st, root);
    let legacy_root = st.dir.join("worktrees");
    parent == repo_root.as_path() || parent == legacy_root.as_path()
}
pub(crate) fn repository_directory(
    st: &State,
    root: &str,
    worktree: Option<&str>,
) -> Result<PathBuf> {
    let dir = st.read(|db| {
        ensure!(
            db.prepare("SELECT 1 FROM listed_projects WHERE root=?")?
                .exists([root])?,
            "仓库已从列表移除"
        );
        match worktree {
            Some(id) => {
                let space = query_spaces(db, st, root, Some(id))?
                    .pop()
                    .context("工作区不存在或已清理")?;
                Ok(PathBuf::from(field(&space, "dir")?))
            }
            None => Ok(PathBuf::from(root)),
        }
    })?;
    let root = Path::new(root);
    ensure!(root.is_absolute() && dir.is_dir(), "目录不存在或无法访问");
    let real = nsh_core::access::canonicalize(&dir)?;
    ensure!(real == dir, "目录路径已变化或包含链接");
    if worktree.is_some() {
        ensure!(
            is_managed_worktree_dir(st, root, &real) && worktree_registered(root, &real)?,
            "工作区不属于此仓库"
        );
    } else {
        let top = git(root, &["rev-parse", "--show-toplevel"])?;
        ensure!(Path::new(&top) == root, "仓库根目录已更改");
    }
    Ok(real)
}
fn worktree_is_busy(st: &State, requirement: &str, wid: &str, task: Option<&str>) -> bool {
    if task.is_some() {
        st.is_busy(requirement, wid)
    } else {
        st.is_busy(requirement, "candidate") || st.is_busy(requirement, "candidate-review")
    }
}
fn has_pending_pick(dir: &Path) -> bool {
    // Read the linked worktree's marker without spawning Git on every snapshot.
    let link = match fs::read_to_string(dir.join(".git")) {
        Ok(link) => link,
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    let Some(admin) = link.trim_end().strip_prefix("gitdir: ") else {
        return false;
    };
    dir.join(admin)
        .join("CHERRY_PICK_HEAD")
        .try_exists()
        .unwrap_or(true)
}
fn worktree_registered(root: &Path, dir: &Path) -> Result<bool> {
    let list = git(root, &["worktree", "list", "--porcelain", "-z"])?;
    ensure!(list.starts_with("worktree "), "无法确认 Git 工作树登记状态");
    let target = std::path::absolute(dir)?;
    for path in list.split('\0').filter_map(|s| s.strip_prefix("worktree ")) {
        let registered = std::path::absolute(path)?;
        if registered == target
            || (cfg!(windows)
                && registered
                    .as_os_str()
                    .eq_ignore_ascii_case(target.as_os_str()))
        {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn remove_worktree_dir(st: &State, root: &Path, dir: &Path) -> Result<()> {
    ensure!(is_managed_worktree_dir(st, root, dir), "工作区路径无效");
    if worktree_registered(root, dir)? {
        ensure!(!dir.is_symlink(), "工作区路径无效");
        let path = dir.to_str().context("工作区路径无效")?;
        if let Err(err) = git(root, &["worktree", "remove", "--force", path])
            && (!err.to_string().ends_with(" is not a working tree")
                || worktree_registered(root, dir)?)
        {
            return Err(err);
        }
    }
    if let Some(parent) = dir.parent() {
        let _ = fs::remove_dir(parent);
        if let Some(grand) = parent.parent()
            && grand.file_name().and_then(|n| n.to_str()) == Some(".worktrees")
        {
            let _ = fs::remove_dir(grand);
        }
    }
    Ok(())
}
pub(super) fn delete_worktree_rows(
    st: &State,
    root: &str,
    removed: &[(String, String)],
) -> Result<()> {
    if removed.is_empty() {
        return Ok(());
    }
    st.write(root, |db| {
        for (wid, dir) in removed {
            db.execute("DELETE FROM worktrees WHERE id=?", [wid])?;
            db.execute("UPDATE tasks SET dir=NULL WHERE dir=?", [dir])?;
            db.execute("UPDATE sessions SET dir=NULL WHERE dir=?", [dir])?;
        }
        Ok(())
    })
}
pub(super) fn query_spaces(
    db: &Connection,
    st: &State,
    root: &str,
    worktree: Option<&str>,
) -> Result<Vec<Value>> {
    let mut spaces = rows(
        db,
        "SELECT w.id,w.dir,w.requirement,w.task,s.goal,coalesce(t.stage,'候选') status,
                CASE
                  WHEN (t.id IS NOT NULL AND t.state='running' AND t.current_attempt=w.id)
                    OR (w.task IS NULL AND s.dir=w.dir AND (s.state='building' OR cr.status='running' OR json_extract(cr.submission,'$.status')='pending'))
                    OR s.state='deleting'
                  THEN 1 ELSE 0
                END active,
                CASE
                  WHEN (t.id IS NOT NULL AND t.state IN ('running','sleeping') AND t.current_attempt=w.id)
                    OR (w.task IS NULL AND s.state='building' AND s.dir=w.dir)
                    OR s.state='deleting'
                    OR (w.task IS NULL AND s.candidate IS NOT NULL AND s.dir=w.dir)
                    OR (w.task IS NULL AND w.artifact IS NOT NULL AND w.artifact=(
                        SELECT e.event->>'$.candidate' FROM timeline e WHERE e.requirement=s.id
                        AND e.event->>'$.kind'='simplification_checkpoint' AND e.event->>'$.rev'=s.rev
                        ORDER BY e.id DESC LIMIT 1))
                  THEN 0
                  WHEN w.task IS NULL AND s.dir=w.dir AND s.state='failed' AND s.candidate IS NULL
                  THEN NULL
                  ELSE 1
                END idle
         FROM worktrees w
         JOIN sessions s ON s.id=w.requirement
         LEFT JOIN tasks t ON t.id=w.task
         LEFT JOIN candidate_reviews cr ON cr.requirement=s.id AND cr.rev=s.rev AND cr.base=s.base AND cr.candidate=s.candidate
         WHERE s.root=? AND (? IS NULL OR w.id=?)
         ORDER BY w.rowid",
        params![root, worktree, worktree],
    )?;
    for space in &mut spaces {
        let req = space["requirement"].as_str().unwrap_or("");
        let wid = space["id"].as_str().unwrap_or("");
        let task = space["task"].as_str();
        if worktree_is_busy(st, req, wid, task) {
            space["active"] = json!(1);
            space["idle"] = json!(0);
        } else if space["idle"].is_null() {
            let dir = Path::new(field(space, "dir")?);
            space["idle"] = json!(i32::from(!has_pending_pick(dir)));
        }
    }
    Ok(spaces)
}
