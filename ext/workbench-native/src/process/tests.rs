//! Unit tests consolidated from `process.rs`.

use super::*;
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    process::{Command, Stdio},
    sync::{Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    runtime::Handle,
};

mod streaming_tests {
    use super::*;

    #[tokio::test]
    async fn flushes_idle_partial_lines_and_keeps_utf8_state_per_pipe() -> Result<()> {
        let (mut stdout, out) = tokio::io::duplex(64);
        let (mut stderr, err) = tokio::io::duplex(64);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stream = tokio::spawn(stream_output(out, err, move |s| {
            tx.send(s.to_owned())?;
            Ok(())
        }));
        for (pipe, bytes, expected) in [
            (&mut stdout, &b"one\ntwo\r\xe4"[..], "one\ntwo\r"),
            (&mut stderr, &b"error\r\xe6\x96"[..], "error\r"),
        ] {
            pipe.write_all(bytes).await?;
            let received =
                tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await?;
            assert_eq!(received.as_deref(), Some(expected));
        }
        stdout.write_all(b"\xb8\xad").await?;
        assert_eq!(rx.recv().await.as_deref(), Some("中"));
        stderr.write_all(b"\x87").await?;
        assert_eq!(rx.recv().await.as_deref(), Some("文"));
        let long = "x".repeat(64 * 1024) + "\r100%";
        stderr.write_all(long.as_bytes()).await?;
        drop(stdout);
        drop(stderr);
        stream.await??;
        let mut captured = String::new();
        while let Some(chunk) = rx.recv().await {
            captured.push_str(&chunk);
        }
        assert_eq!(captured, long);
        Ok(())
    }
}

mod watchdog_tests {
    use super::*;

    #[tokio::test]
    async fn deferred_board_receipt_releases_control_and_late_stop_confirms_once() {
        use TaskControlEvent::*;
        let cancel = Cancellation::default();
        let (sender, mut control) = TaskControl::channel(&cancel);
        let mut board = sender
            .notify(
                TaskInstruction::AppendBoard {
                    prompt: "notice".into(),
                },
                &cancel,
            )
            .unwrap();
        let mut stop = sender.notify(TaskInstruction::Interrupt, &cancel).unwrap();
        assert!(matches!(
            control.recv().await,
            Some(TaskInstruction::AppendBoard { .. })
        ));
        control.report(Deferred);
        control.report(Appended);
        assert_eq!(board.recv().await, Some(Deferred));
        assert_eq!(board.recv().await, None);
        assert_eq!(control.recv().await, Some(TaskInstruction::Interrupt));
        control.report(WaitingForStop);
        control.report(StopUnconfirmed);
        assert!(sender.notify(TaskInstruction::Interrupt, &cancel).is_none());
        assert_eq!(stop.recv().await, Some(WaitingForStop));
        assert_eq!(stop.recv().await, Some(StopUnconfirmed));
        control.report(StopConfirmed);
        control.report(StopConfirmed);
        assert_eq!(stop.recv().await, Some(StopConfirmed));
        assert_eq!(stop.recv().await, None);
    }

    #[tokio::test]
    async fn process_instance_identifies_the_spawned_tree_until_exit() -> Result<()> {
        assert!(!instance_stopped("123"));
        assert!(!instance_stopped("job:invalid"));
        let mut command = Command::new("node");
        command.args(["-e", "setInterval(() => {}, 60000)"]);
        let (mut tree, _pipes) =
            ProcessTree::spawn(command, Stdio::null(), &Cancellation::default()).await?;
        let instance = tree.instance().unwrap();
        assert_eq!(tree.instance().as_ref(), Some(&instance));
        assert!(!instance_stopped(&instance));
        tree.terminate().await?;
        assert!(instance_stopped(&instance));
        Ok(())
    }

    #[test]
    fn execution_timeouts_defaults_and_env_overrides() {
        let agent = ExecutionTimeouts::agent_defaults();
        assert_eq!(agent.silence, Some(DEFAULT_AGENT_SILENCE_TIMEOUT));
        assert_eq!(agent.total, Some(DEFAULT_AGENT_TOTAL_TIMEOUT));
        assert!(agent.silence.unwrap() <= agent.total.unwrap());

        let verification = ExecutionTimeouts::verification_defaults();
        assert_eq!(
            verification.silence,
            Some(DEFAULT_VERIFICATION_SILENCE_TIMEOUT)
        );
        assert_eq!(verification.total, Some(DEFAULT_VERIFICATION_TOTAL_TIMEOUT));
        assert!(verification.silence.unwrap() <= verification.total.unwrap());

        assert_eq!(
            ExecutionTimeouts::none(),
            ExecutionTimeouts::new(None, None)
        );

        let custom = ExecutionTimeouts::agent_with_env(|key| match key {
            AGENT_SILENCE_TIMEOUT_ENV => Some("45".into()),
            AGENT_TOTAL_TIMEOUT_ENV => Some("0".into()),
            _ => None,
        });
        assert_eq!(custom.silence, Some(Duration::from_secs(45)));
        assert_eq!(custom.total, None);

        let fallback = ExecutionTimeouts::verification_with_env(|key| match key {
            VERIFICATION_SILENCE_TIMEOUT_ENV => Some("not-a-number".into()),
            VERIFICATION_TOTAL_TIMEOUT_ENV => Some("   ".into()),
            _ => None,
        });
        assert_eq!(fallback, ExecutionTimeouts::verification_defaults());
    }

    #[test]
    fn session_purpose_maps_to_expected_codex_policy() {
        assert_eq!(
            SessionPurpose::Simplify.codex_policy(),
            CodexPolicy::Worker(Subagents::Enabled)
        );
        assert_eq!(
            SessionPurpose::CandidateReview.codex_policy(),
            CodexPolicy::ReadOnly
        );
        for policy in [
            CodexPolicy::ReadOnly,
            CodexPolicy::Coordinator,
            CodexPolicy::NativeDirect,
            CodexPolicy::Worker(Subagents::Disabled),
            CodexPolicy::Worker(Subagents::Enabled),
            CodexPolicy::SourceQuestion,
            CodexPolicy::ComposerPredict,
        ] {
            let purpose = SessionPurpose::from(policy);
            assert_eq!(purpose, SessionPurpose::Standard(policy));
            assert_eq!(purpose.codex_policy(), policy);
        }
    }

    #[tokio::test]
    async fn run_piped_watchdog_silence_timeout_kills_process_tree_and_returns_tail_log()
    -> Result<()> {
        const SCRIPT: &str = r#"
            const { spawn } = require('node:child_process');
            const port = process.argv[1];
            const grandchildCode = [
                "const net = require('node:net');",
                "const sock = net.createConnection({ host: '127.0.0.1', port: Number(process.argv[1]) }, () => {",
                "  sock.write('ready\\n', () => { if (process.send) process.send('ready'); });",
                "});",
                "setInterval(() => {}, 60000);",
            ].join('\n');
            const child = spawn(process.execPath, ['-e', grandchildCode, port], {
                stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
            });
            const keepalive = setInterval(() => process.stdout.write('booting\n'), 150);
            child.once('message', () => {
                clearInterval(keepalive);
                process.stdout.write('tail-before-hang\n');
            });
            setInterval(() => {}, 60000);
        "#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let mut cmd = Command::new("node");
        cmd.args(["-e", SCRIPT, &port.to_string()]);

        let accept = async {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .context("grandchild did not connect")??;
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
                .await
                .context("grandchild did not report ready")??;
            assert_eq!(line.trim(), "ready");
            anyhow::Ok(reader)
        };

        let cancel = Cancellation::default();
        let timeouts = ExecutionTimeouts::new(
            Some(Duration::from_millis(800)),
            Some(Duration::from_secs(10)),
        );
        let (peer, run_res) = tokio::join!(
            accept,
            run_piped_with_timeouts_async(cmd, None, &cancel, None, None, timeouts)
        );
        let mut peer = peer?;
        let err = run_res.unwrap_err().to_string();
        assert!(err.contains("静默超时"), "expected silence timeout: {err}");
        assert!(err.contains("tail-before-hang"), "missing tail log: {err}");
        assert_ne!(err, "已停止");

        let mut buf = [0u8; 16];
        let closed = tokio::time::timeout(Duration::from_secs(2), peer.read(&mut buf))
            .await
            .context("grandchild connection remained open after ProcessTree kill")?;
        assert!(
            matches!(closed, Ok(0) | Err(_)),
            "expected grandchild socket closed, got {closed:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_piped_watchdog_resets_silence_on_output_and_enforces_total_timeout() -> Result<()>
    {
        let mut stderr_cmd = Command::new("node");
        stderr_cmd.args([
            "-e",
            r#"
                let count = 0;
                const tick = () => {
                    count += 1;
                    process.stderr.write(`stderr-tick-${count}\n`);
                    if (count >= 10) process.exit(0);
                };
                tick();
                setInterval(tick, 100);
            "#,
        ]);
        let out = run_piped_with_timeouts_async(
            stderr_cmd,
            None,
            &Cancellation::default(),
            None,
            None,
            ExecutionTimeouts::new(
                Some(Duration::from_millis(700)),
                Some(Duration::from_secs(10)),
            ),
        )
        .await?;
        assert_eq!(out.code, 0);
        assert!(out.log.contains("stderr-tick-10"), "{}", out.log);

        let mut total_cmd = Command::new("node");
        total_cmd.args([
            "-e",
            r#"
                let count = 0;
                const tick = () => {
                    count += 1;
                    process.stdout.write(`stdout-tick-${count}\n`);
                };
                tick();
                setInterval(tick, 100);
            "#,
        ]);
        let err = run_piped_with_timeouts_async(
            total_cmd,
            None,
            &Cancellation::default(),
            None,
            None,
            ExecutionTimeouts::new(
                Some(Duration::from_millis(700)),
                Some(Duration::from_millis(1500)),
            ),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("总时长超时"), "expected total timeout: {err}");
        assert!(
            !err.contains("静默超时"),
            "unexpected silence timeout: {err}"
        );
        assert!(err.contains("stdout-tick-"), "missing tail log: {err}");
        Ok(())
    }

    #[tokio::test]
    async fn run_separated_watchdog_silence_and_total_timeout() -> Result<()> {
        let mut silent_cmd = Command::new("node");
        silent_cmd.args([
            "-e",
            "process.stdout.write('sep-out\\n'); process.stderr.write('sep-err\\n'); setInterval(() => {}, 60000);",
        ]);
        let err = run_separated_with_timeouts_async(
            silent_cmd,
            &Cancellation::default(),
            ExecutionTimeouts::new(
                Some(Duration::from_millis(700)),
                Some(Duration::from_secs(10)),
            ),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("静默超时"), "expected silence timeout: {err}");
        assert!(err.contains("sep-err"), "missing stderr tail: {err}");
        assert!(err.contains("sep-out"), "missing stdout tail: {err}");

        let mut noisy_cmd = Command::new("node");
        noisy_cmd.args([
            "-e",
            "let i = 0; const tick = () => process.stdout.write(`sep-tick-${++i}\\n`); tick(); setInterval(tick, 100);",
        ]);
        let err = run_separated_with_timeouts_async(
            noisy_cmd,
            &Cancellation::default(),
            ExecutionTimeouts::new(
                Some(Duration::from_millis(700)),
                Some(Duration::from_millis(1500)),
            ),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("总时长超时"), "expected total timeout: {err}");
        assert!(
            !err.contains("静默超时"),
            "unexpected silence timeout: {err}"
        );
        assert!(err.contains("sep-tick-"), "missing stdout tail: {err}");
        Ok(())
    }
}

mod predict_effort_tests {
    use super::*;

    #[tokio::test]
    async fn composer_predict_resolves_lowest_effort_only_when_requested() -> Result<()> {
        let captured = std::sync::Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let seen = std::sync::Arc::clone(&captured);
        let agent = Agent {
            mock_models: Some(json!([{
                "model": "fixture-predict",
                "displayName": "Predict",
                "hidden": false,
                "isDefault": true,
                "defaultReasoningEffort": "medium",
                "inputModalities": ["text"],
                "supportedReasoningEfforts": [
                    { "reasoningEffort": "low", "description": "Low" },
                    { "reasoningEffort": "medium", "description": "Medium" },
                    { "reasoningEffort": "high", "description": "High" }
                ]
            }])),
            mock: Some(Box::new(move |config, _args, _cancel| {
                seen.lock()
                    .expect("captured effort lock poisoned")
                    .push(config.effort.clone());
                Ok(json!({ "suggestion": "继续检查" }).to_string())
            })),
            ..Agent::default()
        };

        let dir = tempfile::tempdir()?;
        let cancel = Cancellation::default();
        let config = crate::AgentConfig {
            provider: "codex".into(),
            model: Some("fixture-predict".into()),
            effort: None,
        };

        agent
            .run_composer_predict_with_events_async(
                dir.path(),
                config.clone(),
                false,
                None,
                "prompt",
                "{}",
                Duration::from_secs(5),
                &cancel,
                |_| {},
            )
            .await?;
        agent
            .run_composer_predict_with_events_async(
                dir.path(),
                config,
                true,
                None,
                "prompt",
                "{}",
                Duration::from_secs(5),
                &cancel,
                |_| {},
            )
            .await?;

        let seen = captured
            .lock()
            .expect("captured effort lock poisoned")
            .clone();
        assert_eq!(seen, vec![None, Some("low".to_owned())]);
        Ok(())
    }
}

mod agy_probe_pool_tests {
    use super::*;

    #[test]
    fn acp_config_separates_heavy_and_lightweight_process_modes() -> Result<()> {
        let agent = Agent::default();
        let (heavy, _lease) = agent.acp_config(Command::new("agy"), None)?;
        let light = agent.acp_probe_config(Command::new("agy"));

        assert_eq!(
            heavy.process_mode,
            antigravity::ProcessMode::ProcessPerSession
        );
        assert_eq!(light.process_mode, antigravity::ProcessMode::SingleProcess);
        assert_ne!(heavy, light);

        let heavy_args: Vec<String> = heavy
            .command()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let light_args: Vec<String> = light
            .command()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(heavy_args, vec!["acp", "--process-per-session"]);
        assert_eq!(light_args, vec!["acp"]);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agy_options_ttl_cache_force_refresh_and_auth_invalidation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let st = crate::state::State::open(tmp.path())?;
        st.agent
            .skip_agy_cleanup_override
            .store(true, Ordering::Relaxed);

        let counter_path = tmp.path().join("agy-probe-counter.txt");
        let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            assert.deepEqual(process.argv.slice(1), ['acp']);
            const counterFile = process.env.ACP_COUNTER_FILE;
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const uuids = [
                '11111111-1111-4111-8111-111111111111',
                '22222222-2222-4222-8222-222222222222',
                '33333333-3333-4333-8333-333333333333',
                '44444444-4444-4444-8444-444444444444',
                '55555555-5555-4555-8555-555555555555',
                '66666666-6666-4666-8666-666666666666',
            ];
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { close: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    const prev = fs.existsSync(counterFile) ? Number(fs.readFileSync(counterFile, 'utf8')) : 0;
                    const next = prev + 1;
                    fs.writeFileSync(counterFile, String(next));
                    const efforts = next % 2 === 1
                        ? [{ value: 'low', name: 'Low' }, { value: 'medium', name: 'Medium' }]
                        : [{ value: 'minimal', name: 'Minimal' }, { value: 'high', name: 'High' }];
                    return send({
                        id,
                        result: {
                            sessionId: uuids[(next - 1) % uuids.length],
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: `model-v${next}`,
                                    options: [{ value: `model-v${next}`, name: `Model v${next}` }],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: efforts[0].value,
                                    options: efforts,
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/close') {
                    return send({ id, result: {} });
                }
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let mut cmd = Command::new("node");
        cmd.args(["-e", script])
            .env("ACP_COUNTER_FILE", &counter_path);
        let server = st.agent.acp_probe_config(cmd);
        assert_eq!(server.process_mode, antigravity::ProcessMode::SingleProcess);

        let read_count = || -> usize {
            std::fs::read_to_string(&counter_path)
                .ok()
                .and_then(|raw| raw.trim().parse().ok())
                .unwrap_or(0)
        };

        // 1. Cold query populates cache and lowest effort cache.
        let opts_1 = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 1);
        assert_eq!(
            serde_json::to_value(&opts_1)?["models"][0]["id"],
            "model-v1"
        );
        assert_eq!(
            st.agent.cached_agy_lowest_effort(None),
            Some(Some("low".to_owned()))
        );

        // 2. Repeated query hits TTL cache without opening another probe session.
        let opts_1_cached = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 1);
        assert_eq!(opts_1_cached, opts_1);

        // 3. force_refresh bypasses both Agent and Manager caches.
        let opts_2 = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, true)
            .await?;
        assert_eq!(read_count(), 2);
        assert_eq!(
            serde_json::to_value(&opts_2)?["models"][0]["id"],
            "model-v2"
        );
        assert_eq!(
            st.agent.cached_agy_lowest_effort(None),
            Some(Some("minimal".to_owned()))
        );

        // 4. TTL expiration triggers fresh probe.
        st.agent.agy_options.set_ttl(Duration::ZERO);
        st.acp_servers.set_default_options_ttl(Duration::ZERO);
        let opts_3 = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 3);
        assert_eq!(
            serde_json::to_value(&opts_3)?["models"][0]["id"],
            "model-v3"
        );
        st.agent.agy_options.set_ttl(AGY_OPTIONS_TTL);
        st.acp_servers.set_default_options_ttl(AGY_OPTIONS_TTL);

        // 5. Explicit clear_agy_options_cache clears options, lowest effort, and manager snapshot.
        st.agent.clear_agy_options_cache();
        assert_eq!(st.agent.cached_agy_lowest_effort(None), None);
        let opts_4 = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 4);
        assert_eq!(
            serde_json::to_value(&opts_4)?["models"][0]["id"],
            "model-v4"
        );

        // 6. Auth change invalidates caches and restarts idle ACP pool.
        crate::auth::on_auth_changed(&st, crate::auth::AuthProvider::Antigravity);
        assert_eq!(st.agent.cached_agy_lowest_effort(None), None);
        let opts_5 = st
            .agent
            .agy_options_with_server_async(server, tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 5);
        assert_eq!(
            serde_json::to_value(&opts_5)?["models"][0]["id"],
            "model-v5"
        );

        st.acp_servers.close_all();
        Ok(())
    }
}

mod bounded_log_tests {
    use super::*;

    #[test]
    fn bounded_log_preserves_middle_stack_within_verification_limit() {
        let mut log = Log::bounded(FULL_VERIFICATION_LOG_MAX_BYTES);
        let head_marker = "HEAD_MARKER_START\n";
        let middle_stack = "MIDDLE_STACK_FRAME: panic at src/core.rs:42 中文堆栈\n";
        let tail_marker = "TAIL_MARKER_END\n";
        let filler_before = "a".repeat(200 * 1024);
        let filler_after = "b".repeat(200 * 1024);

        log.push(head_marker.as_bytes());
        log.push(filler_before.as_bytes());
        log.push(middle_stack.as_bytes());
        log.push(filler_after.as_bytes());
        log.push(tail_marker.as_bytes());

        let text = log.text();
        assert!(text.starts_with(head_marker));
        assert!(text.contains(middle_stack));
        assert!(text.ends_with(tail_marker));
        assert!(!text.contains("...[已截断]..."));
        assert!(!text.contains('\u{FFFD}'));
        assert_eq!(
            text.len(),
            head_marker.len()
                + filler_before.len()
                + middle_stack.len()
                + filler_after.len()
                + tail_marker.len()
        );
    }

    #[test]
    fn bounded_log_exact_limit_preserves_utf8_across_head_tail_seam() {
        let limit = 1024;
        // 409 bytes head_limit, 615 bytes tail_limit; place a 3-byte CJK char across byte 409.
        let mut payload = "x".repeat(408);
        payload.push_str("中文字");
        payload.push_str(&"y".repeat(limit - payload.len()));
        assert_eq!(payload.len(), limit);

        let mut log = Log::bounded(limit);
        for chunk in payload.as_bytes().chunks(64) {
            log.push(chunk);
        }
        let text = log.text();
        assert_eq!(text, payload);
        assert!(!text.contains("...[已截断]..."));
    }

    #[test]
    fn bounded_log_truncates_head_and_tail_with_marker_when_exceeding_limit() {
        let mut log = Log::bounded(FULL_VERIFICATION_LOG_MAX_BYTES);
        let head_marker = "VERIFY_HEAD_BEGIN\n";
        let dropped_middle = "DROPPED_MIDDLE_MARKER_999\n";
        let tail_marker = "VERIFY_TAIL_END\n";
        let chunk_a = "汉".repeat(100 * 1024); // 300 KiB
        let chunk_b = "字".repeat(120 * 1024); // 360 KiB

        log.push(head_marker.as_bytes());
        log.push(chunk_a.as_bytes());
        log.push(dropped_middle.as_bytes());
        log.push(chunk_b.as_bytes());
        log.push(tail_marker.as_bytes());

        let text = log.text();
        assert!(text.starts_with(head_marker));
        assert!(text.ends_with(tail_marker));
        assert!(text.contains("\n...[已截断]...\n"));
        assert!(!text.contains(dropped_middle));
        assert!(!text.contains('\u{FFFD}'));
        assert!(
            text.len() <= FULL_VERIFICATION_LOG_MAX_BYTES,
            "bounded log exceeded limit: {} > {}",
            text.len(),
            FULL_VERIFICATION_LOG_MAX_BYTES
        );
    }

    #[test]
    fn default_log_keeps_legacy_head_tail_behavior() {
        let mut log = Log::default();
        let head = "H".repeat(DEFAULT_LOG_HEAD_BYTES);
        let middle = "LEGACY_MIDDLE_DROPPED";
        let tail = "T".repeat(DEFAULT_LOG_TAIL_BYTES);
        log.push(head.as_bytes());
        log.push(middle.as_bytes());
        log.push(tail.as_bytes());

        let text = log.text();
        assert!(text.starts_with(&head));
        assert!(text.contains("\n...\n"));
        assert!(!text.contains(middle));
        assert!(text.ends_with(&tail));
    }

    #[tokio::test]
    async fn run_piped_bounded_async_preserves_middle_stack_and_caps_overflow() -> Result<()> {
        let make_cmd = |bytes_each_side: usize| {
            let mut cmd = Command::new("node");
            cmd.args([
                "-e",
                r#"
                    const side = Number(process.argv[1]);
                    process.stdout.write('HEAD_LINE\n' + 'a'.repeat(side) + '\nMIDDLE_STACK_FRAME_42\n' + 'b'.repeat(side) + '\nTAIL_LINE\n');
                "#,
                &bytes_each_side.to_string(),
            ]);
            cmd
        };

        // ~120 KiB total: exceeds default 40 KiB Log, fits within 512 KiB verification limit.
        let bounded = run_piped_bounded_async(
            make_cmd(60 * 1024),
            None,
            &Cancellation::default(),
            None,
            None,
            ExecutionTimeouts::none(),
            FULL_VERIFICATION_LOG_MAX_BYTES,
        )
        .await?;
        assert_eq!(bounded.code, 0);
        assert!(bounded.log.contains("HEAD_LINE"));
        assert!(bounded.log.contains("MIDDLE_STACK_FRAME_42"));
        assert!(bounded.log.contains("TAIL_LINE"));
        assert!(!bounded.log.contains("...[已截断]..."));

        // Default run_piped_async preserves legacy 40 KiB behavior and drops the middle.
        let legacy = run_piped_async(
            make_cmd(60 * 1024),
            None,
            &Cancellation::default(),
            None,
            None,
        )
        .await?;
        assert_eq!(legacy.code, 0);
        assert!(legacy.log.contains("HEAD_LINE"));
        assert!(!legacy.log.contains("MIDDLE_STACK_FRAME_42"));
        assert!(legacy.log.contains("TAIL_LINE"));

        // ~640 KiB total: exceeds 512 KiB limit, keeps head + tail with truncation marker.
        let overflow = run_piped_bounded_async(
            make_cmd(320 * 1024),
            None,
            &Cancellation::default(),
            None,
            None,
            ExecutionTimeouts::none(),
            FULL_VERIFICATION_LOG_MAX_BYTES,
        )
        .await?;
        assert_eq!(overflow.code, 0);
        assert!(overflow.log.contains("HEAD_LINE"));
        assert!(!overflow.log.contains("MIDDLE_STACK_FRAME_42"));
        assert!(overflow.log.contains("\n...[已截断]...\n"));
        assert!(overflow.log.contains("TAIL_LINE"));
        assert!(overflow.log.len() <= FULL_VERIFICATION_LOG_MAX_BYTES);
        Ok(())
    }
}

mod native_loop_tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn native_turn_control_coalesces_interrupts_clears_and_closes_on_drop() {
        let (sender, mut control) = NativeTurnControl::channel();
        assert!(!sender.is_closed());
        assert!(sender.interrupt());
        assert!(sender.interrupt());
        assert_eq!(control.recv().await, Some(NativeTurnCommand::Interrupt));
        assert_eq!(control.take_pending(), None);

        assert!(sender.interrupt());
        sender.clear_pending();
        assert_eq!(control.take_pending(), None);

        drop(control);
        assert!(sender.is_closed());
        assert!(!sender.interrupt());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_run_native_loop_async_supports_mock_native_loop_and_mock_session_fallback()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cancel = Cancellation::default();
        let seen_turns = Arc::new(Mutex::new(Vec::<(
            usize,
            String,
            Option<String>,
            Option<String>,
        )>::new()));
        let seen_mock = Arc::clone(&seen_turns);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        let ready_tx = Mutex::new(Some(ready_tx));

        let agent = Arc::new(Agent {
            mock_native_loop: Some(Box::new(
                move |role, inv, session, _, turn_idx, control, _, emit| {
                    let thread = match session {
                        AgentSession::Resume { thread, .. } => Some(thread.to_owned()),
                        _ => None,
                    };
                    seen_mock.lock().unwrap().push((
                        turn_idx,
                        inv.prompt.to_owned(),
                        role.model.clone(),
                        thread,
                    ));
                    if turn_idx == 0 {
                        emit(json!({"kind": "thread", "thread": "mock-thread-1"}));
                        if let Some(tx) = ready_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        let cmd = Handle::current().block_on(tokio::time::timeout(
                            Duration::from_secs(5),
                            control.recv(),
                        ))?;
                        assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                        return Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: "mock-partial".into(),
                            confirmed: true,
                            transmitted: true,
                        });
                    }
                    Ok(NativeTurnOutcome::Completed {
                        reply: format!("done:{}", inv.prompt),
                        message_id: Some("m-2".into()),
                    })
                },
            )),
            ..Agent::default()
        });

        let (sender, control) = NativeTurnControl::channel();
        let outcomes = Arc::new(Mutex::new(Vec::<NativeTurnOutcome>::new()));
        let outcomes_cb = Arc::clone(&outcomes);
        let agent_spawn = Arc::clone(&agent);
        let dir_path = dir.path().to_path_buf();
        let cancel_spawn = cancel.clone();

        // Spawn onto tokio runtime to assert Send bound on run_native_loop_async future.
        let handle = tokio::spawn(async move {
            agent_spawn
                .run_native_loop_async(
                    &dir_path,
                    NativeTurnRequest {
                        config: crate::AgentConfig {
                            provider: "antigravity".into(),
                            model: Some("model-a".into()),
                            effort: None,
                        },
                        prompt: "turn-0".into(),
                        system_prompt: None,
                        schema: None,
                        images: Vec::new(),
                    },
                    AgentSession::New,
                    None,
                    control,
                    &cancel_spawn,
                    |_| {},
                    move |outcome| {
                        let outcomes_cb = Arc::clone(&outcomes_cb);
                        async move {
                            let mut guard = outcomes_cb.lock().unwrap();
                            let idx = guard.len();
                            guard.push(outcome);
                            drop(guard);
                            if idx == 0 {
                                Ok(NativeNextTurn::Continue(NativeTurnRequest {
                                    config: crate::AgentConfig {
                                        provider: "antigravity".into(),
                                        model: Some("model-b".into()),
                                        effort: Some("high".into()),
                                    },
                                    prompt: "turn-1".into(),
                                    system_prompt: None,
                                    schema: None,
                                    images: Vec::new(),
                                }))
                            } else {
                                Ok(NativeNextTurn::Stop)
                            }
                        }
                    },
                )
                .await
        });

        tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .expect("mock ready timeout")
            .expect("mock ready signal");
        assert!(sender.interrupt());
        handle.await??;

        assert_eq!(
            *seen_turns.lock().unwrap(),
            vec![
                (0, "turn-0".into(), Some("model-a".into()), None),
                (
                    1,
                    "turn-1".into(),
                    Some("model-b".into()),
                    Some("mock-thread-1".into())
                ),
            ]
        );
        assert_eq!(
            *outcomes.lock().unwrap(),
            vec![
                NativeTurnOutcome::Interrupted {
                    partial_reply: "mock-partial".into(),
                    confirmed: true,
                    transmitted: true,
                },
                NativeTurnOutcome::Completed {
                    reply: "done:turn-1".into(),
                    message_id: Some("m-2".into()),
                },
            ]
        );

        // Fallback compatibility with existing mock_session hooks.
        let fallback_agent = Agent {
            mock_session: Some(Box::new(|_, inv, _, _, _, _, emit| {
                emit(json!({"kind": "thread", "thread": "legacy-thread"}));
                Ok(format!("legacy:{}", inv.prompt))
            })),
            ..Agent::default()
        };
        let (_sender2, control2) = NativeTurnControl::channel();
        let fallback_reply = Arc::new(Mutex::new(None::<NativeTurnOutcome>));
        let fallback_cb = Arc::clone(&fallback_reply);
        fallback_agent
            .run_native_loop_async(
                dir.path(),
                NativeTurnRequest {
                    config: crate::AgentConfig::default(),
                    prompt: "hello".into(),
                    system_prompt: None,
                    schema: None,
                    images: Vec::new(),
                },
                AgentSession::New,
                None,
                control2,
                &cancel,
                |_| {},
                move |outcome| {
                    let fallback_cb = Arc::clone(&fallback_cb);
                    async move {
                        *fallback_cb.lock().unwrap() = Some(outcome);
                        Ok(NativeNextTurn::Stop)
                    }
                },
            )
            .await?;
        assert_eq!(
            *fallback_reply.lock().unwrap(),
            Some(NativeTurnOutcome::Completed {
                reply: "legacy:hello".into(),
                message_id: None,
            })
        );
        Ok(())
    }
}
