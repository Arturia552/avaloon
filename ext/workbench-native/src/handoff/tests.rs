use super::{
    coordinator_hydration_prompt_section, create_incremental_bundle,
    hydration::WORKER_HYDRATION_MAX_CHARS,
    hydration_prompt_section, receive_session,
    remap::{remap_inline_refs, remap_observation_source_ref, remap_watermark},
    transfer::export_session_package,
};
use crate::{
    project::git,
    repo,
    state::{State, now, rows},
};
use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashMap, fs};

#[test]
fn export_and_receive_session_preserve_message_timing_fields_and_nulls() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    for dir in [&repo_a, &repo_b] {
        fs::create_dir(dir)?;
        git(dir, &["init", "-b", "main"])?;
        git(dir, &["config", "user.name", "Test"])?;
        git(dir, &["config", "user.email", "test@example.com"])?;
    }
    fs::write(repo_a.join("a.txt"), "base\n")?;
    git(&repo_a, &["add", "."])?;
    git(&repo_a, &["commit", "-m", "base"])?;
    let base = git(&repo_a, &["rev-parse", "HEAD"])?;
    let root_a = git(&repo_a, &["rev-parse", "--show-toplevel"])?;
    let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;
    let bundle = create_incremental_bundle(&repo_a, std::slice::from_ref(&base), &[])?;

    let st_a = State::open(&tmp.path().join("state-a"))?;
    let st_b = State::open(&tmp.path().join("state-b"))?;
    st_a.write(&root_a, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root_a])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,branch,base,read_only) VALUES('s-timing',?,'计时迁移','draft','main',?,1)",
            params![&root_a, &base],
        )?;
        db.execute(
            "INSERT INTO messages(id,requirement,role,content,created_at,analysis_duration_ms)
             VALUES(11,'s-timing','user','旧消息',NULL,NULL)",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,created_at,analysis_duration_ms)
             VALUES('s-timing','user','新消息',1700000001000,NULL)",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,created_at,analysis_duration_ms)
             VALUES('s-timing','lead','协调员回复',1700000002500,1500)",
            [],
        )?;
        repo::log(db, "s-timing", None, Some("analysis"), &json!({
            "kind":"coordinator_call","thread":"outbound-thread","turnId":"local-turn","input":12
        }))?;
        db.execute(
            "UPDATE sessions SET question=? WHERE id='s-timing'",
            [json!({"sourceMessages":[11],"prompt":"哪个任务？","options":["甲","乙"],"mode":"single"})],
        )?;
        db.execute(
            "UPDATE messages SET target_task_id='t',delivery_status='agentReceived',
             delivery_attempt='second',task_instruction='保留列名',correction=? WHERE id=12",
            [json!({"retryCount":1,"missedAttempts":["first"],"sourceMessages":[11]})],
        )?;
        Ok(())
    })?;
    st_b.write(&root_b, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root_b])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,branch,base) VALUES('s-timing',?,'旧会话','handed_off','main',?)",
            params![root_b, base],
        )?;
        db.execute_batch(
            "INSERT INTO coordinator_threads VALUES('s-timing','codex',NULL,'old-thread',2,1,'{}',1);
             INSERT INTO coordinator_usage VALUES('s-timing','codex','old-thread','{}');",
        )?;
        Ok(())
    })?;

    let (pkg, _, _) = export_session_package(&st_a, &root_a, "s-timing")?;
    assert!(!pkg.to_string().contains("outbound-thread"));
    assert!(!pkg.to_string().contains("local-turn"));
    let exported = pkg["messages"].as_array().unwrap();
    assert_eq!(exported.len(), 3);
    assert!(exported[0]["created_at"].is_null());
    assert!(exported[0]["analysis_duration_ms"].is_null());
    assert_eq!(exported[1]["created_at"], 1_700_000_001_000_i64);
    assert!(exported[1]["analysis_duration_ms"].is_null());
    assert_eq!(exported[2]["created_at"], 1_700_000_002_500_i64);
    assert_eq!(exported[2]["analysis_duration_ms"], 1500);

    receive_session(
        &st_b,
        &json!({
            "sourcePcId": "pc-a",
            "targetRoot": root_b,
            "package": pkg,
        }),
        Some(bundle),
    )?;

    st_b.read(|db| {
        assert!(repo::session_read_only(&repo::session(db, "s-timing")?));
        assert!(repo::coordinator::storage::load(db, "s-timing")?.is_none());
        assert!(repo::coordinator::storage::load_usage(db, "s-timing", "codex", "old-thread")?.is_none());
        let calls = repo::coordinator::usage::calls(db, "s-timing", "analysis")?;
        assert_eq!(calls[0]["input"], 12);
        let session = repo::session(db, "s-timing")?;
        assert_eq!(session["question"]["sourceMessages"], json!([1]));
        let corrections = repo::corrections::for_task(db, "s-timing", "t")?;
        assert_eq!(corrections[0]["id"], 2);
        assert_eq!(corrections[0]["instruction"], "保留列名");
        assert_eq!(corrections[0]["deliveryStatus"], "queuedForNextRun");
        assert_eq!(corrections[0]["deliveryAttempt"], "second");
        assert_eq!(corrections[0]["correction"]["missedAttempts"], json!(["first"]));
        assert_eq!(corrections[0]["correction"]["sourceMessages"], json!([1]));
        let imported = rows(
            db,
            "SELECT content,created_at,analysis_duration_ms FROM messages WHERE requirement='s-timing' ORDER BY id ASC",
            [],
        )?;
        assert_eq!(
            imported,
            vec![
                json!({"content": "旧消息", "created_at": null, "analysis_duration_ms": null}),
                json!({"content": "新消息", "created_at": 1_700_000_001_000_i64, "analysis_duration_ms": null}),
                json!({"content": "协调员回复", "created_at": 1_700_000_002_500_i64, "analysis_duration_ms": 1500}),
            ]
        );
        Ok(())
    })
}

#[test]
fn handoff_exports_and_restores_board_post_files_and_merges_active_repo_memories() -> Result<()>
{
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    let tmp = tempfile::tempdir()?;
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    for dir in [&repo_a, &repo_b] {
        fs::create_dir(dir)?;
        git(dir, &["init", "-b", "main"])?;
        git(dir, &["config", "user.name", "Test"])?;
        git(dir, &["config", "user.email", "test@example.com"])?;
    }
    fs::write(repo_a.join("a.txt"), "base\n")?;
    git(&repo_a, &["add", "."])?;
    git(&repo_a, &["commit", "-m", "base"])?;
    let base = git(&repo_a, &["rev-parse", "HEAD"])?;
    let root_a = git(&repo_a, &["rev-parse", "--show-toplevel"])?;
    let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;
    let bundle = create_incremental_bundle(&repo_a, std::slice::from_ref(&base), &[])?;

    let st_a = State::open(&tmp.path().join("state-a"))?;
    let st_b = State::open(&tmp.path().join("state-b"))?;

    let mut png_buf = Cursor::new(Vec::new());
    RgbImage::from_pixel(5, 4, Rgb([90, 180, 70])).write_to(&mut png_buf, ImageFormat::Png)?;
    let png_bytes = png_buf.into_inner();
    let png_att = repo::board::attachments::validate_attachment_bytes(
        "wireframe.png",
        "",
        png_bytes.clone(),
    )?;
    let txt_att = repo::board::attachments::validate_attachment_bytes(
        "api.md",
        "",
        b"GET /memory/list".to_vec(),
    )?;

    let limits = repo::board::BoardCircuitLimits::default();
    let (old_img_path, active_mem_id, newer_local_id, lww_id) = st_a.write(&root_a, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root_a])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('s-handoff',?,'带附件与记忆迁移','draft',1,'main',?),
                   ('s-other-a',?,'另一会话','draft',1,'main',?)",
            params![&root_a, &base, &root_a, &base],
        )?;
        let post = repo::board::create_post_with_attachments(
            db,
            &repo::board::BoardPostInput {
                requirement: "s-handoff".into(),
                rev: Some(1),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Contract,
                body: "前端契约附设计图".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &[png_att, txt_att],
            &limits,
        )?;
        let other_post = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: "s-other-a".into(),
                rev: Some(1),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Notice,
                body: "其他会话帖".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;

        // Promoted active memory linked to s-handoff post -> source_post_id should remap cleanly.
        let promoted = repo::memory::promote_board_post(
            db,
            &root_a,
            "s-handoff",
            post.id,
            &repo::memory::PromoteBoardPostInput {
                tags: vec!["ui".into()],
                ..Default::default()
            },
        )?;
        // Active memory promoted from another session -> source_post_id must not dangle/collide on PC B.
        let from_other = repo::memory::promote_board_post(
            db,
            &root_a,
            "s-other-a",
            other_post.id,
            &repo::memory::PromoteBoardPostInput::default(),
        )?;
        // Active memory that will be older than PC B's local version.
        let stale_on_a = repo::memory::create(
            db,
            &root_a,
            &repo::memory::CreateRepoMemoryInput {
                kind: repo::memory::RepoMemoryKind::Convention,
                title: "本地更新优先".into(),
                body: "PC A 旧版本".into(),
                tags: vec![],
                pinned: false,
                status: Some(repo::memory::RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        db.execute(
            "UPDATE repo_memories SET created_at = 100, updated_at = 100 WHERE id = ?1",
            [&stale_on_a.id],
        )?;
        // Active memory that will be newer than PC B's local version (LWW updates PC B).
        let newer_on_a = repo::memory::create(
            db,
            &root_a,
            &repo::memory::CreateRepoMemoryInput {
                kind: repo::memory::RepoMemoryKind::Architecture,
                title: "远端更新覆盖".into(),
                body: "PC A 新版本".into(),
                tags: vec!["sync".into()],
                pinned: true,
                status: Some(repo::memory::RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        db.execute(
            "UPDATE repo_memories SET created_at = 100, updated_at = 500 WHERE id = ?1",
            [&newer_on_a.id],
        )?;
        // Non-active memories (proposed & archived) must NOT be exported.
        let _proposed = repo::memory::propose_memory(
            db,
            &root_a,
            &repo::memory::ProposeRepoMemoryInput {
                kind: repo::memory::RepoMemoryKind::Pitfall,
                title: "未审批提议".into(),
                body: "不应随迁移同步".into(),
                tags: vec![],
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: repo::board::BoardAuthorKind::Worker,
                author_key: "worker-1".into(),
            },
        )?;
        let _archived = repo::memory::create(
            db,
            &root_a,
            &repo::memory::CreateRepoMemoryInput {
                kind: repo::memory::RepoMemoryKind::Workflow,
                title: "已归档记忆".into(),
                body: "不应随迁移同步".into(),
                tags: vec![],
                pinned: false,
                status: Some(repo::memory::RepoMemoryStatus::Archived),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        let _ = from_other;
        Ok((
            post.attachments[0].path.clone(),
            promoted.id,
            stale_on_a.id,
            newer_on_a.id,
        ))
    })?;

    // Seed PC B with shifting board_posts + two conflicting memory IDs (one newer, one older).
    st_b.write(&root_b, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root_b])?;
        db.execute("INSERT INTO listed_projects VALUES(?)", [&root_b])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('s-noise-b',?,'占位','running',1,'main',?),
                   ('s-other-a',?,'同名他会话','running',1,'main',?)",
            params![&root_b, &base, &root_b, &base],
        )?;
        db.execute(
            "INSERT INTO board_posts(id,requirement,rev,author_kind,author_key,kind,body,mentions,pinned,created_at)
             VALUES(80,'s-noise-b',1,'coordinator','coordinator','notice','noise','[]',0,10)",
            [],
        )?;
        db.execute(
            "INSERT INTO repo_memories(id,root,kind,status,title,body,tags,pinned,author_kind,author_key,created_at,updated_at)
             VALUES(?1,?2,'convention','active','本地更新优先','PC B 新版本','[]',0,'user','user',100,900),
                   (?3,?2,'architecture','active','远端更新覆盖','PC B 旧版本','[]',0,'user','user',100,200)",
            params![&newer_local_id, &root_b, &lww_id],
        )?;
        Ok(())
    })?;

    let (pkg, _, _) = export_session_package(&st_a, &root_a, "s-handoff")?;
    assert_eq!(pkg["boardPostFiles"].as_array().unwrap().len(), 2);
    let exported_memories = pkg["repoMemories"].as_array().unwrap();
    assert_eq!(exported_memories.len(), 4);
    assert!(
        exported_memories
            .iter()
            .all(|m| m["status"] == "active")
    );

    receive_session(
        &st_b,
        &json!({
            "sourcePcId": "pc-a",
            "targetRoot": root_b,
            "package": pkg.clone(),
        }),
        Some(bundle.clone()),
    )?;

    let new_img_path = st_b.read(|db| {
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);

        let posts = repo::board::list_all_posts(db, "s-handoff")?;
        assert_eq!(posts.len(), 1);
        assert!(posts[0].id > 80);
        assert_eq!(posts[0].attachments.len(), 2);
        assert_ne!(posts[0].attachments[0].path, old_img_path);
        assert_eq!(posts[0].attachments[0].name, "wireframe.png");
        assert_eq!(posts[0].attachments[0].mime, "image/png");
        assert_eq!(posts[0].attachments[1].name, "api.md");

        let files = repo::board::attachments::load_session_files(db, "s-handoff")?;
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].post_id, posts[0].id);
        assert_eq!(files[0].decode_bytes()?, png_bytes);
        assert_eq!(files[1].content, "GET /memory/list");

        // Check merged memories: 4 active total, LWW preserved PC B's newer edit & updated PC B's older edit.
        let mems = repo::memory::list(db, &root_b, &repo::memory::RepoMemoryQuery::default())?;
        assert_eq!(mems.len(), 4);

        let promoted_b = repo::memory::get(db, &root_b, &active_mem_id)?.expect("promoted");
        assert_eq!(promoted_b.source_session_id.as_deref(), Some("s-handoff"));
        assert_eq!(promoted_b.source_post_id, Some(posts[0].id));

        let kept_local = repo::memory::get(db, &root_b, &newer_local_id)?.expect("local newer");
        assert_eq!(kept_local.body, "PC B 新版本");

        let updated_remote = repo::memory::get(db, &root_b, &lww_id)?.expect("remote newer");
        assert_eq!(updated_remote.body, "PC A 新版本");
        assert!(updated_remote.pinned);

        let from_other_b = mems
            .iter()
            .find(|m| m.body == "其他会话帖")
            .expect("from_other");
        assert_eq!(from_other_b.source_post_id, None);

        Ok(posts[0].attachments[0].path.clone())
    })?;

    // Target PC can immediately preview restored board-file:<new_id> attachment.
    let preview = crate::files::attachment(
        &st_b,
        "/attachments/preview",
        &json!({"path": new_img_path}),
    )?;
    assert_eq!(preview["mime"], "image/png");

    // Re-importing the exact same package is idempotent (no duplicate memories or orphaned board files).
    receive_session(
        &st_b,
        &json!({
            "sourcePcId": "pc-a",
            "targetRoot": root_b,
            "package": pkg,
        }),
        Some(bundle),
    )?;
    st_b.read(|db| {
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        let mems = repo::memory::list(db, &root_b, &repo::memory::RepoMemoryQuery::default())?;
        assert_eq!(mems.len(), 4);
        let posts = repo::board::list_all_posts(db, "s-handoff")?;
        assert_eq!(posts.len(), 1);
        assert!(posts[0].id > 80);
        assert_eq!(posts[0].attachments.len(), 2);
        assert_ne!(posts[0].attachments[0].path, new_img_path);
        let files = repo::board::attachments::load_session_files(db, "s-handoff")?;
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].post_id, posts[0].id);
        Ok(())
    })
}

#[test]
fn watermark_and_source_ref_remapping_handles_exact_floor_missing_and_inline_refs() {
    let msg_map = HashMap::from([(10, 101), (15, 102)]);
    let post_map = HashMap::from([(2, 207), (5, 209)]);
    let tl_map = HashMap::from([(1, 50), (3, 51), (5, 52)]);

    // Watermark remapping: zero/negative, exact, filtered floor, overshoot, undershoot, empty map.
    assert_eq!(remap_watermark(0, &tl_map), 0);
    assert_eq!(remap_watermark(-5, &tl_map), 0);
    assert_eq!(remap_watermark(3, &tl_map), 51);
    assert_eq!(remap_watermark(4, &tl_map), 51);
    assert_eq!(remap_watermark(99, &tl_map), 52);
    assert_eq!(remap_watermark(1, &HashMap::from([(2, 50)])), 0);
    assert_eq!(remap_watermark(10, &HashMap::new()), 0);

    // source_ref remapping across all ObservationSourceType variants.
    use repo::capsule::ObservationSourceType;
    assert_eq!(
        remap_observation_source_ref(
            ObservationSourceType::BoardPost,
            Some("post:2"),
            &msg_map,
            &post_map,
            &tl_map,
        ),
        Some("post:207".into())
    );
    assert_eq!(
        remap_observation_source_ref(
            ObservationSourceType::BoardPost,
            Some("board_post:5"),
            &msg_map,
            &post_map,
            &tl_map,
        ),
        Some("board_post:209".into())
    );
    assert_eq!(
        remap_observation_source_ref(
            ObservationSourceType::BoardPost,
            Some("2"),
            &msg_map,
            &post_map,
            &tl_map,
        ),
        Some("207".into())
    );
    assert_eq!(
        remap_observation_source_ref(
            ObservationSourceType::BoardPost,
            Some("post:999"),
            &msg_map,
            &post_map,
            &tl_map,
        ),
        None
    );
    assert_eq!(
        remap_observation_source_ref(
            ObservationSourceType::Message,
            Some("msg:15"),
            &msg_map,
            &post_map,
            &tl_map,
        ),
        Some("msg:102".into())
    );
    assert_eq!(
        remap_observation_source_ref(
            ObservationSourceType::Message,
            Some("message:999"),
            &msg_map,
            &post_map,
            &tl_map,
        ),
        None
    );
    assert_eq!(
        remap_observation_source_ref(
            ObservationSourceType::Verification,
            Some("timeline:3"),
            &msg_map,
            &post_map,
            &tl_map,
        ),
        Some("timeline:51".into())
    );
    assert_eq!(
        remap_observation_source_ref(
            ObservationSourceType::Verification,
            Some("verify:build:s1:rev1:failed:deadbeef1234"),
            &msg_map,
            &post_map,
            &tl_map,
        ),
        Some("verify:build:s1:rev1:failed:deadbeef1234".into())
    );
    assert_eq!(
        remap_observation_source_ref(
            ObservationSourceType::Task,
            Some("task:t-api:att-1:summary"),
            &msg_map,
            &post_map,
            &tl_map,
        ),
        Some("task:t-api:att-1:summary".into())
    );

    // Inline reference remapping rewrites exact mapped tokens without corrupting unmapped or prefix-similar IDs.
    let text = "约束 [board#2 coordinator] 参考 [msg#10] 和 [tl#3]，保留 [board#20 other] 与 [unknown#2]";
    assert_eq!(
        remap_inline_refs(text, &msg_map, &post_map, &tl_map),
        "约束 [board#207 coordinator] 参考 [msg#101] 和 [tl#51]，保留 [board#20 other] 与 [unknown#2]"
    );
}

#[test]
fn handoff_exports_and_restores_capsule_observations_with_remapping_and_legacy_compat()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    for dir in [&repo_a, &repo_b] {
        fs::create_dir(dir)?;
        git(dir, &["init", "-b", "main"])?;
        git(dir, &["config", "user.name", "Test"])?;
        git(dir, &["config", "user.email", "test@example.com"])?;
    }
    fs::write(repo_a.join("a.txt"), "base\n")?;
    git(&repo_a, &["add", "."])?;
    git(&repo_a, &["commit", "-m", "base"])?;
    let base = git(&repo_a, &["rev-parse", "HEAD"])?;
    let root_a = git(&repo_a, &["rev-parse", "--show-toplevel"])?;
    let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;
    let bundle = create_incremental_bundle(&repo_a, std::slice::from_ref(&base), &[])?;

    let st_a = State::open(&tmp.path().join("state-a"))?;
    let st_b = State::open(&tmp.path().join("state-b"))?;
    let rid = "s-capsule-handoff";

    // Seed noise rows on PC B so all target IDs shift away from source IDs, plus stale capsule/observations.
    st_b.write(&root_b, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root_b])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('s-noise',?2,'占位','running',1,'main',?3),
                   (?1,?2,'旧遗留','handed_off',1,'main',?3)",
            params![rid, &root_b, &base],
        )?;
        for i in 1..=5 {
            db.execute(
                "INSERT INTO messages(id,requirement,role,content) VALUES(?1,'s-noise','user','noise')",
                [200 + i],
            )?;
            db.execute(
                "INSERT INTO board_posts(id,requirement,rev,author_kind,author_key,kind,body,mentions,pinned,created_at)
                 VALUES(?1,'s-noise',1,'coordinator','coordinator','notice','noise','[]',0,10)",
                [300 + i],
            )?;
            db.execute(
                "INSERT INTO timeline(id,requirement,at,event) VALUES(?1,'s-noise',10,'{\"kind\":\"stage\",\"text\":\"noise\"}')",
                [400 + i],
            )?;
        }
        repo::capsule::save_capsule(
            db,
            rid,
            repo::capsule::CapsuleSource::Deterministic,
            &repo::capsule::SessionCapsule {
                goal: "待清理的旧胶囊".into(),
                ..Default::default()
            },
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Fact,
                priority: repo::capsule::ObservationPriority::Low,
                source_type: repo::capsule::ObservationSourceType::Manual,
                source_ref: Some("stale:old".into()),
                content: "待清理的旧观察".into(),
            },
        )?;
        Ok(())
    })?;

    let limits = repo::board::BoardCircuitLimits::default();
    let (old_m1, old_m2, old_p1, old_p2, old_tl_verify) = st_a.write(&root_a, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root_a])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES(?1,?2,'跨机胶囊迁移测试','running',2,'main',?3)",
            params![rid, &root_a, &base],
        )?;
        db.execute(
            "INSERT INTO messages(id,requirement,role,content) VALUES(11,?1,'user','首条需求'), (12,?1,'user','补充要求')",
            [rid],
        )?;
        let p1 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: Some(1),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Contract,
                body: "契约：导出包向后兼容".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &limits,
        )?;
        repo::log(
            db,
            rid,
            None,
            Some("build:1"),
            &json!({"kind":"verification","passed":true,"command":"cargo check --tests"}),
        )?;
        let tl_verify = db.last_insert_rowid();
        // Filtered event (thread) is omitted from export; watermark on it must floor-remap to tl_verify.
        repo::log(
            db,
            rid,
            None,
            None,
            &json!({"kind":"thread","thread":"local-only-thread"}),
        )?;
        let tl_thread = db.last_insert_rowid();
        repo::log(
            db,
            rid,
            None,
            Some("build:2"),
            &json!({"kind":"summary","text":"胶囊之后的新进展"}),
        )?;

        // Save v1 then v2 so version == 2 is verified on target PC.
        let cap_v1 = repo::capsule::SessionCapsule {
            goal: "初版目标".into(),
            ..Default::default()
        };
        repo::capsule::save_capsule(
            db,
            rid,
            repo::capsule::CapsuleSource::Deterministic,
            &cap_v1,
        )?;
        let cap_v2 = repo::capsule::SessionCapsule {
            goal: "跨机胶囊迁移测试".into(),
            decisions: vec!["采用水印 floor 映射".into()],
            constraints: vec![format!("[board#{} coordinator] 契约：导出包向后兼容", p1.id)],
            progress: vec![format!("[tl#{tl_verify}] 验证通过：cargo check --tests")],
            pitfalls: vec![],
            open_items: vec!["[msg#11] 核对首条需求".into()],
            watermarks: repo::capsule::CapsuleWatermarks {
                message_id: 11,
                post_id: p1.id,
                timeline_id: tl_thread,
            },
        };
        let saved = repo::capsule::save_capsule(
            db,
            rid,
            repo::capsule::CapsuleSource::PrefixedHandoff,
            &cap_v2,
        )?;
        assert_eq!(saved.version, 2);
        repo::capsule::supersede_active_observations(db, rid, None, saved.version)?;

        // Active observations recorded AFTER v2 capsule:
        let p2 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: Some(2),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Decision,
                body: "裁决：优先渲染胶囊".into(),
                mentions: Vec::new(),
                reply_to: Some(p1.id),
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::OpenItem,
                priority: repo::capsule::ObservationPriority::Normal,
                source_type: repo::capsule::ObservationSourceType::Message,
                source_ref: Some("msg:12".into()),
                content: "[msg#12] 用户补充要求".into(),
            },
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Progress,
                priority: repo::capsule::ObservationPriority::Normal,
                source_type: repo::capsule::ObservationSourceType::Verification,
                source_ref: Some(format!("timeline:{tl_verify}")),
                content: format!("[tl#{tl_verify}] 复查验证记录"),
            },
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Progress,
                priority: repo::capsule::ObservationPriority::Normal,
                source_type: repo::capsule::ObservationSourceType::Task,
                source_ref: Some("task:t-api:att-1:summary".into()),
                content: "任务 api 已交付".into(),
            },
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Fact,
                priority: repo::capsule::ObservationPriority::Low,
                source_type: repo::capsule::ObservationSourceType::BoardPost,
                source_ref: Some("post:99999".into()),
                content: "指向已删除帖子的观察".into(),
            },
        )?;
        Ok((11_i64, 12_i64, p1.id, p2.id, tl_verify))
    })?;

    let (pkg, _, _) = export_session_package(&st_a, &root_a, rid)?;
    assert_eq!(pkg["sessionCapsule"]["version"], 2);
    assert_eq!(pkg["sessionCapsule"]["source"], "prefixed_handoff");
    // Only active observations (5) are exported; superseded p1 observation is excluded.
    let exported_obs = pkg["sessionObservations"]
        .as_array()
        .context("missing sessionObservations")?;
    assert_eq!(exported_obs.len(), 5);

    receive_session(
        &st_b,
        &json!({
            "sourcePcId": "pc-a",
            "targetRoot": root_b,
            "package": pkg.clone(),
        }),
        Some(bundle.clone()),
    )?;

    st_b.read(|db| {
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);

        let msgs: Vec<i64> = db
            .prepare("SELECT id FROM messages WHERE requirement=?1 ORDER BY id ASC")?
            .query_map([rid], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(msgs.len(), 2);
        let (new_m1, new_m2) = (msgs[0], msgs[1]);
        assert_ne!(new_m1, old_m1);
        assert_ne!(new_m2, old_m2);

        let posts = repo::board::list_all_posts(db, rid)?;
        assert_eq!(posts.len(), 2);
        let (new_p1, new_p2) = (posts[0].id, posts[1].id);
        assert_ne!(new_p1, old_p1);
        assert_ne!(new_p2, old_p2);

        let tls: Vec<i64> = db
            .prepare("SELECT id FROM timeline WHERE requirement=?1 AND json_extract(event,'$.kind')!='handoff' ORDER BY id ASC")?
            .query_map([rid], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(tls.len(), 2);
        let new_tl_verify = tls[0];
        assert_ne!(new_tl_verify, old_tl_verify);

        let cap = repo::capsule::load_capsule(db, rid)?.context("missing imported capsule")?;
        assert_eq!(cap.version, 2);
        assert_eq!(cap.source, repo::capsule::CapsuleSource::PrefixedHandoff);
        assert_eq!(cap.watermarks.message_id, new_m1);
        assert_eq!(cap.watermarks.post_id, new_p1);
        assert_eq!(cap.watermarks.timeline_id, new_tl_verify);
        assert_eq!(cap.capsule.watermarks, cap.watermarks);
        assert!(
            cap.capsule
                .constraints
                .iter()
                .any(|c| c.contains(&format!("[board#{new_p1} coordinator]")))
        );
        assert!(
            cap.capsule
                .progress
                .iter()
                .any(|p| p.contains(&format!("[tl#{new_tl_verify}]")))
        );
        assert!(
            cap.capsule
                .open_items
                .iter()
                .any(|o| o.contains(&format!("[msg#{new_m1}]")))
        );

        let obs = repo::capsule::load_active_observations(db, rid)?;
        assert_eq!(obs.len(), 5);
        assert!(obs.iter().any(|o| {
            o.source_ref.as_deref() == Some(format!("post:{new_p2}").as_str())
                && o.content.contains(&format!("[board#{new_p2} coordinator]"))
        }));
        assert!(obs.iter().any(|o| {
            o.source_ref.as_deref() == Some(format!("msg:{new_m2}").as_str())
                && o.content.contains(&format!("[msg#{new_m2}]"))
        }));
        assert!(obs.iter().any(|o| {
            o.source_ref.as_deref() == Some(format!("timeline:{new_tl_verify}").as_str())
                && o.content.contains(&format!("[tl#{new_tl_verify}]"))
        }));
        assert!(obs.iter().any(|o| {
            o.source_ref.as_deref() == Some("task:t-api:att-1:summary")
        }));
        assert!(obs.iter().any(|o| {
            o.content == "指向已删除帖子的观察" && o.source_ref.is_none()
        }));
        Ok(())
    })?;

    // Re-importing the same package is idempotent.
    receive_session(
        &st_b,
        &json!({
            "sourcePcId": "pc-a",
            "targetRoot": root_b,
            "package": pkg.clone(),
        }),
        Some(bundle.clone()),
    )?;
    st_b.read(|db| {
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        assert_eq!(repo::capsule::load_capsule(db, rid)?.unwrap().version, 2);
        assert_eq!(repo::capsule::load_active_observations(db, rid)?.len(), 5);
        Ok(())
    })?;

    // Legacy package (no sessionCapsule, no sessionObservations, no timeline.id) imports cleanly and clears stale rows.
    let mut legacy_pkg = pkg;
    let obj = legacy_pkg.as_object_mut().unwrap();
    obj.remove("sessionCapsule");
    obj.remove("sessionObservations");
    if let Some(items) = obj.get_mut("timeline").and_then(Value::as_array_mut) {
        for item in items {
            if let Some(ev_obj) = item.as_object_mut() {
                ev_obj.remove("id");
            }
        }
    }
    receive_session(
        &st_b,
        &json!({
            "sourcePcId": "pc-a",
            "targetRoot": root_b,
            "package": legacy_pkg,
        }),
        Some(bundle),
    )?;
    st_b.read(|db| {
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        assert!(repo::capsule::load_capsule(db, rid)?.is_none());
        assert!(repo::capsule::load_active_observations(db, rid)?.is_empty());
        assert_eq!(repo::board::list_all_posts(db, rid)?.len(), 2);
        Ok(())
    })
}

#[test]
fn worker_capsule_hydration_includes_active_observations_filters_stale_board_refs_and_stays_within_4000_chars()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_dir = tmp.path().join("repo");
    fs::create_dir(&repo_dir)?;
    git(&repo_dir, &["init", "-b", "main"])?;
    git(&repo_dir, &["config", "user.name", "Test"])?;
    git(&repo_dir, &["config", "user.email", "test@example.com"])?;
    fs::write(repo_dir.join("base.txt"), "base\n")?;
    git(&repo_dir, &["add", "."])?;
    git(&repo_dir, &["commit", "-m", "base"])?;
    let base = git(&repo_dir, &["rev-parse", "HEAD"])?;

    // Produce a long multi-file candidate diff stat (> 800 chars).
    for idx in 0..24 {
        fs::write(
            repo_dir.join(format!("module_component_service_impl_{idx:02}.rs")),
            format!("pub fn f_{idx}() -> usize {{ {idx} }}\n"),
        )?;
    }
    git(&repo_dir, &["add", "."])?;
    git(&repo_dir, &["commit", "-m", "candidate"])?;
    let cand = git(&repo_dir, &["rev-parse", "HEAD"])?;
    let root = git(&repo_dir, &["rev-parse", "--show-toplevel"])?;

    let st = State::open(&tmp.path().join("state"))?;
    let rid = "s-worker-budget";
    let limits = repo::board::BoardCircuitLimits::default();

    let (active_dec_id, superseded_post_id, disabled_post_id) = st.write(&root, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate,handoff_from_pc)
             VALUES(?1,?2,'Worker 跨机胶囊水合预算验证','running',2,'main',?3,?4,'pc-source')",
            params![rid, &root, &base, &cand],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled,current_attempt)
             VALUES('t-active',?1,'api','{\"title\":\"后端接口\"}',0,'artifact_ready',1,'att-1'),
                   ('t-disabled',?1,'old','{\"title\":\"已禁用任务\"}',1,'stopped',0,'att-old')",
            [rid],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','水印前旧对话，不得出现在水合尾部')",
            [rid],
        )?;
        let pre_wm_msg_id = db.last_insert_rowid();

        // Build a bloated capsule (> 5000 raw chars -> Normal ~5000, Compact <= 2400).
        let capsule = repo::capsule::SessionCapsule {
            goal: "Worker 跨机胶囊水合预算验证".into(),
            decisions: (0..12)
                .map(|i| format!("已确认决策 #{i}：保持契约字段一致 {}", "决定细节".repeat(25)))
                .collect(),
            constraints: std::iter::once("CRITICAL_CONSTRAINT_MUST_SURVIVE".to_owned())
                .chain((1..12).map(|i| format!("硬性约束 #{i}：{}", "约束说明".repeat(25))))
                .collect(),
            progress: (0..12)
                .map(|i| format!("阶段进展 #{i}：{}", "进展描述".repeat(25)))
                .collect(),
            pitfalls: std::iter::once("CRITICAL_PITFALL_MUST_SURVIVE".to_owned())
                .chain((1..10).map(|i| format!("已知踩坑 #{i}：{}", "踩坑细节".repeat(25))))
                .collect(),
            open_items: std::iter::once("CRITICAL_OPEN_ITEM_MUST_SURVIVE".to_owned())
                .chain((1..10).map(|i| format!("待办事项 #{i}：{}", "待办详情".repeat(25))))
                .collect(),
            watermarks: repo::capsule::CapsuleWatermarks {
                message_id: pre_wm_msg_id,
                post_id: 0,
                timeline_id: 0,
            },
        };
        let saved = repo::capsule::save_capsule(
            db,
            rid,
            repo::capsule::CapsuleSource::PrefixedHandoff,
            &capsule,
        )?;

        // Post-capsule active observations: verification failure, sibling task error & completion,
        // active board decision, plus a superseded board post and a disabled task board post.
        let old_contract = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: Some(2),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Contract,
                body: "SUPERSEDED_CONTRACT_MUST_BE_FILTERED".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &limits,
        )?;
        let active_decision = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: Some(2),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Decision,
                body: "ACTIVE_DECISION_OBS_VISIBLE".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: Some(old_contract.id),
                pinned: false,
            },
            &limits,
        )?;
        // Re-insert an active observation pointing at the superseded post to prove hydration filters it out.
        db.execute(
            "INSERT INTO session_observations(requirement,kind,priority,source_type,source_ref,content,created_at)
             VALUES(?1,'constraint','high','board_post',?2,'SUPERSEDED_CONTRACT_MUST_BE_FILTERED',?3)",
            params![rid, format!("post:{}", old_contract.id), now()],
        )?;
        // Disabled task handoff post observation must also be filtered out by hydration.
        let disabled_post_id: i64 = db.query_row(
            "INSERT INTO board_posts(requirement,rev,author_kind,author_task_id,author_key,author_attempt,kind,body,mentions,pinned,created_at)
             VALUES(?1,2,'worker','t-disabled','old','att-old','handoff','DISABLED_TASK_POST_MUST_BE_FILTERED','[]',0,?2)
             RETURNING id",
            params![rid, now()],
            |r| r.get(0),
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Progress,
                priority: repo::capsule::ObservationPriority::High,
                source_type: repo::capsule::ObservationSourceType::BoardPost,
                source_ref: Some(format!("post:{disabled_post_id}")),
                content: "DISABLED_TASK_POST_MUST_BE_FILTERED".into(),
            },
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Pitfall,
                priority: repo::capsule::ObservationPriority::High,
                source_type: repo::capsule::ObservationSourceType::Verification,
                source_ref: Some("verify:build:rev2:failed:deadbeef".into()),
                content: "VERIFY_FAIL_OBS_VISIBLE".into(),
            },
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Pitfall,
                priority: repo::capsule::ObservationPriority::High,
                source_type: repo::capsule::ObservationSourceType::Task,
                source_ref: Some("task:t-active:att-0:error".into()),
                content: "SIBLING_TASK_ERROR_OBS_VISIBLE".into(),
            },
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Progress,
                priority: repo::capsule::ObservationPriority::Normal,
                source_type: repo::capsule::ObservationSourceType::Task,
                source_ref: Some("task:t-active:att-1:summary".into()),
                content: "SIBLING_TASK_DONE_OBS_VISIBLE".into(),
            },
        )?;
        assert_eq!(saved.version, 1);

        // Post-watermark messages: older verbose ones followed by the newest critical tail instruction.
        for idx in 0..4 {
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user',?2)",
                params![
                    rid,
                    format!("较早的胶囊后消息 #{idx}：{}", "历史讨论内容".repeat(70))
                ],
            )?;
        }
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','LATEST_POST_WATERMARK_INSTRUCTION')",
            [rid],
        )?;
        Ok((active_decision.id, old_contract.id, disabled_post_id))
    })?;
    let _ = (superseded_post_id, disabled_post_id);

    let worker_hydration = hydration_prompt_section(&st, rid, &root)?;
    let char_len = worker_hydration.chars().count();
    assert!(
        char_len <= WORKER_HYDRATION_MAX_CHARS,
        "worker hydration exceeded 4000 chars: {char_len}"
    );
    // Verify worker_sections' head-tail truncation is a no-op (no mid-capsule chopping).
    let (passed_through, _) =
        crate::prompts::truncate_head_tail_counted(worker_hydration.trim(), WORKER_HYDRATION_MAX_CHARS);
    assert!(
        matches!(passed_through, Cow::Borrowed(_)),
        "worker hydration must fit HANDOFF_MAX_CHARS without head-tail truncation"
    );
    assert!(!worker_hydration.contains("...[已截断]..."));

    // Compact capsule retains critical constraints, pitfalls, and open_items intact.
    assert!(worker_hydration.contains("CRITICAL_CONSTRAINT_MUST_SURVIVE"));
    assert!(worker_hydration.contains("CRITICAL_PITFALL_MUST_SURVIVE"));
    assert!(worker_hydration.contains("CRITICAL_OPEN_ITEM_MUST_SURVIVE"));

    // Active post-capsule observations are included while stale board_post references are excluded.
    assert!(worker_hydration.contains("胶囊后活跃观察："));
    assert!(worker_hydration.contains("VERIFY_FAIL_OBS_VISIBLE"));
    assert!(worker_hydration.contains("SIBLING_TASK_ERROR_OBS_VISIBLE"));
    assert!(worker_hydration.contains("SIBLING_TASK_DONE_OBS_VISIBLE"));
    assert!(worker_hydration.contains(&format!(
        "[board#{active_dec_id} coordinator] ACTIVE_DECISION_OBS_VISIBLE"
    )));
    assert!(!worker_hydration.contains("SUPERSEDED_CONTRACT_MUST_BE_FILTERED"));
    assert!(!worker_hydration.contains("DISABLED_TASK_POST_MUST_BE_FILTERED"));

    // Post-watermark tail message and recall hint survive intact; pre-watermark message is absent.
    assert!(worker_hydration.contains("胶囊后新增对话："));
    assert!(worker_hydration.contains("LATEST_POST_WATERMARK_INSTRUCTION"));
    assert!(!worker_hydration.contains("水印前旧对话，不得出现在水合尾部"));
    assert!(worker_hydration.contains("context_search / context_read"));

    // Coordinator hydration keeps Normal capsule budget and omits post-watermark messages.
    let coord_hydration = coordinator_hydration_prompt_section(&st, rid, &root)?;
    assert!(coord_hydration.chars().count() > WORKER_HYDRATION_MAX_CHARS);
    assert!(!coord_hydration.contains("胶囊后新增对话："));
    assert!(coord_hydration.contains("CRITICAL_CONSTRAINT_MUST_SURVIVE"));

    Ok(())
}

#[test]
fn worker_legacy_hydration_without_capsule_also_stays_within_4000_chars() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_dir = tmp.path().join("repo");
    fs::create_dir(&repo_dir)?;
    git(&repo_dir, &["init", "-b", "main"])?;
    git(&repo_dir, &["config", "user.name", "Test"])?;
    git(&repo_dir, &["config", "user.email", "test@example.com"])?;
    fs::write(repo_dir.join("base.txt"), "base\n")?;
    git(&repo_dir, &["add", "."])?;
    git(&repo_dir, &["commit", "-m", "base"])?;
    let base = git(&repo_dir, &["rev-parse", "HEAD"])?;
    let root = git(&repo_dir, &["rev-parse", "--show-toplevel"])?;

    let st = State::open(&tmp.path().join("state"))?;
    let rid = "s-worker-legacy-budget";
    let limits = repo::board::BoardCircuitLimits::default();

    st.write(&root, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,handoff_from_pc)
             VALUES(?1,?2,'无胶囊超长遗留水合测试','running',1,'main',?3,'pc-legacy')",
            params![rid, &root, &base],
        )?;
        for i in 0..4 {
            repo::board::create_post(
                db,
                &repo::board::BoardPostInput {
                    requirement: rid.into(),
                    rev: Some(1),
                    author_kind: repo::board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: repo::board::BoardPostKind::Contract,
                    body: format!("LEGACY_CONTRACT_{i} {}", "契约细则".repeat(260)),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &limits,
            )?;
        }
        for i in 0..4 {
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user',?2)",
                params![rid, format!("旧消息 #{i} {}", "正文".repeat(300))],
            )?;
        }
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','LEGACY_LATEST_TAIL_MESSAGE')",
            [rid],
        )?;
        Ok(())
    })?;

    let worker_hydration = hydration_prompt_section(&st, rid, &root)?;
    assert!(worker_hydration.chars().count() <= WORKER_HYDRATION_MAX_CHARS);
    assert!(worker_hydration.contains("LEGACY_CONTRACT_0"));
    assert!(worker_hydration.contains("LEGACY_LATEST_TAIL_MESSAGE"));
    Ok(())
}
