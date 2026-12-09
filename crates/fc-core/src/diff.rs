//! Line-level diffing on top of `similar`.
//!
//! Two paths:
//! - **plain** – no normalisation requested, so the line slices are diffed
//!   directly. This is the fast/memory-friendly path (no per-line keys).
//! - **normalised** – whitespace/case/blank-line handling builds key projections
//!   that keep a map back to the original line numbers, so hunks still address
//!   the real file.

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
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

impl DiffOptions {
    pub fn plain(&self) -> bool {
        self.ws == WsPolicy::None && !self.ignore_case && !self.ignore_blank
    }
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
    // Trim the identical head and tail before handing anything to Myers. A file
    // that only gained a line at the top then costs one comparison per line and
    // a tiny Myers run, instead of a full N x N search over all 6 million lines.
    let max = left.len().min(right.len());
    let mut prefix = 0;
    while prefix < max && same_line(left[prefix], right[prefix], opts) {
        prefix += 1;
    }
    let mut suffix = 0;
    let shared = max - prefix;
    while suffix < shared
        && same_line(
            left[left.len() - 1 - suffix],
            right[right.len() - 1 - suffix],
            opts,
        )
    {
        suffix += 1;
    }

    let left_mid = &left[prefix..left.len() - suffix];
    let right_mid = &right[prefix..right.len() - suffix];

    if left_mid.is_empty() && right_mid.is_empty() {
        let mut hunks = Vec::new();
        if !left.is_empty() {
            hunks.push(Hunk {
                tag: Tag::Equal,
                left_start: 0,
                left_len: left.len(),
                right_start: 0,
                right_len: right.len(),
            });
        }
        return DiffResult {
            hunks,
            stats: Stats::default(),
            left_lines: left.len(),
            right_lines: right.len(),
        };
    }

    let inner = diff_range(left_mid, right_mid, opts);

    let mut hunks = Vec::with_capacity(inner.hunks.len() + 2);
    if prefix > 0 {
        hunks.push(Hunk {
            tag: Tag::Equal,
            left_start: 0,
            left_len: prefix,
            right_start: 0,
            right_len: prefix,
        });
    }
    for hunk in inner.hunks {
        hunks.push(Hunk {
            tag: hunk.tag,
            left_start: hunk.left_start + prefix,
            left_len: hunk.left_len,
            right_start: hunk.right_start + prefix,
            right_len: hunk.right_len,
        });
    }
    if suffix > 0 {
        hunks.push(Hunk {
            tag: Tag::Equal,
            left_start: left.len() - suffix,
            left_len: suffix,
            right_start: right.len() - suffix,
            right_len: suffix,
        });
    }

    DiffResult {
        hunks,
        stats: inner.stats,
        left_lines: left.len(),
        right_lines: right.len(),
    }
}

fn same_line(left: &str, right: &str, opts: &DiffOptions) -> bool {
    if opts.plain() {
        left == right
    } else {
        normalize(left, opts) == normalize(right, opts)
    }
}

/// Myers over the part that actually differs; indices are relative to the slice.
fn diff_range(left: &[&str], right: &[&str], opts: &DiffOptions) -> DiffResult {
    if opts.plain() {
        let diff = TextDiff::from_slices(left, right);
        return hunkify(diff.ops(), left.len(), right.len(), &identity, &identity);
    }

    let left_keys = Keys::build(left, opts);
    let right_keys = Keys::build(right, opts);

    let old: Vec<&str> = left_keys.keys.iter().map(|key| key.as_ref()).collect();
    let new: Vec<&str> = right_keys.keys.iter().map(|key| key.as_ref()).collect();

    let diff = TextDiff::from_slices(&old, &new);

    hunkify(
        diff.ops(),
        left.len(),
        right.len(),
        &|start, len| left_keys.orig_range(start, len),
        &|start, len| right_keys.orig_range(start, len),
    )
}

fn identity(start: usize, len: usize) -> (usize, usize) {
    (start, len)
}

pub(crate) fn hunkify(
    ops: &[DiffOp],
    left_lines: usize,
    right_lines: usize,
    map_left: &dyn Fn(usize, usize) -> (usize, usize),
    map_right: &dyn Fn(usize, usize) -> (usize, usize),
) -> DiffResult {
    let mut hunks = Vec::with_capacity(ops.len());
    let mut stats = Stats::default();

    for op in ops {
        let hunk = match *op {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                let (left_start, left_len) = map_left(old_index, len);
                let (right_start, right_len) = map_right(new_index, len);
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
                let (left_start, left_len) = map_left(old_index, old_len);
                let (right_start, right_len) = map_right(new_index, 0);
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
                let (left_start, left_len) = map_left(old_index, 0);
                let (right_start, right_len) = map_right(new_index, new_len);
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
                let (left_start, left_len) = map_left(old_index, old_len);
                let (right_start, right_len) = map_right(new_index, new_len);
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
        left_lines,
        right_lines,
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
