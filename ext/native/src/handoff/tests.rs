use super::{create_incremental_bundle, export::export_session_package, receive_session};
use crate::{
    project::git,
    repo,
    state::{State, rows},
};
use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Value, json};
use std::fs;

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
            "INSERT INTO sessions(id,root,goal,state,branch,base) VALUES('s-timing',?,'计时迁移','draft','main',?)",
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
        db.execute("INSERT INTO listed_projects VALUES(?)", [&root_b])?;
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

    let pkg = export_session_package(&st_a, &root_a, "s-timing")?.package;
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
        db.execute("INSERT INTO listed_projects VALUES(?)", [&root_b])?;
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
            verified_facts: vec![],
            acceptance_criteria: vec![],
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

    let pkg = export_session_package(&st_a, &root_a, rid)?.package;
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
