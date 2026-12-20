//! The streaming path must agree with the mapped path, hunk for hunk, on
//! everything it claims to handle.

use std::io::Write;
use std::path::Path;

use fc_core::TextFile;
use fc_core::diff::{DiffOptions, WsPolicy, diff_files};
use fc_core::streamdiff::{LineReader, Pair, Probe, Scan, diff_scans, probe};

fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(bytes).unwrap();
    path
}

fn scan_of(path: &Path, opts: &DiffOptions) -> Box<Scan> {
    match probe(path, opts).unwrap() {
        fc_core::streamdiff::Probe::Ready(scan) => scan,
        _ => panic!("expected a streaming scan for {}", path.display()),
    }
}

fn mapped(path: &Path) -> TextFile {
    TextFile::open(path).unwrap()
}

fn assert_same(left: &Path, right: &Path, opts: &DiffOptions) {
    let mapped_diff = diff_files(&mapped(left), &mapped(right), opts);
    let streamed = diff_scans(&scan_of(left, opts), &scan_of(right, opts));
    assert_eq!(mapped_diff.stats, streamed.stats, "stats differ");
    assert_eq!(
        mapped_diff.left_lines, streamed.left_lines,
        "left line count differs"
    );
    assert_eq!(
        mapped_diff.right_lines, streamed.right_lines,
        "right line count differs"
    );
    assert_eq!(mapped_diff.hunks.len(), streamed.hunks.len(), "hunk count");
    for (a, b) in mapped_diff.hunks.iter().zip(streamed.hunks.iter()) {
        assert_eq!(a.tag, b.tag);
        assert_eq!(
            (a.left_start, a.left_len, a.right_start, a.right_len),
            (b.left_start, b.left_len, b.right_start, b.right_len)
        );
    }
}

#[test]
fn matches_the_mapped_path_with_inline_and_line_changes() {
    // Self-contained fixtures: a few modified lines, an inserted line, and
    // multibyte text — the shapes that exercise both comparison pipelines.
    let dir = tempfile::tempdir().unwrap();
    let left = write(
        dir.path(),
        "left.txt",
        b"alpha\nbeta\n// \xe4\xb8\xad\xe6\x96\x87\ngamma\ndelta\n",
    );
    let right = write(
        dir.path(),
        "right.txt",
        b"alpha\nBETA\n// \xe4\xb8\xad\xe6\x96\x87\ngamma\ninserted\ndelta\n",
    );
    let plain = DiffOptions::default();
    assert_same(&left, &right, &plain);
    assert_same(&left, &left, &plain);
}

#[test]
fn whitespace_options_go_through_the_mapped_path() {
    let dir = tempfile::tempdir().unwrap();
    let left = write(
        dir.path(),
        "left.txt",
        b"alpha\n  beta  \ngamma\t\n\ndelta\n",
    );
    let right = write(dir.path(), "right.txt", b"alpha\nbeta\t\n gamma\n\ndelta\n");

    // 流式扫描只留归一化后的哈希，认不出「只差空白」的次要差异，因此开归一化
    // 选项时主动退回映射路径：两条路必须给出同一份段。
    for ws in [WsPolicy::Trailing, WsPolicy::All] {
        let opts = DiffOptions {
            ws,
            ..DiffOptions::default()
        };
        assert!(
            matches!(probe(&left, &opts).unwrap(), Probe::Fallback),
            "{ws:?} 应当退回映射路径"
        );
    }
    let all = DiffOptions {
        ws: WsPolicy::All,
        ..DiffOptions::default()
    };
    let mapped = diff_files(&mapped(&left), &mapped(&right), &all);
    assert_eq!(mapped.stats.added, 0, "忽略全部空白后不该算新增");
    assert_eq!(mapped.stats.removed, 0, "忽略全部空白后不该算删除");
    assert!(mapped.stats.minor > 0, "只差空白的行要记成次要差异");

    let plain = DiffOptions::default();
    assert_same(&left, &right, &plain);
}

#[test]
fn crlf_and_lf_files_compare_equal() {
    let dir = tempfile::tempdir().unwrap();
    let left = write(dir.path(), "left.txt", b"one\ntwo\nthree\n");
    let right = write(dir.path(), "right.txt", b"one\r\ntwo\r\nthree\r\n");

    let opts = DiffOptions::default();
    let streamed = diff_scans(&scan_of(&left, &opts), &scan_of(&right, &opts));
    assert!(streamed.identical());
    assert_same(&left, &right, &opts);
}

#[test]
fn bom_is_skipped_on_the_first_line() {
    let dir = tempfile::tempdir().unwrap();
    let left = write(dir.path(), "left.txt", b"\xEF\xBB\xBFalpha\nbeta\n");
    let right = write(dir.path(), "right.txt", b"alpha\nbeta\n");

    let opts = DiffOptions::default();
    let streamed = diff_scans(&scan_of(&left, &opts), &scan_of(&right, &opts));
    assert!(streamed.identical());
    assert_eq!(scan_of(&left, &opts).info().encoding, "UTF-8 (BOM)");

    // Reading line 0 back must not hand the caller the BOM bytes.
    let mut reader = LineReader::new(&scan_of(&left, &opts)).unwrap();
    assert_eq!(reader.line(0).unwrap(), "alpha");
}

#[test]
fn line_reader_walks_backwards_and_forwards() {
    let dir = tempfile::tempdir().unwrap();
    let mut text = String::new();
    for index in 0..(fc_core::streamdiff::CHECK_EVERY * 3 + 5) {
        text.push_str(&format!("line {index}\n"));
    }
    let path = write(dir.path(), "long.txt", text.as_bytes());

    let opts = DiffOptions::default();
    let scan = scan_of(&path, &opts);
    assert_eq!(scan.lines(), fc_core::streamdiff::CHECK_EVERY * 3 + 5);

    let mut reader = LineReader::new(&scan).unwrap();
    // Out of order on purpose: later line first, then back over a checkpoint.
    assert_eq!(reader.line(12_000).unwrap(), "line 12000");
    assert_eq!(reader.line(12).unwrap(), "line 12");
    assert_eq!(reader.line(4_096).unwrap(), "line 4096");
    assert_eq!(reader.line(0).unwrap(), "line 0");
}

#[test]
fn missing_final_newline_still_counts_the_last_line() {
    let dir = tempfile::tempdir().unwrap();
    let left = write(dir.path(), "left.txt", b"one\ntwo");
    let right = write(dir.path(), "right.txt", b"one\ntwo\nthree");

    let opts = DiffOptions::default();
    assert_same(&left, &right, &opts);
    assert_eq!(scan_of(&left, &opts).lines(), 2);
    assert_eq!(scan_of(&right, &opts).lines(), 3);
}

#[test]
fn repeated_lines_are_compared_by_content_not_position() {
    let dir = tempfile::tempdir().unwrap();
    let mut left = String::new();
    for _ in 0..200 {
        left.push_str("same log line\n");
    }
    let right = left.replacen("same log line\n", "same log line\nchanged\n", 1);

    let dir_path = dir.path().to_path_buf();
    let l = write(&dir_path, "left.txt", left.as_bytes());
    let r = write(&dir_path, "right.txt", right.as_bytes());

    let opts = DiffOptions::default();
    let streamed = diff_scans(&scan_of(&l, &opts), &scan_of(&r, &opts));
    // One line slipped into a wall of identical lines: one insertion, no
    // replacement and nothing deleted.
    assert_eq!(streamed.stats.hunks, 1);
    assert_eq!(streamed.stats.changed, 0);
    assert_eq!(streamed.stats.added, 1);
    assert_eq!(streamed.stats.removed, 0);
    assert_same(&l, &r, &opts);
}

#[test]
fn binary_files_are_probed_as_binary() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "blob.bin", b"\x00\x01\x02PNG-ish");
    match probe(&path, &DiffOptions::default()).unwrap() {
        fc_core::streamdiff::Probe::Binary => {}
        other => panic!(
            "expected Binary, got {}",
            match other {
                fc_core::streamdiff::Probe::Ready(_) => "ready",
                fc_core::streamdiff::Probe::Fallback => "fallback",
                fc_core::streamdiff::Probe::Binary => "binary",
            }
        ),
    }
}

#[test]
fn case_insensitive_comparisons_fall_back_to_the_mapped_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "left.txt", b"Alpha\n");
    let opts = DiffOptions {
        ignore_case: true,
        ..DiffOptions::default()
    };
    match probe(&path, &opts).unwrap() {
        fc_core::streamdiff::Probe::Fallback => {}
        _ => panic!("ignore_case must fall back, its folding is Unicode-aware"),
    }
}

#[test]
fn pair_probe_reports_binary_and_fallback_together() {
    let dir = tempfile::tempdir().unwrap();
    let text = write(dir.path(), "a.txt", b"one\n");
    let blob = write(dir.path(), "b.bin", b"\x00\x01");
    match fc_core::streamdiff::probe_pair(&text, &blob, &DiffOptions::default()).unwrap() {
        Pair::Binary => {}
        _ => panic!("a binary side must win"),
    }
}

/// A diff result built from hashes must never claim a false equal: the
/// repeated-line case above would show it if prefix/suffix trimming looked at
/// hashes only. This guards the equal-hunk shape for an empty pair too.
#[test]
fn two_empty_files_are_identical() {
    let dir = tempfile::tempdir().unwrap();
    let left = write(dir.path(), "left.txt", b"");
    let right = write(dir.path(), "right.txt", b"");

    let opts = DiffOptions::default();
    let streamed = diff_scans(&scan_of(&left, &opts), &scan_of(&right, &opts));
    assert!(streamed.identical());
    assert_eq!(streamed.hunks.len(), 0);
    assert_eq!(streamed.left_lines, 0);
}
