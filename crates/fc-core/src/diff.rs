//! Line-level diffing on top of `similar`.
//!
//! Options are applied as a normalisation pass *before* diffing, so the diff
//! itself always compares plain strings. When blank-line filtering is on, the
//! filtered keys keep a map back to the original line numbers so hunks still
//! address the real file.

use std::borrow::Cow;

use serde::Serialize;
use similar::{DiffOp, TextDiff};

use crate::textfile::TextFile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WsPolicy {
    /// Compare lines as they are.
    None,
    /// Ignore whitespace before the line terminator.
    Trailing,
    /// Ignore all whitespace.
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tag {
    Equal,
    Insert,
    Delete,
    Replace,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hunk {
    pub tag: Tag,
    pub left_start: usize,
    pub left_len: usize,
    pub right_start: usize,
    pub right_len: usize,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Stats {
    /// Lines only present on the right side (counted as `+` lines).
    pub added: usize,
    /// Lines only present on the left side (counted as `-` lines).
    pub removed: usize,
    /// Replace blocks, i.e. hunks where both sides changed.
    pub changed: usize,
    /// Non-equal hunks.
    pub hunks: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct DiffOptions {
    pub ws: WsPolicy,
    pub ignore_case: bool,
    pub ignore_blank: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            ws: WsPolicy::None,
            ignore_case: false,
            ignore_blank: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffResult {
    pub hunks: Vec<Hunk>,
    pub stats: Stats,
    pub left_lines: usize,
    pub right_lines: usize,
}

impl DiffResult {
    pub fn identical(&self) -> bool {
        self.stats.hunks == 0
    }
}

pub fn diff_files(left: &TextFile, right: &TextFile, opts: &DiffOptions) -> DiffResult {
    let left_lines = left.line_strs();
    let right_lines = right.line_strs();
    diff_slices(&left_lines, &right_lines, opts)
}

pub fn diff_slices(left: &[&str], right: &[&str], opts: &DiffOptions) -> DiffResult {
    let left_keys = Keys::build(left, opts);
    let right_keys = Keys::build(right, opts);

    let old: Vec<&str> = left_keys.keys.iter().map(|k| k.as_ref()).collect();
    let new: Vec<&str> = right_keys.keys.iter().map(|k| k.as_ref()).collect();

    let diff = TextDiff::from_slices(&old, &new);

    let mut hunks = Vec::new();
    let mut stats = Stats::default();

    for op in diff.ops() {
        let hunk = match *op {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                let (left_start, left_len) = left_keys.orig_range(old_index, len);
                let (right_start, right_len) = right_keys.orig_range(new_index, len);
                Hunk {
                    tag: Tag::Equal,
                    left_start,
                    left_len,
                    right_start,
                    right_len,
                }
            }
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => {
                let (left_start, left_len) = left_keys.orig_range(old_index, old_len);
                let (right_start, right_len) = right_keys.orig_range(new_index, 0);
                stats.removed += left_len;
                Hunk {
                    tag: Tag::Delete,
                    left_start,
                    left_len,
                    right_start,
                    right_len,
                }
            }
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => {
                let (left_start, left_len) = left_keys.orig_range(old_index, 0);
                let (right_start, right_len) = right_keys.orig_range(new_index, new_len);
                stats.added += right_len;
                Hunk {
                    tag: Tag::Insert,
                    left_start,
                    left_len,
                    right_start,
                    right_len,
                }
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                let (left_start, left_len) = left_keys.orig_range(old_index, old_len);
                let (right_start, right_len) = right_keys.orig_range(new_index, new_len);
                stats.removed += left_len;
                stats.added += right_len;
                stats.changed += 1;
                Hunk {
                    tag: Tag::Replace,
                    left_start,
                    left_len,
                    right_start,
                    right_len,
                }
            }
        };

        if hunk.tag != Tag::Equal {
            stats.hunks += 1;
        }
        hunks.push(hunk);
    }

    DiffResult {
        hunks,
        stats,
        left_lines: left.len(),
        right_lines: right.len(),
    }
}

struct Keys<'a> {
    keys: Vec<Cow<'a, str>>,
    map: Vec<usize>,
    total: usize,
}

impl<'a> Keys<'a> {
    fn build(lines: &'a [&'a str], opts: &DiffOptions) -> Self {
        let mut keys = Vec::with_capacity(lines.len());
        let mut map = Vec::with_capacity(lines.len());

        for (index, line) in lines.iter().enumerate() {
            if opts.ignore_blank && line.trim().is_empty() {
                continue;
            }
            keys.push(normalize(line, opts));
            map.push(index);
        }

        Self {
            keys,
            map,
            total: lines.len(),
        }
    }

    fn orig_range(&self, start: usize, len: usize) -> (usize, usize) {
        if len == 0 {
            let pos = self.map.get(start).copied().unwrap_or(self.total);
            return (pos, 0);
        }
        let s = self.map.get(start).copied().unwrap_or(self.total);
        let e = match self.map.get(start + len - 1) {
            Some(last) => last + 1,
            None => self.total,
        };
        (s, e.saturating_sub(s))
    }
}

fn normalize<'a>(line: &'a str, opts: &DiffOptions) -> Cow<'a, str> {
    let trimmed = match opts.ws {
        WsPolicy::None => line,
        WsPolicy::Trailing => line.trim_end_matches([' ', '\t']),
        WsPolicy::All => line.trim_matches([' ', '\t']),
    };

    if opts.ignore_case {
        Cow::Owned(trimmed.to_lowercase())
    } else if trimmed.len() == line.len() {
        Cow::Borrowed(line)
    } else {
        Cow::Borrowed(trimmed)
    }
}
