//! Memory-lean diffing for very large text files.
//!
//! The ordinary pipeline maps both files and keeps a `&str` slice per line, so
//! a 1 GB pair costs 2 GB of address space before the diff even starts. This
//! module never maps anything: it streams the files once, keeps a 64-bit hash
//! per line plus a byte offset every [`CHECK_EVERY`] lines, diffs the hash
//! sequences, and re-reads only the lines it has to print.
//!
//! Scope is deliberate. It handles UTF-8 / UTF-8-BOM files under the plain,
//! whitespace and blank-line options but *not* `ignore_case` (case folding is
//! Unicode-aware in the main path and would change results) and not legacy
//! encodings, which need the whole buffer to decode. Anything outside that
//! window reports [`Probe::Fallback`] and the caller keeps using
//! [`crate::TextFile`].

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use similar::algorithms::Algorithm;
use similar::capture_diff_slices;

use crate::FileInfo;
use crate::detect;
use crate::diff::{DiffOptions, DiffResult, Hunk, Stats, Tag, WsPolicy, hunkify};
use crate::error::{Error, Result};
use crate::textfile::Eol;

/// Lines between two recorded byte offsets. Re-reading a window therefore
/// skips at most this many lines, which is nothing next to the I/O saved.
pub const CHECK_EVERY: usize = 4096;

/// A single line longer than this means the file is not line oriented enough
/// to be worth streaming; the mapped path deals with it instead.
const MAX_LINE: usize = 8 * 1024 * 1024;

/// How much of the head we sniff before deciding text vs binary vs fallback.
const HEAD: usize = 8192;

/// Result of looking at one file without mapping it.
pub enum Probe {
    Ready(Box<Scan>),
    /// Not plain text.
    Binary,
    /// Text, but not in a shape this module can stream (legacy encoding,
    /// UTF-16, a pathological single line, ...). Use the mapped path.
    Fallback,
}

/// What one streaming pass over a file produced.
pub struct Scan {
    pub path: PathBuf,
    pub size: u64,
    hashes: Vec<u64>,
    checkpoints: Vec<u64>,
    bom: usize,
    crlf: u64,
    lf: u64,
    cr: u64,
}

impl Scan {
    pub fn lines(&self) -> usize {
        self.hashes.len()
    }

    pub fn info(&self) -> FileInfo {
        let eol = match (self.lf > 0, self.crlf > 0, self.cr > 0) {
            (false, false, false) => Eol::None,
            (true, false, false) => Eol::Lf,
            (false, true, false) => Eol::Crlf,
            (false, false, true) => Eol::Cr,
            _ => Eol::Mixed,
        };
        FileInfo {
            path: self.path.display().to_string(),
            size: self.size,
            lines: self.lines(),
            encoding: if self.bom > 0 { "UTF-8 (BOM)" } else { "UTF-8" }.to_string(),
            eol: eol.label().to_string(),
            lossy: false,
        }
    }
}

pub enum Pair {
    Ready(Box<Scan>, Box<Scan>),
    Binary,
    Fallback,
}

/// Probe both sides. Binary wins over fallback: if either file is clearly not
/// text we want the byte comparison, not a slow mapped text read.
pub fn probe_pair(left: &Path, right: &Path, opts: &DiffOptions) -> Result<Pair> {
    let left = probe(left, opts)?;
    let right = probe(right, opts)?;

    match (left, right) {
        (Probe::Binary, _) | (_, Probe::Binary) => Ok(Pair::Binary),
        (Probe::Fallback, _) | (_, Probe::Fallback) => Ok(Pair::Fallback),
        (Probe::Ready(left), Probe::Ready(right)) => Ok(Pair::Ready(left, right)),
    }
}

pub fn probe(path: &Path, opts: &DiffOptions) -> Result<Probe> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();

    let mut head = [0u8; HEAD];
    let mut filled = 0;
    while filled < HEAD {
        let read = file.read(&mut head[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    let head = &head[..filled];

    // UTF-16 needs decoding, which needs the whole buffer.
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return Ok(Probe::Fallback);
    }
    if detect::looks_binary(head) {
        return Ok(Probe::Binary);
    }
    let bom = if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    if !utf8_prefix_is_clean(&head[bom.min(filled)..]) {
        // Legacy encoding: chardetng needs the whole file to guess.
        return Ok(Probe::Fallback);
    }
    // 次要差异要判断「归一化相同、原文不同」，而流式扫描只留了归一化后的
    // 哈希，分不出原文差别。开了归一化选项就交给映射路径，保证两条路
    // 给出完全一样的段（含 Minor），不出现「CLI 流式没有次要差异、界面有」。
    if opts.ignore_case || opts.ignore_blank || opts.ws != WsPolicy::None {
        return Ok(Probe::Fallback);
    }

    file.seek(SeekFrom::Start(0))?;
    scan(file, path.to_path_buf(), size, bom, opts)
}

fn scan(file: File, path: PathBuf, size: u64, bom: usize, opts: &DiffOptions) -> Result<Probe> {
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut line = Vec::with_capacity(4096);
    let mut hashes: Vec<u64> = Vec::new();
    let mut checkpoints: Vec<u64> = vec![0];
    let mut offset = 0u64;
    let mut first = true;
    let mut crlf = 0u64;
    let mut lf = 0u64;
    let mut cr = 0u64;

    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        if line.len() > MAX_LINE {
            return Ok(Probe::Fallback);
        }

        let mut body: &[u8] = &line;
        if first {
            first = false;
            if bom > 0 && body.len() >= bom {
                body = &body[bom..];
            }
        }

        let text = if let Some(stripped) = body.strip_suffix(b"\n") {
            if let Some(stripped) = stripped.strip_suffix(b"\r") {
                crlf += 1;
                stripped
            } else {
                lf += 1;
                stripped
            }
        } else {
            body
        };

        if std::str::from_utf8(text).is_err() {
            // A non-UTF-8 line we did not see in the head: hand over to the
            // decoder rather than silently mangling it.
            return Ok(Probe::Fallback);
        }
        cr += text.iter().filter(|byte| **byte == b'\r').count() as u64;

        hashes.push(hash_line(text, opts));
        offset += read as u64;
        if hashes.len().is_multiple_of(CHECK_EVERY) {
            checkpoints.push(offset);
        }
    }

    Ok(Probe::Ready(Box::new(Scan {
        path,
        size,
        hashes,
        checkpoints,
        bom,
        crlf,
        lf,
        cr,
    })))
}

/// `from_utf8` on a prefix of a UTF-8 file can fail on the cut-off tail;
/// that is not evidence of a legacy encoding.
fn utf8_prefix_is_clean(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(err) => err.error_len().is_none(),
    }
}

fn hash_line(body: &[u8], opts: &DiffOptions) -> u64 {
    // 「忽略所有空白」要把行内空白也去掉：只按一端 trim 会让 `a b` / `a  b`
    // 算出不同哈希，流式比较与整份比较的结论就对不上（BUG-05）。
    let stripped: std::borrow::Cow<'_, [u8]> = match opts.ws {
        WsPolicy::None => std::borrow::Cow::Borrowed(body),
        WsPolicy::Trailing => std::borrow::Cow::Borrowed(trim_end(body)),
        WsPolicy::All => {
            if body.iter().any(|byte| matches!(byte, b' ' | b'\t')) {
                std::borrow::Cow::Owned(
                    body.iter()
                        .copied()
                        .filter(|byte| !matches!(byte, b' ' | b'\t'))
                        .collect::<Vec<u8>>(),
                )
            } else {
                std::borrow::Cow::Borrowed(body)
            }
        }
    };
    let trimmed: &[u8] = stripped.as_ref();

    // Word-at-a-time mixing with the length folded in. FNV is serial by
    // nature (one multiply per byte) and made the scan the slowest part of a
    // 1 GB run; this does eight bytes per step and still mixes every bit into
    // every byte of the result.
    let mut hash: u64 = 0x243f_6a88_85a3_08d3 ^ trimmed.len() as u64;
    let mut chunks = trimmed.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        hash = (hash ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        hash ^= hash >> 29;
    }

    let tail = chunks.remainder();
    if !tail.is_empty() {
        let mut word = 0u64;
        for (index, byte) in tail.iter().enumerate() {
            word |= (*byte as u64) << (8 * index);
        }
        hash = (hash ^ word).wrapping_mul(0xd6e8_feb8_6659_fd93);
        hash ^= tail.len() as u64;
    }

    hash ^= hash >> 32;
    hash
}

fn trim_end(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    &bytes[..end]
}

/// Diff two scans. Indices are line numbers, so the hunks are directly usable.
pub fn diff_scans(left: &Scan, right: &Scan) -> DiffResult {
    let old = &left.hashes;
    let new = &right.hashes;

    // Same head/tail trimming as the mapped path: it turns "one line inserted
    // at the top" into two comparisons per line instead of a 9 M x 9 M search.
    let max = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < max && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    let shared = max - prefix;
    while suffix < shared && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }

    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];

    let mut result = if old_mid.is_empty() && new_mid.is_empty() {
        let mut hunks = Vec::new();
        if !old.is_empty() {
            hunks.push(equal_hunk(0, old.len(), 0, new.len()));
        }
        DiffResult {
            hunks,
            stats: Stats::default(),
            left_lines: old.len(),
            right_lines: new.len(),
        }
    } else {
        let ops = capture_diff_slices(Algorithm::Myers, old_mid, new_mid);
        let inner = hunkify(&ops, old_mid.len(), new_mid.len(), &identity, &identity);

        let mut hunks = Vec::with_capacity(inner.hunks.len() + 2);
        if prefix > 0 {
            hunks.push(equal_hunk(0, prefix, 0, prefix));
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
            hunks.push(equal_hunk(
                old.len() - suffix,
                suffix,
                new.len() - suffix,
                suffix,
            ));
        }

        DiffResult {
            hunks,
            stats: inner.stats,
            left_lines: old.len(),
            right_lines: new.len(),
        }
    };

    result.left_lines = old.len();
    result.right_lines = new.len();
    result
}

fn equal_hunk(left_start: usize, left_len: usize, right_start: usize, right_len: usize) -> Hunk {
    Hunk {
        tag: Tag::Equal,
        left_start,
        left_len,
        right_start,
        right_len,
    }
}

fn identity(start: usize, len: usize) -> (usize, usize) {
    (start, len)
}

/// Pulls individual lines back out of a file using the scan's checkpoints.
///
/// Printing walks forward through the hunks, so the cursor usually never
/// moves backwards; when it does it jumps to the nearest checkpoint.
pub struct LineReader {
    reader: BufReader<File>,
    checkpoints: Vec<u64>,
    bom: usize,
    lines: usize,
    at: usize,
    positioned: bool,
    line: Vec<u8>,
}

impl LineReader {
    pub fn new(scan: &Scan) -> Result<Self> {
        Ok(Self {
            reader: BufReader::with_capacity(256 * 1024, File::open(&scan.path)?),
            checkpoints: scan.checkpoints.clone(),
            bom: scan.bom,
            lines: scan.lines(),
            at: 0,
            positioned: false,
            line: Vec::with_capacity(4096),
        })
    }

    pub fn lines(&self) -> usize {
        self.lines
    }

    pub fn line(&mut self, index: usize) -> Result<String> {
        if index >= self.lines {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("line {index} is past the end of the file"),
            )));
        }
        if !self.positioned || index < self.at {
            self.seek(index)?;
        }
        while self.at < index {
            self.next_line()?;
        }
        self.next_line()
    }

    fn seek(&mut self, index: usize) -> Result<()> {
        let checkpoint = index / CHECK_EVERY;
        let offset = self.checkpoints.get(checkpoint).copied().unwrap_or(0);
        self.reader.seek(SeekFrom::Start(offset))?;
        self.at = checkpoint * CHECK_EVERY;
        self.positioned = true;
        Ok(())
    }

    fn next_line(&mut self) -> Result<String> {
        self.line.clear();
        let read = self.reader.read_until(b'\n', &mut self.line)?;
        if read == 0 {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "file ended earlier than the scan said",
            )));
        }

        let mut body: &[u8] = &self.line;
        if self.at == 0 && self.bom > 0 && body.len() >= self.bom {
            body = &body[self.bom..];
        }
        if let Some(stripped) = body.strip_suffix(b"\n") {
            body = stripped.strip_suffix(b"\r").unwrap_or(stripped);
        }

        self.at += 1;
        match std::str::from_utf8(body) {
            Ok(text) => Ok(text.to_string()),
            Err(_) => Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "line is not valid UTF-8",
            ))),
        }
    }
}
