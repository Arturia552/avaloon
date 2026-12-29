//! Worker unit tests for pinned memory injection and session purpose mapping.

use super::*;

mod memory_tests {
    use super::*;

    #[test]
    fn worker_injects_only_pinned_active_repo_memories_and_preserves_guidance_and_tail_lines()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        git(
            &repo,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
        let mut st = State::open(&tmp.path().join("db"))?;
        let seen = Arc::new(std::sync::Mutex::new(None::<(Option<String>, String)>));
        {
            let seen = Arc::clone(&seen);
            Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
                *seen.lock().unwrap() = Some((
                    invocation.system_prompt.map(str::to_owned),
                    invocation.prompt.to_owned(),
                ));
                Ok("只读排查完成".into())
            }));
        }
        refresh_meta(&st, &root)?;
        st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute("INSERT INTO projects VALUES('/other-repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
                 VALUES('s_mem',?,'验证记忆注入','main',?,'running',1,1)",
                params![root, base],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s_mem','user','检查记忆')",
                [],
            )?;
            let src = db.last_insert_rowid();
            let spec = json!({
                "key": "audit",
                "title": "调研",
                "delivery": "只读排查",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            });
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES('t_audit','s_mem',?1,'audit',?2,0,'waiting')",
                params![src, spec.to_string()],
            )?;
            memory::create(
                db,
                &root,
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Architecture,
                    title: "核心置顶记忆".into(),
                    body: "PINNED_CORE_INVARIANT".into(),
                    tags: vec!["core".into()],
                    pinned: true,
                    status: Some(memory::RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            memory::create(
                db,
                &root,
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Convention,
                    title: "无关打包配置".into(),
                    body: "UNPINNED_ACTIVE_MUST_NOT_BE_INJECTED".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(memory::RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            memory::create(
                db,
                &root,
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Pitfall,
                    title: "待审提议".into(),
                    body: "PROPOSED_MUST_NOT_BE_INJECTED".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(memory::RepoMemoryStatus::Proposed),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            memory::create(
                db,
                "/other-repo",
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Contract,
                    title: "其他仓库置顶".into(),
                    body: "OTHER_REPO_MUST_NOT_BE_INJECTED".into(),
                    tags: vec![],
                    pinned: true,
                    status: Some(memory::RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            Ok(())
        })?;

        schedule(&st, &root, "s_mem")?;
        st.drain("s_mem");

        let (system_prompt, prompt) = seen
            .lock()
            .unwrap()
            .clone()
            .context("worker was not invoked")?;
        let full = match system_prompt {
            Some(sys) => format!("{sys}\n{prompt}"),
            None => prompt.clone(),
        };
        assert!(prompt.contains("仓库核心记忆"));
        assert!(prompt.contains("核心置顶记忆"));
        assert!(prompt.contains("PINNED_CORE_INVARIANT"));
        assert!(!full.contains("UNPINNED_ACTIVE_MUST_NOT_BE_INJECTED"));
        assert!(!full.contains("PROPOSED_MUST_NOT_BE_INJECTED"));
        assert!(!full.contains("OTHER_REPO_MUST_NOT_BE_INJECTED"));
        assert!(full.contains("memory_read"));
        assert!(full.contains("memory_propose"));
        assert!(full.contains("attachments"));
        assert!(full.contains("截图"));
        let tail: Value = serde_json::from_str(prompt.lines().last().context("tail spec")?)?;
        assert_eq!(tail["key"], "audit");
        Ok(())
    }
}

mod session_purpose_tests {
    use super::*;

    #[test]
    fn worker_session_purpose_maps_workspace_and_simplify_skill() {
        let simplify = vec!["simplify".to_owned()];
        let other = vec!["review".to_owned()];

        assert_eq!(
            worker_session_purpose(TaskWorkspace::Worktree, &simplify),
            process::SessionPurpose::Simplify
        );
        assert_eq!(
            worker_session_purpose(TaskWorkspace::Direct, &simplify),
            process::SessionPurpose::Simplify
        );
        for workspace in [TaskWorkspace::Worktree, TaskWorkspace::Direct] {
            for skills in [&[][..], &other[..]] {
                assert_eq!(
                    worker_session_purpose(workspace, skills),
                    process::SessionPurpose::Standard(process::CodexPolicy::Worker(
                        process::Subagents::Disabled
                    ))
                );
            }
        }
        for skills in [&[][..], &simplify[..]] {
            assert_eq!(
                worker_session_purpose(TaskWorkspace::Readonly, skills),
                process::SessionPurpose::Standard(process::CodexPolicy::ReadOnly)
            );
        }
    }
}

#[test]
fn previous_run_isolates_failed_forks_and_rollovers_and_orders_samples() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.write_silent(|db| {
        seed_workspace_session(
            db,
            "root",
            "base",
            "win",
            &[("w", TaskWorkspace::Readonly, &[], &[])],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider,session_model)
                    VALUES('a','win-w','t','','[]','antigravity','m')",
            [],
        )?;
        let push = |e: Value| log(db, "win", Some("win-w"), Some("a"), &e);
        let load = || load_previous_run(db, "win", "a")?.context("missing run");
        let at = crate::state::now() - 1000;
        let sample = |n: i64, used: u64| {
            json!({"kind":"context_usage","provider":"antigravity",
            "thread":"t","model":"m","origin":"usage_update","source":"reported",
            "sampledAt":at+n,"used":used,"size":100})
        };
        push(json!({"kind":"context_usage","used":80,"size":100,"updatedAt":at}))?;
        assert!(!rollover::run_context_window(&load()?).known());
        push(sample(0, 90))?;
        push(json!({"kind":"cross_task_fork_fallback","reason":"fork_runtime_failed"}))?;
        assert!(load()?["last_context_usage"].is_null());
        push(sample(20, 0))?;
        push(sample(10, 55))?;
        let mut command = sample(30, 99);
        command["origin"] = json!("usage_command");
        command["threadTotal"] = json!({"total":20});
        push(command)?;
        let mut other = sample(40, 89);
        other["thread"] = json!("other");
        push(other)?;
        let run = load()?;
        assert_eq!(run["last_context_usage"]["sampledAt"], at + 20);
        assert_eq!(rollover::run_context_window(&run).size, 100);
        assert!(!rollover::run_context_window_for(&run, Some("changed")).known());
        push(
            json!({"kind":"context_usage","provider":"antigravity","thread":"t","model":"m",
            "source":"unknown","sampledAt":at+50}),
        )?;
        assert!(!rollover::run_context_window(&load()?).known());
        push(json!({"kind":"worker_context_rollover"}))?;
        assert!(load()?["last_context_usage"].is_null());
        push(sample(60, 15))?;
        assert_eq!(rollover::run_context_window(&load()?).used, 15);
        let count: i64 = db.query_row(
            "SELECT count(*) FROM timeline WHERE event->>'$.kind'='context_usage'
            AND event->>'$.origin'='usage_update' AND event->>'$.thread'='t'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(count, 4);
        Ok(())
    })
}
