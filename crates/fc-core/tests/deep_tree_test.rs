//! Regression tests for pathological trees.
//!
//! A generated folder (a build output, a recursive copy gone wrong) can nest
//! thousands of levels deep. Walking it recursively overflowed the stack and
//! killed the process with `0xC00000FD`, and the same tree is longer than
//! `MAX_PATH`. These tests build such a tree and require both walkers to come
//! back normally.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use fc_core::dircmp;
use fc_core::dirdiff::{self, DirOptions};
use fc_core::fsutil::{MAX_DEPTH, for_fs};

/// A single chain `root/d0/d1/.../d{levels-1}` with one file at the bottom.
/// Built through the verbatim path form so it works past `MAX_PATH`.
fn build_chain(root: &Path, levels: usize) {
    let mut path: PathBuf = root.to_path_buf();
    for i in 0..levels {
        path.push(format!("d{i}"));
    }
    fs::create_dir_all(for_fs(&path)).expect("deep chain");
    fs::write(for_fs(&path.join("leaf.txt")), b"deep").expect("leaf file");
}

fn empty_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fcmp-empty-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("empty dir");
    dir
}

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fcmp-deep-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp root");
    dir
}

#[test]
fn deep_tree_is_capped_not_fatal() {
    let root = temp_root("cap");
    build_chain(&root, MAX_DEPTH + 40);
    let shallow = empty_dir("cap");

    let mut session = dircmp::open(
        &root,
        &shallow,
        DirOptions::plain(),
        50_000,
        Arc::new(AtomicBool::new(false)),
        &mut |_| {},
    )
    .expect("deep tree scans without overflow");

    let page = session
        .children("", 0, 200)
        .expect("root listing is readable");
    assert_eq!(page.entries.len(), 1, "the chain has a single root folder");

    let mut rel = String::new();
    for step in 0..MAX_DEPTH {
        let next = if rel.is_empty() {
            "d0".to_string()
        } else {
            format!("{rel}/d{}", step)
        };
        if step > 4 && step % 16 != 0 {
            rel = next;
            continue;
        }
        let rows = session
            .children(&rel, 0, 50)
            .unwrap_or_else(|err| panic!("{rel}: {err}"));
        assert_eq!(rows.entries.len(), 1, "{rel} continues downwards");
        rel = next;
    }

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&shallow);
}

#[test]
fn deep_tree_survives_the_cli_report_path() {
    let root = temp_root("report");
    build_chain(&root, MAX_DEPTH + 40);
    let shallow = empty_dir("report");

    let report = dirdiff::compare_dirs(&root, &shallow, &DirOptions::plain())
        .expect("deep tree compares without overflow");

    let reported = report.entries.len();
    assert!(reported > 0, "entries are reported up to the cap");
    assert!(
        reported <= MAX_DEPTH + 4,
        "depth is capped, got {reported} rows"
    );

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&shallow);
}
