use super::*;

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
