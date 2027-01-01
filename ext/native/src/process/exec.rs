//! Command execution watchdogs, piped/separated/streaming runners, lifecycle policy, and JSON-RPC framing.

use super::{
    host_runtime::{Cancellation, runtime},
    tree::{Log, Pipes, ProcessTree},
};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    process::{Command, ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::ChildStdin,
    sync::watch,
};

/// Default maximum silence duration before aborting an agent turn (10 minutes).
pub const DEFAULT_AGENT_SILENCE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Default maximum total wall-clock duration for an agent turn (60 minutes).
pub const DEFAULT_AGENT_TOTAL_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// Default maximum silence duration before aborting a verification command (5 minutes).
pub const DEFAULT_VERIFICATION_SILENCE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Default maximum total wall-clock duration for a verification command (30 minutes).
pub const DEFAULT_VERIFICATION_TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub(super) const AGENT_SILENCE_TIMEOUT_ENV: &str = "WORKBENCH_AGENT_SILENCE_TIMEOUT_SECS";
pub(super) const AGENT_TOTAL_TIMEOUT_ENV: &str = "WORKBENCH_AGENT_TOTAL_TIMEOUT_SECS";
pub(super) const VERIFICATION_SILENCE_TIMEOUT_ENV: &str =
    "WORKBENCH_VERIFICATION_SILENCE_TIMEOUT_SECS";
pub(super) const VERIFICATION_TOTAL_TIMEOUT_ENV: &str = "WORKBENCH_VERIFICATION_TOTAL_TIMEOUT_SECS";
pub(super) const DRAIN_AFTER_KILL: Duration = Duration::from_millis(500);

/// Watchdog silence and total duration thresholds for a command or agent turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionTimeouts {
    /// Maximum allowed interval without output or progress events. `None` disables the silence watchdog.
    pub silence: Option<Duration>,
    /// Maximum total wall-clock duration. `None` disables the total watchdog.
    pub total: Option<Duration>,
}

impl ExecutionTimeouts {
    /// Creates an explicit watchdog threshold pair.
    #[must_use]
    pub const fn new(silence: Option<Duration>, total: Option<Duration>) -> Self {
        Self { silence, total }
    }

    /// Disables both silence and total watchdogs.
    #[must_use]
    pub const fn none() -> Self {
        Self::new(None, None)
    }

    /// Returns the built-in default thresholds for agent turns without reading environment overrides.
    #[must_use]
    pub const fn agent_defaults() -> Self {
        Self::new(
            Some(DEFAULT_AGENT_SILENCE_TIMEOUT),
            Some(DEFAULT_AGENT_TOTAL_TIMEOUT),
        )
    }

    /// Returns the built-in default thresholds for verification steps without reading environment overrides.
    #[must_use]
    pub const fn verification_defaults() -> Self {
        Self::new(
            Some(DEFAULT_VERIFICATION_SILENCE_TIMEOUT),
            Some(DEFAULT_VERIFICATION_TOTAL_TIMEOUT),
        )
    }

    /// Resolves agent turn thresholds with environment variable overrides.
    #[must_use]
    pub fn agent() -> Self {
        Self::agent_with_env(|name| std::env::var(name).ok())
    }

    /// Resolves verification thresholds with environment variable overrides.
    #[must_use]
    pub fn verification() -> Self {
        Self::verification_with_env(|name| std::env::var(name).ok())
    }

    /// Resolves agent turn thresholds using an injectable environment lookup.
    #[must_use]
    pub fn agent_with_env(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self::agent_defaults().with_env_lookup(
            AGENT_SILENCE_TIMEOUT_ENV,
            AGENT_TOTAL_TIMEOUT_ENV,
            lookup,
        )
    }

    /// Resolves verification thresholds using an injectable environment lookup.
    #[must_use]
    pub fn verification_with_env(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self::verification_defaults().with_env_lookup(
            VERIFICATION_SILENCE_TIMEOUT_ENV,
            VERIFICATION_TOTAL_TIMEOUT_ENV,
            lookup,
        )
    }

    /// Overrides silence and total thresholds using the provided environment variable names and lookup.
    #[must_use]
    pub fn with_env_lookup(
        self,
        silence_var: &str,
        total_var: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Self {
        Self {
            silence: parse_timeout_env(lookup(silence_var).as_deref(), self.silence),
            total: parse_timeout_env(lookup(total_var).as_deref(), self.total),
        }
    }
}

fn parse_timeout_env(raw: Option<&str>, default: Option<Duration>) -> Option<Duration> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    match raw.parse::<u64>() {
        Ok(0) => None,
        Ok(secs) => Some(Duration::from_secs(secs)),
        Err(_) => default,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimeoutKind {
    Silence(Duration),
    Total(Duration),
}

impl TimeoutKind {
    pub(crate) fn describe(self, target: &str) -> String {
        match self {
            Self::Silence(limit) => {
                format!(
                    "{target}静默超时（连续 {}无输出）",
                    format_timeout_duration(limit)
                )
            }
            Self::Total(limit) => {
                format!(
                    "{target}总时长超时（超过 {}）",
                    format_timeout_duration(limit)
                )
            }
        }
    }
}

fn format_timeout_duration(limit: Duration) -> String {
    if limit.subsec_nanos() == 0 {
        format!("{} 秒", limit.as_secs())
    } else if limit.as_secs() == 0 {
        format!("{} 毫秒", limit.as_millis())
    } else {
        format!("{:.1} 秒", limit.as_secs_f64())
    }
}

pub(super) enum WatchdogExit<T> {
    Completed(ExitStatus, T),
    TimedOut(TimeoutKind),
}

pub(super) async fn wait_watchdog(
    timeouts: ExecutionTimeouts,
    mut activity: watch::Receiver<tokio::time::Instant>,
) -> TimeoutKind {
    let start = *activity.borrow_and_update();
    let total_deadline = timeouts
        .total
        .and_then(|limit| start.checked_add(limit).map(|deadline| (deadline, limit)));
    let total_sleep = async {
        match total_deadline {
            Some((deadline, limit)) => {
                tokio::time::sleep_until(deadline).await;
                limit
            }
            None => std::future::pending().await,
        }
    };
    tokio::pin!(total_sleep);

    let silence_sleep = tokio::time::sleep_until(
        timeouts
            .silence
            .and_then(|limit| start.checked_add(limit))
            .unwrap_or(start),
    );
    tokio::pin!(silence_sleep);
    let mut silence_armed = timeouts
        .silence
        .and_then(|limit| start.checked_add(limit))
        .is_some();
    let mut activity_open = timeouts.silence.is_some();

    loop {
        tokio::select! {
            biased;
            limit = &mut total_sleep => return TimeoutKind::Total(limit),
            _ = &mut silence_sleep, if silence_armed => {
                let limit = timeouts.silence.expect("silence timeout enabled");
                let latest = *activity.borrow_and_update();
                let Some(deadline) = latest.checked_add(limit) else {
                    silence_armed = false;
                    continue;
                };
                if tokio::time::Instant::now() >= deadline {
                    return TimeoutKind::Silence(limit);
                }
                silence_sleep.as_mut().reset(deadline);
            }
            changed = activity.changed(), if activity_open => {
                if changed.is_err() {
                    activity_open = false;
                }
                let limit = timeouts.silence.expect("silence timeout enabled");
                let latest = *activity.borrow_and_update();
                if let Some(deadline) = latest.checked_add(limit) {
                    silence_sleep.as_mut().reset(deadline);
                    silence_armed = true;
                } else {
                    silence_armed = false;
                }
            }
        }
    }
}

fn tail_bytes_lossy(bytes: &[u8], max_bytes: usize) -> std::borrow::Cow<'_, str> {
    let slice = if bytes.len() > max_bytes {
        let mut start = bytes.len() - max_bytes;
        while start < bytes.len() && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
            start += 1;
        }
        &bytes[start..]
    } else {
        bytes
    };
    String::from_utf8_lossy(slice)
}

fn format_process_timeout_error(kind: TimeoutKind, output: &str) -> anyhow::Error {
    let header = kind.describe("命令执行");
    let tail = command_error_tail(output).trim();
    if tail.is_empty() {
        anyhow::anyhow!("{header}")
    } else {
        anyhow::anyhow!("{header}\n尾部日志:\n{tail}")
    }
}

fn separated_output_tail(stdout: &[u8], stderr: &str) -> String {
    let stderr = stderr.trim();
    let stdout_text = tail_bytes_lossy(stdout, COMMAND_ERROR_TAIL_CHARS * 4 + 256);
    let stdout = stdout_text.trim();
    match (stderr.is_empty(), stdout.is_empty()) {
        (false, true) => command_error_tail(stderr).to_owned(),
        (true, false) => command_error_tail(stdout).to_owned(),
        (false, false) => {
            let combined = format!("{stderr}\n{stdout}");
            command_error_tail(&combined).to_owned()
        }
        (true, true) => String::new(),
    }
}

pub(crate) fn command_failure(status: ExitStatus, stdout: &[u8], stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = stderr.trim();
    let stdout = stdout.trim();
    match (stderr.is_empty(), stdout.is_empty()) {
        (false, true) => stderr.to_owned(),
        (true, false) => stdout.to_owned(),
        (false, false) => format!("{stderr}\n{stdout}"),
        (true, true) => format!("退出码 {}", status.code().unwrap_or(-1)),
    }
}

pub async fn cancellable_output_async(cmd: Command, cancel: &Cancellation) -> Result<Vec<u8>> {
    let (child, mut pipes) = ProcessTree::spawn(cmd, Stdio::null(), cancel).await?;
    let mut bytes = Vec::new();
    let mut errors = Vec::new();
    let (status, _) = child
        .finish(cancel, async {
            Ok(tokio::try_join!(
                pipes.stdout.read_to_end(&mut bytes),
                pipes.stderr.read_to_end(&mut errors)
            )?)
        })
        .await?;
    if !status.success() {
        bail!("{}", command_failure(status, &bytes, &errors));
    }
    Ok(bytes)
}

pub fn cancellable_output(cmd: Command, cancel: &Cancellation) -> Result<Vec<u8>> {
    runtime()?.block_on(cancellable_output_async(cmd, cancel))
}

#[derive(Debug)]
pub(crate) struct CapturedOutput {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

pub(crate) async fn run_separated_async(
    cmd: Command,
    cancel: &Cancellation,
) -> Result<CapturedOutput> {
    run_separated_with_timeouts_async(cmd, cancel, ExecutionTimeouts::none()).await
}

pub(crate) async fn run_separated_with_timeouts_async(
    cmd: Command,
    cancel: &Cancellation,
    timeouts: ExecutionTimeouts,
) -> Result<CapturedOutput> {
    run_separated_with_log_async(cmd, cancel, timeouts, Log::default()).await
}

/// Runs a command with separated stdout/stderr pipes, watchdogs, and a bounded stderr capture budget.
#[allow(dead_code)]
pub(crate) async fn run_separated_bounded_async(
    cmd: Command,
    cancel: &Cancellation,
    timeouts: ExecutionTimeouts,
    max_stderr_bytes: usize,
) -> Result<CapturedOutput> {
    run_separated_with_log_async(cmd, cancel, timeouts, Log::bounded(max_stderr_bytes)).await
}

async fn run_separated_with_log_async(
    cmd: Command,
    cancel: &Cancellation,
    timeouts: ExecutionTimeouts,
    mut stderr: Log,
) -> Result<CapturedOutput> {
    let (child, mut pipes) = ProcessTree::spawn(cmd, Stdio::null(), cancel).await?;
    let (activity_tx, activity_rx) = watch::channel(tokio::time::Instant::now());
    let touch = || {
        if timeouts.silence.is_some() {
            activity_tx.send_replace(tokio::time::Instant::now());
        }
    };
    let mut stdout = Vec::new();
    let outcome = {
        let read_stdout = async {
            // Inline buffers multiply across nested joins and the native request future.
            let mut buf = vec![0u8; 8192];
            loop {
                let n = pipes.stdout.read(&mut buf).await?;
                if n == 0 {
                    return anyhow::Ok(());
                }
                touch();
                ensure!(stdout.len() + n <= FRAME_LIMIT, "CLI 标准输出过大");
                stdout.extend_from_slice(&buf[..n]);
            }
        };
        let read_stderr = async {
            let mut buf = vec![0; 8192];
            loop {
                let n = pipes.stderr.read(&mut buf).await?;
                if n == 0 {
                    return anyhow::Ok(());
                }
                touch();
                stderr.push(&buf[..n]);
            }
        };
        child
            .finish_with_timeouts(cancel, timeouts, activity_rx, async {
                tokio::try_join!(read_stdout, read_stderr)
            })
            .await?
    };
    match outcome {
        WatchdogExit::Completed(status, _) => Ok(CapturedOutput {
            code: status.code().unwrap_or(-1),
            stdout,
            stderr: stderr.text(),
        }),
        WatchdogExit::TimedOut(kind) => {
            let tail = separated_output_tail(&stdout, &stderr.text());
            Err(format_process_timeout_error(kind, &tail))
        }
    }
}

#[allow(dead_code)]
pub(crate) fn run_separated(cmd: Command, cancel: &Cancellation) -> Result<CapturedOutput> {
    runtime()?.block_on(run_separated_async(cmd, cancel))
}

pub(crate) fn run_separated_with_timeouts(
    cmd: Command,
    cancel: &Cancellation,
    timeouts: ExecutionTimeouts,
) -> Result<CapturedOutput> {
    runtime()?.block_on(run_separated_with_timeouts_async(cmd, cancel, timeouts))
}

/// Runs a command synchronously with separated stdout/stderr pipes, watchdogs, and a bounded stderr capture budget.
#[allow(dead_code)]
pub(crate) fn run_separated_bounded(
    cmd: Command,
    cancel: &Cancellation,
    timeouts: ExecutionTimeouts,
    max_stderr_bytes: usize,
) -> Result<CapturedOutput> {
    runtime()?.block_on(run_separated_bounded_async(
        cmd,
        cancel,
        timeouts,
        max_stderr_bytes,
    ))
}

pub(crate) const COMMAND_ERROR_TAIL_CHARS: usize = 600;
/// Maximum character count preserved for transient full command output before FTS storage.
pub(crate) const MAX_CAPTURED_COMMAND_OUTPUT_CHARS: usize = 256 * 1024;

pub(super) fn command_error_tail(output: &str) -> &str {
    crate::prompts::take_suffix_chars(output, COMMAND_ERROR_TAIL_CHARS)
}

pub(crate) fn bound_command_output(output: &str) -> (std::borrow::Cow<'_, str>, usize) {
    crate::prompts::truncate_head_tail_counted(output, MAX_CAPTURED_COMMAND_OUTPUT_CHARS)
}

pub(super) const FRAME_LIMIT: usize = 16 * 1024 * 1024;
const DEFAULT_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const DEFAULT_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(4 * 60 * 60);
const DEFAULT_MAX_SESSIONS: usize = 100;

/// Controls idle reclamation and graceful aging rotation for pooled server processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LifecyclePolicy {
    pub idle_ttl: std::time::Duration,
    pub max_age: std::time::Duration,
    pub max_sessions: usize,
}

impl Default for LifecyclePolicy {
    fn default() -> Self {
        Self {
            idle_ttl: DEFAULT_IDLE_TTL,
            max_age: DEFAULT_MAX_AGE,
            max_sessions: DEFAULT_MAX_SESSIONS,
        }
    }
}

pub(crate) enum IdleLifecycleDecision {
    RetireAged,
    RetireIdle,
    WaitUntil(tokio::time::Instant),
    WaitNotify,
}

pub(crate) enum LifecycleAction {
    Retired,
    WaitNotify,
    WaitUntil(tokio::time::Instant),
}

impl LifecyclePolicy {
    pub(crate) fn should_rotate(
        &self,
        created_at: tokio::time::Instant,
        now: tokio::time::Instant,
        total_sessions: usize,
        draining: bool,
    ) -> bool {
        let age_expired = created_at
            .checked_add(self.max_age)
            .is_some_and(|deadline| now >= deadline);
        let sessions_reached = self.max_sessions > 0 && total_sessions >= self.max_sessions;
        draining || age_expired || sessions_reached
    }

    pub(crate) fn evaluate_idle(
        &self,
        created_at: tokio::time::Instant,
        last_active_at: tokio::time::Instant,
        now: tokio::time::Instant,
        total_sessions: usize,
        draining: bool,
    ) -> IdleLifecycleDecision {
        if self.should_rotate(created_at, now, total_sessions, draining) {
            return IdleLifecycleDecision::RetireAged;
        }
        let idle_deadline = last_active_at.checked_add(self.idle_ttl);
        if idle_deadline.is_some_and(|deadline| now >= deadline) {
            return IdleLifecycleDecision::RetireIdle;
        }
        let age_deadline = created_at.checked_add(self.max_age);
        let next_deadline = match (idle_deadline, age_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match next_deadline {
            Some(deadline) => IdleLifecycleDecision::WaitUntil(deadline),
            None => IdleLifecycleDecision::WaitNotify,
        }
    }
}

pub(crate) async fn watch_lifecycle(
    notify: &tokio::sync::Notify,
    mut step: impl FnMut() -> LifecycleAction,
) {
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        // Register before inspecting registry so concurrent notifications are never lost.
        notified.as_mut().enable();
        match step() {
            LifecycleAction::Retired => return,
            LifecycleAction::WaitNotify => notified.await,
            LifecycleAction::WaitUntil(deadline) => {
                tokio::select! {
                    _ = &mut notified => {}
                    _ = tokio::time::sleep_until(deadline) => {}
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
}

pub(super) enum JsonRpcReadError {
    Disconnected(String),
    Protocol(String),
}

pub(super) async fn read_jsonrpc_frame(
    reader: &mut BufReader<tokio::process::ChildStdout>,
    frame: &mut Vec<u8>,
    require_version: bool,
) -> std::result::Result<Value, JsonRpcReadError> {
    let n = reader
        .take((FRAME_LIMIT + 1) as u64)
        .read_until(b'\n', frame)
        .await
        .map_err(|e| JsonRpcReadError::Disconnected(e.to_string()))?;
    if n == 0 {
        return Err(JsonRpcReadError::Disconnected("stdout EOF".into()));
    }
    if frame.len() > FRAME_LIMIT {
        return Err(JsonRpcReadError::Protocol("消息过大".into()));
    }
    let value: Value =
        serde_json::from_slice(frame).map_err(|e| JsonRpcReadError::Protocol(e.to_string()))?;
    frame.clear();
    let valid_version = if require_version {
        value.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
    } else {
        value.get("jsonrpc").is_none_or(|version| version == "2.0")
    };
    if !valid_version {
        return Err(JsonRpcReadError::Protocol("JSON-RPC 版本无效".into()));
    }
    Ok(value)
}

pub(super) fn parse_jsonrpc_response(
    mut value: Value,
) -> std::result::Result<(u64, std::result::Result<Value, RpcError>), String> {
    let id = value["id"]
        .as_u64()
        .ok_or_else(|| "响应 id 无效".to_owned())?;
    let result = match (value.get("result"), value.get("error")) {
        (Some(_), None) => Ok(value["result"].take()),
        (None, Some(_)) => {
            Err(serde_json::from_value(value["error"].take()).map_err(|e| e.to_string())?)
        }
        _ => return Err("响应必须包含 result 或 error".to_owned()),
    };
    Ok((id, result))
}

pub(super) async fn write_frame(stdin: &mut ChildStdin, message: Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(&message)?;
    bytes.push(b'\n');
    stdin.write_all(&bytes).await?;
    Ok(stdin.flush().await?)
}

#[derive(Debug)]
pub struct Output {
    pub code: i32,
    pub log: String,
}
impl Output {
    pub fn checked(self) -> Result<String> {
        ensure!(self.code == 0, "退出码 {}: {}", self.code, self.log);
        Ok(self.log)
    }
}

pub fn run(
    cmd: Command,
    input: Option<&[u8]>,
    cancel: &Cancellation,
    line: Option<&mut (dyn FnMut(&str) + Send)>,
) -> Result<Output> {
    run_observing(cmd, input, cancel, line, None)
}

pub async fn run_piped_async(
    cmd: Command,
    input: Option<&[u8]>,
    cancel: &Cancellation,
    line: Option<&mut (dyn FnMut(&str) + Send)>,
    observer: Option<&mut (dyn FnMut(&str) + Send)>,
) -> Result<Output> {
    run_piped_with_log(
        cmd,
        input,
        cancel,
        line,
        observer,
        ExecutionTimeouts::none(),
        Log::default(),
    )
    .await
}

/// Runs a piped command asynchronously with silence and total-duration watchdogs.
pub async fn run_piped_with_timeouts_async(
    cmd: Command,
    input: Option<&[u8]>,
    cancel: &Cancellation,
    line: Option<&mut (dyn FnMut(&str) + Send)>,
    observer: Option<&mut (dyn FnMut(&str) + Send)>,
    timeouts: ExecutionTimeouts,
) -> Result<Output> {
    run_piped_with_log(cmd, input, cancel, line, observer, timeouts, Log::default()).await
}

/// Runs a piped command asynchronously with watchdogs and a bounded raw output capture budget.
#[allow(dead_code)]
pub async fn run_piped_bounded_async(
    cmd: Command,
    input: Option<&[u8]>,
    cancel: &Cancellation,
    line: Option<&mut (dyn FnMut(&str) + Send)>,
    observer: Option<&mut (dyn FnMut(&str) + Send)>,
    timeouts: ExecutionTimeouts,
    max_log_bytes: usize,
) -> Result<Output> {
    run_piped_with_log(
        cmd,
        input,
        cancel,
        line,
        observer,
        timeouts,
        Log::bounded(max_log_bytes),
    )
    .await
}

pub fn run_observing(
    cmd: Command,
    input: Option<&[u8]>,
    cancel: &Cancellation,
    line: Option<&mut (dyn FnMut(&str) + Send)>,
    observer: Option<&mut (dyn FnMut(&str) + Send)>,
) -> Result<Output> {
    runtime()?.block_on(run_piped_async(cmd, input, cancel, line, observer))
}

/// Runs a piped command synchronously on the shared runtime with silence and total-duration watchdogs.
pub fn run_observing_with_timeouts(
    cmd: Command,
    input: Option<&[u8]>,
    cancel: &Cancellation,
    line: Option<&mut (dyn FnMut(&str) + Send)>,
    observer: Option<&mut (dyn FnMut(&str) + Send)>,
    timeouts: ExecutionTimeouts,
) -> Result<Output> {
    runtime()?.block_on(run_piped_with_timeouts_async(
        cmd, input, cancel, line, observer, timeouts,
    ))
}

/// Runs a piped command synchronously with watchdogs and a bounded raw output capture budget.
#[allow(dead_code)]
pub fn run_observing_bounded(
    cmd: Command,
    input: Option<&[u8]>,
    cancel: &Cancellation,
    line: Option<&mut (dyn FnMut(&str) + Send)>,
    observer: Option<&mut (dyn FnMut(&str) + Send)>,
    timeouts: ExecutionTimeouts,
    max_log_bytes: usize,
) -> Result<Output> {
    runtime()?.block_on(run_piped_bounded_async(
        cmd,
        input,
        cancel,
        line,
        observer,
        timeouts,
        max_log_bytes,
    ))
}

pub(crate) async fn run_streaming_async(
    cmd: Command,
    cancel: &Cancellation,
    output: impl FnMut(&str) -> Result<()>,
) -> Result<i32> {
    let (child, pipes) = ProcessTree::spawn(cmd, Stdio::null(), cancel).await?;
    let (status, ()) = child
        .finish(cancel, stream_output(pipes.stdout, pipes.stderr, output))
        .await?;
    Ok(status.code().unwrap_or(-1))
}

pub(crate) fn run_streaming(
    cmd: Command,
    cancel: &Cancellation,
    output: impl FnMut(&str) -> Result<()>,
) -> Result<i32> {
    runtime()?.block_on(run_streaming_async(cmd, cancel, output))
}

pub(super) async fn stream_output(
    mut stdout: impl tokio::io::AsyncRead + Unpin,
    mut stderr: impl tokio::io::AsyncRead + Unpin,
    mut output: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let mut out = Vec::with_capacity(8192);
    let mut err = Vec::with_capacity(8192);
    let (mut out_open, mut err_open) = (true, true);
    while out_open || err_open {
        let (buffer, open, n) = tokio::select! {
            n = stdout.read_buf(&mut out), if out_open => (&mut out, &mut out_open, n?),
            n = stderr.read_buf(&mut err), if err_open => (&mut err, &mut err_open, n?),
        };
        *open = n != 0;
        // Only an unfinished UTF-8 character can cross reads on this pipe.
        let mut end = buffer.len();
        let mut bytes = &buffer[..];
        while let Err(e) = std::str::from_utf8(bytes) {
            let Some(len) = e.error_len() else {
                if *open {
                    end -= bytes.len() - e.valid_up_to();
                }
                break;
            };
            bytes = &bytes[e.valid_up_to() + len..];
        }
        if end != 0 {
            output(&String::from_utf8_lossy(&buffer[..end]))?;
            buffer.drain(..end);
        }
    }
    Ok(())
}

async fn run_piped_with_log(
    cmd: Command,
    input: Option<&[u8]>,
    cancel: &Cancellation,
    mut line: Option<&mut (dyn FnMut(&str) + Send)>,
    observer: Option<&mut (dyn FnMut(&str) + Send)>,
    timeouts: ExecutionTimeouts,
    log: Log,
) -> Result<Output> {
    let mode = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let (
        child,
        Pipes {
            stdin,
            stdout,
            mut stderr,
        },
    ) = ProcessTree::spawn(cmd, mode, cancel).await?;
    let (activity_tx, activity_rx) = watch::channel(tokio::time::Instant::now());
    let touch = || {
        if timeouts.silence.is_some() {
            activity_tx.send_replace(tokio::time::Instant::now());
        }
    };
    let captured = std::sync::Mutex::new((log, observer, [Vec::new(), Vec::new()]));
    let outcome = {
        let capture = |pipe: usize, bytes: &[u8]| {
            let mut capture = captured.lock().expect("output log lock poisoned");
            let (log, observer, partial) = &mut *capture;
            log.push(bytes);
            if let Some(observe) = observer {
                // Observe both pipes before the displayed log drops its middle. Keep partial lines separate.
                let pending: &mut Vec<u8> = &mut partial[pipe];
                for part in bytes.split_inclusive(|b| *b == b'\n') {
                    pending.extend_from_slice(&part[..part.len().min(16384 - pending.len())]);
                    if part.last() == Some(&b'\n') {
                        observe(&String::from_utf8_lossy(pending));
                        pending.clear();
                    }
                }
                if bytes.is_empty() && !pending.is_empty() {
                    observe(&String::from_utf8_lossy(pending));
                    pending.clear();
                }
            }
        };
        let writer = async move {
            if let (Some(mut stdin), Some(bytes)) = (stdin, input) {
                stdin.write_all(bytes).await?;
                stdin.flush().await?;
            }
            std::io::Result::Ok(())
        };
        let errors = async {
            let mut buf = [0; 8192];
            loop {
                let n = stderr.read(&mut buf).await?;
                if n > 0 {
                    touch();
                }
                capture(1, &buf[..n]);
                if n == 0 {
                    break;
                }
            }
            anyhow::Ok(())
        };
        let reader = async {
            let mut stream = BufReader::new(stdout);
            let mut record = Vec::new();
            loop {
                let chunk = stream.fill_buf().await?;
                if chunk.is_empty() {
                    capture(0, &[]);
                    break;
                }
                touch();
                let n = if line.is_some() {
                    chunk
                        .iter()
                        .position(|&c| c == b'\n')
                        .map_or(chunk.len(), |i| i + 1)
                } else {
                    chunk.len()
                };
                capture(0, &chunk[..n]);
                if let Some(callback) = line.as_mut() {
                    ensure!(record.len() + n <= FRAME_LIMIT, "CLI 事件过大");
                    record.extend_from_slice(&chunk[..n]);
                    if record.last() == Some(&b'\n') {
                        callback(&String::from_utf8_lossy(&record));
                        record.clear()
                    }
                }
                stream.consume(n);
            }
            if !record.is_empty()
                && let Some(callback) = line
            {
                callback(&String::from_utf8_lossy(&record));
            }
            anyhow::Ok(())
        };
        child
            .finish_with_timeouts(cancel, timeouts, activity_rx, async {
                let (_, _, written) = tokio::try_join!(reader, errors, async { Ok(writer.await) })?;
                Ok(written)
            })
            .await?
    };
    let (log, _, _) = captured.into_inner().expect("output log lock poisoned");
    match outcome {
        WatchdogExit::Completed(status, written) => {
            if status.success() {
                written?
            }
            Ok(Output {
                code: status.code().unwrap_or(-1),
                log: log.text(),
            })
        }
        WatchdogExit::TimedOut(kind) => Err(format_process_timeout_error(kind, &log.text())),
    }
}
