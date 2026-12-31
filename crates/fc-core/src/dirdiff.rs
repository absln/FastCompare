//! Directory comparison over pluggable sources: real folders and archives.
//!
//! Two phases, deliberately:
//! 1. **scan** – each side produces a flat manifest (`rel`, kind, size). No
//!    comparison happens here, so a folder and a zip look the same downstream.
//! 2. **diff** – the two manifests are joined into one tree, contents are
//!    compared lazily (only files present on both sides), and identical
//!    subtrees are collapsed into a single row with a count.
//!
//! That split is what lets `a.zip` vs `a/` and `a.zip` vs `b.zip` work without
//! special cases: only the source changes.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::Serialize;

use crate::archive::{ZipSource, open_rar, open_sevenz};
use crate::fsutil::{MAX_DEPTH, read_sorted};

const MAX_ENTRIES: usize = 200_000;
const CHUNK: usize = 64 * 1024;
/// Timestamps closer than this are noise (copying a file seconds apart),
/// so identical bytes with a sub-second difference stay plain "same".
const MINOR_TOLERANCE_MS: i64 = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Same,
    LeftOnly,
    RightOnly,
    Different,
}

/// 内容比较的档位：**越贵的放越后面**，能靠元数据排除的绝不读文件。
///
/// 这是 Beyond Compare 那套「分层漏斗」的落地：
/// 1. `Quick` 只比名称 / 大小 / 修改时间（遍历目录时顺带就拿到了，成本≈0）；
/// 2. `Binary` 只对「大小相同、时间又不像同一次写入」的文件读内容，逐块比、
///    发现第一个不同字节就停——对「明显不同」的文件最便宜；
/// 3. `Crc` 也要读完整个文件，单次并不比 `Binary` 快，但算出来的 CRC32 能存进
///    `crc-cache.json`，下次大小 + 时间没变就直接用缓存，连文件都不用打开；
/// 4. `Sha` 同理，只是换成 SHA-256：同样可缓存，但 32 字节的摘要碰撞概率远低于
///    CRC32，需要「敢签字」的结论时用它。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentMode {
    /// 只比元数据，不读内容。
    Quick,
    /// 逐字节（大块读、提前退出）。
    Binary,
    /// CRC32，可缓存复用。
    Crc,
    /// SHA-256，可缓存复用，强度最高。
    Sha,
    /// 按格式挑比法（默认档）：Word 比正文、Excel 比单元格、文本折掉 BOM 与
    /// CRLF/LF、其它才逐字节。zip 容器里的时间戳、不同的排版引擎写法都不该
    /// 让两份「内容一样」的文档算差异。
    Smart,
}

impl ContentMode {
    pub fn label(self) -> &'static str {
        match self {
            ContentMode::Quick => "快速",
            ContentMode::Binary => "二进制",
            ContentMode::Crc => "CRC",
            ContentMode::Sha => "SHA",
            ContentMode::Smart => "智能",
        }
    }

    /// 打开它会不会读文件内容。
    pub fn reads_content(self) -> bool {
        self != ContentMode::Quick
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct DirOptions {
    pub ignore_git: bool,
    pub content: ContentMode,
}

impl DirOptions {
    pub fn plain() -> Self {
        Self {
            ignore_git: true,
            content: ContentMode::Binary,
        }
    }

    /// 只要元数据的快速档。
    pub fn quick() -> Self {
        Self {
            ignore_git: true,
            content: ContentMode::Quick,
        }
    }

    /// 智能档：按格式比内容（Word 比正文、Excel 比单元格、文本折 BOM/CRLF，其余逐字节）。
    pub fn smart() -> Self {
        Self {
            ignore_git: true,
            content: ContentMode::Smart,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DirEntry {
    pub rel: String,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub status: Status,
    pub left_size: Option<u64>,
    pub right_size: Option<u64>,
    /// Modification time in milliseconds since the epoch, when the source
    /// knows it (folders and zip do; rar/7z unpacking loses it).
    pub left_mtime: Option<i64>,
    pub right_mtime: Option<i64>,
    /// Identical descendants folded into this row.
    pub collapsed: usize,
    /// One side is a directory, the other a file.
    pub kind_mismatch: bool,
    /// Same bytes, different modification time – the only difference left.
    pub minor: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct DirStats {
    pub same: usize,
    pub different: usize,
    pub left_only: usize,
    pub right_only: usize,
    /// Same bytes, different timestamp.
    pub minor: usize,
    /// 还没按内容规则确认的「疑似差异」：扫描阶段只按大小筛出来，确认前不当差异。
    pub pending: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirReport {
    pub entries: Vec<DirEntry>,
    pub stats: DirStats,
    pub elapsed_ms: u128,
    pub truncated: bool,
    /// 差异已到 `--max-diffs` 的上限，后面的没再看：总数可能更多。
    pub stopped_early: bool,
    pub errors: usize,
    pub left_label: String,
    pub right_label: String,
}

#[derive(Debug, Clone)]
pub struct ManifestEntry {
    pub rel: String,
    pub is_dir: bool,
    pub size: u64,
    /// Milliseconds since the epoch, when the source can supply it.
    pub mtime: Option<i64>,
}

/// A comparable tree: a folder, an archive, later maybe a remote.
pub trait Source {
    fn scan(&mut self) -> std::io::Result<Vec<ManifestEntry>>;
    fn open(&mut self, rel: &str) -> std::io::Result<Box<dyn Read + '_>>;
    fn label(&self) -> String;
    /// 这一侧如果是本地目录，给出根路径：智能档要按扩展名挑比法（Word 比正文、
    /// Excel 比单元格），那得能直接打开两个文件。归档等来源没有路径，返回 `None`。
    fn root(&self) -> Option<&Path> {
        None
    }
}

pub struct LocalSource {
    root: PathBuf,
}

impl LocalSource {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl Source for LocalSource {
    fn scan(&mut self) -> std::io::Result<Vec<ManifestEntry>> {
        let mut out = Vec::new();
        walk_local(&self.root, &mut out)?;
        Ok(out)
    }

    fn open(&mut self, rel: &str) -> std::io::Result<Box<dyn Read + '_>> {
        let file = fs::File::open(self.root.join(rel))?;
        Ok(Box::new(BufReader::with_capacity(CHUNK, file)))
    }

    fn label(&self) -> String {
        self.root.display().to_string()
    }

    fn root(&self) -> Option<&Path> {
        Some(&self.root)
    }
}

fn walk_local(root: &Path, out: &mut Vec<ManifestEntry>) -> std::io::Result<()> {
    // Iterative like `dircmp::Walk`: depth has to cost heap, not stack, and
    // `MAX_DEPTH` keeps a runaway tree from being chased to its end.
    struct Frame {
        rel: String,
        depth: usize,
        entries: std::vec::IntoIter<fs::DirEntry>,
    }

    let mut stack = vec![Frame {
        rel: String::new(),
        depth: 0,
        entries: read_sorted(root)?.into_iter(),
    }];

    while let Some(frame) = stack.last_mut() {
        let Some(entry) = frame.entries.next() else {
            stack.pop();
            continue;
        };
        let rel = frame.rel.clone();
        let depth = frame.depth;

        let name = entry.file_name().to_string_lossy().to_string();
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let file_type = entry.file_type()?;
        let metadata = entry.metadata().ok();
        let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
        let mtime = metadata
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(to_millis);
        if file_type.is_dir() {
            out.push(ManifestEntry {
                rel: child_rel.clone(),
                is_dir: true,
                size: 0,
                mtime,
            });
            if depth + 1 < MAX_DEPTH {
                if let Ok(listing) = read_sorted(&entry.path()) {
                    stack.push(Frame {
                        rel: child_rel,
                        depth: depth + 1,
                        entries: listing.into_iter(),
                    });
                }
            }
        } else {
            out.push(ManifestEntry {
                rel: child_rel,
                is_dir: false,
                size,
                mtime,
            });
        }
    }
    Ok(())
}

/// Timestamps before 1970 (or unavailable) simply stay unknown.
fn to_millis(time: std::time::SystemTime) -> Option<i64> {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

/// Open a path as a source: folders stay folders, archives are parsed as trees.
/// 「哪些扩展名算容器」由 `formats` 那张表说，这里只决定用哪个读取器。
pub fn open_source(path: &Path) -> std::io::Result<Box<dyn Source>> {
    if path.is_dir() {
        return Ok(Box::new(LocalSource::new(path)));
    }
    if !crate::formats::is_archive(path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} 既不是目录，也不是可识别的归档", path.display()),
        ));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rar" => open_rar(path),
        "7z" => open_sevenz(path),
        "tar" | "tgz" | "gz" => Ok(crate::tarsource::open(path)?),
        _ => Ok(Box::new(ZipSource::open(path)?)),
    }
}

pub fn compare_dirs(left: &Path, right: &Path, opts: &DirOptions) -> std::io::Result<DirReport> {
    compare_dirs_limited(left, right, opts, None)
}

/// 同上，但找到 `max_diffs` 处差异就不再往下看（CLI `--max-diffs`）。
pub fn compare_dirs_limited(
    left: &Path,
    right: &Path,
    opts: &DirOptions,
    max_diffs: Option<usize>,
) -> std::io::Result<DirReport> {
    let mut left_source = open_source(left)?;
    let mut right_source = open_source(right)?;
    compare_sources_limited(&mut *left_source, &mut *right_source, opts, max_diffs)
}

pub fn compare_sources(
    left: &mut dyn Source,
    right: &mut dyn Source,
    opts: &DirOptions,
) -> std::io::Result<DirReport> {
    compare_sources_limited(left, right, opts, None)
}

pub fn compare_sources_limited(
    left: &mut dyn Source,
    right: &mut dyn Source,
    opts: &DirOptions,
    max_diffs: Option<usize>,
) -> std::io::Result<DirReport> {
    let started = Instant::now();
    let left_manifest = left.scan()?;
    let right_manifest = right.scan()?;

    let mut builder = Builder {
        opts: *opts,
        max_diffs,
        left,
        right,
        left_map: HashMap::new(),
        right_map: HashMap::new(),
        left_children: HashMap::new(),
        right_children: HashMap::new(),
        entries: Vec::new(),
        stats: DirStats::default(),
        truncated: false,
        stopped: false,
    };
    builder.index(left_manifest, true);
    builder.index(right_manifest, false);
    builder.walk("", 0);

    Ok(DirReport {
        entries: builder.entries,
        stats: builder.stats,
        elapsed_ms: started.elapsed().as_millis(),
        truncated: builder.truncated,
        stopped_early: builder.stopped,
        errors: 0,
        left_label: builder.left.label(),
        right_label: builder.right.label(),
    })
}

/// `(is_dir, size, mtime)` as indexed from a manifest.
type Meta = (bool, u64, Option<i64>);

struct Builder<'a> {
    opts: DirOptions,
    /// 差异数到这么多就停；`None` 是看完全部。
    max_diffs: Option<usize>,
    left: &'a mut dyn Source,
    right: &'a mut dyn Source,
    left_map: HashMap<String, Meta>,
    right_map: HashMap<String, Meta>,
    left_children: HashMap<String, Vec<String>>,
    right_children: HashMap<String, Vec<String>>,
    entries: Vec<DirEntry>,
    stats: DirStats,
    truncated: bool,
    /// `--max-diffs` 到数了：剩下的不再看。
    stopped: bool,
}

impl<'a> Builder<'a> {
    /// 差异（不同 / 只在左侧 / 只在右侧）数到 `max_diffs` 了吗。
    fn at_cap(&self) -> bool {
        self.max_diffs.is_some_and(|max| {
            self.stats.different + self.stats.left_only + self.stats.right_only >= max
        })
    }

    fn index(&mut self, manifest: Vec<ManifestEntry>, left: bool) {
        let (map, children) = if left {
            (&mut self.left_map, &mut self.left_children)
        } else {
            (&mut self.right_map, &mut self.right_children)
        };
        for entry in manifest {
            let parent = match entry.rel.rfind('/') {
                Some(pos) => &entry.rel[..pos],
                None => "",
            };
            children
                .entry(parent.to_string())
                .or_default()
                .push(entry.rel.clone());
            map.insert(entry.rel, (entry.is_dir, entry.size, entry.mtime));
        }
        for list in children.values_mut() {
            list.sort();
        }
    }

    fn walk(&mut self, parent: &str, depth: usize) -> (bool, usize) {
        if self.stopped {
            return (false, 0);
        }
        if self.truncated || self.entries.len() >= MAX_ENTRIES {
            self.truncated = true;
            return (false, 0);
        }
        if depth >= MAX_DEPTH {
            // Deep enough: the row is already on screen, its inside stays unread.
            return (false, 0);
        }

        let mut names: BTreeMap<String, ()> = BTreeMap::new();
        for rel in self.left_children.get(parent).into_iter().flatten() {
            names.insert(rel.clone(), ());
        }
        for rel in self.right_children.get(parent).into_iter().flatten() {
            names.insert(rel.clone(), ());
        }

        let mut all_same = true;
        let mut same_count = 0usize;

        for rel in names.into_keys() {
            if self.stopped {
                break;
            }
            let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            if self.opts.ignore_git && name == ".git" {
                continue;
            }

            let left = self.left_map.get(&rel).copied();
            let right = self.right_map.get(&rel).copied();

            match (left, right) {
                (Some((true, _, lm)), Some((true, _, rm))) => {
                    let index = self.push(DirEntry {
                        rel: rel.clone(),
                        name,
                        depth: depth + 1,
                        is_dir: true,
                        status: Status::Different,
                        left_size: None,
                        right_size: None,
                        left_mtime: lm,
                        right_mtime: rm,
                        collapsed: 0,
                        kind_mismatch: false,
                        minor: false,
                    });
                    let (same, count) = self.walk(&rel, depth + 1);
                    if same {
                        self.entries.truncate(index + 1);
                        if let Some(entry) = self.entries.get_mut(index) {
                            entry.status = Status::Same;
                            entry.collapsed = count;
                        }
                        same_count += count + 1;
                    } else {
                        all_same = false;
                    }
                }
                (Some((false, l_size, l_time)), Some((false, r_size, r_time))) => {
                    // 大小不同 = 内容必不同，连内容都不用读（最便宜的排除）。
                    // 智能档例外：Word / Excel 换一次保存、文本一侧带 BOM，字节数就会变，
                    // 所以这一档不看大小，统一交给 `same_content` 按格式判。
                    let same = if self.opts.content == ContentMode::Smart {
                        self.same_content(&rel)
                    } else {
                        l_size == r_size
                            && (!self.opts.content.reads_content() || self.same_content(&rel))
                    };
                    let minor = same
                        && matches!((l_time, r_time), (Some(a), Some(b)) if (a - b).abs() > MINOR_TOLERANCE_MS);
                    if minor {
                        self.stats.minor += 1;
                    }
                    self.push(DirEntry {
                        rel,
                        name,
                        depth: depth + 1,
                        is_dir: false,
                        status: if same {
                            Status::Same
                        } else {
                            Status::Different
                        },
                        left_size: Some(l_size),
                        right_size: Some(r_size),
                        left_mtime: l_time,
                        right_mtime: r_time,
                        collapsed: 0,
                        kind_mismatch: false,
                        minor,
                    });
                    if same {
                        self.stats.same += 1;
                        same_count += 1;
                    } else {
                        self.stats.different += 1;
                        all_same = false;
                    }
                }
                (Some((_, l_size, l_time)), Some((_, r_size, r_time))) => {
                    self.push(DirEntry {
                        rel,
                        name,
                        depth: depth + 1,
                        is_dir: left.map(|v| v.0).unwrap_or(false),
                        status: Status::Different,
                        left_size: Some(l_size),
                        right_size: Some(r_size),
                        left_mtime: l_time,
                        right_mtime: r_time,
                        collapsed: 0,
                        kind_mismatch: true,
                        minor: false,
                    });
                    self.stats.different += 1;
                    all_same = false;
                }
                (Some((l_dir, l_size, l_time)), None) => {
                    let count = if l_dir {
                        count_subtree(&self.left_children, &rel)
                    } else {
                        0
                    };
                    self.push(DirEntry {
                        rel,
                        name,
                        depth: depth + 1,
                        is_dir: l_dir,
                        status: Status::LeftOnly,
                        left_size: Some(l_size),
                        right_size: None,
                        left_mtime: l_time,
                        right_mtime: None,
                        collapsed: count,
                        kind_mismatch: false,
                        minor: false,
                    });
                    self.stats.left_only += 1;
                    all_same = false;
                }
                (None, Some((r_dir, r_size, r_time))) => {
                    let count = if r_dir {
                        count_subtree(&self.right_children, &rel)
                    } else {
                        0
                    };
                    self.push(DirEntry {
                        rel,
                        name,
                        depth: depth + 1,
                        is_dir: r_dir,
                        status: Status::RightOnly,
                        left_size: None,
                        right_size: Some(r_size),
                        left_mtime: None,
                        right_mtime: r_time,
                        collapsed: count,
                        kind_mismatch: false,
                        minor: false,
                    });
                    self.stats.right_only += 1;
                    all_same = false;
                }
                (None, None) => {}
            }
            if self.at_cap() {
                self.stopped = true;
            }
        }

        (all_same, same_count)
    }

    fn same_content(&mut self, rel: &str) -> bool {
        // 智能档：两侧都是本地目录时，按格式挑比法（Word 比正文、Excel 比单元格、
        // 文本折 BOM/CRLF），跟界面上的「智能」完全同一把尺子；归档成员没有路径，
        // 落到下面的字节比较。
        if self.opts.content == ContentMode::Smart {
            if let (Some(left), Some(right)) = (self.left.root(), self.right.root()) {
                let cancel = std::sync::atomic::AtomicBool::new(false);
                if let Some(same) =
                    crate::dircmp::smart_same(&left.join(rel), &right.join(rel), &cancel)
                {
                    return same;
                }
            }
        }
        let left = self.left.open(rel);
        let right = self.right.open(rel);
        let (Ok(mut a), Ok(mut b)) = (left, right) else {
            return false;
        };
        let mut buf_a = vec![0u8; CHUNK];
        let mut buf_b = vec![0u8; CHUNK];
        loop {
            let na = read_chunk(&mut a, &mut buf_a);
            let nb = read_chunk(&mut b, &mut buf_b);
            if na != nb || buf_a[..na] != buf_b[..nb] {
                return false;
            }
            if na == 0 {
                return true;
            }
        }
    }

    fn push(&mut self, entry: DirEntry) -> usize {
        if self.entries.len() >= MAX_ENTRIES {
            self.truncated = true;
        }
        self.entries.push(entry);
        self.entries.len() - 1
    }
}

fn count_subtree(children: &HashMap<String, Vec<String>>, rel: &str) -> usize {
    // Iterative: an archive or a generated tree can nest far past the stack.
    let mut total = 0;
    let mut stack = vec![rel.to_string()];
    while let Some(dir) = stack.pop() {
        if let Some(list) = children.get(&dir) {
            for child in list {
                total += 1;
                stack.push(child.clone());
            }
        }
    }
    total
}

fn read_chunk(read: &mut dyn Read, buf: &mut [u8]) -> usize {
    let mut filled = 0;
    while filled < buf.len() {
        match read.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => break,
        }
    }
    filled
}
