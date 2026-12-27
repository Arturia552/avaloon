use super::*;
use crate::quota::{AntigravityCache, FetchMode, QuotaStatus, normalize_antigravity_usage};

#[test]
fn parse_usage_report_splits_sections_case_insensitively_and_truncates_plan() -> Result<()> {
    let report = "\
## Usage Overview

### SESSION
- Context: 1234 / 200000 (1%)
- Total tokens: 5678

### QUOTA
- **Gemini Models**
  - Five Hour Limit Remaining: 85% (resets 2026-12-23 23:00 UTC)
  - Weekly Limit Remaining: 0%
- **Claude and GPT models**
  - Five Hour Limit Remaining: 100%

### PLAN
- **Pro Plan**
  - Bogus Metric: 999%
  - Credits: invalid%
";
    let data = parse_usage_report(report)?;
    assert_eq!(data["context"], json!({"used": 1234, "size": 200000}));
    assert_eq!(data["threadTotal"], json!({"total": 5678}));
    assert!(data.get("description").is_none());
    let groups = data["groups"].as_array().expect("groups array");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["name"], "Gemini Models");
    assert_eq!(groups[0]["buckets"][0]["window"], "5h");
    assert_eq!(groups[0]["buckets"][0]["remaining_fraction"], 0.85);
    assert_eq!(
        groups[0]["buckets"][0]["reset_time"],
        "2026-12-23T23:00:00Z"
    );
    assert_eq!(groups[0]["buckets"][1]["window"], "weekly");
    assert_eq!(groups[0]["buckets"][1]["remaining_fraction"], 0.0);
    assert_eq!(groups[1]["name"], "Claude and GPT models");
    assert_eq!(groups[1]["buckets"][0]["remaining_fraction"], 1.0);

    let quota = normalize_antigravity_usage(&data)?;
    assert_eq!(quota.status, QuotaStatus::Ready);
    assert_eq!(quota.windows.len(), 3);
    assert_eq!(quota.message, None);
    Ok(())
}

#[test]
fn parse_usage_report_supports_unavailable_counts_and_unmetered_without_fabricating_zero()
-> Result<()> {
    // 1. Quota info unavailable (plain line + trailing ### Plan)
    let unavailable = "\
### Session
- Context: 500 / 100000

### Quota
Quota info unavailable

### Plan
- Plan: Free
";
    let data = parse_usage_report(unavailable)?;
    assert_eq!(data["groups"], json!([]));
    assert_eq!(data["description"], "Quota info unavailable");
    let quota = normalize_antigravity_usage(&data)?;
    assert_eq!(quota.status, QuotaStatus::Ready);
    assert!(quota.windows.is_empty());
    assert_eq!(quota.message.as_deref(), Some("Quota info unavailable"));

    // 2. <N> remaining count buckets must never fabricate remaining_fraction: 0.0
    let counted = "\
### Session
- Context: 10 / 1000

### Quota
- **Gemini Models**
  - Requests Remaining: 42 remaining (resets 2026-12-24 00:00 UTC)
  - Daily Burst: 0 remaining
";
    let data = parse_usage_report(counted)?;
    let buckets = data["groups"][0]["buckets"]
        .as_array()
        .expect("count buckets");
    assert_eq!(buckets.len(), 2);
    assert_eq!(buckets[0]["remaining_count"], 42);
    assert!(buckets[0].get("remaining_fraction").is_none());
    assert_eq!(buckets[0]["reset_time"], "2026-12-24T00:00:00Z");
    assert_eq!(buckets[1]["remaining_count"], 0);
    assert!(buckets[1].get("remaining_fraction").is_none());
    assert!(
        data["description"]
            .as_str()
            .is_some_and(|desc| desc.contains("42 remaining") && desc.contains("0 remaining"))
    );
    let quota = normalize_antigravity_usage(&data)?;
    assert_eq!(quota.status, QuotaStatus::Ready);
    assert!(quota.windows.is_empty());
    assert!(
        quota
            .message
            .as_deref()
            .is_some_and(|msg| msg.contains("42 remaining"))
    );

    // 3. Unmetered / descriptive groups (with description and header-only fallback)
    let unmetered = "\
### Session
- Context: 10 / 1000

### Quota
- **Enterprise Models**
  - Unlimited for this workspace
- **Preview**: Included in plan
";
    let data = parse_usage_report(unmetered)?;
    assert_eq!(data["groups"].as_array().unwrap().len(), 2);
    assert_eq!(data["groups"][0]["buckets"], json!([]));
    assert_eq!(data["groups"][1]["buckets"], json!([]));
    assert_eq!(
        data["description"],
        "Enterprise Models: Unlimited for this workspace; Preview: Included in plan"
    );
    let quota = normalize_antigravity_usage(&data)?;
    assert_eq!(quota.status, QuotaStatus::Ready);
    assert!(quota.windows.is_empty());
    assert_eq!(
        quota.message.as_deref(),
        Some("Enterprise Models: Unlimited for this workspace; Preview: Included in plan")
    );

    let header_only = "### Session\n\n### Quota\n- **Gemini Models**\n";
    let data = parse_usage_report(header_only)?;
    assert_eq!(
        data["groups"],
        json!([{"name": "Gemini Models", "buckets": []}])
    );
    assert!(data.get("description").is_none());
    let quota = normalize_antigravity_usage(&data)?;
    assert_eq!(quota.status, QuotaStatus::Ready);
    assert!(quota.windows.is_empty());
    assert_eq!(
        quota.message.as_deref(),
        Some("Antigravity 账号已就绪，当前未提供额度数值")
    );
    Ok(())
}

#[test]
fn parse_usage_report_rejects_missing_empty_quota_and_invalid_percentages() {
    for invalid in [
        "not a usage report",
        "### Session\n- Context: 1 / 2\n",
        "### Session\n- Context: 1 / 2\n### Quota\n\n### Plan\n- Tier: Pro\n",
        "### Session\n### Quota\n   \n",
        "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: -1%\n",
        "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: 101%\n",
        "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: 100.5%\n",
        "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: NaN%\n",
        "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: bad%\n",
        "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: %\n",
    ] {
        assert!(
            parse_usage_report(invalid).is_err(),
            "expected error for invalid /usage report: {invalid:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_usage_timeout_is_dedicated_six_seconds_and_interrupts_on_cancel() -> Result<()> {
    assert_eq!(TURN_USAGE_TIMEOUT, Duration::from_secs(6));
    assert!(TURN_USAGE_TIMEOUT > CONTROL_TIMEOUT);

    // 1. Slow /usage (2.3s > CONTROL_TIMEOUT = 2s, < TURN_USAGE_TIMEOUT = 6s) updates cache.
    let slow_usage_server = acp_server(
        r#"
            if (method === 'session/prompt') {
                const text = (params.prompt || []).map(b => b.text || '').join('');
                if (text === '/usage') {
                    setTimeout(() => {
                        send({
                            method: 'session/update',
                            params: {
                                sessionId: params.sessionId,
                                update: {
                                    sessionUpdate: 'agent_message_chunk',
                                    content: {
                                        type: 'text',
                                        text: '### Session\n- Context: 100 / 1000\n\n### Quota\nQuota info unavailable\n\n### Plan\n- Free\n'
                                    }
                                }
                            }
                        });
                        send({ id, result: { stopReason: 'end_turn' } });
                    }, 2300);
                    return;
                }
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: {
                            sessionUpdate: 'available_commands_update',
                            availableCommands: [{ name: 'usage' }]
                        }
                    }
                });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'done' } }
                    }
                });
                return send({ id, result: { stopReason: 'end_turn' } });
            }
            "#,
    );
    let (tx, _rx) = tokio::sync::broadcast::channel(8);
    let cache = AntigravityCache::new(tx);
    let manager = Manager::new();
    let (res, _) = manager
        .execute_with_watchdog(
            slow_usage_server,
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &Cancellation::default(),
            Some(&cache),
            None,
            PromptWatchdog::disabled(),
            |_| {},
        )
        .await;
    assert_eq!(res?, "done");
    let cached = cache
        .fetch_async(FetchMode::Cached, || async {
            panic!("slow end-of-turn /usage should have populated cache");
        })
        .await;
    assert_eq!(cached.status, QuotaStatus::Ready);
    assert_eq!(cached.message.as_deref(), Some("Quota info unavailable"));

    // 2. Hanging /usage is aborted immediately when cancel fires (well before 6s).
    let marker_dir = tempfile::tempdir()?;
    let usage_started = marker_dir.path().join("usage-started.txt");
    let mut hanging_usage_server = acp_server(
        r#"
            const fs = require('node:fs');
            if (method === 'session/prompt') {
                const text = (params.prompt || []).map(b => b.text || '').join('');
                if (text === '/usage') {
                    state.usageId = id;
                    fs.writeFileSync(process.env.ACP_USAGE_STARTED, params.sessionId);
                    return;
                }
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: {
                            sessionUpdate: 'available_commands_update',
                            availableCommands: [{ name: 'usage' }]
                        }
                    }
                });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'done' } }
                    }
                });
                return send({ id, result: { stopReason: 'end_turn' } });
            }
            if (method === 'session/cancel' && state.usageId) {
                return send({ id: state.usageId, result: { stopReason: 'cancelled' } });
            }
            "#,
    );
    hanging_usage_server.env.insert(
        "ACP_USAGE_STARTED".into(),
        Some(usage_started.as_os_str().to_owned()),
    );
    let (tx2, _rx2) = tokio::sync::broadcast::channel(8);
    let cache2 = AntigravityCache::new(tx2);
    let cancel = Cancellation::default();
    let role_config = RoleConfig::default();
    let cancel_handle = cancel.clone();
    let marker_path = usage_started.clone();
    let ((exec_res, _), cancel_at) = tokio::join!(
        manager.execute_with_watchdog(
            hanging_usage_server,
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &role_config,
            AgentSession::New,
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &cancel,
            Some(&cache2),
            None,
            PromptWatchdog::disabled(),
            |_| {},
        ),
        async move {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !marker_path.exists() {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for end-of-turn /usage request"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let at = Instant::now();
            cancel_handle.cancel();
            at
        }
    );
    let elapsed = cancel_at.elapsed();
    assert_eq!(exec_res.unwrap_err().to_string(), "已停止");
    assert!(
        elapsed < Duration::from_secs(3),
        "cancel should interrupt end-of-turn /usage immediately instead of waiting TURN_USAGE_TIMEOUT: {elapsed:?}"
    );
    Ok(())
}

#[test]
fn parse_cli_version_handles_common_formats_and_rejects_invalid() {
    for (raw, expected) in [
        ("1.6.3", Some((1, 6, 3))),
        ("1.6.2", Some((1, 6, 2))),
        ("1.6.1", Some((1, 6, 1))),
        ("v1.6.2", Some((1, 6, 2))),
        ("V1.6.3", Some((1, 6, 3))),
        ("agy 1.6.2", Some((1, 6, 2))),
        ("agy v1.6.2 (commit abc123)", Some((1, 6, 2))),
        ("Antigravity 1.6.2\n", Some((1, 6, 2))),
        ("1.6.2-rc.1", Some((1, 6, 2))),
        ("v1.6.2-beta.2+build.9", Some((1, 6, 2))),
        ("1.6.2+meta.1", Some((1, 6, 2))),
        ("  agy   1.10.0  ", Some((1, 10, 0))),
        ("", None),
        ("   ", None),
        ("agy", None),
        ("unknown", None),
        ("1.6", None),
        ("1.6.2.1", None),
        ("127.0.0.1", None),
        ("v1.6.2x", None),
        ("1.6.2-", None),
        ("1.6.2+", None),
        ("+1.6.2", None),
        ("vv1.6.2", None),
    ] {
        assert_eq!(parse_cli_version(raw), expected, "input {raw:?}");
    }
}

#[test]
fn is_version_supported_checks_min_cli_version_boundaries() {
    assert_eq!(MIN_CLI_VERSION, "1.6.2");
    assert_eq!(parse_cli_version(MIN_CLI_VERSION), Some((1, 6, 2)));

    for unsupported in [
        "1.6.1",
        "v1.6.1",
        "agy 1.6.1",
        "1.6.1-rc.1",
        "1.5.31",
        "0.9.9",
    ] {
        assert_eq!(
            is_version_supported(unsupported),
            Some(false),
            "expected unsupported for {unsupported:?}"
        );
    }

    for supported in [
        "1.6.2",
        "v1.6.2",
        "agy 1.6.2",
        "1.6.2-rc.1",
        "1.6.3",
        "v1.6.3",
        "1.10.0",
        "2.0.0",
    ] {
        assert_eq!(
            is_version_supported(supported),
            Some(true),
            "expected supported for {supported:?}"
        );
    }

    for unknown in ["", "   ", "unknown", "1.6", "1.6.2.1"] {
        assert_eq!(
            is_version_supported(unknown),
            None,
            "expected unknown for {unknown:?}"
        );
    }
}

#[test]
fn from_initialize_reuses_cli_version_parser_for_steer() {
    for (name, version, expected_steer) in [
        ("Antigravity ACP Server", "1.4.9", false),
        ("Antigravity ACP Server", "1.5.0", true),
        ("Antigravity ACP Server", "v1.5.0", true),
        ("Antigravity ACP Server", "agy 1.5.31", true),
        ("Antigravity ACP Server", "1.5.0-rc.1", true),
        ("Antigravity ACP Server", "1.6.2", true),
        ("Antigravity ACP Server", "", false),
        ("Antigravity ACP Server", "unknown", false),
        ("Other ACP Server", "1.6.2", false),
    ] {
        let hello = json!({
            "agentInfo": {
                "name": name,
                "version": version,
            }
        });
        let caps = AntigravityCapabilities::from_initialize(&hello);
        assert_eq!(
            caps.steer, expected_steer,
            "name={name:?}, version={version:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn open_session_missing_mcp_http_error_mentions_min_cli_version() -> Result<()> {
    let endpoint = BoardMcpEndpoint::new("http://127.0.0.1:41001/mcp", "tok-min-ver");
    let manager = Manager::new();
    let (res, _) = manager
        .execute(
            scripted(&[json!(["initialize", {}, {
                "protocolVersion": 1,
                "agentCapabilities": { "mcpCapabilities": { "http": false } }
            }])]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&endpoint),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    let err = res.unwrap_err().to_string();
    assert!(
        err.contains("mcpCapabilities.http") && err.contains(&format!(">= {MIN_CLI_VERSION}")),
        "expected >= {MIN_CLI_VERSION} upgrade guidance, got: {err}"
    );
    Ok(())
}

fn node_config(script: &str, mode: ProcessMode) -> Config {
    let mut cmd = Command::new("node");
    cmd.args(["-e", script]);
    Config::from_command(Path::new("."), cmd).with_process_mode(mode)
}

#[tokio::test(flavor = "multi_thread")]
async fn default_options_snapshot_reuses_and_invalidates_on_clear_and_close_all() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let counter_path = tmp.path().join("snapshot-counter.txt");
    let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            assert.deepEqual(process.argv.slice(1), ['acp']);
            const counterFile = process.env.ACP_COUNTER_FILE;
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const uuids = [
                '10000000-0000-4000-8000-000000000001',
                '10000000-0000-4000-8000-000000000002',
                '10000000-0000-4000-8000-000000000003',
                '10000000-0000-4000-8000-000000000004',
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
                    return send({
                        id,
                        result: {
                            sessionId: uuids[(next - 1) % uuids.length],
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-default',
                                    options: [{ value: 'm-default', name: `${process.pid}:v${next}` }],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                    ],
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
    let mut light = node_config(script, ProcessMode::SingleProcess);
    light.env.insert(
        "ACP_COUNTER_FILE".into(),
        Some(counter_path.as_os_str().to_owned()),
    );
    let read_count = || -> usize {
        std::fs::read_to_string(&counter_path)
            .ok()
            .and_then(|raw| raw.trim().parse().ok())
            .unwrap_or(0)
    };

    let manager = Manager::new();
    let (first, eph_1) = manager.options(light.clone(), tmp.path(), None, None).await;
    let first = first?;
    assert_eq!(eph_1.len(), 1);
    assert_eq!(read_count(), 1);
    let label_1 = serde_json::to_value(&first)?["models"][0]["label"]
        .as_str()
        .expect("label 1")
        .to_owned();

    // Repeated default and matching default-model queries hit snapshot without opening a session.
    let (second, eph_2) = manager.options(light.clone(), tmp.path(), None, None).await;
    assert_eq!(second?, first);
    assert!(eph_2.is_empty());
    assert_eq!(read_count(), 1);

    let (matching_model, eph_3) = manager
        .options(light.clone(), tmp.path(), Some("m-default"), None)
        .await;
    assert_eq!(matching_model?, first);
    assert!(eph_3.is_empty());
    assert_eq!(read_count(), 1);

    // Bypass policy forces fresh probe and updates snapshot.
    let (bypassed, eph_4) = manager
        .options_with_policy(
            light.clone(),
            tmp.path(),
            None,
            OptionsCachePolicy::Bypass,
            None,
        )
        .await;
    let bypassed = bypassed?;
    assert_eq!(eph_4.len(), 1);
    assert_eq!(read_count(), 2);
    let label_2 = serde_json::to_value(&bypassed)?["models"][0]["label"]
        .as_str()
        .expect("label 2")
        .to_owned();
    assert_eq!(label_1.split(':').next(), label_2.split(':').next());
    assert!(label_2.ends_with(":v2"), "{label_2}");

    // Explicit clear invalidates snapshot while keeping pooled server alive.
    manager.clear_default_options_cache();
    let (after_clear, eph_5) = manager.options(light.clone(), tmp.path(), None, None).await;
    let after_clear = after_clear?;
    assert_eq!(eph_5.len(), 1);
    assert_eq!(read_count(), 3);
    let label_3 = serde_json::to_value(&after_clear)?["models"][0]["label"]
        .as_str()
        .expect("label 3")
        .to_owned();
    assert_eq!(label_1.split(':').next(), label_3.split(':').next());
    assert!(label_3.ends_with(":v3"), "{label_3}");

    // close_all invalidates snapshot and shuts down pooled server (next call spawns a new PID).
    manager.close_all();
    let (after_close, eph_6) = manager.options(light, tmp.path(), None, None).await;
    let after_close = after_close?;
    assert_eq!(eph_6.len(), 1);
    assert_eq!(read_count(), 4);
    let label_4 = serde_json::to_value(&after_close)?["models"][0]["label"]
        .as_str()
        .expect("label 4")
        .to_owned();
    assert_ne!(label_1.split(':').next(), label_4.split(':').next());
    assert!(label_4.ends_with(":v4"), "{label_4}");

    // Manager::usage warms default options snapshot so a subsequent options() call hits cache.
    let usage_script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            assert.deepEqual(process.argv.slice(1), ['acp']);
            let opens = 0;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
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
                    opens += 1;
                    assert.equal(opens, 1, 'options() should reuse snapshot warmed by usage()');
                    const sid = '20000000-0000-4000-8000-000000000001';
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: sid,
                            update: { sessionUpdate: 'available_commands_update', availableCommands: [{ name: 'usage' }] },
                        },
                    });
                    return send({
                        id,
                        result: {
                            sessionId: sid,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-usage',
                                    options: [{ value: 'm-usage', name: 'Usage Model' }],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [{ value: 'medium', name: 'Medium' }],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: {
                                    type: 'text',
                                    text: '### Session\n- Context: 10 / 100\n### Quota\n- **Pro**\n- Five Hour Limit Remaining: 90%',
                                },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
    let usage_cfg = node_config(usage_script, ProcessMode::SingleProcess);
    let usage_manager = Manager::new();
    let (usage_res, usage_eph) = usage_manager
        .usage(usage_cfg.clone(), tmp.path(), Duration::from_secs(10), None)
        .await;
    usage_res?;
    assert_eq!(usage_eph.len(), 1);
    let (warmed_opts, warmed_eph) = usage_manager
        .options(usage_cfg, tmp.path(), None, None)
        .await;
    let warmed_opts = warmed_opts?;
    assert!(warmed_eph.is_empty());
    assert_eq!(
        serde_json::to_value(&warmed_opts)?["models"][0]["id"],
        "m-usage"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn configure_resumed_reset_effort_skips_probe_when_model_switch_refreshes_effort()
-> Result<()> {
    let script = r#"
            const assert = require('node:assert/strict');
            assert.deepEqual(process.argv.slice(1), ['acp', '--process-per-session']);
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentInfo: { name: 'Antigravity ACP Server', version: '1.6.2' },
                            agentCapabilities: { sessionCapabilities: { resume: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/resume') {
                    return send({
                        id,
                        result: {
                            sessionId: params.sessionId,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-old',
                                    options: [
                                        { value: 'm-old', name: 'Old' },
                                        { value: 'm-new', name: 'New' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                        { value: 'high', name: 'High' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    assert.equal(params.configId, 'model', 'must not send redundant thought_level override');
                    assert.equal(params.value, 'm-new');
                    return send({
                        id,
                        result: {
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-new',
                                    options: [
                                        { value: 'm-old', name: 'Old' },
                                        { value: 'm-new', name: 'New' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                        { value: 'high', name: 'High' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/new') {
                    assert.fail('must skip extra ephemeral probe session/new');
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'switched' } },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
    let manager = Manager::new();
    let (reply, ephemeral) = manager
        .execute(
            node_config(script, ProcessMode::ProcessPerSession),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig {
                cli: crate::process::Cli::Antigravity,
                model: Some("m-new".into()),
                effort: None,
            },
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: Some("m-old"),
                model_override: false,
                effort_override: true,
            },
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(reply?, "switched");
    assert!(
        ephemeral.is_empty(),
        "expected zero probe sessions: {ephemeral:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn configure_resumed_reset_effort_falls_back_to_lazy_probe_when_unchanged_or_unrefreshed()
-> Result<()> {
    // Case A: model unchanged and cache cold -> lazily opens probe to resolve model's default effort.
    let unchanged_script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const PROBE = '30000000-0000-4000-8000-000000000001';
            let appliedEffort = null;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { resume: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/resume') {
                    return send({
                        id,
                        result: {
                            sessionId: params.sessionId,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-other',
                                    options: [
                                        { value: 'm-default', name: 'Default' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'high', name: 'High' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/new') {
                    return send({
                        id,
                        result: {
                            sessionId: PROBE,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-default',
                                    options: [
                                        { value: 'm-default', name: 'Default' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [{ value: 'medium', name: 'Medium' }],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    if (params.sessionId === PROBE) {
                        assert.equal(params.configId, 'model');
                        assert.equal(params.value, 'm-other');
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: 'm-other',
                                        options: [
                                            { value: 'm-default', name: 'Default' },
                                            { value: 'm-other', name: 'Other' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'high',
                                        options: [
                                            { value: 'low', name: 'Low' },
                                            { value: 'high', name: 'High' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    assert.equal(params.configId, 'thought_level');
                    appliedEffort = params.value;
                    return send({ id, result: {} });
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: `effort:${appliedEffort}` },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
    let manager_a = Manager::new();
    let (reply_a, ephemeral_a) = manager_a
        .execute(
            node_config(unchanged_script, ProcessMode::ProcessPerSession),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: Some("m-other"),
                model_override: false,
                effort_override: true,
            },
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(reply_a?, "effort:high");
    assert_eq!(ephemeral_a.len(), 1);

    // Case B: model switched via legacy session/set_model without refreshed configOptions -> lazily probes.
    let legacy_script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const PROBE = '30000000-0000-4000-8000-000000000002';
            let appliedEffort = null;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { resume: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/resume') {
                    return send({
                        id,
                        result: {
                            sessionId: params.sessionId,
                            models: {
                                currentModelId: 'm-old',
                                availableModels: [
                                    { modelId: 'm-old', name: 'Old' },
                                    { modelId: 'm-new', name: 'New' },
                                ],
                            },
                        },
                    });
                }
                if (method === 'session/set_model') {
                    return send({ id, result: {} });
                }
                if (method === 'session/new') {
                    return send({
                        id,
                        result: {
                            sessionId: PROBE,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-old',
                                    options: [
                                        { value: 'm-old', name: 'Old' },
                                        { value: 'm-new', name: 'New' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [
                                        { value: 'medium', name: 'Medium' },
                                        { value: 'high', name: 'High' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    if (params.sessionId === PROBE) {
                        assert.equal(params.configId, 'model');
                        assert.equal(params.value, 'm-new');
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: 'm-new',
                                        options: [
                                            { value: 'm-old', name: 'Old' },
                                            { value: 'm-new', name: 'New' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'high',
                                        options: [
                                            { value: 'medium', name: 'Medium' },
                                            { value: 'high', name: 'High' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    assert.equal(params.configId, 'thought_level');
                    appliedEffort = params.value;
                    return send({ id, result: {} });
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: `legacy:${appliedEffort}` },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
    let manager_b = Manager::new();
    let (reply_b, ephemeral_b) = manager_b
        .execute(
            node_config(legacy_script, ProcessMode::ProcessPerSession),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig {
                cli: crate::process::Cli::Antigravity,
                model: Some("m-new".into()),
                effort: None,
            },
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: Some("m-old"),
                model_override: false,
                effort_override: true,
            },
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(reply_b?, "legacy:high");
    assert_eq!(ephemeral_b.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn configure_resumed_reuses_default_options_snapshot_across_pools_without_probe() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let counter_path = tmp.path().join("cross-pool-new.txt");
    let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            const args = process.argv.slice(1);
            assert.equal(args[0], 'acp');
            assert.ok(args.length === 1 || (args.length === 2 && args[1] === '--process-per-session'));
            const counterFile = process.env.ACP_COUNTER_FILE;
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            let lastConfigOp = 'none';
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { resume: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    const prev = fs.existsSync(counterFile) ? Number(fs.readFileSync(counterFile, 'utf8')) : 0;
                    fs.writeFileSync(counterFile, String(prev + 1));
                    return send({
                        id,
                        result: {
                            sessionId: '40000000-0000-4000-8000-000000000001',
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-default',
                                    options: [
                                        { value: 'm-default', name: 'Default' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/resume') {
                    const currentModel = params.sessionId === '283efe9a-38da-4fa6-91df-caf472044b13'
                        ? 'm-other'
                        : 'm-default';
                    lastConfigOp = 'none';
                    return send({
                        id,
                        result: {
                            sessionId: params.sessionId,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: currentModel,
                                    options: [
                                        { value: 'm-default', name: 'Default' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    lastConfigOp = `${params.configId}=${params.value}`;
                    if (params.configId === 'model') {
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: params.value,
                                        options: [
                                            { value: 'm-default', name: 'Default' },
                                            { value: 'm-other', name: 'Other' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'medium',
                                        options: [
                                            { value: 'low', name: 'Low' },
                                            { value: 'medium', name: 'Medium' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    return send({ id, result: {} });
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: lastConfigOp },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
    let mut light = node_config(script, ProcessMode::SingleProcess);
    light.env.insert(
        "ACP_COUNTER_FILE".into(),
        Some(counter_path.as_os_str().to_owned()),
    );
    let heavy = light
        .clone()
        .with_process_mode(ProcessMode::ProcessPerSession);
    let read_count = || -> usize {
        std::fs::read_to_string(&counter_path)
            .ok()
            .and_then(|raw| raw.trim().parse().ok())
            .unwrap_or(0)
    };

    let manager = Manager::new();
    // Warm default snapshot via SingleProcess options().
    let (opts, eph_opts) = manager.options(light, tmp.path(), None, None).await;
    opts?;
    assert_eq!(eph_opts.len(), 1);
    assert_eq!(read_count(), 1);

    // Resumed reset_model + reset_effort on ProcessPerSession reuses snapshot -> zero extra probe.
    let (reply_reset_both, eph_1) = manager
        .execute(
            heavy.clone(),
            Invocation {
                dir: tmp.path(),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: Some("m-other"),
                model_override: true,
                effort_override: true,
            },
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(reply_reset_both?, "model=m-default");
    assert!(eph_1.is_empty());
    assert_eq!(read_count(), 1);

    // Resumed reset_effort on default model (unchanged) also reuses snapshot -> zero extra probe.
    let second_thread = "50000000-0000-4000-8000-000000000001";
    let (reply_reset_effort, eph_2) = manager
        .execute(
            heavy,
            Invocation {
                dir: tmp.path(),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Resume {
                thread: second_thread,
                session_model: Some("m-default"),
                model_override: false,
                effort_override: true,
            },
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(reply_reset_effort?, "thought_level=medium");
    assert!(eph_2.is_empty());
    assert_eq!(read_count(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn configure_resumed_or_forked_reset_effort_probes_when_previous_model_unknown() -> Result<()>
{
    let script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const FORKED = '60000000-0000-4000-8000-000000000001';
            const PROBE = '60000000-0000-4000-8000-000000000002';
            const appliedEffort = new Map();
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentInfo: { name: 'Antigravity ACP Server', version: '1.6.2' },
                            agentCapabilities: { sessionCapabilities: { resume: {}, fork: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/resume' || method === 'session/fork') {
                    const sid = method === 'session/fork' ? FORKED : params.sessionId;
                    return send({
                        id,
                        result: {
                            sessionId: sid,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    options: [
                                        { value: 'm-target', name: 'Target' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/new') {
                    return send({
                        id,
                        result: {
                            sessionId: PROBE,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-other',
                                    options: [
                                        { value: 'm-target', name: 'Target' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [{ value: 'low', name: 'Low' }],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    if (params.sessionId === PROBE) {
                        assert.equal(params.configId, 'model');
                        assert.equal(params.value, 'm-target');
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: 'm-target',
                                        options: [
                                            { value: 'm-target', name: 'Target' },
                                            { value: 'm-other', name: 'Other' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'medium',
                                        options: [
                                            { value: 'low', name: 'Low' },
                                            { value: 'medium', name: 'Medium' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    if (params.configId === 'model') {
                        assert.equal(params.value, 'm-target');
                        // Original session was already on m-target, so stale override 'low' remains.
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: 'm-target',
                                        options: [
                                            { value: 'm-target', name: 'Target' },
                                            { value: 'm-other', name: 'Other' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'low',
                                        options: [
                                            { value: 'low', name: 'Low' },
                                            { value: 'medium', name: 'Medium' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    assert.equal(params.configId, 'thought_level');
                    appliedEffort.set(params.sessionId, params.value);
                    return send({ id, result: {} });
                }
                if (method === 'session/prompt') {
                    const effort = appliedEffort.get(params.sessionId) || 'stale';
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: `effort:${effort}` },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
    let role = RoleConfig {
        cli: crate::process::Cli::Antigravity,
        model: Some("m-target".into()),
        effort: None,
    };
    for (session, fork_turn) in [
        (
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: true,
            },
            None,
        ),
        (
            AgentSession::Fork {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: true,
            },
            Some("reply-1"),
        ),
    ] {
        let manager = Manager::new();
        let (reply, ephemeral) = manager
            .execute(
                node_config(script, ProcessMode::ProcessPerSession),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &role,
                session,
                CodexPolicy::ReadOnly,
                None,
                fork_turn,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(reply?, "effort:medium");
        assert_eq!(ephemeral.len(), 1, "expected lazy probe session");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn configure_new_session_does_not_backfill_cache_after_concurrent_clear() -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let tmp = tempfile::tempdir()?;
    let counter_path = tmp.path().join("concurrent-clear-count.txt");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let sync_port = listener.local_addr()?.port();

    let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            const net = require('node:net');
            const args = process.argv.slice(1);
            assert.equal(args[0], 'acp');
            assert.ok(args.length === 1 || (args.length === 2 && args[1] === '--process-per-session'));
            const counterFile = process.env.ACP_COUNTER_FILE;
            const syncPort = Number(process.env.ACP_SYNC_PORT);
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const uuids = [
                '70000000-0000-4000-8000-000000000001',
                '70000000-0000-4000-8000-000000000002',
            ];
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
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
                    const reply = () => send({
                        id,
                        result: {
                            sessionId: uuids[(next - 1) % uuids.length],
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: next === 1 ? 'stale-account-model' : 'fresh-account-model',
                                    options: [
                                        {
                                            value: next === 1 ? 'stale-account-model' : 'fresh-account-model',
                                            name: next === 1 ? 'Stale Account' : 'Fresh Account',
                                        },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: next === 1 ? 'low' : 'high',
                                    options: [
                                        {
                                            value: next === 1 ? 'low' : 'high',
                                            name: next === 1 ? 'Low' : 'High',
                                        },
                                    ],
                                },
                            ],
                        },
                    });
                    if (next === 1) {
                        const sock = net.createConnection({ host: '127.0.0.1', port: syncPort }, () => {
                            sock.write('opened\n');
                        });
                        let buf = '';
                        sock.setEncoding('utf8');
                        sock.on('data', chunk => {
                            buf += chunk;
                            if (buf.includes('go\n')) {
                                sock.end();
                                reply();
                            }
                        });
                        return;
                    }
                    return reply();
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: 'ok' },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
    let mut light = node_config(script, ProcessMode::SingleProcess);
    light.env.insert(
        "ACP_COUNTER_FILE".into(),
        Some(counter_path.as_os_str().to_owned()),
    );
    light
        .env
        .insert("ACP_SYNC_PORT".into(), Some(sync_port.to_string().into()));
    let heavy = light
        .clone()
        .with_process_mode(ProcessMode::ProcessPerSession);
    let read_count = || -> usize {
        std::fs::read_to_string(&counter_path)
            .ok()
            .and_then(|raw| raw.trim().parse().ok())
            .unwrap_or(0)
    };

    let manager = Manager::new();
    let role = RoleConfig::default();
    let cancel = Cancellation::default();
    let ((exec_res, _), clear_res) = tokio::join!(
        manager.execute(
            heavy,
            Invocation {
                dir: tmp.path(),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &role,
            AgentSession::New,
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &cancel,
            None,
            None,
            |_| {},
        ),
        async {
            let (mut stream, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .context("session/new did not reach sync barrier")??;
            let (reader_half, mut writer_half) = stream.split();
            let mut reader = BufReader::new(reader_half);
            let mut line = String::new();
            timeout(Duration::from_secs(5), reader.read_line(&mut line))
                .await
                .context("session/new did not signal opened")??;
            assert_eq!(line.trim(), "opened");
            manager.clear_default_options_cache();
            writer_half.write_all(b"go\n").await?;
            writer_half.flush().await?;
            anyhow::Ok(())
        },
    );
    clear_res?;
    assert_eq!(exec_res?, "ok");
    assert_eq!(read_count(), 1);

    // Concurrent clear bumped generation before open_session finished, so options() must not see stale snapshot.
    let (fresh_opts, eph_fresh) = manager.options(light.clone(), tmp.path(), None, None).await;
    let fresh_opts = fresh_opts?;
    assert_eq!(eph_fresh.len(), 1);
    assert_eq!(read_count(), 2);
    assert_eq!(
        serde_json::to_value(&fresh_opts)?["models"][0]["id"],
        "fresh-account-model"
    );

    // Fresh snapshot populated without concurrent clear is reused on subsequent lookup.
    let (cached_opts, eph_cached) = manager.options(light, tmp.path(), None, None).await;
    assert_eq!(cached_opts?, fresh_opts);
    assert!(eph_cached.is_empty());
    assert_eq!(read_count(), 2);
    Ok(())
}

fn collect_usage(result: Value) -> Vec<Value> {
    let mut events = Vec::new();
    emit_prompt_usage(&result, &mut |event| events.push(event));
    events
}

#[test]
fn emit_prompt_usage_normalizes_non_inclusive_and_detects_inclusive_and_missing_cached() {
    assert!(collect_usage(json!({"stopReason": "end_turn"})).is_empty());
    assert!(collect_usage(json!({"usage": null})).is_empty());

    // Typical agy acp response: inputTokens excludes cachedReadTokens, cached > input.
    let high_cache = collect_usage(json!({
        "usage": {
            "inputTokens": 86_082,
            "cachedReadTokens": 775_969,
            "outputTokens": 8_633,
            "totalTokens": 870_684
        }
    }));
    assert_eq!(
        high_cache,
        vec![json!({
            "kind": "usage",
            "input": 862_051,
            "cached": 775_969,
            "output": 8_633,
            "inputIncludesCache": true
        })]
    );

    // Non-inclusive agy acp response with cached <= input and totalTokens.
    let low_cache_with_total = collect_usage(json!({
        "usage": {
            "inputTokens": 1_000,
            "cachedReadTokens": 200,
            "outputTokens": 100,
            "totalTokens": 1_300
        }
    }));
    assert_eq!(
        low_cache_with_total,
        vec![json!({
            "kind": "usage",
            "input": 1_200,
            "cached": 200,
            "output": 100,
            "inputIncludesCache": true
        })]
    );

    // Non-inclusive agy acp response without totalTokens.
    let without_total = collect_usage(json!({
        "usage": {
            "inputTokens": 1_000,
            "cachedReadTokens": 200,
            "outputTokens": 100
        }
    }));
    assert_eq!(
        without_total,
        vec![json!({
            "kind": "usage",
            "input": 1_200,
            "cached": 200,
            "output": 100,
            "inputIncludesCache": true
        })]
    );

    // Non-inclusive with thoughtTokens and cachedWriteTokens.
    let non_inclusive_extra = collect_usage(json!({
        "usage": {
            "inputTokens": 1_000,
            "cachedReadTokens": 200,
            "outputTokens": 100,
            "thoughtTokens": 50,
            "cachedWriteTokens": 25,
            "totalTokens": 1_375
        }
    }));
    assert_eq!(
        non_inclusive_extra,
        vec![json!({
            "kind": "usage",
            "input": 1_200,
            "cached": 200,
            "output": 100,
            "inputIncludesCache": true
        })]
    );

    // Upstream already returns inclusive inputTokens (without optional fields).
    let already_inclusive = collect_usage(json!({
        "usage": {
            "inputTokens": 1_200,
            "cachedReadTokens": 200,
            "outputTokens": 100,
            "totalTokens": 1_300
        }
    }));
    assert_eq!(
        already_inclusive,
        vec![json!({
            "kind": "usage",
            "input": 1_200,
            "cached": 200,
            "output": 100,
            "inputIncludesCache": true
        })]
    );

    // Upstream already returns inclusive inputTokens (with thoughtTokens and cachedWriteTokens).
    let already_inclusive_extra = collect_usage(json!({
        "usage": {
            "inputTokens": 1_200,
            "cachedReadTokens": 200,
            "outputTokens": 100,
            "thoughtTokens": 50,
            "cachedWriteTokens": 25,
            "totalTokens": 1_375
        }
    }));
    assert_eq!(
        already_inclusive_extra,
        vec![json!({
            "kind": "usage",
            "input": 1_200,
            "cached": 200,
            "output": 100,
            "inputIncludesCache": true
        })]
    );

    // Explicit zero cachedReadTokens still normalizes and sets inputIncludesCache: true.
    let zero_cached = collect_usage(json!({
        "usage": {
            "inputTokens": 1_000,
            "cachedReadTokens": 0,
            "outputTokens": 100,
            "totalTokens": 1_100
        }
    }));
    assert_eq!(
        zero_cached,
        vec![json!({
            "kind": "usage",
            "input": 1_000,
            "cached": 0,
            "output": 100,
            "inputIncludesCache": true
        })]
    );

    // Missing outputTokens cannot prove inclusive inputTokens; falls back to adding cached.
    let missing_output = collect_usage(json!({
        "usage": {
            "inputTokens": 1_000,
            "cachedReadTokens": 200,
            "totalTokens": 1_200
        }
    }));
    assert_eq!(
        missing_output,
        vec![json!({
            "kind": "usage",
            "input": 1_200,
            "cached": 200,
            "output": null,
            "inputIncludesCache": true
        })]
    );

    // Missing cachedReadTokens must stay null and must not set inputIncludesCache.
    let missing_cached = collect_usage(json!({
        "usage": {
            "inputTokens": 1_000,
            "outputTokens": 100,
            "totalTokens": 1_100
        }
    }));
    assert_eq!(
        missing_cached,
        vec![json!({
            "kind": "usage",
            "input": 1_000,
            "cached": null,
            "output": 100
        })]
    );
    assert!(missing_cached[0].get("inputIncludesCache").is_none());

    // Missing inputTokens must not set inputIncludesCache.
    let missing_input = collect_usage(json!({
        "usage": {
            "cachedReadTokens": 200,
            "outputTokens": 100
        }
    }));
    assert_eq!(
        missing_input,
        vec![json!({
            "kind": "usage",
            "input": null,
            "cached": 200,
            "output": 100
        })]
    );
    assert!(missing_input[0].get("inputIncludesCache").is_none());

    // Overflow on inputTokens + cachedReadTokens clears input and omits inputIncludesCache.
    let overflow = collect_usage(json!({
        "usage": {
            "inputTokens": u64::MAX,
            "cachedReadTokens": 1,
            "outputTokens": 10
        }
    }));
    assert_eq!(
        overflow,
        vec![json!({
            "kind": "usage",
            "input": null,
            "cached": 1,
            "output": 10
        })]
    );
    assert!(overflow[0].get("inputIncludesCache").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn session_prompt_emits_normalized_usage_event() -> Result<()> {
    let mut events = Vec::new();
    let reply = call(
        scripted(&[
            json!(["initialize", {}, {"protocolVersion": 1}]),
            json!(["session/new", {}, {"sessionId": ORIGINAL}]),
            json!([
                "session/prompt",
                {"sessionId": ORIGINAL},
                {
                    "stopReason": "end_turn",
                    "usage": {
                        "inputTokens": 86_082,
                        "cachedReadTokens": 775_969,
                        "outputTokens": 8_633,
                        "totalTokens": 870_684
                    }
                }
            ]),
        ]),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "go",
            schema: None,
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::New,
        None,
        &Cancellation::default(),
        |event| events.push(event),
    )
    .await?;
    assert_eq!(reply, "ok");
    let usage_events: Vec<&Value> = events
        .iter()
        .filter(|event| event["kind"] == "usage")
        .collect();
    assert_eq!(
        usage_events,
        vec![&json!({
            "kind": "usage",
            "input": 862_051,
            "cached": 775_969,
            "output": 8_633,
            "inputIncludesCache": true
        })]
    );
    Ok(())
}
