use super::*;

fn session_with_worktree() -> Result<(Repository, std::path::PathBuf)> {
    let mut h = Repository::new()?;
    h.s = "s".into();
    let root = Path::new(&h.root);
    let dir = repo::worktree_dir(&h.st, root, "integration", "candidate", "12345678");
    let path = dir.to_str().unwrap();
    git(root, &["worktree", "add", "--detach", path, "HEAD"])?;
    h.st.write(&h.root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base) VALUES('s',?,'goal','main','base')",
            [&h.root],
        )?;
        db.execute(
            "INSERT INTO worktrees(id,requirement,dir,base) VALUES('w','s',?,'base')",
            [path],
        )?;
        Ok(())
    })?;
    Ok((h, dir))
}

#[test]
fn directory_open_requires_a_listed_repo_and_its_registered_worktree() -> Result<()> {
    let (h, dir) = session_with_worktree()?;
    let root = Path::new(&h.root);
    assert_eq!(repo::repository_directory(&h.st, &h.root, None)?, root);
    assert_eq!(repo::repository_directory(&h.st, &h.root, Some("w"))?, dir);
    assert!(repo::repository_directory(&h.st, &h.root, Some("unknown")).is_err());
    git(root, &["worktree", "remove", dir.to_str().unwrap()])?;
    fs::create_dir(&dir)?;
    assert!(repo::repository_directory(&h.st, &h.root, Some("w")).is_err());
    h.st.write_silent(|db| {
        db.execute("DELETE FROM listed_projects WHERE root=?", [&h.root])?;
        Ok(())
    })?;
    assert!(repo::repository_directory(&h.st, &h.root, None).is_err());
    Ok(())
}

#[test]
fn schema_rejects_incompatible_databases_without_modifying_data() -> Result<()> {
    for version in [0, 103, 119, 120, crate::state::SCHEMA + 1] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("workbench.sqlite");
        let db = rusqlite::Connection::open(&path)?;
        db.execute_batch("CREATE TABLE saved(n INTEGER); INSERT INTO saved VALUES(42);")?;
        db.pragma_update(None, "user_version", version)?;
        drop(db);

        let error = State::open(dir.path())
            .err()
            .context("不应打开不兼容的数据库")?;
        assert!(error.to_string().contains("数据库版本不兼容"));
        let db = rusqlite::Connection::open(&path)?;
        let actual: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        assert_eq!(actual, version);
        assert_eq!(
            db.query_row("SELECT n FROM saved", [], |r| r.get::<_, i64>(0))?,
            42
        );
        assert!(
            !db.prepare("SELECT 1 FROM sqlite_schema WHERE name='sessions'")?
                .exists([])?
        );
    }
    Ok(())
}
