use super::*;
use crate::state::{RegisteredJob, VerificationScope};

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
    queue: Option<String>,
}

pub(super) struct Delivery {
    root: String,
    session: String,
    token: String,
    attempt: String,
    rev: i64,
}

// Reserve the FIFO position and persist acceptance in the same transaction as the request receipt.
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
    if !resolving {
        review::require_finished(&review::current(db, r)?)?;
    }
    st.cancel(s, Some("candidate-review"));
    let queue = if resolving {
        None
    } else {
        let repos = st.repos.lock().expect("repository cache lock poisoned");
        let meta = repos.get(root).context("请先打开仓库")?;
        Some(format!(
            "{}\0{}",
            field(meta, "commonDir")?,
            field(r, "branch")?
        ))
    };
    let rev = r["rev"].as_i64().context("缺少候选版本")?;
    let delivery = Delivery::new(root, s, token, rev);
    ensure!(db.execute("UPDATE sessions SET state='building',candidate_run=?,error=NULL,question=NULL WHERE id=? AND rev=? AND base=? AND candidate=? AND state=?",
        params![delivery.token,s,rev,field(r,"base")?,field(r,"candidate")?,field(r,"state")?])? == 1,"候选已更新");
    let text = if resolving {
        "恢复整合冲突现场"
    } else {
        "等待目标分支交付"
    };
    log(
        db,
        s,
        None,
        Some(&delivery.attempt),
        &json!({"kind":"delivery_reason","text":text,"queued":!resolving}),
    )?;
    let job = st.register_delivery(root, s, &delivery.token, queue.clone());
    Ok(Pending {
        job,
        checks,
        queue,
        delivery,
    })
}

impl Pending {
    pub(super) fn start(self) {
        self.job.start(move |st, cancel| {
            let d = self.delivery;
            let mut failure_state = if matches!(self.checks, Checks::Resolve) {
                "integration_conflict"
            } else {
                "artifact_ready"
            };
            let result = (|| {
                if let Some(queue) = self.queue {
                    st.wait_delivery_turn(&queue, &d.token, &cancel)?;
                    st.write(&d.root, |db| {
                        d.current(db)?;
                        d.event(
                            db,
                            json!({"kind":"stage","phase":"delivery_start","text":"开始交付"}),
                        )
                    })?;
                }
                d.prepare(&st, &cancel, self.checks, &mut failure_state)
            })();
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
        st: &State,
        cancel: &Cancellation,
        result: Result<Option<(String, Vec<CandidateTests>)>>,
    ) -> Result<()> {
        let d = &self.delivery;
        let gate = st.gate("session", &d.session);
        let _guard = gate.lock().expect("session lock poisoned");
        let stopping = st.finish_candidate(&d.session, cancel);
        let published = st.write(&d.root, |db| {
            let Some(stopping) = stopping else {
                return Ok(false);
            };
            let r = session(db, &d.session)?;
            if r["state"] != "building"
                || r["candidate_run"] != d.token
                || r["rev"] != d.rev
                || r["base"] != self.base
                || r["candidate"] != self.candidate
            {
                return Ok(false);
            }
            let (text, published) = match result {
                _ if stopping || cancel.is_cancelled() => ("简化已停止，原候选已保留", false),
                _ if r["analyzing"] == 1 || !r["plan"].is_null() || !r["question"].is_null() => {
                    ("会话要求已更新，原候选已保留", false)
                }
                Ok(None) => ("无需简化，原候选已保留", false),
                Err(e) => {
                    let error = format!("简化候选失败：{e:#}");
                    db.execute(
                        "UPDATE sessions SET error=? WHERE id=?",
                        params![error, d.session],
                    )?;
                    d.event(db, json!({"kind":"error","error":error}))?;
                    ("简化失败，原候选已保留", false)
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
                    ("简化完成，新候选已就绪", true)
                }
            };
            db.execute(
                "UPDATE sessions SET state='artifact_ready' WHERE id=?",
                [&d.session],
            )?;
            d.event(db, json!({"kind":"stage","text":text}))?;
            Ok(published)
        })?;
        if !published {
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

enum Outcome {
    Deliver,
    Skipped { module: bool },
    AlreadyIncluded,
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
        merge::check_history(root, base, &[], sha, cancel)?;
        let path = dir.to_str().context("候选工作区路径无效")?;
        st.write(&self.root,|db| {
            self.current(db)?;
            db.execute("INSERT INTO worktrees(id,requirement,dir,base) VALUES(?,?,?,?)",params![self.token,self.session,path,head])?;
            self.event(db,json!({"kind":"stage","text":"基于目标分支最新提交整合候选","phase":"integrate_target","head":head,"candidate":sha}))
        })?;
        fs::create_dir_all(dir.parent().context("缺少工作区父目录")?)?;
        project::git_cancellable(root, &["worktree", "add", "--detach", path, head], cancel)?;
        let integration = merge::Integration {
            st: st.as_ref(),
            worktree: Some(&self.token),
            stage: &|text| {
                st.write(&self.root, |db| {
                    self.current(db)?;
                    self.event(db, json!({"kind":"stage","text":text}))
                })
            },
        };
        let inputs = [sha.to_owned()];
        let outcome = match with_candidate_resolver(self.work(st, cancel), |resolver| {
            merge::ordered(integration, dir, &inputs, cancel, |_| Ok(()), Some(resolver))
        }) {
            Ok(outcome) => outcome,
            Err(err) => {
                if cancel.is_cancelled() {
                    return Err(err);
                }
                let Ok(paths) = merge::paused_conflict(dir, head, &inputs, cancel) else {
                    return Err(err);
                };
                let prefix = project::git_cancellable(dir, &["rev-parse", "HEAD"], cancel)?;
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
                            "head":head, "prefix":prefix, "paths":paths,
                            "source":source.as_str()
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
            resolved.then_some((source, outcome.resolved_paths.as_slice())),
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
        st: &State,
        dir: &Path,
        head: &str,
        old_sha: &str,
        sha: &str,
        resolved: Option<(ConflictSource, &[String])>,
        cancel: &Cancellation,
    ) -> Result<Value> {
        merge::check_result(dir, head, &[old_sha.to_owned()], sha, cancel)?;
        project::check_candidate(dir, sha, cancel)?;
        st.write(&self.root, |db| {
            ensure!(self.current(db)?["candidate"] == old_sha, "候选已替换");
            db.execute(
                "UPDATE sessions SET base=?,candidate=?,dir=? WHERE id=?",
                params![head, sha, dir.to_str(), self.session],
            )?;
            db.execute(
                "UPDATE worktrees SET artifact=? WHERE requirement=? AND dir=?",
                params![sha, self.session, dir.to_str()],
            )?;
            if let Some((source, paths)) = resolved {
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
        })
    }

    fn resolve(&self, st: &Arc<State>, r: &Value, cancel: &Cancellation) -> Result<Outcome> {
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
        let prefix = project::git_cancellable(dir, &["rev-parse", "HEAD"], cancel)?;
        let outcome =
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
        Ok(Outcome::Review)
    }

    fn prepare(
        &self,
        st: &Arc<State>,
        cancel: &Cancellation,
        checks: Checks,
        failure_state: &mut &'static str,
    ) -> Result<Outcome> {
        let mut r = st.read(|db| self.current(db))?;
        if matches!(checks, Checks::Resolve) {
            return self.resolve(st, &r, cancel);
        }
        let meta = refresh_meta(st, &self.root)?;
        let head = field(&meta, "head")?;
        ensure!(meta["branch"] == r["branch"], "当前不是目标分支");
        let original = field(&r, "candidate")?.to_owned();
        let root = Path::new(&self.root);
        if st
            .read(|db| delivered_commit_on_head(db, root, &self.session, head, &original))?
            .is_some()
        {
            return Ok(Outcome::AlreadyIncluded);
        }
        let relation = relation(root, head, &original)?;
        ensure!(
            meta["changes"].as_array().is_some_and(Vec::is_empty),
            "目标工作区有未提交改动，候选已保留"
        );
        if relation == Relation::Diverged {
            let dir = worktree_dir(st, root, "integration", "integration", &self.token);
            match self.integrate(st, &r, &dir, head, ConflictSource::Delivery, cancel)? {
                IntegrationOutcome::Clean(integrated) => r = integrated,
                IntegrationOutcome::Resolved(_) => return Ok(Outcome::Review),
                IntegrationOutcome::Conflict(reason) => return Ok(Outcome::Conflict(reason)),
            }
        } else {
            let base = field(&r, "base")?;
            ensure_base_included(root, head, base)?;
            merge::check_history(root, base, &[], &original, cancel)?;
        }
        if r["dir"].as_str().is_none_or(|p| !Path::new(p).is_dir()) {
            let restored = worktree_dir(st, root, "verify", "verify", &self.token);
            let path = restored.to_str().context("候选工作区路径无效")?;
            let base = field(&r, "base")?;
            let candidate = field(&r, "candidate")?;
            st.write(&self.root, |db| {
                self.current(db)?;
                db.execute(
                    "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES(?,?,?,?,?)",
                    params![self.token, self.session, path, base, candidate],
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
            r = self.adopt(st, &restored, base, candidate, candidate, None, cancel)?;
        }
        let sha = field(&r, "candidate")?;
        let dir = Path::new(field(&r, "dir")?);
        project::check_candidate(dir, sha, cancel)?;
        let (full_requested, skip_full) = st.read(|db| {
            let current = self.current(db)?;
            Ok((
                full_test_requested(db, &self.session, self.rev)?,
                current["skip_full_verification"] == 1,
            ))
        })?;
        let mut required = Vec::new();
        let mut skip_full_delivery = false;
        let work = self.work(st, cancel);
        let optional = (matches!(checks, Checks::Standard(false)) && !full_requested)
            .then_some(VerificationScope::Full);
        match checks {
            Checks::Skip if sha == original || skip_full => {
                work.skipped(VerificationScope::Full)?;
                if sha == original {
                    return Ok(Outcome::Deliver);
                }
                skip_full_delivery = true;
            }
            Checks::Skip => return Ok(Outcome::Ask),
            Checks::Command(command) => {
                required.push(CandidateTests::new(Some(command), true, full_requested))
            }
            Checks::Resolve => unreachable!(),
            Checks::Standard(full) => {
                let full = full || full_requested;
                if !full && skip_full {
                    work.skipped(VerificationScope::Full)?;
                    skip_full_delivery = true;
                } else {
                    let repair = st.read(|db| pending_repair_tests(db, &self.session, self.rev))?;
                    let configured = project::verification_command(dir, cancel)?;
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
                        required.push(candidate_tests(dir, field(&r, "base")?, sha, full, cancel)?);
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
                continue;
            }
            match work.verify(&self.attempt, dir, sha, self.rev, tests, optional)? {
                None => {
                    skip_full_delivery = true;
                    break;
                }
                Some(VerificationOutcome::Repair { failure, reason }) => {
                    return Ok(Outcome::Repair(failure, reason));
                }
                Some(VerificationOutcome::Ready(tests)) => {
                    ensure!(tests.passed(), "最终验证未完整通过");
                    self.record_verification(st, sha, tests)?;
                }
            }
        }
        let mut module_skipped = false;
        if skip_full_delivery && sha != original {
            *failure_state = "failed";
            let skip = st.read(|db| Ok(self.current(db)?["skip_module_verification"] == 1))?;
            if skip {
                work.skipped(VerificationScope::Module)?;
                module_skipped = true;
            } else {
                let tests = preview_tests(dir, field(&r, "base")?, sha, false, cancel)?;
                match work.verify(
                    &self.attempt,
                    dir,
                    sha,
                    self.rev,
                    tests,
                    Some(VerificationScope::Module),
                )? {
                    None => module_skipped = true,
                    Some(VerificationOutcome::Repair { failure, reason }) => {
                        return Ok(Outcome::Repair(failure, reason));
                    }
                    Some(VerificationOutcome::Ready(tests)) => {
                        self.record_verification(st, sha, tests)?
                    }
                }
            }
        }
        *failure_state = "artifact_ready";
        Ok(if skip_full_delivery {
            Outcome::Skipped {
                module: module_skipped,
            }
        } else {
            Outcome::Deliver
        })
    }

    fn can_reuse_verification(
        &self,
        st: &State,
        dir: &Path,
        sha: &str,
        tests: &CandidateTests,
        environment: &str,
    ) -> Result<bool> {
        let command = tests.command.as_deref().context("缺少最终验证命令")?;
        st.write(&self.root, |db| {
            self.current(db)?;
            let configuration=json!(crate::SessionRef::Repository(&self.session).read_agents(db)?);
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
            let (reuse,reason) = match prior.as_ref().map(|record| &record.2) {
                None => (false,"首次执行此次交付验证"),
                Some(v) if v["sha"]!=sha => (false,"候选提交已变化，验证整合后的代码"),
                Some(v) if v["command"]!=command => (false,"当前验证命令没有匹配的通过记录"),
                Some(v) if v["reportVersion"]!=1 && super::verification::has_typecheck(command) => (false,"旧记录缺少结构化类型检查结果，重新验证"),
                Some(v) if v["configuration"].is_null() => (false,"旧记录缺少验证配置，重新验证"),
                Some(v) if v["configuration"]!=configuration => (false,"代理配置已变化，重新验证"),
                Some(v) if v["environment"]!=environment => (false,"验证环境标识已变化，重新验证"),
                Some(v) if v["passed"]!=1 => (false,"上次同条件验证未通过或覆盖不完整"),
                Some(v) if tests.full && v["full"]!=1 => (false,"交付要求完整验证，上次只运行了部分检查"),
                Some(_) if typecheck::pending_apps(db, &self.session, sha, environment, &configuration)?
                    .iter().any(|app| dir.join(app).join("nsh.json").is_file()) =>
                    (false,"候选仍有 NSH 应用需要类型补验，重新验证"),
                _ => (true,"复用相同提交、命令、代理配置和环境的通过记录"),
            };
            self.event(db,json!({"kind":"verification_decision","text":reason,"reused":reuse,
                "candidate":sha,"command":command,"environment":environment,"configuration":configuration,
                "sourceEvent":prior.as_ref().map(|r|r.0),"sourceSession":prior.as_ref().map(|r|&r.1)}))?;
            Ok(reuse)
        })
    }

    fn record_verification(&self, st: &State, sha: &str, tests: CandidateTests) -> Result<()> {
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

    fn finish(
        &self,
        st: &Arc<State>,
        cancel: &Cancellation,
        result: Result<Outcome>,
        failure_state: &str,
    ) -> Result<()> {
        let gate = st.gate("session", &self.session);
        let guard = gate.lock().expect("session lock poisoned");
        let Some(stopping) = st.finish_candidate(&self.session, cancel) else {
            return Ok(());
        };
        let r = st.read(|db| session(db, &self.session))?;
        if r["candidate_run"] != self.token || r["rev"] != self.rev || r["state"] != "building" {
            return Ok(());
        }
        let mut error = None;
        let mut question = None;
        let mut repair = None;
        let mut delivered_commit = None;
        let state = if stopping || cancel.is_cancelled() {
            if matches!(&result, Ok(Outcome::Review)) {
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
                Ok(Outcome::Skipped { module })
                    if r["skip_full_verification"] != 1
                        || (module && r["skip_module_verification"] != 1) =>
                {
                    error = Some("跳过验证设置已关闭，请重新交付".into());
                    "artifact_ready"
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
                Ok(outcome) => {
                    let delivery = st.gate("delivery", &self.root);
                    let _lock = delivery.lock().expect("delivery lock poisoned");
                    let attempt = (|| -> Result<candidate::DeliveredCommit> {
                        if matches!(outcome, Outcome::AlreadyIncluded) {
                            let meta = refresh_meta(st, &self.root)?;
                            ensure!(meta["branch"] == r["branch"], "目标已变化，请重新交付");
                            let head = field(&meta, "head")?;
                            let candidate = field(&r, "candidate")?;
                            st.read(|db| {
                                delivered_commit_on_head(
                                    db,
                                    Path::new(&self.root),
                                    &self.session,
                                    head,
                                    candidate,
                                )
                            })?
                            .context("目标已变化，请重新交付")
                        } else {
                            deliver_locked(st, &self.root, &self.session, &r)
                        }
                    })();
                    match attempt {
                        Err(e) => {
                            error = Some(format!("{e:#}"));
                            "artifact_ready"
                        }
                        Ok(delivered) => {
                            delivered_commit = Some(delivered);
                            "merged"
                        }
                    }
                }
            }
        };
        let reschedule = repair.is_some();
        let repair_post = st.write(&self.root, |db| {
            self.event(db, json!({"kind":"delivery_finished","state":state}))?;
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
        if state == "merged" {
            cleanup_delivery(st, &self.root, &self.session, Some(&self.token))?;
            refresh_meta(st, &self.root)?;
            st.notify(&self.root);
        }
        drop(guard);
        if state == "merged" {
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
