use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn prompt_watchdog_total_timeout_resets_silence_on_updates_and_cancels() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let marker = dir.path().join("cancel-marker.txt");
    let mut server = acp_server(
        r#"
        const fs = require('node:fs');
        if (method === 'session/prompt') {
            state.promptId = id;
            const tick = () => send({
                method: 'session/update',
                params: {
                    sessionId: params.sessionId,
                    update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'x' } }
                }
            });
            tick();
            state.timer = setInterval(tick, 80);
            return;
        }
        if (method === 'session/cancel') {
            if (state.timer) clearInterval(state.timer);
            fs.writeFileSync(process.env.ACP_CANCEL_MARKER, params.sessionId);
            return;
        }
        "#,
    );
    server.env.insert(
        "ACP_CANCEL_MARKER".into(),
        Some(marker.as_os_str().to_owned()),
    );
    let manager = Manager::new();
    let (exec_res, _) = manager
        .execute_with_watchdog(
            server,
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
            None,
            None,
            PromptWatchdog {
                timeouts: ExecutionTimeouts::new(
                    Some(Duration::from_millis(450)),
                    Some(Duration::from_millis(950)),
                ),
                stop_confirm: Duration::from_millis(250),
            },
            |_| {},
        )
        .await;
    let err = exec_res.unwrap_err().to_string();
    assert!(err.contains("总时长超时"), "expected total timeout: {err}");
    assert!(
        !err.contains("静默超时"),
        "unexpected silence timeout: {err}"
    );
    assert!(
        err.contains("未能确认 Antigravity 轮次已停止"),
        "expected unconfirmed stop detail: {err}"
    );
    assert_ne!(err, "已停止");
    assert_eq!(std::fs::read_to_string(&marker)?, ORIGINAL);
    Ok(())
}
