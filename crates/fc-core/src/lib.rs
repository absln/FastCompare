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
pub mod fsutil;
pub mod hexdiff;
pub mod image_diff;
pub mod image_info;
pub mod inline;
pub mod merge;
pub mod office;
pub mod ops;
pub mod preview;
pub mod streamdiff;
pub mod textfile;

use std::path::Path;

use serde::Serialize;

pub use align::{align_lines, Align, LineTag as AlignTag};
pub use binary::BinarySummary;
pub use crcache::{file_sha256, CrcCache};
pub use diff::{DiffOptions, Hunk, Stats, Tag, WsPolicy};
pub use dircmp::{DirNode, DirPage, DirProgress, DirSession, ScanSnapshot, ScanStore};
pub use dirdiff::{
    compare_dirs, ContentMode, DirEntry, DirOptions, DirReport, DirStats, Status as DirStatus,
};
pub use error::{Error, Result};
pub use hexdiff::{DiffRuns, HexCell, HexRow, HexSummary};
pub use image_info::{is_image, ImageInfo};
pub use inline::{inline_segments, Segment};
pub use merge::{merge, merge_files, render, MergeBlock, MergeKind, MergeResult};
pub use office::{docx_lines, docx_text, xlsx_diff, CellDelta, CellKind, MergeDelta, SheetDiff};
pub use ops::{copy as copy_entry, delete as delete_entry, move_entry, OpResult};
pub use preview::{preview, Preview};
pub use streamdiff::{diff_scans, LineReader, Pair, Scan};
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

#[derive(Debug, Clone, Serialize)]
pub struct TextReport {
    pub mode: &'static str,
    pub left: FileInfo,
    pub right: FileInfo,
    pub stats: Stats,
    pub hunks: Vec<Hunk>,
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
