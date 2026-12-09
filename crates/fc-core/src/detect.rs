//! Encoding probing and decoding.
//!
//! Strategy: BOM first, strict UTF-8 second, `chardetng` guessing as the fallback.
//! Everything that is not valid UTF-8 is decoded into UTF-8 bytes so the rest of
//! the pipeline only ever deals with one representation.

use chardetng::EncodingDetector;
use encoding_rs::{UTF_16BE, UTF_16LE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingKind {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// Decoded through a legacy encoding (GBK, Shift_JIS, windows-1252, ...).
    Legacy(&'static str),
}

impl EncodingKind {
    pub fn label(self) -> String {
        match self {
            EncodingKind::Utf8 => "UTF-8".to_string(),
            EncodingKind::Utf8Bom => "UTF-8 (BOM)".to_string(),
            EncodingKind::Utf16Le => "UTF-16LE".to_string(),
            EncodingKind::Utf16Be => "UTF-16BE".to_string(),
            EncodingKind::Legacy(name) => name.to_string(),
        }
    }

    pub fn is_utf8_family(self) -> bool {
        matches!(self, EncodingKind::Utf8 | EncodingKind::Utf8Bom)
    }
}

#[derive(Debug)]
pub struct Decoded {
    pub bytes: Vec<u8>,
    pub kind: EncodingKind,
    /// Number of leading bytes that were a BOM in the original data.
    pub bom_len: usize,
    /// True when the decoder had to replace unrepresentable bytes.
    pub lossy: bool,
}

/// A pragmatic binary test: a NUL byte in the head of the file means the content
/// is not plain text. UTF-16 files are exempt because their BOM already told us
/// what they are.
pub fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    let head = &bytes[..bytes.len().min(8192)];
    head.contains(&0)
}

pub fn is_utf8(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok()
}

/// Decode any bytes into UTF-8. Returns a copy, so callers handling large UTF-8
/// files should check [`is_utf8`] first and keep the original buffer.
pub fn decode(bytes: &[u8]) -> Decoded {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Decoded {
            bytes: rest.to_vec(),
            kind: EncodingKind::Utf8Bom,
            bom_len: 3,
            lossy: false,
        };
    }

    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (text, _, lossy) = UTF_16LE.decode(rest);
        return Decoded {
            bytes: text.into_owned().into_bytes(),
            kind: EncodingKind::Utf16Le,
            bom_len: 2,
            lossy,
        };
    }

    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (text, _, lossy) = UTF_16BE.decode(rest);
        return Decoded {
            bytes: text.into_owned().into_bytes(),
            kind: EncodingKind::Utf16Be,
            bom_len: 2,
            lossy,
        };
    }

    if is_utf8(bytes) {
        return Decoded {
            bytes: bytes.to_vec(),
            kind: EncodingKind::Utf8,
            bom_len: 0,
            lossy: false,
        };
    }

    let mut detector = EncodingDetector::new();
    detector.feed(bytes, true);
    let encoding = detector.guess(None, true);
    let (text, _, lossy) = encoding.decode(bytes);
    Decoded {
        bytes: text.into_owned().into_bytes(),
        kind: EncodingKind::Legacy(encoding.name()),
        bom_len: 0,
        lossy,
    }
}
