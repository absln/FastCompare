use std::fs;
use std::path::PathBuf;

use fc_core::hexdiff::{self, ROW_BYTES};
use tempfile::tempdir;

fn write(name: &str, bytes: &[u8]) -> PathBuf {
    let dir = tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, bytes).unwrap();
    std::mem::forget(dir);
    path
}

fn pair(a: &[u8], b: &[u8]) -> (PathBuf, PathBuf) {
    (write("a.bin", a), write("b.bin", b))
}

#[test]
fn identical_files_have_no_differences() {
    let data = vec![0x5Au8; 4096];
    let (left, right) = pair(&data, &data);
    let summary = hexdiff::summary(&left, &right).unwrap();
    assert!(summary.identical);
    assert_eq!(summary.diff_bytes, 0);
    assert_eq!(summary.diff_rows, 0);
    assert_eq!(summary.first_diff_offset, None);
    assert_eq!(summary.total_rows, 4096 / ROW_BYTES);

    let rows = hexdiff::rows(&left, &right, 0, 3).unwrap();
    assert!(rows.iter().all(|row| row.left.iter().all(|c| !c.diff)));
    assert!(rows.iter().all(|row| row.right.iter().all(|c| !c.diff)));
}

#[test]
fn one_byte_marks_its_row_and_cell_only() {
    let mut b = vec![0u8; 64];
    b[0x21] = 0xFF; // row 2, offset 33
    let (left, right) = pair(&[0u8; 64], &b);
    let summary = hexdiff::summary(&left, &right).unwrap();
    assert_eq!(summary.first_diff_offset, Some(0x21));
    assert_eq!(summary.first_diff_row, Some(2));
    assert_eq!(summary.diff_bytes, 1);
    assert_eq!(summary.diff_rows, 1);

    let rows = hexdiff::rows(&left, &right, 2, 1).unwrap();
    assert_eq!(rows[0].offset, 32);
    assert_eq!(rows[0].left[1].byte, Some(0));
    assert!(rows[0].left[1].diff);
    assert!(rows[0].right[1].diff);
    assert_eq!(rows[0].right[1].byte, Some(0xFF));
    assert!(!rows[0].left[0].diff);
}

#[test]
fn shorter_left_wins_is_marked_as_a_hole() {
    let short = vec![1u8; 40]; // two full rows plus eight bytes
    let long = vec![1u8; 44];
    let (left, right) = pair(&short, &long);
    let summary = hexdiff::summary(&left, &right).unwrap();
    assert_eq!(summary.diff_bytes, 4);
    assert_eq!(summary.first_diff_row, Some(2));
    assert_eq!(summary.total_rows, 3);

    let row = &hexdiff::rows(&left, &right, 2, 1).unwrap()[0];
    assert_eq!(row.left.len(), 12);
    assert_eq!(row.right.len(), 12);
    for cell in 0..8 {
        assert!(row.left[cell].byte.is_some());
        assert!(!row.left[cell].diff);
    }
    for cell in 8..12 {
        assert_eq!(row.left[cell].byte, None);
        assert!(row.left[cell].diff, "a missing left byte must be a hole");
        assert_eq!(row.right[cell].byte, Some(1));
        assert!(row.right[cell].diff);
    }
}

#[test]
fn window_reads_only_the_requested_rows() {
    let data = (0..200u8).collect::<Vec<_>>();
    let (left, right) = pair(&data, &data);
    let rows = hexdiff::rows(&left, &right, 5, 2).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].index, 5);
    assert_eq!(rows[0].offset, 5 * ROW_BYTES as u64);
    assert_eq!(rows[1].index, 6);
    assert_eq!(rows[1].left[0].byte, Some(6 * ROW_BYTES as u8));

    // Past the end there is nothing to read.
    assert!(hexdiff::rows(&left, &right, 1000, 4).unwrap().is_empty());
}

#[test]
fn jump_scans_forward_and_backward_across_chunks() {
    let size = 200 * 1024;
    let a = vec![7u8; size];
    let mut b = vec![7u8; size];
    b[10 * ROW_BYTES] = 9;
    b[9000 * ROW_BYTES + 3] = 9; // well past the 64 KiB scan chunk
    let (left, right) = pair(&a, &b);

    assert_eq!(hexdiff::jump(&left, &right, 0, true).unwrap(), Some(10));
    assert_eq!(hexdiff::jump(&left, &right, 10, true).unwrap(), Some(9000));
    assert_eq!(hexdiff::jump(&left, &right, 9000, true).unwrap(), None);
    assert_eq!(hexdiff::jump(&left, &right, 9001, true).unwrap(), None);

    assert_eq!(
        hexdiff::jump(&left, &right, 9001, false).unwrap(),
        Some(9000)
    );
    assert_eq!(hexdiff::jump(&left, &right, 9000, false).unwrap(), Some(10));
    assert_eq!(hexdiff::jump(&left, &right, 10, false).unwrap(), None);
    assert_eq!(hexdiff::jump(&left, &right, 0, false).unwrap(), None);
}

#[test]
fn jump_finds_a_difference_on_each_side_of_a_chunk_boundary() {
    let size = 200 * 1024;
    let a = vec![7u8; size];
    let mut b = vec![7u8; size];
    b[4096 * ROW_BYTES] = 9; // exactly the 64 KiB boundary
    let (left, right) = pair(&a, &b);

    assert_eq!(
        hexdiff::jump(&left, &right, 4095, true).unwrap(),
        Some(4096)
    );
    assert_eq!(
        hexdiff::jump(&left, &right, 4097, false).unwrap(),
        Some(4096)
    );
}

#[test]
fn diff_runs_merge_consecutive_rows() {
    let mut b = vec![3u8; ROW_BYTES * 20];
    for row in 1..4 {
        b[row * ROW_BYTES] = 4;
    }
    b[10 * ROW_BYTES] = 5;
    b[11 * ROW_BYTES] = 5;
    let (left, right) = pair(&vec![3u8; ROW_BYTES * 20], &b);

    let runs = hexdiff::diff_runs(&left, &right, 1000).unwrap();
    assert_eq!(runs.runs, vec![(1, 4), (10, 12)]);
    assert!(!runs.truncated);

    let capped = hexdiff::diff_runs(&left, &right, 1).unwrap();
    assert_eq!(capped.runs, vec![(1, 4)]);
    assert!(capped.truncated);
}

#[test]
fn empty_pair_is_identical() {
    let (left, right) = pair(&[], &[]);
    let summary = hexdiff::summary(&left, &right).unwrap();
    assert!(summary.identical);
    assert_eq!(summary.total_rows, 0);
    assert!(hexdiff::rows(&left, &right, 0, 10).unwrap().is_empty());
    assert_eq!(hexdiff::jump(&left, &right, 0, true).unwrap(), None);
}

#[test]
fn summary_agrees_with_binary_compare() {
    let a = b"hello hex world".to_vec();
    let mut b = a.clone();
    b[3] = b'X';
    let (left, right) = pair(&a, &b);
    let hex = hexdiff::summary(&left, &right).unwrap();
    let bin = fc_core::binary::compare(&left, &right).unwrap();
    assert_eq!(hex.diff_bytes, bin.diff_bytes);
    assert_eq!(hex.first_diff_offset, bin.first_diff);
    assert_eq!(hex.identical, bin.identical);
    assert_eq!(hex.left_size, bin.left_size as u64);
}

#[test]
fn tail_beyond_the_last_full_row() {
    let a = vec![0u8; ROW_BYTES * 2 + 3];
    let mut b = a.clone();
    b[ROW_BYTES * 2 + 1] = 1;
    let (left, right) = pair(&a, &b);
    let summary = hexdiff::summary(&left, &right).unwrap();
    assert_eq!(summary.total_rows, 3);
    assert_eq!(summary.first_diff_row, Some(2));

    let row = &hexdiff::rows(&left, &right, 2, 1).unwrap()[0];
    assert_eq!(row.left.len(), 3);
    assert!(row.left[1].diff);
    assert!(!row.left[2].diff);
}
