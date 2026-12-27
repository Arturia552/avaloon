//! Bounded UTF-8 output capture buffer and platform process-tree lifecycle management.

use super::{
    agent::Cli,
    control::StopTarget,
    exec::{DRAIN_AFTER_KILL, ExecutionTimeouts, TimeoutKind, WatchdogExit, wait_watchdog},
    host_runtime::Cancellation,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::VecDeque,
    future::Future,
    process::{Command, ExitStatus, Stdio},
};
use tokio::{process::Child, sync::watch};

pub(super) const DEFAULT_LOG_HEAD_BYTES: usize = 8 * 1024;
pub(super) const DEFAULT_LOG_TAIL_BYTES: usize = 32 * 1024;
/// Maximum raw output bytes captured verbatim for verification commands before head/tail truncation.
#[allow(dead_code)]
pub const FULL_VERIFICATION_LOG_MAX_BYTES: usize = 512 * 1024;
const DEFAULT_LOG_TRUNCATED_MARKER: &[u8] = b"\n...\n";
const BOUNDED_LOG_TRUNCATED_MARKER: &[u8] = "\n...[已截断]...\n".as_bytes();

fn trim_trailing_incomplete_utf8(bytes: &mut Vec<u8>) {
    let mut idx = bytes.len();
    let floor = bytes.len().saturating_sub(4);
    while idx > floor {
        idx -= 1;
        let byte = bytes[idx];
        if (byte & 0b1100_0000) != 0b1000_0000 {
            let expected = if byte < 0x80 {
                1
            } else if (byte & 0b1110_0000) == 0b1100_0000 {
                2
            } else if (byte & 0b1111_0000) == 0b1110_0000 {
                3
            } else if (byte & 0b1111_1000) == 0b1111_0000 {
                4
            } else {
                return;
            };
            if bytes.len() - idx < expected {
                bytes.truncate(idx);
            }
            return;
        }
    }
}

fn trim_leading_utf8_continuations(bytes: &mut VecDeque<u8>) {
    for _ in 0..3 {
        if bytes
            .front()
            .is_some_and(|byte| (*byte & 0b1100_0000) == 0b1000_0000)
        {
            bytes.pop_front();
        } else {
            break;
        }
    }
}

pub(super) struct Log {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
    head_limit: usize,
    tail_limit: usize,
    marker: &'static [u8],
    strict_cap: Option<usize>,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
            head_limit: DEFAULT_LOG_HEAD_BYTES,
            tail_limit: DEFAULT_LOG_TAIL_BYTES,
            marker: DEFAULT_LOG_TRUNCATED_MARKER,
            strict_cap: None,
        }
    }
}

impl Log {
    pub(super) fn bounded(max_bytes: usize) -> Self {
        let head_limit = if max_bytes == 0 {
            0
        } else {
            (max_bytes * 2 / 5).max(1)
        };
        let tail_limit = max_bytes.saturating_sub(head_limit);
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
            head_limit,
            tail_limit,
            marker: BOUNDED_LOG_TRUNCATED_MARKER,
            strict_cap: Some(max_bytes),
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len());
        let n = self
            .head_limit
            .saturating_sub(self.head.len())
            .min(bytes.len());
        self.head.extend_from_slice(&bytes[..n]);
        let rest = &bytes[n..];
        if self.tail_limit == 0 || rest.is_empty() {
            return;
        }
        if rest.len() >= self.tail_limit {
            self.tail.clear();
            self.tail.extend(&rest[rest.len() - self.tail_limit..]);
        } else {
            let overflow = (self.tail.len() + rest.len()).saturating_sub(self.tail_limit);
            if overflow > 0 {
                self.tail.drain(..overflow);
            }
            self.tail.extend(rest);
        }
    }

    pub(super) fn text(mut self) -> String {
        if self.total <= self.head.len() + self.tail.len() {
            self.head.extend(self.tail);
            return String::from_utf8_lossy(&self.head).into_owned();
        }
        if let Some(max_bytes) = self.strict_cap {
            if max_bytes == 0 {
                return String::new();
            }
            if max_bytes <= self.marker.len() {
                self.head.extend(self.tail);
                self.head.truncate(max_bytes);
                trim_trailing_incomplete_utf8(&mut self.head);
                return String::from_utf8_lossy(&self.head).into_owned();
            }
            let budget = max_bytes - self.marker.len();
            let keep_head = (budget * 2 / 5).max(1).min(self.head.len());
            let keep_tail = (budget - keep_head).min(self.tail.len());
            self.head.truncate(keep_head);
            let drop_tail = self.tail.len().saturating_sub(keep_tail);
            if drop_tail > 0 {
                self.tail.drain(..drop_tail);
            }
        }
        trim_trailing_incomplete_utf8(&mut self.head);
        trim_leading_utf8_continuations(&mut self.tail);
        self.head.extend_from_slice(self.marker);
        self.head.extend(self.tail);
        String::from_utf8_lossy(&self.head).into_owned()
    }
}

#[cfg(windows)]
mod platform {
    use anyhow::Result;
    use std::{
        io,
        mem::{size_of, zeroed},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr,
    };
    use tokio::process::{Child, Command};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
    };

    pub struct Tree(OwnedHandle, String);

    fn job_name(id: &str) -> Vec<u16> {
        format!("Global\\Workbench-{id}\0").encode_utf16().collect()
    }

    pub fn parse_instance(instance: &str) -> Option<&str> {
        let id = instance.strip_prefix("job:")?;
        (uuid::Uuid::parse_str(id).ok()?.to_string() == id).then_some(id)
    }

    pub fn stopped(instance: &str) -> bool {
        let Some(id) = parse_instance(instance) else {
            return false;
        };
        const JOB_OBJECT_QUERY: u32 = 4;
        // SAFETY: The job name is NUL terminated and the query writes into a sized buffer.
        unsafe {
            let raw = OpenJobObjectW(JOB_OBJECT_QUERY, 0, job_name(id).as_ptr());
            if raw.is_null() {
                return io::Error::last_os_error().raw_os_error()
                    == Some(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND as i32);
            }
            let job = OwnedHandle::from_raw_handle(raw);
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = zeroed();
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut info).cast(),
                size_of_val(&info) as u32,
                ptr::null_mut(),
            ) != 0
                && info.ActiveProcesses == 0
        }
    }
    impl Tree {
        pub fn instance(&self) -> String {
            format!("job:{}", self.1)
        }
        pub fn new() -> Result<Self> {
            let id = uuid::Uuid::new_v4().to_string();
            // SAFETY: The kernel copies the initialized limits. OwnedHandle owns the new job.
            unsafe {
                let raw = CreateJobObjectW(ptr::null(), job_name(&id).as_ptr());
                if raw.is_null() {
                    return Err(io::Error::last_os_error().into());
                }
                let job = OwnedHandle::from_raw_handle(raw);
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    raw,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&limits).cast::<std::ffi::c_void>(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) == 0
                {
                    return Err(io::Error::last_os_error().into());
                }
                Ok(Self(job, id))
            }
        }
        pub fn configure(cmd: &mut Command) {
            cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        }
        pub fn attach(&mut self, child: &Child) -> Result<()> {
            // SAFETY: Both handles are live. The new process has one suspended thread.
            unsafe {
                if AssignProcessToJobObject(
                    self.0.as_raw_handle(),
                    child.raw_handle().expect("new child handle"),
                ) == 0
                {
                    return Err(io::Error::last_os_error().into());
                }
                let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
                if raw == INVALID_HANDLE_VALUE {
                    return Err(io::Error::last_os_error().into());
                }
                let snapshot = OwnedHandle::from_raw_handle(raw);
                let mut entry: THREADENTRY32 = zeroed();
                entry.dwSize = size_of::<THREADENTRY32>() as u32;
                let mut ok = Thread32First(snapshot.as_raw_handle(), &mut entry);
                while ok != 0 {
                    if Some(entry.th32OwnerProcessID) == child.id() {
                        let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                        if thread.is_null() {
                            return Err(io::Error::last_os_error().into());
                        }
                        let resumed = ResumeThread(thread);
                        let err = io::Error::last_os_error();
                        CloseHandle(thread);
                        return if resumed == u32::MAX {
                            Err(err.into())
                        } else {
                            Ok(())
                        };
                    }
                    ok = Thread32Next(snapshot.as_raw_handle(), &mut entry);
                }
                Err(io::Error::last_os_error().into())
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use anyhow::Result;
    use tokio::process::{Child, Command};

    pub struct Tree(Option<i32>, uuid::Uuid);

    pub fn parse_instance(instance: &str) -> Option<i32> {
        let (group, nonce) = instance.strip_prefix("pg:")?.split_once(':')?;
        let group = group.parse::<i32>().ok()?;
        (group > 1 && uuid::Uuid::parse_str(nonce).ok()?.to_string() == nonce).then_some(group)
    }

    pub fn stopped(instance: &str) -> bool {
        let Some(group) = parse_instance(instance) else {
            return false;
        };
        // A reused group can only delay confirmation. Never signal a recovered process.
        // SAFETY: Signal zero only probes the entire original group for existence.
        unsafe {
            libc::kill(-group, 0) == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        }
    }
    impl Tree {
        pub fn instance(&self) -> String {
            format!("pg:{}:{}", self.0.expect("attached group"), self.1)
        }
        pub fn new() -> Result<Self> {
            Ok(Self(None, uuid::Uuid::new_v4()))
        }
        pub fn configure(cmd: &mut Command) {
            cmd.process_group(0);
        }
        pub fn attach(&mut self, child: &Child) -> Result<()> {
            self.0 = Some(child.id().expect("new child pid") as i32);
            Ok(())
        }
    }
    impl Drop for Tree {
        fn drop(&mut self) {
            if let Some(group) = self.0 {
                // SAFETY: The child leads the process group created at spawn.
                unsafe {
                    libc::kill(-group, libc::SIGKILL);
                }
            }
        }
    }
}

pub(crate) struct ProcessTree {
    tree: Option<platform::Tree>,
    child: Child,
}

pub(crate) struct Pipes {
    pub(crate) stdin: Option<tokio::process::ChildStdin>,
    pub(crate) stdout: tokio::process::ChildStdout,
    pub(crate) stderr: tokio::process::ChildStderr,
}

impl StopTarget {
    pub(crate) fn valid_for_stop(&self, provider: Cli, confirmed: bool) -> bool {
        !self.thread.trim().is_empty()
            && match provider {
                Cli::Codex => self
                    .turn_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty()),
                Cli::Antigravity => {
                    confirmed
                        || self
                            .instance
                            .as_deref()
                            .and_then(platform::parse_instance)
                            .is_some()
                }
            }
    }
}

pub(crate) fn instance_stopped(instance: &str) -> bool {
    platform::stopped(instance)
}

impl ProcessTree {
    pub(crate) fn instance(&self) -> Option<String> {
        self.tree.as_ref().map(platform::Tree::instance)
    }

    pub(crate) async fn spawn(
        cmd: Command,
        stdin: Stdio,
        cancel: &Cancellation,
    ) -> Result<(Self, Pipes)> {
        ensure!(!cancel.is_cancelled(), "已停止");
        let mut cmd = tokio::process::Command::from(cmd);
        cmd.stdin(stdin).kill_on_drop(true);
        #[cfg(windows)]
        let (stdout, stderr) = {
            use std::os::windows::io::OwnedHandle;
            // Tokio reads child output through std::fs::File on blocking threads.
            let (out, out_writer) = std::io::pipe()?;
            let (err, err_writer) = std::io::pipe()?;
            cmd.stdout(out_writer).stderr(err_writer);
            (
                tokio::process::ChildStdout::from_std(OwnedHandle::from(out).into())?,
                tokio::process::ChildStderr::from_std(OwnedHandle::from(err).into())?,
            )
        };
        #[cfg(not(windows))]
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut tree = platform::Tree::new()?;
        platform::Tree::configure(&mut cmd);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 {:?}", cmd.as_std().get_program()))?;
        if let Err(error) = tree.attach(&child) {
            let _ = child.kill().await;
            return Err(error);
        }
        #[cfg(not(windows))]
        let (stdout, stderr) = (
            child.stdout.take().expect("piped stdout"),
            child.stderr.take().expect("piped stderr"),
        );
        let pipes = Pipes {
            stdin: child.stdin.take(),
            stdout,
            stderr,
        };
        Ok((
            Self {
                tree: Some(tree),
                child,
            },
            pipes,
        ))
    }

    pub(crate) async fn spawn_null(cmd: Command, cancel: &Cancellation) -> Result<Self> {
        ensure!(!cancel.is_cancelled(), "已停止");
        let mut cmd = tokio::process::Command::from(cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut tree = platform::Tree::new()?;
        platform::Tree::configure(&mut cmd);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 {:?}", cmd.as_std().get_program()))?;
        if let Err(error) = tree.attach(&child) {
            let _ = child.kill().await;
            return Err(error);
        }
        Ok(Self {
            tree: Some(tree),
            child,
        })
    }

    pub(crate) async fn terminate(&mut self) -> std::io::Result<ExitStatus> {
        drop(self.tree.take());
        self.child.wait().await
    }

    pub(crate) async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        let status = self.child.wait().await?;
        drop(self.tree.take());
        Ok(status)
    }

    /// Drives pipe I/O alongside the root process. On exit, closes the tree before
    /// waiting for EOF so descendants cannot hold the pipes open.
    pub(crate) async fn finish<T>(
        mut self,
        cancel: &Cancellation,
        pipes: impl Future<Output = Result<T>>,
    ) -> Result<(ExitStatus, T)> {
        let wait = async {
            let status = tokio::select! {
                status = self.wait() => status?,
                _ = cancel.cancelled() => self.terminate().await?,
            };
            Ok(status)
        };
        let result = tokio::try_join!(wait, pipes);
        if result.is_err() {
            self.terminate().await?;
        }
        ensure!(!cancel.is_cancelled(), "已停止");
        result
    }

    /// Drives pipe I/O alongside the root process with silence and total-duration watchdogs.
    /// On timeout, terminates the entire process tree before draining any buffered tail output.
    pub(super) async fn finish_with_timeouts<T>(
        mut self,
        cancel: &Cancellation,
        timeouts: ExecutionTimeouts,
        activity: watch::Receiver<tokio::time::Instant>,
        pipes: impl Future<Output = Result<T>>,
    ) -> Result<WatchdogExit<T>> {
        tokio::pin!(pipes);
        let mut pipes_result: Option<Result<T>> = None;
        let mut status: Option<ExitStatus> = None;
        let mut timed_out: Option<TimeoutKind> = None;

        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        let watchdog = wait_watchdog(timeouts, activity);
        tokio::pin!(watchdog);

        loop {
            tokio::select! {
                biased;
                _ = &mut cancelled => {
                    let _ = self.terminate().await;
                    if pipes_result.is_none() {
                        let _ = tokio::time::timeout(DRAIN_AFTER_KILL, &mut pipes).await;
                    }
                    bail!("已停止");
                }
                kind = &mut watchdog => {
                    timed_out = Some(kind);
                    let _ = self.terminate().await;
                    if pipes_result.is_none() {
                        let _ = tokio::time::timeout(DRAIN_AFTER_KILL, &mut pipes).await;
                    }
                    break;
                }
                res = self.wait(), if status.is_none() => {
                    match res {
                        Ok(exit) => {
                            status = Some(exit);
                            if pipes_result.is_some() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = self.terminate().await;
                            return Err(err.into());
                        }
                    }
                }
                res = &mut pipes, if pipes_result.is_none() => {
                    match res {
                        Ok(val) => {
                            pipes_result = Some(Ok(val));
                            if status.is_some() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = self.terminate().await;
                            return Err(err);
                        }
                    }
                }
            }
        }

        ensure!(!cancel.is_cancelled(), "已停止");
        if let Some(kind) = timed_out {
            return Ok(WatchdogExit::TimedOut(kind));
        }
        let status = status.expect("process status recorded");
        let value = pipes_result.expect("pipes result recorded")?;
        Ok(WatchdogExit::Completed(status, value))
    }
}
