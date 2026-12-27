use crate::{process, process::Cancellation, project};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{HashMap, hash_map::Entry},
    env,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
#[cfg(test)]
use std::process::Command;

pub(crate) fn repo_storage(dir: &Path, cancel: &Cancellation) -> Result<PathBuf> {
    let common = project::git_cancellable(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        cancel,
    )?;
    let storage = Path::new(&common).join("avalonz-validation");
    fs::create_dir_all(&storage)?;
    Ok(storage)
}

/// Lock file guarding heavyweight repository builds, installs, and test runs.
pub(crate) const BUILD_LOCK: &str = "build.lock";
/// Lock file guarding lightweight repository type-checking steps.
pub(crate) const TYPECHECK_LOCK: &str = "typecheck.lock";

/// Initial backoff when retrying cross-process validation lock contention.
const LOCK_INITIAL_BACKOFF: Duration = Duration::from_millis(5);
/// Upper bound for exponential backoff while waiting on a validation lock.
const LOCK_MAX_BACKOFF: Duration = Duration::from_millis(50);

/// Acquires an exclusive cross-process lock file named `name` inside `storage`.
pub(crate) fn wait_for_lock(storage: &Path, name: &str, cancel: &Cancellation) -> Result<fs::File> {
    let mut components = Path::new(name).components();
    ensure!(
        matches!(components.next(), Some(std::path::Component::Normal(_)))
            && components.next().is_none(),
        "无效锁名称: {name}"
    );
    ensure!(!cancel.is_cancelled(), "验证已停止");
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(storage.join(name))?;
    match file.try_lock() {
        Ok(()) => return Ok(file),
        Err(fs::TryLockError::WouldBlock) => {}
        Err(fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    process::runtime()?.block_on(async {
        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        let mut backoff = LOCK_INITIAL_BACKOFF;
        loop {
            ensure!(!cancel.is_cancelled(), "验证已停止");
            tokio::select! {
                biased;
                _ = &mut cancelled => bail!("验证已停止"),
                _ = tokio::time::sleep(backoff) => {}
            }
            ensure!(!cancel.is_cancelled(), "验证已停止");
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(fs::TryLockError::WouldBlock) => {
                    backoff = (backoff * 2).min(LOCK_MAX_BACKOFF);
                }
                Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    })
}

/// Acquires the repository-level `build.lock` guard.
pub(crate) fn wait_for_build(storage: &Path, cancel: &Cancellation) -> Result<fs::File> {
    wait_for_lock(storage, BUILD_LOCK, cancel)
}

#[cfg(test)]
mod lock_tests {
    use super::{BUILD_LOCK, Cancellation, TYPECHECK_LOCK, wait_for_build, wait_for_lock};
    use anyhow::Result;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Duration,
    };

    #[test]
    fn distinct_lock_names_do_not_block_each_other() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let cancel = Cancellation::default();
        let _build = wait_for_build(storage.path(), &cancel)?;
        let _typecheck = wait_for_lock(storage.path(), TYPECHECK_LOCK, &cancel)?;
        let _other = wait_for_lock(storage.path(), "other.lock", &cancel)?;
        Ok(())
    }

    #[test]
    fn same_lock_name_serializes_waiters_until_released() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let cancel = Cancellation::default();
        let build_guard = wait_for_lock(storage.path(), BUILD_LOCK, &cancel)?;

        let entered = Arc::new(AtomicBool::new(false));
        let acquired = Arc::new(AtomicBool::new(false));
        let waiter = {
            let dir = storage.path().to_path_buf();
            let cancel = cancel.clone();
            let entered = Arc::clone(&entered);
            let acquired = Arc::clone(&acquired);
            thread::spawn(move || -> Result<()> {
                entered.store(true, Ordering::SeqCst);
                let _guard = wait_for_build(&dir, &cancel)?;
                acquired.store(true, Ordering::SeqCst);
                Ok(())
            })
        };

        while !entered.load(Ordering::SeqCst) {
            thread::yield_now();
        }
        thread::sleep(Duration::from_millis(25));
        assert!(
            !acquired.load(Ordering::SeqCst),
            "wait_for_build must block while build.lock is held"
        );

        drop(build_guard);
        waiter.join().expect("waiter thread panicked")?;
        assert!(acquired.load(Ordering::SeqCst));
        Ok(())
    }

    #[test]
    fn wait_for_lock_honors_cancellation_and_rejects_invalid_names() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let cancelled = Cancellation::default();
        cancelled.cancel();
        let immediate = wait_for_lock(storage.path(), TYPECHECK_LOCK, &cancelled);
        assert!(
            immediate
                .expect_err("pre-cancelled lock must fail")
                .to_string()
                .contains("验证已停止")
        );

        for invalid in ["", "../escape.lock", "sub/name.lock"] {
            assert!(
                wait_for_lock(storage.path(), invalid, &Cancellation::default()).is_err(),
                "lock name {invalid:?} should be rejected"
            );
        }

        let hold = wait_for_lock(storage.path(), TYPECHECK_LOCK, &Cancellation::default())?;
        let wait_cancel = Cancellation::default();
        let started = Arc::new(AtomicBool::new(false));
        let waiter = {
            let dir = storage.path().to_path_buf();
            let cancel = wait_cancel.clone();
            let started = Arc::clone(&started);
            thread::spawn(move || {
                started.store(true, Ordering::SeqCst);
                wait_for_lock(&dir, TYPECHECK_LOCK, &cancel)
            })
        };
        while !started.load(Ordering::SeqCst) {
            thread::yield_now();
        }
        thread::sleep(Duration::from_millis(20));
        wait_cancel.cancel();
        let err = waiter
            .join()
            .expect("cancelled waiter thread panicked")
            .expect_err("contended lock should abort on cancel");
        assert!(err.to_string().contains("验证已停止"), "{err:#}");
        drop(hold);
        Ok(())
    }
}

fn install_proxy(source: &Path, target: &Path) -> io::Result<()> {
    fs::hard_link(source, target).or_else(|_| fs::copy(source, target).map(|_| ()))
}

pub(crate) fn executable(name: &str) -> Option<PathBuf> {
    executable_in(name, &env::var_os("PATH")?)
}

fn executable_in(name: &str, path: &OsStr) -> Option<PathBuf> {
    env::split_paths(path)
        .flat_map(|dir| {
            if cfg!(windows) {
                vec![
                    dir.join(format!("{name}.exe")),
                    dir.join(format!("{name}.cmd")),
                    dir.join(format!("{name}.bat")),
                ]
            } else {
                vec![dir.join(name)]
            }
        })
        .find(|p| {
            #[cfg(unix)]
            {
                use std::{ffi::CString, os::unix::ffi::OsStrExt};
                p.is_file()
                    && CString::new(p.as_os_str().as_bytes()).is_ok_and(|path| {
                        // SAFETY: path is a live, NUL-terminated pathname.
                        unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
                    })
            }
            #[cfg(not(unix))]
            {
                p.is_file()
            }
        })
        .and_then(|p| std::path::absolute(p).ok())
}

const GUARDED_TOOLS: [&str; 15] = [
    "cargo", "nsh", "npm", "npx", "pnpm", "yarn", "vitest", "jest", "pytest", "py.test", "python",
    "python3", "py", "go", "node",
];

fn build_guard_dir(
    nsh_restrictions: bool,
    path: &OsStr,
    previous_wrapper: Option<&OsStr>,
) -> Result<(tempfile::TempDir, Vec<(&'static str, OsString)>)> {
    let files = tempfile::tempdir()?;
    let bin = files.path();
    let wrapper = bin.join(format!("compiler-guard{}", env::consts::EXE_SUFFIX));
    fs::write(
        &wrapper,
        include_bytes!(concat!(env!("OUT_DIR"), "/worker-command.bin")),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))?;
    }
    if nsh_restrictions && let Some(previous) = previous_wrapper {
        fs::write(
            bin.join("previous-wrapper"),
            previous.to_str().context("编译器包装器路径编码无效")?,
        )?;
    }
    let mut env = vec![(
        "PATH",
        env::join_paths(std::iter::once(bin.to_owned()).chain(env::split_paths(path)))?,
    )];
    for name in GUARDED_TOOLS {
        let Some(real) = executable_in(name, path) else {
            continue;
        };
        let guard = bin.join(format!("{name}{}", env::consts::EXE_SUFFIX));
        fs::write(
            bin.join(format!("real-{name}")),
            real.to_str().context("工具路径编码无效")?,
        )?;
        install_proxy(&wrapper, &guard)?;
        if name == "cargo" {
            env.push(("CARGO", guard.into_os_string()));
        }
    }
    if nsh_restrictions {
        env.push(("RUSTC_WRAPPER", wrapper.into_os_string()));
    }
    Ok((files, env))
}

pub(crate) struct WorkerCommands {
    _files: tempfile::TempDir,
    dir: PathBuf,
    base: String,
    path: OsString,
    previous_wrapper: Option<OsString>,
    pub(crate) nsh_restrictions: bool,
    env: Vec<(&'static str, OsString)>,
}

impl WorkerCommands {
    pub(crate) fn prepare(dir: &Path, base: &str, cancel: &Cancellation) -> Result<Self> {
        Self::prepare_with_path(dir, base, cancel, &env::var_os("PATH").unwrap_or_default())
    }

    fn prepare_with_path(
        dir: &Path,
        base: &str,
        cancel: &Cancellation,
        path: &OsStr,
    ) -> Result<Self> {
        Self::prepare_with_env(dir, base, cancel, path, env::var_os("RUSTC_WRAPPER"))
    }

    fn prepare_with_env(
        dir: &Path,
        base: &str,
        cancel: &Cancellation,
        path: &OsStr,
        previous_wrapper: Option<OsString>,
    ) -> Result<Self> {
        let manifests =
            project::git_cancellable(dir, &["ls-files", "-z", "--", ":(glob)**/nsh.json"], cancel)?;
        let nsh_restrictions = !manifests.is_empty();
        let previous_wrapper = nsh_restrictions.then_some(previous_wrapper).flatten();
        let (files, env) = build_guard_dir(nsh_restrictions, path, previous_wrapper.as_deref())?;
        if nsh_restrictions {
            let bin = files.path();
            fs::write(
                bin.join("tree"),
                dir.to_str().context("工作区路径编码无效")?,
            )?;
            fs::write(bin.join("base"), base)?;
        }
        Ok(Self {
            _files: files,
            dir: dir.to_path_buf(),
            base: base.to_owned(),
            path: path.to_os_string(),
            previous_wrapper,
            nsh_restrictions,
            env,
        })
    }

    pub(crate) fn worktree_scope(&self) -> (&Path, &str, bool) {
        (&self.dir, &self.base, self.nsh_restrictions)
    }

    #[cfg(test)]
    pub(crate) fn apply(&self, cmd: &mut Command) {
        for (key, value) in &self.env {
            cmd.env(key, value);
        }
    }

    pub(crate) fn configure_codex(&self, config: &mut serde_json::Value) -> Result<()> {
        for (key, value) in &self.env {
            config[format!("shell_environment_policy.set.{key}")] =
                value.to_str().context("命令环境编码无效")?.into();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct GuardCacheKey {
    nsh_restrictions: bool,
    path: OsString,
    previous_wrapper: Option<OsString>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RegistryEntryKey {
    tree: PathBuf,
    base: String,
}

#[derive(Debug)]
struct ActiveEntry {
    refs: usize,
    file: PathBuf,
}

#[derive(Debug)]
struct WorktreeRegistry {
    trees_dir: PathBuf,
    next_id: u64,
    entries: HashMap<RegistryEntryKey, ActiveEntry>,
}

impl WorktreeRegistry {
    fn new(trees_dir: PathBuf) -> Self {
        Self {
            trees_dir,
            next_id: 0,
            entries: HashMap::new(),
        }
    }

    fn register(
        registry: &Arc<Mutex<Self>>,
        tree: PathBuf,
        base: String,
    ) -> Result<WorktreeGuardLease> {
        let tree_str = tree.to_str().context("工作区路径编码无效")?.to_owned();
        let key = RegistryEntryKey { tree, base };
        let mut guard = registry
            .lock()
            .expect("worktree guard registry lock poisoned");
        let state = &mut *guard;
        match state.entries.entry(key.clone()) {
            Entry::Occupied(mut occupied) => {
                occupied.get_mut().refs += 1;
            }
            Entry::Vacant(vacant) => {
                let id = state.next_id;
                state.next_id += 1;
                let file = write_tree_entry_atomic(&state.trees_dir, id, &tree_str, &key.base)?;
                vacant.insert(ActiveEntry { refs: 1, file });
            }
        }
        Ok(WorktreeGuardLease {
            registry: Arc::downgrade(registry),
            key,
        })
    }
}

fn write_tree_entry_atomic(trees_dir: &Path, id: u64, tree: &str, base: &str) -> Result<PathBuf> {
    let payload = serde_json::to_vec(&serde_json::json!({
        "tree": tree,
        "base": base,
    }))?;
    let tmp = trees_dir.join(format!(".tmp-{id}"));
    let target = trees_dir.join(format!("{id}.json"));
    if let Err(error) = fs::write(&tmp, &payload).and_then(|()| fs::rename(&tmp, &target)) {
        let _ = fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(target)
}

#[derive(Debug)]
struct CachedGuard {
    registry: Option<Arc<Mutex<WorktreeRegistry>>>,
    _files: tempfile::TempDir,
    env: Vec<(&'static str, OsString)>,
}

#[derive(Debug)]
#[must_use = "dropping the lease unregisters the worktree from the shared guard"]
pub(crate) struct WorktreeGuardLease {
    registry: Weak<Mutex<WorktreeRegistry>>,
    key: RegistryEntryKey,
}

impl Drop for WorktreeGuardLease {
    fn drop(&mut self) {
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        let file = {
            let Ok(mut state) = registry.lock() else {
                return;
            };
            let remove = match state.entries.get_mut(&self.key) {
                Some(entry) => {
                    entry.refs -= 1;
                    entry.refs == 0
                }
                None => false,
            };
            remove
                .then(|| state.entries.remove(&self.key).map(|entry| entry.file))
                .flatten()
        };
        if let Some(file) = file {
            let _ = fs::remove_file(file);
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct SharedWorkerGuard {
    guards: Mutex<HashMap<GuardCacheKey, CachedGuard>>,
}

impl SharedWorkerGuard {
    pub(crate) fn acquire(
        &self,
        commands: &WorkerCommands,
    ) -> Result<(Vec<(&'static str, OsString)>, Option<WorktreeGuardLease>)> {
        let (dir, base, nsh_restrictions) = commands.worktree_scope();
        let cache_key = GuardCacheKey {
            nsh_restrictions,
            path: commands.path.clone(),
            previous_wrapper: commands.previous_wrapper.clone(),
        };
        let (env, registry) = {
            let mut guards = self
                .guards
                .lock()
                .expect("shared worker guard lock poisoned");
            let cached = match guards.entry(cache_key) {
                Entry::Occupied(occupied) => occupied.into_mut(),
                Entry::Vacant(vacant) => {
                    let (files, env) = build_guard_dir(
                        nsh_restrictions,
                        &commands.path,
                        commands.previous_wrapper.as_deref(),
                    )?;
                    let registry = if nsh_restrictions {
                        let trees_dir = files.path().join("trees");
                        fs::create_dir(&trees_dir)?;
                        Some(Arc::new(Mutex::new(WorktreeRegistry::new(trees_dir))))
                    } else {
                        None
                    };
                    vacant.insert(CachedGuard {
                        registry,
                        _files: files,
                        env,
                    })
                }
            };
            (cached.env.clone(), cached.registry.clone())
        };
        let lease = match registry {
            Some(registry) => {
                let canonical = fs::canonicalize(dir)
                    .with_context(|| format!("解析工作区路径失败: {}", dir.display()))?;
                Some(WorktreeRegistry::register(
                    &registry,
                    canonical,
                    base.to_owned(),
                )?)
            }
            None => None,
        };
        Ok((env, lease))
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<SharedWorkerGuard>();
    assert_send_sync::<WorktreeGuardLease>();
};

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy_exit(commands: &WorkerCommands, dir: &Path, tool: &str, args: &[&str]) -> Result<i32> {
        let bin = commands._files.path();
        let mut cmd = Command::new(bin.join(format!("{tool}{}", env::consts::EXE_SUFFIX)));
        commands.apply(&mut cmd);
        let output = cmd
            .args(args)
            .current_dir(dir)
            .env_remove("npm_config_ignore_scripts")
            .env_remove("NPM_CONFIG_IGNORE_SCRIPTS")
            .output()?;
        if output.status.code() == Some(1) {
            let message = String::from_utf8_lossy(&output.stderr);
            assert!(message.contains("候选阶段"), "{tool} {args:?}: {message}");
        }
        Ok(output.status.code().unwrap())
    }

    fn repo_with_tools(names: &[&str]) -> Result<tempfile::TempDir> {
        let repo = tempfile::tempdir()?;
        let dir = repo.path();
        assert!(
            Command::new("git")
                .current_dir(dir)
                .args(["init", "-q"])
                .status()?
                .success()
        );
        let tools = dir.join("tools");
        fs::create_dir(&tools)?;
        for name in names {
            #[cfg(windows)]
            fs::write(
                tools.join(format!("{name}.cmd")),
                "@echo off\r\nif \"%~1\"==\"config\" if exist .npmrc (echo true & exit /b 0)\r\nif \"%~1\"==\"config\" (echo false & exit /b 0)\r\nexit /b 37\r\n",
            )?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let path = tools.join(name);
                fs::write(
                    &path,
                    "#!/bin/sh\nif [ \"$1\" = config ]; then if [ -f .npmrc ]; then echo true; else echo false; fi; exit 0; fi\nexit 37\n",
                )?;
                fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
            }
        }
        Ok(repo)
    }

    fn prepare(dir: &Path) -> Result<WorkerCommands> {
        WorkerCommands::prepare_with_path(
            dir,
            "HEAD",
            &Cancellation::default(),
            dir.join("tools").as_os_str(),
        )
    }

    #[test]
    fn worker_proxy_recognizes_tests_and_preserves_repo_build_policy() -> Result<()> {
        let repo = repo_with_tools(&[
            "cargo", "nsh", "npm", "pnpm", "yarn", "vitest", "jest", "pytest", "python", "python3",
            "go",
        ])?;
        let dir = repo.path();
        fs::write(
            dir.join("package.json"),
            serde_json::to_vec(&serde_json::json!({"scripts": {
                "ci": "npm run suite && npm run cycle",
                "cycle": "npm run loop",
                "loop": "npm run cycle",
                "suite": "npx vitest run example.test.ts",
                "test": "echo \"cargo test && jest\"",
                "test:unknown": "node scripts/test.js",
                "dynamic": "npm run $SUITE",
                "broken": "echo \"unterminated && jest",
                "compile": "nsh build"
            }}))?,
        )?;
        for nsh in [false, true] {
            if nsh {
                fs::write(dir.join("nsh.json"), "{}")?;
                assert!(
                    Command::new("git")
                        .current_dir(dir)
                        .args(["add", "nsh.json"])
                        .status()?
                        .success()
                );
            }
            let commands = prepare(dir)?;
            assert_eq!(commands.nsh_restrictions, nsh);
            let mut worker = Command::new("worker");
            commands.apply(&mut worker);
            let mut config = serde_json::json!({});
            commands.configure_codex(&mut config)?;
            for (key, value) in worker.get_envs() {
                let name = format!("shell_environment_policy.set.{}", key.to_string_lossy());
                assert_eq!(config[name].as_str(), value.and_then(OsStr::to_str));
            }
            assert!(worker.get_envs().any(|(key, _)| key == "CARGO"));
            assert_eq!(
                worker.get_envs().any(|(key, _)| key == "RUSTC_WRAPPER"),
                nsh
            );
            for (tool, args) in [
                ("cargo", &["test"][..]),
                ("cargo", &["+stable", "t", "one", "--", "--exact"]),
                ("nsh", &["test", "one"]),
                ("vitest", &["run", "one.test.ts", "-t", "case"]),
                ("jest", &["--runTestsByPath", "one.test.ts"]),
                ("pytest", &["one.py::test_case"]),
                ("python3", &["-m", "pytest", "-k", "case"]),
                ("python", &["-m", "unittest", "suite.Test.case"]),
                ("go", &["test", "-run", "^TestOne$", "./pkg"]),
                ("npm", &["exec", "--", "jest", "-t", "case"]),
                ("pnpm", &["exec", "vitest", "run"]),
                ("yarn", &["vitest", "run", "one.test.ts"]),
                ("npm", &["run", "ci", "--", "-t", "case"]),
            ] {
                assert_eq!(
                    proxy_exit(&commands, dir, tool, args)?,
                    1,
                    "{tool} {args:?}"
                );
            }
            for (tool, args) in [
                ("npm", &["test"][..]),
                ("npm", &["run", "test:missing"]),
                ("npm", &["run", "test:unknown"]),
                ("npm", &["run", "dynamic"]),
                ("npm", &["run", "broken"]),
                ("npm", &["run", "loop"]),
                ("python", &["script.py", "-m", "unittest"]),
                ("python", &["-m", "unittest", "--help"]),
                ("jest", &["--showConfig"]),
                ("go", &["list", "test"]),
                ("cargo", &["test", "--help"]),
            ] {
                assert_eq!(
                    proxy_exit(&commands, dir, tool, args)?,
                    37,
                    "{tool} {args:?}"
                );
            }
            for (tool, args) in [
                ("cargo", &["build"][..]),
                ("nsh", &["build"]),
                ("npm", &["run", "compile"]),
            ] {
                assert_eq!(
                    proxy_exit(&commands, dir, tool, args)?,
                    if nsh { 1 } else { 37 },
                    "{tool} {args:?}"
                );
            }
        }
        Ok(())
    }

    fn make_tools_dir(names: &[&str]) -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        for name in names {
            #[cfg(windows)]
            fs::write(
                dir.path().join(format!("{name}.cmd")),
                "@echo off\r\nif \"%~1\"==\"config\" if exist .npmrc (echo true & exit /b 0)\r\nif \"%~1\"==\"config\" (echo false & exit /b 0)\r\necho RUSTC_WRAPPER=%RUSTC_WRAPPER%\r\nexit /b 37\r\n",
            )?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let path = dir.path().join(name);
                fs::write(
                    &path,
                    "#!/bin/sh\nif [ \"$1\" = config ]; then if [ -f .npmrc ]; then echo true; else echo false; fi; exit 0; fi\necho \"RUSTC_WRAPPER=$RUSTC_WRAPPER\"\nexit 37\n",
                )?;
                fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
            }
        }
        Ok(dir)
    }

    fn tools_path_with_git(tools: &Path) -> Result<OsString> {
        let git = executable("git").context("missing git executable for test")?;
        let git_dir = git.parent().context("git executable has no parent dir")?;
        Ok(env::join_paths([tools, git_dir])?)
    }

    fn git_ok(dir: &Path, args: &[&str]) -> Result<String> {
        let output = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "git {:?} failed in {}: {}",
            args,
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    fn init_crate_repo(dir: &Path, crates: &[&str], nsh: bool) -> Result<String> {
        fs::create_dir_all(dir)?;
        git_ok(dir, &["init", "-q"])?;
        if nsh {
            fs::write(dir.join("nsh.json"), "{}")?;
        }
        for rel in crates {
            let crate_dir = if rel.is_empty() {
                dir.to_path_buf()
            } else {
                dir.join(rel)
            };
            fs::create_dir_all(crate_dir.join("src"))?;
            fs::write(
                crate_dir.join("Cargo.toml"),
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            )?;
            fs::write(
                crate_dir.join("src/lib.rs"),
                "pub fn value() -> u32 { 1 }\n",
            )?;
        }
        git_ok(dir, &["add", "-A"])?;
        git_ok(dir, &["commit", "-q", "-m", "init"])?;
        git_ok(dir, &["rev-parse", "HEAD"])
    }

    fn guard_bin_from_env(env_vars: &[(&'static str, OsString)]) -> PathBuf {
        let path = env_vars
            .iter()
            .find_map(|(key, value)| (*key == "PATH").then_some(value.as_os_str()))
            .expect("PATH override present");
        env::split_paths(path)
            .next()
            .expect("guard bin is first PATH entry")
    }

    fn shared_proxy_run(
        env_vars: &[(&'static str, OsString)],
        dir: &Path,
        tool: &str,
        args: &[&str],
    ) -> Result<(i32, String, String)> {
        let bin = guard_bin_from_env(env_vars);
        let mut cmd = Command::new(bin.join(format!("{tool}{}", env::consts::EXE_SUFFIX)));
        cmd.env_remove("RUSTC_WRAPPER")
            .env_remove("npm_config_ignore_scripts")
            .env_remove("NPM_CONFIG_IGNORE_SCRIPTS");
        for (key, value) in env_vars {
            cmd.env(key, value);
        }
        let output = cmd.args(args).current_dir(dir).output()?;
        let code = output
            .status
            .code()
            .expect("process exited with status code");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if code == 1 {
            assert!(
                stderr.contains("候选阶段"),
                "{tool} {args:?} in {}: {stderr}",
                dir.display()
            );
        }
        Ok((code, stdout, stderr))
    }

    fn shared_proxy_exit(
        env_vars: &[(&'static str, OsString)],
        dir: &Path,
        tool: &str,
        args: &[&str],
    ) -> Result<i32> {
        Ok(shared_proxy_run(env_vars, dir, tool, args)?.0)
    }

    fn list_tree_entries(bin: &Path) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(bin.join("trees"))? {
            let entry = entry?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(names)
    }

    #[test]
    fn shared_worker_guard_concurrent_worktrees_and_boundary_checks() -> Result<()> {
        let tools = make_tools_dir(&["cargo", "nsh", "rustc"])?;
        let path = tools_path_with_git(tools.path())?;
        let root = tempfile::tempdir()?;
        let wt_a = root.path().join("wt-a");
        let wt_b = root.path().join("wt-b");
        let outside = root.path().join("outside");
        let base_a = init_crate_repo(&wt_a, &["crates/changed", "crates/unchanged"], true)?;
        let base_b = init_crate_repo(&wt_b, &["crates/changed", "crates/unchanged"], true)?;
        let _base_out = init_crate_repo(&outside, &[""], true)?;

        fs::write(
            wt_a.join("crates/changed/src/lib.rs"),
            "pub fn value() -> u32 { 2 }\n",
        )?;
        fs::write(
            wt_b.join("crates/changed/src/lib.rs"),
            "pub fn value() -> u32 { 3 }\n",
        )?;
        fs::write(outside.join("src/lib.rs"), "pub fn value() -> u32 { 4 }\n")?;

        let cancel = Cancellation::default();
        let cmds_a = WorkerCommands::prepare_with_env(&wt_a, &base_a, &cancel, &path, None)?;
        let cmds_b = WorkerCommands::prepare_with_env(&wt_b, &base_b, &cancel, &path, None)?;
        assert_eq!(
            cmds_a.worktree_scope(),
            (wt_a.as_path(), base_a.as_str(), true)
        );
        assert_eq!(
            proxy_exit(&cmds_a, &wt_a.join("crates/changed"), "cargo", &["check"])?,
            37
        );
        assert_eq!(
            proxy_exit(&cmds_a, &wt_a.join("crates/unchanged"), "cargo", &["check"])?,
            1
        );

        let guard = SharedWorkerGuard::default();
        let (env_a, lease_a) = guard.acquire(&cmds_a)?;
        let (env_b, lease_b) = guard.acquire(&cmds_b)?;
        assert!(lease_a.is_some());
        assert!(lease_b.is_some());
        assert_eq!(env_a, env_b);
        assert!(env_a.iter().any(|(k, _)| *k == "PATH"));
        assert!(env_a.iter().any(|(k, _)| *k == "CARGO"));
        assert!(env_a.iter().any(|(k, _)| *k == "RUSTC_WRAPPER"));

        let bin = guard_bin_from_env(&env_a);
        let entries = list_tree_entries(&bin)?;
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .all(|name| name.ends_with(".json") && !name.starts_with('.'))
        );

        let wt_b_changed = wt_b.join("crates/changed/Cargo.toml");
        let outside_manifest = outside.join("Cargo.toml");
        let fake_rustc = tools
            .path()
            .join(if cfg!(windows) { "rustc.cmd" } else { "rustc" });
        let fake_rustc_str = fake_rustc.to_str().expect("utf8 rustc path");

        assert_eq!(
            shared_proxy_exit(&env_a, &wt_a.join("crates/changed"), "cargo", &["check"])?,
            37
        );
        assert_eq!(
            shared_proxy_exit(
                &env_a,
                &wt_a,
                "cargo",
                &["check", "--manifest-path", "crates/changed/Cargo.toml"]
            )?,
            37
        );
        assert_eq!(
            shared_proxy_exit(&env_a, &wt_b.join("crates/changed"), "cargo", &["check"])?,
            37
        );
        assert_eq!(
            shared_proxy_exit(
                &env_a,
                &wt_a,
                "cargo",
                &[
                    "check",
                    "--manifest-path",
                    wt_b_changed.to_str().expect("utf8")
                ]
            )?,
            37
        );
        assert_eq!(
            shared_proxy_exit(
                &env_a,
                &wt_a,
                "compiler-guard",
                &[fake_rustc_str, "--version"]
            )?,
            37
        );

        assert_eq!(
            shared_proxy_exit(&env_a, &wt_a.join("crates/unchanged"), "cargo", &["check"])?,
            1
        );
        assert_eq!(
            shared_proxy_exit(
                &env_a,
                &wt_b,
                "cargo",
                &["check", "--manifest-path", "crates/unchanged/Cargo.toml"]
            )?,
            1
        );
        assert_eq!(shared_proxy_exit(&env_a, &outside, "cargo", &["check"])?, 1);
        assert_eq!(
            shared_proxy_exit(
                &env_a,
                &wt_a,
                "cargo",
                &[
                    "check",
                    "--manifest-path",
                    outside_manifest.to_str().expect("utf8")
                ]
            )?,
            1
        );
        assert_eq!(shared_proxy_exit(&env_a, &wt_a, "cargo", &["build"])?, 1);
        assert_eq!(shared_proxy_exit(&env_a, &wt_a, "nsh", &["build"])?, 1);
        assert_eq!(shared_proxy_exit(&env_a, &wt_a, "cargo", &["test"])?, 1);
        assert_eq!(
            shared_proxy_exit(
                &env_a,
                &wt_a,
                "compiler-guard",
                &[fake_rustc_str, "main.rs"]
            )?,
            1
        );

        drop(lease_a);
        assert_eq!(list_tree_entries(&bin)?.len(), 1);
        assert_eq!(
            shared_proxy_exit(&env_a, &wt_a.join("crates/changed"), "cargo", &["check"])?,
            1
        );
        assert_eq!(
            shared_proxy_exit(&env_a, &wt_b.join("crates/changed"), "cargo", &["check"])?,
            37
        );

        drop(lease_b);
        assert!(list_tree_entries(&bin)?.is_empty());
        assert_eq!(
            shared_proxy_exit(&env_a, &wt_b.join("crates/changed"), "cargo", &["check"])?,
            1
        );

        drop(guard);
        assert!(!bin.exists());
        Ok(())
    }

    #[test]
    fn worker_guard_allows_cargo_check_tests_for_changed_crates_only() -> Result<()> {
        let tools = make_tools_dir(&["cargo", "nsh", "rustc"])?;
        let path = tools_path_with_git(tools.path())?;
        let root = tempfile::tempdir()?;
        let wt = root.path().join("wt");
        let outside = root.path().join("outside");
        let base = init_crate_repo(&wt, &["crates/changed", "crates/unchanged"], true)?;
        let _base_out = init_crate_repo(&outside, &[""], true)?;

        fs::write(
            wt.join("crates/changed/src/lib.rs"),
            "pub fn value() -> u32 { 2 }\n",
        )?;
        fs::write(outside.join("src/lib.rs"), "pub fn value() -> u32 { 3 }\n")?;

        let cancel = Cancellation::default();
        let changed_dir = wt.join("crates/changed");
        let unchanged_dir = wt.join("crates/unchanged");
        let outside_manifest = outside.join("Cargo.toml");
        let outside_manifest_str = outside_manifest.to_str().expect("utf8 manifest path");
        let outside_before = ["check", "--tests", "--manifest-path", outside_manifest_str];
        let outside_after = ["check", "--manifest-path", outside_manifest_str, "--tests"];

        const CHANGED: &str = "crates/changed/Cargo.toml";
        const UNCHANGED: &str = "crates/unchanged/Cargo.toml";
        let allowed_cases: [(&Path, &[&str]); 5] = [
            (&changed_dir, &["check"]),
            (&changed_dir, &["check", "--tests"]),
            (&wt, &["check", "--manifest-path", CHANGED]),
            (&wt, &["check", "--tests", "--manifest-path", CHANGED]),
            (&wt, &["check", "--manifest-path", CHANGED, "--tests"]),
        ];
        let blocked_cases: [(&Path, &[&str]); 17] = [
            (&unchanged_dir, &["check", "--tests"]),
            (&wt, &["check", "--tests", "--manifest-path", UNCHANGED]),
            (&wt, &["check", "--manifest-path", UNCHANGED, "--tests"]),
            (&outside, &["check", "--tests"]),
            (&wt, &outside_before),
            (&wt, &outside_after),
            (&wt, &["test"]),
            (&wt, &["test", "--no-run"]),
            (&wt, &["build"]),
            (&wt, &["build", "--tests"]),
            (&changed_dir, &["check", "--all-targets"]),
            (&changed_dir, &["check", "--tests", "--all-targets"]),
            (&changed_dir, &["check", "--tests", "--release"]),
            (&changed_dir, &["check", "--tests", "--tests"]),
            (&changed_dir, &["check", "--manifest-path", "--tests"]),
            (&changed_dir, &["check", "--test", "unit"]),
            (&changed_dir, &["+stable", "check", "--tests"]),
        ];

        for (previous, expected_wrapper) in [
            (None, "RUSTC_WRAPPER="),
            (Some(OsString::from("sccache")), "RUSTC_WRAPPER=sccache"),
        ] {
            let cmds = WorkerCommands::prepare_with_env(&wt, &base, &cancel, &path, previous)?;
            for (dir, args) in allowed_cases {
                assert_eq!(
                    proxy_exit(&cmds, dir, "cargo", args)?,
                    37,
                    "direct {args:?}"
                );
            }
            for (dir, args) in blocked_cases {
                assert_eq!(proxy_exit(&cmds, dir, "cargo", args)?, 1, "direct {args:?}");
            }

            let guard = SharedWorkerGuard::default();
            let (env_vars, _lease) = guard.acquire(&cmds)?;
            for (dir, args) in allowed_cases {
                let (code, stdout, _) = shared_proxy_run(&env_vars, dir, "cargo", args)?;
                assert_eq!(code, 37, "shared {args:?}");
                assert_eq!(stdout.trim(), expected_wrapper, "wrapper for {args:?}");
            }
            for (dir, args) in blocked_cases {
                assert_eq!(
                    shared_proxy_exit(&env_vars, dir, "cargo", args)?,
                    1,
                    "shared {args:?}"
                );
            }
            let (code, _, stderr) = shared_proxy_run(&env_vars, &wt, "cargo", &["build"])?;
            assert_eq!(code, 1);
            assert!(
                stderr.contains("cargo check --tests --manifest-path <受影响的 Cargo.toml>"),
                "unexpected build error message: {stderr}"
            );
        }
        Ok(())
    }
}
