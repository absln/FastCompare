//! Short previews of one file inside a tree.
//!
//! The preview goes through the same [`Source`](crate::dirdiff::Source) as the
//! comparison, so a file inside a zip, rar or 7z previews exactly like a file
//! on disk, and nothing is ever materialised for archives that are read in
//! place.

use std::io::Read;
use std::path::Path;

use serde::Serialize;

use crate::detect::{decode, looks_binary};
use crate::dirdiff::open_source;

/// Enough for a first screen or two of code; the reader is cut off after this.
pub const MAX_PREVIEW_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub rel: String,
    pub binary: bool,
    pub encoding: String,
    pub truncated: bool,
    /// Bytes actually read (equal to the file size when not truncated).
    pub shown: usize,
    pub text: String,
}

pub fn preview(base: &Path, rel: &str, max_bytes: usize) -> std::io::Result<Preview> {
    let mut source = open_source(base)?;
    let mut reader = source.open(rel)?;

    let mut buf = Vec::with_capacity(max_bytes);
    let mut chunk = [0u8; 16 * 1024];
    while buf.len() < max_bytes {
        let want = (max_bytes - buf.len()).min(chunk.len());
        let read = reader.read(&mut chunk[..want])?;
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..read]);
    }

    // Peek one byte past the budget to tell "short file" from "cut off".
    let mut probe = [0u8; 1];
    let truncated = reader.read(&mut probe)? > 0;

    if looks_binary(&buf) {
        return Ok(Preview {
            rel: rel.to_string(),
            binary: true,
            encoding: "binary".to_string(),
            truncated,
            shown: buf.len(),
            text: String::new(),
        });
    }

    let decoded = decode(&buf);
    let text = String::from_utf8_lossy(&decoded.bytes).to_string();
    Ok(Preview {
        rel: rel.to_string(),
        binary: false,
        encoding: decoded.kind.label(),
        truncated,
        shown: buf.len(),
        text,
    })
}
