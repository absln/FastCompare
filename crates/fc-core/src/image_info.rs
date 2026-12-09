//! Just enough image metadata to make a picture comparison readable.
//!
//! The GUI shows the two pictures side by side and can overlay their pixel
//! difference; this module supplies the facts around the image — format and
//! pixel dimensions — without decoding pixels in Rust (the WebView already
//! decodes them for free, and a canvas can do the diff).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Png,
    Jpeg,
    Gif,
    Bmp,
    Webp,
    Ico,
    Tiff,
    Other,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
            Format::Gif => "GIF",
            Format::Bmp => "BMP",
            Format::Webp => "WebP",
            Format::Ico => "ICO",
            Format::Tiff => "TIFF",
            Format::Other => "未知",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ImageInfo {
    pub path: String,
    pub format: Format,
    pub format_label: &'static str,
    /// 0 when the header could not be read; the GUI then just shows the bytes.
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

/// Extensions we are willing to open in the picture view.
pub fn is_image(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "tif" | "tiff"
    )
}

pub fn info(path: &Path) -> std::io::Result<ImageInfo> {
    let meta = std::fs::metadata(path)?;
    let mut file = BufReader::new(File::open(path)?);
    let mut head = [0u8; 32];
    let filled = read_up_to(&mut file, &mut head)?;
    let head = &head[..filled];

    let format = sniff(head, path);
    let (width, height) = dimensions(&mut file, head, format).unwrap_or((0, 0));

    Ok(ImageInfo {
        path: path.display().to_string(),
        format,
        format_label: format.label(),
        width,
        height,
        bytes: meta.len(),
    })
}

fn read_up_to(file: &mut BufReader<File>, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let read = file.read(&mut buf[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

fn sniff(head: &[u8], path: &Path) -> Format {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Format::Png;
    }
    if head.starts_with(&[0xFF, 0xD8]) {
        return Format::Jpeg;
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return Format::Gif;
    }
    if head.starts_with(b"BM") {
        return Format::Bmp;
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        return Format::Webp;
    }
    if head.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Format::Ico;
    }
    if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        return Format::Tiff;
    }
    // Fall back to the extension so the header line still says something useful.
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => Format::Png,
        "jpg" | "jpeg" => Format::Jpeg,
        "gif" => Format::Gif,
        "bmp" => Format::Bmp,
        "webp" => Format::Webp,
        "ico" => Format::Ico,
        "tif" | "tiff" => Format::Tiff,
        _ => Format::Other,
    }
}

fn dimensions(file: &mut BufReader<File>, head: &[u8], format: Format) -> Option<(u32, u32)> {
    match format {
        // IHDR is the first chunk: length(4) type(4) width(4) height(4).
        Format::Png => Some((be32(head, 16)?, be32(head, 20)?)),
        // Logical screen descriptor, little-endian.
        Format::Gif => Some((le16(head, 6)?, le16(head, 8)?)),
        Format::Bmp => {
            let width = i32::from_le_bytes(head.get(18..22)?.try_into().ok()?);
            let height = i32::from_le_bytes(head.get(22..26)?.try_into().ok()?);
            Some((width.unsigned_abs(), height.unsigned_abs()))
        }
        Format::Webp => webp_size(head),
        Format::Jpeg => jpeg_size(file),
        _ => None,
    }
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(slice))
}

fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    let slice: [u8; 2] = bytes.get(at..at + 2)?.try_into().ok()?;
    Some(u32::from(u16::from_le_bytes(slice)))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 3)?;
    Some(u32::from(slice[0]) | (u32::from(slice[1]) << 8) | (u32::from(slice[2]) << 16))
}

fn webp_size(head: &[u8]) -> Option<(u32, u32)> {
    match head.get(12..16)? {
        // Extended format: canvas size stored as 24-bit minus-one values.
        b"VP8X" => Some((le24(head, 24)? + 1, le24(head, 27)? + 1)),
        // Lossless: 14-bit width-1 / height-1 packed after the signature.
        b"VP8L" => {
            let bits = u32::from(*head.get(21)?)
                | (u32::from(*head.get(22)?) << 8)
                | (u32::from(*head.get(23)?) << 16)
                | (u32::from(*head.get(24)?) << 24);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        // Lossy: 3-byte start code, then 14-bit width and height.
        b"VP8 " => {
            let frame = head.get(26..29)?;
            let width = (u32::from(frame[0]) | (u32::from(frame[1]) << 8)) & 0x3FFF;
            let height = ((u32::from(frame[1]) >> 6) | (u32::from(frame[2]) << 2)) & 0x3FFF;
            Some((width, height))
        }
        _ => None,
    }
}

/// Walk JPEG segments until a `SOFn` marker shows up and read its frame size.
fn jpeg_size(file: &mut BufReader<File>) -> Option<(u32, u32)> {
    let mut offset = 2u64;
    let mut buffer = [0u8; 2];
    // Bounded so a corrupt file cannot spin here.
    for _ in 0..64 {
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut buffer).ok()?;
        if buffer[0] != 0xFF {
            return None;
        }
        let marker = buffer[1];
        // Standalone markers carry no length field.
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            offset += 2;
            continue;
        }
        file.read_exact(&mut buffer).ok()?;
        let length = u64::from(u16::from_be_bytes(buffer));
        let is_sof = matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF);
        if is_sof {
            let mut frame = [0u8; 5];
            file.read_exact(&mut frame).ok()?;
            let height = u32::from(u16::from_be_bytes([frame[1], frame[2]]));
            let width = u32::from(u16::from_be_bytes([frame[3], frame[4]]));
            return Some((width, height));
        }
        if length < 2 {
            return None;
        }
        offset += 2 + length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_header_dimensions() {
        let mut head = Vec::new();
        head.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        head.extend_from_slice(&[0, 0, 0, 13]);
        head.extend_from_slice(b"IHDR");
        head.extend_from_slice(&640u32.to_be_bytes());
        head.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(sniff(&head, Path::new("x.png")), Format::Png);
        assert_eq!((be32(&head, 16), be32(&head, 20)), (Some(640), Some(480)));
    }

    #[test]
    fn bmp_negative_height_is_still_a_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.bmp");
        let mut head = vec![0u8; 30];
        head[0] = b'B';
        head[1] = b'M';
        head[18..22].copy_from_slice(&40i32.to_le_bytes());
        head[22..26].copy_from_slice(&(-20i32).to_le_bytes());
        std::fs::write(&path, &head).unwrap();

        let mut file = BufReader::new(File::open(&path).unwrap());
        assert_eq!(dimensions(&mut file, &head, Format::Bmp), Some((40, 20)));
    }
}
