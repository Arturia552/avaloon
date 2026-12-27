use super::{
    CONPTY_REDRAW_PAUSE, MIN_COLS, PtyHandle, READ_CHUNK_BYTES, READER_CHANNEL_CAPACITY,
    ResizeMode, ShellSpec, SpawnedPty,
};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{OsString, c_void},
    fs::File,
    io::{self, ErrorKind, Read, Write},
    mem::{size_of, zeroed},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr,
    sync::{Arc, Mutex, mpsc},
    thread,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    Security::SECURITY_ATTRIBUTES,
    System::{
        Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole},
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Pipes::CreatePipe,
        Threading::{
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
            INFINITE, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, ResumeThread, STARTUPINFOEXW,
            TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

struct PseudoConsole(HPCON);

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: Owned HPCON created by CreatePseudoConsole, closed exactly once.
            unsafe { ClosePseudoConsole(self.0) };
            self.0 = 0;
        }
    }
}

struct ProcThreadAttrList {
    _storage: Vec<usize>,
    ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl ProcThreadAttrList {
    fn with_pseudo_console(hpc: HPCON) -> Result<Self> {
        let mut size = 0usize;
        // SAFETY: Querying required byte size for a 1-attribute list.
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size);
        }
        ensure!(size > 0, "初始化 ConPTY 属性列表大小失败");
        let words = size.div_ceil(size_of::<usize>());
        let mut storage = vec![0usize; words];
        let list_ptr = storage.as_mut_ptr().cast::<c_void>();
        // SAFETY: `storage` is word-aligned and sized to at least `size` bytes.
        let ok = unsafe { InitializeProcThreadAttributeList(list_ptr, 1, 0, &mut size) };
        if ok == 0 {
            return Err(io::Error::last_os_error()).context("初始化 ConPTY 属性列表失败");
        }
        let attr_list = Self {
            _storage: storage,
            ptr: list_ptr,
        };
        // SAFETY: Per Win32 ConPTY spec, lpValue for PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE
        // is the HPCON handle value itself cast to a pointer (not a pointer to HPCON).
        let updated = unsafe {
            UpdateProcThreadAttribute(
                attr_list.ptr,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc as *const c_void,
                size_of::<HPCON>(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if updated == 0 {
            return Err(io::Error::last_os_error()).context("绑定 ConPTY 到启动属性失败");
        }
        Ok(attr_list)
    }
}

impl Drop for ProcThreadAttrList {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was initialized by InitializeProcThreadAttributeList
        // and `_storage` outlives this `Drop::drop` body.
        unsafe { DeleteProcThreadAttributeList(self.ptr) };
    }
}

fn create_pipe() -> Result<(OwnedHandle, OwnedHandle)> {
    let mut read_raw: HANDLE = INVALID_HANDLE_VALUE;
    let mut write_raw: HANDLE = INVALID_HANDLE_VALUE;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: 0,
    };
    // SAFETY: Output pointers are valid and non-null.
    let ok = unsafe { CreatePipe(&mut read_raw, &mut write_raw, &attrs, 0) };
    if ok == 0 {
        return Err(io::Error::last_os_error()).context("创建终端管道失败");
    }
    // SAFETY: Both handles were freshly created by CreatePipe.
    unsafe {
        Ok((
            OwnedHandle::from_raw_handle(read_raw),
            OwnedHandle::from_raw_handle(write_raw),
        ))
    }
}

fn create_kill_on_close_job() -> Result<OwnedHandle> {
    // SAFETY: Creating an anonymous Job Object and configuring KILL_ON_JOB_CLOSE.
    unsafe {
        let raw = CreateJobObjectW(ptr::null(), ptr::null());
        if raw.is_null() {
            return Err(io::Error::last_os_error()).context("创建终端作业对象失败");
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast::<c_void>(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 {
            return Err(io::Error::last_os_error()).context("配置终端作业对象失败");
        }
        Ok(job)
    }
}

fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..backslashes * 2 + 1 {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

fn build_windows_command_line(spec: &ShellSpec) -> Vec<u16> {
    let mut line = quote_windows_arg(&spec.program);
    for arg in &spec.args {
        line.push(' ');
        line.push_str(&quote_windows_arg(arg));
    }
    line.encode_utf16().chain(std::iter::once(0)).collect()
}

fn build_windows_env_block() -> Vec<u16> {
    let mut entries: Vec<(String, OsString)> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let key = k.to_string_lossy().into_owned();
            if key.eq_ignore_ascii_case("TERM") || key.eq_ignore_ascii_case("COLORTERM") {
                None
            } else {
                Some((key, v))
            }
        })
        .collect();
    entries.push(("TERM".to_owned(), OsString::from("xterm-256color")));
    entries.push(("COLORTERM".to_owned(), OsString::from("truecolor")));
    entries.sort_by(|a, b| {
        a.0.to_uppercase()
            .encode_utf16()
            .cmp(b.0.to_uppercase().encode_utf16())
    });
    let mut block = Vec::new();
    for (k, v) in entries {
        block.extend(k.encode_utf16());
        block.push(b'=' as u16);
        block.extend(v.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

struct WindowsPty {
    hpc: Arc<Mutex<Option<PseudoConsole>>>,
    job: Arc<Mutex<Option<OwnedHandle>>>,
    writer: Mutex<Option<File>>,
    last_size: Mutex<(u16, u16)>,
    resize_lock: Mutex<()>,
}

impl WindowsPty {
    fn resize_once(&self, cols: u16, rows: u16) -> Result<()> {
        let guard = self.hpc.lock().expect("conpty lock poisoned");
        let Some(pc) = guard.as_ref() else {
            return Ok(());
        };
        let coord = COORD {
            X: cols as i16,
            Y: rows as i16,
        };
        // SAFETY: `pc.0` is a live HPCON protected by `self.hpc`.
        let hr = unsafe { ResizePseudoConsole(pc.0, coord) };
        ensure!(
            hr >= 0,
            "调整 ConPTY 尺寸失败 (HRESULT=0x{:08x})",
            hr as u32
        );
        Ok(())
    }
}

impl PtyHandle for WindowsPty {
    fn write(&self, data: &[u8]) -> Result<()> {
        let mut guard = self.writer.lock().expect("pty writer lock poisoned");
        let Some(file) = guard.as_mut() else {
            anyhow::bail!("终端会话已退出");
        };
        file.write_all(data).context("写入终端输入失败")
    }

    fn resize(&self, cols: u16, rows: u16, mode: ResizeMode) -> Result<()> {
        let _serial = self.resize_lock.lock().expect("pty resize lock poisoned");
        let prev = *self.last_size.lock().expect("pty size lock poisoned");
        if matches!(mode, ResizeMode::ForceRedraw) && prev == (cols, rows) {
            let alt_cols = if cols > MIN_COLS { cols - 1 } else { cols + 1 };
            self.resize_once(alt_cols, rows)?;
            thread::sleep(CONPTY_REDRAW_PAUSE);
        }
        self.resize_once(cols, rows)?;
        *self.last_size.lock().expect("pty size lock poisoned") = (cols, rows);
        Ok(())
    }

    fn kill(&self) {
        self.writer.lock().expect("pty writer lock poisoned").take();
        self.job.lock().expect("pty job lock poisoned").take();
        let pc = self.hpc.lock().expect("conpty lock poisoned").take();
        drop(pc);
    }
}

pub(super) fn spawn_pty(spec: &ShellSpec, cwd: &Path, cols: u16, rows: u16) -> Result<SpawnedPty> {
    let (pty_in_read, pty_in_write) = create_pipe()?;
    let (pty_out_read, pty_out_write) = create_pipe()?;

    let mut hpc_raw: HPCON = 0;
    let size = COORD {
        X: cols as i16,
        Y: rows as i16,
    };
    // SAFETY: Pipe handles are valid; dwFlags=0 avoids cursor-position handshake stalls.
    let hr = unsafe {
        CreatePseudoConsole(
            size,
            pty_in_read.as_raw_handle(),
            pty_out_write.as_raw_handle(),
            0,
            &mut hpc_raw,
        )
    };
    ensure!(
        hr >= 0 && hpc_raw != 0,
        "创建 ConPTY 失败 (HRESULT=0x{:08x})",
        hr as u32
    );
    let pseudo_console = PseudoConsole(hpc_raw);

    let job = create_kill_on_close_job()?;
    let attr_list = ProcThreadAttrList::with_pseudo_console(pseudo_console.0)?;

    let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = attr_list.ptr;

    let mut cmdline = build_windows_command_line(spec);
    let env_block = build_windows_env_block();
    let cwd_wide: Vec<u16> = cwd
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut proc_info: PROCESS_INFORMATION = unsafe { zeroed() };
    // SAFETY: All pointers remain valid across CreateProcessW; startup.StartupInfo.cb
    // is set to size_of::<STARTUPINFOEXW>() with EXTENDED_STARTUPINFO_PRESENT.
    let created = unsafe {
        CreateProcessW(
            ptr::null(),
            cmdline.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
            env_block.as_ptr().cast::<c_void>(),
            cwd_wide.as_ptr(),
            std::ptr::from_ref(&startup).cast(),
            &mut proc_info,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("启动终端 Shell 失败: {}", spec.program));
    }

    // SAFETY: Process and thread handles were created by CreateProcessW.
    let (process_handle, thread_handle) = unsafe {
        (
            OwnedHandle::from_raw_handle(proc_info.hProcess),
            OwnedHandle::from_raw_handle(proc_info.hThread),
        )
    };

    // Attach the suspended process to the kill-on-close Job Object before resuming it.
    // SAFETY: Both handles are live.
    let assigned =
        unsafe { AssignProcessToJobObject(job.as_raw_handle(), process_handle.as_raw_handle()) };
    if assigned == 0 {
        let err = io::Error::last_os_error();
        // SAFETY: Best-effort cleanup of the suspended process.
        unsafe { TerminateProcess(process_handle.as_raw_handle(), 1) };
        return Err(err).context("将终端进程加入作业对象失败");
    }
    // SAFETY: Thread handle is live and suspended.
    let resumed = unsafe { ResumeThread(thread_handle.as_raw_handle()) };
    if resumed == u32::MAX {
        let err = io::Error::last_os_error();
        // SAFETY: Best-effort cleanup if resume fails.
        unsafe { TerminateProcess(process_handle.as_raw_handle(), 1) };
        return Err(err).context("恢复终端主线程失败");
    }

    // Drop startup metadata and ConPTY-side pipe ends so reading `pty_out_read` reaches EOF.
    drop(thread_handle);
    drop(attr_list);
    drop(pty_in_read);
    drop(pty_out_write);

    let hpc = Arc::new(Mutex::new(Some(pseudo_console)));
    let job = Arc::new(Mutex::new(Some(job)));
    let writer_file = File::from(pty_in_write);
    let mut reader_file = File::from(pty_out_read);

    let (output_tx, output_rx) = mpsc::sync_channel::<Vec<u8>>(READER_CHANNEL_CAPACITY);
    let (exit_tx, exit_rx) = mpsc::sync_channel::<Option<i32>>(1);

    // Reader drains ConPTY output until EOF even if receiver dropped, preventing ClosePseudoConsole deadlock.
    thread::Builder::new()
        .name("pty-win-reader".into())
        .spawn(move || {
            let mut buf = vec![0u8; READ_CHUNK_BYTES];
            loop {
                match reader_file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let _ = output_tx.send(buf[..n].to_vec());
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
        .context("启动 ConPTY 读取线程失败")?;

    let waiter_hpc = hpc.clone();
    let waiter_job = job.clone();
    thread::Builder::new()
        .name("pty-win-waiter".into())
        .spawn(move || {
            // SAFETY: `process_handle` is owned by this thread for the duration of the wait.
            unsafe {
                WaitForSingleObject(process_handle.as_raw_handle(), INFINITE);
            }
            let mut raw_code = 0u32;
            // SAFETY: `process_handle` has signaled exit.
            let exit_code = unsafe {
                (GetExitCodeProcess(process_handle.as_raw_handle(), &mut raw_code) != 0)
                    .then_some(raw_code as i32)
            };
            let _ = exit_tx.send(exit_code);
            waiter_job.lock().expect("pty job lock poisoned").take();
            let pc = waiter_hpc.lock().expect("conpty lock poisoned").take();
            drop(pc);
        })
        .context("启动 ConPTY 进程监听线程失败")?;

    let handle = Arc::new(WindowsPty {
        hpc,
        job,
        writer: Mutex::new(Some(writer_file)),
        last_size: Mutex::new((cols, rows)),
        resize_lock: Mutex::new(()),
    });

    Ok(SpawnedPty {
        handle,
        shell_display: spec.program.clone(),
        output_rx,
        exit_rx,
    })
}
