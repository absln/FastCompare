//! Everything the window shows, kept out of the GPUI layer.
//!
//! The GUI shell is thin on purpose: rows and diff lines are built here from
//! `fc-core` results, so the same state can be tested without opening a window
//! so any renderer (tests, the CLI report) can reuse the same shapes.

use std::collections::HashSet;
use std::path::Path;

use fc_core::TextFile;
use fc_core::dircmp::DirSession;
use fc_core::dirdiff::Status;
use fc_core::inline::{Segment, inline_segments};

/// Rows requested per folder when the tree is flattened. A folder bigger than
/// this is shown truncated rather than flooding the window.
pub const PAGE: usize = 4_000;
/// Ceiling for one flattened tree, so a 200k-entry folder cannot turn into
/// 200k elements.
pub const MAX_ROWS: usize = 60_000;
/// Ceiling for one file diff.
pub const MAX_DIFF_LINES: usize = 40_000;
/// 超过这个行数就只对齐前多少行，避免 LCS 表爆内存。
pub const ALIGN_LIMIT: usize = 2_000;
/// 单个文本文件超过这么大就算「大文件」：只读开头一段比，不整份铺进内存。
pub const BIG_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// 大文件参与对比的开头字节数（够铺满 `ALIGN_LIMIT` 行）。
const HEAD_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Same,
    Different,
    LeftOnly,
    RightOnly,
    Minor,
}

impl Verdict {
    fn of(status: Status) -> Self {
        match status {
            Status::Same => Verdict::Same,
            Status::Different => Verdict::Different,
            Status::LeftOnly => Verdict::LeftOnly,
            Status::RightOnly => Verdict::RightOnly,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TreeRow {
    pub rel: String,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub verdict: Verdict,
    pub left_size: Option<u64>,
    pub right_size: Option<u64>,
    /// 修改时间（毫秒），目录视图的「修改时间」列用。
    pub left_mtime: Option<i64>,
    pub right_mtime: Option<i64>,
    /// A folder that is currently expanded.
    pub open: bool,
    /// Direct children on either side, used as the "N 项" hint.
    pub children: usize,
}

/// Flatten the session into the rows a list can draw: a depth-first walk that
/// descends only into expanded folders.
pub fn build_rows(session: &mut DirSession, expanded: &HashSet<String>, out: &mut Vec<TreeRow>) {
    out.clear();
    walk(session, expanded, "", out);
}

fn walk(session: &mut DirSession, expanded: &HashSet<String>, rel: &str, out: &mut Vec<TreeRow>) {
    if out.len() >= MAX_ROWS {
        return;
    }
    let Ok(page) = session.children(rel, 0, PAGE) else {
        return;
    };
    for node in page.entries {
        let open = node.is_dir && expanded.contains(&node.rel);
        let verdict = if node.minor {
            Verdict::Minor
        } else {
            Verdict::of(node.status)
        };
        out.push(TreeRow {
            rel: node.rel.clone(),
            name: node.name,
            depth: node.depth,
            is_dir: node.is_dir,
            verdict,
            left_size: node.left_size,
            right_size: node.right_size,
            left_mtime: node.left_mtime,
            right_mtime: node.right_mtime,
            open,
            children: node.children,
        });
        if open && out.len() < MAX_ROWS {
            walk(session, expanded, &node.rel, out);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Same,
    Removed,
    Added,
    Note,
}

#[derive(Debug, Clone)]
pub struct DiffLine {
    pub left_no: Option<usize>,
    pub right_no: Option<usize>,
    pub kind: LineKind,
    pub text: String,
    /// 与对侧同一处的行配对后，行内哪些字符变了（`fc_core::inline` 的结果）。
    /// `None` 表示这一行没有配对、整行按行级样式画。
    pub segments: Option<Vec<Segment>>,
}

#[derive(Debug, Clone, Default)]
pub struct FileDiff {
    pub lines: Vec<DiffLine>,
    pub summary: String,
}

/// 分段视图的一行：真实的差异行，或一整段被折叠的相同行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionRow {
    /// 指向 `FileDiff::lines` 的下标。
    Line(usize),
    /// 折叠掉的相同行：从 `start` 开始共 `len` 行。
    Gap { start: usize, len: usize },
}

/// 把逐行差异折成分段：差异行前后各留 `context` 行，中间大段相同折叠成 `Gap`。
/// `expanded` 里记着已展开的折叠段起点，那些段照原样展开。
pub fn sections(lines: &[DiffLine], context: usize, expanded: &HashSet<usize>) -> Vec<SectionRow> {
    let mut keep = vec![false; lines.len()];
    let mut has_diff = false;
    for (ix, line) in lines.iter().enumerate() {
        if line.kind == LineKind::Same {
            continue;
        }
        has_diff = true;
        let from = ix.saturating_sub(context);
        let to = (ix + context).min(lines.len().saturating_sub(1));
        for slot in keep.iter_mut().take(to + 1).skip(from) {
            *slot = true;
        }
    }
    // 整篇相同就没有分段的必要，原样列出更直观。
    if !has_diff {
        return (0..lines.len()).map(SectionRow::Line).collect();
    }

    let mut out = Vec::new();
    let mut ix = 0;
    while ix < lines.len() {
        if keep[ix] {
            out.push(SectionRow::Line(ix));
            ix += 1;
            continue;
        }
        let start = ix;
        while ix < lines.len() && !keep[ix] {
            ix += 1;
        }
        let len = ix - start;
        if expanded.contains(&start) {
            for at in start..start + len {
                out.push(SectionRow::Line(at));
            }
        } else {
            out.push(SectionRow::Gap { start, len });
        }
    }
    out
}

/// Line-by-line view of two files: unchanged lines line up, removed lines sit on
/// the left number, added lines on the right one.
pub fn build_diff(left: &Path, right: &Path) -> FileDiff {
    let left_file = TextFile::open(left);
    let right_file = TextFile::open(right);

    let (left_file, right_file) = match (left_file, right_file) {
        (Ok(l), Ok(r)) => (l, r),
        (left_res, right_res) => {
            // 只有一侧有文件时不做逐行对比，直接把存在的那一侧整篇列出来。
            let one_sided = match (&left_res, &right_res) {
                (Ok(file), Err(_)) => Some((file, true)),
                (Err(_), Ok(file)) => Some((file, false)),
                _ => None,
            };
            let Some((file, is_left)) = one_sided else {
                return FileDiff {
                    lines: vec![note(format!(
                        "两侧都不是可读文本：左 {}，右 {}",
                        describe(left),
                        describe(right)
                    ))],
                    summary: "二进制或不可读".to_string(),
                };
            };

            let mut lines: Vec<DiffLine> = (0..file.line_count())
                .map(|ix| DiffLine {
                    left_no: is_left.then_some(ix + 1),
                    right_no: (!is_left).then_some(ix + 1),
                    kind: if is_left {
                        LineKind::Removed
                    } else {
                        LineKind::Added
                    },
                    text: file.line(ix).to_string(),
                    segments: None,
                })
                .collect();
            let count = lines.len();
            lines.push(note(if is_left {
                format!("右侧没有这个文件，以上是左侧全文（{count} 行）")
            } else {
                format!("左侧没有这个文件，以上是右侧全文（{count} 行）")
            }));
            return FileDiff {
                summary: if is_left {
                    format!("仅左侧 · {count} 行")
                } else {
                    format!("仅右侧 · {count} 行")
                },
                lines,
            };
        }
    };
    let left_lines: Vec<String> = (0..left_file.line_count())
        .map(|ix| left_file.line(ix).to_string())
        .collect();
    let right_lines: Vec<String> = (0..right_file.line_count())
        .map(|ix| right_file.line(ix).to_string())
        .collect();

    let truncated = left_lines.len() > ALIGN_LIMIT || right_lines.len() > ALIGN_LIMIT;
    diff_from_lines(left_lines, right_lines, truncated)
}

/// 把两段文本按行对齐成 `FileDiff`；Word 段落、docx 正文等非纯文本来源也走这里。
pub fn diff_from_lines(
    left_lines: Vec<String>,
    right_lines: Vec<String>,
    truncated: bool,
) -> FileDiff {
    let (left_lines, right_lines) = (trim_tail(left_lines), trim_tail(right_lines));
    let left_slice = &left_lines[..left_lines.len().min(ALIGN_LIMIT)];
    let right_slice = &right_lines[..right_lines.len().min(ALIGN_LIMIT)];

    let mut lines = align(left_slice, right_slice);
    pair_inline(&mut lines);
    if truncated {
        lines.push(note(format!(
            "文件较大，只对比前 {ALIGN_LIMIT} 行（左 {} 行 / 右 {} 行）",
            left_lines.len(),
            right_lines.len()
        )));
    } else if lines.len() > MAX_DIFF_LINES {
        lines.truncate(MAX_DIFF_LINES);
        lines.push(note(format!("差异过长，只显示前 {MAX_DIFF_LINES} 行")));
    }

    let added = lines.iter().filter(|l| l.kind == LineKind::Added).count();
    let removed = lines.iter().filter(|l| l.kind == LineKind::Removed).count();

    FileDiff {
        summary: format!(
            "左 {} 行 / 右 {} 行 · 相同 {}，删除 {}，新增 {}",
            left_lines.len(),
            right_lines.len(),
            lines.len() - added - removed,
            removed,
            added
        ),
        lines,
    }
}

/// 大文件：只读开头 1 MB 参与对比，避免把 1 GB 级文本整份铺成行数组。
pub fn diff_head(left: &Path, right: &Path) -> FileDiff {
    let read_head = |path: &Path| -> Option<Vec<String>> {
        use std::io::Read as _;
        let file = std::fs::File::open(path).ok()?;
        let mut buf = Vec::new();
        file.take(HEAD_BYTES).read_to_end(&mut buf).ok()?;
        let text = TextFile::from_bytes(path.to_path_buf(), buf).ok()?;
        Some(
            (0..text.line_count().min(ALIGN_LIMIT))
                .map(|ix| text.line(ix).to_string())
                .collect(),
        )
    };
    let left_lines = read_head(left).unwrap_or_default();
    let right_lines = read_head(right).unwrap_or_default();
    let mut diff = diff_from_lines(left_lines, right_lines, false);
    diff.summary = format!("{ALIGN_LIMIT} 行以内 · {}", diff.summary);
    diff.lines.push(note(format!(
        "文件较大，界面只对比开头 {ALIGN_LIMIT} 行；整份比较请用 fcmp 命令行或 --mapped"
    )));
    diff
}

/// 文件末尾的换行会多出一个空行，对齐时去掉，免得差异面板最后多一行空白。
fn trim_tail(mut lines: Vec<String>) -> Vec<String> {
    while lines.len() > 1 && lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

/// Longest-common-subsequence alignment: equal lines pair up, and a changed line
/// drops out on one side and comes back on the other.
fn align(left: &[String], right: &[String]) -> Vec<DiffLine> {
    let (n, m) = (left.len(), right.len());
    let at = |i: usize, j: usize| i * (m + 1) + j;
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[at(i, j)] = if left[i] == right[j] {
                table[at(i + 1, j + 1)] + 1
            } else {
                table[at(i + 1, j)].max(table[at(i, j + 1)])
            };
        }
    }

    let removed = |i: usize| DiffLine {
        left_no: Some(i + 1),
        right_no: None,
        kind: LineKind::Removed,
        text: left[i].clone(),
        segments: None,
    };
    let added = |j: usize| DiffLine {
        left_no: None,
        right_no: Some(j + 1),
        kind: LineKind::Added,
        text: right[j].clone(),
        segments: None,
    };

    let mut out = Vec::with_capacity(n.max(m));
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if left[i] == right[j] {
            out.push(DiffLine {
                left_no: Some(i + 1),
                right_no: Some(j + 1),
                kind: LineKind::Same,
                text: left[i].clone(),
                segments: None,
            });
            i += 1;
            j += 1;
        } else if table[at(i + 1, j)] >= table[at(i, j + 1)] {
            out.push(removed(i));
            i += 1;
        } else {
            out.push(added(j));
            j += 1;
        }
    }
    while i < n {
        out.push(removed(i));
        i += 1;
    }
    while j < m {
        out.push(added(j));
        j += 1;
    }
    out
}
fn note(text: String) -> DiffLine {
    DiffLine {
        left_no: None,
        right_no: None,
        kind: LineKind::Note,
        text,
        segments: None,
    }
}

/// 把成对的「删一行 + 增一行」交给字符级差分，标出改动在行内的位置。
/// 只处理紧邻的删除块与新增块，配对数量取两边较小值，单块上限 `PAIR_LIMIT`。
pub fn pair_inline(lines: &mut [DiffLine]) {
    const PAIR_LIMIT: usize = 200;
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind != LineKind::Removed {
            i += 1;
            continue;
        }
        let removed_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Removed {
            i += 1;
        }
        let removed_end = i;
        let added_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Added {
            i += 1;
        }
        let added_end = i;
        let pairs = (removed_end - removed_start)
            .min(added_end - added_start)
            .min(PAIR_LIMIT);
        for k in 0..pairs {
            let (l, r) = (removed_start + k, added_start + k);
            let (left_segments, right_segments) = inline_segments(&lines[l].text, &lines[r].text);
            lines[l].segments = Some(left_segments);
            lines[r].segments = Some(right_segments);
        }
    }
}

fn describe(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(meta) => format!("{} 字节", meta.len()),
        Err(_) => "缺失".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_file(name: &str, body: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("fcmp-gpui-{name}-{}", std::process::id()));
        let mut file = std::fs::File::create(&path).expect("temp file");
        file.write_all(body.as_bytes()).expect("write");
        path
    }

    #[test]
    fn a_changed_line_shows_on_both_sides() {
        let left = temp_file("l", "one\ntwo\nthree\n");
        let right = temp_file("r", "one\nTWO\nthree\n");

        let diff = build_diff(&left, &right);

        let removed: Vec<_> = diff
            .lines
            .iter()
            .filter(|line| line.kind == LineKind::Removed)
            .collect();
        let added: Vec<_> = diff
            .lines
            .iter()
            .filter(|line| line.kind == LineKind::Added)
            .collect();
        assert_eq!(removed.len(), 1);
        assert_eq!(added.len(), 1);
        assert_eq!(removed[0].text, "two");
        assert_eq!(added[0].text, "TWO");
        assert!(diff.summary.contains("新增 1"), "{}", diff.summary);

        let _ = std::fs::remove_file(left);
        let _ = std::fs::remove_file(right);
    }

    /// 大文件走「只比开头」：正常出差异，并明确说明只比了前几行。
    #[test]
    fn the_head_of_a_big_file_is_enough() {
        let big = "line\n".repeat(4_000) + "tail\n";
        let left = temp_file("big-l", &big);
        let right = temp_file("big-r", &big.replace("tail", "TAIL"));

        let diff = diff_head(&left, &right);

        assert!(diff.summary.starts_with("2000 行以内"), "{}", diff.summary);
        assert!(
            diff.lines
                .iter()
                .any(|line| line.text.contains("只对比开头")),
            "note missing"
        );
        // 差异在 4001 行上，开头这段里看不到它——这正是「只比前几行」的代价。
        assert!(diff.lines.iter().all(|line| !line.text.contains("TAIL")));

        let _ = std::fs::remove_file(left);
        let _ = std::fs::remove_file(right);
    }

    #[test]
    fn equal_files_line_up() {
        let left = temp_file("same-l", "a\nb\n");
        let right = temp_file("same-r", "a\nb\n");
        let diff = build_diff(&left, &right);
        assert_eq!(diff.lines.len(), 2);
        assert!(diff.lines.iter().all(|line| line.kind == LineKind::Same));
        assert_eq!(diff.lines[1].left_no, Some(2));
        assert_eq!(diff.lines[1].right_no, Some(2));
        let _ = std::fs::remove_file(left);
        let _ = std::fs::remove_file(right);
    }

    fn line(kind: LineKind, text: &str) -> DiffLine {
        DiffLine {
            left_no: None,
            right_no: None,
            kind,
            text: text.to_string(),
            segments: None,
        }
    }

    #[test]
    fn long_same_runs_collapse_into_gaps() {
        let mut lines: Vec<DiffLine> = (0..10)
            .map(|ix| line(LineKind::Same, &format!("s{ix}")))
            .collect();
        lines.push(line(LineKind::Removed, "old"));
        lines.push(line(LineKind::Added, "new"));
        lines.extend((0..10).map(|ix| line(LineKind::Same, &format!("t{ix}"))));

        let rows = sections(&lines, 2, &HashSet::new());

        let gaps: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                SectionRow::Gap { start, len } => Some((*start, *len)),
                _ => None,
            })
            .collect();
        assert_eq!(gaps, vec![(0, 8), (14, 8)]);
        // 差异行本身与前后各 2 行上下文都要留着。
        assert!(rows.contains(&SectionRow::Line(10)));
        assert!(rows.contains(&SectionRow::Line(8)));
    }

    #[test]
    fn expanded_gap_shows_its_lines() {
        let mut lines: Vec<DiffLine> = (0..6)
            .map(|ix| line(LineKind::Same, &format!("s{ix}")))
            .collect();
        lines.push(line(LineKind::Added, "new"));
        let mut expanded = HashSet::new();
        expanded.insert(0);
        let rows = sections(&lines, 0, &expanded);
        assert_eq!(rows.first(), Some(&SectionRow::Line(0)));
        assert_eq!(rows.last(), Some(&SectionRow::Line(6)));
    }

    #[test]
    fn identical_files_stay_flat() {
        let lines: Vec<DiffLine> = (0..20)
            .map(|ix| line(LineKind::Same, &format!("s{ix}")))
            .collect();
        let rows = sections(&lines, 3, &HashSet::new());
        assert_eq!(rows.len(), 20);
        assert!(rows.iter().all(|row| matches!(row, SectionRow::Line(_))));
    }
}
