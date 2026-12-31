//! Line-level diffing on top of `similar`.
//!
//! Two paths:
//! - **plain** – no normalisation requested, so the line slices are diffed
//!   directly. This is the fast/memory-friendly path (no per-line keys).
//! - **normalised** – whitespace/case/blank-line handling builds key projections
//!   that keep a map back to the original line numbers, so hunks still address
//!   the real file.

use std::borrow::Cow;
use std::sync::Arc;

use serde::Serialize;
use similar::{DiffOp, TextDiff};

use crate::linefilter::LineMatcher;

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
    /// 归一化（忽略空白 / 大小写）之后相同、原文不同的行：次要差异。
    /// 只有开了归一化选项才会出现，`Equal` 段因此被拆开。
    Minor,
    Insert,
    Delete,
    Replace,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Hunk {
    pub tag: Tag,
    pub left_start: usize,
    pub left_len: usize,
    pub right_start: usize,
    pub right_len: usize,
}

impl Tag {
    /// 真正的内容改动：增 / 删 / 改。`Equal` 与 `Minor` 都不是。
    pub fn is_change(self) -> bool {
        !matches!(self, Tag::Equal | Tag::Minor)
    }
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
    /// 「次要差异」行数：忽略空白/大小写之后相同、原文不同的行。
    pub minor: usize,
}

#[derive(Debug, Clone)]
pub struct DiffOptions {
    pub ws: WsPolicy,
    pub ignore_case: bool,
    pub ignore_blank: bool,
    /// 忽略行规则：命中的行整行不参与比较。
    pub ignore_lines: Option<Arc<LineMatcher>>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            ws: WsPolicy::None,
            ignore_case: false,
            ignore_blank: false,
            ignore_lines: None,
        }
    }
}

impl DiffOptions {
    pub fn plain(&self) -> bool {
        self.ws == WsPolicy::None
            && !self.ignore_case
            && !self.ignore_blank
            && self.ignore_lines.is_none()
    }

    /// 挂上忽略行规则；空规则表等于没开。
    pub fn with_ignore_lines(mut self, rules: Option<Arc<LineMatcher>>) -> Self {
        self.ignore_lines = rules.filter(|rules| !rules.is_empty());
        self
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
        let mut stats = Stats::default();
        if !opts.plain() {
            let (split, minor_lines, minor_hunks) = split_minor(hunks, left, right, opts);
            hunks = split;
            stats.minor = minor_lines;
            stats.hunks = minor_hunks;
        }
        return DiffResult {
            hunks,
            stats,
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

    let mut stats = inner.stats;
    if !opts.plain() {
        // 归一化把「只差空白/大小写」的行也算成相同了。逐行回看原文，把它们
        // 标成次要差异，界面与报告才能分开着色；统计里 hunk 数照旧计入。
        let (split, minor_lines, minor_hunks) = split_minor(hunks, left, right, opts);
        hunks = split;
        stats.minor = minor_lines;
        stats.hunks += minor_hunks;
    }

    DiffResult {
        hunks,
        stats,
        left_lines: left.len(),
        right_lines: right.len(),
    }
}

/// 把 `Equal` 段里原文其实不同的行切成 `Minor` 段。左右长度不等时只配对到
/// 较短的一侧，多出来的行保持 `Equal`。命中忽略行规则的行不进 `Minor`。
fn split_minor(
    hunks: Vec<Hunk>,
    left: &[&str],
    right: &[&str],
    opts: &DiffOptions,
) -> (Vec<Hunk>, usize, usize) {
    let mut out = Vec::with_capacity(hunks.len());
    let mut minor_lines = 0usize;
    let mut minor_hunks = 0usize;

    for hunk in hunks {
        if hunk.tag != Tag::Equal {
            out.push(hunk);
            continue;
        }
        let paired = hunk.left_len.min(hunk.right_len);
        let mut emitted = 0usize;
        let mut run: Option<usize> = None;
        for offset in 0..=paired {
            let differs = offset < paired
                && left[hunk.left_start + offset] != right[hunk.right_start + offset]
                && !ignored_pair(
                    left[hunk.left_start + offset],
                    right[hunk.right_start + offset],
                    opts,
                );
            match (differs, run) {
                (true, None) => run = Some(offset),
                (false, Some(start)) => {
                    push_equal_tail(&mut out, &hunk, emitted, start);
                    out.push(Hunk {
                        tag: Tag::Minor,
                        left_start: hunk.left_start + start,
                        left_len: offset - start,
                        right_start: hunk.right_start + start,
                        right_len: offset - start,
                    });
                    minor_lines += offset - start;
                    minor_hunks += 1;
                    emitted = offset;
                    run = None;
                }
                _ => {}
            }
        }
        push_equal_tail(&mut out, &hunk, emitted, hunk.left_len.max(hunk.right_len));
    }

    (out, minor_lines, minor_hunks)
}

/// 把 `hunk` 里 `[from, to)` 这一段作为 `Equal` 追加上去（两侧各自截到自身长度）。
fn push_equal_tail(out: &mut Vec<Hunk>, hunk: &Hunk, from: usize, to: usize) {
    if to <= from {
        return;
    }
    let left_len = hunk.left_len.saturating_sub(from).min(to - from);
    let right_len = hunk.right_len.saturating_sub(from).min(to - from);
    if left_len == 0 && right_len == 0 {
        return;
    }
    out.push(Hunk {
        tag: Tag::Equal,
        left_start: hunk.left_start + from,
        left_len,
        right_start: hunk.right_start + from,
        right_len,
    });
}

fn same_line(left: &str, right: &str, opts: &DiffOptions) -> bool {
    if ignored_pair(left, right, opts) {
        return true;
    }
    if opts.plain() {
        left == right
    } else {
        normalize(left, opts) == normalize(right, opts)
    }
}

/// 两侧的原文都命中忽略行规则：这一对算相同，也不该再标成次要差异。
fn ignored_pair(left: &str, right: &str, opts: &DiffOptions) -> bool {
    match &opts.ignore_lines {
        Some(rules) => rules.matches(left) && rules.matches(right),
        None => false,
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
            if let Some(rules) = &opts.ignore_lines {
                if rules.matches(line) {
                    continue;
                }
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

/// 归一化后的一行：忽略空白 / 大小写之后的内容。界面用它配对行，
/// 原文不同而归一化相同的两行就是「次要差异」。
pub fn normalized_line<'a>(line: &'a str, opts: &DiffOptions) -> Cow<'a, str> {
    normalize(line, opts)
}

fn normalize<'a>(line: &'a str, opts: &DiffOptions) -> Cow<'a, str> {
    let mut out = match opts.ws {
        WsPolicy::None => Cow::Borrowed(line),
        WsPolicy::Trailing => Cow::Borrowed(line.trim_end_matches([' ', '\t'])),
        // 「忽略所有空白」＝行内空白也去掉（BC 同义）：`a b` 与 `a  b` 视为同一行。
        // 只 trim 两端会把这条选项做成「忽略行首尾空白」，与枚举文档不符（BUG-05）。
        WsPolicy::All => {
            if line.contains([' ', '\t']) {
                Cow::Owned(
                    line.chars()
                        .filter(|ch| !matches!(ch, ' ' | '\t'))
                        .collect::<String>(),
                )
            } else {
                Cow::Borrowed(line)
            }
        }
    };

    if opts.ignore_case {
        out = Cow::Owned(out.to_lowercase());
    }
    out
}
