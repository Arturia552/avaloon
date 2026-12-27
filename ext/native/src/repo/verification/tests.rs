use super::{
    CandidateTests, MAX_VERIFY_REPAIRS, MAX_VERIFY_RETRIES, Step, StepOutput,
    diagnostics::{FailureEvidence, has_duplicate_failure},
    error_fingerprint,
    runner::{
        FailureResolution, PlannedStep, resolve_verification_failure, run_verification_with_runner,
    },
};
use crate::repo::{FailureAction, FailureDecision, VerificationOutcome};
use anyhow::Result;
use serde_json::json;

mod lock_and_parallel_tests {
    use super::{
        CandidateTests, FailureEvidence, PlannedStep, Step, StepOutput, VerificationOutcome,
        run_verification_with_runner,
    };
    use crate::repo::{CandidateRun, rows};
    use crate::{
        process::{self, Cancellation, MockAgent},
        state::State,
        validation::{BUILD_LOCK, TYPECHECK_LOCK, repo_storage, wait_for_lock},
    };
    use anyhow::{Context, Result, anyhow};
    use rusqlite::params;
    use serde_json::json;
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{
            Arc, Barrier, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    fn setup_fixture(mock: MockAgent) -> Result<(tempfile::TempDir, Arc<State>, PathBuf, String)> {
        let tmp = tempfile::tempdir()?;
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir)?;
        crate::project::git(&repo_dir, &["init", "-b", "main"])?;
        crate::project::git(&repo_dir, &["config", "core.autocrlf", "false"])?;
        crate::project::git(&repo_dir, &["config", "user.name", "Test"])?;
        crate::project::git(&repo_dir, &["config", "user.email", "test@example.com"])?;
        fs::write(repo_dir.join("README.md"), "seed\n")?;
        crate::project::git(&repo_dir, &["add", "."])?;
        crate::project::git(&repo_dir, &["commit", "-m", "seed"])?;
        let sha = crate::project::git(&repo_dir, &["rev-parse", "HEAD"])?;
        let mut st = State::open(&tmp.path().join("state"))?;
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(mock);
        let root = repo_dir.to_string_lossy().into_owned();
        st.write(&root, |db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,candidate_run,lead_config)
                 VALUES('s1',?,'goal','main',?,'building',1,?,?,'run1',?)",
                params![
                    root,
                    sha,
                    sha,
                    repo_dir.to_str(),
                    r#"{"provider":"antigravity","model":null,"effort":null}"#
                ],
            )?;
            Ok(())
        })?;
        Ok((tmp, st, repo_dir, sha))
    }

    fn is_lock_held(storage: &Path, name: &str) -> Result<bool> {
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(storage.join(name))?;
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(fs::TryLockError::Error(err)) => Err(err.into()),
        }
    }

    fn ok_output() -> StepOutput {
        StepOutput {
            code: 0,
            passed: true,
            log: String::new(),
            full_log_chars: Some(0),
            diagnostics: vec![],
        }
    }

    #[test]
    fn run_verification_step_level_locking_separates_cargo_typecheck_and_build() -> Result<()> {
        let (_tmp, st, repo_dir, sha) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"unexpected"}).to_string())
        }))?;
        let root = repo_dir.to_string_lossy().into_owned();
        let cancel = Cancellation::default();
        let storage = repo_storage(&repo_dir, &cancel)?;

        // 1. Pure cargo check holds neither build.lock nor typecheck.lock.
        let build_hold = wait_for_lock(&storage, BUILD_LOCK, &cancel)?;
        let typecheck_hold = wait_for_lock(&storage, TYPECHECK_LOCK, &cancel)?;
        let cargo_cmd = "cargo check --tests --manifest-path \"./a/Cargo.toml\" && cargo check --tests --manifest-path \"./b/Cargo.toml\"";
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:cargo-unlocked",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(cargo_cmd.into()), true, false),
            4,
            &|_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                Ok(ok_output())
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        drop(typecheck_hold);

        // 2. Typecheck steps acquire typecheck.lock and do not block on build.lock.
        let saw_typecheck_locked = Arc::new(AtomicBool::new(false));
        let saw_tc = Arc::clone(&saw_typecheck_locked);
        let storage_for_tc = storage.clone();
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:tc-lock",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(
                Some("npm --prefix \"./web\" run typecheck && nsh check --format json \"./mobile\"".into()),
                true,
                false,
            ),
            4,
            &move |_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                if is_lock_held(&storage_for_tc, TYPECHECK_LOCK)? {
                    saw_tc.store(true, Ordering::SeqCst);
                }
                Ok(ok_output())
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        assert!(saw_typecheck_locked.load(Ordering::SeqCst));
        assert!(
            !is_lock_held(&storage, TYPECHECK_LOCK)?,
            "typecheck.lock must be released after verification"
        );

        // 3. Full verification holds build.lock even for cargo check (blocks while build_hold is active).
        let queue_stages_before: i64 = st.read_snapshot(|db| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='stage' AND json_extract(event,'$.text')='等待仓库验证队列'",
                [],
                |row| row.get(0),
            )?)
        })?;
        let full_cancel = Cancellation::default();
        let full_finished = Arc::new(AtomicBool::new(false));
        let full_waiter = {
            let st = Arc::clone(&st);
            let root = root.clone();
            let repo_dir = repo_dir.clone();
            let sha = sha.clone();
            let cancel = full_cancel.clone();
            let full_finished = Arc::clone(&full_finished);
            thread::spawn(move || {
                let res = run_verification_with_runner(
                    CandidateRun {
                        st: &st,
                        root: &root,
                        session: "s1",
                        token: "run1",
                        attempt: "build:run1",
                        cancel: &cancel,
                    },
                    "build:full-lock",
                    &repo_dir,
                    &sha,
                    1,
                    CandidateTests::new(Some("cargo check --tests".into()), true, true),
                    4,
                    &|_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                        Ok(ok_output())
                    },
                );
                full_finished.store(true, Ordering::SeqCst);
                res
            })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let count: i64 = st.read_snapshot(|db| {
                Ok(db.query_row(
                    "SELECT COUNT(*) FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='stage' AND json_extract(event,'$.text')='等待仓库验证队列'",
                    [],
                    |row| row.get(0),
                )?)
            })?;
            if count > queue_stages_before {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for full verification to enter build.lock queue"
            );
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(20));
        assert!(
            !full_finished.load(Ordering::SeqCst),
            "full verification must remain blocked while build.lock is held"
        );
        full_cancel.cancel();
        let err = full_waiter
            .join()
            .expect("full waiter panicked")
            .err()
            .context("full verification must block on build.lock until cancelled")?;
        assert!(err.to_string().contains("验证已停止"), "{err:#}");
        drop(build_hold);

        // 4. Full verification, install, and focused runs hold build.lock and do not block on typecheck.lock.
        let typecheck_hold = wait_for_lock(&storage, TYPECHECK_LOCK, &cancel)?;
        let observed_phases: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
        let phases_ref = Arc::clone(&observed_phases);
        let storage_for_build = storage.clone();
        let mut install_and_focused =
            CandidateTests::new(Some("npm ci && cargo test".into()), true, false);
        install_and_focused.failed_cases = vec!["my_case".into()];
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:install-focused",
            &repo_dir,
            &sha,
            1,
            install_and_focused,
            4,
            &move |planned: &PlannedStep<'_>,
                   _: &Path,
                   _: &Cancellation,
                   _: &mut FailureEvidence| {
                let held = is_lock_held(&storage_for_build, BUILD_LOCK)?;
                phases_ref
                    .lock()
                    .expect("observed phases lock poisoned")
                    .push((planned.phase.to_owned(), held));
                Ok(ok_output())
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        assert_eq!(
            *observed_phases.lock().expect("observed phases lock poisoned"),
            vec![
                ("依赖安装".to_owned(), true),
                ("失败用例复测".to_owned(), true),
                ("模块检查".to_owned(), true),
            ]
        );
        assert!(!is_lock_held(&storage, BUILD_LOCK)?);
        drop(typecheck_hold);
        Ok(())
    }

    #[test]
    fn run_verification_serializes_conflicting_resources_within_parallel_batch() -> Result<()> {
        let (_tmp, st, repo_dir, _) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"unexpected"}).to_string())
        }))?;
        fs::create_dir_all(repo_dir.join("web"))?;
        fs::write(
            repo_dir.join("nsh.json"),
            serde_json::to_vec(&json!({
                "dependencies": {
                    "workbench-native": { "path": "ext/workbench-native" }
                }
            }))?,
        )?;
        fs::write(repo_dir.join("web/nsh.json"), "{}")?;
        crate::project::git(&repo_dir, &["add", "nsh.json", "web/nsh.json"])?;
        crate::project::git(&repo_dir, &["commit", "-m", "add nsh apps"])?;
        let sha = crate::project::git(&repo_dir, &["rev-parse", "HEAD"])?;
        let root = repo_dir.to_string_lossy().into_owned();
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET base=?, candidate=? WHERE id='s1'",
                params![sha, sha],
            )?;
            Ok(())
        })?;

        let cancel = Cancellation::default();
        let overlap_barrier = Arc::new(Barrier::new(2));
        let native_active = Arc::new(AtomicUsize::new(0));
        let native_peak = Arc::new(AtomicUsize::new(0));

        let cmd = "cargo check --tests --manifest-path \"./ext/workbench-native/Cargo.toml\" && nsh check --format json && nsh check --format json \"./web\"";
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:resource-stagger",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(cmd.into()), true, false),
            4,
            &{
                let overlap_barrier = Arc::clone(&overlap_barrier);
                let native_active = Arc::clone(&native_active);
                let native_peak = Arc::clone(&native_peak);
                move |planned: &PlannedStep<'_>,
                      _: &Path,
                      _: &Cancellation,
                      _: &mut FailureEvidence| {
                    let touches_native = matches!(planned.step, Step::Check(""))
                        || planned.command.contains("ext/workbench-native/Cargo.toml");
                    if touches_native {
                        let cur = native_active.fetch_add(1, Ordering::SeqCst) + 1;
                        native_peak.fetch_max(cur, Ordering::SeqCst);
                    }
                    if planned.command.contains("ext/workbench-native/Cargo.toml")
                        || matches!(planned.step, Step::Check("web"))
                    {
                        overlap_barrier.wait();
                    } else {
                        thread::sleep(Duration::from_millis(15));
                    }
                    if touches_native {
                        native_active.fetch_sub(1, Ordering::SeqCst);
                    }
                    Ok(ok_output())
                }
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        assert_eq!(
            native_peak.load(Ordering::SeqCst),
            1,
            "root nsh check and cargo check on its rust dependency must not overlap"
        );

        let dup_active = Arc::new(AtomicUsize::new(0));
        let dup_peak = Arc::new(AtomicUsize::new(0));
        let dup_cmd =
            "cargo check --manifest-path \"./a/Cargo.toml\" && cargo check --tests --manifest-path \"a/Cargo.toml\"";
        let dup_outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:same-manifest",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(dup_cmd.into()), true, false),
            2,
            &{
                let dup_active = Arc::clone(&dup_active);
                let dup_peak = Arc::clone(&dup_peak);
                move |_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                    let cur = dup_active.fetch_add(1, Ordering::SeqCst) + 1;
                    dup_peak.fetch_max(cur, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(15));
                    dup_active.fetch_sub(1, Ordering::SeqCst);
                    Ok(ok_output())
                }
            },
        )?;
        assert!(matches!(dup_outcome, VerificationOutcome::Ready(_)));
        assert_eq!(
            dup_peak.load(Ordering::SeqCst),
            1,
            "cargo check commands targeting the same manifest must serialize"
        );
        Ok(())
    }

    #[test]
    fn run_verification_parallel_fast_fail_cancels_siblings_and_returns_first_real_error()
    -> Result<()> {
        let (_tmp, st, repo_dir, sha) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"编译失败"}).to_string())
        }))?;
        let root = repo_dir.to_string_lossy().into_owned();
        let parent_cancel = Cancellation::default();
        let started = Arc::new(Barrier::new(2));
        let sibling_cancelled = Arc::new(AtomicBool::new(false));

        let cmd = "cargo check --tests --manifest-path \"./fast-fail/Cargo.toml\" && cargo check --tests --manifest-path \"./slow-sibling/Cargo.toml\"";
        let err = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &parent_cancel,
            },
            "build:fast-fail",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(cmd.into()), true, false),
            2,
            &{
                let started = Arc::clone(&started);
                let sibling_cancelled = Arc::clone(&sibling_cancelled);
                move |planned: &PlannedStep<'_>,
                      _: &Path,
                      step_cancel: &Cancellation,
                      evidence: &mut FailureEvidence| {
                    started.wait();
                    if planned.command.contains("fast-fail") {
                        evidence.observe("test broken_case ... FAILED");
                        Ok(StepOutput {
                            code: 1,
                            passed: false,
                            log: "real rustc error".into(),
                            full_log_chars: None,
                            diagnostics: vec![],
                        })
                    } else {
                        process::runtime()?.block_on(step_cancel.cancelled());
                        sibling_cancelled.store(true, Ordering::SeqCst);
                        Err(anyhow!("已停止"))
                    }
                }
            },
        )
        .err()
        .context("expected fast-fail verification error")?;

        let msg = format!("{err:#}");
        assert!(msg.contains("real rustc error"), "{msg}");
        assert!(msg.contains("fast-fail"), "{msg}");
        assert!(!msg.contains("slow-sibling"), "{msg}");
        assert!(sibling_cancelled.load(Ordering::SeqCst));
        assert!(
            !parent_cancel.is_cancelled(),
            "child fast-fail must not cancel parent token"
        );

        let failures = st.read_snapshot(|db| {
            rows(
                db,
                "SELECT event AS 'event:json' FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='verification' ORDER BY id",
                [],
            )
        })?;
        assert_eq!(failures.len(), 1);
        assert!(
            failures[0]["event"]["failedCommand"]
                .as_str()
                .is_some_and(|c| c.contains("fast-fail"))
        );
        assert_eq!(failures[0]["event"]["firstFailedCase"], "broken_case");

        let phases = st.read_snapshot(|db| {
            rows(
                db,
                "SELECT event AS 'event:json' FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='verification_phase' ORDER BY id",
                [],
            )
        })?;
        assert_eq!(phases.len(), 2);
        let fast_phase = phases
            .iter()
            .find(|row| {
                row["event"]["command"]
                    .as_str()
                    .is_some_and(|c| c.contains("fast-fail"))
            })
            .context("missing fast-fail verification_phase")?;
        assert_eq!(fast_phase["event"]["status"], "failed");
        assert_eq!(fast_phase["event"]["exit"], 1);
        assert_eq!(fast_phase["event"]["firstFailedCase"], "broken_case");

        let slow_phase = phases
            .iter()
            .find(|row| {
                row["event"]["command"]
                    .as_str()
                    .is_some_and(|c| c.contains("slow-sibling"))
            })
            .context("missing slow-sibling verification_phase")?;
        assert_eq!(slow_phase["event"]["status"], "cancelled");
        assert!(slow_phase["event"]["exit"].is_null());
        Ok(())
    }
}

#[test]
fn resolve_verification_failure_enforces_duplicate_caps_and_short_circuit() -> Result<()> {
    let prior = vec![json!({
        "event": {
            "kind": "verification",
            "error": "\x1b[31m2026-12-20T10:00:00Z pid=1111 localhost:51000 failed in 15ms at /tmp/.tmpAbCdEf/db\x1b[0m"
        }
    })];
    let mut assess_calls = 0usize;
    let dup = resolve_verification_failure(
        "2026-12-20 10:01:00 PID: 2222 localhost:52000 failed in 250 ms at /tmp/.tmpXyZ987/db",
        &prior,
        0,
        0,
        || {
            assess_calls += 1;
            Ok(FailureDecision {
                action: FailureAction::Retry,
                reason: "retry".into(),
            })
        },
    );
    assert!(dup.unwrap_err().to_string().contains("原命令再次出现相同失败"));
    assert_eq!(assess_calls, 0);

    let allowed_retry = resolve_verification_failure(
        "distinct failure 1",
        &prior,
        MAX_VERIFY_RETRIES - 1,
        0,
        || {
            assess_calls += 1;
            Ok(FailureDecision {
                action: FailureAction::Retry,
                reason: "transient".into(),
            })
        },
    )?;
    assert_eq!(
        allowed_retry,
        FailureResolution::Retry {
            reason: "transient".into()
        }
    );
    assert_eq!(assess_calls, 1);

    let retry_capped = resolve_verification_failure(
        "distinct failure 2",
        &prior,
        MAX_VERIFY_RETRIES,
        0,
        || {
            assess_calls += 1;
            Ok(FailureDecision {
                action: FailureAction::Retry,
                reason: "retry again".into(),
            })
        },
    );
    assert!(
        retry_capped
            .unwrap_err()
            .to_string()
            .contains("单轮验证重试已达上限")
    );
    assert_eq!(assess_calls, 2);

    let repair_allowed_when_retry_capped = resolve_verification_failure(
        "distinct failure 3",
        &prior,
        MAX_VERIFY_RETRIES,
        MAX_VERIFY_REPAIRS - 1,
        || {
            assess_calls += 1;
            Ok(FailureDecision {
                action: FailureAction::Repair,
                reason: "fix code".into(),
            })
        },
    )?;
    assert_eq!(
        repair_allowed_when_retry_capped,
        FailureResolution::Repair {
            reason: "fix code".into()
        }
    );
    assert_eq!(assess_calls, 3);

    let repair_capped = resolve_verification_failure(
        "distinct failure 4",
        &prior,
        0,
        MAX_VERIFY_REPAIRS,
        || {
            assess_calls += 1;
            Ok(FailureDecision {
                action: FailureAction::Repair,
                reason: "repair again".into(),
            })
        },
    );
    assert!(
        repair_capped
            .unwrap_err()
            .to_string()
            .contains("同 scope 自动返修已达上限")
    );
    assert_eq!(assess_calls, 4);

    let short_circuit = resolve_verification_failure(
        "distinct failure 5",
        &prior,
        MAX_VERIFY_RETRIES,
        MAX_VERIFY_REPAIRS,
        || {
            assess_calls += 1;
            Ok(FailureDecision {
                action: FailureAction::Blocked,
                reason: "should not run".into(),
            })
        },
    );
    assert!(short_circuit.unwrap_err().to_string().contains("均已耗尽"));
    assert_eq!(assess_calls, 4);
    Ok(())
}

#[test]
fn duplicate_failure_prioritizes_error_fingerprint_and_falls_back_for_legacy_rows() {
    let err_a = format!(
        "候选验证失败：cargo test: 退出码 101: 2026-12-20T10:00:00Z pid=1111 {}\nUNIQUE_MID_A\nSAME_TAIL_END",
        "x".repeat(4_000)
    );
    let err_a_noisy = format!(
        "候选验证失败：cargo test: 退出码 101: 2026-12-21 11:22:33 PID: 9999 {}\nUNIQUE_MID_A\nSAME_TAIL_END",
        "x".repeat(4_000)
    );
    let err_b = format!(
        "候选验证失败：cargo test: 退出码 101: 2026-12-21 11:22:33 PID: 9999 {}\nUNIQUE_MID_B\nSAME_TAIL_END",
        "x".repeat(4_000)
    );
    let fp_a = error_fingerprint(&err_a);
    let fp_a_noisy = error_fingerprint(&err_a_noisy);
    let fp_b = error_fingerprint(&err_b);
    assert_eq!(fp_a, fp_a_noisy);
    assert_ne!(fp_a, fp_b);

    // Structured prior row with compact error (same tail) + full-log errorFingerprint.
    let structured_prior = vec![json!({
        "timelineId": 10,
        "event": {
            "kind": "verification",
            "error": "候选验证失败：cargo test: 退出码 101: SAME_TAIL_END",
            "errorFingerprint": fp_a,
        }
    })];
    assert!(has_duplicate_failure(
        &structured_prior,
        &err_a_noisy,
        Some(&fp_a_noisy),
    ));
    assert!(!has_duplicate_failure(
        &structured_prior,
        &err_b,
        Some(&fp_b),
    ));

    // Legacy prior row without errorFingerprint still deduplicates via normalized error.
    let legacy_prior = vec![json!({
        "timelineId": 5,
        "event": {
            "kind": "verification",
            "error": err_a,
        }
    })];
    assert!(has_duplicate_failure(
        &legacy_prior,
        &err_a_noisy,
        Some(&fp_a_noisy),
    ));
    assert!(!has_duplicate_failure(
        &legacy_prior,
        &err_b,
        Some(&fp_b),
    ));
}
