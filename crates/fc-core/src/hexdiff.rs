//! Hex view for binary pairs.
//!
//! One row is 16 bytes; the same offset on both sides, so a missing byte (one
//! file ran out) is an explicit hole rather than a shift. Nothing is mapped or
//! decoded: rows are read by offset, which keeps a 1 GB pair as cheap as the
//! 16 KiB the screen actually shows.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use serde::Serialize;

/// Bytes per row, the classic hex editor width.
pub const ROW_BYTES: usize = 16;
const CHUNK: usize = 1 << 20;
const SCAN_CHUNK: usize = 64 * 1024;
/// A window request never returns more than this many rows.
const MAX_WINDOW: usize = 4096;

#[derive(Debug, Clone, Serialize)]
pub struct HexSummary {
    pub left_size: u64,
    pub right_size: u64,
    pub identical: bool,
    pub first_diff_offset: Option<u64>,
    pub first_diff_row: Option<usize>,
    pub diff_bytes: u64,
    /// 16-byte rows that hold at least one differing byte.
    pub diff_rows: u64,
    pub total_rows: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct HexCell {
    /// `None` when the file ended before this byte.
    pub byte: Option<u8>,
    /// True when the other side has a different byte (or nothing) here.
    pub diff: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HexRow {
    pub index: usize,
    pub offset: u64,
    pub left: Vec<HexCell>,
    pub right: Vec<HexCell>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRuns {
    /// Half-open row ranges, merged over consecutive differing rows.
    pub runs: Vec<(usize, usize)>,
    /// True when the scan stopped at `limit` runs.
    pub truncated: bool,
}

fn total_rows(left: u64, right: u64) -> usize {
    let bytes = left.max(right);
    bytes.div_ceil(ROW_BYTES as u64) as usize
}

/// 十六进制行数：给已经读进内存的一对字节用。
pub fn len_rows(left: usize, right: usize) -> usize {
    total_rows(left as u64, right as u64)
}

/// 内存里的一对字节的摘要，语义与读文件的 `summary` 完全一致。
pub fn summary_bytes(left: &[u8], right: &[u8]) -> HexSummary {
    let span = left.len().max(right.len());
    let common = left.len().min(right.len());

    let mut first_diff_offset = None;
    let mut diff_bytes = 0u64;
    let mut diff_rows = 0u64;
    let mut last_dirty: Option<u64> = None;

    let mut i = 0usize;
    while i < span {
        let row_end = (i + ROW_BYTES).min(span);
        let mut dirty = false;
        for j in i..row_end {
            let differs = if j < common {
                left[j] != right[j]
            } else {
                true
            };
            if differs {
                diff_bytes += 1;
                dirty = true;
                if first_diff_offset.is_none() {
                    first_diff_offset = Some(j as u64);
                }
            }
        }
        if dirty {
            let row = (i as u64) / ROW_BYTES as u64;
            if last_dirty != Some(row) {
                diff_rows += 1;
                last_dirty = Some(row);
            }
        }
        i = row_end;
    }

    HexSummary {
        left_size: left.len() as u64,
        right_size: right.len() as u64,
        identical: diff_bytes == 0,
        first_diff_row: first_diff_offset.map(|off| (off / ROW_BYTES as u64) as usize),
        first_diff_offset,
        diff_bytes,
        diff_rows,
        total_rows: total_rows(left.len() as u64, right.len() as u64),
    }
}

/// 内存里的一对字节的十六进制行窗口。
pub fn rows_bytes(left: &[u8], right: &[u8], start: usize, count: usize) -> Vec<HexRow> {
    let total = len_rows(left.len(), right.len());
    let start = start.min(total);
    let end = start.saturating_add(count.min(MAX_WINDOW)).min(total);

    let mut out = Vec::with_capacity(end.saturating_sub(start));
    for index in start..end {
        let offset = index as u64 * ROW_BYTES as u64;
        let at = offset as usize;
        let l = left
            .get(at..(at + ROW_BYTES).min(left.len()))
            .unwrap_or(&[]);
        let r = right
            .get(at..(at + ROW_BYTES).min(right.len()))
            .unwrap_or(&[]);
        let width = l.len().max(r.len());

        let mut left_cells = Vec::with_capacity(width);
        let mut right_cells = Vec::with_capacity(width);
        for i in 0..width {
            let lb = l.get(i).copied();
            let rb = r.get(i).copied();
            left_cells.push(HexCell {
                byte: lb,
                diff: lb != rb,
            });
            right_cells.push(HexCell {
                byte: rb,
                diff: lb != rb,
            });
        }

        out.push(HexRow {
            index,
            offset,
            left: left_cells,
            right: right_cells,
        });
    }
    out
}

/// 内存里的一对字节，找 `from` 之后 / 之前的下一处差异所在行。
pub fn jump_bytes(left: &[u8], right: &[u8], from: usize, forward: bool) -> Option<usize> {
    let total = len_rows(left.len(), right.len());
    if total == 0 {
        return None;
    }
    let dirty = |row: usize| -> bool {
        let at = row * ROW_BYTES;
        let l = left
            .get(at..(at + ROW_BYTES).min(left.len()))
            .unwrap_or(&[]);
        let r = right
            .get(at..(at + ROW_BYTES).min(right.len()))
            .unwrap_or(&[]);
        let width = l.len().max(r.len());
        (0..width).any(|i| l.get(i) != r.get(i))
    };

    if forward {
        (from.saturating_add(1)..total).find(|row| dirty(*row))
    } else {
        (0..from.min(total)).rev().find(|row| dirty(*row))
    }
}

/// Full pass: sizes, byte count, first difference, and how many rows differ.
pub fn summary(left: &Path, right: &Path) -> io::Result<HexSummary> {
    let left_size = fs::metadata(left)?.len();
    let right_size = fs::metadata(right)?.len();
    let total = total_rows(left_size, right_size);

    let mut a = BufReader::with_capacity(CHUNK, File::open(left)?);
    let mut b = BufReader::with_capacity(CHUNK, File::open(right)?);
    let mut buf_a = vec![0u8; CHUNK];
    let mut buf_b = vec![0u8; CHUNK];

    let mut offset = 0u64;
    let mut first_diff_offset = None;
    let mut diff_bytes = 0u64;
    let mut diff_rows = 0u64;
    let mut last_dirty: Option<u64> = None;

    loop {
        let na = read_full(&mut a, &mut buf_a)?;
        let nb = read_full(&mut b, &mut buf_b)?;
        if na == 0 && nb == 0 {
            break;
        }
        let span = na.max(nb);
        let common = na.min(nb);

        let mut i = 0usize;
        while i < span {
            let row_end = (i + ROW_BYTES).min(span);
            let mut dirty = false;
            for j in i..row_end {
                let differs = if j < common {
                    buf_a[j] != buf_b[j]
                } else {
                    true
                };
                if differs {
                    diff_bytes += 1;
                    dirty = true;
                    if first_diff_offset.is_none() {
                        first_diff_offset = Some(offset + j as u64);
                    }
                }
            }
            if dirty {
                let row = (offset + i as u64) / ROW_BYTES as u64;
                if last_dirty != Some(row) {
                    diff_rows += 1;
                    last_dirty = Some(row);
                }
            }
            i = row_end;
        }
        offset += span as u64;
    }

    Ok(HexSummary {
        left_size,
        right_size,
        identical: diff_bytes == 0,
        first_diff_row: first_diff_offset.map(|off| (off / ROW_BYTES as u64) as usize),
        first_diff_offset,
        diff_bytes,
        diff_rows,
        total_rows: total,
    })
}

/// Rows `start .. start + count`, both sides at the same offsets.
pub fn rows(left: &Path, right: &Path, start: usize, count: usize) -> io::Result<Vec<HexRow>> {
    let left_size = fs::metadata(left)?.len();
    let right_size = fs::metadata(right)?.len();
    let total = total_rows(left_size, right_size);

    let start = start.min(total);
    let end = start.saturating_add(count.min(MAX_WINDOW)).min(total);

    let mut a = File::open(left)?;
    let mut b = File::open(right)?;
    let mut out = Vec::with_capacity(end - start);

    for index in start..end {
        let offset = index as u64 * ROW_BYTES as u64;
        let lb = read_at(&mut a, offset, ROW_BYTES)?;
        let rb = read_at(&mut b, offset, ROW_BYTES)?;
        let width = lb.len().max(rb.len());

        let mut left_cells = Vec::with_capacity(width);
        let mut right_cells = Vec::with_capacity(width);
        for i in 0..width {
            let l = lb.get(i).copied();
            let r = rb.get(i).copied();
            left_cells.push(HexCell {
                byte: l,
                diff: l != r,
            });
            right_cells.push(HexCell {
                byte: r,
                diff: l != r,
            });
        }

        out.push(HexRow {
            index,
            offset,
            left: left_cells,
            right: right_cells,
        });
    }

    Ok(out)
}

/// First differing row after `from` (`forward`) or before it (`backward`).
/// Scans in 64 KiB chunks, so jumping across a huge file stays linear in the
/// bytes it has to read and nothing more.
pub fn jump(left: &Path, right: &Path, from: usize, forward: bool) -> io::Result<Option<usize>> {
    let left_size = fs::metadata(left)?.len();
    let right_size = fs::metadata(right)?.len();
    let total = total_rows(left_size, right_size);
    if total == 0 {
        return Ok(None);
    }

    if forward {
        let start = from.saturating_add(1);
        if start >= total {
            return Ok(None);
        }
        scan_forward(left, right, start, total)
    } else {
        if from == 0 {
            return Ok(None);
        }
        scan_backward(left, right, from.min(total), left_size, right_size)
    }
}

fn scan_forward(
    left: &Path,
    right: &Path,
    start_row: usize,
    total: usize,
) -> io::Result<Option<usize>> {
    let mut a = BufReader::with_capacity(SCAN_CHUNK, File::open(left)?);
    let mut b = BufReader::with_capacity(SCAN_CHUNK, File::open(right)?);
    let start_off = start_row as u64 * ROW_BYTES as u64;
    a.seek(SeekFrom::Start(start_off))?;
    b.seek(SeekFrom::Start(start_off))?;

    let mut buf_a = vec![0u8; SCAN_CHUNK];
    let mut buf_b = vec![0u8; SCAN_CHUNK];
    let mut row = start_row;

    loop {
        if row >= total {
            return Ok(None);
        }
        let na = read_full(&mut a, &mut buf_a)?;
        let nb = read_full(&mut b, &mut buf_b)?;
        if na == 0 && nb == 0 {
            return Ok(None);
        }
        let span = na.max(nb);
        let common = na.min(nb);

        let mut i = 0usize;
        while i < span {
            let row_end = (i + ROW_BYTES).min(span);
            let dirty = (i..row_end).any(|j| {
                if j < common {
                    buf_a[j] != buf_b[j]
                } else {
                    true
                }
            });
            if dirty {
                return Ok(Some(row));
            }
            row += 1;
            if row >= total {
                return Ok(None);
            }
            i = row_end;
        }
    }
}

fn scan_backward(
    left: &Path,
    right: &Path,
    end_row: usize,
    left_size: u64,
    right_size: u64,
) -> io::Result<Option<usize>> {
    let mut a = File::open(left)?;
    let mut b = File::open(right)?;
    let mut end = end_row as u64 * ROW_BYTES as u64;

    while end > 0 {
        let start = end.saturating_sub(SCAN_CHUNK as u64);
        let len = (end - start) as usize;
        let ba = read_at(&mut a, start, len)?;
        let bb = read_at(&mut b, start, len)?;

        for r in (0..len / ROW_BYTES).rev() {
            let mut dirty = false;
            for j in 0..ROW_BYTES {
                let idx = r * ROW_BYTES + j;
                let at = start + idx as u64;
                let l = if at < left_size {
                    ba.get(idx).copied()
                } else {
                    None
                };
                let rr = if at < right_size {
                    bb.get(idx).copied()
                } else {
                    None
                };
                if l != rr {
                    dirty = true;
                    break;
                }
            }
            if dirty {
                return Ok(Some((start / ROW_BYTES as u64) as usize + r));
            }
        }
        end = start;
    }
    Ok(None)
}

/// Differing rows as merged runs, for reports and "print only what changed".
pub fn diff_runs(left: &Path, right: &Path, limit: usize) -> io::Result<DiffRuns> {
    let mut a = BufReader::with_capacity(CHUNK, File::open(left)?);
    let mut b = BufReader::with_capacity(CHUNK, File::open(right)?);
    let mut buf_a = vec![0u8; CHUNK];
    let mut buf_b = vec![0u8; CHUNK];

    let mut offset = 0u64;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut open: Option<usize> = None;
    let mut last_dirty: Option<usize> = None;
    let mut truncated = false;

    loop {
        let na = read_full(&mut a, &mut buf_a)?;
        let nb = read_full(&mut b, &mut buf_b)?;
        if na == 0 && nb == 0 {
            break;
        }
        let span = na.max(nb);
        let common = na.min(nb);

        let mut i = 0usize;
        while i < span {
            let row_end = (i + ROW_BYTES).min(span);
            let dirty = (i..row_end).any(|j| {
                if j < common {
                    buf_a[j] != buf_b[j]
                } else {
                    true
                }
            });
            if dirty {
                let row = ((offset + i as u64) / ROW_BYTES as u64) as usize;
                // Consecutive dirty rows belong to the same run; a gap closes it.
                if last_dirty != Some(row.wrapping_sub(1)) {
                    if let (Some(start), Some(last)) = (open, last_dirty) {
                        runs.push((start, last + 1));
                    }
                    if runs.len() >= limit {
                        truncated = true;
                        open = None;
                    } else {
                        open = Some(row);
                    }
                }
                last_dirty = Some(row);
            }
            i = row_end;
        }
        offset += span as u64;
    }

    if let (Some(start), Some(last)) = (open, last_dirty) {
        if runs.len() < limit {
            runs.push((start, last + 1));
        } else {
            truncated = true;
        }
    }

    Ok(DiffRuns { runs, truncated })
}

fn read_at(file: &mut File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    let mut filled = 0usize;
    while filled < len {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
}

fn read_full<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_summary_matches_a_hand_count() {
        let left = [0u8, 1, 2, 3];
        let right = [0u8, 9, 2, 3, 7];
        let summary = summary_bytes(&left, &right);
        assert_eq!(summary.left_size, 4);
        assert_eq!(summary.right_size, 5);
        assert!(!summary.identical);
        assert_eq!(summary.first_diff_offset, Some(1));
        // 偏移 1 不同，偏移 4 只有右侧有字节。
        assert_eq!(summary.diff_bytes, 2);
        assert_eq!(summary.diff_rows, 1);
        assert_eq!(summary.total_rows, 1);
    }

    #[test]
    fn identical_bytes_are_reported_clean() {
        let summary = summary_bytes(&[1, 2, 3], &[1, 2, 3]);
        assert!(summary.identical);
        assert_eq!(summary.first_diff_offset, None);
    }

    #[test]
    fn bytes_rows_pair_the_two_sides() {
        let left = [0xAAu8; 32];
        let mut right = [0xAAu8; 32];
        right[16] = 0xBB;
        let rows = rows_bytes(&left, &right, 0, 4);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].index, 1);
        assert_eq!(rows[1].offset, 16);
        assert!(rows[1].left[0].diff, "第二行第一个字节不同");
        assert_eq!(rows[1].right[0].byte, Some(0xBB));
        assert!(!rows[0].left[0].diff, "第一行相同");
    }

    #[test]
    fn a_short_side_leaves_holes() {
        let rows = rows_bytes(&[1u8, 2], &[1u8, 2, 3], 0, 1);
        assert_eq!(rows[0].left[2].byte, None);
        assert_eq!(rows[0].right[2].byte, Some(3));
        assert!(rows[0].left[2].diff);
    }

    #[test]
    fn jumping_lands_on_differing_rows() {
        let mut left = [0u8; 64];
        let mut right = [0u8; 64];
        right[20] = 1;
        right[40] = 1;
        left[10] = 2;
        // 有差异的行是 0、1、2，第 3 行干净。
        assert_eq!(
            jump_bytes(&left, &right, 0, true),
            Some(1),
            "从第 0 行往下是第 1 行"
        );
        assert_eq!(jump_bytes(&left, &right, 0, false), None);
        assert_eq!(jump_bytes(&left, &right, 3, true), None);
        // 一路往下的行号序列。
        let mut rows = Vec::new();
        let mut at = 0usize;
        while let Some(row) = jump_bytes(&left, &right, at, true) {
            rows.push(row);
            at = row;
        }
        assert_eq!(rows, vec![1, 2]);
    }
}
