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
    sync::Arc,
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
