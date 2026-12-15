//! 文件视图的分派：按文件类型挑一种比较方式，并把结果整理成界面能直接画的结构。
//!
//! 早期的 Tauri 版把这件事放在前端做（文本 / Word / 表格 / 图片 / 十六进制各一套组件，已随 r24 移除），
//! 这里做同样的事，但决定权在 Rust 侧，界面只负责画。

use std::io::Read;
use std::path::{Path, PathBuf};

use fc_core::Error;
use fc_core::hexdiff::{self, HexRow, HexSummary};
use fc_core::image_info::{self, ImageInfo};
use fc_core::office::{self, SheetDiff};

use crate::model::{FileDiff, build_diff, diff_from_lines};

/// 十六进制视图一次取多少行（后面的靠「下一处差异」或翻页补）。
pub const HEX_PAGE: usize = 512;

pub struct ImageSide {
    pub path: PathBuf,
    pub info: Option<ImageInfo>,
    pub missing: bool,
}

pub struct HexData {
    /// 数据从哪来：磁盘上的一对文件，还是已经从归档里读出来的一对字节。
    pub source: HexSource,
    pub summary: HexSummary,
    pub rows: Vec<HexRow>,
    pub start: usize,
}

/// 十六进制视图的数据源。归档里的成员没有磁盘路径，只能拿着字节算。
#[derive(Clone)]
pub enum HexSource {
    Files(PathBuf, PathBuf),
    Bytes(Vec<u8>, Vec<u8>),
}

impl HexSource {
    pub fn summary(&self) -> HexSummary {
        match self {
            HexSource::Files(left, right) => {
                hexdiff::summary(left, right).unwrap_or_else(|_| hexdiff::summary_bytes(&[], &[]))
            }
            HexSource::Bytes(left, right) => hexdiff::summary_bytes(left, right),
        }
    }

    pub fn rows(&self, start: usize, count: usize) -> Vec<HexRow> {
        match self {
            HexSource::Files(left, right) => {
                hexdiff::rows(left, right, start, count).unwrap_or_default()
            }
            HexSource::Bytes(left, right) => hexdiff::rows_bytes(left, right, start, count),
        }
    }

    pub fn next_diff(&self, from: usize) -> Option<usize> {
        match self {
            HexSource::Files(left, right) => hexdiff::jump(left, right, from, true).ok().flatten(),
            HexSource::Bytes(left, right) => hexdiff::jump_bytes(left, right, from, true),
        }
    }
}

pub enum FileView {
    /// 逐行对齐：纯文本、Word 正文都走这一条。
    Lines { kind: &'static str, diff: FileDiff },
    /// 表格：单元格级差异。
    Sheet(SheetDiff),
    /// 图片：左右各自显示原图，附尺寸与体积。
    Image { left: ImageSide, right: ImageSide },
    /// 二进制：十六进制并排。
    Hex(Box<HexData>),
    /// 只有一句说明（缺文件、读不了等）。
    Note(String),
}

impl FileView {
    pub fn kind_label(&self) -> &'static str {
        match self {
            FileView::Lines { kind, .. } => kind,
            FileView::Sheet(_) => "表格",
            FileView::Image { .. } => "图片",
            FileView::Hex(_) => "二进制",
            FileView::Note(_) => "提示",
        }
    }

    pub fn summary(&self) -> String {
        match self {
            FileView::Lines { diff, .. } => diff.summary.clone(),
            FileView::Sheet(sheet) => format!(
                "{} 个工作表 · 不同 {}，仅左 {}，仅右 {}，相同 {}{}",
                sheet.sheets.len(),
                sheet.different,
                sheet.left_only,
                sheet.right_only,
                sheet.same,
                if sheet.truncated {
                    "（已截断）"
                } else {
                    ""
                }
            ),
            FileView::Image { left, right } => {
                let side = |label: &str, side: &ImageSide| match (&side.info, side.missing) {
                    (Some(info), _) => format!(
                        "{label} {}×{} {}",
                        info.width, info.height, info.format_label
                    ),
                    (None, true) => format!("{label} 缺失"),
                    _ => format!("{label} 无法读取"),
                };
                format!("{} · {}", side("左", left), side("右", right))
            }
            FileView::Hex(hex) => format!(
                "左 {} 字节 / 右 {} 字节 · {} · 差异 {} 字节 / {} 行{}",
                hex.summary.left_size,
                hex.summary.right_size,
                if hex.summary.identical {
                    "完全相同"
                } else {
                    "存在差异"
                },
                hex.summary.diff_bytes,
                hex.summary.diff_rows,
                match hex.summary.first_diff_offset {
                    Some(off) => format!(" · 首处差异 0x{off:08X}"),
                    None => String::new(),
                }
            ),
            FileView::Note(text) => text.clone(),
        }
    }
}

/// 判断一个已有文件是不是「文本」：打不开或被判定为二进制都不算。
fn is_text(path: &Path) -> bool {
    match fc_core::TextFile::open(path) {
        Ok(_) => true,
        Err(Error::Binary(_)) => false,
        Err(_) => false,
    }
}

fn image_side(path: &Path) -> ImageSide {
    let exists = path.is_file();
    ImageSide {
        path: path.to_path_buf(),
        info: if exists {
            image_info::info(path).ok()
        } else {
            None
        },
        missing: !exists,
    }
}

/// 一侧文件从哪来：磁盘上的文件，或归档里的一个成员。
#[derive(Clone, Debug)]
pub enum SideInput {
    Local(PathBuf),
    Member { archive: PathBuf, rel: String },
}

impl SideInput {
    /// 用来当标签 / 报错里显示的名字。
    pub fn label(&self) -> String {
        match self {
            SideInput::Local(path) => path.display().to_string(),
            SideInput::Member { archive, rel } => {
                format!(
                    "{} :: {rel}",
                    archive.file_name().unwrap_or_default().to_string_lossy()
                )
            }
        }
    }

    pub fn bytes(&self) -> Option<Vec<u8>> {
        match self {
            SideInput::Local(path) => std::fs::read(path).ok(),
            SideInput::Member { archive, rel } => {
                let mut source = fc_core::dirdiff::open_source(archive).ok()?;
                let mut reader = source.open(rel).ok()?;
                let mut out = Vec::new();
                reader.read_to_end(&mut out).ok()?;
                Some(out)
            }
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, SideInput::Local(_))
    }
}

/// 编辑过某些行之后重算：把内存里的改动套到读出来的行上，再逐行对齐。
/// 读不到（缺失、二进制）就退回原样比较，避免编辑把视图弄丢。
pub fn build_edited(left: &Path, right: &Path, overrides: &crate::edit::Overrides) -> FileView {
    if overrides.is_empty() {
        return build(left, right);
    }
    let (Some(left_lines), Some(right_lines)) =
        (crate::edit::lines_of(left), crate::edit::lines_of(right))
    else {
        return build(left, right);
    };
    let left_lines = crate::edit::apply(left_lines, &overrides.left);
    let right_lines = crate::edit::apply(right_lines, &overrides.right);
    let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
        || right_lines.len() > crate::model::ALIGN_LIMIT;
    FileView::Lines {
        kind: "文本",
        diff: diff_from_lines(left_lines, right_lines, truncated),
    }
}

/// 同 `build_edited`，但两侧可以是归档成员：按字节取出来再套改动。
pub fn build_edited_sides(
    left: SideInput,
    right: SideInput,
    overrides: &crate::edit::Overrides,
) -> FileView {
    if overrides.is_empty() {
        return build_sides(left, right);
    }
    let lines = |input: &SideInput| -> Option<Vec<String>> {
        let bytes = input.bytes()?;
        let file = fc_core::TextFile::from_bytes(PathBuf::from(input.label()), bytes).ok()?;
        Some(
            (0..file.line_count())
                .map(|ix| file.line(ix).to_string())
                .collect(),
        )
    };
    let (Some(left_lines), Some(right_lines)) = (lines(&left), lines(&right)) else {
        // 有一侧不是文本：改动没法套，退回原样比较。
        return build_sides(left, right);
    };
    let left_lines = crate::edit::apply(left_lines, &overrides.left);
    let right_lines = crate::edit::apply(right_lines, &overrides.right);
    let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
        || right_lines.len() > crate::model::ALIGN_LIMIT;
    FileView::Lines {
        kind: "文本",
        diff: diff_from_lines(left_lines, right_lines, truncated),
    }
}

/// 两侧都从磁盘来就直接走 `build`；只要有一侧在归档里，就按字节取出来再比较。
pub fn build_sides(left: SideInput, right: SideInput) -> FileView {
    if let (SideInput::Local(left), SideInput::Local(right)) = (&left, &right) {
        return build(left, right);
    }

    let left_bytes = left.bytes();
    let right_bytes = right.bytes();
    if left_bytes.is_none() && right_bytes.is_none() {
        return FileView::Note("两侧都读不到这个文件".to_string());
    }

    let lines_of = |input: &SideInput, bytes: &Option<Vec<u8>>| -> Option<Vec<String>> {
        let bytes = bytes.clone()?;
        let file = fc_core::TextFile::from_bytes(PathBuf::from(input.label()), bytes).ok()?;
        Some(
            (0..file.line_count())
                .map(|ix| file.line(ix).to_string())
                .collect(),
        )
    };
    let left_lines = lines_of(&left, &left_bytes);
    let right_lines = lines_of(&right, &right_bytes);

    if left_lines.is_none() && right_lines.is_none() {
        // 两边都不是文本：按字节做十六进制并排，和磁盘上的二进制一样。
        let bytes = || {
            (
                left_bytes.clone().unwrap_or_default(),
                right_bytes.clone().unwrap_or_default(),
            )
        };
        let (lb, rb) = bytes();
        return hex_view(HexSource::Bytes(lb, rb));
    }

    let left_lines = left_lines.unwrap_or_default();
    let right_lines = right_lines.unwrap_or_default();
    let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
        || right_lines.len() > crate::model::ALIGN_LIMIT;
    FileView::Lines {
        kind: "归档内文本",
        diff: diff_from_lines(left_lines, right_lines, truncated),
    }
}

/// 组合出要显示的文件视图。所有重活都在 `fc-core`，这里只做分派。
pub fn build(left: &Path, right: &Path) -> FileView {
    let left_ok = left.is_file();
    let right_ok = right.is_file();

    if !left_ok && !right_ok {
        return FileView::Note("两侧都没有这个文件".to_string());
    }

    // 图片：任意一侧是图片就走图片视图，另一侧缺失也能看出对比。
    let looks_image =
        (left_ok && image_info::is_image(left)) || (right_ok && image_info::is_image(right));
    if looks_image {
        return FileView::Image {
            left: image_side(left),
            right: image_side(right),
        };
    }

    // Word：段落按行对齐，和文本用同一套渲染。
    let looks_docx = (left_ok && office::is_docx(left)) || (right_ok && office::is_docx(right));
    if looks_docx {
        let read = |path: &Path, ok: bool| -> Vec<String> {
            if !ok {
                return Vec::new();
            }
            office::docx_lines(path).unwrap_or_else(|err| vec![format!("读取失败：{err}")])
        };
        let left_lines = read(left, left_ok);
        let right_lines = read(right, right_ok);
        let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
            || right_lines.len() > crate::model::ALIGN_LIMIT;
        return FileView::Lines {
            kind: "Word 文档",
            diff: diff_from_lines(left_lines, right_lines, truncated),
        };
    }

    // 表格：单元格 + 合并区域两级差异。
    let looks_xlsx = (left_ok && office::is_xlsx(left)) || (right_ok && office::is_xlsx(right));
    if looks_xlsx {
        return match office::xlsx_diff(left, right) {
            Ok(sheet) => FileView::Sheet(sheet),
            Err(err) => FileView::Note(format!("表格读取失败：{err}")),
        };
    }

    // 两边都是文本（或一侧缺失）：逐行对齐。
    let both_text = (!left_ok || is_text(left)) && (!right_ok || is_text(right));
    if both_text {
        return FileView::Lines {
            kind: "文本",
            diff: build_diff(left, right),
        };
    }

    // 剩下的是二进制：十六进制并排。
    hex_view(HexSource::Files(left.to_path_buf(), right.to_path_buf()))
}

/// 二进制视图的公共构造：先取摘要，再取第一屏行。
fn hex_view(source: HexSource) -> FileView {
    let summary = source.summary();
    let rows = source.rows(0, HEX_PAGE);
    FileView::Hex(Box::new(HexData {
        source,
        summary,
        rows,
        start: 0,
    }))
}

/// 十六进制视图翻页 / 跳转后重新取一段行（数据源可能是归档里的字节）。
pub fn hex_page(hex: &HexData, start: usize) -> Vec<HexRow> {
    hex.source.rows(start, HEX_PAGE)
}

/// 从 `from` 开始找下一处差异所在的十六进制行号。
pub fn hex_next_diff(hex: &HexData, from: usize) -> Option<usize> {
    hex.source.next_diff(from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp(name: &str, bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "fcmp-view-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let mut file = std::fs::File::create(&path).expect("temp file");
        file.write_all(bytes).expect("write");
        path
    }

    #[test]
    fn text_files_take_the_line_view() {
        let left = temp("a.txt", b"one\ntwo\n");
        let right = temp("b.txt", b"one\nTWO\n");
        match build(&left, &right) {
            FileView::Lines { kind, diff } => {
                assert_eq!(kind, "文本");
                // 改动的行按「删旧 + 增新」对齐，行数不一定等于文件行数。
                assert!(diff.lines.len() >= 2, "got {}", diff.lines.len());
            }
            other => panic!("expected lines, got {}", other.kind_label()),
        }
    }

    #[test]
    fn binary_files_take_the_hex_view() {
        let left = temp("a.bin", &[0u8, 1, 2, 3, 0, 255, 0, 7]);
        let right = temp("b.bin", &[0u8, 1, 2, 3, 0, 254, 0, 7]);
        match build(&left, &right) {
            FileView::Hex(hex) => {
                assert!(!hex.summary.identical);
                assert!(!hex.rows.is_empty());
            }
            other => panic!("expected hex, got {}", other.kind_label()),
        }
    }

    #[test]
    fn a_missing_side_still_shows_something() {
        let left = temp("only.txt", b"hello\n");
        let right = std::env::temp_dir().join("fcmp-view-does-not-exist.txt");
        let _ = std::fs::remove_file(&right);
        let view = build(&left, &right);
        assert_eq!(view.kind_label(), "文本");
        assert!(view.summary().contains("仅左侧"));
    }
}
