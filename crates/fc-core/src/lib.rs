//! `fc-core`: the comparison engine behind both the CLI and the GUI.
//!
//! Layers:
//! - [`detect`] – encoding probing / binary detection
//! - [`textfile`] – memory-mapped, line-indexed view of a text file
//! - [`diff`] – line diff with normalisation options
//! - [`inline`] – character-level segmentation of changed line pairs
//! - [`binary`] – byte-level comparison for non-text inputs
//! - [`dirdiff`] – directory trees, including archives as trees
//! - [`archive`] – zip container as a [`dirdiff::Source`]

pub mod align;
pub mod archive;
pub mod binary;
pub mod crcache;
pub mod detect;
pub mod diff;
pub mod dircmp;
pub mod dirdiff;
pub mod error;
pub mod formats;
pub mod fsutil;
pub mod hexdiff;
pub mod htmltext;
pub mod image_diff;
pub mod image_info;
pub mod inline;
pub mod linefilter;
pub mod office;
pub mod ops;
pub mod pattern;
pub mod preview;
pub mod report;
pub mod streamdiff;
pub mod structview;
pub mod table;
pub mod tarsource;
pub mod textfile;

use std::path::Path;

use serde::Serialize;

pub use align::{Align, LineTag as AlignTag, align_lines};
pub use binary::BinarySummary;
pub use crcache::{CrcCache, file_sha256};
pub use diff::{DiffOptions, Hunk, Stats, Tag, WsPolicy};
pub use dircmp::{
    DirNode, DirPage, DirProgress, DirSession, ScanSnapshot, ScanStore, text_equivalent,
};
pub use dirdiff::{
    ContentMode, DirEntry, DirOptions, DirReport, DirStats, Status as DirStatus, compare_dirs,
    compare_dirs_limited,
};
pub use error::{Error, Result};
pub use hexdiff::{DiffRuns, HexCell, HexRow, HexSummary};
pub use image_info::{ImageInfo, is_image};
pub use inline::{Segment, inline_segments};
pub use linefilter::LineMatcher;
pub use office::{CellDelta, CellKind, MergeDelta, SheetDiff, docx_lines, docx_text, xlsx_diff};
pub use ops::{OpResult, copy as copy_entry, delete as delete_entry, move_entry};
pub use preview::{Preview, preview};
pub use streamdiff::{LineReader, Pair, Scan, diff_scans};
pub use textfile::{Eol, TextFile};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Text,
    Binary,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileInfo {
    pub path: String,
    pub size: u64,
    pub lines: usize,
    pub encoding: String,
    pub eol: String,
    pub lossy: bool,
}

impl FileInfo {
    pub fn of(file: &TextFile) -> Self {
        Self {
            path: file.path.display().to_string(),
            size: file.size,
            lines: file.line_count(),
            encoding: file.encoding.label(),
            eol: file.eol.label().to_string(),
            lossy: file.lossy,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct FinalNewline {
    pub left: bool,
    pub right: bool,
}

impl FinalNewline {
    pub fn of(left: &TextFile, right: &TextFile) -> Self {
        Self {
            left: left.ends_with_newline(),
            right: right.ends_with_newline(),
        }
    }

    /// 流式比较没有 `TextFile`，直接看两个文件的最后一个字节。
    pub fn of_paths(left: &Path, right: &Path) -> Self {
        Self {
            left: textfile::ends_with_newline_on_disk(left),
            right: textfile::ends_with_newline_on_disk(right),
        }
    }

    /// 两侧的行内容全同、只有「末尾有没有换行」不同——这类差异以前被吞成「完全相同」。
    pub fn differs(&self) -> bool {
        self.left != self.right
    }

    /// 「左有 · 右无」这种给人看的说法。
    pub fn label(&self) -> String {
        let word = |has: bool| if has { "有" } else { "无" };
        format!("末尾换行 左{} · 右{}", word(self.left), word(self.right))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TextReport {
    pub mode: &'static str,
    pub left: FileInfo,
    pub right: FileInfo,
    pub stats: Stats,
    pub hunks: Vec<Hunk>,
    pub final_newline: FinalNewline,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    Text(Box<TextReport>),
    Binary(BinarySummary),
}

pub fn text_report(left: &TextFile, right: &TextFile, opts: &DiffOptions) -> TextReport {
    let diff = diff::diff_files(left, right, opts);
    TextReport {
        mode: "text",
        left: FileInfo::of(left),
        right: FileInfo::of(right),
        stats: diff.stats,
        hunks: diff.hunks,
        final_newline: FinalNewline::of(left, right),
    }
}

pub fn compare_paths(left: &Path, right: &Path, opts: &DiffOptions, mode: Mode) -> Result<Outcome> {
    if mode == Mode::Binary {
        return Ok(Outcome::Binary(binary::compare(left, right)?));
    }

    match (TextFile::open(left), TextFile::open(right)) {
        (Ok(l), Ok(r)) => Ok(Outcome::Text(Box::new(text_report(&l, &r, opts)))),
        (Err(Error::Binary(_)), _) | (_, Err(Error::Binary(_))) => {
            Ok(Outcome::Binary(binary::compare(left, right)?))
        }
        (Err(err), _) | (_, Err(err)) => Err(err),
    }
}
