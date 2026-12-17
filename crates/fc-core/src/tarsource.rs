//! `.tar` / `.tar.gz` as a folder tree.
//!
//! Written by hand instead of pulling in the `tar` crate: that crate's optional
//! `xattr` dependency cannot be resolved in this workspace (it drags a
//! `core-foundation` requirement that clashes with the one `gpui` pins), and the
//! format itself is just 512-byte headers. Everything here is ustar plus the two
//! extensions that show up in the wild: GNU long names (`L` entries) and pax
//! headers (`x` entries, for `path=` and `mtime=`).
//!
//! Reading keeps the archive where it is. A gzip stream cannot seek, so a
//! `.tar.gz` is decompressed once into a temp file; plain `.tar` is read in
//! place. Writing always rebuilds the container (tar cannot drop bytes from the
//! middle), keeping the original name, size, mtime and mode of every survivour.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use tempfile::{NamedTempFile, TempPath};

use crate::archive::{archive_step, persist_temp, ArchiveProgressFn};
use crate::dirdiff::{ManifestEntry, Source};

const BLOCK: usize = 512;

/// Does this path name claim to be a tar container? Only used to route a
/// selection to [`open`]; the real decision is made by looking at the bytes.
pub fn is_tar_path(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name.ends_with(".tar") || name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

fn is_gzip(path: &Path) -> io::Result<bool> {
    let mut head = [0u8; 2];
    let mut file = File::open(path)?;
    let read = file.read(&mut head)?;
    Ok(read == 2 && head == [0x1f, 0x8b])
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

// ---- 头字段 ---------------------------------------------------------------

fn cstr(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).to_string()
}

/// tar numbers are octal text, but GNU writes large values as base-256 with the
/// top bit of the first byte set.
fn parse_number(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return Some(0);
    }
    if bytes[0] & 0x80 != 0 {
        let mut value = (bytes[0] & 0x7f) as u64;
        for byte in &bytes[1..] {
            value = value.checked_mul(256)?.checked_add(u64::from(*byte))?;
        }
        return Some(value);
    }
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim_matches(|c: char| c == '\0' || c == ' ');
    if trimmed.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(trimmed, 8).ok()
}

fn parse_pax(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor < text.len() {
        let Some(space) = text[cursor..].find(' ') else {
            break;
        };
        let Ok(length) = text[cursor..cursor + space].parse::<usize>() else {
            break;
        };
        if length == 0 || cursor + length > text.len() {
            break;
        }
        let record = &text[cursor + space + 1..cursor + length];
        let record = record.trim_end_matches(['\n', '\0']);
        if let Some(eq) = record.find('=') {
            out.push((record[..eq].to_string(), record[eq + 1..].to_string()));
        }
        cursor += length;
    }
    out
}

fn parse_mtime(text: &str) -> Option<i64> {
    text.trim()
        .split('.')
        .next()
        .and_then(|whole| whole.parse::<i64>().ok())
}

/// Strip the `./` and leading `/` that different tools put in front of names, so
/// a tar tree lines up with the folder it is compared against.
fn normalize_rel(name: &str) -> String {
    let mut rel = name.replace('\\', "/");
    while let Some(rest) = rel.strip_prefix("./") {
        rel = rest.to_string();
    }
    rel.trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

#[derive(Debug)]
struct RawEntry {
    rel: String,
    is_dir: bool,
    size: u64,
    mtime: Option<i64>,
    mode: u32,
    /// Offset of the member's payload inside the (decompressed) stream.
    data_offset: u64,
}

fn read_exact_block<R: Read>(reader: &mut R, pos: &mut u64) -> io::Result<Option<[u8; BLOCK]>> {
    let mut block = [0u8; BLOCK];
    let mut filled = 0usize;
    while filled < BLOCK {
        match reader.read(&mut block[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    if filled == 0 {
        return Ok(None);
    }
    if filled < BLOCK {
        return Err(invalid("tar 归档被截断（头部不足 512 字节）"));
    }
    *pos += BLOCK as u64;
    Ok(Some(block))
}

fn discard<R: Read>(reader: &mut R, pos: &mut u64, bytes: u64) -> io::Result<()> {
    if bytes == 0 {
        return Ok(());
    }
    let copied = io::copy(&mut reader.take(bytes), &mut io::sink())?;
    if copied != bytes {
        return Err(invalid("tar 归档被截断（成员数据不完整）"));
    }
    *pos += bytes;
    Ok(())
}

fn padding(size: u64) -> u64 {
    let rest = size % BLOCK as u64;
    if rest == 0 {
        0
    } else {
        BLOCK as u64 - rest
    }
}

fn read_payload<R: Read>(reader: &mut R, pos: &mut u64, size: u64) -> io::Result<String> {
    let mut buffer = Vec::new();
    let mut taken = reader.take(size);
    taken.read_to_end(&mut buffer)?;
    if (buffer.len() as u64) < size {
        return Err(invalid("tar 归档被截断（扩展头部不完整）"));
    }
    *pos += size;
    discard(reader, pos, padding(size))?;
    Ok(String::from_utf8_lossy(&buffer).to_string())
}

/// 解压后的流像不像 tar：0 字节 / 全零块（空归档）或第一块校验和自洽。
fn starts_with_tar_block(file: &mut File) -> io::Result<bool> {
    file.seek(SeekFrom::Start(0))?;
    let mut head = Vec::new();
    Read::by_ref(file)
        .take(BLOCK as u64)
        .read_to_end(&mut head)?;
    if head.is_empty() || head.iter().all(|&b| b == 0) {
        return Ok(true);
    }
    if head.len() < BLOCK {
        return Ok(false);
    }
    let Some(stored) = parse_number(&head[148..156]) else {
        return Ok(false);
    };
    let sum: u64 = head
        .iter()
        .enumerate()
        .map(|(ix, &byte)| {
            if (148..156).contains(&ix) {
                u64::from(b' ')
            } else {
                u64::from(byte)
            }
        })
        .sum();
    Ok(sum == stored)
}

/// Walk every real member in order, handing `visit` the metadata and a reader
/// over exactly `size` payload bytes. Whatever `visit` leaves unread is skipped.
fn walk_tar<R: Read>(
    reader: &mut R,
    mut visit: impl FnMut(RawEntry, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let mut pos = 0u64;
    let mut long_name: Option<String> = None;
    let mut pax: HashMap<String, String> = HashMap::new();
    while let Some(block) = read_exact_block(reader, &mut pos)? {
        if block.iter().all(|&b| b == 0) {
            break;
        }
        let size = parse_number(&block[124..136]).unwrap_or(0);
        let kind = if block[156] == 0 { b'0' } else { block[156] };
        let data_offset = pos;

        match kind {
            b'L' => {
                long_name = Some(read_payload(reader, &mut pos, size)?);
                continue;
            }
            b'x' | b'X' => {
                let text = read_payload(reader, &mut pos, size)?;
                for (key, value) in parse_pax(&text) {
                    pax.insert(key, value);
                }
                continue;
            }
            b'g' | b'K' => {
                discard(reader, &mut pos, size)?;
                discard(reader, &mut pos, padding(size))?;
                continue;
            }
            _ => {}
        }

        let mut name = cstr(&block[0..100]);
        let prefix = cstr(&block[345..500]);
        if !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
        if let Some(long) = long_name.take() {
            name = long;
        }
        if let Some(path) = pax.remove("path") {
            name = path;
        }
        // GNU `L` / pax 的载荷是定长写进去的，尾巴上可能有 `\0` 填充：名字在第一个
        // NUL 就结束了，留着它会让归档里的名字与目录里的名字永远对不上（BUG-02）。
        if let Some(cut) = name.find('\0') {
            name.truncate(cut);
        }
        let mtime = pax
            .remove("mtime")
            .and_then(|text| parse_mtime(&text))
            .or_else(|| parse_number(&block[136..148]).map(|secs| secs as i64));
        pax.clear();

        let mode = parse_number(&block[100..108]).unwrap_or(0o644) as u32;
        let rel = normalize_rel(&name);
        let is_dir = kind == b'5' || name.ends_with('/');

        // Links, devices and fifos have no payload worth comparing.
        if rel.is_empty() || matches!(kind, b'1' | b'2' | b'3' | b'4' | b'6') {
            discard(reader, &mut pos, size)?;
            discard(reader, &mut pos, padding(size))?;
            continue;
        }

        {
            let mut payload = reader.take(size);
            let entry = RawEntry {
                rel,
                is_dir,
                size,
                mtime,
                mode,
                data_offset,
            };
            visit(entry, &mut payload)?;
            let leftover = payload.limit();
            // Whatever the visitor read is consumed too; `pos` tracks the stream.
            pos += size - leftover;
            discard(reader, &mut pos, leftover)?;
        }
        discard(reader, &mut pos, padding(size))?;
    }
    Ok(())
}

// ---- 读 -------------------------------------------------------------------

pub struct TarSource {
    label: String,
    file: File,
    /// Held for its `Drop`: a `.tar.gz` is decompressed into this file.
    _temp: Option<TempPath>,
    children: HashMap<String, Vec<String>>,
    meta: HashMap<String, (bool, u64, Option<i64>)>,
    index: HashMap<String, (u64, u64)>,
}

impl TarSource {
    pub fn open(path: &Path) -> io::Result<Self> {
        let (file, temp) = if is_gzip(path)? {
            let source = File::open(path)?;
            let mut decoder = GzDecoder::new(BufReader::new(source));
            let mut temp = NamedTempFile::new()?;
            io::copy(&mut decoder, temp.as_file_mut()).map_err(|err| {
                invalid(format!(
                    "{}：gzip 解压失败（文件可能已损坏）：{err}",
                    path.display()
                ))
            })?;
            temp.as_file_mut().flush()?;
            let file = temp.reopen()?;
            (file, Some(temp.into_temp_path()))
        } else {
            (File::open(path)?, None)
        };

        let mut source = Self {
            label: path.display().to_string(),
            file,
            _temp: temp,
            children: HashMap::new(),
            meta: HashMap::new(),
            index: HashMap::new(),
        };
        source.build(path)?;
        Ok(source)
    }

    fn build(&mut self, path: &Path) -> io::Result<()> {
        let mut file = self.file.try_clone()?;
        file.seek(SeekFrom::Start(0))?;
        let mut reader = BufReader::new(file);
        let mut entries = Vec::new();
        let walked = walk_tar(&mut reader, |entry, payload| {
            // The walker skips whatever is left over, so nothing to drain here.
            let _ = payload;
            entries.push(entry);
            Ok(())
        });

        // A gzip of a non-tar payload decompresses fine but yields garbage; make
        // that failure say what it is instead of "invalid tar header".
        if let Err(err) = walked {
            if entries.is_empty() && is_gzip(path)? {
                return Err(invalid(format!(
                    "{}：这是单个 gzip 文件，不是 tar 归档",
                    path.display()
                )));
            }
            return Err(err);
        }

        if entries.is_empty() && is_gzip(path)? {
            // gzip 外壳下面可能是「空 tar」（两个 512 零块，甚至 0 字节），也可能
            // 只是被 gzip 压过的普通文件。前者是合法归档，不能一律拒掉（BUG-01）。
            if !starts_with_tar_block(&mut self.file)? {
                return Err(invalid(format!(
                    "{}：这是单个 gzip 文件，不是 tar 归档",
                    path.display()
                )));
            }
            return Ok(());
        }

        for entry in entries {
            self.register_dir_chain(&entry.rel);
            if entry.is_dir {
                self.add_entry(&entry.rel, true, 0, entry.mtime);
            } else {
                self.add_entry(&entry.rel, false, entry.size, entry.mtime);
                self.index
                    .insert(entry.rel, (entry.data_offset, entry.size));
            }
        }
        Ok(())
    }

    fn register_dir_chain(&mut self, rel: &str) {
        let mut parent = String::new();
        for segment in rel.split('/') {
            let child = if parent.is_empty() {
                segment.to_string()
            } else {
                format!("{parent}/{segment}")
            };
            if !child.is_empty() && !self.meta.contains_key(&child) {
                self.add_entry(&child, true, 0, None);
            }
            parent = child;
        }
    }

    fn add_entry(&mut self, rel: &str, is_dir: bool, size: u64, mtime: Option<i64>) {
        let parent = match rel.rfind('/') {
            Some(pos) => &rel[..pos],
            None => "",
        };
        let list = self.children.entry(parent.to_string()).or_default();
        if !list.iter().any(|existing| existing == rel) {
            list.push(rel.to_string());
        }
        self.meta.insert(rel.to_string(), (is_dir, size, mtime));
    }
}

/// Open a tar container as a comparison source. Gzip payloads are decompressed
/// into a temp file first, because a gzip stream has no random access.
pub fn open(path: &Path) -> io::Result<Box<dyn Source>> {
    Ok(Box::new(TarSource::open(path)?))
}

impl Source for TarSource {
    fn scan(&mut self) -> io::Result<Vec<ManifestEntry>> {
        Ok(self
            .meta
            .iter()
            .map(|(rel, (is_dir, size, mtime))| ManifestEntry {
                rel: rel.clone(),
                is_dir: *is_dir,
                size: *size,
                mtime: *mtime,
            })
            .collect())
    }

    fn open(&mut self, rel: &str) -> io::Result<Box<dyn Read + '_>> {
        let (offset, size) = *self
            .index
            .get(rel)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, rel))?;
        let mut file = self.file.try_clone()?;
        file.seek(SeekFrom::Start(offset))?;
        Ok(Box::new(file.take(size)))
    }

    fn label(&self) -> String {
        self.label.clone()
    }
}

// ---- 写 -------------------------------------------------------------------

fn write_octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let text = format!("{value:0width$o}");
    let bytes = text.as_bytes();
    let take = bytes.len().min(width);
    field[..width].fill(b'0');
    field[width - take..width].copy_from_slice(&bytes[bytes.len() - take..]);
    field[width] = 0;
}

fn write_header<W: Write>(
    writer: &mut W,
    name: &str,
    size: u64,
    mtime: Option<i64>,
    mode: u32,
    is_dir: bool,
) -> io::Result<()> {
    let (short, prefix) = split_name(name);
    if short.is_empty() {
        // Longer than ustar can express: a GNU `L` entry carries the real name,
        // and the header that follows holds a truncated copy.
        write_long_name(writer, name)?;
        let truncated: String = name.chars().take(100).collect();
        return write_ustar(writer, &truncated, "", size, mtime, mode, is_dir);
    }
    write_ustar(writer, short, prefix, size, mtime, mode, is_dir)
}

fn write_long_name<W: Write>(writer: &mut W, name: &str) -> io::Result<()> {
    let mut block = [0u8; BLOCK];
    block[..13].copy_from_slice(b"././@LongLink");
    write_octal(&mut block[100..108], 0o644);
    write_octal(&mut block[124..136], name.len() as u64 + 1);
    block[156] = b'L';
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    checksum(&mut block);
    writer.write_all(&block)?;
    let mut payload = name.as_bytes().to_vec();
    payload.push(0);
    write_payload(writer, &payload)
}

#[allow(clippy::too_many_arguments)]
fn write_ustar<W: Write>(
    writer: &mut W,
    short: &str,
    prefix: &str,
    size: u64,
    mtime: Option<i64>,
    mode: u32,
    is_dir: bool,
) -> io::Result<()> {
    let mut block = [0u8; BLOCK];
    block[0..short.len()].copy_from_slice(short.as_bytes());
    write_octal(&mut block[100..108], mode as u64);
    write_octal(&mut block[108..116], 0);
    write_octal(&mut block[116..124], 0);
    write_octal(&mut block[124..136], size);
    write_octal(&mut block[136..148], mtime.unwrap_or(0).max(0) as u64);
    block[156] = if is_dir { b'5' } else { b'0' };
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    block[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    checksum(&mut block);
    writer.write_all(&block)
}

fn checksum(block: &mut [u8; BLOCK]) {
    for byte in &mut block[148..156] {
        *byte = b' ';
    }
    let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
    let text = format!("{sum:06o}");
    block[148..154].copy_from_slice(&text.as_bytes()[text.len() - 6..]);
    block[154] = 0;
    block[155] = b' ';
}

fn write_payload<W: Write>(writer: &mut W, bytes: &[u8]) -> io::Result<()> {
    writer.write_all(bytes)?;
    let pad = padding(bytes.len() as u64) as usize;
    if pad > 0 {
        writer.write_all(&[0u8; BLOCK][..pad])?;
    }
    Ok(())
}

/// Split a name into ustar's `prefix` (<=155) and `name` (<=100) fields.
fn split_name(name: &str) -> (&str, &str) {
    if name.len() <= 100 {
        return (name, "");
    }
    let bytes = name.as_bytes();
    let mut split = None;
    for index in (0..bytes.len()).rev() {
        if bytes[index] == b'/' && index <= 155 && bytes.len() - index - 1 <= 100 {
            split = Some(index);
            break;
        }
    }
    match split {
        Some(index) => (&name[index + 1..], &name[..index]),
        None => ("", ""),
    }
}

fn is_removed(name: &str, remove: &[String]) -> bool {
    remove.iter().any(|rel| {
        let rel = rel.trim_end_matches('/');
        name == rel || name.starts_with(&format!("{rel}/"))
    })
}

/// Rebuild `path` with `writes` added/replaced, `dirs` created and `remove`
/// (members or whole subtrees) dropped.
pub fn update_entries_with_dirs(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    dirs: &[String],
    remove: &[String],
    progress: &mut ArchiveProgressFn<'_>,
) -> io::Result<()> {
    let gz = is_gzip(path)?;
    let total = count_members(path, gz)? + writes.len() + dirs.len();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;

    if gz {
        let source = File::open(path)?;
        let mut decoder = GzDecoder::new(BufReader::new(source));
        let mut encoder = GzEncoder::new(temp.as_file_mut(), Compression::default());
        rebuild(
            &mut decoder,
            &mut encoder,
            writes,
            dirs,
            remove,
            progress,
            total,
        )?;
        encoder.finish()?;
    } else {
        let source = File::open(path)?;
        let mut reader = BufReader::new(source);
        let mut writer = BufWriter::new(temp.as_file_mut());
        rebuild(
            &mut reader,
            &mut writer,
            writes,
            dirs,
            remove,
            progress,
            total,
        )?;
        writer.flush()?;
    }

    temp.as_file_mut().sync_all()?;
    persist_temp(temp.into_temp_path(), path)
}

fn count_members(path: &Path, gz: bool) -> io::Result<usize> {
    let source = File::open(path)?;
    let mut count = 0usize;
    if gz {
        let mut decoder = GzDecoder::new(BufReader::new(source));
        walk_tar(&mut decoder, |_, _| {
            count += 1;
            Ok(())
        })?;
    } else {
        let mut reader = BufReader::new(source);
        walk_tar(&mut reader, |_, _| {
            count += 1;
            Ok(())
        })?;
    }
    Ok(count)
}

#[allow(clippy::too_many_arguments)]
fn rebuild<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    writes: &[(String, Vec<u8>)],
    dirs: &[String],
    remove: &[String],
    progress: &mut ArchiveProgressFn<'_>,
    total: usize,
) -> io::Result<()> {
    let mut done = 0usize;
    walk_tar(reader, |entry, payload| {
        if is_removed(&entry.rel, remove) || writes.iter().any(|(rel, _)| rel == &entry.rel) {
            // The replacement is appended after the walk.
            return Ok(());
        }
        archive_step(progress, done, total, &entry.rel)?;
        write_header(
            writer,
            &entry.rel,
            entry.size,
            entry.mtime,
            entry.mode,
            entry.is_dir,
        )?;
        if entry.is_dir {
            // Directory members carry no payload even when `size` is non-zero.
        } else {
            io::copy(payload, writer)?;
        }
        if entry.size > 0 && !entry.is_dir {
            let pad = padding(entry.size) as usize;
            if pad > 0 {
                writer.write_all(&[0u8; BLOCK][..pad])?;
            }
        }
        done += 1;
        Ok(())
    })?;

    for rel in dirs {
        archive_step(progress, done, total, rel)?;
        write_header(writer, rel.trim_end_matches('/'), 0, None, 0o755, true)?;
        done += 1;
    }
    for (rel, bytes) in writes {
        archive_step(progress, done, total, rel)?;
        write_header(writer, rel, bytes.len() as u64, None, 0o644, false)?;
        write_payload(writer, bytes)?;
        done += 1;
    }

    // Two zero blocks close the archive.
    writer.write_all(&[0u8; BLOCK * 2])?;
    Ok(())
}
