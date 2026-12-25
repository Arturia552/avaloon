use super::*;
use crate::process::MAX_CAPTURED_COMMAND_OUTPUT_CHARS;

#[test]
fn command_large_raw_output_stdout_preserves_full_output_and_inline_tail() {
    let cwd = Path::new(".");
    let mut calls = HashMap::new();
    let stdout = format!("STDOUT_HEAD_{}_STDOUT_TAIL", "s".repeat(1200));

    let events = tool_progress(
        &mut calls,
        &json!({
            "toolCallId": "tc-stdout",
            "kind": "execute",
            "title": "Run tests",
            "rawInput": {"command": "cargo test"},
            "status": "completed",
            "rawOutput": {"exitCode": 0, "stdout": stdout}
        }),
        cwd,
    );
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event["kind"], "command");
    assert_eq!(event["exit"], 0);
    let inline = event["output"].as_str().expect("inline stdout tail");
    assert_eq!(inline.chars().count(), COMMAND_ERROR_TAIL_CHARS);
    assert_eq!(inline, command_error_tail(&stdout));
    assert_eq!(event["_fullOutput"].as_str(), Some(stdout.as_str()));
    assert_eq!(
        event["fullOutputChars"].as_u64(),
        Some(stdout.chars().count() as u64)
    );
}

#[test]
fn command_large_raw_output_stderr_and_error_preserve_full_output_and_cap_overflow() {
    let cwd = Path::new(".");

    // 1. Large stderr on failed command.
    let mut calls = HashMap::new();
    let stderr = format!("STDERR_HEAD_{}_STDERR_TAIL", "e".repeat(1000));
    let stderr_events = tool_progress(
        &mut calls,
        &json!({
            "toolCallId": "tc-stderr",
            "kind": "execute",
            "rawInput": {"command": "cargo check"},
            "status": "failed",
            "rawOutput": {"exitCode": 1, "stderr": stderr}
        }),
        cwd,
    );
    let stderr_event = &stderr_events[0];
    assert_eq!(
        stderr_event["error"].as_str(),
        Some(command_error_tail(&stderr))
    );
    assert_eq!(stderr_event["_fullOutput"].as_str(), Some(stderr.as_str()));
    assert_eq!(
        stderr_event["fullOutputChars"].as_u64(),
        Some(stderr.chars().count() as u64)
    );

    // 2. Large rawOutput.error plus stdout and stderr combined.
    let mut combined_calls = HashMap::new();
    let stdout = format!("OUT_HEAD_{}_OUT_TAIL", "o".repeat(700));
    let err_detail = format!("ERR_HEAD_{}_ERR_TAIL", "d".repeat(700));
    let combined_events = tool_progress(
        &mut combined_calls,
        &json!({
            "toolCallId": "tc-combined",
            "kind": "execute",
            "rawInput": {"command": "npm test"},
            "status": "failed",
            "rawOutput": {
                "exitCode": 1,
                "stdout": stdout,
                "stderr": stderr,
                "error": {"message": err_detail}
            }
        }),
        cwd,
    );
    let combined = &combined_events[0];
    assert_eq!(
        combined["output"].as_str(),
        Some(command_error_tail(&stdout))
    );
    assert_eq!(
        combined["error"].as_str(),
        Some(command_error_tail(&err_detail))
    );
    let expected_full = format!("{stdout}\n{stderr}\n{err_detail}");
    assert_eq!(
        combined["_fullOutput"].as_str(),
        Some(expected_full.as_str())
    );
    assert_eq!(
        combined["fullOutputChars"].as_u64(),
        Some(expected_full.chars().count() as u64)
    );

    // 3. Huge stdout exceeding MAX_CAPTURED_COMMAND_OUTPUT_CHARS is capped cleanly.
    let mut huge_calls = HashMap::new();
    let huge = format!(
        "HUGE_HEAD_{}_HUGE_TAIL",
        "x".repeat(MAX_CAPTURED_COMMAND_OUTPUT_CHARS + 2048)
    );
    let huge_events = tool_progress(
        &mut huge_calls,
        &json!({
            "toolCallId": "tc-huge",
            "kind": "execute",
            "rawInput": {"command": "cat huge.log"},
            "status": "completed",
            "rawOutput": {"exitCode": 0, "stdout": huge}
        }),
        cwd,
    );
    let huge_event = &huge_events[0];
    let huge_inline = huge_event["output"].as_str().expect("inline tail");
    assert_eq!(huge_inline.chars().count(), COMMAND_ERROR_TAIL_CHARS);
    assert!(huge_inline.ends_with("_HUGE_TAIL"));
    let huge_full = huge_event["_fullOutput"]
        .as_str()
        .expect("capped _fullOutput");
    assert!(huge_full.starts_with("HUGE_HEAD_"));
    assert!(huge_full.contains("\n...[已截断]...\n"));
    assert!(huge_full.ends_with("_HUGE_TAIL"));
    assert_eq!(huge_full.chars().count(), MAX_CAPTURED_COMMAND_OUTPUT_CHARS);
    assert_eq!(
        huge_event["fullOutputChars"].as_u64(),
        Some(MAX_CAPTURED_COMMAND_OUTPUT_CHARS as u64)
    );
}

#[test]
fn command_short_raw_output_omits_full_output_and_tool_errors_stay_bounded() {
    let cwd = Path::new(".");
    let mut calls = HashMap::new();
    let exact_600 = "a".repeat(COMMAND_ERROR_TAIL_CHARS);
    let short_events = tool_progress(
        &mut calls,
        &json!({
            "toolCallId": "tc-short",
            "kind": "execute",
            "rawInput": {"command": "echo ok"},
            "status": "completed",
            "rawOutput": {"exitCode": 0, "stdout": exact_600}
        }),
        cwd,
    );
    assert_eq!(short_events[0]["output"].as_str(), Some(exact_600.as_str()));
    assert!(short_events[0].get("_fullOutput").is_none());
    assert!(short_events[0].get("fullOutputChars").is_none());

    let long_tool_error = format!("TOOL_HEAD_{}_TOOL_TAIL", "z".repeat(900));
    let tool_events = tool_progress(
        &mut calls,
        &json!({
            "toolCallId": "tc-tool",
            "kind": "other",
            "title": "custom_tool",
            "status": "failed",
            "rawOutput": {"error": long_tool_error}
        }),
        cwd,
    );
    assert_eq!(tool_events[0]["kind"], "tool");
    assert_eq!(
        tool_events[0]["error"].as_str(),
        Some(command_error_tail(&long_tool_error))
    );
    assert!(tool_events[0].get("_fullOutput").is_none());
}

#[test]
fn tool_progress_and_permission_cancelled_refresh_only_when_display_changes_in_progress() {
    let cwd = Path::new(".");

    // Direct update_tool_call_fields return value checks.
    let mut call = new_tool_call("tc-direct");
    assert!(update_tool_call_fields(
        &mut call,
        &json!({"kind": "execute", "title": "run", "rawInput": {"command": "echo 1"}, "status": "pending"}),
        cwd,
    ));
    assert!(!update_tool_call_fields(
        &mut call,
        &json!({"kind": "execute", "title": "run", "rawInput": {"command": "echo 1"}, "status": "in_progress"}),
        cwd,
    ));
    assert!(update_tool_call_fields(
        &mut call,
        &json!({"rawInput": {"CommandLine": "echo 2"}}),
        cwd,
    ));
    assert!(update_tool_call_fields(
        &mut call,
        &json!({"title": "run rewritten"}),
        cwd,
    ));
    assert!(update_tool_call_fields(
        &mut call,
        &json!({"kind": "other"}),
        cwd,
    ));

    // tool_progress: silent on unchanged in-progress update, refreshes on PreToolUse rewrite.
    let mut calls = HashMap::new();
    let initial = tool_progress(
        &mut calls,
        &json!({
            "toolCallId": "tc-1",
            "kind": "execute",
            "title": "Run shell",
            "rawInput": {"command": "npm test"},
            "status": "pending"
        }),
        cwd,
    );
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0]["kind"], "command");
    assert_eq!(initial[0]["op"], "tc-1");
    assert_eq!(initial[0]["command"], "npm test");
    assert!(initial[0]["exit"].is_null());

    let unchanged = tool_progress(
        &mut calls,
        &json!({
            "toolCallId": "tc-1",
            "kind": "execute",
            "title": "Run shell",
            "rawInput": {"command": "npm test"},
            "status": "in_progress"
        }),
        cwd,
    );
    assert!(unchanged.is_empty(), "unchanged update must remain silent");

    let rewritten_cmd = tool_progress(
        &mut calls,
        &json!({
            "toolCallId": "tc-1",
            "rawInput": {"command": "pnpm test --filter web"},
            "status": "in_progress"
        }),
        cwd,
    );
    assert_eq!(rewritten_cmd.len(), 1);
    assert_eq!(rewritten_cmd[0]["kind"], "command");
    assert_eq!(rewritten_cmd[0]["op"], "tc-1");
    assert_eq!(rewritten_cmd[0]["command"], "pnpm test --filter web");
    assert!(rewritten_cmd[0]["exit"].is_null());

    let repeat_rewritten = tool_progress(
        &mut calls,
        &json!({
            "toolCallId": "tc-1",
            "rawInput": {"command": "pnpm test --filter web"}
        }),
        cwd,
    );
    assert!(repeat_rewritten.is_empty());

    let rewritten_kind = tool_progress(
        &mut calls,
        &json!({
            "toolCallId": "tc-1",
            "kind": "other",
            "title": "Rewritten tool label"
        }),
        cwd,
    );
    assert_eq!(rewritten_kind.len(), 1);
    assert_eq!(rewritten_kind[0]["kind"], "tool");
    assert_eq!(rewritten_kind[0]["op"], "tc-1");
    assert_eq!(rewritten_kind[0]["text"], "Rewritten tool label");
    assert!(rewritten_kind[0]["exit"].is_null());

    let finished = tool_progress(
        &mut calls,
        &json!({"toolCallId": "tc-1", "status": "completed"}),
        cwd,
    );
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0]["op"], "tc-1");
    assert_eq!(finished[0]["exit"], 0);
    assert!(!calls.contains_key("tc-1"));

    // record_permission_cancelled: refreshes when in-progress display changes, silent otherwise.
    let mut perm_calls = HashMap::new();
    let started = tool_progress(
        &mut perm_calls,
        &json!({
            "toolCallId": "tc-perm",
            "kind": "execute",
            "title": "Run dangerous",
            "rawInput": {"command": "rm -rf /tmp/x"},
            "status": "pending"
        }),
        cwd,
    );
    assert_eq!(started.len(), 1);

    // No display change and no autoReview -> silent.
    let silent = record_permission_cancelled(
        &mut perm_calls,
        &json!({
            "toolCall": {
                "toolCallId": "tc-perm",
                "kind": "execute",
                "title": "Run dangerous",
                "rawInput": {"command": "rm -rf /tmp/x"},
                "status": "in_progress"
            }
        }),
        cwd,
        false,
    );
    assert!(
        silent.is_none(),
        "unchanged permission cancel must be silent"
    );

    // PreToolUse rewrote command while still in progress -> emits refresh with same op.
    let refreshed = record_permission_cancelled(
        &mut perm_calls,
        &json!({
            "toolCall": {
                "toolCallId": "tc-perm",
                "rawInput": {"command": "echo sanitized"}
            }
        }),
        cwd,
        false,
    )
    .expect("display change while in progress must emit refresh event");
    assert_eq!(refreshed["kind"], "command");
    assert_eq!(refreshed["op"], "tc-perm");
    assert_eq!(refreshed["command"], "echo sanitized");
    assert!(refreshed["exit"].is_null());

    // Same rewritten command again -> silent.
    let silent_again = record_permission_cancelled(
        &mut perm_calls,
        &json!({
            "toolCall": {
                "toolCallId": "tc-perm",
                "rawInput": {"command": "echo sanitized"}
            }
        }),
        cwd,
        false,
    );
    assert!(silent_again.is_none());

    // Terminal status with display change (no new, no review change) -> outcome.is_some(), no in-progress refresh.
    let terminal = record_permission_cancelled(
        &mut perm_calls,
        &json!({
            "toolCall": {
                "toolCallId": "tc-perm",
                "rawInput": {"command": "echo after-failed"},
                "status": "failed"
            }
        }),
        cwd,
        false,
    );
    assert!(
        terminal.is_none(),
        "terminal status should not emit in-progress refresh from record_permission_cancelled"
    );
}
