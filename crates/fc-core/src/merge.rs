//! Three-way merge over whole lines.
//!
//! The two side files are each diffed against the common base, and the resulting
//! edits are projected back onto base line numbers. Edits that do not touch each
//! other can be applied on their own; edits that overlap (or sit right next to
//! each other) become a conflict the caller has to resolve.
//!
//! Nothing here writes to disk: rendering is a pure function, so the GUI can let
//! people flip individual conflicts and re-render without another round trip.

use serde::Serialize;

use crate::diff::{self, DiffOptions, Tag};
use crate::textfile::TextFile;

/// How a block came into being.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeKind {
    /// Untouched base lines.
    Clean,
    /// Only the left side changed here, so its version wins.
    Left,
    /// Only the right side changed here, so its version wins.
    Right,
    /// Both sides changed the same region; a human has to decide.
    Conflict,
}

/// One contiguous region of the merged file.
#[derive(Debug, Clone, Serialize)]
pub struct MergeBlock {
    pub kind: MergeKind,
    /// Base lines this block replaces (empty when nothing was there).
    pub base: Vec<String>,
    /// What the left side put in its place.
    pub left: Vec<String>,
    /// What the right side put in its place.
    pub right: Vec<String>,
    /// Sequence number among the conflicts, `None` for resolved blocks.
    pub conflict: Option<usize>,
}

impl MergeBlock {
    /// Text this block contributes when nobody has been asked anything.
    pub fn lines(&self) -> &[String] {
        match self.kind {
            MergeKind::Left => &self.left,
            MergeKind::Right => &self.right,
            MergeKind::Clean | MergeKind::Conflict => &self.base,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MergeResult {
    pub blocks: Vec<MergeBlock>,
    pub conflicts: usize,
    pub left_changes: usize,
    pub right_changes: usize,
    pub base_lines: usize,
    pub left_lines: usize,
    pub right_lines: usize,
}

impl MergeResult {
    pub fn clean(&self) -> bool {
        self.conflicts == 0
    }
}

/// What a caller wants for one conflict block.
pub const CHOICE_LEFT: u8 = 0;
pub const CHOICE_RIGHT: u8 = 1;
pub const CHOICE_MARKERS: u8 = 2;
pub const CHOICE_BASE: u8 = 3;

/// An edit expressed in base line numbers.
#[derive(Debug)]
struct Edit {
    start: usize,
    end: usize,
    lines: Vec<String>,
}

fn edits(base: &[&str], other: &[&str]) -> Vec<Edit> {
    let diff = diff::diff_slices(base, other, &DiffOptions::default());
    diff.hunks
        .iter()
        .filter(|hunk| !matches!(hunk.tag, Tag::Equal))
        .map(|hunk| Edit {
            start: hunk.left_start,
            end: hunk.left_start + hunk.left_len,
            lines: other[hunk.right_start..hunk.right_start + hunk.right_len]
                .iter()
                .map(|line| (*line).to_string())
                .collect(),
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

pub fn merge(base: &TextFile, left: &TextFile, right: &TextFile) -> MergeResult {
    let base_lines = base.line_strs();
    let left_lines = left.line_strs();
    let right_lines = right.line_strs();
    merge_slices(&base_lines, &left_lines, &right_lines)
}

pub fn merge_slices(base: &[&str], left: &[&str], right: &[&str]) -> MergeResult {
    let left_edits = edits(base, left);
    let right_edits = edits(base, right);

    let mut events: Vec<(usize, usize, Side, usize)> =
        Vec::with_capacity(left_edits.len() + right_edits.len());
    for (index, edit) in left_edits.iter().enumerate() {
        events.push((edit.start, edit.end, Side::Left, index));
    }
    for (index, edit) in right_edits.iter().enumerate() {
        events.push((edit.start, edit.end, Side::Right, index));
    }
    // Left first on equal offsets, then the wider one, so insertions stay in a
    // predictable order inside a conflict.
    events.sort_by_key(|(start, end, side, _)| (*start, *end, *side as u8));

    let mut blocks: Vec<MergeBlock> = Vec::new();
    let mut conflicts = 0usize;
    let mut cursor = 0usize;
    let mut index = 0usize;

    while index < events.len() {
        let start = events[index].0;
        let mut end = events[index].1;
        let mut has_left = events[index].2 == Side::Left;
        let mut has_right = events[index].2 == Side::Right;
        let mut left_lines: Vec<String> = Vec::new();
        let mut right_lines: Vec<String> = Vec::new();
        if has_left {
            left_lines.extend(left_edits[events[index].3].lines.iter().cloned());
        } else {
            right_lines.extend(right_edits[events[index].3].lines.iter().cloned());
        }
        index += 1;

        // Only edits that really overlap — or two insertions at the very same
        // spot — have to be decided by a human; edits that merely touch at a
        // boundary can both be applied in order.
        while index < events.len() {
            let next_start = events[index].0;
            let next_end = events[index].1;
            let same_point = start == end && next_start == end && next_end == end;
            if next_start >= end && !same_point {
                break;
            }
            end = end.max(next_end);
            if events[index].2 == Side::Left {
                has_left = true;
                left_lines.extend(left_edits[events[index].3].lines.iter().cloned());
            } else {
                has_right = true;
                right_lines.extend(right_edits[events[index].3].lines.iter().cloned());
            }
            index += 1;
        }

        if start > cursor {
            blocks.push(MergeBlock {
                kind: MergeKind::Clean,
                base: base[cursor..start]
                    .iter()
                    .map(|line| (*line).to_string())
                    .collect(),
                left: Vec::new(),
                right: Vec::new(),
                conflict: None,
            });
        }
        let base_slice: Vec<String> = base[start.min(base.len())..end.min(base.len())]
            .iter()
            .map(|line| (*line).to_string())
            .collect();

        let same_change = has_left && has_right && left_lines == right_lines;
        // Two insertions at exactly the same place have no base line to fall
        // back on, so they count as a conflict even though the ranges are empty.
        let co_located_insert = has_left && has_right && start == end && !left_lines.is_empty();
        let kind = if same_change {
            MergeKind::Left
        } else if has_left && has_right && (co_located_insert || start < end) {
            MergeKind::Conflict
        } else if has_left {
            MergeKind::Left
        } else {
            MergeKind::Right
        };
        let conflict = if kind == MergeKind::Conflict {
            let number = conflicts;
            conflicts += 1;
            Some(number)
        } else {
            None
        };
        blocks.push(MergeBlock {
            kind,
            base: base_slice,
            left: if has_left { left_lines } else { Vec::new() },
            right: if has_right { right_lines } else { Vec::new() },
            conflict,
        });
        cursor = end;
    }

    if cursor < base.len() {
        blocks.push(MergeBlock {
            kind: MergeKind::Clean,
            base: base[cursor..]
                .iter()
                .map(|line| (*line).to_string())
                .collect(),
            left: Vec::new(),
            right: Vec::new(),
            conflict: None,
        });
    }

    MergeResult {
        blocks,
        conflicts,
        left_changes: left_edits.len(),
        right_changes: right_edits.len(),
        base_lines: base.len(),
        left_lines: left.len(),
        right_lines: right.len(),
    }
}

/// Render the merged text. `choices` is read by conflict number; anything
/// missing or unknown falls back to git-style markers.
pub fn render(result: &MergeResult, choices: &[u8]) -> String {
    let mut out: Vec<String> = Vec::new();
    for block in &result.blocks {
        match block.kind {
            MergeKind::Clean | MergeKind::Left | MergeKind::Right => {
                out.extend(block.lines().iter().cloned());
            }
            MergeKind::Conflict => {
                let number = block.conflict.unwrap_or(0);
                match choices.get(number).copied().unwrap_or(CHOICE_MARKERS) {
                    CHOICE_LEFT => out.extend(block.left.iter().cloned()),
                    CHOICE_RIGHT => out.extend(block.right.iter().cloned()),
                    CHOICE_BASE => out.extend(block.base.iter().cloned()),
                    _ => {
                        out.push("<<<<<<< LEFT".to_string());
                        out.extend(block.left.iter().cloned());
                        out.push("||||||| BASE".to_string());
                        out.extend(block.base.iter().cloned());
                        out.push("=======".to_string());
                        out.extend(block.right.iter().cloned());
                        out.push(">>>>>>> RIGHT".to_string());
                    }
                }
            }
        }
    }
    let mut text = out.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    text
}

/// Whole-file merge with markers, the shape most tools expect.
pub fn merge_files(base: &TextFile, left: &TextFile, right: &TextFile) -> (String, MergeResult) {
    let result = merge(base, left, right);
    let text = render(&result, &[]);
    (text, result)
}
