use super::*;
use crate::quota::{QuotaStatus, normalize_antigravity_usage};

#[test]
fn session_usage_survives_missing_or_malformed_quota() -> Result<()> {
    for quota in ["", "### Quota\n", "### Quota\n- Limit: invalid%"] {
        let data = parse_usage_report(&format!(
            "### Session\n- Context: 0 / 200\n- Total tokens: 874\n{quota}"
        ))?;
        assert_eq!(data["context"], json!({"used": 0, "size": 200}));
        assert_eq!(data["threadTotal"]["total"], 874);
        assert!(normalize_antigravity_usage(&data).is_err());
    }
    let data = parse_usage_report("### Session\n- Context: 12 / 0\n- Total tokens: 9")?;
    assert!(data.get("context").is_none());
    assert_eq!(data["threadTotal"]["total"], 9);
    Ok(())
}

async fn resumed_repair(size: u64, events: &mut Vec<Value>) -> Result<String> {
    let server = acp_server(
        &r#"
        const update = update => send({method:'session/update', params:{sessionId:params.sessionId, update}});
        const window = (used, size = 100) => update({sessionUpdate:'usage_update', used, size});
        const options = currentValue => [{id:'model',currentValue,options:[{value:'old'},{value:'new'}]}];
        if (method === 'session/load') {
            window(96);
            update({sessionUpdate:'available_commands_update',availableCommands:[{name:'usage'}]});
            return send({id,result:{configOptions:options('old')}});
        }
        if (method === 'session/set_config_option') {
            assert.equal(params.value, 'new');
            window(95);
            return send({id,result:{configOptions:options('new')}});
        }
        assert.equal(method, 'session/prompt');
        state.step = (state.step || 0) + 1;
        if (state.step === 2) window(94);
        if (state.step === 3) assert.equal(params.prompt[0].text, '/usage');
        const text = ['bad', '{"ok":true}', '### Session\n- Context: 14 / 200\n- Total tokens: 1111'][state.step - 1];
        update({sessionUpdate:'agent_message_chunk',messageId:'msg-'+state.step,content:{type:'text',text}});
        if (state.step === 1) window(80, WINDOW_SIZE);
        send({id,result:{stopReason:'end_turn',usage:{totalTokens:state.step}}});
    "#
        .replace("WINDOW_SIZE", &size.to_string()),
    );
    let cache = crate::quota::AntigravityCache::new(tokio::sync::broadcast::channel(4).0);
    cache.update(&json!({"groups":[], "description":"ready"}))?;
    let (reply, _) = Manager::new()
        .execute(
            server,
            Invocation {
                dir: Path::new("."),
                prompt: "repair",
                schema: Some(r#"{"type":"object","required":["ok"]}"#),
                system_prompt: None,
                images: &[],
            },
            &RoleConfig {
                cli: Cli::Antigravity,
                model: Some("new".into()),
                effort: None,
            },
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: Some("old"),
                model_override: true,
                effort_override: false,
            },
            CodexPolicy::Coordinator,
            None,
            None,
            None,
            &Cancellation::default(),
            Some(&cache),
            None,
            |e| events.push(e),
        )
        .await;
    reply
}

#[tokio::test(flavor = "multi_thread")]
async fn resumed_repair_uses_only_post_switch_correction_window() -> Result<()> {
    let mut events = Vec::new();
    assert_eq!(
        resumed_repair(200_000, &mut events).await?,
        r#"{"ok":true}"#
    );
    let windows: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "context_usage")
        .collect();
    assert_eq!(windows.len(), 2, "{events:?}");
    assert_eq!(windows[0]["used"], 80);
    assert_eq!(windows[1]["used"], 14);
    assert_eq!(windows[1]["threadTotal"]["total"], 1111);
    let usage: Vec<_> = events.iter().filter(|e| e["kind"] == "usage").collect();
    assert_eq!(usage.len(), 2);
    assert_eq!(usage[0]["total"], 1);
    assert_eq!(usage[1]["total"], 2);
    for event in windows.iter().chain(&usage) {
        assert_eq!(event["model"], "new");
        assert_eq!(event["thread"], ORIGINAL);
        assert!(event["turnId"].is_null());
    }
    events.clear();
    let error = resumed_repair(80, &mut events).await.unwrap_err();
    assert!(error.to_string().contains("请求预算不足"), "{error:#}");
    assert!(!events.iter().any(|e| e.get("correctionBytes").is_some()));
    assert_eq!(events.iter().filter(|e| e["kind"] == "usage").count(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn quota_refresh_keeps_native_sample_and_ignores_command_tokens() -> Result<()> {
    let server = acp_server(
        r#"
        const update = update => send({method:'session/update', params:{sessionId:params.sessionId, update}});
        assert.equal(method, 'session/prompt');
        const command = params.prompt[0].text === '/usage';
        if (!command) update({sessionUpdate:'available_commands_update',availableCommands:[{name:'usage'}]});
        const text = command ? '### Session\n- Context: 99 / 100\n- Total tokens: 500\n### Quota\n- Limit: 80%' : 'done';
        update({sessionUpdate:'agent_message_chunk',content:{type:'text',text}});
        update({sessionUpdate:'usage_update',used:command ? 90 : 12,size:100});
        send({id,result:{stopReason:'end_turn',usage:{totalTokens:command ? 88 : 8}}});
    "#,
    );
    let cache = crate::quota::AntigravityCache::new(tokio::sync::broadcast::channel(4).0);
    let mut events = Vec::new();
    let (reply, _) = Manager::new()
        .execute(
            server,
            Invocation {
                dir: Path::new("."),
                prompt: "go",
                schema: None,
                system_prompt: None,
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
            |e| events.push(e),
        )
        .await;
    assert_eq!(reply?, "done");
    let windows: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "context_usage")
        .collect();
    let last = windows.last().unwrap();
    assert_eq!(last["origin"], "usage_update");
    assert_eq!(last["used"], 12);
    assert_eq!(last["sampledAt"], windows[0]["sampledAt"]);
    assert_eq!(last["threadTotal"]["total"], 500);
    assert_eq!(events.iter().filter(|e| e["kind"] == "usage").count(), 1);
    assert!(cache.begin_acp_refresh(false).is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_timeout_cancels_only_the_query_and_preserves_business_reply() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let marker = tmp.path().join("cancelled");
    let mut server = acp_server(
        r#"
        if (method === 'session/cancel') {
            assert.ok(state.query);
            require('node:fs').writeFileSync(process.env.CANCEL_MARKER, params.sessionId);
            return send({id:state.query,result:{stopReason:'cancelled',usage:{totalTokens:88}}});
        }
        assert.equal(method, 'session/prompt');
        if (params.prompt[0].text === '/usage') {
            state.query = id;
            return;
        }
        const update = update => send({method:'session/update',params:{sessionId:params.sessionId,update}});
        update({sessionUpdate:'available_commands_update',availableCommands:[{name:'usage'}]});
        update({sessionUpdate:'agent_message_chunk',content:{type:'text',text:'done'}});
        send({id,result:{stopReason:'end_turn',usage:{totalTokens:7}}});
    "#,
    );
    server
        .env
        .insert("CANCEL_MARKER".into(), Some(marker.as_os_str().to_owned()));
    let mut events = Vec::new();
    let (reply, _) = timeout(
        TURN_USAGE_TIMEOUT + Duration::from_secs(10),
        Manager::new().execute(
            server,
            Invocation {
                dir: Path::new("."),
                prompt: "go",
                schema: None,
                system_prompt: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |e| events.push(e),
        ),
    )
    .await?;
    assert_eq!(reply?, "done");
    assert_eq!(std::fs::read_to_string(marker)?, ORIGINAL);
    let usage: Vec<_> = events.iter().filter(|e| e["kind"] == "usage").collect();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0]["total"], 7);
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "context_usage" && e["source"] == "unknown")
    );
    Ok(())
}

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
            "total": 870_684,
            "thought": null,
            "cachedWrite": null,
            "tokenSource": "response",
            "totalSource": "reported",
            "cacheInclusion": "excluded",
            "inputIncludesCache": true,
            "rawUsage": {
                "inputTokens": 86_082,
                "cachedReadTokens": 775_969,
                "outputTokens": 8_633,
                "totalTokens": 870_684
            }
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
            "total": 1_300,
            "thought": null,
            "cachedWrite": null,
            "tokenSource": "response",
            "totalSource": "reported",
            "cacheInclusion": "excluded",
            "inputIncludesCache": true,
            "rawUsage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 200,
                "outputTokens": 100,
                "totalTokens": 1_300
            }
        })]
    );

    // Ambiguous cache inclusion without totalTokens must not add cached onto input.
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
            "input": null,
            "cached": 200,
            "output": 100,
            "total": null,
            "thought": null,
            "cachedWrite": null,
            "tokenSource": "response",
            "cacheInclusion": "unknown",
            "rawUsage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 200,
                "outputTokens": 100
            }
        })]
    );
    assert!(without_total[0].get("inputIncludesCache").is_none());

    // Non-inclusive with thoughtTokens and cachedWriteTokens preserves authoritative total 1375.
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
            "total": 1_375,
            "thought": 50,
            "cachedWrite": 25,
            "tokenSource": "response",
            "totalSource": "reported",
            "cacheInclusion": "excluded",
            "inputIncludesCache": true,
            "thoughtInOutput": false,
            "cachedWriteInInput": false,
            "rawUsage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 200,
                "cachedWriteTokens": 25,
                "outputTokens": 100,
                "thoughtTokens": 50,
                "totalTokens": 1_375
            }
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
            "total": 1_300,
            "thought": null,
            "cachedWrite": null,
            "tokenSource": "response",
            "totalSource": "reported",
            "cacheInclusion": "included",
            "inputIncludesCache": true,
            "rawUsage": {
                "inputTokens": 1_200,
                "cachedReadTokens": 200,
                "outputTokens": 100,
                "totalTokens": 1_300
            }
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
            "total": 1_375,
            "thought": 50,
            "cachedWrite": 25,
            "tokenSource": "response",
            "totalSource": "reported",
            "cacheInclusion": "included",
            "inputIncludesCache": true,
            "thoughtInOutput": false,
            "cachedWriteInInput": false,
            "rawUsage": {
                "inputTokens": 1_200,
                "cachedReadTokens": 200,
                "cachedWriteTokens": 25,
                "outputTokens": 100,
                "thoughtTokens": 50,
                "totalTokens": 1_375
            }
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
            "total": 1_100,
            "thought": null,
            "cachedWrite": null,
            "tokenSource": "response",
            "totalSource": "reported",
            "cacheInclusion": "included",
            "inputIncludesCache": true,
            "rawUsage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 0,
                "outputTokens": 100,
                "totalTokens": 1_100
            }
        })]
    );

    // Missing outputTokens leaves cache inclusion unknown while retaining authoritative total.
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
            "input": null,
            "cached": 200,
            "output": null,
            "total": 1_200,
            "thought": null,
            "cachedWrite": null,
            "tokenSource": "response",
            "totalSource": "reported",
            "cacheInclusion": "unknown",
            "rawUsage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 200,
                "totalTokens": 1_200
            }
        })]
    );
    assert!(missing_output[0].get("inputIncludesCache").is_none());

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
            "output": 100,
            "total": 1_100,
            "thought": null,
            "cachedWrite": null,
            "tokenSource": "response",
            "totalSource": "reported",
            "cacheInclusion": "unknown",
            "rawUsage": {
                "inputTokens": 1_000,
                "outputTokens": 100,
                "totalTokens": 1_100
            }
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
            "output": 100,
            "total": null,
            "thought": null,
            "cachedWrite": null,
            "tokenSource": "response",
            "cacheInclusion": "unknown",
            "rawUsage": {
                "cachedReadTokens": 200,
                "outputTokens": 100
            }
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
            "output": 10,
            "total": null,
            "thought": null,
            "cachedWrite": null,
            "tokenSource": "response",
            "cacheInclusion": "unknown",
            "rawUsage": {
                "inputTokens": u64::MAX,
                "cachedReadTokens": 1,
                "outputTokens": 10
            }
        })]
    );
    assert!(overflow[0].get("inputIncludesCache").is_none());
}
