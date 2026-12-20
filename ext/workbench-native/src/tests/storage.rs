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
fn delete_session_preserves_unregistered_directory_and_can_be_repeated() -> Result<()> {
    let (h, dir) = session_with_worktree()?;
    git(
        Path::new(&h.root),
        &["worktree", "remove", dir.to_str().unwrap()],
    )?;
    fs::create_dir(&dir)?;
    fs::write(dir.join("keep"), "unrelated")?;

    for _ in 0..2 {
        let snap = h.action("delete", None)?;
        assert_eq!(snap["requirements"], json!([]));
        assert_eq!(snap["spaces"], json!([]));
        assert_eq!(fs::read_to_string(dir.join("keep"))?, "unrelated");
    }
    Ok(())
}

#[test]
fn delete_session_rejects_unmanaged_paths_before_skipping_stale_entries() -> Result<()> {
    let (h, dir) = session_with_worktree()?;
    let outside = Path::new(&h.root).join("outside");
    fs::create_dir(&outside)?;
    h.st.write(&h.root, |db| {
        db.execute(
            "UPDATE worktrees SET dir=? WHERE id='w'",
            [outside.to_str()],
        )?;
        Ok(())
    })?;
    let err = h.action("delete", None).unwrap_err();
    assert_eq!(err.to_string(), "工作区路径无效");
    assert!(outside.is_dir());
    assert!(dir.join(".git").is_file());
    Ok(())
}

#[test]
fn remote_storage_upload_rollback_replay_and_cascade() -> Result<()> {
    use crate::remote_storage::{Device, request};
    let h = Repository::new()?;
    confirm_test_devices(&h.st)?;
    let rpc = |route, body| request(&h.st, &PHONE, route, body);
    let upload = rpc(
        "/attachments/upload",
        json!({"name":"日志.txt","mime":"text/plain","data":"//5BAA0ACgBCAA=="}),
    )?;
    let handle = field(&upload, "handle")?;
    let path = h.st.dir.join("uploaded-files").join(handle);
    let body = json!({"root":h.root,"action":"discuss","agents":mixed_agents(),"id":"stable","attachments":[handle]});
    let other = Device {
        id: "other",
        public_key: "other-key",
    };
    assert!(request(&h.st, &other, "/coordinator", body.clone()).is_err());
    assert!(request(&h.st, &other, "/attachments/cancel", upload.clone()).is_err());
    assert!(
        rpc(
            "/coordinator",
            json!({"root":h.root,"action":"discuss","agents":mixed_agents(),"id":"bad-path","attachments":[path],"text":""})
        )
        .is_err()
    );
    h.st.write_silent(|db| {
        Ok(db.execute_batch(
            "CREATE TRIGGER reject_save BEFORE INSERT ON receipts
        BEGIN SELECT RAISE(ABORT,'test rollback'); END",
        )?)
    })?;
    assert!(rpc("/coordinator", body.clone()).is_err());
    assert!(path.is_file());
    assert_eq!(h.snap()?["messages"], json!([]));
    h.st.write_silent(|db| Ok(db.execute_batch("DROP TRIGGER reject_save")?))?;
    h.answers.lock().unwrap().push(decision("reply", json!([])));
    let saved = rpc("/coordinator", body.clone())?;
    assert!(!path.exists());
    let rid = field(&saved, "requirement")?;
    h.st.drain(rid);
    assert_eq!(rpc("/coordinator", body)?["requirement"], rid);
    assert!(rpc("/attachments/cancel", upload).is_err());
    let metadata: Value = serde_json::from_str(field(&saved["messages"][0], "attachments")?)?;
    assert_eq!(metadata[0]["name"], "日志.txt");
    assert!(metadata[0].get("content").is_none());
    h.st.read(|db| {
        assert_eq!(
            db.query_row("SELECT content FROM message_files", [], |r| r
                .get::<_, String>(0))?,
            "A\nB"
        );
        Ok(())
    })?;
    let delete = json!({"root":h.root,"action":"delete","requirement":rid});
    rpc("/coordinator", delete.clone())?;
    assert_eq!(rpc("/coordinator", delete)?["requirements"], json!([]));
    h.st.read(|db| {
        assert_eq!(
            db.query_row("SELECT count(*) FROM message_files", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    })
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
