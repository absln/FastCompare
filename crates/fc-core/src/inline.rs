//! Character-level segmentation of a modified line pair.
//!
//! The line diff tells us *which* lines changed; this layer answers *where*
//! inside the line, so the viewer can paint "ab(c)d" instead of whole lines.
//! It works on chars (not bytes) so the result maps cleanly onto UTF-16 offsets
//! in the browser, and ASCII word runs are widened to whole tokens so a single
//! changed letter does not split an identifier.

use serde::Serialize;
use similar::{ChangeTag, TextDiff};

/// Lines longer than this are painted whole; char diffing them is not worth it.
const MAX_CHARS: usize = 4096;
/// Rough Myers budget (`len_left * len_right`), protects against pathological lines.
const MAX_COST: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Segment {
    pub text: String,
    pub changed: bool,
}

/// Split both sides of a line pair into unchanged/changed runs.
///
/// The concatenation of each returned list is exactly the input string, so the
/// caller can render segments without needing the original text.
pub fn inline_segments(left: &str, right: &str) -> (Vec<Segment>, Vec<Segment>) {
    let llen = left.chars().count();
    let rlen = right.chars().count();

    if left == right {
        return (single(left, false), single(right, false));
    }
    if llen > MAX_CHARS || rlen > MAX_CHARS || llen.saturating_mul(rlen) > MAX_COST {
        return (single(left, true), single(right, true));
    }

    let left_chars: Vec<char> = left.chars().collect();
    let right_chars: Vec<char> = right.chars().collect();
    let mut lmask = vec![false; left_chars.len()];
    let mut rmask = vec![false; right_chars.len()];

    let diff = TextDiff::from_chars(left, right);
    for change in diff.iter_all_changes() {
        if change.tag() == ChangeTag::Equal {
            continue;
        }
        if let Some(index) = change.old_index() {
            lmask[index] = true;
        }
        if let Some(index) = change.new_index() {
            rmask[index] = true;
        }
    }

    expand_word_runs(&left_chars, &mut lmask);
    expand_word_runs(&right_chars, &mut rmask);

    (build(&left_chars, &lmask), build(&right_chars, &rmask))
}

fn single(text: &str, changed: bool) -> Vec<Segment> {
    if text.is_empty() {
        Vec::new()
    } else {
        vec![Segment {
            text: text.to_string(),
            changed,
        }]
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Grow each changed run outwards across adjacent ASCII word characters.
fn expand_word_runs(chars: &[char], mask: &mut [bool]) {
    let mut i = 0;
    while i < chars.len() {
        if mask[i] && is_word(chars[i]) {
            let mut start = i;
            while start > 0 && is_word(chars[start - 1]) && !mask[start - 1] {
                start -= 1;
            }
            let mut end = i;
            while end + 1 < chars.len() && is_word(chars[end + 1]) && !mask[end + 1] {
                end += 1;
            }
            for flag in &mut mask[start..=end] {
                *flag = true;
            }
            i = end + 1;
        } else {
            i += 1;
        }
    }
}

fn build(chars: &[char], mask: &[bool]) -> Vec<Segment> {
    let mut out = Vec::new();
    if chars.is_empty() {
        return out;
    }

    let mut start = 0;
    let mut current = mask[0];
    for i in 1..chars.len() {
        if mask[i] != current {
            out.push(Segment {
                text: chars[start..i].iter().collect(),
                changed: current,
            });
            start = i;
            current = mask[i];
        }
    }
    out.push(Segment {
        text: chars[start..].iter().collect(),
        changed: current,
    });
    out
}
