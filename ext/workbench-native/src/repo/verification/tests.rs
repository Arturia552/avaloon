use super::{
    CandidateTests, MAX_VERIFY_REPAIRS, MAX_VERIFY_RETRIES, Step, StepOutput,
    command::{
        ResourceKey, StepLock, only_cargo_checks, quick_suite_steps, step_lock, step_resources,
    },
    diagnostics::{
        FailureEvidence, has_duplicate_failure, record_verification_failure_observation,
    },
    error_fingerprint, has_typecheck, normalize_error_fingerprint, run_verification,
    runner::{
        CancelBridge, FailureResolution, PlannedStep, resolve_verification_failure,
        run_verification_with_runner,
    },
    scope_repair_count, suite_steps,
};
use crate::process::{self, Cancellation};
use crate::repo::{
    FailureAction, FailureDecision, VerificationOutcome, capsule, log, rows, session, typecheck,
};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

mod lock_and_parallel_tests {
    use super::{
        CancelBridge, CandidateTests, FailureEvidence, PlannedStep, ResourceKey, Step, StepLock,
        StepOutput, VerificationOutcome, has_typecheck, only_cargo_checks, quick_suite_steps,
        run_verification_with_runner, step_lock, step_resources, suite_steps,
    };
    use crate::repo::{CandidateRun, log, rows};
    use crate::{
        process::{self, Cancellation, MockAgent},
        state::State,
        validation::{BUILD_LOCK, TYPECHECK_LOCK, repo_storage, wait_for_lock},
    };
    use anyhow::{Context, Result, anyhow};
    use rusqlite::params;
    use serde_json::json;
    use std::{
        collections::HashSet,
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
    fn quick_suite_steps_and_lock_classification_handle_checks_and_tests_flag() {
        assert!(only_cargo_checks("cargo check --tests"));
        assert!(only_cargo_checks(
            "cargo check --tests --manifest-path \"./a/Cargo.toml\" && cargo check --manifest-path \"./b/Cargo.toml\" --tests"
        ));
        assert!(!only_cargo_checks("cargo check --tests && cargo test"));

        let two_checks = "cargo check --tests --manifest-path \"./a/Cargo.toml\" && cargo check --manifest-path \"./b/Cargo.toml\" --tests";
        assert_eq!(suite_steps(two_checks).len(), 1);
        assert!(!has_typecheck(two_checks));
        let quick = quick_suite_steps(two_checks);
        assert_eq!(quick.len(), 2);
        assert_eq!(step_lock(&quick[0].1, false), StepLock::None);
        assert_eq!(step_lock(&quick[1].1, false), StepLock::None);
        assert_eq!(step_lock(&quick[0].1, true), StepLock::Build);

        let mixed =
            "cargo check --tests --manifest-path \"./a/Cargo.toml\" && npm --prefix \"./web\" run typecheck";
        let mixed_quick = quick_suite_steps(mixed);
        assert_eq!(mixed_quick.len(), 2);
        assert_eq!(step_lock(&mixed_quick[0].1, false), StepLock::None);
        assert_eq!(step_lock(&mixed_quick[1].1, false), StepLock::Typecheck);

        let with_nsh =
            "cargo check --tests --manifest-path \"./a/Cargo.toml\" && nsh check --format json \"./web\"";
        assert!(has_typecheck(with_nsh));
        let suite_with_nsh = suite_steps(with_nsh);
        assert_eq!(suite_with_nsh.len(), 2);
        assert_eq!(suite_with_nsh[1].1, Step::Check("web"));
        assert_eq!(step_lock(&suite_with_nsh[1].1, false), StepLock::Typecheck);
        assert_eq!(step_lock(&suite_with_nsh[1].1, true), StepLock::Build);

        let two_tests = "cargo test --manifest-path \"./a/Cargo.toml\" && cargo test --manifest-path \"./b/Cargo.toml\"";
        let kept_serial = quick_suite_steps(two_tests);
        assert_eq!(kept_serial.len(), 1);
        assert_eq!(step_lock(&kept_serial[0].1, false), StepLock::Build);

        let arbitrary = "echo \"cargo check && npm run typecheck\"";
        let arbitrary_steps = quick_suite_steps(arbitrary);
        assert_eq!(arbitrary_steps.len(), 1);
        assert_eq!(step_lock(&arbitrary_steps[0].1, false), StepLock::Build);

        let focused_args = vec!["test".to_owned()];
        assert_eq!(
            step_lock(&Step::Focused("cargo", &focused_args), false),
            StepLock::Build
        );
    }

    #[test]
    fn step_resources_detects_manifest_app_and_nsh_rust_dependencies() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        fs::create_dir_all(dir.join("mobile"))?;
        fs::create_dir_all(dir.join("web"))?;
        fs::write(
            dir.join("nsh.json"),
            serde_json::to_vec(&json!({
                "dependencies": {
                    "workbench-native": { "path": "ext/workbench-native" }
                }
            }))?,
        )?;
        fs::write(
            dir.join("mobile/nsh.json"),
            serde_json::to_vec(&json!({
                "dependencies": {
                    "workbench-mobile-native": { "path": "../ext/workbench-mobile-native" }
                }
            }))?,
        )?;
        fs::write(dir.join("web/nsh.json"), "{}")?;

        assert_eq!(
            step_resources(dir, &Step::Check("")),
            vec![
                ResourceKey::CargoManifest("ext/workbench-native/Cargo.toml".into()),
                ResourceKey::NshApp(String::new()),
            ]
        );
        assert_eq!(
            step_resources(dir, &Step::Check("mobile")),
            vec![
                ResourceKey::CargoManifest("ext/workbench-mobile-native/Cargo.toml".into()),
                ResourceKey::NshApp("mobile".into()),
            ]
        );
        assert_eq!(
            step_resources(dir, &Step::Check("web")),
            vec![ResourceKey::NshApp("web".into())]
        );
        assert_eq!(
            step_resources(
                dir,
                &Step::Shell("cargo check --tests --manifest-path \"./ext/workbench-native/Cargo.toml\"")
            ),
            vec![ResourceKey::CargoManifest(
                "ext/workbench-native/Cargo.toml".into()
            )]
        );
        assert_eq!(
            step_resources(dir, &Step::Shell("cargo check")),
            step_resources(
                dir,
                &Step::Shell("cargo check --manifest-path \"./Cargo.toml\" --tests")
            )
        );
        assert_eq!(
            step_resources(dir, &Step::Shell("npm --prefix \"./web\" run typecheck")),
            step_resources(dir, &Step::Shell("npm --prefix web run typecheck"))
        );
        Ok(())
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
    fn run_verification_quick_checks_run_in_parallel_bounded_and_isolated() -> Result<()> {
        let (_tmp, st, repo_dir, _) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"unexpected"}).to_string())
        }))?;
        fs::create_dir_all(repo_dir.join("mobile"))?;
        fs::write(repo_dir.join("mobile/nsh.json"), "{}")?;
        crate::project::git(&repo_dir, &["add", "mobile/nsh.json"])?;
        crate::project::git(&repo_dir, &["commit", "-m", "add mobile app"])?;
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
        let storage = repo_storage(&repo_dir, &cancel)?;
        let barrier = Arc::new(Barrier::new(2));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let state_dirs: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));

        let cmd = "cargo check --tests --manifest-path \"./a/Cargo.toml\" && cargo check --tests --manifest-path \"./b/Cargo.toml\" && npm --prefix \"./web\" run typecheck && nsh check --format json \"./mobile\"";
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:parallel-bounded",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(cmd.into()), true, false),
            2,
            &{
                let barrier = Arc::clone(&barrier);
                let in_flight = Arc::clone(&in_flight);
                let peak = Arc::clone(&peak);
                let state_dirs = Arc::clone(&state_dirs);
                move |planned: &PlannedStep<'_>,
                      state_dir: &Path,
                      _: &Cancellation,
                      _: &mut FailureEvidence| {
                    let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(active, Ordering::SeqCst);
                    assert!(
                        state_dir.is_dir(),
                        "isolated WORKBENCH_STATE dir must exist"
                    );
                    state_dirs
                        .lock()
                        .expect("state dirs lock poisoned")
                        .insert(state_dir.to_path_buf());
                    if planned.command.starts_with("cargo check") {
                        barrier.wait();
                    } else {
                        thread::sleep(Duration::from_millis(15));
                    }
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    Ok(ok_output())
                }
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        assert_eq!(
            state_dirs.lock().expect("state dirs lock poisoned").len(),
            4
        );

        let phases = st.read_snapshot(|db| {
            rows(
                db,
                "SELECT event AS 'event:json' FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='verification_phase' ORDER BY id",
                [],
            )
        })?;
        assert_eq!(phases.len(), 4);
        assert!(phases.iter().all(|row| row["event"]["status"] == "passed"));

        // Independent typecheck steps in the same batch share typecheck.lock and run concurrently.
        let tc_barrier = Arc::new(Barrier::new(2));
        let storage_ref = storage.clone();
        let tc_outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:parallel-tc",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(
                Some("npm --prefix \"./a\" run typecheck && npm --prefix \"./b\" run typecheck".into()),
                true,
                false,
            ),
            2,
            &move |_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                assert!(is_lock_held(&storage_ref, TYPECHECK_LOCK)?);
                tc_barrier.wait();
                Ok(ok_output())
            },
        )?;
        assert!(matches!(tc_outcome, VerificationOutcome::Ready(_)));
        assert!(!is_lock_held(&storage, TYPECHECK_LOCK)?);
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

    #[test]
    fn cancel_bridge_propagates_parent_cancel_and_aborts_task_on_drop() -> Result<()> {
        let parent = Cancellation::default();
        let fired = Arc::new(AtomicBool::new(false));
        let bridge = CancelBridge::new(&parent, {
            let fired = Arc::clone(&fired);
            move || fired.store(true, Ordering::SeqCst)
        })?;
        let child = bridge.cancel().clone();
        parent.cancel();
        process::runtime()?.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), child.cancelled())
                .await
                .expect("child cancel should fire promptly");
        });
        assert!(fired.load(Ordering::SeqCst));
        drop(bridge);

        let parent2 = Cancellation::default();
        let fired2 = Arc::new(AtomicBool::new(false));
        let bridge2 = CancelBridge::new(&parent2, {
            let fired2 = Arc::clone(&fired2);
            move || fired2.store(true, Ordering::SeqCst)
        })?;
        let child2 = bridge2.cancel().clone();
        drop(bridge2);
        parent2.cancel();
        thread::sleep(Duration::from_millis(25));
        assert!(!child2.is_cancelled());
        assert!(!fired2.load(Ordering::SeqCst));
        Ok(())
    }

    #[test]
    fn run_verification_deferred_checks_run_in_parallel_with_suite_quick_checks() -> Result<()> {
        let (_tmp, st, repo_dir, _) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"unexpected"}).to_string())
        }))?;
        fs::create_dir_all(repo_dir.join("web"))?;
        fs::write(repo_dir.join("web/nsh.json"), "{}")?;
        crate::project::git(&repo_dir, &["add", "web/nsh.json"])?;
        crate::project::git(&repo_dir, &["commit", "-m", "add web app"])?;
        let sha = crate::project::git(&repo_dir, &["rev-parse", "HEAD"])?;
        let root = repo_dir.to_string_lossy().into_owned();
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET base=?, candidate=? WHERE id='s1'",
                params![sha, sha],
            )?;
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled,current_attempt,artifact)
                 VALUES('t1','s1','k1','{}',0,'artifact_ready',1,'a1','art1')",
                [],
            )?;
            log(
                db,
                "s1",
                Some("t1"),
                Some("a1"),
                &json!({"kind":"task","typecheck":"deferred","app":"web","artifact":"art1"}),
            )?;
            Ok(())
        })?;

        let cancel = Cancellation::default();
        let barrier = Arc::new(Barrier::new(2));
        let seen_phases: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:deferred-parallel",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(
                Some("cargo check --tests --manifest-path \"./a/Cargo.toml\"".into()),
                true,
                false,
            ),
            2,
            &{
                let barrier = Arc::clone(&barrier);
                let seen_phases = Arc::clone(&seen_phases);
                move |planned: &PlannedStep<'_>,
                      _: &Path,
                      _: &Cancellation,
                      _: &mut FailureEvidence| {
                    seen_phases
                        .lock()
                        .expect("seen phases lock poisoned")
                        .push(planned.phase.to_owned());
                    barrier.wait();
                    Ok(ok_output())
                }
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        let mut phases = seen_phases.lock().expect("seen phases lock poisoned").clone();
        phases.sort();
        assert_eq!(phases, vec!["补验子任务类型", "模块检查"]);

        let tc_events = st.read_snapshot(|db| {
            rows(
                db,
                "SELECT event AS 'event:json' FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='candidate_typecheck' ORDER BY id",
                [],
            )
        })?;
        assert_eq!(tc_events.len(), 1);
        assert_eq!(tc_events[0]["event"]["app"], "web");
        Ok(())
    }
}

#[test]
fn structured_check_requires_successful_exit_and_consistent_report() {
    let check = |code, stdout| {
        typecheck::check_result(
            "web",
            process::CapturedOutput {
                code,
                stdout,
                stderr: "compiler unavailable".into(),
            },
        )
    };
    let mut report = json!({"version":1,"ok":true,"errors":0,"warnings":1,"diagnostics":[
        {"severity":"warning","code":"nsh-unknown-class","file":"../shared/View.tsx","message":"unknown class"}
    ]});
    let warnings = check(0, serde_json::to_vec(&report).unwrap());
    assert!(warnings.passed);
    assert_eq!(warnings.diagnostics[0]["file"], "shared/View.tsx");
    let failed = check(1, serde_json::to_vec(&report).unwrap());
    assert!(!failed.passed && failed.log.contains("compiler unavailable"));
    report["warnings"] = json!(0);
    assert!(!check(0, serde_json::to_vec(&report).unwrap()).passed);
    report["diagnostics"] = json!([]);
    assert!(check(0, serde_json::to_vec(&report).unwrap()).passed);
    report["version"] = json!(2);
    assert!(!check(0, serde_json::to_vec(&report).unwrap()).passed);
    report["version"] = json!(1);
    report["diagnostics"] =
        json!([{"severity":"error","code":"nsh-error","message":"missing tsconfig.json"}]);
    assert!(!check(0, serde_json::to_vec(&report).unwrap()).passed);
    report["ok"] = json!(false);
    report["errors"] = json!(1);
    for exit in [0, 1] {
        let env = check(exit, serde_json::to_vec(&report).unwrap());
        assert!(!env.passed);
        assert_eq!(env.diagnostics[0]["code"], "nsh-error");
        assert!(env.diagnostics[0]["file"].is_null());
        assert!(env.log.contains("missing tsconfig.json"));
    }
    for raw in ["", "progress\n{}", "{}", r#"{"ok":true,"diagnostics":[]}"#] {
        let result = check(0, raw.as_bytes().to_vec());
        assert!(!result.passed && result.log.contains("compiler unavailable"));
    }
}

fn setup_verification_fixture(
    mock: crate::process::MockAgent,
) -> Result<(
    tempfile::TempDir,
    std::sync::Arc<crate::state::State>,
    std::path::PathBuf,
    String,
)> {
    let tmp = tempfile::tempdir()?;
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir(&repo_dir)?;
    crate::project::git(&repo_dir, &["init", "-b", "main"])?;
    crate::project::git(&repo_dir, &["config", "core.autocrlf", "false"])?;
    crate::project::git(&repo_dir, &["config", "user.name", "Test"])?;
    crate::project::git(&repo_dir, &["config", "user.email", "test@example.com"])?;
    std::fs::write(repo_dir.join("README.md"), "seed\n")?;
    crate::project::git(&repo_dir, &["add", "."])?;
    crate::project::git(&repo_dir, &["commit", "-m", "seed"])?;
    let sha = crate::project::git(&repo_dir, &["rev-parse", "HEAD"])?;
    let mut st = crate::state::State::open(&tmp.path().join("state"))?;
    std::sync::Arc::get_mut(&mut st)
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

fn failing_command(msg_path: &Path) -> String {
    #[cfg(windows)]
    {
        format!("type \"{}\" & exit /b 1", msg_path.display())
    }
    #[cfg(not(windows))]
    {
        format!("cat \"{}\"; exit 1", msg_path.display())
    }
}

fn pass_if_exists_command(flag_path: &Path) -> String {
    #[cfg(windows)]
    {
        format!("type \"{}\"", flag_path.display())
    }
    #[cfg(not(windows))]
    {
        format!("cat \"{}\"", flag_path.display())
    }
}

#[test]
fn error_fingerprint_strips_dynamic_noise_and_preserves_distinct_failures() {
    let win_a = "\x1b[31m2026-12-20T19:40:43.123456Z ERROR\x1b[0m  thread 'verify' (1234) panicked at D:\\rust\\.worktrees\\agent\\candidate-1111aaaa\\ext\\src\\lib.rs:42:5:\r\n  http://127.0.0.1:54321/api port=54321 pid=10234 state=C:\\Users\\alice\\AppData\\Local\\Temp\\.tmpAbCdEf\\workbench.sqlite\n  finished in 12.5ms (total 0.42s)\t";
    let win_b = "  2026/12/21 08:05:09,456   ERROR thread 'verify' (9876) panicked at D:\\rust\\.worktrees\\agent\\candidate-2222bbbb\\ext\\src\\lib.rs:42:5:\nhttp://127.0.0.1:49152/api   Port 49152 PID: 98765 state=C:\\Users\\alice\\AppData\\Local\\Temp\\.tmpXyZ987\\workbench.sqlite\nfinished in 480 ms (total 1.85 s)";
    let fp_a = normalize_error_fingerprint(win_a);
    let fp_b = normalize_error_fingerprint(win_b);
    assert_eq!(fp_a, fp_b);
    for noise in [
        "\x1b",
        "2026-12-20",
        "54321",
        "10234",
        "12.5ms",
        "0.42s",
        ".tmpAbCdEf",
        "candidate-1111aaaa",
        "  ",
    ] {
        assert!(
            !fp_a.contains(noise),
            "fingerprint should strip {noise:?}: {fp_a}"
        );
    }

    let unix_a = "Sun, 20 Dec 2026 19:40:43 GMT timestamp=1734694843123 ws://[::1]:38123/ws 端口: 38123 进程号 4321 /home/dev/repo/.worktrees/agent/wt-11111111/app.ts /var/folders/ab/cdef12345/T/.tmpAbCdEf/sock 1m 02.3s";
    let unix_b = "19:40:59.500Z ts:1734694999999 ws://[::1]:49999/ws port: 49999 process_id=9999 /home/dev/repo/.worktrees/agent/wt-22222222/app.ts /tmp/.tmpXyZ987/sock 250µs";
    assert_eq!(
        normalize_error_fingerprint(unix_a),
        normalize_error_fingerprint(unix_b)
    );

    assert_ne!(
        normalize_error_fingerprint(
            r"D:\rust\.worktrees\agent\candidate-1111aaaa\src\foo.rs:10: assertion failed"
        ),
        normalize_error_fingerprint(
            r"D:\rust\.worktrees\agent\candidate-2222bbbb\src\bar.rs:10: assertion failed"
        )
    );
    assert_ne!(
        normalize_error_fingerprint("src/lib.rs:10: left: 3, right: 4"),
        normalize_error_fingerprint("src/lib.rs:11: left: 3, right: 4")
    );
    assert_ne!(
        normalize_error_fingerprint("failed to process 3 items"),
        normalize_error_fingerprint("failed to process 5 items")
    );
    assert!(
        normalize_error_fingerprint(r"D:\repo\src\template.rs:10: syntax error")
            .contains("template.rs")
    );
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
fn dispatch_verification_repair_propagates_scope_and_enforces_scope_cap() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = crate::state::State::open(tmp.path())?;
    st.write("root", |db| {
        db.execute("INSERT INTO projects(root) VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev)
             VALUES('s1','root','goal','main','base','building',1)",
            [],
        )?;
        let scope_a = "build:scope-a";
        for expected_count in 1..=MAX_VERIFY_REPAIRS {
            let failure = json!({
                "kind": "verification",
                "scope": scope_a,
                "candidate": format!("sha-{expected_count}"),
                "rev": expected_count as i64,
                "command": "cargo test",
                "complete": true,
                "full": false,
                "error": format!("failure {expected_count}"),
            });
            super::super::dispatch_verification_repair(
                db,
                "s1",
                &failure,
                format!("修复 {expected_count}"),
            )?;
            assert_eq!(scope_repair_count(db, "s1", scope_a)?, expected_count);
            let rev = session(db, "s1")?["rev"]
                .as_i64()
                .context("missing rev")?;
            assert_eq!(rev, (expected_count + 1) as i64);
            let repair = rows(
                db,
                "SELECT t.artifact,e.event AS 'event:json' FROM timeline e JOIN tasks t ON t.id=e.task
                 WHERE e.requirement=? AND t.enabled=1 AND json_extract(e.event,'$.kind')='verification_repair' AND json_extract(e.event,'$.rev')=? ORDER BY e.id",
                params!["s1", rev],
            )?
            .pop()
            .context("missing verification_repair row")?;
            assert_eq!(repair["event"]["scope"], scope_a);
        }
        let over_cap = super::super::dispatch_verification_repair(
            db,
            "s1",
            &json!({
                "kind": "verification",
                "scope": scope_a,
                "candidate": "sha-over",
                "rev": (MAX_VERIFY_REPAIRS + 1) as i64,
                "command": "cargo test",
                "error": "failure over cap",
            }),
            "超限返修".into(),
        );
        assert!(
            over_cap
                .unwrap_err()
                .to_string()
                .contains("同 scope 自动返修已达上限")
        );
        assert_eq!(scope_repair_count(db, "s1", scope_a)?, MAX_VERIFY_REPAIRS);

        let scope_b = "build:scope-b";
        assert_eq!(scope_repair_count(db, "s1", scope_b)?, 0);
        super::super::dispatch_verification_repair(
            db,
            "s1",
            &json!({
                "kind": "verification",
                "scope": scope_b,
                "candidate": "sha-b",
                "rev": (MAX_VERIFY_REPAIRS + 1) as i64,
                "command": "cargo test",
                "error": "failure b",
            }),
            "新 scope 返修".into(),
        )?;
        assert_eq!(scope_repair_count(db, "s1", scope_b)?, 1);
        assert_eq!(scope_repair_count(db, "s1", scope_a)?, MAX_VERIFY_REPAIRS);
        Ok(())
    })
}

#[test]
fn run_verification_aborts_on_normalized_duplicate_failure() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let msg_holder: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> =
        Arc::new(std::sync::Mutex::new(None));
    let mock_calls = calls.clone();
    let mock_msg = msg_holder.clone();
    let (tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(move |_, _, _| {
        mock_calls.fetch_add(1, Ordering::SeqCst);
        let path = mock_msg
            .lock()
            .expect("msg path lock poisoned")
            .clone()
            .expect("msg path set");
        std::fs::write(
            path,
            "2026-12-20 19:40:49 PID: 2222 127.0.0.1:50002 failed in 340 ms at D:\\rust\\.worktrees\\agent\\candidate-22222222\\src\\lib.rs:9 state=/tmp/.tmpXyZ987/db\n",
        )?;
        Ok(json!({"action":"retry","reason":"偶发波动"}).to_string())
    }))?;
    let msg_path = tmp.path().join("dup.txt");
    std::fs::write(
        &msg_path,
        "\x1b[31m2026-12-20T19:40:43.123Z pid=1111 127.0.0.1:50001 failed in 12ms at D:\\rust\\.worktrees\\agent\\candidate-11111111\\src\\lib.rs:9 state=/tmp/.tmpAbCdEf/db\x1b[0m\n",
    )?;
    *msg_holder.lock().expect("msg path lock poisoned") = Some(msg_path.clone());

    let root = repo_dir.to_string_lossy().into_owned();
    let cancel = Cancellation::default();
    let run = super::super::CandidateRun {
        st: &st,
        root: &root,
        session: "s1",
        token: "run1",
        attempt: "build:run1",
        cancel: &cancel,
    };
    let err = run_verification(
        run,
        "build:scope-dup",
        &repo_dir,
        &sha,
        1,
        CandidateTests::new(Some(failing_command(&msg_path)), true, false),
    )
    .err()
    .context("expected duplicate failure abort")?;
    assert!(err.to_string().contains("原命令再次出现相同失败"), "{err:#}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn run_verification_enforces_single_round_retry_cap() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let msg_holder: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> =
        Arc::new(std::sync::Mutex::new(None));
    let mock_calls = calls.clone();
    let mock_msg = msg_holder.clone();
    let (tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(move |_, _, _| {
        let n = mock_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let path = mock_msg
            .lock()
            .expect("msg path lock poisoned")
            .clone()
            .expect("msg path set");
        std::fs::write(path, format!("distinct failure {n}\n"))?;
        Ok(json!({"action":"retry","reason":"继续重试"}).to_string())
    }))?;
    let msg_path = tmp.path().join("retry.txt");
    std::fs::write(&msg_path, "distinct failure 0\n")?;
    *msg_holder.lock().expect("msg path lock poisoned") = Some(msg_path.clone());

    let root = repo_dir.to_string_lossy().into_owned();
    let cancel = Cancellation::default();
    let run = super::super::CandidateRun {
        st: &st,
        root: &root,
        session: "s1",
        token: "run1",
        attempt: "build:run1",
        cancel: &cancel,
    };
    let err = run_verification(
        run,
        "build:scope-retry",
        &repo_dir,
        &sha,
        1,
        CandidateTests::new(Some(failing_command(&msg_path)), true, false),
    )
    .err()
    .context("expected retry cap error")?;
    assert!(err.to_string().contains("单轮验证重试已达上限"), "{err:#}");
    assert_eq!(calls.load(Ordering::SeqCst), MAX_VERIFY_RETRIES + 1);
    Ok(())
}

#[test]
fn run_verification_enforces_scope_repair_cap_and_short_circuits_when_both_exhausted()
-> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let mock_calls = calls.clone();
    let (tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(move |_, _, _| {
        mock_calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({"action":"repair","reason":"再次返修"}).to_string())
    }))?;
    let root = repo_dir.to_string_lossy().into_owned();
    st.write(&root, |db| {
        for i in 1..=MAX_VERIFY_REPAIRS {
            log(
                db,
                "s1",
                None,
                None,
                &json!({"kind":"verification_repair","rev":i as i64,"scope":"build:scope-rep"}),
            )?;
        }
        Ok(())
    })?;
    let msg_path = tmp.path().join("repair.txt");
    std::fs::write(&msg_path, "distinct repair failure\n")?;
    let cancel = Cancellation::default();
    let run = super::super::CandidateRun {
        st: &st,
        root: &root,
        session: "s1",
        token: "run1",
        attempt: "build:run1",
        cancel: &cancel,
    };
    let err = run_verification(
        run,
        "build:scope-rep",
        &repo_dir,
        &sha,
        1,
        CandidateTests::new(Some(failing_command(&msg_path)), true, false),
    )
    .err()
    .context("expected repair cap error")?;
    assert!(err.to_string().contains("同 scope 自动返修已达上限"), "{err:#}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let both_calls = Arc::new(AtomicUsize::new(0));
    let msg_holder: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> =
        Arc::new(std::sync::Mutex::new(None));
    let mock_both_calls = both_calls.clone();
    let mock_both_msg = msg_holder.clone();
    let (tmp2, st2, repo_dir2, sha2) = setup_verification_fixture(Box::new(move |_, _, _| {
        let n = mock_both_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let path = mock_both_msg
            .lock()
            .expect("msg path lock poisoned")
            .clone()
            .expect("msg path set");
        std::fs::write(path, format!("distinct exhaust {n}\n"))?;
        Ok(json!({"action":"retry","reason":"继续重试"}).to_string())
    }))?;
    let root2 = repo_dir2.to_string_lossy().into_owned();
    st2.write(&root2, |db| {
        for i in 1..=MAX_VERIFY_REPAIRS {
            log(
                db,
                "s1",
                None,
                None,
                &json!({"kind":"verification_repair","rev":i as i64,"scope":"build:scope-both"}),
            )?;
        }
        Ok(())
    })?;
    let msg_path2 = tmp2.path().join("both.txt");
    std::fs::write(&msg_path2, "distinct exhaust 0\n")?;
    *msg_holder.lock().expect("msg path lock poisoned") = Some(msg_path2.clone());
    let run2 = super::super::CandidateRun {
        st: &st2,
        root: &root2,
        session: "s1",
        token: "run1",
        attempt: "build:run1",
        cancel: &cancel,
    };
    let err2 = run_verification(
        run2,
        "build:scope-both",
        &repo_dir2,
        &sha2,
        1,
        CandidateTests::new(Some(failing_command(&msg_path2)), true, false),
    )
    .err()
    .context("expected combined exhaustion short-circuit error")?;
    assert!(err2.to_string().contains("均已耗尽"), "{err2:#}");
    assert_eq!(both_calls.load(Ordering::SeqCst), MAX_VERIFY_RETRIES);
    Ok(())
}

#[test]
fn run_verification_allows_retry_and_repair_within_caps() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let retry_calls = Arc::new(AtomicUsize::new(0));
    let flag_holder: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> =
        Arc::new(std::sync::Mutex::new(None));
    let mock_retry_calls = retry_calls.clone();
    let mock_flag = flag_holder.clone();
    let (tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(move |_, _, _| {
        mock_retry_calls.fetch_add(1, Ordering::SeqCst);
        let path = mock_flag
            .lock()
            .expect("flag path lock poisoned")
            .clone()
            .expect("flag path set");
        std::fs::write(path, "ok\n")?;
        Ok(json!({"action":"retry","reason":"文件尚未就绪"}).to_string())
    }))?;
    let flag_path = tmp.path().join("ready.txt");
    *flag_holder.lock().expect("flag path lock poisoned") = Some(flag_path.clone());
    let root = repo_dir.to_string_lossy().into_owned();
    let cancel = Cancellation::default();
    let run = super::super::CandidateRun {
        st: &st,
        root: &root,
        session: "s1",
        token: "run1",
        attempt: "build:run1",
        cancel: &cancel,
    };
    let outcome = run_verification(
        run,
        "build:scope-pass",
        &repo_dir,
        &sha,
        1,
        CandidateTests::new(Some(pass_if_exists_command(&flag_path)), true, false),
    )?;
    match outcome {
        VerificationOutcome::Ready(tests) => assert!(tests.passed()),
        VerificationOutcome::Repair { .. } => bail!("expected Ready after retry"),
    }
    assert_eq!(retry_calls.load(Ordering::SeqCst), 1);

    let (tmp2, st2, repo_dir2, sha2) = setup_verification_fixture(Box::new(|_, _, _| {
        Ok(json!({"action":"repair","reason":"修复失败用例"}).to_string())
    }))?;
    let root2 = repo_dir2.to_string_lossy().into_owned();
    st2.write(&root2, |db| {
        for i in 1..MAX_VERIFY_REPAIRS {
            log(
                db,
                "s1",
                None,
                None,
                &json!({"kind":"verification_repair","rev":i as i64,"scope":"build:scope-ok"}),
            )?;
        }
        for i in 1..=5 {
            log(
                db,
                "s1",
                None,
                None,
                &json!({"kind":"verification_repair","rev":(10 + i) as i64,"scope":"build:scope-other"}),
            )?;
        }
        Ok(())
    })?;
    let msg_path2 = tmp2.path().join("fixable.txt");
    std::fs::write(&msg_path2, "fixable failure\n")?;
    let run2 = super::super::CandidateRun {
        st: &st2,
        root: &root2,
        session: "s1",
        token: "run1",
        attempt: "build:run1",
        cancel: &cancel,
    };
    let outcome2 = run_verification(
        run2,
        "build:scope-ok",
        &repo_dir2,
        &sha2,
        1,
        CandidateTests::new(Some(failing_command(&msg_path2)), true, false),
    )?;
    match outcome2 {
        VerificationOutcome::Repair { failure, reason } => {
            assert_eq!(failure["scope"], "build:scope-ok");
            assert_eq!(reason, "修复失败用例");
        }
        VerificationOutcome::Ready(_) => bail!("expected Repair within cap"),
    }
    Ok(())
}

#[test]
fn only_cargo_checks_accepts_tests_flag_and_rejects_non_check_commands() {
    for command in [
        "cargo check",
        "cargo check --tests",
        r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml""#,
        r#"cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#,
        r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml" --tests"#,
        r#"cargo check --tests && cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#,
        r#"cargo check --tests --manifest-path "./crates/a/Cargo.toml" && cargo check --manifest-path "./crates/b/Cargo.toml" --tests"#,
    ] {
        assert!(only_cargo_checks(command), "should accept: {command}");
    }
    for command in [
        "",
        "cargo test",
        r#"cargo test --manifest-path "./ext/workbench-native/Cargo.toml""#,
        "cargo build",
        "cargo build --tests",
        "cargo check --tests && cargo test",
        "cargo check --tests && cargo build",
        r#"cargo check --tests && nsh check --format json "./web""#,
    ] {
        assert!(!only_cargo_checks(command), "should reject: {command}");
    }
}

#[test]
fn suite_steps_splits_nsh_check_and_cargo_check_tests_commands() {
    let subcrate = r#"nsh check --format json "./web" && cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#;
    let steps = suite_steps(subcrate);
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].0, r#"nsh check --format json "./web""#);
    assert!(matches!(steps[0].1, Step::Check("web")));
    assert_eq!(
        steps[1].0,
        r#"cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#
    );
    assert!(matches!(
        steps[1].1,
        Step::Shell(
            r#"cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#
        )
    ));
    assert!(has_typecheck(subcrate));

    let root_crate = "cargo check --tests && nsh check --format json";
    let steps = suite_steps(root_crate);
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].0, "cargo check --tests");
    assert!(matches!(steps[0].1, Step::Shell("cargo check --tests")));
    assert_eq!(steps[1].0, "nsh check --format json");
    assert!(matches!(steps[1].1, Step::Check("")));
    assert!(has_typecheck(root_crate));

    let trailing_tests = r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml" --tests && nsh check --format json "./desktop""#;
    let steps = suite_steps(trailing_tests);
    assert_eq!(steps.len(), 2);
    assert_eq!(
        steps[0].0,
        r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml" --tests"#
    );
    assert!(matches!(
        steps[0].1,
        Step::Shell(
            r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml" --tests"#
        )
    ));
    assert_eq!(steps[1].0, r#"nsh check --format json "./desktop""#);
    assert!(matches!(steps[1].1, Step::Check("desktop")));
    assert!(has_typecheck(trailing_tests));
}

#[test]
fn verification_hooks_record_pass_fail_dedup_repair_and_never_block() -> Result<()> {
    let (_tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(|_, _, _| {
        Ok(json!({"action":"repair","reason":"修复边界断言并补齐空值处理"}).to_string())
    }))?;
    let root = repo_dir.to_string_lossy().into_owned();
    let cancel = Cancellation::default();

    // 1. Passing verification records Progress observation and deduplicates on same (scope, rev).
    for _ in 0..2 {
        let outcome = run_verification_with_runner(
            super::super::CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:obs-pass",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some("cargo check --tests".into()), true, true),
            2,
            &|_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                Ok(StepOutput {
                    code: 0,
                    passed: true,
                    log: String::new(),
                    full_log_chars: None,
                    diagnostics: vec![],
                })
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
    }
    let pass_obs = st.read_snapshot(|db| capsule::load_active_observations(db, "s1"))?;
    assert_eq!(pass_obs.len(), 1);
    assert_eq!(pass_obs[0].kind, capsule::ObservationKind::Progress);
    assert_eq!(pass_obs[0].priority, capsule::ObservationPriority::High);
    assert_eq!(
        pass_obs[0].source_type,
        capsule::ObservationSourceType::Verification
    );
    assert_eq!(
        pass_obs[0].source_ref.as_deref(),
        Some("verify:build:obs-pass:rev1:passed")
    );
    assert!(pass_obs[0].content.contains("全量验证通过"));

    // 2. Failing verification records Pitfall + Repair OpenItem, and duplicate normalized error deduplicates.
    let outcome = run_verification_with_runner(
        super::super::CandidateRun {
            st: &st,
            root: &root,
            session: "s1",
            token: "run1",
            attempt: "build:run1",
            cancel: &cancel,
        },
        "build:obs-fail",
        &repo_dir,
        &sha,
        1,
        CandidateTests::new(Some("cargo check --tests".into()), true, false),
        2,
        &|_: &PlannedStep<'_>,
          _: &Path,
          _: &Cancellation,
          evidence: &mut FailureEvidence| {
            evidence.observe("test capsule::tests::watermark_remap ... FAILED");
            Ok(StepOutput {
                code: 1,
                passed: false,
                log: "2026-12-20T10:00:00Z pid=1111 assertion failed at src/handoff.rs:42"
                    .into(),
                full_log_chars: None,
                diagnostics: vec![],
            })
        },
    )?;
    assert!(matches!(outcome, VerificationOutcome::Repair { .. }));

    // Re-recording an equivalent failure with different timestamp/pid deduplicates idempotently.
    st.write_silent(|db| {
        record_verification_failure_observation(
            db,
            "s1",
            "build:obs-fail",
            1,
            &json!({
                "failedPhase": "模块检查",
                "failedCommand": "cargo check --tests",
                "firstFailedCase": "capsule::tests::watermark_remap",
                "error": "候选验证失败：cargo check --tests: 退出码 1: 2026-12-21 12:34:56 PID: 9999 assertion failed at src/handoff.rs:42",
            }),
        );
        Ok(())
    })?;

    let all_obs = st.read_snapshot(|db| capsule::load_active_observations(db, "s1"))?;
    assert_eq!(all_obs.len(), 3);
    let fail_obs = all_obs
        .iter()
        .find(|o| {
            o.source_ref
                .as_deref()
                .is_some_and(|r| r.starts_with("verify:build:obs-fail:rev1:failed:"))
        })
        .context("missing verification failure observation")?;
    assert_eq!(fail_obs.kind, capsule::ObservationKind::Pitfall);
    assert!(fail_obs.content.contains("capsule::tests::watermark_remap"));

    let repair_obs = all_obs
        .iter()
        .find(|o| o.source_ref.as_deref() == Some("verify:build:obs-fail:rev1:repair"))
        .context("missing verification repair observation")?;
    assert_eq!(repair_obs.kind, capsule::ObservationKind::OpenItem);
    assert!(repair_obs.content.contains("修复边界断言并补齐空值处理"));

    // 3. Simulated DB failure on session_observations must not block verification pass.
    st.write_silent(|db| {
        db.execute_batch(
            "CREATE TRIGGER fail_verify_obs BEFORE INSERT ON session_observations
             BEGIN
                 SELECT RAISE(ABORT, 'simulated verification observation failure');
             END;",
        )?;
        Ok(())
    })?;
    let resilient = run_verification_with_runner(
        super::super::CandidateRun {
            st: &st,
            root: &root,
            session: "s1",
            token: "run1",
            attempt: "build:run1",
            cancel: &cancel,
        },
        "build:obs-resilient",
        &repo_dir,
        &sha,
        1,
        CandidateTests::new(Some("cargo check --tests".into()), true, false),
        2,
        &|_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
            Ok(StepOutput {
                code: 0,
                passed: true,
                log: String::new(),
                full_log_chars: None,
                diagnostics: vec![],
            })
        },
    )?;
    assert!(matches!(resilient, VerificationOutcome::Ready(_)));
    Ok(())
}

#[test]
fn verification_failure_offloads_full_log_to_timeline_outputs_fts_and_preserves_metadata()
-> Result<()> {
    let captured_prompt: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let saw_board_mcp = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tmp, mut st, repo_dir, sha) = setup_verification_fixture(Box::new(|_, _, _| {
        unreachable!("mock_session takes precedence")
    }))?;
    {
        let captured_prompt = Arc::clone(&captured_prompt);
        let saw_board_mcp = Arc::clone(&saw_board_mcp);
        let agent = &mut Arc::get_mut(&mut st).expect("unique state").agent;
        agent.mock = None;
        agent.mock_session = Some(Box::new(
            move |_cfg, invocation, session, board_mcp, _control, _cancel, _emit| {
                assert!(matches!(session, process::AgentSession::Ephemeral));
                saw_board_mcp.store(board_mcp.is_some(), std::sync::atomic::Ordering::SeqCst);
                *captured_prompt.lock().expect("prompt lock") =
                    Some(invocation.prompt.to_owned());
                Ok(json!({"action": "repair", "reason": "修复认证过期校验"}).to_string())
            },
        ));
    }
    let _keep_tmp = tmp;
    let root = repo_dir.to_string_lossy().into_owned();
    let cancel = Cancellation::default();

    let middle_token = "MIDDLE_STACK_SECRET_TOKEN_9942 中文栈帧";
    let full_log = format!(
        "HEAD_START_LINE\n{}\n{middle_token}\n{}\nTAIL_ASSERTION_LINE: expected token valid",
        "a".repeat(30_000),
        "b".repeat(30_000)
    );
    let raw_diags: Vec<Value> = (0..12)
        .map(|i| {
            json!({
                "severity": if i < 2 { "warning" } else { "error" },
                "file": format!("src/auth_{i}.rs"),
                "line": i + 1,
                "code": format!("E{i:04}"),
                "message": format!("diag {i}: {}", "详细报错".repeat(80)),
            })
        })
        .collect();

    let outcome = run_verification_with_runner(
        super::super::CandidateRun {
            st: &st,
            root: &root,
            session: "s1",
            token: "run1",
            attempt: "build:run1",
            cancel: &cancel,
        },
        "build:offload-1",
        &repo_dir,
        &sha,
        1,
        CandidateTests::new(Some("cargo test --lib".into()), true, false),
        2,
        &{
            let full_log = full_log.clone();
            let raw_diags = raw_diags.clone();
            move |_: &PlannedStep<'_>,
                  _: &Path,
                  _: &Cancellation,
                  evidence: &mut FailureEvidence| {
                evidence.observe("test auth::tests::token_expiry ... FAILED");
                evidence.observe("last observed state: waiting_for_ack");
                Ok(StepOutput {
                    code: 101,
                    passed: false,
                    log: full_log.clone(),
                    full_log_chars: Some(700_000),
                    diagnostics: raw_diags.clone(),
                })
            }
        },
    )?;

    assert!(saw_board_mcp.load(std::sync::atomic::Ordering::SeqCst));
    let VerificationOutcome::Repair { failure, reason } = outcome else {
        bail!("expected Repair outcome");
    };
    assert_eq!(reason, "修复认证过期校验");

    let timeline_id = failure["timelineId"]
        .as_i64()
        .context("missing timelineId on failure")?;
    assert!(timeline_id > 0);
    assert_eq!(failure["exitCode"], 101);
    assert_eq!(failure["firstFailedCase"], "auth::tests::token_expiry");
    assert_eq!(failure["lastObservedState"], "waiting_for_ack");
    assert_eq!(failure["hasFullLog"], true);
    assert_eq!(failure["fullLogChars"], 700_000);
    assert_eq!(failure["fullOutputChars"], 700_000);
    assert_eq!(failure["hasFullOutput"], true);
    assert_eq!(
        failure["errorFingerprint"].as_str().map(str::len),
        Some(64)
    );
    let key_tail = failure["keyTail"].as_str().context("missing keyTail")?;
    assert!(key_tail.chars().count() <= crate::prompts::VERIFICATION_KEY_TAIL_MAX_CHARS);
    assert!(key_tail.contains("TAIL_ASSERTION_LINE: expected token valid"));
    assert!(!key_tail.contains(middle_token));

    let prompt = captured_prompt
        .lock()
        .expect("prompt lock")
        .clone()
        .context("missing assessor prompt")?;
    assert!(prompt.contains(&format!(
        "context_read(source=\"timeline\", id=\"{timeline_id}\")"
    )));
    assert!(prompt.contains("context_search(sources=[\"verification\"])"));
    assert!(!prompt.contains(middle_token));

    st.read_snapshot(|db| {
        let stored_event_raw: String = db.query_row(
            "SELECT event FROM timeline WHERE id=?1",
            [timeline_id],
            |r| r.get(0),
        )?;
        assert!(!stored_event_raw.contains(middle_token));
        let stored_event: Value = serde_json::from_str(&stored_event_raw)?;
        assert_eq!(stored_event["hasFullOutput"], true);
        assert_eq!(stored_event["fullOutputChars"], 700_000);
        assert_eq!(stored_event["hasFullLog"], true);
        assert_eq!(stored_event["fullLogChars"], 700_000);
        let stored_diags = stored_event["diagnostics"]
            .as_array()
            .context("missing diagnostics")?;
        assert!(stored_diags.len() <= crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS);
        assert_eq!(stored_diags[0]["severity"], "error");

        let stored_output: String = db.query_row(
            "SELECT content FROM timeline_outputs WHERE timeline_id=?1",
            [timeline_id],
            |r| r.get(0),
        )?;
        assert_eq!(stored_output, full_log);

        let scope = crate::repo::context_recall::RecallScope {
            root: &root,
            requirement: "s1",
        };
        let search_res = crate::repo::context_recall::search(
            db,
            scope,
            &crate::repo::context_recall::ContextSearchQuery {
                query: "MIDDLE_STACK_SECRET_TOKEN_9942".into(),
                scope: crate::repo::context_recall::RecallSearchScope::Session,
                sources: vec![crate::repo::context_recall::RecallSearchSource::Verification],
                limit: Some(5),
                before_id: None,
                after_id: None,
            },
        )?;
        assert!(search_res.used_fts);
        assert_eq!(search_res.hits.len(), 1);
        assert_eq!(
            search_res.hits[0].source,
            crate::repo::context_recall::RecallItemSource::Timeline
        );
        assert_eq!(search_res.hits[0].id, timeline_id.to_string());
        assert!(search_res.hits[0].snippet.contains(middle_token));

        let mut offset = 0usize;
        let mut full_recalled = String::new();
        loop {
            let page = crate::repo::context_recall::read_item(
                db,
                scope,
                &crate::repo::context_recall::ContextReadRequest {
                    source: crate::repo::context_recall::RecallItemSource::Timeline,
                    id: Some(timeline_id.to_string()),
                    session_id: None,
                    offset_chars: offset,
                    max_chars: Some(crate::repo::context_recall::MAX_READ_MAX_CHARS),
                },
            )?;
            full_recalled.push_str(&page.content);
            match page.next_offset {
                Some(next) => offset = next,
                None => break,
            }
        }
        assert!(full_recalled.contains(middle_token));
        assert!(full_recalled.contains("TAIL_ASSERTION_LINE: expected token valid"));
        Ok(())
    })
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

#[test]
fn typecheck_check_result_preserves_full_log_above_40k_and_compacts_diagnostics() {
    let mut diagnostics = Vec::new();
    for i in 0..25 {
        let marker = if i == 12 {
            "MID_TS_ERR_7788"
        } else {
            "regular_ts_error"
        };
        diagnostics.push(json!({
            "severity": if i == 0 { "warning" } else { "error" },
            "code": format!("TS23{:02}", i),
            "file": format!("src/file_{i}.ts"),
            "line": i + 1,
            "column": 3,
            "message": format!("{marker}: {}", "type mismatch detail ".repeat(110)),
        }));
    }
    let report = json!({
        "version": 1,
        "ok": false,
        "errors": 24,
        "warnings": 1,
        "diagnostics": diagnostics,
    });
    let result = typecheck::check_result(
        "web",
        process::CapturedOutput {
            code: 1,
            stdout: serde_json::to_vec(&report).unwrap(),
            stderr: String::new(),
        },
    );
    assert!(!result.passed);
    assert!(result.log.chars().count() > 40_960);
    assert_eq!(result.full_log_chars, Some(result.log.chars().count()));
    assert!(result.log.contains("MID_TS_ERR_7788"));
    assert!(result.diagnostics.len() <= crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS);
    assert_eq!(result.diagnostics[0]["severity"], "error");
    let diag_total_chars: usize = result
        .diagnostics
        .iter()
        .map(|d| d.to_string().chars().count())
        .sum();
    assert!(diag_total_chars <= crate::prompts::VERIFICATION_DIAGNOSTICS_TOTAL_CHARS);
}
