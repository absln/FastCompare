use std::fs;

use fc_core::diff::{DiffOptions, Tag, WsPolicy, diff_slices};
use fc_core::{Error, TextFile};
use tempfile::tempdir;

fn write(name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let dir = tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, bytes).unwrap();
    // Keep the directory alive for the caller by leaking the temp dir; tests are short lived.
    std::mem::forget(dir);
    path
}

#[test]
fn identical_slices_have_no_hunks() {
    let diff = diff_slices(&["a", "b", "c"], &["a", "b", "c"], &DiffOptions::default());
    assert_eq!(diff.stats.hunks, 0);
    assert!(diff.identical());
}

#[test]
fn detect_insert_and_delete() {
    let diff = diff_slices(&["a", "b", "c"], &["a", "c"], &DiffOptions::default());
    assert_eq!(diff.stats.hunks, 1);
    assert_eq!(diff.stats.removed, 1);
    assert_eq!(diff.stats.added, 0);
    assert_eq!(diff.hunks.iter().filter(|h| h.tag != Tag::Equal).count(), 1);
}

#[test]
fn whitespace_policies() {
    let left = ["let x = 1;", "let y = 2;"];
    let right = ["let x = 1;   ", "let y = 2;"];

    let strict = diff_slices(&left, &right, &DiffOptions::default());
    assert_eq!(strict.stats.hunks, 1);

    let trailing = diff_slices(
        &left,
        &right,
        &DiffOptions {
            ws: WsPolicy::Trailing,
            ..Default::default()
        },
    );
    assert_eq!(trailing.stats.hunks, 1, "只差尾空白的行算一处次要差异");
    assert_eq!(trailing.stats.minor, 1);
    assert_eq!(trailing.stats.added, 0);
    assert!(trailing.hunks.iter().any(|h| h.tag == Tag::Minor));
}

#[test]
fn minor_differences_are_tagged_not_dropped() {
    let left = ["code", "  indented"];
    let right = ["code", "indented"];
    let diff = diff_slices(
        &left,
        &right,
        &DiffOptions {
            ws: WsPolicy::All,
            ..Default::default()
        },
    );
    assert_eq!(diff.stats.minor, 1);
    assert_eq!(diff.stats.added, 0);
    assert_eq!(diff.stats.removed, 0);
    assert_eq!(
        diff.hunks.iter().filter(|h| h.tag == Tag::Minor).count(),
        1,
        "次要差异单独成段，界面才能用浅色画"
    );
    assert!(
        diff.hunks
            .iter()
            .any(|h| h.tag == Tag::Equal && h.left_len == 1),
        "原文一样的行仍然要留在相同段里"
    );
}

#[test]
fn ignore_case_option() {
    let left = ["Hello"];
    let right = ["hello"];
    assert_eq!(
        diff_slices(&left, &right, &DiffOptions::default())
            .stats
            .hunks,
        1
    );
    let ignored = diff_slices(
        &left,
        &right,
        &DiffOptions {
            ignore_case: true,
            ..Default::default()
        },
    );
    assert_eq!(ignored.stats.minor, 1, "只差大小写的行是次要差异");
    assert_eq!(ignored.stats.added, 0);
    assert_eq!(ignored.stats.removed, 0);
}

#[test]
fn ignore_line_rules_make_matching_lines_equal() {
    use std::sync::Arc;
    let left = ["header", "-- 生成时间 1", "body", "id=41"];
    let right = ["header", "-- 生成时间 2", "body", "id=42"];
    assert_eq!(
        diff_slices(&left, &right, &DiffOptions::default())
            .stats
            .hunks,
        2
    );
    let rules = Arc::new(fc_core::LineMatcher::parse("-- *\nre:^id=\\d+$").unwrap());
    let quiet = diff_slices(
        &left,
        &right,
        &DiffOptions {
            ignore_lines: Some(rules),
            ..Default::default()
        },
    );
    assert_eq!(quiet.stats.hunks, 0, "命中行规则的行不算差异");
    assert_eq!(quiet.stats.added + quiet.stats.removed, 0);
}

#[test]
fn ignore_line_rules_leave_unmatched_lines_alone() {
    use std::sync::Arc;
    let left = ["keep", "-- 旧"];
    let right = ["keep", "changed"];
    let rules = Arc::new(fc_core::LineMatcher::parse("-- *").unwrap());
    let diff = diff_slices(
        &left,
        &right,
        &DiffOptions {
            ignore_lines: Some(rules),
            ..Default::default()
        },
    );
    assert_eq!(diff.stats.hunks, 1, "另一侧对不上的行仍然报出来");
}

#[test]
fn ignore_blank_lines() {
    let left = ["a", "", "b"];
    let right = ["a", "", "", "b"];
    assert_eq!(
        diff_slices(&left, &right, &DiffOptions::default())
            .stats
            .hunks,
        1
    );
    assert_eq!(
        diff_slices(
            &left,
            &right,
            &DiffOptions {
                ignore_blank: true,
                ..Default::default()
            }
        )
        .stats
        .hunks,
        0
    );
}

#[test]
fn crlf_and_lf_compare_equal() {
    let left = write("left.txt", b"a\r\nb\r\nc\r\n");
    let right = write("right.txt", b"a\nb\nc\n");
    let l = TextFile::open(&left).unwrap();
    let r = TextFile::open(&right).unwrap();
    assert_eq!(l.line_count(), 3);
    assert_eq!(l.eol.label(), "CRLF");
    assert_eq!(r.eol.label(), "LF");

    let diff = fc_core::diff::diff_files(&l, &r, &DiffOptions::default());
    assert_eq!(diff.stats.hunks, 0);
}

#[test]
fn utf8_bom_is_stripped() {
    let path = write("bom.txt", b"\xEF\xBB\xBFhello\nworld\n");
    let file = TextFile::open(&path).unwrap();
    assert_eq!(file.line(0), "hello");
    assert_eq!(file.line_count(), 2);
}

#[test]
fn gbk_is_decoded() {
    // "中文" in GBK
    let path = write("gbk.txt", &[0xD6, 0xD0, 0xCE, 0xC4, b'\n']);
    let file = TextFile::open(&path).unwrap();
    assert_eq!(file.line(0), "中文");
}

#[test]
fn nul_bytes_mean_binary() {
    let path = write("bin.dat", &[0x00, 0x01, 0x02, 0xFF]);
    match TextFile::open(&path) {
        Err(Error::Binary(_)) => {}
        other => panic!("expected binary error, got {:?}", other.map(|f| f.path)),
    }
}

#[test]
fn trailing_line_without_newline_counts() {
    let path = write("noeol.txt", b"a\nb");
    let file = TextFile::open(&path).unwrap();
    assert_eq!(file.line_count(), 2);
    assert_eq!(file.line(1), "b");
}

#[test]
fn identical_head_and_tail_are_trimmed() {
    // Mirror the benchmark shape: one line inserted at the top of a long file.
    let body: Vec<String> = (0..2000).map(|i| format!("line {i}")).collect();
    let left_lines: Vec<&str> = body.iter().map(String::as_str).collect();
    let mut right_owned = vec!["inserted".to_string()];
    right_owned.extend(body.iter().cloned());
    let right_lines: Vec<&str> = right_owned.iter().map(String::as_str).collect();

    let diff = diff_slices(&left_lines, &right_lines, &DiffOptions::default());
    assert_eq!(diff.stats.hunks, 1);
    assert_eq!(diff.stats.added, 1);
    assert_eq!(diff.stats.removed, 0);
    // Only the insertion itself is a difference; the shared tail stays one block.
    let changed = diff.hunks.iter().filter(|h| h.tag != Tag::Equal).count();
    assert_eq!(changed, 1);
}

#[test]
fn trimming_respects_whitespace_options() {
    let left = ["a", "b  ", "c"];
    let right = ["a", "b", "c"];
    let clean = diff_slices(
        &left,
        &right,
        &DiffOptions {
            ws: WsPolicy::All,
            ..Default::default()
        },
    );
    assert_eq!(clean.stats.minor, 1, "忽略空白后这一行只是次要差异");
    assert_eq!(clean.stats.added, 0);
    assert_eq!(
        diff_slices(&left, &right, &DiffOptions::default())
            .stats
            .hunks,
        1
    );
}

#[test]
fn a_missing_final_newline_is_its_own_difference() {
    let with = write("with.txt", b"a\nb\nc\n");
    let without = write("without.txt", b"a\nb\nc");
    let left = TextFile::open(&with).unwrap();
    let right = TextFile::open(&without).unwrap();

    // 逐行一样，行数一样 —— 差别只在最后一个字节。
    let diff = fc_core::diff::diff_files(&left, &right, &DiffOptions::default());
    assert_eq!(diff.stats.hunks, 0);
    assert!(left.ends_with_newline() && !right.ends_with_newline());

    let report = fc_core::text_report(&left, &right, &DiffOptions::default());
    assert!(report.final_newline.differs());
    assert!(report.final_newline.left);
    assert!(!report.final_newline.right);
    assert_eq!(report.final_newline.label(), "末尾换行 左有 · 右无");
}

#[test]
fn same_ending_on_both_sides_is_not_flagged() {
    let a = write("a.txt", b"x\ny\n");
    let b = write("b.txt", b"x\ny\n");
    let left = TextFile::open(&a).unwrap();
    let right = TextFile::open(&b).unwrap();
    let report = fc_core::text_report(&left, &right, &DiffOptions::default());
    assert!(!report.final_newline.differs());
    assert_eq!(report.final_newline.label(), "末尾换行 左有 · 右有");
}

#[test]
fn ws_all_also_ignores_whitespace_inside_the_line() {
    // BUG-05：`--whitespace all` 的文档写的是「忽略所有空白」，但旧实现只 trim 两端，
    // 行内多一个空格就仍报差异。
    let left = ["a b", "x_y"];
    let right = ["a  b", "x_y"];
    let diff = diff_slices(
        &left,
        &right,
        &DiffOptions {
            ws: WsPolicy::All,
            ..Default::default()
        },
    );
    // 「忽略」在本引擎里的口径是「不算内容改动、标成次要差异」——和 Trailing 一致：
    // 行内有空白差不再算 Replace（旧实现会算成 1 处内容改动）。
    assert_eq!(diff.stats.added, 0);
    assert_eq!(diff.stats.removed, 0);
    assert_eq!(diff.stats.changed, 0);
    assert_eq!(diff.stats.minor, 1, "行内空白差应归入次要差异");
    assert!(diff.hunks.iter().any(|h| h.tag == Tag::Minor));

    // Trailing 只管行尾，行内空白仍算内容改动，两者不能混同。
    let trailing = diff_slices(
        &left,
        &right,
        &DiffOptions {
            ws: WsPolicy::Trailing,
            ..Default::default()
        },
    );
    assert_eq!(trailing.stats.hunks, 1);
    assert_eq!(trailing.stats.minor, 0);
    assert_eq!(trailing.stats.changed, 1);
}
