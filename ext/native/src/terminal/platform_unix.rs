use super::{
    PtyHandle, READ_CHUNK_BYTES, READER_CHANNEL_CAPACITY, ResizeMode, ShellSpec, SpawnedPty,
};
use anyhow::{Context, Result};
use std::{
    fs::File,
    io::{self, ErrorKind, Read, Write},
    os::unix::{
        io::{AsRawFd, FromRawFd, OwnedFd},
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

fn exit_status_code(status: ExitStatus) -> Option<i32> {
    status
        .code()
        .or_else(|| status.signal().map(|sig| 128 + sig))
}

fn set_cloexec(fd: &OwnedFd) -> Result<()> {
    // SAFETY: `fd` is a valid open file descriptor.
    let rc = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    if rc == -1 {
        return Err(io::Error::last_os_error()).context("设置终端 FD_CLOEXEC 失败");
    }
    Ok(())
}

fn set_nonblocking(fd: &OwnedFd) -> Result<()> {
    // SAFETY: `fd` is a valid open file descriptor.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        if flags == -1 {
            return Err(io::Error::last_os_error()).context("读取终端文件标志失败");
        }
        if libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == -1 {
            return Err(io::Error::last_os_error()).context("设置终端非阻塞读取失败");
        }
    }
    Ok(())
}

struct UnixPty {
    master_writer: Mutex<Option<File>>,
    child: Mutex<Child>,
    last_size: Mutex<(u16, u16)>,
    stopping: AtomicBool,
}

impl UnixPty {
    fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        self.child
            .lock()
            .expect("pty child lock poisoned")
            .try_wait()
    }

    fn read_output(&self, mut file: File, tx: &mpsc::SyncSender<Vec<u8>>) {
        let mut buf = [0; READ_CHUNK_BYTES];
        // Bound the final drain if a descendant keeps writing after the shell exits.
        let mut tail_budget = super::RING_BUFFER_CAPACITY;
        while !self.stopping.load(Ordering::Relaxed) {
            let exited = !matches!(self.try_wait(), Ok(None));
            if !exited {
                let mut pfd = libc::pollfd {
                    fd: file.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: The reader owns the open fd throughout poll.
                let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
                if ready < 0 {
                    if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    return;
                }
                if ready == 0 {
                    // The pump ignores empty chunks. Probe for a dropped receiver while idle.
                    if let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(Vec::new()) {
                        self.kill();
                        return;
                    }
                    continue;
                }
            }
            let limit = tail_budget.min(buf.len());
            let n = match file.read(&mut buf[..limit]) {
                Ok(0) => return,
                Ok(n) => n,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if !exited && err.kind() == ErrorKind::WouldBlock => continue,
                Err(_) => return,
            };
            let mut chunk = buf[..n].to_vec();
            loop {
                match tx.try_send(chunk) {
                    Ok(()) => break,
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        self.kill();
                        return;
                    }
                    Err(mpsc::TrySendError::Full(pending)) => {
                        if self.stopping.load(Ordering::Relaxed) {
                            return;
                        }
                        chunk = pending;
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
            if exited {
                tail_budget -= n;
                if tail_budget == 0 {
                    return;
                }
            }
        }
    }
}

impl PtyHandle for UnixPty {
    fn write(&self, data: &[u8]) -> Result<()> {
        let mut guard = self.master_writer.lock().expect("pty writer lock poisoned");
        let Some(file) = guard.as_mut() else {
            anyhow::bail!("终端会话已退出");
        };
        let mut written = 0usize;
        while written < data.len() {
            match file.write(&data[written..]) {
                Ok(0) => anyhow::bail!("终端会话已退出"),
                Ok(n) => written += n,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    let mut pfd = libc::pollfd {
                        fd: file.as_raw_fd(),
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    // SAFETY: `pfd` references a valid open fd protected by `self.master_writer`.
                    let rc = unsafe { libc::poll(&mut pfd, 1, 5000) };
                    if rc < 0 {
                        let poll_err = io::Error::last_os_error();
                        if poll_err.kind() == ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(poll_err).context("等待终端写入就绪失败");
                    }
                    if rc == 0 {
                        anyhow::bail!("写入终端输入超时");
                    }
                    if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                        anyhow::bail!("终端会话已退出");
                    }
                }
                Err(err) => return Err(err).context("写入终端输入失败"),
            }
        }
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16, mode: ResizeMode) -> Result<()> {
        let guard = self.master_writer.lock().expect("pty writer lock poisoned");
        let Some(file) = guard.as_ref() else {
            return Ok(());
        };
        let mut last = self.last_size.lock().expect("pty size lock poisoned");
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `file` is a valid PTY master fd and `ws` is initialized.
        let rc = unsafe {
            libc::ioctl(
                file.as_raw_fd(),
                libc::TIOCSWINSZ as _,
                std::ptr::from_ref(&ws),
            )
        };
        if rc == -1 {
            return Err(io::Error::last_os_error()).context("调整 PTY 尺寸失败");
        }
        if matches!(mode, ResizeMode::ForceRedraw) && *last == (cols, rows) {
            // SAFETY: `tcgetpgrp` queries the foreground process group on this PTY master.
            let fg_pgid = unsafe { libc::tcgetpgrp(file.as_raw_fd()) };
            let mut child = self.child.lock().expect("pty child lock poisoned");
            if matches!(child.try_wait(), Ok(None)) {
                let pgid = if fg_pgid > 0 {
                    fg_pgid
                } else {
                    child.id() as libc::pid_t
                };
                // SAFETY: Sending SIGWINCH to our PTY's foreground/session process group.
                unsafe {
                    libc::kill(-pgid, libc::SIGWINCH);
                }
            }
        }
        *last = (cols, rows);
        Ok(())
    }

    fn kill(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        let Some(master) = self
            .master_writer
            .lock()
            .expect("pty writer lock poisoned")
            .take()
        else {
            return;
        };
        let mut child = self.child.lock().expect("pty child lock poisoned");
        if matches!(child.try_wait(), Ok(None)) {
            let shell = child.id() as libc::pid_t;
            let fd = master.as_raw_fd();
            // SAFETY: The master is open and the child lock pins the unreaped session leader.
            unsafe {
                let fg = libc::tcgetpgrp(fd);
                if fg > 1 && fg != shell {
                    let sid = libc::getsid(fg);
                    // A pipeline can outlive its group leader. Check the terminal's session then.
                    if sid == shell
                        || (sid == -1 && libc::tcgetsid(fd) == shell && libc::tcgetpgrp(fd) == fg)
                    {
                        libc::kill(-fg, libc::SIGKILL);
                    }
                }
                libc::kill(-shell, libc::SIGKILL);
            }
        }
    }
}

pub(super) fn spawn_pty(spec: &ShellSpec, cwd: &Path, cols: u16, rows: u16) -> Result<SpawnedPty> {
    let mut master_raw: libc::c_int = -1;
    let mut slave_raw: libc::c_int = -1;
    let mut ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: Valid pointers for master/slave fds and winsize; null name/termios use defaults.
    let rc = unsafe {
        libc::openpty(
            &mut master_raw,
            &mut slave_raw,
            ptr::null_mut(),
            ptr::null_mut::<libc::termios>() as _,
            std::ptr::from_mut(&mut ws) as _,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error()).context("打开 Unix PTY 失败");
    }
    // SAFETY: `openpty` returned two fresh file descriptors.
    let (master_fd, slave_fd) = unsafe {
        (
            OwnedFd::from_raw_fd(master_raw),
            OwnedFd::from_raw_fd(slave_raw),
        )
    };
    set_cloexec(&master_fd)?;
    set_cloexec(&slave_fd)?;

    let slave_in = slave_fd.try_clone().context("复制 PTY stdin 描述符失败")?;
    let slave_out = slave_fd.try_clone().context("复制 PTY stdout 描述符失败")?;
    let slave_err = slave_fd.try_clone().context("复制 PTY stderr 描述符失败")?;

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(cwd)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .stdin(Stdio::from(slave_in))
        .stdout(Stdio::from(slave_out))
        .stderr(Stdio::from(slave_err));

    // SAFETY: Closure only invokes async-signal-safe syscalls (`setsid`, `ioctl`) before exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0 as libc::c_int) == -1 {
                return Err(io::Error::last_os_error());
            }
            let child_ws = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let _ = libc::ioctl(0, libc::TIOCSWINSZ as _, std::ptr::from_ref(&child_ws));
            Ok(())
        });
    }

    let reader_fd = master_fd
        .try_clone()
        .context("复制 PTY master 描述符失败")?;
    set_cloexec(&reader_fd)?;
    set_nonblocking(&reader_fd)?;
    let reader_file = File::from(reader_fd);

    let child = cmd
        .spawn()
        .with_context(|| format!("启动终端 Shell 失败: {}", spec.program))?;
    drop(slave_fd);
    let handle = Arc::new(UnixPty {
        master_writer: Mutex::new(Some(File::from(master_fd))),
        child: Mutex::new(child),
        last_size: Mutex::new((cols, rows)),
        stopping: AtomicBool::new(false),
    });
    let (output_tx, output_rx) = mpsc::sync_channel::<Vec<u8>>(READER_CHANNEL_CAPACITY);
    let (exit_tx, exit_rx) = mpsc::sync_channel::<Option<i32>>(1);

    let reader = handle.clone();
    let spawn_result = thread::Builder::new()
        .name("pty-unix-reader".into())
        .spawn(move || {
            reader.read_output(reader_file, &output_tx);
            // The shell may close its slave fds before exiting. Keep it available to kill().
            let status = loop {
                match reader.try_wait() {
                    Ok(Some(status)) => break exit_status_code(status),
                    Ok(None) => thread::sleep(Duration::from_millis(100)),
                    Err(_) => break None,
                }
            };
            let _ = exit_tx.send(status);
        });
    if let Err(err) = spawn_result {
        handle.kill();
        let _ = handle.child.lock().expect("pty child lock poisoned").wait();
        return Err(err).context("启动 Unix PTY 读取线程失败");
    }

    Ok(SpawnedPty {
        handle,
        shell_display: spec.program.clone(),
        output_rx,
        exit_rx,
    })
}
