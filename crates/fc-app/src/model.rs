//! Everything the window shows, kept out of the GPUI layer.
//!
//! The GUI shell is thin on purpose: rows and diff lines are built here from
//! `fc-core` results, so the same state can be tested without opening a window
//! so any renderer (tests, the CLI report) can reuse the same shapes.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use fc_core::FinalNewline;
use fc_core::TextFile;
use fc_core::align::Align;
use fc_core::dircmp::DirSession;
use fc_core::dirdiff::Status;
use fc_core::inline::{Segment, inline_segments};

use crate::i18n::{trf, trs};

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

/// 目录行的一行该算哪种结论。
///
/// 口径（产品要求）：**内容一样就是一样**。扫描时判出的「次要差异」在目录行里
/// 只有一个来源——大小相同、逐字节校验也相同，只是修改时间对不上。时间差不是
/// 内容差异，比较工具要回答的是「有没有不同」，所以这里不把它算成差异；
/// 两侧的时间照旧在「修改时间」列里看得见。
pub fn row_verdict(status: Status, minor: bool) -> Verdict {
    let _ = minor;
    match status {
        Status::Same => Verdict::Same,
        Status::Different => Verdict::Different,
        Status::LeftOnly => Verdict::LeftOnly,
        Status::RightOnly => Verdict::RightOnly,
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
    /// CRC 档算出来的校验值（十六进制显示，没校验过就是空）。
    pub left_crc: Option<u32>,
    pub right_crc: Option<u32>,
    /// SHA 档算出来的摘要前缀（8 位十六进制），和 CRC 共用「摘要」列。
    pub left_sha: Option<String>,
    pub right_sha: Option<String>,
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
        // 内容一样就是一样：时间对不上不算差异（见 `row_verdict`）。
        let verdict = row_verdict(node.status, node.minor);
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
            left_crc: node.left_crc,
            right_crc: node.right_crc,
            left_sha: node.left_sha,
            right_sha: node.right_sha,
            open,
            children: node.children,
        });
        if open && out.len() < MAX_ROWS {
            walk(session, expanded, &node.rel, out);
        }
    }
}

/// Flatten every file in the session into one list, ignoring the tree shape.
///
/// 扁平视图就是 Beyond Compare 的 Flat View：不关心目录层级，把所有文件按
/// 「相对路径」铺成一列，人可以直接顺着扫差异。目录本身不出行（它的存在只是
/// 路径的一部分），深度统一为 0，名字用完整相对路径。
pub fn build_flat_rows(session: &mut DirSession, out: &mut Vec<TreeRow>) {
    out.clear();
    flat_walk(session, "", out);
}

fn flat_walk(session: &mut DirSession, dir: &str, out: &mut Vec<TreeRow>) {
    let mut subdirs: Vec<String> = Vec::new();
    let mut offset = 0usize;
    loop {
        let Ok(page) = session.children(dir, offset, PAGE) else {
            return;
        };
        let total = page.total;
        let got = page.entries.len();
        if got == 0 {
            break;
        }
        for node in page.entries {
            if node.is_dir {
                // 先记下来：同一层里先把文件铺完，再往下钻，读起来更像目录顺序。
                subdirs.push(node.rel.clone());
                continue;
            }
            if out.len() >= MAX_ROWS {
                return;
            }
            out.push(TreeRow {
                rel: node.rel.clone(),
                name: node.rel.clone(),
                depth: 0,
                is_dir: false,
                // 同 `walk`：内容一样就是一样，时间差不算差异。
                verdict: row_verdict(node.status, node.minor),
                left_size: node.left_size,
                right_size: node.right_size,
                left_mtime: node.left_mtime,
                right_mtime: node.right_mtime,
                left_crc: node.left_crc,
                right_crc: node.right_crc,
                left_sha: node.left_sha,
                right_sha: node.right_sha,
                open: false,
                children: node.children,
            });
        }
        offset += got;
        if offset >= total {
            break;
        }
    }
    for sub in subdirs {
        if out.len() >= MAX_ROWS {
            return;
        }
        flat_walk(session, &sub, out);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Same,
    /// 次要差异：忽略空白 / 大小写之后相同，原文不同。浅色显示，不算改动。
    Minor,
    Removed,
    Added,
    Note,
}

impl LineKind {
    /// 真正的内容改动（增 / 删）。`Same`、`Minor`、`Note` 都不是。
    pub fn is_change(self) -> bool {
        matches!(self, LineKind::Removed | LineKind::Added)
    }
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
    /// 「左 N 行 / 右 M 行」里的两个行数（大文件只比前一段时也是整份的行数）。
    pub left_total: usize,
    pub right_total: usize,
    /// 摘要前面的定语（「末尾换行不同 · 左有 / 右无 · 」这类），空串表示没有。
    pub prefix: String,
}

impl FileDiff {
    /// 按当前口径给摘要：`ignore_minor` 打开时，次要差异行按「相同」计，
    /// 摘要里不再出现「次要 N」。关掉时与构造时写下的摘要一字不差。
    pub fn summary_with(&self, ignore_minor: bool) -> String {
        // 不是逐行对比出来的摘要（「仅左侧 · 12 行」「二进制或不可读」）没有行数口径：
        // 原样照抄，别把它改写成计数句。
        if self.left_total == 0 {
            return self.summary.clone();
        }
        let added = self
            .lines
            .iter()
            .filter(|l| l.kind == LineKind::Added)
            .count();
        let removed = self
            .lines
            .iter()
            .filter(|l| l.kind == LineKind::Removed)
            .count();
        let real_minor = self
            .lines
            .iter()
            .filter(|l| l.kind == LineKind::Minor)
            .count();
        let mut same = self
            .lines
            .len()
            .saturating_sub(added + removed + real_minor);
        let minor = if ignore_minor {
            same += real_minor;
            0
        } else {
            real_minor
        };
        let (left, right) = (self.left_total, self.right_total);
        if minor > 0 {
            format!(
                "{}左 {left} 行 / 右 {right} 行 · 相同 {same}，左删 {removed}，右增 {added}，次要 {minor}",
                self.prefix
            )
        } else if ignore_minor && real_minor > 0 {
            format!(
                "{}左 {left} 行 / 右 {right} 行 · 相同 {same}，左删 {removed}，右增 {added}（已忽略 {real_minor} 行次要差异）",
                self.prefix
            )
        } else {
            format!(
                "{}左 {left} 行 / 右 {right} 行 · 相同 {same}，左删 {removed}，右增 {added}",
                self.prefix
            )
        }
    }
}

/// 分段视图的一行：真实的差异行，或一整段被折叠的相同行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionRow {
    /// 指向 `FileDiff::lines` 的下标。
    Line(usize),
    /// 左侧一行与右侧一行配成同一视觉行（一句话改动会同时出「左删 + 右增」两行，
    /// 各占一行会左右错开一格，看着像两条不相干的行）。
    Pair(usize, usize),
    /// 折叠掉的相同行：从 `start` 开始共 `len` 行，点它展开。
    Gap { start: usize, len: usize },
    /// 已经展开的相同行段：`start` 与 `len` 和对应的 `Gap` 一样，点它收回折叠态。
    /// 没有这条，展开一大段之后就再也收不回去，只能靠工具栏「收起全部」。
    Fold { start: usize, len: usize },
    /// 大段分批展开时，这一批后面还剩的那些相同行：`shown` 行已经铺出来，
    /// `total` 是这个折叠段一共有多少行。点它再铺一批，不必一次把几千行全塞进列表。
    More {
        start: usize,
        shown: usize,
        total: usize,
    },
}

/// 把「左一行 + 右一行」的改动配成同一视觉行：一段里连续的 `Removed` 块与
/// 紧随其后的 `Added` 块按顺序逐行配对（与行内字符高亮用的是同一套配对顺序），
/// 多出来的一侧照原样单独占一行。配不上的单侧行不丢，只是左右各自显示。
pub fn pair_sections(lines: &[DiffLine], rows: Vec<SectionRow>) -> Vec<SectionRow> {
    let mut out: Vec<SectionRow> = Vec::with_capacity(rows.len());
    let mut i = 0;
    while i < rows.len() {
        let mut left: Vec<usize> = Vec::new();
        while let Some(SectionRow::Line(ix)) = rows.get(i + left.len()) {
            match lines.get(*ix).map(|line| line.kind) {
                Some(LineKind::Removed) => left.push(*ix),
                _ => break,
            }
        }
        if left.is_empty() {
            out.push(rows[i]);
            i += 1;
            continue;
        }
        let mut right: Vec<usize> = Vec::new();
        while let Some(SectionRow::Line(ix)) = rows.get(i + left.len() + right.len()) {
            match lines.get(*ix).map(|line| line.kind) {
                Some(LineKind::Added) => right.push(*ix),
                _ => break,
            }
        }
        let pairs = left.len().min(right.len());
        for k in 0..pairs {
            out.push(SectionRow::Pair(left[k], right[k]));
        }
        for ix in left.iter().skip(pairs) {
            out.push(SectionRow::Line(*ix));
        }
        for ix in right.iter().skip(pairs) {
            out.push(SectionRow::Line(*ix));
        }
        i += left.len() + right.len();
    }
    out
}

/// 把逐行差异折成分段：差异行前后各留 `context` 行，中间大段相同折叠成 `Gap`。
/// `expanded` 里记着已展开的折叠段起点与**已经铺出多少行**（大段分批展开用），
/// 那些段从段首铺到那个行数，后面还有剩的就再给一行 `More` 让人接着展开。
pub fn sections(
    lines: &[DiffLine],
    context: usize,
    expanded: &HashMap<usize, usize>,
) -> Vec<SectionRow> {
    let mut keep = vec![false; lines.len()];
    let mut has_diff = false;
    for (ix, line) in lines.iter().enumerate() {
        if !line.kind.is_change() {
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
        push_gap(&mut out, start, len, expanded);
    }
    out
}

/// 「仅差异 / 仅相同」这类行筛选下的分段（UX-47）：命中的行照原样铺出来，
/// 被筛掉的连续行折成一条「⋯ N 行相同，点击展开」，点开就地把它们铺回来。
///
/// 以前这两种筛选是把不命中的行**直接扔掉**，一段几十行的相同内容在屏幕上
/// 连个痕迹都没有，看着像文件被截断了；折叠成一条窄条既保住了「只看差异」的
/// 干净，又能顺着上下文往下读。
pub fn filtered_sections(
    lines: &[DiffLine],
    keep_line: impl Fn(&DiffLine) -> bool,
    expanded: &HashMap<usize, usize>,
) -> Vec<SectionRow> {
    let keep: Vec<bool> = lines.iter().map(&keep_line).collect();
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
        push_gap(&mut out, start, ix - start, expanded);
    }
    out
}

/// 一段被折叠的相同行：没展开就是一条 `Gap`；展开过就先给一条「收起」把手，
/// 再铺出已经要了的那几行，后面还剩就压一条 `More` 让人接着展开。
fn push_gap(out: &mut Vec<SectionRow>, start: usize, len: usize, expanded: &HashMap<usize, usize>) {
    if len == 0 {
        return;
    }
    match expanded.get(&start).copied() {
        // 段首先给一条「收起」把手：展开一大段之后还能原地收回去。
        Some(shown) => {
            out.push(SectionRow::Fold { start, len });
            let shown = shown.min(len);
            for at in start..start + shown {
                out.push(SectionRow::Line(at));
            }
            // 这批没铺完：留一行「继续展开」，剩下的不硬塞进列表。
            if shown < len {
                out.push(SectionRow::More {
                    start,
                    shown,
                    total: len,
                });
            }
        }
        None => out.push(SectionRow::Gap { start, len }),
    }
}

/// Line-by-line view of two files: unchanged lines line up, removed lines sit on
/// the left number, added lines on the right one.
pub fn build_diff(
    left: &Path,
    right: &Path,
    algorithm: Align,
    opts: &fc_core::DiffOptions,
) -> FileDiff {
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
                    ..Default::default()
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
                ..Default::default()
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
    let mut diff = diff_from_lines(left_lines, right_lines, truncated, algorithm, opts);

    // 逐行全同、只有「末尾有没有换行」不同。目录视图按字节数判它是「不同」，
    // 文件视图若说「完全相同」，用户两边看到的结论就打架了。
    let ending = FinalNewline::of(&left_file, &right_file);
    if ending.differs() {
        let word = |has: bool| if has { trs("有") } else { trs("无") };
        diff.prefix = format!(
            "末尾换行不同 · 左{} / 右{} · ",
            word(ending.left),
            word(ending.right)
        );
        diff.summary = diff.summary_with(false);
        diff.lines.push(note(format!(
            "末尾换行不同：左侧{}、右侧{} —— 每行内容一样，只差文件最后一个换行符",
            word(ending.left),
            word(ending.right)
        )));
    }
    diff
}

/// 把两段文本按行对齐成 `FileDiff`；Word 段落、docx 正文等非纯文本来源也走这里。
pub fn diff_from_lines(
    left_lines: Vec<String>,
    right_lines: Vec<String>,
    truncated: bool,
    algorithm: Align,
    opts: &fc_core::DiffOptions,
) -> FileDiff {
    let (left_lines, right_lines) = (trim_tail(left_lines), trim_tail(right_lines));
    let left_slice = &left_lines[..left_lines.len().min(ALIGN_LIMIT)];
    let right_slice = &right_lines[..right_lines.len().min(ALIGN_LIMIT)];

    let mut lines = align(left_slice, right_slice, algorithm, opts);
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
    let minor = lines.iter().filter(|l| l.kind == LineKind::Minor).count();

    let summary = if minor > 0 {
        format!(
            "左 {} 行 / 右 {} 行 · 相同 {}，左删 {}，右增 {}，次要 {}",
            left_lines.len(),
            right_lines.len(),
            lines.len() - added - removed - minor,
            removed,
            added,
            minor
        )
    } else {
        format!(
            "左 {} 行 / 右 {} 行 · 相同 {}，左删 {}，右增 {}",
            left_lines.len(),
            right_lines.len(),
            lines.len() - added - removed,
            removed,
            added
        )
    };

    FileDiff {
        summary,
        lines,
        left_total: left_lines.len(),
        right_total: right_lines.len(),
        prefix: String::new(),
    }
}

/// 大文件：只读开头 1 MB 参与对比，避免把 1 GB 级文本整份铺成行数组。
pub fn diff_head(
    left: &Path,
    right: &Path,
    algorithm: Align,
    opts: &fc_core::DiffOptions,
) -> FileDiff {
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
    let mut diff = diff_from_lines(left_lines, right_lines, false, algorithm, opts);
    diff.prefix = trf(format!("{} 行以内 · ", ALIGN_LIMIT));
    diff.summary = diff.summary_with(false);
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

/// 按行对齐：算法交给 `fc_core::align`（标准 LCS / Myers / Patience），这里只把
/// `(左行号, 右行号, 标签)` 翻成带文本的 `DiffLine`。
///
/// 开了忽略空白 / 大小写时，配对用归一化后的行，文本仍取原文；配上对而原文
/// 不同的那几行就是「次要差异」（`LineKind::Minor`）。
fn align(
    left: &[String],
    right: &[String],
    algorithm: Align,
    opts: &fc_core::DiffOptions,
) -> Vec<DiffLine> {
    let plain = opts.plain();
    let (left_keys, right_keys);
    let (left_pick, right_pick): (&[String], &[String]) = if plain {
        (left, right)
    } else {
        left_keys = left
            .iter()
            .map(|line| fc_core::diff::normalized_line(line, opts).into_owned())
            .collect::<Vec<_>>();
        right_keys = right
            .iter()
            .map(|line| fc_core::diff::normalized_line(line, opts).into_owned())
            .collect::<Vec<_>>();
        (&left_keys, &right_keys)
    };

    fc_core::align::align_lines(left_pick, right_pick, algorithm)
        .into_iter()
        .map(|(left_no, right_no, tag)| {
            let (kind, text) = match tag {
                fc_core::align::LineTag::Same => {
                    let (l, r) = (left_no.unwrap(), right_no.unwrap());
                    let kind = if left[l] == right[r] {
                        LineKind::Same
                    } else {
                        LineKind::Minor
                    };
                    (kind, left[l].clone())
                }
                fc_core::align::LineTag::Removed => {
                    (LineKind::Removed, left[left_no.unwrap()].clone())
                }
                fc_core::align::LineTag::Added => {
                    (LineKind::Added, right[right_no.unwrap()].clone())
                }
            };
            DiffLine {
                left_no: left_no.map(|ix| ix + 1),
                right_no: right_no.map(|ix| ix + 1),
                kind,
                text,
                segments: None,
            }
        })
        .collect()
}
/// 手动对齐（O10）：把用户点名的「左第 L 行 ↔ 右第 R 行」摆成相邻的两行。
///
/// 分段视图本来就会把紧挨着的「左删 + 右增」配成同一个 `Pair` 行，所以这里只需要
/// 把那两行挪到一起：同一个 hunk、一行显示、概览条刻度与 ▲▼ 跳转自然跟着变。
/// 已经对上的行（`Same`）、或者不是「删 / 增」的组合一律不动，挪不动就如实跳过。
/// 返回成功移动的条数。
pub fn apply_pins(diff: &mut FileDiff, pins: &[(usize, usize)]) -> usize {
    let mut moved = 0usize;
    for &(left0, right0) in pins {
        let Some(li) = diff.lines.iter().position(|line| {
            line.left_no == Some(left0 + 1)
                && matches!(line.kind, LineKind::Removed | LineKind::Same)
        }) else {
            continue;
        };
        let Some(ri) = diff.lines.iter().position(|line| {
            line.right_no == Some(right0 + 1)
                && matches!(line.kind, LineKind::Added | LineKind::Same)
        }) else {
            continue;
        };
        if li == ri
            || diff.lines[li].kind != LineKind::Removed
            || diff.lines[ri].kind != LineKind::Added
        {
            continue;
        }
        let right = diff.lines.remove(ri);
        let at = if ri < li { li - 1 } else { li };
        diff.lines.insert(at + 1, right);
        moved += 1;
    }
    if moved > 0 {
        // 顺序变了，行内字符高亮得按新的配对重算。
        pair_inline(&mut diff.lines);
    }
    moved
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
    fn a_missing_final_newline_is_called_out() {
        let left = temp_file("end-l", "a\nb\nc\n");
        let right = temp_file("end-r", "a\nb\nc");

        let diff = build_diff(
            &left,
            &right,
            Align::Standard,
            &fc_core::DiffOptions::default(),
        );

        // 每行都一样，不能凭空造出「新增/删除」行，必须靠一行提示说清楚。
        assert!(diff.lines.iter().all(|line| line.kind != LineKind::Added));
        assert!(diff.lines.iter().all(|line| line.kind != LineKind::Removed));
        let tail = diff.lines.last().expect("末尾提示");
        assert_eq!(tail.kind, LineKind::Note);
        assert!(tail.text.contains("末尾换行不同"), "{}", tail.text);
        assert!(diff.summary.starts_with("末尾换行不同"), "{}", diff.summary);

        let _ = std::fs::remove_file(left);
        let _ = std::fs::remove_file(right);
    }

    #[test]
    fn a_changed_line_shows_on_both_sides() {
        let left = temp_file("l", "one\ntwo\nthree\n");
        let right = temp_file("r", "one\nTWO\nthree\n");

        let diff = build_diff(
            &left,
            &right,
            Align::Standard,
            &fc_core::DiffOptions::default(),
        );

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
        assert!(diff.summary.contains("右增 1"), "{}", diff.summary);

        let _ = std::fs::remove_file(left);
        let _ = std::fs::remove_file(right);
    }

    /// 大文件走「只比开头」：正常出差异，并明确说明只比了前几行。
    #[test]
    fn the_head_of_a_big_file_is_enough() {
        let big = "line\n".repeat(4_000) + "tail\n";
        let left = temp_file("big-l", &big);
        let right = temp_file("big-r", &big.replace("tail", "TAIL"));

        let diff = diff_head(
            &left,
            &right,
            Align::Standard,
            &fc_core::DiffOptions::default(),
        );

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
        let diff = build_diff(
            &left,
            &right,
            Align::Standard,
            &fc_core::DiffOptions::default(),
        );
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

        let rows = sections(&lines, 2, &HashMap::new());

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
        // 折叠态没有「收起」把手。
        assert!(
            !rows
                .iter()
                .any(|row| matches!(row, SectionRow::Fold { .. }))
        );
    }

    #[test]
    fn expanded_gap_shows_its_lines() {
        let mut lines: Vec<DiffLine> = (0..6)
            .map(|ix| line(LineKind::Same, &format!("s{ix}")))
            .collect();
        lines.push(line(LineKind::Added, "new"));
        let mut expanded = HashMap::new();
        expanded.insert(0, usize::MAX);
        let rows = sections(&lines, 0, &expanded);
        // 段首是「收起」把手，接着才是展开的相同行；铺完了就没有「继续展开」。
        assert_eq!(rows.first(), Some(&SectionRow::Fold { start: 0, len: 6 }));
        assert_eq!(rows.get(1), Some(&SectionRow::Line(0)));
        assert_eq!(rows.last(), Some(&SectionRow::Line(6)));
        assert!(
            !rows
                .iter()
                .any(|row| matches!(row, SectionRow::More { .. }))
        );
    }

    #[test]
    fn only_differences_folds_the_filtered_runs_instead_of_dropping_them() {
        // 「仅差异」：命中的行铺出来，被筛掉的相同行留一条可展开的窄条（UX-47）。
        let mut lines: Vec<DiffLine> = (0..3)
            .map(|ix| line(LineKind::Same, &format!("s{ix}")))
            .collect();
        lines.push(line(LineKind::Removed, "old"));
        lines.push(line(LineKind::Added, "new"));
        lines.extend((0..4).map(|ix| line(LineKind::Same, &format!("t{ix}"))));
        lines.push(line(LineKind::Minor, "  m"));

        let rows = filtered_sections(&lines, |line| line.kind.is_change(), &HashMap::new());

        assert_eq!(
            rows,
            vec![
                SectionRow::Gap { start: 0, len: 3 },
                SectionRow::Line(3),
                SectionRow::Line(4),
                SectionRow::Gap { start: 5, len: 5 },
            ]
        );
    }

    #[test]
    fn a_filtered_run_opens_and_closes_like_a_section_gap() {
        let mut lines: Vec<DiffLine> = (0..4)
            .map(|ix| line(LineKind::Same, &format!("s{ix}")))
            .collect();
        lines.push(line(LineKind::Added, "new"));
        let mut expanded = HashMap::new();
        expanded.insert(0, usize::MAX);

        let rows = filtered_sections(&lines, |line| line.kind.is_change(), &expanded);

        // 展开过就先给「收起」把手，再铺出这几行；筛选没动的那行照常在。
        assert_eq!(rows.first(), Some(&SectionRow::Fold { start: 0, len: 4 }));
        assert_eq!(rows.get(1), Some(&SectionRow::Line(0)));
        assert_eq!(rows.get(4), Some(&SectionRow::Line(3)));
        assert_eq!(rows.last(), Some(&SectionRow::Line(4)));
    }

    #[test]
    fn no_line_passes_the_filter_leaves_one_fold_over_the_whole_file() {
        // 两份文件完全一样时切到「仅差异」：不留一片空白，而是整篇折成一条
        // 「第 1–N 行相同」，点开就能看（以前是直接空列表）。
        let lines: Vec<DiffLine> = (0..12)
            .map(|ix| line(LineKind::Same, &format!("s{ix}")))
            .collect();

        let rows = filtered_sections(&lines, |line| line.kind.is_change(), &HashMap::new());

        assert_eq!(rows, vec![SectionRow::Gap { start: 0, len: 12 }]);
    }

    #[test]
    fn only_same_filter_folds_the_changed_runs_too() {
        let lines = vec![line(LineKind::Added, "new"), line(LineKind::Same, "same")];

        let rows = filtered_sections(&lines, |line| !line.kind.is_change(), &HashMap::new());

        assert_eq!(
            rows,
            vec![SectionRow::Gap { start: 0, len: 1 }, SectionRow::Line(1),]
        );
    }

    #[test]
    fn a_long_gap_opens_in_batches() {
        // 200 行一铺：铺到哪、剩下多少都要说清楚，剩下的一次都不铺。
        let mut lines: Vec<DiffLine> = (0..1000)
            .map(|ix| line(LineKind::Same, &format!("s{ix}")))
            .collect();
        // 末尾一行差异，前面 1000 行才会成为一个真的折叠段。
        lines.push(line(LineKind::Added, "new"));
        let mut expanded = HashMap::new();
        expanded.insert(0, 200);
        let rows = sections(&lines, 0, &expanded);
        // 段首把手 + 200 行 + 「继续展开」+ 末尾那行差异。
        assert_eq!(
            rows.first(),
            Some(&SectionRow::Fold {
                start: 0,
                len: 1000
            })
        );
        assert_eq!(rows.get(1), Some(&SectionRow::Line(0)));
        assert_eq!(rows.get(200), Some(&SectionRow::Line(199)));
        assert_eq!(
            rows.get(201),
            Some(&SectionRow::More {
                start: 0,
                shown: 200,
                total: 1000
            })
        );
        assert_eq!(rows.last(), Some(&SectionRow::Line(1000)));
        assert_eq!(rows.len(), 203);
    }

    #[test]
    fn identical_files_stay_flat() {
        let lines: Vec<DiffLine> = (0..20)
            .map(|ix| line(LineKind::Same, &format!("s{ix}")))
            .collect();
        let rows = sections(&lines, 3, &HashMap::new());
        assert_eq!(rows.len(), 20);
        assert!(rows.iter().all(|row| matches!(row, SectionRow::Line(_))));
    }

    #[test]
    fn a_changed_line_is_one_row_on_both_sides() {
        // 一句改动 = 左删一行 + 右增一行，配对后只占一个视觉行。
        let lines = vec![
            line(LineKind::Same, "same"),
            line(LineKind::Removed, "old"),
            line(LineKind::Added, "new"),
            line(LineKind::Same, "tail"),
        ];
        let flat: Vec<SectionRow> = (0..lines.len()).map(SectionRow::Line).collect();
        let rows = pair_sections(&lines, flat);
        assert_eq!(
            rows,
            vec![
                SectionRow::Line(0),
                SectionRow::Pair(1, 2),
                SectionRow::Line(3),
            ]
        );
    }

    #[test]
    fn unequal_blocks_pair_what_they_can_and_keep_the_rest() {
        // 左侧删两行、右侧增一行：配一对，剩下那行单独占一行（不能丢）。
        let lines = vec![
            line(LineKind::Removed, "old-1"),
            line(LineKind::Removed, "old-2"),
            line(LineKind::Added, "new-1"),
        ];
        let flat: Vec<SectionRow> = (0..lines.len()).map(SectionRow::Line).collect();
        let rows = pair_sections(&lines, flat);
        assert_eq!(rows, vec![SectionRow::Pair(0, 2), SectionRow::Line(1)]);

        // 反过来：增两行、删一行。
        let lines = vec![
            line(LineKind::Removed, "old"),
            line(LineKind::Added, "new-1"),
            line(LineKind::Added, "new-2"),
        ];
        let flat: Vec<SectionRow> = (0..lines.len()).map(SectionRow::Line).collect();
        let rows = pair_sections(&lines, flat);
        assert_eq!(rows, vec![SectionRow::Pair(0, 1), SectionRow::Line(2)]);
    }

    #[test]
    fn pins_pull_a_named_pair_into_one_row() {
        // 左侧删两行、右侧增两行，本来按顺序配成 (0,1)(2,3)；手动点名 (0,3) 之后
        // 左 0 与右 3 必须落成一行，剩下两行照旧各占一行（数量不能丢）。
        let mut lines = vec![
            DiffLine {
                left_no: Some(1),
                right_no: None,
                kind: LineKind::Removed,
                text: "old-1".into(),
                segments: None,
            },
            DiffLine {
                left_no: Some(2),
                right_no: None,
                kind: LineKind::Removed,
                text: "old-2".into(),
                segments: None,
            },
            DiffLine {
                left_no: None,
                right_no: Some(1),
                kind: LineKind::Added,
                text: "new-1".into(),
                segments: None,
            },
            DiffLine {
                left_no: None,
                right_no: Some(2),
                kind: LineKind::Added,
                text: "new-2".into(),
                segments: None,
            },
        ];
        let mut diff = FileDiff {
            lines: std::mem::take(&mut lines),
            summary: String::new(),
            ..Default::default()
        };
        assert_eq!(apply_pins(&mut diff, &[(0, 1)]), 1);

        let flat: Vec<SectionRow> = (0..diff.lines.len()).map(SectionRow::Line).collect();
        let rows = pair_sections(&diff.lines, flat);
        assert!(
            rows.contains(&SectionRow::Pair(0, 1)),
            "左第 1 行要和右第 2 行组成一行：{rows:?}"
        );
        assert_eq!(diff.lines.len(), 4, "只换顺序，不增不减");
        // 找到不着的行号：跳过，不报错、不改动。
        assert_eq!(apply_pins(&mut diff, &[(99, 99)]), 0);
        // 两侧本来就对上的行（Same）：不用钉，也不挪。
        let mut same = FileDiff {
            lines: vec![DiffLine {
                left_no: Some(1),
                right_no: Some(1),
                kind: LineKind::Same,
                text: "same".into(),
                segments: None,
            }],
            summary: String::new(),
            ..Default::default()
        };
        assert_eq!(apply_pins(&mut same, &[(0, 0)]), 0);
    }

    #[test]
    fn gaps_and_notes_are_left_alone_when_pairing() {
        let lines = vec![
            line(LineKind::Same, "same"),
            line(LineKind::Note, "note"),
            line(LineKind::Removed, "old"),
            line(LineKind::Added, "new"),
        ];
        let flat = vec![
            SectionRow::Line(0),
            SectionRow::Line(1),
            SectionRow::Line(2),
            SectionRow::Line(3),
            SectionRow::Gap { start: 4, len: 9 },
        ];
        let rows = pair_sections(&lines, flat);
        assert_eq!(
            rows,
            vec![
                SectionRow::Line(0),
                SectionRow::Line(1),
                SectionRow::Pair(2, 3),
                SectionRow::Gap { start: 4, len: 9 },
            ]
        );
    }
}
