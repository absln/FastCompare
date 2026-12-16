//! A line-indexed view over a text file.
//!
//! Small files are read into memory; large files are memory-mapped so that the
//! UI can pull a window of lines without loading the whole file into the heap.
//! Non-UTF-8 content is decoded once into UTF-8 bytes (the only representation
//! the rest of the crate ever sees).

use std::fs::File;
use std::path::{Path, PathBuf};

use memmap2::Mmap;

use crate::detect::{self, EncodingKind};
use crate::error::{Error, Result};

/// Above this size we map the file instead of reading it into a `Vec`.
const MMAP_THRESHOLD: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eol {
    Lf,
    Crlf,
    Cr,
    Mixed,
    /// No line terminator found at all.
    None,
}

impl Eol {
    pub fn label(self) -> &'static str {
        match self {
            Eol::Lf => "LF",
            Eol::Crlf => "CRLF",
            Eol::Cr => "CR",
            Eol::Mixed => "mixed",
            Eol::None => "none",
        }
    }
}

enum Data {
    Mapped(Mmap),
    Owned(Vec<u8>),
}

impl Data {
    fn as_slice(&self) -> &[u8] {
        match self {
            Data::Mapped(map) => &map[..],
            Data::Owned(vec) => &vec[..],
        }
    }
}

#[derive(Debug)]
enum Plan {
    /// Keep the bytes as they are; skip a BOM of the given length.
    Raw { base: usize, kind: EncodingKind },
    /// Bytes are not valid UTF-8 and must be decoded.
    Decode,
}

pub struct TextFile {
    pub path: PathBuf,
    data: Data,
    base: usize,
    pub encoding: EncodingKind,
    pub eol: Eol,
    pub lossy: bool,
    pub size: u64,
    line_starts: Vec<usize>,
}

impl TextFile {
    pub fn open(path: &Path) -> Result<Self> {
        let meta = std::fs::metadata(path)?;
        let size = meta.len();

        let data = if size > MMAP_THRESHOLD {
            let file = File::open(path)?;
            // Safety: the mapping is read-only and lives as long as `self`.
            Data::Mapped(unsafe { Mmap::map(&file)? })
        } else {
            Data::Owned(std::fs::read(path)?)
        };

        Self::from_data(data, path.to_path_buf(), size)
    }

    /// Build a text view from bytes we synthesized ourselves (for example the
    /// paragraphs pulled out of a `.docx`), so synthesized documents go through
    /// exactly the same diff and viewport code as real files.
    pub fn from_bytes(path: PathBuf, bytes: Vec<u8>) -> Result<Self> {
        let size = bytes.len() as u64;
        Self::from_data(Data::Owned(bytes), path, size)
    }

    fn from_data(data: Data, path: PathBuf, size: u64) -> Result<Self> {
        let plan = {
            let bytes = data.as_slice();
            if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                Plan::Raw {
                    base: 3,
                    kind: EncodingKind::Utf8Bom,
                }
            } else if detect::is_utf8(bytes) {
                Plan::Raw {
                    base: 0,
                    kind: EncodingKind::Utf8,
                }
            } else {
                Plan::Decode
            }
        };

        let (data, base, encoding, lossy) = match plan {
            Plan::Raw { base, kind } => (data, base, kind, false),
            Plan::Decode => {
                let decoded = detect::decode(data.as_slice());
                (Data::Owned(decoded.bytes), 0, decoded.kind, decoded.lossy)
            }
        };

        if data.as_slice().is_empty() && size > 0 {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "decoder produced an empty buffer",
            )));
        }

        if detect::looks_binary(data.as_slice()) {
            return Err(Error::Binary(path));
        }

        let slice = &data.as_slice()[base..];
        let eol = detect_eol(slice);
        let line_starts = index_lines(slice);

        Ok(Self {
            path,
            data,
            base,
            encoding,
            eol,
            lossy,
            size,
            line_starts,
        })
    }

    fn bytes(&self) -> &[u8] {
        &self.data.as_slice()[self.base..]
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// 文件最后一个字节是不是换行符。`a\nb\nc` 与 `a\nb\nc\n` 的行数、每行文本
    /// 都一样，区别只在这里——不单独判断就会把两份不同的文件判成「完全相同」。
    pub fn ends_with_newline(&self) -> bool {
        matches!(self.bytes().last(), Some(b'\n' | b'\r'))
    }

    /// Byte span of line `idx`, terminators excluded.
    pub fn line_span(&self, idx: usize) -> (usize, usize) {
        let slice = self.bytes();
        let start = match self.line_starts.get(idx) {
            Some(start) => *start,
            None => return (0, 0),
        };
        let mut end = match self.line_starts.get(idx + 1) {
            Some(next) => *next,
            None => slice.len(),
        };
        if end > start && slice[end - 1] == b'\n' {
            end -= 1;
            if end > start && slice[end - 1] == b'\r' {
                end -= 1;
            }
        }
        (start, end)
    }

    pub fn line(&self, idx: usize) -> &str {
        let (start, end) = self.line_span(idx);
        let slice = self.bytes();
        // The buffer is UTF-8 by construction (validated or decoded above).
        std::str::from_utf8(&slice[start..end]).unwrap_or_default()
    }

    pub fn line_strs(&self) -> Vec<&str> {
        (0..self.line_count()).map(|i| self.line(i)).collect()
    }

    /// Window of `(line_number, text)` used by the GUI viewport command.
    pub fn window(&self, start: usize, count: usize) -> Vec<(usize, String)> {
        let end = (start + count).min(self.line_count());
        (start..end)
            .map(|i| (i, self.line(i).to_string()))
            .collect()
    }
}

fn index_lines(slice: &[u8]) -> Vec<usize> {
    let mut starts = Vec::with_capacity(slice.len() / 48 + 1);
    starts.push(0);
    for (i, byte) in slice.iter().enumerate() {
        if *byte == b'\n' {
            starts.push(i + 1);
        }
    }
    if starts.last() == Some(&slice.len()) {
        starts.pop();
    }
    starts
}

fn detect_eol(slice: &[u8]) -> Eol {
    let window = &slice[..slice.len().min(1 << 20)];
    let crlf = window.windows(2).filter(|pair| pair == b"\r\n").count();
    let lf = window.iter().filter(|byte| **byte == b'\n').count() - crlf;
    let cr = window.iter().filter(|byte| **byte == b'\r').count() - crlf;

    match (lf > 0, crlf > 0, cr > 0) {
        (false, false, false) => Eol::None,
        (true, false, false) => Eol::Lf,
        (false, true, false) => Eol::Crlf,
        (false, false, true) => Eol::Cr,
        _ => Eol::Mixed,
    }
}

/// Rewrite an existing text file from edited UTF-8 text, keeping the original
/// encoding (including BOM) and line endings. A missing file is written as
/// plain UTF-8 with LF endings.
pub fn rewrite_text(path: &Path, text: &str) -> std::result::Result<(), String> {
    use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};

    let original = if path.exists() {
        Some(TextFile::open(path).map_err(|err| err.to_string())?)
    } else {
        None
    };
    let kind = original
        .as_ref()
        .map(|file| file.encoding)
        .unwrap_or(EncodingKind::Utf8);
    let eol = original.as_ref().map(|file| file.eol).unwrap_or(Eol::Lf);

    let mut body = text.replace("\r\n", "\n");
    if !body.ends_with('\n') && ends_with_newline(path) {
        body.push('\n');
    }
    let line_break = match eol {
        Eol::Crlf => "\r\n",
        Eol::Cr => "\r",
        _ => "\n",
    };
    if line_break != "\n" {
        body = body.replace('\n', line_break);
    }

    let (payload, had_errors) = match kind {
        EncodingKind::Utf8 => (body.into_bytes(), false),
        EncodingKind::Utf8Bom => {
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(body.as_bytes());
            (bytes, false)
        }
        EncodingKind::Utf16Le | EncodingKind::Utf16Be => {
            let encoding = if matches!(kind, EncodingKind::Utf16Le) {
                UTF_16LE
            } else {
                UTF_16BE
            };
            let (encoded, _, lossy) = encoding.encode(&body);
            let mut bytes = if matches!(kind, EncodingKind::Utf16Le) {
                vec![0xFF, 0xFE]
            } else {
                vec![0xFE, 0xFF]
            };
            bytes.extend_from_slice(&encoded);
            (bytes, lossy)
        }
        EncodingKind::Legacy(name) => {
            let encoding = Encoding::for_label(name.as_bytes())
                .ok_or_else(|| format!("无法识别原文件编码：{name}"))?;
            let (encoded, _, lossy) = encoding.encode(&body);
            (encoded.into_owned(), lossy)
        }
    };
    if had_errors {
        return Err(format!("有字符无法用原编码（{}）保存", kind.label()));
    }
    std::fs::write(path, payload).map_err(|err| format!("{}: {err}", path.display()))
}

fn ends_with_newline(path: &Path) -> bool {
    ends_with_newline_on_disk(path)
}

/// 只看最后一个字节，判断文件是不是以换行结束。流式比较那条路上没有
/// `TextFile`，用它补同一份判断。
pub fn ends_with_newline_on_disk(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    if file.seek(SeekFrom::End(-1)).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte).is_ok() && (byte[0] == b'\n' || byte[0] == b'\r')
}
