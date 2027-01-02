use super::*;
use crate::state::{RegisteredJob, VerificationScope};

#[derive(Serialize, Deserialize)]
pub(super) enum Checks {
    Standard(bool),
    Command(String),
    Skip,
    Resolve,
}

#[derive(PartialEq, Eq)]
pub(super) enum Relation {
    Included,
    FastForward,
    Diverged,
}

pub(super) fn relation(root: &Path, head: &str, sha: &str) -> Result<Relation> {
    let tips = git(
        root,
        &[
            "--no-replace-objects",
            "merge-base",
            "--independent",
            head,
            sha,
        ],
    )?;
    Ok(if tips == head {
        Relation::Included
    } else if tips == sha {
        Relation::FastForward
    } else {
        Relation::Diverged
    })
}

pub(super) fn ensure_base_included(root: &Path, head: &str, base: &str) -> Result<()> {
    ensure!(
        relation(root, head, base)? == Relation::Included,
        "目标分支历史已改写，候选已保留，请先审查新的基线"
    );
    Ok(())
}

pub(super) fn delivered_commit_on_head(
    db: &Connection,
    root: &Path,
    session: &str,
    head: &str,
    candidate: &str,
) -> Result<Option<candidate::DeliveredCommit>> {
    if relation(root, head, candidate)? == Relation::Included {
        return Ok(Some(candidate::DeliveredCommit {
            base: None,
            sha: candidate.to_owned(),
        }));
    }
    let mut stmt = db.prepare(
        "SELECT json_extract(event,'$.base'), json_extract(event,'$.squash')
         FROM timeline
         WHERE requirement=?1
           AND json_extract(event,'$.kind')='delivery_squash'
           AND json_extract(event,'$.candidate')=?2
         ORDER BY id DESC
         LIMIT 16",
    )?;
    let records = stmt
        .query_map(params![session, candidate], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (base, squash) in records {
        let Some(squash) = squash.filter(|s| !s.trim().is_empty() && !s.starts_with('-')) else {
            continue;
        };
        if git(
            root,
            &[
                "--no-replace-objects",
                "cat-file",
                "-e",
                &format!("{squash}^{{commit}}"),
            ],
        )
        .is_err()
        {
            continue;
        }
        if relation(root, head, &squash)? == Relation::Included {
            return Ok(Some(candidate::DeliveredCommit {
                base: base.filter(|b| !b.trim().is_empty()),
                sha: squash,
            }));
        }
    }
    Ok(None)
}

pub(super) struct Pending {
    job: RegisteredJob,
    delivery: Delivery,
    checks: Checks,
    requested: Value,
}

pub(super) struct Delivery {
    root: String,
    session: String,
    token: String,
    attempt: String,
    rev: i64,
}

// Only a conflict from an explicit delivery can resume that delivery's checks.
fn recovery_checks(db: &Connection, s: &str, r: &Value) -> Result<Checks> {
    let event: Option<Value> = db.query_row(
        "SELECT request.event FROM timeline e
         JOIN timeline request ON request.requirement=e.requirement AND request.attempt=e.attempt
         WHERE e.requirement=? AND e.event->>'$.kind'='integration_conflict'
           AND e.event->>'$.source'='delivery' AND e.event->>'$.dir'=?
           AND e.event->>'$.candidate'=? AND request.event->>'$.kind'='delivery_reason'
           AND request.event->>'$.rev'=? AND request.event->>'$.targetBranch'=?
           AND NOT EXISTS(SELECT 1 FROM timeline stop WHERE stop.requirement=e.requirement
               AND stop.id>e.id AND stop.event->>'$.kind'='delivery_finished' AND stop.event->>'$.cancelled'=1)
         ORDER BY e.id DESC LIMIT 1",
        params![s, r["dir"].as_str(), r["candidate"].as_str(), r["rev"].as_i64(), r["branch"].as_str()],
        |row| row.get(0),
    ).optional()?;
    Ok(event
        .and_then(|e| serde_json::from_value(e["checks"].clone()).ok())
        .unwrap_or(Checks::Resolve))
}

pub(super) fn reserve(
    st: &Arc<State>,
    db: &Connection,
    root: &str,
    s: &str,
    r: &Value,
    checks: Checks,
) -> Result<Pending> {
    let token = id();
    let resolving = matches!(checks, Checks::Resolve);
    let checks = if resolving {
        recovery_checks(db, s, r)?
    } else {
        checks
    };
    if !matches!(checks, Checks::Resolve) {
        review::require_finished(&review::current(db, r)?)?;
    }
    st.cancel(s, Some("candidate-review"));
    let rev = r["rev"].as_i64().context("缺少候选版本")?;
    let delivery = Delivery::new(root, s, token, rev);
    ensure!(db.execute("UPDATE sessions SET state='building',candidate_run=?,error=NULL,question=NULL WHERE id=? AND rev=? AND base=? AND candidate=? AND state=?",
        params![delivery.token,s,rev,field(r,"base")?,field(r,"candidate")?,field(r,"state")?])? == 1,"候选已更新");
    let text = if resolving {
        "恢复整合冲突现场"
    } else {
        "开始准备候选交付"
    };
    log(
        db,
        s,
        None,
        Some(&delivery.attempt),
        &json!({"kind":"delivery_reason","text":text,"queued":false,"checks":checks,
            "rev":rev,"targetBranch":r["branch"],"candidate":r["candidate"]}),
    )?;
    let job = st.register_candidate(root, s, &delivery.token);
    Ok(Pending {
        job,
        checks,
        requested: json!({"branch":r["branch"],"base":r["base"],"candidate":r["candidate"],
            "dir":r["dir"],"resolve":resolving}),
        delivery,
    })
}

impl Pending {
    pub(super) fn start(self) {
        self.job.start(move |st, cancel| {
            let d = self.delivery;
            let mut failure_state = if self.requested["resolve"] == true {
                "integration_conflict"
            } else {
                "artifact_ready"
            };
            let result = d.prepare(
                &st,
                &cancel,
                self.checks,
                &self.requested,
                &mut failure_state,
            );
            if let Err(e) = d.finish(&st, &cancel, result, failure_state) {
                log::error!("无法保存候选交付结果: {e:#}");
            }
        });
    }
}

pub(super) struct PendingSimplification {
    job: RegisteredJob,
    simplification: Simplification,
}

struct Simplification {
    delivery: Delivery,
    base: String,
    candidate: String,
    dir: PathBuf,
}

pub(super) fn simplification_checkpoint(
    db: &Connection,
    s: &str,
    rev: i64,
) -> Result<Option<String>> {
    // Older successful simplifications recorded the verification and completion stage together.
    Ok(db.query_row(
        "SELECT e.event->>'$.candidate' FROM timeline e
         WHERE e.requirement=?1 AND e.event->>'$.rev'=?2 AND (
             e.event->>'$.kind'='simplification_checkpoint'
             OR (e.event->>'$.kind'='verification' AND e.event->>'$.status' IN ('passed','unverified')
                 AND EXISTS(SELECT 1 FROM timeline done WHERE done.requirement=e.requirement
                     AND done.attempt=e.attempt AND done.event->>'$.kind'='stage'
                     AND done.event->>'$.text'='简化完成，新候选已就绪')))
         ORDER BY e.id DESC LIMIT 1",
        params![s, rev],
        |row| row.get(0),
    ).optional()?)
}

pub(super) fn save_simplification_checkpoint(
    db: &Connection,
    s: &str,
    rev: i64,
    sha: &str,
) -> Result<()> {
    log(
        db,
        s,
        None,
        None,
        &json!({"kind":"simplification_checkpoint","rev":rev,"candidate":sha}),
    )
}

pub(super) fn reserve_simplification(
    st: &Arc<State>,
    db: &Connection,
    root: &str,
    s: &str,
    r: &Value,
) -> Result<PendingSimplification> {
    ensure!(
        r["state"] == "artifact_ready"
            && r["plan"].is_null()
            && r["question"].is_null()
            && r["analyzing"] == 0,
        "当前候选不可简化"
    );
    review::require_processed(db, r)?;
    let base = field(r, "base")?.to_owned();
    let candidate = field(r, "candidate")?.to_owned();
    let rev = r["rev"].as_i64().context("缺少候选版本")?;
    let token = id();
    let dir = worktree_dir(st, Path::new(root), "simplify", "candidate", &token);
    let path = dir.to_str().context("候选工作区路径无效")?;
    db.execute(
        "INSERT INTO worktrees(id,requirement,dir,base) VALUES(?,?,?,?)",
        params![token, s, path, base],
    )?;
    db.execute(
        "UPDATE sessions SET state='building',candidate_run=? WHERE id=?",
        params![token, s],
    )?;
    let delivery = Delivery::new(root, s, token, rev);
    delivery.event(db, json!({"kind":"stage","text":"正在简化候选"}))?;
    Ok(PendingSimplification {
        job: st.register_candidate(root, s, &delivery.token),
        simplification: Simplification {
            delivery,
            base,
            candidate,
            dir,
        },
    })
}

impl PendingSimplification {
    pub(super) fn start(self) {
        self.job.start(move |st, cancel| {
            let work = self.simplification;
            let result = work.prepare(&st, &cancel);
            if let Err(e) = work.finish(&st, &cancel, result) {
                log::error!("无法保存候选简化结果: {e:#}");
            }
        });
    }
}

fn build_simplification_prompt(
    roots: &[&Path],
    base: &str,
    head: &str,
    nsh_restrictions: bool,
) -> Result<String> {
    let skill =
        crate::skills::resolve_body(roots, "simplify")?.context("缺少内置 simplify 技能")?;
    Ok(crate::prompts::candidate_simplify_prompt(
        &crate::prompts::CandidateSimplifyPrompt {
            base,
            head,
            nsh_restrictions,
            skill_body: &skill,
        },
    ))
}

impl Simplification {
    fn current(&self, db: &Connection) -> Result<Value> {
        let r = self.delivery.current(db)?;
        ensure!(
            r["base"] == self.base && r["candidate"] == self.candidate,
            "候选已替换"
        );
        Ok(r)
    }

    fn prepare(
        &self,
        st: &Arc<State>,
        cancel: &Cancellation,
    ) -> Result<Option<(String, Vec<CandidateTests>)>> {
        let d = &self.delivery;
        let dir = &self.dir;
        let root = Path::new(&d.root);
        let path = dir.to_str().context("候选工作区路径无效")?;
        let head = self.candidate.as_str();
        let base = self.base.as_str();
        let changed = project::git_cancellable(
            root,
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "--ignore-submodules=none",
                "-z",
                base,
                head,
                "--",
            ],
            cancel,
        )?;
        if changed.is_empty() {
            return Ok(None);
        }
        let allowed: HashSet<_> = changed.split_terminator('\0').collect();
        fs::create_dir_all(dir.parent().context("缺少工作区父目录")?)?;
        project::git_cancellable(root, &["worktree", "add", "--detach", path, head], cancel)?;
        let git = |args: &[&str]| project::git_cancellable(dir, args, cancel);
        let agents = st.read(|db| crate::SessionRef::Repository(&d.session).read_agents(db))?;
        let commands = crate::validation::WorkerCommands::prepare(dir, base, cancel)?;
        let prompt =
            build_simplification_prompt(&[dir, root], base, head, commands.nsh_restrictions)?;
        let mut capture =
            process::UsageCapture::from_agent_config(&agents.worker).with_purpose("simplify");
        let run_res = st.agent.run_session(
            agents.worker,
            process::Invocation {
                dir,
                system_prompt: None,
                prompt: &prompt,
                schema: None,
                images: &[],
            },
            process::AgentSession::Ephemeral,
            Some(&commands),
            process::SessionPurpose::Simplify,
            cancel,
            |event| {
                if let Some(event) = capture.observe_raw(event) {
                    let _ = log_agent_event(st, &d.root, &d.session, &d.attempt, &event);
                }
            },
        );
        timeline::persist_usage_capture(
            st,
            &d.session,
            &d.attempt,
            &capture,
            run_res.is_ok(),
            cancel.is_cancelled(),
        );
        let reply = run_res?.replace("\r\n", "\n");
        ensure!(
            git(&["rev-parse", "HEAD"])? == head,
            "简化工作区 HEAD 已改变"
        );
        git(&["add", "-A"])?;
        let edited = git(&[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
            head,
            "--",
        ])?;
        if edited.is_empty() {
            return Ok(None);
        }
        let paths: Vec<_> = edited.split_terminator('\0').collect();
        ensure!(
            paths.iter().all(|path| allowed.contains(path)),
            "简化修改了候选范围之外的文件"
        );
        let (_, draft) = commit::split_reply(&reply);
        let message = commit::message(draft, &paths, commit::Operation::Simplify);
        git(&["commit", "-m", &message])?;
        let sha = git(&["rev-parse", "HEAD"])?;
        // Check the final commit too, including changes made by commit hooks.
        let committed = git(&[
            "diff",
            "--name-only",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
            head,
            &sha,
            "--",
        ])?;
        if committed.is_empty() {
            return Ok(None);
        }
        ensure!(
            committed
                .split_terminator('\0')
                .all(|path| allowed.contains(path)),
            "简化提交包含候选范围之外的文件"
        );
        project::check_candidate(dir, &sha, cancel)?;
        let (full, skip_module, acceptance) = st.write(&d.root, |db| {
            let r = self.current(db)?;
            db.execute(
                "UPDATE worktrees SET artifact=? WHERE id=?",
                params![sha, d.token],
            )?;
            Ok((
                full_test_requested(db, &d.session, d.rev)?,
                r["skip_module_verification"] == 1,
                pending_repair_tests(db, &d.session, d.rev)?,
            ))
        })?;
        let mut required: Vec<_> = acceptance.into_iter().map(|test| (test, None)).collect();
        if full || !skip_module {
            let preview = preview_tests(dir, base, &sha, full, cancel)?;
            match required.first_mut() {
                Some((prior, _)) if prior.command == preview.command => {
                    prior.full |= preview.full;
                }
                Some(_) if preview.command.is_none() => {}
                _ => required.push((preview, (!full).then_some(VerificationScope::Module))),
            }
        } else {
            d.work(st, cancel).skipped(VerificationScope::Module)?;
        }
        let mut verified = Vec::new();
        for (tests, optional) in required {
            let Some(outcome) = d
                .work(st, cancel)
                .verify(&d.attempt, dir, &sha, d.rev, tests, optional)?
            else {
                continue;
            };
            match outcome {
                VerificationOutcome::Ready(tests) => verified.push(tests),
                VerificationOutcome::Repair { failure, reason } => {
                    bail!("{reason}\n{}", field(&failure, "error")?);
                }
            }
        }
        if verified.is_empty() {
            verified.push(CandidateTests::new(None, false, false));
        }
        Ok(Some((sha, verified)))
    }

    fn finish(
        &self,
        st: &Arc<State>,
        cancel: &Cancellation,
        result: Result<Option<(String, Vec<CandidateTests>)>>,
    ) -> Result<()> {
        let d = &self.delivery;
        let gate = st.gate("session", &d.session);
        let _guard = gate.lock().expect("session lock poisoned");
        let stopping = st.finish_candidate(&d.session, cancel);
        let published = st.write(&d.root, |db| {
            let Some(stopping) = stopping else {
                return Ok(None);
            };
            let r = session(db, &d.session)?;
            if r["state"] != "building"
                || r["candidate_run"] != d.token
                || r["rev"] != d.rev
                || r["base"] != self.base
                || r["candidate"] != self.candidate
            {
                return Ok(None);
            }
            let (text, published) = match result {
                _ if stopping || cancel.is_cancelled() => ("简化已停止，原候选已保留", None),
                _ if r["analyzing"] == 1 || !r["plan"].is_null() || !r["question"].is_null() => {
                    ("会话要求已更新，原候选已保留", None)
                }
                Ok(None) => ("无需简化，原候选已保留", None),
                Err(e) => {
                    let error = format!("简化候选失败：{e:#}");
                    db.execute(
                        "UPDATE sessions SET error=? WHERE id=?",
                        params![error, d.session],
                    )?;
                    d.event(db, json!({"kind":"error","error":error}))?;
                    ("简化失败，原候选已保留", None)
                }
                Ok(Some((sha, verified))) => {
                    for tests in verified {
                        let passed = tests.passed();
                        let mut ev = json!({
                            "kind":"verification","candidate":sha,"rev":d.rev,"passed":passed,
                            "status":if passed { "passed" } else { "unverified" },
                            "command":tests.command,"complete":tests.complete,"full":tests.full,
                            "environment":tests.environment,"configuration":tests.configuration,
                        });
                        tests.attach_verification_metadata(&mut ev);
                        d.event(db, ev)?;
                    }
                    db.execute(
                        "UPDATE sessions SET candidate=?,dir=?,error=NULL WHERE id=?",
                        params![sha, self.dir.to_str(), d.session],
                    )?;
                    save_simplification_checkpoint(db, &d.session, d.rev, &sha)?;
                    ("简化完成，新候选已就绪", Some(sha))
                }
            };
            db.execute(
                "UPDATE sessions SET state='artifact_ready' WHERE id=?",
                [&d.session],
            )?;
            d.event(db, json!({"kind":"stage","text":text}))?;
            Ok(published)
        })?;
        if let Some(sha) = published {
            drop(_guard);
            candidate::prepare_squash(
                st, &d.root, &d.session, &d.attempt, &self.base, &sha, cancel,
            );
        } else {
            remove_worktree_dir(st, Path::new(&d.root), &self.dir)?;
            st.write(&d.root, |db| {
                db.execute("DELETE FROM worktrees WHERE id=?", [&d.token])?;
                Ok(())
            })?;
        }
        st.notify("attention");
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct TargetMoved;

impl fmt::Display for TargetMoved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("目标分支 HEAD 已变化")
    }
}

impl std::error::Error for TargetMoved {}

#[derive(Default)]
struct Verification {
    tests: Vec<CandidateTests>,
    module: Option<CandidateTests>,
    skip_full: bool,
    skip_module: bool,
    configured: Option<Option<String>>,
}

enum Outcome {
    Ready(Verification),
    Delivered(DeliveredCommit),
    Review,
    Conflict(String),
    Ask,
    Repair(Value, String),
}

enum IntegrationOutcome {
    Clean(Value),
    Resolved(Value),
    Conflict(String),
}

impl Delivery {
    pub(super) fn new(root: &str, session: &str, token: String, rev: i64) -> Self {
        Self {
            root: root.into(),
            session: session.into(),
            attempt: format!("build:{token}"),
            token,
            rev,
        }
    }

    fn work<'a>(&'a self, st: &'a Arc<State>, cancel: &'a Cancellation) -> CandidateRun<'a> {
        CandidateRun {
            st,
            root: &self.root,
            session: &self.session,
            token: &self.token,
            attempt: &self.attempt,
            cancel,
        }
    }
    fn current(&self, db: &Connection) -> Result<Value> {
        let r = session(db, &self.session)?;
        ensure!(
            r["candidate_run"] == self.token && r["state"] == "building" && r["rev"] == self.rev,
            "候选已替换"
        );
        Ok(r)
    }

    fn event(&self, db: &Connection, event: Value) -> Result<()> {
        log(db, &self.session, None, Some(&self.attempt), &event)
    }

    pub(super) fn rebuild(
        &self,
        st: &Arc<State>,
        dir: &Path,
        head: &str,
        cancel: &Cancellation,
    ) -> Option<String> {
        let result = st.read(|db| self.current(db)).and_then(|r| {
            match self.integrate(st, &r, dir, head, ConflictSource::Rebase, cancel)? {
                IntegrationOutcome::Clean(r) | IntegrationOutcome::Resolved(r) => {
                    Ok(Ok(field(&r, "candidate")?.to_owned()))
                }
                IntegrationOutcome::Conflict(reason) => Ok(Err(reason)),
            }
        });
        let outcome = match result {
            Ok(Ok(candidate)) => return Some(candidate),
            Ok(Err(reason)) => Ok(Outcome::Conflict(reason)),
            Err(e) => Err(e),
        };
        if let Err(e) = self.finish(st, cancel, outcome, "failed") {
            log::error!("无法保存候选重建结果: {e:#}");
        }
        None
    }

    fn integrate(
        &self,
        st: &Arc<State>,
        r: &Value,
        dir: &Path,
        head: &str,
        source: ConflictSource,
        cancel: &Cancellation,
    ) -> Result<IntegrationOutcome> {
        let root = Path::new(&self.root);
        let sha = field(r, "candidate")?;
        let base = field(r, "base")?;
        ensure_base_included(root, head, base)?;
        let tree = merge::FinalTree::new(st, &self.root, &self.session, base, sha, head, cancel)?;
        let path = dir.to_str().context("候选工作区路径无效")?;
        st.write(&self.root, |db| {
            self.current(db)?;
            db.execute(
                "INSERT INTO worktrees(id,requirement,dir,base) VALUES(?,?,?,?)",
                params![id(), self.session, path, head],
            )?;
            self.event(
                db,
                json!({
                    "kind":"stage","text":"基于目标分支最新提交整合候选最终版本",
                    "phase":"integrate_target","head":head,"candidate":sha,
                    "targetBranch":r["branch"],"source":source.as_str()
                }),
            )
        })?;
        fs::create_dir_all(dir.parent().context("缺少工作区父目录")?)?;
        project::git_cancellable(
            root,
            &[
                "--no-replace-objects",
                "worktree",
                "add",
                "--detach",
                path,
                &tree.head,
            ],
            cancel,
        )?;
        let outcome = match with_candidate_resolver(self.work(st, cancel), |resolver| {
            tree.integrate(dir, resolver, cancel)
        }) {
            Ok(outcome) => outcome,
            Err(err) => {
                if cancel.is_cancelled() {
                    return Err(err);
                }
                let Ok(paths) = tree.paused_conflict(dir, cancel) else {
                    return Err(err);
                };
                let reason = format!("{err:#}");
                st.write(&self.root, |db| {
                    ensure!(!cancel.is_cancelled(), "候选已停止");
                    self.current(db)?;
                    db.execute(
                        "UPDATE sessions SET dir=? WHERE id=?",
                        params![path, self.session],
                    )?;
                    self.event(
                        db,
                        json!({
                            "kind":"integration_conflict", "dir":path, "candidate":sha,
                            "head":head, "prefix":head, "paths":paths, "incoming":tree.incoming(),
                            "source":source.as_str(), "phase":"integration_conflict",
                            "targetBranch":r["branch"], "reason":reason
                        }),
                    )
                })?;
                return Ok(IntegrationOutcome::Conflict(reason));
            }
        };
        let resolved = outcome.resolved();
        let session = self.adopt(
            st,
            dir,
            head,
            sha,
            &outcome.head,
            Some((source, outcome.resolved_paths.as_slice())),
            cancel,
        )?;
        Ok(if resolved {
            IntegrationOutcome::Resolved(session)
        } else {
            IntegrationOutcome::Clean(session)
        })
    }

    fn adopt(
        &self,
        st: &Arc<State>,
        dir: &Path,
        head: &str,
        old_sha: &str,
        sha: &str,
        integration: Option<(ConflictSource, &[String])>,
        cancel: &Cancellation,
    ) -> Result<Value> {
        if integration.is_none() {
            ensure!(sha == old_sha, "恢复的候选已改变");
            merge::check_result(dir, head, &[old_sha.to_owned()], sha, cancel)?;
        }
        project::check_candidate(dir, sha, cancel)?;
        let adopted = st.write(&self.root, |db| {
            ensure!(!cancel.is_cancelled(), "候选已停止");
            let current = self.current(db)?;
            ensure!(current["candidate"] == old_sha, "候选已替换");
            db.execute(
                "UPDATE sessions SET base=?,candidate=?,dir=? WHERE id=?",
                params![head, sha, dir.to_str(), self.session],
            )?;
            db.execute(
                "UPDATE worktrees SET artifact=? WHERE requirement=? AND dir=?",
                params![sha, self.session, dir.to_str()],
            )?;
            if let Some((source, paths)) = integration {
                if old_sha != sha {
                    self.event(
                        db,
                        json!({
                            "kind":"integration_result","candidate":sha,"original":old_sha,
                            "base":current["base"],"head":head,"source":source.as_str()
                        }),
                    )?;
                }
                record_conflict_resolved(
                    db,
                    &self.session,
                    &self.attempt,
                    self.rev,
                    sha,
                    source,
                    paths,
                )?;
            }
            session(db, &self.session)
        })?;
        if old_sha != sha {
            candidate::prepare_squash(
                st,
                &self.root,
                &self.session,
                &self.attempt,
                head,
                sha,
                cancel,
            );
        }
        Ok(adopted)
    }

    fn resolve(&self, st: &Arc<State>, r: &Value, cancel: &Cancellation) -> Result<()> {
        let path = field(r, "dir")?;
        let dir = Path::new(path);
        let sha = field(r, "candidate")?;
        let event:Value = st.read(|db| Ok(db.query_row(
            "SELECT event FROM timeline WHERE requirement=? AND json_extract(event,'$.kind')='integration_conflict' AND json_extract(event,'$.dir')=? AND json_extract(event,'$.candidate')=? ORDER BY id DESC LIMIT 1",
            params![self.session,path,sha],|row| row.get(0))?))?;
        let head = field(&event, "head")?;
        let source = match event["source"].as_str() {
            Some("rebase") => ConflictSource::Rebase,
            _ => ConflictSource::Delivery,
        };
        ensure!(
            is_managed_worktree_dir(st, Path::new(&self.root), dir),
            "冲突工作区已改变"
        );
        let base = field(r, "base")?;
        ensure_base_included(Path::new(&self.root), head, base)?;
        let outcome = if let Some(incoming) = event.get("incoming") {
            let incoming = incoming.as_str().context("整合来源无效")?;
            let tree =
                merge::FinalTree::new(st, &self.root, &self.session, base, sha, head, cancel)?;
            let paths = serde_json::from_value(event["paths"].clone())?;
            with_candidate_resolver(self.work(st, cancel), |resolver| {
                tree.resume(dir, incoming, paths, resolver, cancel)
            })?
        } else {
            // Older worktrees may be partway through a multi-commit replay.
            let prefix = project::git_cancellable(dir, &["rev-parse", "HEAD"], cancel)?;
            if event["prefix"] == prefix && !merge::conflict_paths(dir, cancel)?.is_empty() {
                let paths: Vec<String> = serde_json::from_value(event["paths"].clone())?;
                with_candidate_resolver(self.work(st, cancel), |resolver| {
                    resolver.resolve(dir, head, sha, &paths, cancel)
                })?
            } else if let Ok(done) = merge::check_resolution(dir, head, sha, cancel) {
                done
            } else {
                // Recovery may have stopped between picks or at a later conflict.
                with_candidate_resolver(self.work(st, cancel), |resolver| {
                    merge::resume(dir, head, &[sha.to_owned()], resolver, cancel)
                })?
            }
        };
        self.adopt(
            st,
            dir,
            head,
            sha,
            &outcome.head,
            Some((source, outcome.resolved_paths.as_slice())),
            cancel,
        )?;
        Ok(())
    }

    fn current_for(&self, db: &Connection, expected: &Value) -> Result<Value> {
        let r = self.current(db)?;
        ensure!(
            r["candidate"] == expected["candidate"]
                && r["base"] == expected["base"]
                && r["dir"] == expected["dir"]
                && r["branch"] == expected["branch"],
            "候选或目标已更新"
        );
        Ok(r)
    }

    fn prepare(
        &self,
        st: &Arc<State>,
        cancel: &Cancellation,
        checks: Checks,
        requested: &Value,
        failure_state: &mut &'static str,
    ) -> Result<Outcome> {
        const MAX_RETRIES: usize = 2;
        let mut r = st.write(&self.root, |db| {
            let r = self.current_for(db, requested)?;
            if !matches!(checks, Checks::Resolve) {
                self.event(
                    db,
                    json!({"kind":"stage","phase":"delivery_start","text":"准备交付",
                    "targetBranch":r["branch"],"next":"核对目标分支与候选版本"}),
                )?;
            }
            Ok(r)
        })?;
        let mut resolved = requested["resolve"] == true;
        if resolved {
            self.resolve(st, &r, cancel)?;
            *failure_state = "artifact_ready";
            r = st.read(|db| self.current(db))?;
            if matches!(checks, Checks::Resolve) || r["conflict_delivery_policy"] != "auto" {
                return Ok(Outcome::Review);
            }
        }
        let original = field(requested, "candidate")?;
        let root = Path::new(&self.root);
        let mut meta = refresh_meta(st, &self.root)?;
        for retry in 0..=MAX_RETRIES {
            ensure!(!cancel.is_cancelled(), "候选已停止");
            ensure!(meta["branch"] == requested["branch"], "当前不是目标分支");
            let head = field(&meta, "head")?;
            let sha = field(&r, "candidate")?;
            let included = st
                .read_snapshot(|db| delivered_commit_on_head(db, root, &self.session, head, sha))?
                .is_some();
            if !included {
                ensure!(
                    meta["changes"].as_array().is_some_and(Vec::is_empty),
                    "目标工作区有未提交改动，候选已保留"
                );
                if relation(root, head, sha)? == Relation::Diverged {
                    let dir = worktree_dir(st, root, "integration", "integration", &id());
                    match self.integrate(st, &r, &dir, head, ConflictSource::Delivery, cancel)? {
                        IntegrationOutcome::Clean(integrated) => r = integrated,
                        IntegrationOutcome::Resolved(integrated) => {
                            if integrated["conflict_delivery_policy"] != "auto" {
                                return Ok(Outcome::Review);
                            }
                            resolved = true;
                            r = integrated;
                        }
                        IntegrationOutcome::Conflict(reason) => {
                            return Ok(Outcome::Conflict(reason));
                        }
                    }
                } else {
                    let base = field(&r, "base")?;
                    ensure_base_included(root, head, base)?;
                    merge::check_history(root, base, &[], sha, cancel)?;
                }
            }
            let verified = if included || r["candidate"] == head {
                None
            } else {
                match self.verify(st, cancel, &mut r, &checks, original, failure_state)? {
                    Outcome::Ready(verified) => Some(verified),
                    other => return Ok(other),
                }
            };
            match self.write(st, cancel, &r, &meta, verified.as_ref(), resolved) {
                Err(e) if e.is::<TargetMoved>() => {}
                result => return result,
            }
            let latest = refresh_meta(st, &self.root)?;
            ensure!(
                latest["branch"] == meta["branch"] && latest["commonDir"] == meta["commonDir"],
                "目标分支已切换，候选已保留"
            );
            ensure_base_included(root, field(&latest, "head")?, head)?;
            let exhausted = retry == MAX_RETRIES;
            st.write(&self.root, |db| {
                self.current(db)?;
                self.event(db, json!({"kind":"stage","phase":"integrate_target",
                    "text":if exhausted {"交付已暂停"} else {"重新整合候选"},
                    "targetBranch":r["branch"],"source":"delivery","previousHead":head,"head":latest["head"],
                    "reason":"准备交付期间目标分支已前进",
                    "next":if exhausted {"待目标分支稳定后重新交付"} else {"按最新提交重新整合并核对验证记录"}}))
            })?;
            meta = latest;
        }
        bail!("目标分支持续变化，交付已暂停，候选已保留，请待分支稳定后重新交付")
    }

    fn verify(
        &self,
        st: &Arc<State>,
        cancel: &Cancellation,
        r: &mut Value,
        checks: &Checks,
        original: &str,
        failure_state: &mut &'static str,
    ) -> Result<Outcome> {
        let root = Path::new(&self.root);
        if r["dir"].as_str().is_none_or(|p| !Path::new(p).is_dir()) {
            let wid = id();
            let restored = worktree_dir(st, root, "verify", "verify", &wid);
            let path = restored.to_str().context("候选工作区路径无效")?;
            let base = field(r, "base")?;
            let candidate = field(r, "candidate")?;
            st.write(&self.root, |db| {
                self.current(db)?;
                db.execute(
                    "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES(?,?,?,?,?)",
                    params![wid, self.session, path, base, candidate],
                )?;
                self.event(
                    db,
                    json!({"kind":"stage","text":"从保存的候选提交恢复工作区"}),
                )
            })?;
            fs::create_dir_all(restored.parent().context("缺少工作区父目录")?)?;
            project::git_cancellable(
                root,
                &["worktree", "add", "--detach", path, candidate],
                cancel,
            )?;
            *r = self.adopt(st, &restored, base, candidate, candidate, None, cancel)?;
        }
        let sha = field(r, "candidate")?;
        let dir = Path::new(field(r, "dir")?);
        project::check_candidate(dir, sha, cancel)?;
        let (full_requested, skip_full) = st.write(&self.root, |db| {
            let current = self.current(db)?;
            self.event(
                db,
                json!({"kind":"stage","phase":"verify","text":"核对交付验证",
                "targetBranch":r["branch"],"candidate":sha,"next":"验证通过后等待写入目标分支"}),
            )?;
            Ok((
                full_test_requested(db, &self.session, self.rev)?,
                current["skip_full_verification"] == 1,
            ))
        })?;
        let mut required = Vec::new();
        let mut verified = Verification::default();
        let work = self.work(st, cancel);
        let optional = (matches!(checks, Checks::Standard(false)) && !full_requested)
            .then_some(VerificationScope::Full);
        match checks {
            Checks::Skip if sha == original || skip_full => {
                work.skipped(VerificationScope::Full)?;
                if sha == original {
                    return Ok(Outcome::Ready(verified));
                }
                verified.skip_full = true;
            }
            Checks::Skip => return Ok(Outcome::Ask),
            Checks::Command(command) => required.push(CandidateTests::new(
                Some(command.clone()),
                true,
                full_requested,
            )),
            Checks::Resolve => unreachable!(),
            Checks::Standard(full) => {
                let full = *full || full_requested;
                if !full && skip_full {
                    work.skipped(VerificationScope::Full)?;
                    verified.skip_full = true;
                } else {
                    let repair = st.read(|db| pending_repair_tests(db, &self.session, self.rev))?;
                    let configured = project::verification_command(dir, cancel)?;
                    verified.configured = Some(configured.clone());
                    if let Some(command) = configured {
                        // A user-supplied failing check remains part of acceptance after its repair.
                        if let Some(mut prior) = repair.filter(|test| test.complete) {
                            if prior.command.as_deref() == Some(&command) {
                                prior.full = true;
                                required.push(prior);
                            } else {
                                required.push(prior);
                                required.push(CandidateTests::new(Some(command), true, true));
                            }
                        } else {
                            required.push(CandidateTests::new(Some(command), true, true));
                        }
                    } else if let Some(prior) =
                        repair.filter(|test| test.complete && (!full || test.full))
                    {
                        required.push(prior);
                    } else {
                        required.push(candidate_tests(dir, field(r, "base")?, sha, full, cancel)?);
                    }
                }
            }
        }
        for tests in required {
            if !tests.complete || tests.command.is_none() {
                return Ok(Outcome::Ask);
            }
            *failure_state = "failed";
            let environment = project::verification_environment(dir, cancel)?;
            if self.can_reuse_verification(st, dir, sha, &tests, &environment)? {
                verified.tests.push(tests);
                continue;
            }
            match work.verify(&self.attempt, dir, sha, self.rev, tests, optional)? {
                None => {
                    verified.skip_full = true;
                    break;
                }
                Some(VerificationOutcome::Repair { failure, reason }) => {
                    return Ok(Outcome::Repair(failure, reason));
                }
                Some(VerificationOutcome::Ready(tests)) => {
                    ensure!(tests.passed(), "最终验证未完整通过");
                    self.record_verification(st, sha, &tests)?;
                    verified.tests.push(tests);
                }
            }
        }
        if verified.skip_full && sha != original {
            *failure_state = "failed";
            let skip = st.read(|db| Ok(self.current(db)?["skip_module_verification"] == 1))?;
            if skip {
                work.skipped(VerificationScope::Module)?;
                verified.skip_module = true;
            } else {
                let tests = preview_tests(dir, field(r, "base")?, sha, false, cancel)?;
                match work.verify(
                    &self.attempt,
                    dir,
                    sha,
                    self.rev,
                    tests,
                    Some(VerificationScope::Module),
                )? {
                    None => verified.skip_module = true,
                    Some(VerificationOutcome::Repair { failure, reason }) => {
                        return Ok(Outcome::Repair(failure, reason));
                    }
                    Some(VerificationOutcome::Ready(tests)) => {
                        self.record_verification(st, sha, &tests)?;
                        // A completed preview is valid only for this delivery, never for full coverage.
                        verified.module = Some(tests);
                    }
                }
            }
        }
        *failure_state = "artifact_ready";
        Ok(Outcome::Ready(verified))
    }

    fn can_reuse_verification(
        &self,
        st: &State,
        dir: &Path,
        sha: &str,
        tests: &CandidateTests,
        environment: &str,
    ) -> Result<bool> {
        st.write(&self.root, |db| {
            self.current(db)?;
            let decision = self.verification_decision(db, dir, sha, tests, environment)?;
            let reuse = decision["reused"] == true;
            self.event(db, decision)?;
            Ok(reuse)
        })
    }

    fn verification_decision(
        &self,
        db: &Connection,
        dir: &Path,
        sha: &str,
        tests: &CandidateTests,
        environment: &str,
    ) -> Result<Value> {
        let command = tests.command.as_deref().context("缺少最终验证命令")?;
        let configuration = json!(crate::SessionRef::Repository(&self.session).read_agents(db)?);
        let prior = db.query_row(
                "SELECT e.id,e.requirement,
                        json_object('sha',e.event->>'$.candidate', 'command',e.event->>'$.command',
                            'configuration',e.event->'$.configuration','environment',e.event->>'$.environment',
                            'reportVersion',e.event->>'$.reportVersion',
                            'passed',e.event->>'$.passed','full',e.event->>'$.full')
                 FROM timeline e JOIN sessions s ON s.id=e.requirement
                 WHERE json_extract(e.event,'$.kind')='verification' AND s.root=?1
                   AND (e.requirement=?2 OR (?3<>'' AND json_extract(e.event,'$.candidate')=?4))
                 ORDER BY (json_extract(e.event,'$.candidate')=?4) DESC,
                          (json_extract(e.event,'$.command')=?5) DESC,
                          (json_extract(e.event,'$.configuration')=?6) DESC,
                          (json_extract(e.event,'$.environment')=?3) DESC,e.id DESC LIMIT 1",
                params![self.root,self.session,environment,sha,command,configuration],
                |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,Value>(2)?)),
            ).optional()?;
        let (reuse, reason) = match prior.as_ref().map(|record| &record.2) {
            None => (false, "首次执行此次交付验证"),
            Some(v) if v["sha"] != sha => (false, "候选提交已变化，验证整合后的代码"),
            Some(v) if v["command"] != command => (false, "当前验证命令没有匹配的通过记录"),
            Some(v) if v["reportVersion"] != 1 && super::verification::has_typecheck(command) => {
                (false, "旧记录缺少结构化类型检查结果，重新验证")
            }
            Some(v) if v["configuration"].is_null() => (false, "旧记录缺少验证配置，重新验证"),
            Some(v) if v["configuration"] != configuration => (false, "代理配置已变化，重新验证"),
            Some(v) if v["environment"] != environment => (false, "验证环境标识已变化，重新验证"),
            Some(v) if v["passed"] != 1 => (false, "上次同条件验证未通过或覆盖不完整"),
            Some(v) if tests.full && v["full"] != 1 => {
                (false, "交付要求完整验证，上次只运行了部分检查")
            }
            Some(_)
                if self.has_pending_typechecks(db, dir, sha, environment, &configuration)? =>
            {
                (false, "候选仍有 NSH 应用需要类型补验，重新验证")
            }
            _ => (true, "复用相同提交、命令、代理配置和环境的通过记录"),
        };
        Ok(
            json!({"kind":"verification_decision","text":reason,"reused":reuse,
                "candidate":sha,"command":command,"environment":environment,"configuration":configuration,
                "sourceEvent":prior.as_ref().map(|r|r.0),"sourceSession":prior.as_ref().map(|r|&r.1)}),
        )
    }

    fn has_pending_typechecks(
        &self,
        db: &Connection,
        dir: &Path,
        sha: &str,
        environment: &str,
        configuration: &Value,
    ) -> Result<bool> {
        Ok(
            typecheck::pending_apps(db, &self.session, sha, environment, configuration)?
                .iter()
                .any(|app| dir.join(app).join("nsh.json").is_file()),
        )
    }

    fn record_verification(&self, st: &State, sha: &str, tests: &CandidateTests) -> Result<()> {
        st.write(&self.root, |db| {
            self.current(db)?;
            let passed = tests.passed();
            let mut ev = json!({
                "kind":"verification","scope":self.attempt,"candidate":sha,"rev":self.rev,
                "passed":passed,"status":if passed { "passed" } else { "unverified" },
                "command":tests.command,"complete":tests.complete,"full":tests.full,
                "environment":tests.environment,"configuration":tests.configuration,
            });
            tests.attach_verification_metadata(&mut ev);
            self.event(db, ev)
        })
    }

    fn write(
        &self,
        st: &State,
        cancel: &Cancellation,
        r: &Value,
        target: &Value,
        verified: Option<&Verification>,
        resolved: bool,
    ) -> Result<Outcome> {
        let queue = format!("{}\0{}", field(target, "commonDir")?, field(r, "branch")?);
        let mut turn = st.register_delivery(&queue, cancel)?;
        st.write(&self.root, |db| {
            self.current(db)?;
            self.event(
                db,
                json!({"kind":"stage","phase":"delivery_queue","text":"等待写入目标分支",
                "targetBranch":r["branch"],"reason":"同一目标分支按就绪顺序写入",
                "next":"复查目标分支与验证记录"}),
            )
        })?;
        st.wait_delivery_turn(&queue, &turn)?;
        let delivery = st.gate("delivery", &self.root);
        let _lock = delivery.lock().expect("delivery lock poisoned");
        let gate = st.gate("session", &self.session);
        let _guard = gate.lock().expect("session lock poisoned");
        ensure!(!cancel.is_cancelled(), "候选已停止");
        let current = st.write(&self.root, |db| {
            let current = self.current_for(db, r)?;
            ensure!(
                current["plan"].is_null()
                    && current["question"].is_null()
                    && current["analyzing"] == 0,
                "会话要求正在更新，请在审查后重新交付"
            );
            review::require_finished(&review::current(db, &current)?)?;
            self.event(
                db,
                json!({"kind":"stage","phase":"await_write","text":"正在复查交付条件",
                "targetBranch":current["branch"],"next":"写入目标分支"}),
            )?;
            Ok(current)
        })?;
        if resolved && current["conflict_delivery_policy"] != "auto" {
            return Ok(Outcome::Review);
        }
        if let Some(verified) = verified {
            ensure!(
                (!verified.skip_full || current["skip_full_verification"] == 1)
                    && (!verified.skip_module || current["skip_module_verification"] == 1),
                "跳过验证设置已关闭，请重新交付"
            );
            let dir = Path::new(field(r, "dir")?);
            let sha = field(r, "candidate")?;
            project::check_candidate(dir, sha, cancel)?;
            if let Some(command) = &verified.configured {
                ensure!(
                    *command == project::verification_command(dir, cancel)?,
                    "验证命令已变化，请重新交付"
                );
            }
            if !verified.tests.is_empty() || verified.module.is_some() {
                let environment = project::verification_environment(dir, cancel)?;
                st.read_snapshot(|db| {
                    if let Some(module) = &verified.module {
                        let configuration =
                            json!(crate::SessionRef::Repository(&self.session).read_agents(db)?);
                        ensure!(
                            module.environment == environment
                                && module.configuration == configuration
                                && !self.has_pending_typechecks(
                                    db,
                                    dir,
                                    sha,
                                    &environment,
                                    &configuration
                                )?,
                            "模块检查已失效，请重新交付"
                        );
                    }
                    for tests in &verified.tests {
                        let decision =
                            self.verification_decision(db, dir, sha, tests, &environment)?;
                        ensure!(decision["reused"] == true, "验证记录已失效，请重新交付");
                    }
                    Ok(())
                })?;
            }
        }
        ensure!(
            st.finish_candidate(&self.session, cancel) == Some(false) && !cancel.is_cancelled(),
            "候选已停止"
        );
        let delivered = deliver_locked(st, &self.root, &self.session, &current, target)?;
        turn.committed = true;
        Ok(Outcome::Delivered(delivered))
    }

    fn finish(
        &self,
        st: &Arc<State>,
        cancel: &Cancellation,
        result: Result<Outcome>,
        failure_state: &str,
    ) -> Result<()> {
        let gate = st.gate("session", &self.session);
        let guard = gate.lock().expect("session lock poisoned");
        let committed = matches!(result, Ok(Outcome::Delivered(_)));
        let stopping = if committed {
            false
        } else {
            let Some(stopping) = st.finish_candidate(&self.session, cancel) else {
                return Ok(());
            };
            stopping || cancel.is_cancelled()
        };
        let r = st.read(|db| session(db, &self.session))?;
        let expected = if committed { "delivering" } else { "building" };
        if r["candidate_run"] != self.token || r["rev"] != self.rev || r["state"] != expected {
            return Ok(());
        }
        let mut error = None;
        let mut question = None;
        let mut repair = None;
        let mut delivered_commit = None;
        let manual = matches!(result, Ok(Outcome::Review));
        let state = if stopping {
            if manual {
                "artifact_ready"
            } else if let Ok(Outcome::Conflict(reason)) = result {
                error = Some(reason);
                "integration_conflict"
            } else if failure_state == "integration_conflict" {
                "integration_conflict"
            } else {
                "stopped"
            }
        } else {
            match result {
                Err(e) => {
                    error = Some(format!("{e:#}"));
                    failure_state
                }
                Ok(Outcome::Conflict(reason)) => {
                    error = Some(reason);
                    "integration_conflict"
                }
                Ok(Outcome::Review) => "artifact_ready",
                Ok(Outcome::Delivered(delivered)) => {
                    delivered_commit = Some(delivered);
                    "merged"
                }
                Ok(_)
                    if r["plan"].is_string()
                        || r["question"].is_object()
                        || r["analyzing"] == 1 =>
                {
                    error = Some("会话要求正在更新，请在审查后重新交付".into());
                    "artifact_ready"
                }
                Ok(Outcome::Ask) => {
                    question = Some(
                        json!({"mode":"single","prompt":MISSING_MERGE_TEST,"options":["补测","直接合并"],"recommendedIndex":null,"recommendation":null,"mergeCandidate":r["candidate"],"rev":self.rev}),
                    );
                    "paused"
                }
                Ok(Outcome::Repair(failure, reason)) => {
                    repair = Some((failure, reason));
                    "running"
                }
                Ok(Outcome::Ready(_)) => unreachable!(),
            }
        };
        let reschedule = repair.is_some();
        let repair_post = st.write(&self.root, |db| {
            if manual {
                self.event(db, json!({"kind":"stage","phase":"manual_confirm","targetBranch":r["branch"],
                    "text":"冲突已解决，候选待确认","next":"查看差异后确认合并"}))?;
            }
            let mut event = json!({"kind":"delivery_finished","state":state,"targetBranch":r["branch"],"cancelled":stopping});
            if committed {
                event["phase"] = json!("delivered");
                event["text"] = json!("交付完成");
            }
            self.event(db, event)?;
            if let Some((failure, reason)) = repair {
                return Ok(Some(dispatch_verification_repair(
                    db,
                    &self.session,
                    &failure,
                    reason,
                )?));
            }
            if let Some(delivered) = &delivered_commit {
                db.execute(
                    "UPDATE sessions SET state=?,error=?,question=coalesce(?,question),candidate=?,base=coalesce(?,base) WHERE id=? AND candidate_run=?",
                    params![
                        state,
                        error,
                        question,
                        delivered.sha,
                        delivered.base,
                        self.session,
                        self.token
                    ],
                )?;
            } else {
                db.execute(
                    "UPDATE sessions SET state=?,error=?,question=coalesce(?,question) WHERE id=? AND candidate_run=?",
                    params![state, error, question, self.session, self.token],
                )?;
            }
            if let Some(error) = &error {
                self.event(db, json!({"kind":"error","error":error}))?;
            }
            Ok(None)
        })?;
        drop(guard);
        if state == "merged" {
            cleanup_delivery(st, &self.root, &self.session, Some(&self.token))?;
            refresh_meta(st, &self.root)?;
            st.notify(&self.root);
            memory_auto::on_delivery_completed(st, &self.root, &self.session);
        }
        if let Some(post) = repair_post {
            st.emit_board_event(board::BoardEvent::PostCreated {
                root: self.root.clone(),
                post,
            });
        }
        if reschedule {
            schedule(st, &self.root, &self.session)?;
        }
        st.notify("attention");
        crate::gateway::repo_notice(
            &self.root,
            &self.session,
            match state {
                "merged" => "候选已合并",
                "artifact_ready" => "候选已保留，请审查",
                "running" => "验证失败，已派发返修",
                "stopped" => "交付已停止",
                _ => "候选交付需要处理",
            },
            None,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_only_delivery_cache_requires_structured_reports_for_deferred_apps() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        fs::create_dir(dir.path().join("web"))?;
        fs::write(dir.path().join("web/nsh.json"), "{}")?;
        let delivery = Delivery::new("root", "s", "run".into(), 1);
        let tests = CandidateTests::new(Some("nsh test".into()), true, true);
        let reuse = || delivery.can_reuse_verification(&st, dir.path(), "sha", &tests, "ci");
        let configuration = st.write("root", |db| {
            db.execute_batch(
                "INSERT INTO projects VALUES('root');
                 INSERT INTO sessions(id,root,goal,branch,base,state,candidate,candidate_run,rev)
                 VALUES('s','root','','main','base','building','sha','run',1);
                 INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,current_attempt,artifact)
                 VALUES('t','s','web','{}',0,'attempt','commit');",
            )?;
            let configuration = json!(crate::SessionRef::Repository("s").read_agents(db)?);
            delivery.event(db, json!({
                "kind":"verification","candidate":"sha","command":"nsh test","passed":true,
                "full":true,"complete":true,"environment":"ci","configuration":configuration
            }))?;
            Ok(configuration)
        })?;
        assert!(reuse()?);

        let defer = |app: &str| {
            let event = json!({
                "kind":"stage","typecheck":"deferred","artifact":"commit","app":app
            });
            st.write("root", |db| {
                log(db, "s", Some("t"), Some("attempt"), &event)
            })
        };
        defer("removed")?;
        assert!(reuse()?);
        defer("web")?;
        let mut report = json!({
            "kind":"candidate_typecheck","app":"web","candidate":"sha",
            "environment":"ci","configuration":configuration
        });
        st.write("root", |db| delivery.event(db, report.clone()))?;
        assert!(!reuse()?);
        st.read(|db| {
            let decision: Value = db.query_row(
                "SELECT event FROM timeline ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(decision["kind"], "verification_decision");
            assert_eq!(decision["reused"], false);
            assert!(field(&decision, "text")?.contains("补验"));
            Ok(())
        })?;

        report["reportVersion"] = json!(1);
        st.write("root", |db| delivery.event(db, report))?;
        assert!(reuse()?);
        Ok(())
    }
}
