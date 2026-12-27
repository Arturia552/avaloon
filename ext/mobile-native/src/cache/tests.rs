use super::{CacheInner, CacheWriteOp, clear_pc_cache, pc_cache_dir};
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
