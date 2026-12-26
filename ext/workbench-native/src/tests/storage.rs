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

#[test]
fn schema_upgrades_131_to_132_persists_timeline_outputs_and_cascades_fts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let fresh_dir = tempfile::tempdir()?;
    let fresh_st = State::open(fresh_dir.path())?;

    // Build a faithful schema-131 database without timeline_outputs / timeline_outputs_fts.
    drop(State::open(dir.path())?);
    let db_path = dir.path().join("workbench.sqlite");
    let db = rusqlite::Connection::open(&db_path)?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(
        r#"DROP TRIGGER timeline_outputs_fts_ai;
         DROP TRIGGER timeline_outputs_fts_ad;
         DROP TRIGGER timeline_outputs_fts_au;
         DROP TRIGGER session_canvases_fts_ai;
         DROP TRIGGER session_canvases_fts_ad;
         DROP TRIGGER session_canvases_fts_au;
         DROP TRIGGER session_canvases_fts_vi;
         DROP TABLE session_canvases_fts;
         DROP TABLE session_canvas_render_cache;
         DROP TABLE session_canvas_versions;
         DROP TABLE session_canvases;
         DROP TABLE timeline_outputs_fts;
         DROP TABLE timeline_outputs;
         DROP TRIGGER timeline_fts_ad;
         CREATE TRIGGER timeline_fts_ad AFTER DELETE ON timeline BEGIN
            DELETE FROM timeline_fts WHERE rowid=OLD.id;
         END;
         DROP TRIGGER sessions_fts_bd;
         CREATE TRIGGER sessions_fts_bd BEFORE DELETE ON sessions BEGIN
            DELETE FROM messages_fts WHERE requirement=OLD.id;
            DELETE FROM board_posts_fts WHERE requirement=OLD.id;
            DELETE FROM timeline_fts WHERE requirement=OLD.id;
         END;
         DROP TRIGGER projects_fts_bd;
         CREATE TRIGGER projects_fts_bd BEFORE DELETE ON projects BEGIN
            DELETE FROM repo_memories_fts WHERE root=OLD.root;
            DELETE FROM messages_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
            DELETE FROM board_posts_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
            DELETE FROM timeline_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
         END;
         INSERT INTO projects(root) VALUES('/repo131'), ('/repo-del');
         INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
           ('s131', '/repo131', 'schema 131 migration test', 'running', 1, 'main', 'base1'),
           ('s-del-sess', '/repo131', 'session cascade delete', 'running', 1, 'main', 'base1'),
           ('s-del-proj', '/repo-del', 'project cascade delete', 'running', 1, 'main', 'base1');
         INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
           ('s131', NULL, NULL, 1000, '{"kind":"summary","text":"legacy v131 event"}');"#,
    )?;
    db.pragma_update(None, "user_version", 131)?;
    drop(db);

    let assert_fk_clean = |conn: &rusqlite::Connection| -> Result<()> {
        let fk_enabled: i64 = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
        assert_eq!(fk_enabled, 1);
        assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
        Ok(())
    };
    let table_columns = |conn: &rusqlite::Connection, table: &str| -> Result<Vec<String>> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let cols = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(cols)
    };
    let schema132_triggers_sql = |conn: &rusqlite::Connection| -> Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare(
            "SELECT name, sql FROM sqlite_schema
             WHERE type = 'trigger'
               AND name IN (
                 'timeline_outputs_fts_ai',
                 'timeline_outputs_fts_ad',
                 'timeline_outputs_fts_au',
                 'timeline_fts_ad',
                 'sessions_fts_bd',
                 'projects_fts_bd'
               )
             ORDER BY name",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let name: String = r.get(0)?;
                let sql: String = r.get(1)?;
                let normalized = sql.split_whitespace().collect::<Vec<_>>().join(" ");
                Ok((name, normalized))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    };

    let st = State::open(dir.path())?;
    let (keep_id, single_del_id, sess_del_id, proj_del_id) = st.write_silent(|db| {
        let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        assert_eq!(ver, crate::state::SCHEMA);
        assert_eq!(crate::state::SCHEMA, 133);
        assert_fk_clean(db)?;

        fresh_st.read(|fresh_db| {
            for table in ["timeline_outputs", "timeline_outputs_fts"] {
                assert_eq!(
                    table_columns(db, table)?,
                    table_columns(fresh_db, table)?,
                    "column mismatch on {table} after 131->132 upgrade"
                );
            }
            let has_index: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='timeline_outputs_session')",
                [],
                |r| r.get(0),
            )?;
            assert!(has_index, "missing timeline_outputs_session index");
            assert_eq!(
                schema132_triggers_sql(db)?,
                schema132_triggers_sql(fresh_db)?,
                "schema 132 trigger SQL mismatch"
            );
            Ok(())
        })?;

        let keep_id = repo::log_returning_id(
            db,
            "s131",
            Some("t1"),
            Some("a1"),
            &json!({
                "kind": "command",
                "command": "cargo check",
                "output": "short tail",
                "_fullOutput": "surviving command output KeepOutputToken::132"
            }),
        )?;
        let keep_raw: String =
            db.query_row("SELECT event FROM timeline WHERE id=?1", [keep_id], |r| r.get(0))?;
        let keep_ev: Value = serde_json::from_str(&keep_raw)?;
        assert!(keep_ev.get("_fullOutput").is_none());
        assert_eq!(keep_ev["hasFullOutput"], json!(true));
        assert_eq!(
            keep_ev["fullOutputChars"],
            json!("surviving command output KeepOutputToken::132".chars().count())
        );

        // Verify timeline_outputs_fts_au trigger updates FTS index in place.
        let single_del_id = repo::log_with_output(
            db,
            "s131",
            None,
            Some("verify-del"),
            &json!({"kind": "verification", "status": "failed", "command": "cargo test"}),
            Some("BeforeUpdateToken::OldValue"),
        )?;
        db.execute(
            "UPDATE timeline_outputs SET content = 'AfterUpdateToken::NewValue' WHERE timeline_id = ?1",
            [single_del_id],
        )?;
        let old_hits: i64 = db.query_row(
            "SELECT count(*) FROM timeline_outputs_fts WHERE timeline_outputs_fts MATCH '\"BeforeUpdateToken\"'",
            [],
            |r| r.get(0),
        )?;
        let new_hits: i64 = db.query_row(
            "SELECT count(*) FROM timeline_outputs_fts WHERE timeline_outputs_fts MATCH '\"AfterUpdateToken\"'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!((old_hits, new_hits), (0, 1));

        let sess_del_id = repo::log_with_output(
            db,
            "s-del-sess",
            None,
            Some("verify-s"),
            &json!({"kind": "verification", "status": "failed"}),
            Some("SessionCascadeToken::DelSess"),
        )?;
        let proj_del_id = repo::log_with_output(
            db,
            "s-del-proj",
            None,
            Some("verify-p"),
            &json!({"kind": "verification", "status": "failed"}),
            Some("ProjectCascadeToken::DelProj"),
        )?;
        Ok((keep_id, single_del_id, sess_del_id, proj_del_id))
    })?;
    drop(st);
    drop(fresh_st);

    // Re-run 131->132 migration to verify idempotency and FTS backfill without duplicates.
    let db = rusqlite::Connection::open(&db_path)?;
    db.pragma_update(None, "user_version", 131)?;
    drop(db);

    let reopened = State::open(dir.path())?;
    reopened.write_silent(|db| {
        let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        assert_eq!(ver, crate::state::SCHEMA);
        assert_fk_clean(db)?;

        let out_count: i64 =
            db.query_row("SELECT count(*) FROM timeline_outputs", [], |r| r.get(0))?;
        let fts_count: i64 =
            db.query_row("SELECT count(*) FROM timeline_outputs_fts", [], |r| r.get(0))?;
        assert_eq!((out_count, fts_count), (4, 4));

        // 1. Single timeline row deletion cascades timeline_outputs and cleans timeline_outputs_fts.
        db.execute("DELETE FROM timeline WHERE id = ?1", [single_del_id])?;
        let single_out: i64 = db.query_row(
            "SELECT count(*) FROM timeline_outputs WHERE timeline_id = ?1",
            [single_del_id],
            |r| r.get(0),
        )?;
        let single_fts: i64 = db.query_row(
            "SELECT count(*) FROM timeline_outputs_fts WHERE rowid = ?1",
            [single_del_id],
            |r| r.get(0),
        )?;
        assert_eq!((single_out, single_fts), (0, 0));

        // 2. Session deletion cascades timeline_outputs and triggers sessions_fts_bd cleanup.
        db.execute("DELETE FROM sessions WHERE id = 's-del-sess'", [])?;
        let sess_out: i64 = db.query_row(
            "SELECT count(*) FROM timeline_outputs WHERE timeline_id = ?1",
            [sess_del_id],
            |r| r.get(0),
        )?;
        let sess_fts: i64 = db.query_row(
            "SELECT count(*) FROM timeline_outputs_fts WHERE requirement = 's-del-sess'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!((sess_out, sess_fts), (0, 0));

        // 3. Project deletion cascades sessions/timeline/timeline_outputs and triggers projects_fts_bd cleanup.
        db.execute("DELETE FROM projects WHERE root = '/repo-del'", [])?;
        let proj_out: i64 = db.query_row(
            "SELECT count(*) FROM timeline_outputs WHERE timeline_id = ?1",
            [proj_del_id],
            |r| r.get(0),
        )?;
        let proj_fts: i64 = db.query_row(
            "SELECT count(*) FROM timeline_outputs_fts WHERE requirement = 's-del-proj'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!((proj_out, proj_fts), (0, 0));

        // Surviving record in s131 remains intact and searchable.
        let keep_fts: i64 = db.query_row(
            "SELECT count(*) FROM timeline_outputs_fts WHERE rowid = ?1 AND timeline_outputs_fts MATCH '\"KeepOutputToken::132\"'",
            [keep_id],
            |r| r.get(0),
        )?;
        assert_eq!(keep_fts, 1);
        assert_fk_clean(db)?;
        Ok(())
    })
}
