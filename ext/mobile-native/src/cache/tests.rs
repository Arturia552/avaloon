use super::{CacheInner, CacheWriteOp, INDEX_FILE, clear_pc_cache, pc_cache_dir};
use serde_json::{Value, json};
use std::fs;
use workbench_protocol::search::{SearchQuery, SearchRoot};

fn make_req(id: &str, goal: &str, state: &str) -> Value {
    json!({
        "id": id,
        "rev": 1,
        "goal": goal,
        "state": state,
        "plan": null,
        "error": null,
        "question": null,
        "base": "aaa",
        "branch": "main",
        "candidate": null,
        "dir": null
    })
}

fn make_snapshot(root: &str, seq: u64, reqs: Value, msgs: Value, timeline: Value) -> Value {
    json!({
        "seq": seq,
        "stateHash": format!("h{seq}"),
        "repo": { "root": root, "branch": "main", "head": "aaa", "changes": [] },
        "project": { "root": root },
        "spaces": [],
        "requirements": reqs,
        "tasks": [],
        "messages": msgs,
        "timeline": timeline
    })
}

fn write_op(route: &str, params: Value, value: Value) -> CacheWriteOp {
    CacheWriteOp {
        route: route.into(),
        params,
        value,
    }
}

#[test]
fn recovers_from_orphan_temp_files_corrupt_entries_and_forgets_diff_variants() {
    let tmp = tempfile::tempdir().unwrap();
    let root = "D:/crash-repo";
    let mut cache = CacheInner::open(tmp.path().to_path_buf()).unwrap();
    let base_diff = json!({"root": root, "requirement": "r1", "action": "diff", "task": "t1"});
    let file_diff = json!({"root": root, "requirement": "r1", "action": "diff", "task": "t1", "file": "src/a.rs"});
    let idx_diff = json!({"root": root, "requirement": "r1", "action": "diff", "task": "t1", "indexOnly": true});
    let keep_diff = json!({"root": root, "requirement": "r1", "action": "diff", "task": "t2"});
    cache
        .remember_batch_at(
            vec![
                write_op("/projects", json!({}), json!([root])),
                write_op("/coordinator", base_diff.clone(), json!({"diff": "all"})),
                write_op("/coordinator", file_diff.clone(), json!({"diff": "file"})),
                write_op("/coordinator", idx_diff.clone(), json!({"diff": "idx"})),
                write_op("/coordinator", keep_diff.clone(), json!({"diff": "keep"})),
            ],
            50,
        )
        .unwrap();

    fs::write(tmp.path().join(".tmp-aborted"), b"partial").unwrap();
    fs::create_dir_all(tmp.path().join("repo")).unwrap();
    fs::write(
        tmp.path().join("repo").join("orphan.json"),
        b"{\"stale\":1}",
    )
    .unwrap();

    let mut reopened = CacheInner::open(tmp.path().to_path_buf()).unwrap();
    assert!(!tmp.path().join(".tmp-aborted").exists());
    assert!(!tmp.path().join("repo").join("orphan.json").exists());
    assert_eq!(
        reopened.read_at("/coordinator", &file_diff, 51).unwrap()["diff"],
        "file"
    );

    // Corrupt a single diff file on disk; reading it drops only that entry without affecting others.
    let keep_file = reopened
        .index
        .entries
        .iter()
        .find(|row| row.key.contains("\"t2\""))
        .unwrap()
        .file
        .clone();
    fs::write(tmp.path().join(&keep_file), b"{corrupt").unwrap();
    assert!(reopened.read_at("/coordinator", &keep_diff, 51).is_err());
    assert!(!tmp.path().join(&keep_file).exists());
    assert_eq!(
        reopened.read_at("/coordinator", &file_diff, 51).unwrap()["diff"],
        "file"
    );

    reopened.forget_diff(&base_diff).unwrap();
    assert!(reopened.read_at("/coordinator", &base_diff, 52).is_err());
    assert!(reopened.read_at("/coordinator", &file_diff, 52).is_err());
    assert!(reopened.read_at("/coordinator", &idx_diff, 52).is_err());
    assert_eq!(fs::read_dir(tmp.path().join("diff")).unwrap().count(), 0);

    fs::write(tmp.path().join(INDEX_FILE), b"{not valid json").unwrap();
    let mut recovered = CacheInner::open(tmp.path().to_path_buf()).unwrap();
    assert_eq!(
        recovered.read_at("/projects", &json!({}), 53).unwrap(),
        json!([])
    );
}

#[test]
fn clear_pc_cache_synchronizes_with_old_instances_and_never_recreates_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let pc_dir = pc_cache_dir(tmp.path(), "pc-sync").unwrap();
    let root = "D:/repos/sync";
    let opts_params = json!({"root": root, "model": null});
    let diff_params = json!({"root": root, "requirement": "r1", "action": "diff", "task": "t1"});
    let catalog = json!({"models": [{"id": "m1", "label": "Model 1"}], "efforts": []});

    let mut old_cache = CacheInner::open(pc_dir.clone()).unwrap();
    old_cache
        .remember_batch_at(
            vec![
                write_op("/projects", json!({}), json!([root])),
                write_op("/quota", json!({}), json!({"v": 1})),
                write_op("/agent-options", opts_params.clone(), catalog),
                write_op(
                    "/open",
                    json!({"path": root}),
                    make_snapshot(
                        root,
                        1,
                        json!([make_req("r1", "同步测试", "ready")]),
                        json!([]),
                        json!([]),
                    ),
                ),
            ],
            100,
        )
        .unwrap();

    clear_pc_cache(tmp.path(), "pc-sync").unwrap();
    assert!(!pc_dir.exists());

    assert!(old_cache.read_at("/quota", &json!({}), 200).is_err());
    assert!(old_cache.read_at("/projects", &json!({}), 200).is_err());
    assert_eq!(
        old_cache.fresh_agent_options_at(&opts_params, 200).unwrap(),
        None
    );
    let mut sync_root = SearchRoot::default();
    sync_root.root = root.into();
    sync_root.branch = "main".into();
    let mut sync_query = SearchQuery::default();
    sync_query.roots = vec![sync_root];
    sync_query.pc_name = "Studio".into();
    sync_query.tokens = vec!["同步".into()];
    sync_query.limit = 10;
    assert!(old_cache.search_sessions(&sync_query).is_empty());
    assert!(
        old_cache
            .remember_batch_at(vec![write_op("/quota", json!({}), json!({"v": 2}))], 200)
            .is_err()
    );
    assert!(old_cache.forget_diff(&diff_params).is_err());
    assert!(!pc_dir.exists());

    // Reopening after clear creates a fresh generation; old_cache stays fenced off.
    let mut fresh_cache = CacheInner::open(pc_dir.clone()).unwrap();
    fresh_cache
        .remember_batch_at(vec![write_op("/quota", json!({}), json!({"v": 9}))], 300)
        .unwrap();
    assert!(
        old_cache
            .remember_batch_at(vec![write_op("/quota", json!({}), json!({"v": 0}))], 301)
            .is_err()
    );
    assert_eq!(
        fresh_cache.read_at("/quota", &json!({}), 302).unwrap(),
        json!({"v": 9})
    );

    // External deletion without clear_pc_cache also prevents recreating the directory.
    fs::remove_dir_all(&pc_dir).unwrap();
    assert!(fresh_cache.read_at("/quota", &json!({}), 400).is_err());
    assert_eq!(
        fresh_cache
            .fresh_agent_options_at(&opts_params, 400)
            .unwrap(),
        None
    );
    assert!(
        fresh_cache
            .remember_batch_at(vec![write_op("/quota", json!({}), json!({"v": 10}))], 400)
            .is_err()
    );
    assert!(!pc_dir.exists());
}

#[test]
fn commit_versioned_files_roll_back_on_partial_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cache = CacheInner::open(tmp.path().to_path_buf()).unwrap();
    let root = "D:/repos/atomic";
    cache
        .remember_batch_at(
            vec![
                write_op("/projects", json!({}), json!([root])),
                write_op(
                    "/open",
                    json!({"path": root}),
                    make_snapshot(root, 1, json!([]), json!([]), json!([])),
                ),
            ],
            100,
        )
        .unwrap();
    let first_repo_file = cache
        .index
        .entries
        .iter()
        .find(|row| row.root.as_deref() == Some(root))
        .unwrap()
        .file
        .clone();

    cache
        .remember_batch_at(
            vec![write_op(
                "/open",
                json!({"path": root}),
                make_snapshot(root, 2, json!([]), json!([]), json!([])),
            )],
            200,
        )
        .unwrap();
    let second_repo_file = cache
        .index
        .entries
        .iter()
        .find(|row| row.root.as_deref() == Some(root))
        .unwrap()
        .file
        .clone();
    assert_ne!(first_repo_file, second_repo_file);
    assert!(!tmp.path().join(&first_repo_file).exists());

    let prev_index_bytes = fs::read(tmp.path().join(INDEX_FILE)).unwrap();
    let prev_repo_bytes = fs::read(tmp.path().join(&second_repo_file)).unwrap();

    // Block the diff subdir with a regular file so later ops fail after earlier versioned files are written.
    fs::write(tmp.path().join("diff"), b"blocker").unwrap();
    let failed = cache.remember_batch_at(
        vec![
            write_op("/projects", json!({}), json!([root, "D:/repos/other"])),
            write_op(
                "/open",
                json!({"path": root}),
                make_snapshot(root, 3, json!([]), json!([]), json!([])),
            ),
            write_op(
                "/coordinator",
                json!({"root": root, "requirement": "r1", "action": "diff", "task": "t1"}),
                json!({"diff": "fail"}),
            ),
        ],
        300,
    );
    assert!(failed.is_err());
    assert_eq!(
        fs::read(tmp.path().join(INDEX_FILE)).unwrap(),
        prev_index_bytes
    );
    assert_eq!(
        fs::read(tmp.path().join(&second_repo_file)).unwrap(),
        prev_repo_bytes
    );
    assert_eq!(fs::read_dir(tmp.path().join("repo")).unwrap().count(), 1);
    assert_eq!(
        cache.read_at("/projects", &json!({}), 301).unwrap(),
        json!([root])
    );
    assert_eq!(
        cache
            .read_at("/snapshot", &json!({"root": root}), 301)
            .unwrap()["seq"],
        2
    );
    fs::remove_file(tmp.path().join("diff")).unwrap();

    // Also fail on index.json persist after entry files are written; new entry files must be cleaned up.
    let index_path = tmp.path().join(INDEX_FILE);
    fs::remove_file(&index_path).unwrap();
    fs::create_dir_all(index_path.join("blocker")).unwrap();
    let index_failed = cache.remember_batch_at(
        vec![write_op(
            "/open",
            json!({"path": root}),
            make_snapshot(root, 4, json!([]), json!([]), json!([])),
        )],
        400,
    );
    assert!(index_failed.is_err());
    assert_eq!(fs::read_dir(tmp.path().join("repo")).unwrap().count(), 1);
    assert_eq!(
        fs::read(tmp.path().join(&second_repo_file)).unwrap(),
        prev_repo_bytes
    );
}
