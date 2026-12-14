//! 文件视图的分派：按文件类型挑一种比较方式，并把结果整理成界面能直接画的结构。
//!
//! Tauri 版把这件事放在前端做（文本 / Word / 表格 / 图片 / 十六进制各一套组件），
//! 这里做同样的事，但决定权在 Rust 侧，界面只负责画。

use std::path::{Path, PathBuf};

use fc_core::hexdiff::{self, HexRow, HexSummary};
use fc_core::image_info::{self, ImageInfo};
use fc_core::office::{self, SheetDiff};
use fc_core::Error;

use crate::model::{build_diff, diff_from_lines, FileDiff};

/// 十六进制视图一次取多少行（后面的靠「下一处差异」或翻页补）。
pub const HEX_PAGE: usize = 512;

pub struct ImageSide {
    pub path: PathBuf,
    pub info: Option<ImageInfo>,
    pub missing: bool,
}

pub struct HexData {
    pub summary: HexSummary,
    pub rows: Vec<HexRow>,
    pub start: usize,
}

pub enum FileView {
    /// 逐行对齐：纯文本、Word 正文都走这一条。
    Lines {
        kind: &'static str,
        diff: FileDiff,
    },
    /// 表格：单元格级差异。
    Sheet(SheetDiff),
    /// 图片：左右各自显示原图，附尺寸与体积。
    Image {
        left: ImageSide,
        right: ImageSide,
    },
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
                if sheet.truncated { "（已截断）" } else { "" }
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
                if hex.summary.identical { "完全相同" } else { "存在差异" },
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
        info: if exists { image_info::info(path).ok() } else { None },
        missing: !exists,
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
    let looks_image = (left_ok && image_info::is_image(left)) || (right_ok && image_info::is_image(right));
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
    match (hexdiff::summary(left, right), hexdiff::rows(left, right, 0, HEX_PAGE)) {
        (Ok(summary), Ok(rows)) => FileView::Hex(Box::new(HexData {
            summary,
            rows,
            start: 0,
        })),
        (Err(err), _) | (_, Err(err)) => FileView::Note(format!("二进制读取失败：{err}")),
    }
}

/// 十六进制视图翻页 / 跳转后重新取一段行。
pub fn hex_page(left: &Path, right: &Path, start: usize) -> Vec<HexRow> {
    hexdiff::rows(left, right, start, HEX_PAGE).unwrap_or_default()
}

/// 从 `from` 开始找下一处差异所在的十六进制行号。
pub fn hex_next_diff(left: &Path, right: &Path, from: usize) -> Option<usize> {
    hexdiff::jump(left, right, from, true).ok().flatten()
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
