//! Unit tests for session board posts, attachments, sleep watermarks, circuit breakers, and hooks.

use super::*;
use crate::state::State;
use anyhow::Result;
use image::{ImageFormat, Rgb, RgbImage};
use rusqlite::{Connection, params};
use serde_json::json;
use std::{
    fs,
    io::Cursor,
    str::FromStr,
    sync::{Arc, Mutex},
};

fn setup_state() -> Result<(tempfile::TempDir, Arc<State>)> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s1', '/repo', 'board test', 'running', 2, 'main', 'abc123')",
            [],
        )?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s2', '/repo', 'other session', 'running', 1, 'main', 'abc123')",
            [],
        )?;
        Ok(())
    })?;
    Ok((dir, st))
}

fn insert_task(
    db: &Connection,
    requirement: &str,
    id: &str,
    key: &str,
    depends_on: &[&str],
    state: &str,
    enabled: i64,
    attempt: Option<&str>,
) -> Result<()> {
    let def = json!({
        "key": key,
        "title": key,
        "delivery": format!("deliver {key}"),
        "dependsOn": depends_on,
        "paths": [],
        "reusePaths": [],
        "reuseAttempt": null,
        "workspace": "worktree"
    })
    .to_string();
    db.execute(
        "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, current_attempt)
         VALUES(?1, ?2, ?3, ?4, 0, ?5, ?6, ?7)",
        params![id, requirement, key, def, state, enabled, attempt],
    )?;
    Ok(())
}

fn post_input(
    requirement: &str,
    author_kind: BoardAuthorKind,
    author_task_id: Option<&str>,
    author_key: &str,
    kind: BoardPostKind,
    body: &str,
) -> BoardPostInput {
    BoardPostInput {
        requirement: requirement.to_owned(),
        rev: None,
        author_kind,
        author_task_id: author_task_id.map(str::to_owned),
        author_key: author_key.to_owned(),
        author_attempt: None,
        kind,
        body: body.to_owned(),
        mentions: Vec::new(),
        reply_to: None,
        supersedes: None,
        pinned: false,
    }
}

fn sample_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let img = RgbImage::from_pixel(width, height, Rgb([42, 128, 220]));
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .expect("encode test png");
    out.into_inner()
}

#[test]
fn create_read_crud_validation_mentions_and_monotonic_cursor() -> Result<()> {
    let (_dir, st) = setup_state()?;
    let limits = BoardCircuitLimits::default();

    st.write_silent(|db| {
        insert_task(
            db,
            "s1",
            "t-a",
            "worker-a",
            &[],
            "running",
            1,
            Some("att-a1"),
        )?;
        insert_task(
            db,
            "s1",
            "t-b",
            "worker-b",
            &[],
            "running",
            1,
            Some("att-b1"),
        )?;
        insert_task(db, "s2", "t-other", "worker-a", &[], "running", 1, None)?;

        let mut p1_in = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "",
            BoardPostKind::Contract,
            "  API v1 contract  ",
        );
        p1_in.mentions = vec![
            " @worker-a ".into(),
            "worker-b".into(),
            "@worker-a".into(),
            "@COORDINATOR".into(),
            "   ".into(),
        ];
        p1_in.pinned = true;
        let p1 = create_post(db, &p1_in, &limits)?;
        assert_eq!(p1.rev, 2);
        assert_eq!(p1.author_key, "coordinator");
        assert_eq!(p1.body, "API v1 contract");
        assert_eq!(p1.mentions, vec!["worker-a", "worker-b"]);
        assert!(p1.pinned);
        assert!(p1.attachments.is_empty());

        let mut p2_in = post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("t-a"),
            "",
            BoardPostKind::Question,
            "Need DTO field type",
        );
        p2_in.mentions = vec![
            "@worker-a".into(),
            "@worker-b".into(),
            "@Coordinator".into(),
        ];
        p2_in.reply_to = Some(p1.id);
        let p2 = create_post(db, &p2_in, &limits)?;
        assert_eq!(p2.author_key, "worker-a");
        assert_eq!(p2.author_attempt.as_deref(), Some("att-a1"));
        assert_eq!(p2.mentions, vec!["worker-b", "coordinator"]);
        assert_eq!(p2.reply_to, Some(p1.id));

        let p3 = create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-b"),
                "worker-b",
                BoardPostKind::Answer,
                "Use i64 timestamp",
            ),
            &limits,
        )?;

        let other_post = create_post(
            db,
            &post_input(
                "s2",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Notice,
                "other session notice",
            ),
            &limits,
        )?;

        let mut bad = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "",
            BoardPostKind::Status,
            "   ",
        );
        assert!(create_post(db, &bad, &limits).is_err());

        bad.body = "valid".into();
        bad.mentions = vec!["bad key".into()];
        assert!(create_post(db, &bad, &limits).is_err());

        bad.mentions = vec!["@@double".into()];
        assert!(create_post(db, &bad, &limits).is_err());

        bad.mentions.clear();
        bad.author_task_id = Some("t-a".into());
        assert!(create_post(db, &bad, &limits).is_err());

        let bad_worker = post_input(
            "s1",
            BoardAuthorKind::Worker,
            None,
            "worker-a",
            BoardPostKind::Status,
            "hi",
        );
        assert!(create_post(db, &bad_worker, &limits).is_err());
        let spoof_worker = post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("t-a"),
            "worker-b",
            BoardPostKind::Status,
            "hi",
        );
        assert!(create_post(db, &spoof_worker, &limits).is_err());

        let mut cross_ref = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "",
            BoardPostKind::Answer,
            "cross",
        );
        cross_ref.reply_to = Some(other_post.id);
        assert!(create_post(db, &cross_ref, &limits).is_err());
        cross_ref.reply_to = None;
        cross_ref.supersedes = Some(other_post.id);
        assert!(create_post(db, &cross_ref, &limits).is_err());

        let page1 = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                cursor_task_id: Some("t-b".into()),
                advance_cursor: true,
                limit: Some(2),
                ..Default::default()
            },
        )?;
        assert_eq!(page1.posts.len(), 2);
        assert_eq!(page1.posts[0].id, p1.id);
        assert_eq!(page1.posts[1].id, p2.id);
        assert!(page1.has_more);
        assert_eq!(page1.latest_post_id, p3.id);
        assert_eq!(page1.cursor_post_id, Some(p2.id));

        let page2 = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                cursor_task_id: Some("t-b".into()),
                advance_cursor: true,
                limit: Some(2),
                ..Default::default()
            },
        )?;
        assert_eq!(page2.posts.len(), 1);
        assert_eq!(page2.posts[0].id, p3.id);
        assert!(!page2.has_more);
        assert_eq!(page2.cursor_post_id, Some(p3.id));

        let reread = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                after_id: Some(0),
                cursor_task_id: Some("t-b".into()),
                advance_cursor: true,
                limit: Some(1),
                ..Default::default()
            },
        )?;
        assert_eq!(reread.posts.len(), 1);
        assert_eq!(reread.cursor_post_id, Some(p3.id));

        let by_mention = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                mention: Some("@worker-b".into()),
                ..Default::default()
            },
        )?;
        assert_eq!(
            by_mention.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![p1.id, p2.id]
        );
        let prefix_only = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                mention: Some("worker".into()),
                ..Default::default()
            },
        )?;
        assert!(prefix_only.posts.is_empty());

        let filtered = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                kinds: vec![BoardPostKind::Question],
                reply_to: Some(p1.id),
                ..Default::default()
            },
        )?;
        assert_eq!(filtered.posts.len(), 1);
        assert_eq!(filtered.posts[0].id, p2.id);

        let pinned = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                pinned_only: true,
                ..Default::default()
            },
        )?;
        assert_eq!(pinned.posts.len(), 1);
        assert_eq!(pinned.posts[0].id, p1.id);

        let coord_read = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                cursor_task_id: Some(COORDINATOR_CURSOR_ID.into()),
                advance_cursor: true,
                ..Default::default()
            },
        )?;
        assert_eq!(coord_read.cursor_post_id, Some(p3.id));
        let cursors = list_cursors(db, "s1")?;
        assert_eq!(cursors.len(), 2);
        let all = list_all_posts(db, "s1")?;
        assert_eq!(all.len(), 3);
        for &kind in BoardPostKind::ALL {
            assert_eq!(BoardPostKind::from_str(kind.as_str())?, kind);
            assert_eq!(kind.to_string(), kind.as_str());
        }
        Ok(())
    })
}

#[test]
fn supersedes_filtering_active_contracts_and_worker_board_context() -> Result<()> {
    let (_dir, st) = setup_state()?;
    let limits = BoardCircuitLimits::default();

    st.write_silent(|db| {
        insert_task(db, "s1", "t-up-old", "upstream", &[], "superseded", 0, None)?;
        insert_task(db, "s1", "t-up", "upstream", &[], "artifact_ready", 1, None)?;
        insert_task(db, "s1", "t-other", "unrelated", &[], "artifact_ready", 1, None)?;
        insert_task(db, "s1", "t-down", "downstream", &["upstream"], "running", 1, None)?;

        let c1 = create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "v1",
            ),
            &limits,
        )?;
        let mut c2_in = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Contract,
            "v2",
        );
        c2_in.supersedes = Some(c1.id);
        c2_in.pinned = true;
        let c2 = create_post(db, &c2_in, &limits)?;
        let mut c3_in = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Contract,
            "v3",
        );
        c3_in.supersedes = Some(c2.id);
        let c3 = create_post(db, &c3_in, &limits)?;

        let contracts = active_contracts(db, "s1")?;
        assert_eq!(contracts.len(), 1);
        assert_eq!(contracts[0].id, c3.id);

        let active_only = read_posts(db, "s1", &BoardReadQuery::default())?;
        assert_eq!(active_only.posts.len(), 1);
        assert_eq!(active_only.posts[0].id, c3.id);

        let with_history = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                include_superseded: true,
                ..Default::default()
            },
        )?;
        assert_eq!(
            with_history.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![c1.id, c2.id, c3.id]
        );

        let mut pinned_dec = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Decision,
            "Keep strict SQLite",
        );
        pinned_dec.pinned = true;
        let d1 = create_post(db, &pinned_dec, &limits)?;

        let _old_task_handoff = create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-up-old"),
                "upstream",
                BoardPostKind::Handoff,
                "stale task handoff",
            ),
            &limits,
        )?;
        let h1 = create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-up"),
                "upstream",
                BoardPostKind::Handoff,
                "handoff v1",
            ),
            &limits,
        )?;
        let mut h2_in = post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("t-up"),
            "upstream",
            BoardPostKind::Handoff,
            "handoff v2",
        );
        h2_in.supersedes = Some(h1.id);
        let h2 = create_post(db, &h2_in, &limits)?;
        let _unrelated_handoff = create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-other"),
                "unrelated",
                BoardPostKind::Handoff,
                "unrelated handoff",
            ),
            &limits,
        )?;

        let q = create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-down"),
                "downstream",
                BoardPostKind::Question,
                "Ready?",
            ),
            &limits,
        )?;
        let _ = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                cursor_task_id: Some("t-down".into()),
                advance_cursor: true,
                ..Default::default()
            },
        )?;

        let mut reply_no_mention = post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("t-up"),
            "upstream",
            BoardPostKind::Answer,
            "Yes, check v2",
        );
        reply_no_mention.reply_to = Some(q.id);
        let r1 = create_post(db, &reply_no_mention, &limits)?;

        let mut direct_mention = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Notice,
            "Proceed now",
        );
        direct_mention.mentions = vec!["downstream".into()];
        let r2 = create_post(db, &direct_mention, &limits)?;

        let ctx = worker_board_context(db, "s1", "t-down")?;
        assert_eq!(ctx.task_key, "downstream");
        assert_eq!(ctx.depends_on, vec!["upstream"]);
        assert_eq!(ctx.latest_post_id, r2.id);
        assert_eq!(
            ctx.active_contracts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![c3.id]
        );
        assert_eq!(
            ctx.pinned_posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![d1.id]
        );
        assert_eq!(
            ctx.upstream_handoffs.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![h2.id]
        );
        assert_eq!(
            ctx.unread_mentions.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![r1.id, r2.id]
        );
        Ok(())
    })
}

#[test]
fn deferred_board_context_batches_and_acknowledges_only_the_active_attempt() -> Result<()> {
    let (_tmp, st) = setup_state()?;
    st.write_silent(|db| {
        insert_task(db, "s1", "t", "worker", &[], "running", 1, Some("run"))?;
        let limits = BoardCircuitLimits::default();
        let mut input = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Notice,
            &"a".repeat(1800),
        );
        input.mentions = vec!["@all".into()];
        let first = create_post(db, &input, &limits)?;
        assert!(!pending_important(db, "s1", "t")?);
        input.kind = BoardPostKind::Request;
        input.mentions = vec!["worker".into()];
        let second = create_post(db, &input, &limits)?;
        let mut posts = worker_board_context(db, "s1", "t")?.unread_mentions;
        assert_eq!(posts.len(), 2);
        delivery_batch(&mut posts, &std::collections::HashSet::new());
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].id, first.id);
        mark_live_mentions_delivered(db, "s1", "t", "old", second.id)?;
        assert!(cursor(db, "s1", "t")?.is_none());
        mark_live_mentions_delivered(db, "s1", "t", "run", first.id)?;
        assert!(pending_important(db, "s1", "t")?);
        let unread = live_mentions_after(db, "s1", "t", "worker", 0)?;
        assert_eq!(unread.len(), 1);
        assert_eq!(unread[0].id, second.id);
        mark_live_mentions_delivered(db, "s1", "t", "run", second.id)?;
        mark_live_mentions_delivered(db, "s1", "t", "run", first.id)?;
        assert!(!pending_important(db, "s1", "t")?);
        assert!(
            worker_board_context(db, "s1", "t")?
                .unread_mentions
                .is_empty()
        );
        Ok(())
    })
}

#[test]
fn delivered_mention_does_not_hide_an_earlier_wake_after_restart() -> Result<()> {
    let (dir, st) = setup_state()?;
    let limits = BoardCircuitLimits::default();
    let sleep = BoardSleepInput {
        requirement: "s1".into(),
        task_id: "t".into(),
        after_post_id: None,
        reason: "等待答复".into(),
        wait_for: vec!["peer".into()],
    };
    let (answer, mention) = st.write_silent(|db| {
        insert_task(db, "s1", "t", "worker", &[], "running", 1, Some("run"))?;
        insert_task(db, "s1", "p", "peer", &[], "running", 1, Some("peer-run"))?;
        assert!(matches!(
            record_sleep_intent(db, &sleep)?,
            BoardSleepOutcome::Sleeping { .. }
        ));
        let reply = post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("p"),
            "peer",
            BoardPostKind::Answer,
            "早到的答复",
        );
        let answer = create_post(db, &reply, &limits)?;
        let mut input = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Request,
            "定向更新",
        );
        input.mentions.push("worker".into());
        let mention = create_post(db, &input, &limits)?;
        let ctx = worker_board_context(db, "s1", "t")?;
        assert_eq!(ctx.unread_mentions.len(), 1);
        mark_live_mentions_delivered(db, "s1", "t", "run", ctx.unread_mentions[0].id)?;
        assert!(!cursor(db, "s1", "t")?.unwrap().is_sleeping());
        Ok((answer.id, mention.id))
    })?;
    drop(st);
    let st = State::open(dir.path())?;
    st.write_silent(|db| {
        assert!(!pending_important(db, "s1", "t")?);
        assert!(
            worker_board_context(db, "s1", "t")?
                .unread_mentions
                .is_empty()
        );
        let BoardSleepOutcome::AbortedNewPosts { new_posts, .. } = record_sleep_intent(db, &sleep)?
        else {
            panic!("missed an undelivered reply");
        };
        assert_eq!(new_posts.iter().map(|p| p.id).collect::<Vec<_>>(), [answer]);
        let read = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                cursor_task_id: Some("t".into()),
                advance_cursor: true,
                ..Default::default()
            },
        )?;
        assert_eq!(read.posts[0].id, answer);
        assert_eq!(read.cursor_post_id, Some(mention));
        assert!(matches!(
            record_sleep_intent(db, &sleep)?,
            BoardSleepOutcome::Sleeping { .. }
        ));
        Ok(())
    })
}

#[test]
fn sleep_intent_watermark_prevents_lost_wakeups_and_ignores_unrelated_noise() -> Result<()> {
    let (_dir, st) = setup_state()?;
    let limits = BoardCircuitLimits::default();

    st.write_silent(|db| {
        insert_task(db, "s1", "t-a", "worker-a", &["worker-u"], "running", 1, None)?;
        insert_task(db, "s1", "t-b", "worker-b", &[], "running", 1, None)?;
        insert_task(db, "s1", "t-c", "worker-c", &[], "running", 1, None)?;
        insert_task(db, "s1", "t-u", "worker-u", &[], "running", 1, None)?;

        let mut q_in = post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("t-a"),
            "worker-a",
            BoardPostKind::Question,
            "Waiting on schema",
        );
        q_in.mentions = vec!["worker-b".into()];
        let q = create_post(db, &q_in, &limits)?;

        let mut noise = post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("t-c"),
            "worker-c",
            BoardPostKind::Status,
            "Working on unrelated UI",
        );
        noise.mentions = vec!["worker-u".into()];
        let _noise = create_post(db, &noise, &limits)?;

        let outcome = record_sleep_intent(
            db,
            &BoardSleepInput {
                requirement: "s1".into(),
                task_id: "t-a".into(),
                after_post_id: Some(0),
                reason: "Waiting for worker-b".into(),
                wait_for: vec!["@worker-b".into(), "worker-a".into()],
            },
        )?;
        let BoardSleepOutcome::Sleeping { cursor: saved } = outcome else {
            panic!("expected clean sleep, got {outcome:?}");
        };
        assert!(saved.is_sleeping());
        assert_eq!(saved.sleep_after_post_id, Some(0));
        assert_eq!(saved.sleep_reason.as_deref(), Some("Waiting for worker-b"));
        assert_eq!(saved.sleep_wait_for, vec!["worker-b"]);

        let mut ans_in = post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("t-b"),
            "worker-b",
            BoardPostKind::Answer,
            "Schema is ready",
        );
        ans_in.mentions = vec!["worker-a".into()];
        ans_in.reply_to = Some(q.id);
        let ans = create_post(db, &ans_in, &limits)?;

        let race = record_sleep_intent(
            db,
            &BoardSleepInput {
                requirement: "s1".into(),
                task_id: "t-a".into(),
                after_post_id: Some(q.id),
                reason: "Retry sleep with stale watermark".into(),
                wait_for: vec!["worker-b".into()],
            },
        )?;
        match race {
            BoardSleepOutcome::AbortedNewPosts {
                watermark,
                latest_post_id,
                new_posts,
                cursor,
            } => {
                assert_eq!(watermark, q.id);
                assert_eq!(latest_post_id, ans.id);
                assert_eq!(
                    new_posts.iter().map(|p| p.id).collect::<Vec<_>>(),
                    vec![ans.id]
                );
                assert!(cursor.is_some_and(|c| !c.is_sleeping()));
            }
            other => panic!("expected AbortedNewPosts, got {other:?}"),
        }

        let _ = read_posts(
            db,
            "s1",
            &BoardReadQuery {
                cursor_task_id: Some("t-a".into()),
                advance_cursor: true,
                ..Default::default()
            },
        )?;
        let handoff = create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-u"),
                "worker-u",
                BoardPostKind::Handoff,
                "Upstream complete",
            ),
            &limits,
        )?;
        let race2 = record_sleep_intent(
            db,
            &BoardSleepInput {
                requirement: "s1".into(),
                task_id: "t-a".into(),
                after_post_id: None,
                reason: "Wait".into(),
                wait_for: Vec::new(),
            },
        )?;
        match race2 {
            BoardSleepOutcome::AbortedNewPosts {
                watermark,
                new_posts,
                ..
            } => {
                assert_eq!(watermark, ans.id);
                assert_eq!(
                    new_posts.iter().map(|p| p.id).collect::<Vec<_>>(),
                    vec![handoff.id]
                );
            }
            other => panic!("expected AbortedNewPosts for upstream handoff, got {other:?}"),
        }

        let ok_sleep = record_sleep_intent(
            db,
            &BoardSleepInput {
                requirement: "s1".into(),
                task_id: "t-a".into(),
                after_post_id: Some(handoff.id),
                reason: "Now caught up".into(),
                wait_for: vec!["coordinator".into()],
            },
        )?;
        assert!(matches!(ok_sleep, BoardSleepOutcome::Sleeping { .. }));

        let cleared = clear_sleep_state(db, "s1", "t-a")?.expect("cursor exists");
        assert!(!cleared.is_sleeping());
        assert_eq!(cleared.sleep_after_post_id, None);
        assert_eq!(cleared.sleep_reason, None);
        assert!(cleared.sleep_wait_for.is_empty());
        assert_eq!(cleared.last_read_post_id, ans.id);
        Ok(())
    })
}

#[test]
fn circuit_breakers_enforce_post_wake_rework_ping_pong_and_self_ignore() -> Result<()> {
    let (_dir, st) = setup_state()?;

    st.write_silent(|db| {
        insert_task(db, "s1", "t-a", "worker-a", &[], "sleeping", 1, None)?;
        insert_task(db, "s1", "t-b", "worker-b", &[], "sleeping", 1, None)?;
        insert_task(db, "s1", "t-c", "worker-c", &[], "artifact_ready", 1, None)?;

        let post_limits = BoardCircuitLimits {
            max_posts_per_task: 2,
            max_posts_per_session: 3,
            ..Default::default()
        };
        for i in 0..2 {
            create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-a"),
                    "worker-a",
                    BoardPostKind::Status,
                    &format!("a-{i}"),
                ),
                &post_limits,
            )?;
        }
        let err = create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-a"),
                "worker-a",
                BoardPostKind::Status,
                "a-overflow",
            ),
            &post_limits,
        )
        .expect_err("task post limit must trip");
        assert!(matches!(
            err.downcast_ref::<BoardCircuitBreakerError>()
                .map(|e| &e.reason),
            Some(BoardBreakerReason::TaskPostLimit {
                count: 2,
                limit: 2,
                ..
            })
        ));

        create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-b"),
                "worker-b",
                BoardPostKind::Status,
                "b-0",
            ),
            &post_limits,
        )?;
        let sess_err = create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-b"),
                "worker-b",
                BoardPostKind::Status,
                "b-session-overflow",
            ),
            &post_limits,
        )
        .expect_err("session post limit must trip");
        assert!(matches!(
            sess_err
                .downcast_ref::<BoardCircuitBreakerError>()
                .map(|e| &e.reason),
            Some(BoardBreakerReason::SessionPostLimit { count: 3, limit: 3 })
        ));

        create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::System,
                None,
                "system",
                BoardPostKind::Notice,
                "breaker notice",
            ),
            &post_limits,
        )?;
        create_post(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Decision,
                "coordinator ruling",
            ),
            &post_limits,
        )?;

        let _ = record_sleep_intent(
            db,
            &BoardSleepInput {
                requirement: "s1".into(),
                task_id: "t-a".into(),
                after_post_id: Some(100),
                reason: "sleeping".into(),
                wait_for: Vec::new(),
            },
        )?;
        let self_wake = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-a".into(),
                waker_kind: BoardAuthorKind::Worker,
                waker_task_id: Some("t-a".into()),
                waker_key: "@worker-a".into(),
                rework: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        assert_eq!(self_wake, BoardWakeOutcome::IgnoredSelfMention);
        let cur_a = cursor(db, "s1", "t-a")?.expect("cursor exists");
        assert!(cur_a.is_sleeping());
        assert_eq!(cur_a.wake_count, 0);

        let pp_limits = BoardCircuitLimits {
            max_wakes_per_task: 10,
            max_rework_wakes_per_task: 10,
            max_ping_pong_rounds: 2,
            ..Default::default()
        };
        let w1 = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-b".into(),
                waker_kind: BoardAuthorKind::Worker,
                waker_task_id: Some("t-a".into()),
                waker_key: "worker-a".into(),
                rework: false,
            },
            &pp_limits,
        )?;
        assert!(matches!(
            w1,
            BoardWakeOutcome::Allowed {
                ping_pong_count: 0,
                rework: false,
                ..
            }
        ));

        let w2 = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-a".into(),
                waker_kind: BoardAuthorKind::Worker,
                waker_task_id: Some("t-b".into()),
                waker_key: "worker-b".into(),
                rework: false,
            },
            &pp_limits,
        )?;
        assert!(matches!(
            w2,
            BoardWakeOutcome::Allowed {
                ping_pong_count: 1,
                ..
            }
        ));
        assert!(!cursor(db, "s1", "t-a")?.expect("t-a cursor").is_sleeping());

        let w3 = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-b".into(),
                waker_kind: BoardAuthorKind::Worker,
                waker_task_id: Some("t-a".into()),
                waker_key: "worker-a".into(),
                rework: false,
            },
            &pp_limits,
        )?;
        assert!(matches!(
            w3,
            BoardWakeOutcome::Allowed {
                ping_pong_count: 2,
                ..
            }
        ));

        let w4 = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-a".into(),
                waker_kind: BoardAuthorKind::Worker,
                waker_task_id: Some("t-b".into()),
                waker_key: "worker-b".into(),
                rework: false,
            },
            &pp_limits,
        )?;
        assert!(matches!(
            w4,
            BoardWakeOutcome::Tripped {
                reason: BoardBreakerReason::PingPongLimit {
                    ping_pong_count: 2,
                    limit: 2,
                    ..
                },
                ..
            }
        ));

        let coord_wake = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-a".into(),
                waker_kind: BoardAuthorKind::Coordinator,
                waker_task_id: None,
                waker_key: "coordinator".into(),
                rework: false,
            },
            &pp_limits,
        )?;
        assert!(matches!(
            coord_wake,
            BoardWakeOutcome::Allowed {
                ping_pong_count: 0,
                ..
            }
        ));

        let rework_limits = BoardCircuitLimits {
            max_wakes_per_task: 2,
            max_rework_wakes_per_task: 1,
            max_ping_pong_rounds: 5,
            ..Default::default()
        };
        let rw1 = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-c".into(),
                waker_kind: BoardAuthorKind::Worker,
                waker_task_id: Some("t-a".into()),
                waker_key: "worker-a".into(),
                rework: false,
            },
            &rework_limits,
        )?;
        assert!(matches!(
            rw1,
            BoardWakeOutcome::Allowed { rework: true, .. }
        ));

        let rw2 = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-c".into(),
                waker_kind: BoardAuthorKind::Worker,
                waker_task_id: Some("t-b".into()),
                waker_key: "worker-b".into(),
                rework: false,
            },
            &rework_limits,
        )?;
        assert!(matches!(
            rw2,
            BoardWakeOutcome::Tripped {
                reason: BoardBreakerReason::ReworkWakeLimit {
                    rework_wake_count: 1,
                    limit: 1,
                    ..
                },
                ..
            }
        ));

        db.execute("UPDATE tasks SET state = 'sleeping' WHERE id = 't-c'", [])?;
        let nw2 = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-c".into(),
                waker_kind: BoardAuthorKind::Coordinator,
                waker_task_id: None,
                waker_key: "coordinator".into(),
                rework: false,
            },
            &rework_limits,
        )?;
        assert!(matches!(
            nw2,
            BoardWakeOutcome::Allowed { rework: false, .. }
        ));

        let nw3 = check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: "s1".into(),
                target_task_id: "t-c".into(),
                waker_kind: BoardAuthorKind::Coordinator,
                waker_task_id: None,
                waker_key: "coordinator".into(),
                rework: false,
            },
            &rework_limits,
        )?;
        assert!(matches!(
            nw3,
            BoardWakeOutcome::Tripped {
                reason: BoardBreakerReason::WakeLimit {
                    wake_count: 2,
                    limit: 2,
                    ..
                },
                ..
            }
        ));
        Ok(())
    })
}

#[test]
fn event_hook_fires_outside_db_lock_and_session_delete_cascades_cleanly() -> Result<()> {
    struct RecordingHook {
        events: Mutex<Vec<BoardEvent>>,
    }
    impl BoardEventHook for RecordingHook {
        fn on_board_event(&self, st: &Arc<State>, event: BoardEvent) {
            let _ = st.read(|db| latest_post_id(db, "s1"));
            self.events.lock().expect("events lock").push(event);
        }
    }

    let (_dir, st) = setup_state()?;
    let hook = Arc::new(RecordingHook {
        events: Mutex::default(),
    });
    st.set_board_event_hook(hook.clone());
    st.write_silent(|db| insert_task(db, "s1", "t-a", "worker-a", &[], "running", 1, None))?;

    let limits = BoardCircuitLimits {
        max_posts_per_task: 1,
        ..Default::default()
    };
    let png = attachments::validate_attachment_bytes("ui.png", "", sample_png_bytes(16, 12))?;
    let p1 = publish_post_with_attachments(
        &st,
        "/repo",
        &post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("t-a"),
            "worker-a",
            BoardPostKind::Contract,
            "first",
        ),
        &[png],
        &limits,
    )?;
    assert_eq!(p1.attachments.len(), 1);
    assert!(p1.attachments[0].path.starts_with(BOARD_FILE_PREFIX));

    let mut p2_in = post_input(
        "s1",
        BoardAuthorKind::Coordinator,
        None,
        "coordinator",
        BoardPostKind::Contract,
        "second",
    );
    p2_in.reply_to = Some(p1.id);
    p2_in.supersedes = Some(p1.id);
    let p2 = publish_post(&st, "/repo", &p2_in, &limits)?;

    assert!(
        publish_post(
            &st,
            "/repo",
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-a"),
                "worker-a",
                BoardPostKind::Status,
                "blocked",
            ),
            &limits,
        )
        .is_err()
    );

    let sleep = submit_sleep_intent(
        &st,
        "/repo",
        &BoardSleepInput {
            requirement: "s1".into(),
            task_id: "t-a".into(),
            after_post_id: Some(p2.id),
            reason: "done waiting".into(),
            wait_for: Vec::new(),
        },
    )?;
    let BoardSleepOutcome::Sleeping { cursor: sleep_cur } = sleep else {
        panic!("expected Sleeping outcome");
    };
    st.emit_board_event(BoardEvent::WakeRecorded {
        root: "/repo".into(),
        requirement: "s1".into(),
        task_id: "t-a".into(),
        waker_key: "coordinator".into(),
        rework: false,
        cursor: sleep_cur,
    });
    st.emit_board_event(BoardEvent::SleepStateCleared {
        root: "/repo".into(),
        requirement: "s1".into(),
        task_id: "t-a".into(),
    });

    let recorded = hook.events.lock().expect("events lock").clone();
    assert_eq!(recorded.len(), 6);
    assert!(matches!(recorded[0], BoardEvent::PostCreated { .. }));
    assert!(matches!(recorded[1], BoardEvent::PostCreated { .. }));
    assert!(matches!(
        recorded[2],
        BoardEvent::CircuitBreakerTripped {
            reason: BoardBreakerReason::TaskPostLimit { .. },
            ..
        }
    ));
    assert!(matches!(
        recorded[3],
        BoardEvent::SleepIntentRecorded { .. }
    ));
    assert!(matches!(recorded[4], BoardEvent::WakeRecorded { .. }));
    assert!(matches!(recorded[5], BoardEvent::SleepStateCleared { .. }));

    st.write_silent(|db| {
        db.execute("DELETE FROM sessions WHERE id = 's1'", [])?;
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        let posts_left: i64 = db.query_row(
            "SELECT count(*) FROM board_posts WHERE requirement = 's1'",
            [],
            |r| r.get(0),
        )?;
        let files_left: i64 =
            db.query_row("SELECT count(*) FROM board_post_files", [], |r| r.get(0))?;
        let cursors_left: i64 = db.query_row(
            "SELECT count(*) FROM board_cursors WHERE requirement = 's1'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(posts_left, 0);
        assert_eq!(files_left, 0);
        assert_eq!(cursors_left, 0);
        Ok(())
    })
}

#[test]
fn board_attachments_persist_query_reuse_import_and_enforce_limits() -> Result<()> {
    let (_dir, st) = setup_state()?;
    let limits = BoardCircuitLimits::default();

    let png_bytes = sample_png_bytes(32, 24);
    let png_data = attachments::validate_attachment_bytes("shot.png", "", png_bytes.clone())?;
    assert_eq!(png_data.mime, "image/png");
    assert_eq!(png_data.bytes, i64::try_from(png_bytes.len())?);
    assert_eq!(png_data.decode_bytes()?, png_bytes);

    // UTF-16LE with BOM text is decoded and LF-normalized.
    let utf16_bytes = vec![0xff, 0xfe, b'A', 0, b'\r', 0, b'\n', 0, b'B', 0];
    let txt_data = attachments::validate_attachment_bytes("notes.txt", "", utf16_bytes)?;
    assert_eq!(txt_data.mime, "text/plain");
    assert_eq!(txt_data.content, "A\nB");
    assert_eq!(txt_data.bytes, 3);

    // Reject spoofed extension, corrupt image, NUL binary, bad name, and > 8 MiB file.
    assert!(attachments::validate_attachment_bytes("fake.png", "", b"not a png".to_vec()).is_err());
    assert!(
        attachments::validate_attachment_bytes("broken.png", "", b"\x89PNG\r\n\x1a\nbad".to_vec())
            .is_err()
    );
    assert!(attachments::validate_attachment_bytes("bin.txt", "", vec![b'a', 0, b'b']).is_err());
    assert!(attachments::validate_attachment_bytes("../evil.txt", "", b"hi".to_vec()).is_err());
    assert!(attachments::validate_attachment_bytes("a/b.txt", "", b"hi".to_vec()).is_err());
    assert!(
        attachments::validate_attachment_bytes("huge.txt", "", vec![b'x'; MAX_BOARD_ATTACHMENT_BYTES + 1])
            .is_err()
    );

    // Batch count limit (> 16) and cumulative size limit (> 32 MiB).
    let too_many: Vec<BoardAttachmentData> = (0..=MAX_BOARD_ATTACHMENTS)
        .map(|i| {
            attachments::validate_attachment_bytes(&format!("f{i}.txt"), "", b"ok".to_vec())
                .expect("small txt")
        })
        .collect();
    assert!(attachments::validate_attachment_batch(&too_many).is_err());

    let five_mib = vec![b'a'; 5 * 1024 * 1024];
    let seven_big: Vec<BoardAttachmentData> = (0..7)
        .map(|i| {
            attachments::validate_attachment_bytes(&format!("big{i}.txt"), "", five_mib.clone())
                .expect("5 MiB txt")
        })
        .collect();
    assert!(attachments::validate_attachment_batch(&seven_big).is_err());

    st.write_silent(|db| {
        db.execute("INSERT INTO listed_projects(root) VALUES('/repo')", [])?;
        let post = create_post_with_attachments(
            db,
            &post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Notice,
                "with attachments",
            ),
            &[png_data.clone(), txt_data.clone()],
            &limits,
        )?;
        assert_eq!(post.attachments.len(), 2);
        assert!(post.attachments[0].is_image());
        assert!(!post.attachments[1].is_image());
        let png_fid = post.attachments[0].file_id().expect("board-file id");
        let txt_fid = post.attachments[1].file_id().expect("board-file id");

        let read_back = read_posts(db, "s1", &BoardReadQuery::default())?;
        assert_eq!(read_back.posts[0].attachments, post.attachments);

        let loaded_png = attachments::load_file(db, png_fid)?.expect("png row");
        assert_eq!(loaded_png.post_id, post.id);
        assert_eq!(loaded_png.decode_bytes()?, png_bytes);
        assert_eq!(loaded_png.to_attachment(), post.attachments[0]);
        assert!(attachments::load_file_in_session(db, "s1", png_fid)?.is_some());
        assert!(attachments::load_file_in_session(db, "s2", png_fid)?.is_none());
        assert!(attachments::load_file_for_listed_project(db, png_fid)?.is_some());
        assert!(attachments::file_exists_in_scope(
            db,
            txt_fid,
            Some("/repo"),
            Some("s1")
        )?);
        assert!(!attachments::file_exists_in_scope(
            db,
            txt_fid,
            Some("/repo"),
            Some("s2")
        )?);

        // Per-post file listing preserves all persisted attachment metadata.
        let per_post: Vec<BoardPostFile> = attachments::load_post_files(db, post.id)?;
        assert_eq!(per_post.len(), 2);
        assert_eq!(MAX_BOARD_ATTACHMENTS_TOTAL_BYTES, 32 * 1024 * 1024);

        // Session export + handoff import to s2 allocates fresh board-file IDs.
        let session_files = attachments::load_session_files(db, "s1")?;
        assert_eq!(session_files.len(), 2);
        let target_post = create_post(
            db,
            &post_input(
                "s2",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Notice,
                "imported target",
            ),
            &limits,
        )?;
        let imported = attachments::import_post_files(db, target_post.id, &session_files)?;
        assert_eq!(imported.len(), 2);
        assert_ne!(imported[0].path, post.attachments[0].path);
        assert_eq!(imported[0].name, "shot.png");

        // Legacy JSON without `attachments` deserializes with empty vec.
        let legacy_json = json!({
            "id": 99,
            "requirement": "s1",
            "rev": 1,
            "authorKind": "coordinator",
            "authorTaskId": null,
            "authorKey": "coordinator",
            "authorAttempt": null,
            "kind": "contract",
            "body": "legacy",
            "mentions": [],
            "replyTo": null,
            "supersedes": null,
            "pinned": false,
            "createdAt": 1
        });
        let parsed: BoardPost = serde_json::from_value(legacy_json)?;
        assert!(parsed.attachments.is_empty());

        // Historical BoardAuthorKind::User records remain deserializable.
        let legacy_user_json = json!({
            "id": 100,
            "requirement": "s1",
            "rev": 1,
            "authorKind": "user",
            "authorTaskId": null,
            "authorKey": "user",
            "authorAttempt": null,
            "kind": "notice",
            "body": "historical user post",
            "mentions": [],
            "replyTo": null,
            "supersedes": null,
            "pinned": false,
            "createdAt": 2
        });
        let parsed_user: BoardPost = serde_json::from_value(legacy_user_json)?;
        assert_eq!(parsed_user.author_kind, BoardAuthorKind::User);
        assert!(parsed_user.attachments.is_empty());
        Ok(())
    })
}

#[test]
fn sandbox_attachment_validation_blocks_traversal_outside_roots_and_git_dir() -> Result<()> {
    let outer = tempfile::tempdir()?;
    let sandbox = outer.path().join("repo");
    let nested = sandbox.join("screenshots");
    let git_dir = sandbox.join(".git");
    fs::create_dir_all(&nested)?;
    fs::create_dir_all(&git_dir)?;

    let ok_png = nested.join("ui.png");
    fs::write(&ok_png, sample_png_bytes(10, 10))?;
    let ok_txt = sandbox.join("summary.log");
    fs::write(&ok_txt, "line1\r\nline2")?;
    let git_cfg = git_dir.join("config");
    fs::write(&git_cfg, "[core]\n\trepositoryformatversion = 0\n")?;
    let outside = outer.path().join("secret.txt");
    fs::write(&outside, "do not leak")?;

    let roots = [sandbox.as_path()];

    // Relative and canonical absolute paths inside sandbox pass.
    let prepared = attachments::prepare_sandboxed_attachments(
        &roots,
        &[
            "screenshots/ui.png".into(),
            ok_txt.to_string_lossy().into_owned(),
        ],
    )?;
    assert_eq!(prepared.len(), 2);
    assert_eq!(prepared[0].mime, "image/png");
    assert_eq!(prepared[1].content, "line1\nline2");

    // Parent dir traversal, outside absolute path, .git internals, directories, and internal handles fail.
    assert!(attachments::resolve_sandboxed_path(&roots, "../secret.txt").is_err());
    assert!(
        attachments::resolve_sandboxed_path(&roots, &outside.to_string_lossy()).is_err()
    );
    assert!(attachments::resolve_sandboxed_path(&roots, ".git/config").is_err());
    assert!(attachments::resolve_sandboxed_path(&roots, "screenshots").is_err());
    assert!(attachments::resolve_sandboxed_path(&roots, "board-file:abc").is_err());
    assert!(attachments::resolve_sandboxed_path(&roots, "repo-file:abc").is_err());

    // Symlink escaping outside sandbox must also be rejected when symlink creation is allowed.
    let link_path = sandbox.join("escape.txt");
    #[cfg(unix)]
    let link_created = std::os::unix::fs::symlink(&outside, &link_path).is_ok();
    #[cfg(windows)]
    let link_created = std::os::windows::fs::symlink_file(&outside, &link_path).is_ok();
    if link_created {
        assert!(attachments::resolve_sandboxed_path(&roots, "escape.txt").is_err());
    }
    Ok(())
}

#[test]
fn delivery_batch_charges_pointer_cost_for_displayed_upper_posts_and_full_cost_when_overflowed()
-> Result<()> {
    let (_dir, st) = setup_state()?;
    let limits = BoardCircuitLimits::default();

    st.write_silent(|db| {
        insert_task(db, "s1", "t-up", "upstream", &[], "artifact_ready", 1, Some("att-up"))?;
        insert_task(
            db,
            "s1",
            "t-work",
            "worker",
            &["upstream"],
            "running",
            1,
            Some("att-work"),
        )?;

        let mut contract_in = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Contract,
            &"c".repeat(1_800),
        );
        contract_in.pinned = true;
        contract_in.mentions = vec!["worker".into()];
        let contract = create_post(db, &contract_in, &limits)?;

        let mut pinned_in = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Notice,
            &"p".repeat(1_200),
        );
        pinned_in.pinned = true;
        pinned_in.mentions = vec!["worker".into()];
        let pinned_notice = create_post(db, &pinned_in, &limits)?;

        let mut handoff_in = post_input(
            "s1",
            BoardAuthorKind::Worker,
            Some("t-up"),
            "upstream",
            BoardPostKind::Handoff,
            &"h".repeat(1_800),
        );
        handoff_in.mentions = vec!["worker".into()];
        let handoff = create_post(db, &handoff_in, &limits)?;

        let mut request_in = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Request,
            &"r".repeat(1_500),
        );
        request_in.mentions = vec!["worker".into()];
        let real_mention = create_post(db, &request_in, &limits)?;

        let ctx = worker_board_context(db, "s1", "t-work")?;
        assert_eq!(ctx.unread_mentions.len(), 4);

        // Live AppendBoard path passes an empty set, charging full per-post body cost.
        let mut live_batch = ctx.unread_mentions.clone();
        delivery_batch(&mut live_batch, &std::collections::HashSet::new());
        assert_eq!(live_batch.len(), 1);
        assert_eq!(live_batch[0].id, contract.id);

        // Prompt context path passes upper displayed IDs, charging ~48 chars per folded pointer.
        let upper_ids = ctx.displayed_upper_post_ids(crate::prompts::WorkerBudgetMode::Normal);
        assert!(upper_ids.contains(&contract.id));
        assert!(upper_ids.contains(&pinned_notice.id));
        assert!(upper_ids.contains(&handoff.id));
        assert!(!upper_ids.contains(&real_mention.id));

        let mut prompt_batch = ctx.unread_mentions.clone();
        delivery_batch(&mut prompt_batch, &upper_ids);
        assert_eq!(
            prompt_batch.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![contract.id, pinned_notice.id, handoff.id, real_mention.id]
        );
        mark_live_mentions_delivered(db, "s1", "t-work", "att-work", real_mention.id)?;
        assert!(!pending_important(db, "s1", "t-work")?);

        // If an older unpinned contract overflows WORKER_BOARD_CONTRACTS_CHARS (3_000) so it is NOT
        // displayed in the upper section, delivery_batch must charge its full body cost rather than ~48 chars.
        insert_task(db, "s2", "t-w2", "worker", &[], "running", 1, Some("att-w2"))?;
        let mut old_c_in = post_input(
            "s2",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Contract,
            &"o".repeat(1_800),
        );
        old_c_in.mentions = vec!["worker".into()];
        let old_c = create_post(db, &old_c_in, &limits)?;
        for fill in ['x', 'y'] {
            let mut newer_c = post_input(
                "s2",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                &fill.to_string().repeat(2_000),
            );
            newer_c.mentions = vec!["worker".into()];
            create_post(db, &newer_c, &limits)?;
        }
        let ctx2 = worker_board_context(db, "s2", "t-w2")?;
        let upper2 = ctx2.displayed_upper_post_ids(crate::prompts::WorkerBudgetMode::Normal);
        assert!(
            !upper2.contains(&old_c.id),
            "overflowed older contract must not be marked as displayed in upper section"
        );
        let mut batch2 = ctx2.unread_mentions.clone();
        delivery_batch(&mut batch2, &upper2);
        // old_c costs 1_800 (not ~48), plus two folded pointers (~104 chars) <= 2_500.
        assert_eq!(batch2.len(), 3);

        let mut follow_req = post_input(
            "s2",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Request,
            &"q".repeat(1_000),
        );
        follow_req.mentions = vec!["worker".into()];
        create_post(db, &follow_req, &limits)?;
        let ctx3 = worker_board_context(db, "s2", "t-w2")?;
        let upper3 = ctx3.displayed_upper_post_ids(crate::prompts::WorkerBudgetMode::Normal);
        let mut batch3 = ctx3.unread_mentions.clone();
        delivery_batch(&mut batch3, &upper3);
        // 1_800 + ~52 + ~52 + 1_000 > 2_500, so follow_req is deferred rather than silently dropped.
        assert_eq!(batch3.len(), 3);
        Ok(())
    })
}
