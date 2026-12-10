//! Archive-backed sources: a `.zip` (or any zip container such as
//! `.jar`/`.apk`/`.docx`) is read in place, while `.rar` / `.7z` are unpacked to
//! a temporary directory and then compared exactly like a folder.
//!
//! RAR and 7z have no random-access readers worth using here (7z is a solid
//! stream, RAR needs per-entry extraction state), so extracting once is both
//! simpler and no slower than random access would be.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};

use tempfile::{NamedTempFile, TempDir};
use zip::{ZipArchive, ZipWriter};

use crate::dirdiff::{LocalSource, ManifestEntry, Source};

/// Archive containers fcmp can rewrite. Office files are zip containers too,
/// but they are never routed here: their extensions are not tree archives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Rar,
    SevenZ,
}

/// Detect the writer for a tree archive by extension.
pub fn archive_format(path: &Path) -> Option<ArchiveFormat> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "zip" | "jar" | "war" | "apk" => Some(ArchiveFormat::Zip),
        "rar" => Some(ArchiveFormat::Rar),
        "7z" => Some(ArchiveFormat::SevenZ),
        _ => None,
    }
}

/// A tree that had to be unpacked before it could be compared.
///
/// The temp directory is owned here, so dropping the source removes the
/// extraction.
pub struct ExtractedSource {
    label: String,
    /// Held only for its `Drop`; never read.
    _temp: TempDir,
    local: LocalSource,
}

impl ExtractedSource {
    fn new(path: &Path, temp: TempDir) -> Self {
        let local = LocalSource::new(temp.path());
        Self {
            label: path.display().to_string(),
            _temp: temp,
            local,
        }
    }
}

impl Source for ExtractedSource {
    fn scan(&mut self) -> std::io::Result<Vec<ManifestEntry>> {
        let mut manifest = self.local.scan()?;
        // The files were just written by us, so their timestamps say "now" and
        // carry no information about the archive. Reporting them would make
        // every row look newer than the folder it is compared with.
        for entry in &mut manifest {
            entry.mtime = None;
        }
        Ok(manifest)
    }

    fn open(&mut self, rel: &str) -> std::io::Result<Box<dyn Read + '_>> {
        self.local.open(rel)
    }

    fn label(&self) -> String {
        self.label.clone()
    }
}

/// Unpack a `.7z` into a temp directory.
pub fn open_sevenz(path: &Path) -> std::io::Result<Box<dyn Source>> {
    let temp = tempfile::Builder::new().prefix("fcmp-7z-").tempdir()?;
    sevenz_rust::decompress_file(path, temp.path()).map_err(|err| {
        archive_error(path, format!("7z 解包失败（可能已加密或文件损坏）：{err}"))
    })?;
    Ok(Box::new(ExtractedSource::new(path, temp)))
}

/// Unpack a `.rar` into a temp directory, entry by entry.
pub fn open_rar(path: &Path) -> std::io::Result<Box<dyn Source>> {
    let temp = tempfile::Builder::new().prefix("fcmp-rar-").tempdir()?;
    let mut archive = rar_reader::Archive::open_path(path, rar_reader::Limits::default())
        .map_err(|err| archive_error(path, format!("RAR 解析失败：{err}")))?;

    let files: Vec<(usize, String)> = archive
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.is_file())
        .filter_map(|(index, entry)| {
            // `sanitized_path` rejects `..`, absolute paths, drive letters and
            // device names, so nothing can escape the temp directory.
            entry.sanitized_path().ok().map(|rel| (index, rel))
        })
        .collect();

    for (index, rel) in files {
        let dest = temp.path().join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&dest)?;
        archive
            .extract(index, &mut out)
            .map_err(|err| archive_error(path, format!("RAR 解压失败（可能已加密）：{err}")))?;
    }

    Ok(Box::new(ExtractedSource::new(path, temp)))
}

fn archive_error(path: &Path, message: String) -> std::io::Error {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("{name}：{message}"),
    )
}

pub struct ZipSource {
    archive: ZipArchive<BufReader<File>>,
    /// Directory rel -> child rels.
    children: HashMap<String, Vec<String>>,
    /// rel -> (is_dir, size, mtime)
    meta: HashMap<String, (bool, u64, Option<i64>)>,
    /// rel -> index inside the archive, for files only.
    index: HashMap<String, usize>,
    label: String,
}

impl ZipSource {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let archive = ZipArchive::new(BufReader::new(file)).map_err(zip_err)?;

        let mut source = Self {
            archive,
            children: HashMap::new(),
            meta: HashMap::new(),
            index: HashMap::new(),
            label: path.display().to_string(),
        };
        source.build()?;
        Ok(source)
    }

    fn build(&mut self) -> std::io::Result<()> {
        for i in 0..self.archive.len() {
            // Read the metadata in a scope so the entry (which borrows the
            // archive) is dropped before we touch `self` again.
            let (rel, is_dir, size, mtime) = {
                let entry = self.archive.by_index(i).map_err(zip_err)?;
                let Some(path) = entry.enclosed_name() else {
                    // Absolute or `..` components: refuse to map it into the tree.
                    continue;
                };
                (
                    path_to_rel(&path),
                    entry.is_dir() || entry.name().ends_with('/'),
                    entry.size(),
                    entry.last_modified().and_then(zip_mtime),
                )
            };
            if rel.is_empty() {
                continue;
            }

            self.register_dir_chain(&rel);
            if is_dir {
                self.add_entry(&rel, true, size, mtime);
            } else {
                self.add_entry(&rel, false, size, mtime);
                self.index.insert(rel, i);
            }
        }
        Ok(())
    }

    /// Make sure every ancestor (and the leaf itself) exists as a row; archives
    /// often omit explicit directory entries entirely.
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

impl Source for ZipSource {
    fn scan(&mut self) -> std::io::Result<Vec<ManifestEntry>> {
        let mut out = Vec::new();
        for (rel, (is_dir, size, mtime)) in &self.meta {
            out.push(ManifestEntry {
                rel: rel.clone(),
                is_dir: *is_dir,
                size: *size,
                mtime: *mtime,
            });
        }
        Ok(out)
    }

    fn open(&mut self, rel: &str) -> std::io::Result<Box<dyn Read + '_>> {
        let index = *self
            .index
            .get(rel)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, rel))?;
        let entry = self.archive.by_index(index).map_err(zip_err)?;
        Ok(Box::new(entry))
    }

    fn label(&self) -> String {
        self.label.clone()
    }
}

fn path_to_rel(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// ZIP stores local wall-clock time in DOS format: years start at 1980 and
/// seconds have two-second resolution. Reading it as UTC would shift every
/// entry by the machine's offset, so it is resolved against the local zone.
fn zip_mtime(stamp: zip::DateTime) -> Option<i64> {
    use chrono::TimeZone;

    let naive = chrono::NaiveDate::from_ymd_opt(
        i32::from(stamp.year()),
        u32::from(stamp.month()),
        u32::from(stamp.day()),
    )?
    .and_hms_opt(
        u32::from(stamp.hour()),
        u32::from(stamp.minute()),
        u32::from(stamp.second()),
    )?;
    chrono::Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|dt| dt.timestamp_millis())
}

fn zip_err(err: zip::result::ZipError) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string())
}

fn zip_io(path: &Path, err: std::io::Error) -> std::io::Error {
    std::io::Error::new(err.kind(), format!("{}: {err}", path.display()))
}

/// Rewrite a zip container with one entry replaced (`bytes = Some`) or removed
/// (`bytes = None`). Everything else is copied through, so a docx kept beside
/// other members of the archive never loses its siblings.
///
/// Replace one member (or remove it when `bytes` is `None`) in any writable
/// archive container. Callers that need rollback snapshot the file first.
pub fn update_archive_entry(path: &Path, rel: &str, bytes: Option<&[u8]>) -> std::io::Result<()> {
    let writes = bytes
        .map(|data| vec![(rel.to_string(), data.to_vec())])
        .unwrap_or_default();
    update_archive_entries(path, &writes, &[rel.to_string()])
}

/// Rewrite one archive with a batch of members added/replaced and another set
/// of members (or whole subtrees) removed. Zip keeps its random-access
/// rewrite; RAR and 7z are rebuilt from their decoded members because neither
/// format can drop bytes from the middle in place.
pub fn update_archive_entries(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    remove: &[String],
) -> std::io::Result<()> {
    match archive_format(path) {
        Some(ArchiveFormat::Zip) => update_zip_entries(path, writes, remove),
        Some(ArchiveFormat::Rar) => update_rar_entries(path, writes, remove),
        Some(ArchiveFormat::SevenZ) => update_sevenz_entries(path, writes, remove),
        None => Err(archive_error(
            path,
            "只支持写入 zip / rar / 7z 归档".to_string(),
        )),
    }
}

/// A zip cannot be updated in place without truncating it first, so the new
/// container is built in a sibling temp file and only then swapped in. Callers
/// that need rollback should snapshot the archive file before calling.
pub fn update_zip_entry(path: &Path, rel: &str, bytes: Option<&[u8]>) -> std::io::Result<()> {
    match bytes {
        Some(data) => update_zip_entries(
            path,
            &[(rel.to_string(), data.to_vec())],
            &[rel.to_string()],
        ),
        None => update_zip_entries(path, &[], &[rel.to_string()]),
    }
}

/// Rewrite a zip with a batch of members added/replaced and another set of
/// members (or whole subtrees) removed, in one pass.
pub fn update_zip_entries(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    remove: &[String],
) -> std::io::Result<()> {
    let file = File::open(path).map_err(|err| zip_io(path, err))?;
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(zip_err)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent).map_err(|err| zip_io(parent, err))?;

    {
        let mut writer = ZipWriter::new(temp.as_file_mut());
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).map_err(zip_err)?;
            let name = entry.name().to_string();
            let options = entry_options(&entry);
            if is_removed(&name, remove) {
                continue;
            }
            if writes
                .iter()
                .any(|(rel, _)| normalized(rel) == normalized(&name))
            {
                // The new copy is appended after the loop.
                continue;
            }
            if entry.is_dir() || name.ends_with('/') {
                writer
                    .add_directory(name.trim_end_matches('/'), options)
                    .map_err(zip_err)?;
            } else {
                writer.start_file(name, options).map_err(zip_err)?;
                std::io::copy(&mut entry, &mut writer).map_err(|err| zip_io(path, err))?;
            }
        }
        for (rel, data) in writes {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer.start_file(rel, options).map_err(zip_err)?;
            writer.write_all(data).map_err(|err| zip_io(path, err))?;
        }
        writer.finish().map_err(zip_err)?;
    }
    // Windows refuses to replace a file that is still open, and the reader
    // above holds a handle on the original container.
    drop(archive);

    temp.as_file_mut()
        .sync_all()
        .map_err(|err| zip_io(path, err))?;
    persist_over(temp, path)
}

fn is_removed(name: &str, remove: &[String]) -> bool {
    remove.iter().any(|rel| {
        let rel = normalized(rel);
        normalized(name) == rel || normalized(name).starts_with(&format!("{rel}/"))
    })
}

fn sibling_temp(path: &Path) -> std::io::Result<tempfile::TempPath> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temp = NamedTempFile::new_in(parent).map_err(|err| zip_io(parent, err))?;
    Ok(temp.into_temp_path())
}

fn persist_temp(temp: tempfile::TempPath, path: &Path) -> std::io::Result<()> {
    let temp_path = temp.to_path_buf();
    let backup = sidecar_path(path, "bak")?;
    // Windows will not rename over an existing file. Move the old archive
    // aside first and put it back if the new container cannot take its place.
    fs::rename(path, &backup)?;
    match fs::rename(&temp_path, path) {
        Ok(()) => {
            let _ = fs::remove_file(&backup);
            Ok(())
        }
        Err(err) => {
            let _ = fs::rename(&backup, path);
            Err(err)
        }
    }
}

fn sidecar_path(path: &Path, tag: &str) -> std::io::Result<PathBuf> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("archive");
    for attempt in 0..1000u32 {
        let candidate = parent.join(format!(
            ".{name}.fcmp-{tag}-{}-{attempt}",
            std::process::id()
        ));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(std::io::Error::other("无法创建临时归档文件名"))
}

/// Rebuild a RAR5 container from its decoded members. RAR has no in-place
/// delete: the archive is recompressed into a sibling file and swapped in only
/// after every member has been written successfully.
fn update_rar_entries(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    remove: &[String],
) -> std::io::Result<()> {
    use rar_rs::{ArchiveReader, ArchiveWriter, CompressionLevel, EntryWriteOptions};

    let mut reader = ArchiveReader::open(path)
        .map_err(|err| archive_error(path, format!("RAR 解析失败（可能已加密）：{err}")))?;
    let members: Vec<_> = reader
        .entries()
        .map(|reference| {
            (
                reference.id(),
                reference.metadata().name().to_string(),
                reference.metadata().is_dir(),
            )
        })
        .collect();
    let replacing = |name: &str| {
        writes
            .iter()
            .any(|(rel, _)| normalized(rel) == normalized(name))
    };

    let temp = sibling_temp(path)?;
    // Directory headers need a real directory for their metadata; one scratch
    // directory is enough because the member name comes from the archive.
    let dir_meta = tempfile::Builder::new().prefix("fcmp-rar-dir-").tempdir()?;
    let mut writer = ArchiveWriter::create(&temp)
        .map_err(|err| archive_error(path, format!("RAR 写入失败：{err}")))?;

    for (id, name, is_dir) in members {
        if is_removed(&name, remove) || replacing(&name) {
            continue;
        }
        if is_dir {
            writer
                .add_directory(dir_meta.path(), normalized(&name))
                .map_err(|err| archive_error(path, format!("RAR 写入失败：{err}")))?;
        } else {
            let data = reader
                .read_entry(id)
                .map_err(|err| archive_error(path, format!("RAR 读取 {name} 失败：{err}")))?;
            writer
                .add_bytes(
                    &name,
                    &data,
                    EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL),
                )
                .map_err(|err| archive_error(path, format!("RAR 写入 {name} 失败：{err}")))?;
        }
    }

    for (rel, data) in writes {
        writer
            .add_bytes(
                rel,
                data,
                EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL),
            )
            .map_err(|err| archive_error(path, format!("RAR 写入 {rel} 失败：{err}")))?;
    }
    writer
        .finish()
        .map_err(|err| archive_error(path, format!("RAR 完成写入失败：{err}")))?;
    persist_temp(temp, path)
}

/// Rebuild a 7z container from its decoded members, for the same reason RAR
/// needs a rebuild: there is no way to remove a member in place.
fn update_sevenz_entries(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    remove: &[String],
) -> std::io::Result<()> {
    use sevenz_rust::{Password, SevenZArchiveEntry, SevenZReader, SevenZWriter};

    let temp = sibling_temp(path)?;
    let mut writer = SevenZWriter::create(&temp)
        .map_err(|err| archive_error(path, format!("7z 写入失败：{err}")))?;
    let mut reader = SevenZReader::open(path, Password::empty())
        .map_err(|err| archive_error(path, format!("7z 解析失败（可能已加密）：{err}")))?;
    let replacing = |name: &str| {
        writes
            .iter()
            .any(|(rel, _)| normalized(rel) == normalized(name))
    };

    reader
        .for_each_entries(|entry, data| {
            let name = entry.name().to_string();
            if is_removed(&name, remove) || replacing(&name) || entry.is_anti_item {
                return Ok(true);
            }
            let mut out = SevenZArchiveEntry::new();
            out.name = name.clone();
            out.has_stream = entry.has_stream;
            out.is_directory = entry.is_directory;
            out.has_last_modified_date = entry.has_last_modified_date;
            out.last_modified_date = entry.last_modified_date;
            if entry.is_directory {
                writer.push_archive_entry::<Cursor<Vec<u8>>>(out, None)?;
            } else {
                let mut bytes = Vec::new();
                data.read_to_end(&mut bytes)?;
                writer.push_archive_entry(out, Some(Cursor::new(bytes)))?;
            }
            Ok(true)
        })
        .map_err(|err| archive_error(path, format!("7z 读取失败：{err}")))?;

    for (rel, data) in writes {
        let mut entry = SevenZArchiveEntry::new();
        entry.name = rel.clone();
        entry.has_stream = true;
        writer
            .push_archive_entry(entry, Some(Cursor::new(data.clone())))
            .map_err(|err| archive_error(path, format!("7z 写入 {rel} 失败：{err}")))?;
    }
    writer
        .finish()
        .map_err(|err| archive_error(path, format!("7z 完成写入失败：{err}")))?;
    persist_temp(temp, path)
}

fn entry_options<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> zip::write::SimpleFileOptions {
    // Re-deflate every member: compressed sizes and methods from the original
    // container cannot be reused when the writer rebuilds the central directory.
    let mut options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    if let Some(mode) = entry.unix_mode() {
        options = options.unix_permissions(mode);
    }
    if let Some(stamp) = entry.last_modified() {
        options = options.last_modified_time(stamp);
    }
    options
}

fn normalized(rel: &str) -> &str {
    rel.trim_start_matches('/').trim_end_matches('/')
}

/// Replace `path` with `temp`, falling back to a content copy on platforms
/// where rename refuses to overwrite an existing file.
fn persist_over(temp: NamedTempFile, path: &Path) -> std::io::Result<()> {
    match temp.persist(path) {
        Ok(_) => Ok(()),
        Err(err) => {
            let source = err.file.path().to_path_buf();
            fs::copy(&source, path).map_err(|copy_err| zip_io(path, copy_err))?;
            let _ = fs::remove_file(source);
            Ok(())
        }
    }
}
