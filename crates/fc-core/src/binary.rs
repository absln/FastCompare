//! Byte-level comparison for binary files and legacy Office formats.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use serde::Serialize;

const CHUNK: usize = 1 << 20;
const BLOCK: usize = 64;

#[derive(Debug, Clone, Serialize)]
pub struct BinarySummary {
    pub left_size: u64,
    pub right_size: u64,
    pub identical: bool,
    pub first_diff: Option<u64>,
    pub diff_bytes: u64,
    /// Number of 64-byte blocks that contain at least one differing byte.
    pub diff_blocks: u64,
}

pub fn compare(left: &Path, right: &Path) -> std::io::Result<BinarySummary> {
    let left_size = std::fs::metadata(left)?.len();
    let right_size = std::fs::metadata(right)?.len();

    let mut a = BufReader::new(File::open(left)?);
    let mut b = BufReader::new(File::open(right)?);
    let mut buf_a = vec![0u8; CHUNK];
    let mut buf_b = vec![0u8; CHUNK];

    let mut offset = 0u64;
    let mut first_diff = None;
    let mut diff_bytes = 0u64;
    let mut diff_blocks = 0u64;
    let mut last_block: Option<u64> = None;

    loop {
        let na = read_full(&mut a, &mut buf_a)?;
        let nb = read_full(&mut b, &mut buf_b)?;
        if na == 0 && nb == 0 {
            break;
        }

        let span = na.max(nb);
        let common = na.min(nb);

        for i in 0..span {
            let differs = if i < common {
                buf_a[i] != buf_b[i]
            } else {
                true
            };
            if differs {
                diff_bytes += 1;
                if first_diff.is_none() {
                    first_diff = Some(offset + i as u64);
                }
                let block = (offset + i as u64) / BLOCK as u64;
                if last_block != Some(block) {
                    diff_blocks += 1;
                    last_block = Some(block);
                }
            }
        }

        offset += span as u64;
    }

    Ok(BinarySummary {
        left_size,
        right_size,
        identical: diff_bytes == 0 && left_size == right_size,
        first_diff,
        diff_bytes,
        diff_blocks,
    })
}

fn read_full<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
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
