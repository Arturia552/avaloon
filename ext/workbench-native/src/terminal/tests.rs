use super::*;

#[test]
fn utf8_stream_decoder_handles_multibyte_splits_and_invalid_bytes() {
    let mut decoder = Utf8StreamDecoder::default();
    let sample = "hi é 中 🚀 ok";
    let bytes = sample.as_bytes();
    let mut out = String::new();
    for chunk in bytes.chunks(1) {
        out.push_str(&decoder.push(chunk));
    }
    assert_eq!(out, sample);
    assert_eq!(decoder.finish(), "");

    let mut d2 = Utf8StreamDecoder::default();
    let mut mixed = vec![0xFF, b'A', 0xE4, 0xB8];
    assert_eq!(d2.push(&mixed), "\u{FFFD}A");
    mixed.clear();
    mixed.extend_from_slice(&[0xAD, 0xF0, 0x9F]);
    assert_eq!(d2.push(&mixed), "中");
    assert_eq!(d2.push(&[0x9A, 0x80, 0xE4]), "🚀");
    assert_eq!(d2.finish(), "\u{FFFD}");
}

#[test]
fn ring_buffer_incremental_resume_and_safe_overflow_replay() {
    assert_eq!(RING_BUFFER_CAPACITY, 512 * 1024);

    let mut ring = OutputRingBuffer::with_capacity(32);
    let (s1, e1) = ring.push_str("hello ");
    assert_eq!((s1, e1), (0, 6));
    let (s2, e2) = ring.push_str("世界\n");
    assert_eq!((s2, e2), (6, 13));

    let delta = ring.snapshot_for_attach(true, Some(6));
    assert!(!delta.reset);
    assert_eq!(delta.start_offset, 6);
    assert_eq!(delta.cursor, 13);
    assert_eq!(delta.data, "世界\n");
    assert_eq!(delta.start_offset + delta.data.len() as u64, delta.cursor);

    let at_end = ring.snapshot_for_attach(true, Some(13));
    assert!(!at_end.reset);
    assert_eq!(at_end.data, "");
    assert_eq!(at_end.start_offset, 13);

    let gen_mismatch = ring.snapshot_for_attach(false, Some(6));
    assert!(gen_mismatch.reset);
    assert_eq!(gen_mismatch.start_offset, 0);
    assert_eq!(gen_mismatch.data, "hello 世界\n");

    // Overflow right across an ANSI CSI sequence and a multi-byte UTF-8 character.
    let mut mid_csi = OutputRingBuffer::with_capacity(16);
    mid_csi.push_str("aaaa\x1b[31m中red\nline-ok\n");
    let overflow_csi = mid_csi.snapshot_for_attach(true, Some(0));
    assert!(overflow_csi.reset);
    assert_eq!(overflow_csi.data, "line-ok\n");
    assert_eq!(
        overflow_csi.start_offset + overflow_csi.data.len() as u64,
        overflow_csi.cursor
    );

    let mut mid_utf8_line = OutputRingBuffer::with_capacity(14);
    mid_utf8_line.push_str("aaaa\x1b[31m中red\nline-ok\n");
    let overflow_utf8_line = mid_utf8_line.snapshot_for_attach(true, Some(0));
    assert!(overflow_utf8_line.reset);
    assert_eq!(overflow_utf8_line.data, "line-ok\n");
    assert_eq!(
        overflow_utf8_line.start_offset + overflow_utf8_line.data.len() as u64,
        overflow_utf8_line.cursor
    );

    // Overflow without newlines lands inside a 3-byte UTF-8 char; trims to valid char boundary.
    let mut utf8_ring = OutputRingBuffer::with_capacity(8);
    utf8_ring.push_str("abc中文字");
    let safe_utf8 = utf8_ring.snapshot_for_attach(true, Some(0));
    assert!(safe_utf8.reset);
    assert_eq!(safe_utf8.data, "文字");
    assert_eq!(
        safe_utf8.start_offset + safe_utf8.data.len() as u64,
        safe_utf8.cursor
    );

    // Overflow evicting cleanly at a newline preserves the complete line that follows.
    let mut exact_nl = OutputRingBuffer::with_capacity(6);
    exact_nl.push_str("line1\nline2\n");
    let exact = exact_nl.snapshot_for_attach(true, Some(0));
    assert!(exact.reset);
    assert_eq!(exact.data, "line2\n");
    assert_eq!(exact.start_offset, 6);
    assert_eq!(exact.cursor, 12);
}

#[cfg(unix)]
fn wait_for_pty_output(pty: &SpawnedPty, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "expected output from the job");
        if !pty.output_rx.recv_timeout(remaining)?.is_empty() {
            return Ok(());
        }
    }
}

#[cfg(unix)]
#[test]
fn unix_pty_reaps_shell_and_stops_streaming_foreground_job() -> Result<()> {
    use std::io::{BufRead, BufReader, ErrorKind, Read};
    use std::os::unix::fs::OpenOptionsExt;

    for disconnect_output in [false, true] {
        let dir = tempfile::tempdir()?;
        let fifo = dir.path().join("alive");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()?
                .success()
        );
        let mut witness = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fifo)?;
        let script = r#"sh -c '
                trap "" HUP
                exec 3>alive
                echo "$PPID $$" >&3
                while [ -p alive ]; do printf x; done
            '; exec sleep 2"#;
        let shell = ShellSpec {
            program: "/bin/sh".into(),
            args: vec!["-m".into(), "-c".into(), script.into()],
        };
        let pty = platform::spawn_pty(&shell, dir.path(), 80, 24)?;
        let timeout = Duration::from_secs(5);
        wait_for_pty_output(&pty, timeout)?;
        let mut ids = String::new();
        BufReader::new(&witness).read_line(&mut ids)?;
        let (shell, job) = ids.trim().split_once(' ').context("missing job identity")?;
        let shell = shell.parse::<libc::pid_t>()?;
        let job = job.parse::<libc::pid_t>()?;
        assert_ne!(shell, job);
        // SAFETY: Both calls query the process IDs reported by the foreground job.
        unsafe {
            assert_eq!(libc::getpgid(job), job);
            assert_eq!(libc::getsid(job), shell);
        }

        if disconnect_output {
            drop(pty.output_rx);
        } else {
            pty.handle.kill();
        }
        assert_eq!(
            pty.exit_rx.recv_timeout(timeout)?,
            Some(128 + libc::SIGKILL)
        );
        assert_eq!(
            pty.exit_rx.recv_timeout(timeout),
            Err(RecvTimeoutError::Disconnected)
        );
        // SAFETY: Signal zero only probes whether the shell PID still exists.
        assert_eq!(unsafe { libc::kill(shell, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );

        // EOF proves the job released its fd even on hosts that delay reaping orphans.
        let deadline = Instant::now() + timeout;
        loop {
            match witness.read(&mut [0]) {
                Ok(0) => break,
                Err(err) if err.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                result => panic!("foreground job kept its FIFO open: {result:?}"),
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn unix_pty_reader_finishes_when_descendant_keeps_writing_after_shell_exit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("run"), [])?;
    let shell = ShellSpec {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            r#"(trap "" HUP; while [ -f run ]; do printf x; done) & read answer; exit 7"#.into(),
        ],
    };
    let pty = platform::spawn_pty(&shell, dir.path(), 80, 24)?;
    let timeout = Duration::from_secs(5);
    wait_for_pty_output(&pty, timeout)?;
    pty.handle.write(b"exit\n")?;
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "reader kept forwarding output");
        match pty.output_rx.recv_timeout(remaining) {
            Ok(_) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
            Err(err) => return Err(err.into()),
        }
    }
    assert_eq!(pty.exit_rx.recv_timeout(timeout)?, Some(7));
    Ok(())
}
