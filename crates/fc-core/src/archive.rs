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
use std::sync::{Arc, Mutex};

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
    Tar,
}

/// One step of a long archive rewrite. `done` counts finished members and/// `total` counts every member the rewrite will touch, so frontends can show a
/// real progress bar instead of an indeterminate spinner.
#[derive(Debug, Clone)]
pub struct ArchiveProgress {
    pub done: usize,
    pub total: usize,
    pub name: String,
}

/// Callback used while rebuilding an archive. Returning `false` aborts the
/// rewrite before the sibling temp file replaces the original.
pub type ArchiveProgressFn<'a> = dyn FnMut(ArchiveProgress) -> bool + 'a;

pub(crate) fn archive_step(
    progress: &mut ArchiveProgressFn<'_>,
    done: usize,
    total: usize,
    name: &str,
) -> std::io::Result<()> {
    if progress(ArchiveProgress {
        done,
        total,
        name: name.to_string(),
    }) {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "已取消归档写入",
        ))
    }
}

/// Detect the writer for a tree archive by extension.
pub fn archive_format(path: &Path) -> Option<ArchiveFormat> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if name.ends_with(".tar") || name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        return Some(ArchiveFormat::Tar);
    }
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

/// 重建容器时一定保不住的元数据（纯 Rust 写回没有这些字段）。
/// 写回成功后由界面明说，免得用户以为注释 / 分卷 / 权限也一起带过去了。
pub fn rebuild_loss(path: &Path) -> Option<&'static str> {
    match archive_format(path)? {
        ArchiveFormat::Rar => {
            Some("RAR 重建只保留成员与时间：注释 / 分卷 / 加密 / Unix 权限不保留")
        }
        ArchiveFormat::SevenZ => {
            Some("7z 重建只保留成员与时间：注释 / 分卷 / 加密 / Unix 权限不保留")
        }
        ArchiveFormat::Zip | ArchiveFormat::Tar => None,
    }
}

/// 缓存里最多留几个解包结果；再多就按最近最少用淘汰（R5）。
const CACHE_LIMIT: usize = 3;

/// 一次解包的结果：归档的身份（路径 + 大小 + 修改时间）与解包目录。
struct Cached {
    path: PathBuf,
    stamp: (u64, i64),
    temp: Arc<TempDir>,
    used: u64,
}

static CACHE: Mutex<Vec<Cached>> = Mutex::new(Vec::new());
static TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn stamp_of(path: &Path) -> (u64, i64) {
    std::fs::metadata(path)
        .ok()
        .map(|meta| {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|dur| dur.as_millis() as i64)
                .unwrap_or(0);
            (meta.len(), mtime)
        })
        .unwrap_or((0, 0))
}

/// 同一个归档在本次会话里只解包一次（R5）：归档变了（大小 / 修改时间）就重新解，
/// 解包目录按最近最少用淘汰，最多留 [`CACHE_LIMIT`] 份。
fn cached_extract(
    path: &Path,
    prefix: &str,
    unpack: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<Arc<TempDir>> {
    let stamp = stamp_of(path);
    let used = TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    {
        let mut cache = CACHE.lock().unwrap_or_else(|err| err.into_inner());
        // 归档被改过：旧的那份不能再拿来预览，直接淘汰掉。
        cache.retain(|entry| entry.path != path || entry.stamp == stamp);
        if let Some(hit) = cache
            .iter_mut()
            .find(|entry| entry.path == path && entry.stamp == stamp)
        {
            hit.used = used;
            return Ok(hit.temp.clone());
        }
    }
    let temp = tempfile::Builder::new().prefix(prefix).tempdir()?;
    unpack(temp.path())?;
    let temp = Arc::new(temp);
    let mut cache = CACHE.lock().unwrap_or_else(|err| err.into_inner());
    cache.push(Cached {
        path: path.to_path_buf(),
        stamp,
        temp: temp.clone(),
        used,
    });
    if cache.len() > CACHE_LIMIT {
        cache.sort_by_key(|entry| entry.used);
        let extra = cache.len() - CACHE_LIMIT;
        cache.drain(..extra);
    }
    Ok(temp)
}

/// 会话结束 / 退出时把解包缓存整个放掉（R5）。
pub fn clear_extraction_cache() {
    if let Ok(mut cache) = CACHE.lock() {
        cache.clear();
    }
}

/// A tree that had to be unpacked before it could be compared.
///
/// The temp directory is shared with the extraction cache, so dropping this
/// source keeps the unpacked tree around for the next preview.
pub struct ExtractedSource {
    label: String,
    /// Held only for its `Drop`; never read.
    _temp: Arc<TempDir>,
    local: LocalSource,
}

impl ExtractedSource {
    fn new(path: &Path, temp: Arc<TempDir>) -> Self {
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
    let temp = cached_extract(path, "fcmp-7z-", |dir| {
        sevenz_rust::decompress_file(path, dir).map_err(|err| {
            archive_error(path, format!("7z 解包失败（可能已加密或文件损坏）：{err}"))
        })
    })?;
    Ok(Box::new(ExtractedSource::new(path, temp)))
}

/// Unpack a `.rar` into a temp directory, entry by entry.
pub fn open_rar(path: &Path) -> std::io::Result<Box<dyn Source>> {
    let temp = cached_extract(path, "fcmp-rar-", |dir| unpack_rar(path, dir))?;
    Ok(Box::new(ExtractedSource::new(path, temp)))
}

fn unpack_rar(path: &Path, dir: &Path) -> std::io::Result<()> {
    let mut archive = rar_reader::Archive::open_path(path, rar_reader::Limits::default())
        .map_err(|err| archive_error(path, format!("RAR 解析失败：{err}")))?;

    // `sanitized_path` rejects `..`, absolute paths, drive letters and device
    // names, so nothing can escape the temp directory.
    let files: Vec<(usize, String)> = archive
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.is_file())
        .filter_map(|(index, entry)| entry.sanitized_path().ok().map(|rel| (index, rel)))
        .collect();
    // Explicit directory members have no bytes, so they would otherwise be
    // lost: an empty folder inside the archive has to exist on disk or it never
    // reaches the manifest.
    let dirs: Vec<String> = archive
        .entries()
        .iter()
        .filter(|entry| entry.is_dir())
        .filter_map(|entry| entry.sanitized_path().ok())
        .collect();

    for rel in dirs {
        if !rel.is_empty() {
            fs::create_dir_all(dir.join(&rel))?;
        }
    }

    for (index, rel) in files {
        let dest = dir.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&dest)?;
        archive
            .extract(index, &mut out)
            .map_err(|err| archive_error(path, format!("RAR 解压失败（可能已加密）：{err}")))?;
    }

    Ok(())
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
    update_archive_entry_with_progress(path, rel, bytes, &mut |_| true)
}

/// Same as [`update_archive_entry`], but reports every finished member and
/// stops when the callback returns `false`.
pub fn update_archive_entry_with_progress(
    path: &Path,
    rel: &str,
    bytes: Option<&[u8]>,
    progress: &mut ArchiveProgressFn<'_>,
) -> std::io::Result<()> {
    let writes = bytes
        .map(|data| vec![(rel.to_string(), data.to_vec())])
        .unwrap_or_default();
    update_archive_entries_with_progress(path, &writes, &[rel.to_string()], progress)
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
    update_archive_entries_with_progress(path, writes, remove, &mut |_| true)
}

/// [`update_archive_entries`] with a progress/cancel callback. The original
/// archive is untouched until the new container is complete, so cancelling is
/// always safe.
pub fn update_archive_entries_with_progress(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    remove: &[String],
    progress: &mut ArchiveProgressFn<'_>,
) -> std::io::Result<()> {
    update_archive_entries_with_dirs(path, writes, &[], remove, progress)
}

/// [`update_archive_entries_with_progress`] plus explicit directory members.
/// A folder copy cannot represent an empty subdirectory as a file write, so the
/// caller passes those names separately and each backend writes a real
/// directory header.
pub fn update_archive_entries_with_dirs(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    dirs: &[String],
    remove: &[String],
    progress: &mut ArchiveProgressFn<'_>,
) -> std::io::Result<()> {
    match archive_format(path) {
        Some(ArchiveFormat::Zip) => update_zip_entries_full(path, writes, dirs, remove, progress),
        Some(ArchiveFormat::Rar) => update_rar_entries(path, writes, dirs, remove, progress),
        Some(ArchiveFormat::SevenZ) => update_sevenz_entries(path, writes, dirs, remove, progress),
        Some(ArchiveFormat::Tar) => {
            crate::tarsource::update_entries_with_dirs(path, writes, dirs, remove, progress)
        }
        None => Err(archive_error(
            path,
            "只支持写入 zip / rar / 7z / tar 归档".to_string(),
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
    update_zip_entries_with_progress(path, writes, remove, &mut |_| true)
}

/// [`update_zip_entries`] with a progress/cancel callback.
pub fn update_zip_entries_with_progress(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    remove: &[String],
    progress: &mut ArchiveProgressFn<'_>,
) -> std::io::Result<()> {
    update_zip_entries_full(path, writes, &[], remove, progress)
}

fn update_zip_entries_full(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    dirs: &[String],
    remove: &[String],
    progress: &mut ArchiveProgressFn<'_>,
) -> std::io::Result<()> {
    let file = File::open(path).map_err(|err| zip_io(path, err))?;
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(zip_err)?;
    let total = archive.len() + writes.len() + dirs.len();
    let mut done = 0usize;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent).map_err(|err| zip_io(parent, err))?;

    {
        let mut writer = ZipWriter::new(temp.as_file_mut());
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).map_err(zip_err)?;
            let name = entry.name().to_string();
            archive_step(progress, done, total, &name)?;
            let options = entry_options(&entry);
            if is_removed(&name, remove) {
                done += 1;
                continue;
            }
            if writes
                .iter()
                .any(|(rel, _)| normalized(rel) == normalized(&name))
            {
                // The new copy is appended after the loop.
                done += 1;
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
            done += 1;
        }
        for rel in dirs {
            archive_step(progress, done, total, rel)?;
            writer
                .add_directory(
                    rel.trim_end_matches('/'),
                    zip::write::SimpleFileOptions::default(),
                )
                .map_err(zip_err)?;
            done += 1;
        }
        for (rel, data) in writes {
            archive_step(progress, done, total, rel)?;
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer.start_file(rel, options).map_err(zip_err)?;
            writer.write_all(data).map_err(|err| zip_io(path, err))?;
            done += 1;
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

pub(crate) fn persist_temp(temp: tempfile::TempPath, path: &Path) -> std::io::Result<()> {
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

/// Convert a stored RAR member time into the same instant on this machine.
///
/// RAR5 keeps Unix seconds; RAR 1.3–4.x keeps the original DOS local wall
/// clock and `rar-rs` exposes it as civil seconds, so it has to be resolved
/// against the local zone before it can be written back as a file time.
fn rar_mtime(secs: u32, nanos: Option<u32>, legacy: bool) -> Option<std::time::SystemTime> {
    use std::time::{Duration, SystemTime};

    if secs == 0 {
        return None;
    }
    let epoch = if legacy {
        use chrono::TimeZone;

        let civil = chrono::DateTime::from_timestamp(i64::from(secs), 0)?.naive_utc();
        chrono::Local
            .from_local_datetime(&civil)
            .earliest()?
            .timestamp()
    } else {
        i64::from(secs)
    };
    let base = if epoch >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(epoch.unsigned_abs()))?
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(epoch.unsigned_abs()))?
    };
    base.checked_add(Duration::from_nanos(u64::from(
        nanos.unwrap_or(0).min(999_999_999),
    )))
}

/// Rebuild a RAR5 container from its decoded members. RAR has no in-place
/// delete: the archive is recompressed into a sibling file and swapped in only
/// after every member has been written successfully. Member mtimes are
/// restored through scratch files/directories because the in-memory writer
/// would otherwise stamp every untouched member with "now".
fn update_rar_entries(
    path: &Path,
    writes: &[(String, Vec<u8>)],
    dirs: &[String],
    remove: &[String],
    progress: &mut ArchiveProgressFn<'_>,
) -> std::io::Result<()> {
    use rar_rs::{
        ArchiveReader, ArchiveVersion, ArchiveWriter, CompressionLevel, EntryWriteOptions,
    };

    let mut reader = ArchiveReader::open(path).map_err(|err| {
        archive_error(
            path,
            format!("RAR 打不开（加密或分卷时不能写回，原文件未改动）：{err}"),
        )
    })?;
    let legacy_time = matches!(
        reader.container_version(),
        ArchiveVersion::V14
            | ArchiveVersion::V15
            | ArchiveVersion::V20
            | ArchiveVersion::V26
            | ArchiveVersion::V29
            | ArchiveVersion::V36
    );
    let members: Vec<_> = reader
        .entries()
        .map(|reference| {
            let meta = reference.metadata();
            (
                reference.id(),
                meta.name().to_string(),
                meta.is_dir(),
                meta.mtime(),
                meta.mtime_ns(),
            )
        })
        .collect();
    let replacing = |name: &str| {
        writes
            .iter()
            .any(|(rel, _)| normalized(rel) == normalized(name))
    };
    let total = members
        .iter()
        .filter(|(_, name, _, _, _)| !is_removed(name, remove) && !replacing(name))
        .count()
        + writes.len()
        + dirs.len();
    let mut done = 0usize;

    let temp = sibling_temp(path)?;
    // Directory headers and file times need a real filesystem object as their
    // source; one scratch directory and one scratch file are enough because the
    // member name and timestamp are supplied per iteration.
    let scratch = tempfile::Builder::new()
        .prefix("fcmp-rar-meta-")
        .tempdir()?;
    let scratch_dir = scratch.path().join("dir");
    let scratch_file = scratch.path().join("member.bin");
    fs::create_dir_all(&scratch_dir)?;
    let mut writer = ArchiveWriter::create(&temp)
        .map_err(|err| archive_error(path, format!("RAR 写入失败：{err}")))?;

    for (id, name, is_dir, mtime, mtime_ns) in members {
        if is_removed(&name, remove) || replacing(&name) {
            continue;
        }
        archive_step(progress, done, total, &name)?;
        let stamp = rar_mtime(mtime, mtime_ns, legacy_time);
        if is_dir {
            if let Some(stamp) = stamp {
                fs::set_times(&scratch_dir, fs::FileTimes::new().set_modified(stamp)).map_err(
                    |err| archive_error(path, format!("RAR 恢复目录 {name} 时间失败：{err}")),
                )?;
            }
            writer
                .add_directory(&scratch_dir, normalized(&name))
                .map_err(|err| archive_error(path, format!("RAR 写入失败：{err}")))?;
        } else {
            let data = reader
                .read_entry(id)
                .map_err(|err| archive_error(path, format!("RAR 读取 {name} 失败：{err}")))?;
            fs::write(&scratch_file, &data)?;
            if let Some(stamp) = stamp {
                fs::set_times(&scratch_file, fs::FileTimes::new().set_modified(stamp)).map_err(
                    |err| archive_error(path, format!("RAR 恢复 {name} 时间失败：{err}")),
                )?;
            }
            writer
                .add_path_as(
                    &scratch_file,
                    &name,
                    EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL),
                )
                .map_err(|err| archive_error(path, format!("RAR 写入 {name} 失败：{err}")))?;
        }
        done += 1;
    }

    for rel in dirs {
        archive_step(progress, done, total, rel)?;
        writer
            .add_directory(&scratch_dir, normalized(rel))
            .map_err(|err| archive_error(path, format!("RAR 写入目录 {rel} 失败：{err}")))?;
        done += 1;
    }

    for (rel, data) in writes {
        archive_step(progress, done, total, rel)?;
        writer
            .add_bytes(
                rel,
                data,
                EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL),
            )
            .map_err(|err| archive_error(path, format!("RAR 写入 {rel} 失败：{err}")))?;
        done += 1;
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
    dirs: &[String],
    remove: &[String],
    progress: &mut ArchiveProgressFn<'_>,
) -> std::io::Result<()> {
    use sevenz_rust::{Password, SevenZArchiveEntry, SevenZReader, SevenZWriter};

    let temp = sibling_temp(path)?;
    let mut writer = SevenZWriter::create(&temp)
        .map_err(|err| archive_error(path, format!("7z 写入失败：{err}")))?;
    let mut reader = SevenZReader::open(path, Password::empty()).map_err(|err| {
        archive_error(
            path,
            format!("7z 打不开（整包加密或分卷时不能写回，原文件未改动）：{err}"),
        )
    })?;
    let replacing = |name: &str| {
        writes
            .iter()
            .any(|(rel, _)| normalized(rel) == normalized(name))
    };
    // `sevenz-rust` 0.6 writes the "anti item" bit set inverted (it records the
    // entries that are *not* anti), so reading back its own output flags every
    // streamless non-anti entry -- directories included -- as anti. Trust
    // `is_directory` instead: it comes from the empty-file bit set and survives
    // the round trip. Genuine anti items are rare in files the app opens, and
    // copying one as an empty row is harmless compared to losing every folder.
    let total = reader
        .archive()
        .files
        .iter()
        .filter(|entry| !is_removed(entry.name(), remove) && !replacing(entry.name()))
        .count()
        + writes.len();
    let mut done = 0usize;
    // `for_each_entries` walks the packed streams only, so streamless
    // directory entries never reach the loop below. Keep them aside and write
    // their headers (with their original timestamps) after the files.
    let directories: Vec<SevenZArchiveEntry> = reader
        .archive()
        .files
        .iter()
        .filter(|entry| entry.is_directory)
        .cloned()
        .collect();
    // Explicit empty directories are new members unless the same header is
    // already being copied through above.
    let fresh_dirs: Vec<&String> = dirs
        .iter()
        .filter(|rel| {
            !directories.iter().any(|entry| {
                !is_removed(entry.name(), remove) && normalized(entry.name()) == normalized(rel)
            })
        })
        .collect();
    let total = total + fresh_dirs.len();

    reader
        .for_each_entries(|entry, data| {
            let name = entry.name().to_string();
            if is_removed(&name, remove) || replacing(&name) {
                return Ok(true);
            }
            archive_step(progress, done, total, &name)?;
            let mut out = SevenZArchiveEntry::new();
            out.name = name.clone();
            out.has_stream = entry.has_stream;
            out.is_directory = entry.is_directory;
            out.has_last_modified_date = entry.has_last_modified_date;
            out.last_modified_date = entry.last_modified_date;
            out.has_creation_date = entry.has_creation_date;
            out.creation_date = entry.creation_date;
            out.has_access_date = entry.has_access_date;
            out.access_date = entry.access_date;
            out.has_windows_attributes = entry.has_windows_attributes;
            out.windows_attributes = entry.windows_attributes;
            if entry.is_directory {
                writer.push_archive_entry::<Cursor<Vec<u8>>>(out, None)?;
            } else {
                let mut bytes = Vec::new();
                data.read_to_end(&mut bytes)?;
                writer.push_archive_entry(out, Some(Cursor::new(bytes)))?;
            }
            done += 1;
            Ok(true)
        })
        .map_err(|err| archive_error(path, format!("7z 读取失败：{err}")))?;

    for entry in directories {
        if is_removed(&entry.name, remove) || replacing(&entry.name) {
            continue;
        }
        archive_step(progress, done, total, &entry.name)?;
        let mut out = SevenZArchiveEntry::new();
        out.name = entry.name.clone();
        out.is_directory = true;
        out.has_last_modified_date = entry.has_last_modified_date;
        out.last_modified_date = entry.last_modified_date;
        out.has_creation_date = entry.has_creation_date;
        out.creation_date = entry.creation_date;
        out.has_access_date = entry.has_access_date;
        out.access_date = entry.access_date;
        out.has_windows_attributes = entry.has_windows_attributes;
        out.windows_attributes = entry.windows_attributes;
        writer
            .push_archive_entry::<Cursor<Vec<u8>>>(out, None)
            .map_err(|err| {
                archive_error(path, format!("7z 写入目录 {} 失败：{err}", entry.name))
            })?;
        done += 1;
    }

    for rel in fresh_dirs {
        archive_step(progress, done, total, rel)?;
        let mut out = SevenZArchiveEntry::new();
        out.name = rel.clone();
        out.is_directory = true;
        writer
            .push_archive_entry::<Cursor<Vec<u8>>>(out, None)
            .map_err(|err| archive_error(path, format!("7z 写入目录 {rel} 失败：{err}")))?;
        done += 1;
    }

    for (rel, data) in writes {
        archive_step(progress, done, total, rel)?;
        let mut entry = SevenZArchiveEntry::new();
        entry.name = rel.clone();
        entry.has_stream = true;
        writer
            .push_archive_entry(entry, Some(Cursor::new(data.clone())))
            .map_err(|err| archive_error(path, format!("7z 写入 {rel} 失败：{err}")))?;
        done += 1;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 解包缓存是进程级静态表：这两条用例共用它，必须串行跑。
    static CACHE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn fake_unpack<'a>(
        archive: &'a Path,
        runs: &'a AtomicUsize,
    ) -> impl FnOnce(&Path) -> std::io::Result<()> + 'a {
        move |dir| {
            runs.fetch_add(1, Ordering::Relaxed);
            fs::write(dir.join("inner.txt"), fs::read(archive)?)
        }
    }

    #[test]
    fn extraction_is_reused_until_the_archive_changes() {
        let _serial = CACHE_TESTS.lock().unwrap();
        clear_extraction_cache();
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("packed.7z");
        fs::write(&archive, b"one").unwrap();
        let runs = AtomicUsize::new(0);

        let first = cached_extract(&archive, "fcmp-test-", fake_unpack(&archive, &runs)).unwrap();
        let again = cached_extract(&archive, "fcmp-test-", fake_unpack(&archive, &runs)).unwrap();
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert!(Arc::ptr_eq(&first, &again));

        fs::write(&archive, b"two-is-longer").unwrap();
        let after = cached_extract(&archive, "fcmp-test-", fake_unpack(&archive, &runs)).unwrap();
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        assert!(!Arc::ptr_eq(&first, &after));
        assert_eq!(
            fs::read(after.path().join("inner.txt")).unwrap(),
            b"two-is-longer"
        );
        clear_extraction_cache();
    }

    #[test]
    fn cache_keeps_only_the_last_few_archives() {
        let _serial = CACHE_TESTS.lock().unwrap();
        clear_extraction_cache();
        let dir = tempfile::tempdir().unwrap();
        let runs = AtomicUsize::new(0);
        for index in 0..CACHE_LIMIT + 2 {
            let archive = dir.path().join(format!("p{index}.7z"));
            fs::write(&archive, b"x").unwrap();
            cached_extract(&archive, "fcmp-test-", fake_unpack(&archive, &runs)).unwrap();
        }
        let kept = CACHE.lock().unwrap().len();
        assert_eq!(kept, CACHE_LIMIT);
        clear_extraction_cache();
    }
}
