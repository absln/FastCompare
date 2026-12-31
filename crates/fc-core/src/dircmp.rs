//! Lazily expanded folder sessions.
//!
//! `dirdiff` builds the whole tree up front: fine for the CLI and for small
//! folders, but on a 100k-entry folder it means one giant JSON reply and a UI
//! that blocks until every row is ready. This module splits that work:
//!
//! 1. **scan** – walk both sides once, keep only name / kind / size / mtime per
//!    entry, and report progress. No file is read, no content is compared.
//! 2. **verify**（可选）– 只在 `content_check` 打开时跑一遍：把「大小相同」的文件
//!    逐个读一遍，结论缓存进 session。跑在后台线程上，界面同时已经能用首层。
//! 3. **children** – compare one directory at a time, only the slice the caller
//!    asks for. 只查缓存，**不读盘**——界面每次重绘都会调它。
//!
//! The window therefore holds one screen of rows, not one tree.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::crcache::{CrcCache, file_crc, file_sha256};
use crate::dirdiff::{ContentMode, DirOptions, DirStats, Status};
use crate::fsutil::{MAX_DEPTH, read_sorted};
use crate::pattern::Patterns;

const CHUNK: usize = 64 * 1024;
/// 已经判出「不同」之后，还愿意把整份读完补一个 CRC 的体积上限（差异行不至于一堆「—」）。
const CRC_FINISH_MAX: u64 = 8 * 1024 * 1024;
const MINOR_TOLERANCE_MS: i64 = 2_000;
/// Progress is reported at most every this many entries.
const PROGRESS_STEP: usize = 1_024;
/// 并发确认时一批交给线程池的对数：一批读完才回收结论、报一次进度。
const SCAN_CHUNK: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct DirProgress {
    pub side: Side,
    pub scanned: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Child {
    name: String,
    is_dir: bool,
    size: u64,
    mtime: Option<i64>,
}

/// One row of the folder view.
#[derive(Debug, Clone, Serialize)]
pub struct DirNode {
    pub rel: String,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub status: Status,
    pub left_size: Option<u64>,
    pub right_size: Option<u64>,
    pub left_mtime: Option<i64>,
    pub right_mtime: Option<i64>,
    /// CRC 档算出来的校验值；只有两侧都存在且校验过的文件才有。
    pub left_crc: Option<u32>,
    pub right_crc: Option<u32>,
    /// SHA 档的摘要前缀（8 位十六进制），界面「摘要」列用它。
    pub left_sha: Option<String>,
    pub right_sha: Option<String>,
    /// Direct children on either side: 0 means this folder is empty.
    pub children: usize,
    /// Descendants on either side, for the "N items" hint on orphan folders.
    pub collapsed: usize,
    pub kind_mismatch: bool,
    pub minor: bool,
    /// Folder verdicts start from size and kind; content is only read on expand.
    pub provisional: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirPage {
    pub entries: Vec<DirNode>,
    pub offset: usize,
    pub total: usize,
    /// Files on this page whose content was not read because the page budget ran out.
    pub deferred: usize,
}

/// 一份目录比较会话。
///
/// 它整体可克隆：界面把「切换标签前的那份结果」原样存进标签里，切回来直接铺上，
/// 不用为了回到原状再扫一遍盘（用户按 F5 才是「重新比较」）。
#[derive(Clone)]
pub struct DirSession {
    pub left_label: String,
    pub right_label: String,
    pub left_total: usize,
    pub right_total: usize,
    pub truncated: bool,
    pub elapsed_ms: u128,
    /// Only the root level was read; deeper pages arrive after `open` finishes.
    pub shallow: bool,
    opts: DirOptions,
    limit: usize,
    cancel: Arc<AtomicBool>,
    left_root: PathBuf,
    right_root: PathBuf,
    left: BTreeMap<String, Vec<Child>>,
    right: BTreeMap<String, Vec<Child>>,
    /// Descendants (not counting the folder itself) per directory.
    left_subtree: HashMap<String, usize>,
    right_subtree: HashMap<String, usize>,
    left_dirs: HashSet<String>,
    right_dirs: HashSet<String>,
    /// 逐字节校验过的文件：`true` 表示两侧内容相同。只有 `content` 档位不是
    /// `Quick` 时才会填；没填的文件按「大小相同就算相同」处理——界面读
    /// `children` 时**不做任何磁盘 I/O**。
    content: HashMap<String, bool>,
    /// CRC 档算出来的校验值（左右各一个），界面「CRC」列直接用它显示，
    /// 不必为了列一下数字再去读盘。没校验过的文件没有条目。
    crcs: HashMap<String, (u32, u32)>,
    /// SHA 档算出来的摘要（左右各一份十六进制），界面「CRC / 摘要」列用它显示。
    hashes: HashMap<String, (String, String)>,
    /// Size/mtime verdict for every directory, computed bottom-up at scan time.
    dir_status: HashMap<String, Status>,
    stats: DirStats,
    content_read: usize,
    /// 其中有多少个是「直接从 CRC 缓存里拿的结论」——这些文件根本没被打开。
    content_from_cache: usize,
    /// 过滤框里的排除规则（UX-38）：命中的条目既不显示、也不参与父目录结论。
    skip: Patterns,
    /// `compute_hidden_dirs()` 的缓存。界面每翻一页 `children()` 都要问一次
    /// 「哪些目录被排掉了」，几万个目录 × 几十次翻页就是十几秒的假卡顿；
    /// 规则不变就复用同一份集合（`set_exclusions` 会把它清掉）。
    hidden: Option<Arc<HashSet<String>>>,
}

/// 这个目录的某一级祖先是不是已经被排掉了。
///
/// 目录规则只写在祖先上也照样要把子孙一起收进来：不然「bin/ 被排掉、bin/Release 还在」
/// 会让 bin 的差异从 Release 里漏出来。
fn has_hidden_ancestor(hidden: &HashSet<String>, rel: &str) -> bool {
    rel.char_indices()
        .filter(|(_, ch)| *ch == '/')
        .any(|(ix, _)| hidden.contains(&rel[..ix]))
}

struct SideScan {
    map: BTreeMap<String, Vec<Child>>,
    subtree: HashMap<String, usize>,
    dirs: HashSet<String>,
    total: usize,
    truncated: bool,
}

/// 一份可以落盘的「扫描清单」：两侧的元数据索引 + 当时的根目录指纹。
///
/// 它只是**元数据**（名字 / 类型 / 大小 / 修改时间），不含任何内容校验结论，
/// 所以拿它先铺出来的界面，结论和「快速档」一致。命中缓存后界面立刻有内容，
/// 后台照常重扫一遍再把结果换上来——缓存用来省等待，不用来当真相。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanSnapshot {
    pub left_label: String,
    pub right_label: String,
    pub left_total: usize,
    pub right_total: usize,
    pub truncated: bool,
    pub(crate) left: BTreeMap<String, Vec<Child>>,
    pub(crate) right: BTreeMap<String, Vec<Child>>,
    pub left_subtree: HashMap<String, usize>,
    pub right_subtree: HashMap<String, usize>,
    pub left_dirs: HashSet<String>,
    pub right_dirs: HashSet<String>,
    /// 落盘时两侧根目录的（大小, 修改时间毫秒）。根目录变了就当缓存过期。
    pub left_stamp: Option<(u64, i64)>,
    pub right_stamp: Option<(u64, i64)>,
}

impl ScanSnapshot {
    /// 这一侧收了多少项（两侧取大的，用来限制缓存体积）。
    pub fn items(&self) -> usize {
        self.left_total.max(self.right_total)
    }

    /// 根目录指纹还对不对得上（对不上就不用拿出来给用户看了）。
    pub fn fresh(&self) -> bool {
        fresh_stamp(&self.left_label, self.left_stamp)
            && fresh_stamp(&self.right_label, self.right_stamp)
    }

    /// 把 `a` `b` 换成一份可以直接用的会话：结论按「大小 + 修改时间」现算。
    pub fn into_session(self, limit: usize) -> DirSession {
        let mut session = DirSession {
            left_label: self.left_label,
            right_label: self.right_label,
            left_total: self.left_total,
            right_total: self.right_total,
            truncated: self.truncated,
            elapsed_ms: 0,
            shallow: false,
            opts: DirOptions {
                ignore_git: true,
                content: ContentMode::Quick,
            },
            limit,
            cancel: Arc::new(AtomicBool::new(false)),
            left_root: PathBuf::new(),
            right_root: PathBuf::new(),
            left: self.left,
            right: self.right,
            left_subtree: self.left_subtree,
            right_subtree: self.right_subtree,
            left_dirs: self.left_dirs,
            right_dirs: self.right_dirs,
            content: HashMap::new(),
            crcs: HashMap::new(),
            hashes: HashMap::new(),
            dir_status: HashMap::new(),
            stats: DirStats::default(),
            content_read: 0,
            content_from_cache: 0,
            skip: Patterns::default(),
            hidden: None,
        };
        session.index_directories();
        session
    }
}

/// 路径 + （大小, 修改时间毫秒）对不对得上。
fn fresh_stamp(label: &str, stamp: Option<(u64, i64)>) -> bool {
    let Some(stamp) = stamp else {
        return false;
    };
    let Ok(meta) = fs::metadata(label) else {
        return false;
    };
    let size = if meta.is_dir() { 0 } else { meta.len() };
    let mtime = meta.modified().ok().and_then(to_millis).unwrap_or(0);
    size == stamp.0 && mtime == stamp.1
}

/// 「扫描清单」缓存：一对路径一条，最多 [`ScanStore::MAX_ENTRIES`] 条，
/// 超出按最近使用淘汰；单条超过 [`ScanStore::MAX_ITEMS`] 项的不入缓存
/// （几十万项的清单落盘要几十 MB，读回来的时间已经不比重扫快）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanStore {
    entries: Vec<ScanEntry>,
    /// 命中次数，界面上「缓存命中 N 次」用它。
    hits: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScanEntry {
    key: String,
    used: i64,
    snap: ScanSnapshot,
}

impl ScanStore {
    pub const MAX_ENTRIES: usize = 12;
    pub const MAX_ITEMS: usize = 40_000;

    pub fn hits(&self) -> usize {
        self.hits
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn key(left: &str, right: &str) -> String {
        format!("{}\u{1}{}", left.trim(), right.trim())
    }

    /// 从磁盘读回来；文件不在 / 版本不对都返回空缓存，不报错。
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        bincode::deserialize(&bytes).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let bytes = bincode::serialize(self)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
        fs::write(path, bytes)
    }

    /// 取一份还新鲜的清单；根目录指纹对不上就把这条丢掉（并算一次未命中）。
    pub fn get(&mut self, left: &str, right: &str) -> Option<ScanSnapshot> {
        let key = Self::key(left, right);
        let pos = self.entries.iter().position(|entry| entry.key == key)?;
        if !self.entries[pos].snap.fresh() {
            self.entries.remove(pos);
            return None;
        }
        let now = now_millis();
        self.entries[pos].used = now;
        self.hits += 1;
        Some(self.entries[pos].snap.clone())
    }

    /// 存一份清单（同一对路径覆盖），顺手淘汰最久没用的与过大的条目。
    pub fn put(&mut self, snap: ScanSnapshot) {
        if snap.items() > Self::MAX_ITEMS {
            return;
        }
        let key = Self::key(&snap.left_label, &snap.right_label);
        let used = now_millis();
        match self.entries.iter_mut().find(|entry| entry.key == key) {
            Some(entry) => {
                entry.snap = snap;
                entry.used = used;
            }
            None => self.entries.push(ScanEntry { key, used, snap }),
        }
        self.entries
            .sort_by_key(|entry| std::cmp::Reverse(entry.used));
        self.entries.truncate(Self::MAX_ENTRIES);
    }

    /// 清空（界面上「清空扫描缓存」用）。
    pub fn clear(&mut self) {
        self.entries.clear();
        self.hits = 0;
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|dur| dur.as_millis() as i64)
        .unwrap_or(0)
}

fn join_rel(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

fn depth_of(rel: &str) -> usize {
    if rel.is_empty() {
        0
    } else {
        rel.matches('/').count() + 1
    }
}

fn ancestors(rel: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = rel;
    while let Some((up, _)) = cur.rsplit_once('/') {
        out.push(up.to_string());
        cur = up;
    }
    out
}

fn prune_map(map: &mut BTreeMap<String, Vec<Child>>, rel: &str, prefix: &str, removed: &mut usize) {
    let descendants: Vec<String> = map
        .keys()
        .filter(|k| k.starts_with(prefix))
        .cloned()
        .collect();
    for d in descendants {
        if let Some(list) = map.remove(&d) {
            *removed += list.len();
        }
    }
    let (parent, name) = split_rel(rel);
    if let Some(list) = map.get_mut(parent) {
        let before = list.len();
        list.retain(|c| c.name != name);
        *removed += before - list.len();
        if list.is_empty() {
            map.remove(parent);
        }
    }
}

fn to_millis(time: std::time::SystemTime) -> Option<i64> {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

struct Walk {
    map: BTreeMap<String, Vec<Child>>,
    subtree: HashMap<String, usize>,
    dirs: HashSet<String>,
    total: usize,
    truncated: bool,
    limit: usize,
    ignore_git: bool,
    /// `Some(1)` stops right after the root listing, which is what makes the
    /// first screen appear before the deep scan has even started.
    max_depth: Option<usize>,
    cancel: Arc<AtomicBool>,
}

impl Walk {
    /// Returns how many entries live under `root`, not counting `root` itself.
    ///
    /// The walk is iterative on purpose. A generated folder can be thousands of
    /// levels deep, and one recursion frame per level is enough to overflow the
    /// 1 MB main-thread stack and take the whole process down (`0xC00000FD` on
    /// Windows). Frames live on the heap here, so depth costs memory, not stack.
    ///
    /// Two further guards keep a runaway tree survivable:
    /// - [`MAX_DEPTH`] stops descending and marks the folder as a leaf, so a
    ///   3600-level directory becomes 128 levels of rows instead of a crash.
    /// - A folder that cannot be listed (deleted mid-scan, locked, or simply too
    ///   long for the OS) is kept as a leaf instead of aborting both sides.
    fn walk(&mut self, root: &Path, progress: &mut dyn FnMut(usize)) -> io::Result<usize> {
        struct Frame {
            rel: String,
            entries: std::vec::IntoIter<fs::DirEntry>,
            /// Entries seen in this folder plus everything found below it.
            count: usize,
        }

        self.dirs.insert(String::new());
        let mut stack: Vec<Frame> = vec![Frame {
            rel: String::new(),
            entries: read_sorted(root)?.into_iter(),
            count: 0,
        }];
        let mut last_report = 0usize;

        while let Some(frame) = stack.last_mut() {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "扫描已取消"));
            }

            let Some(entry) = frame.entries.next() else {
                let done = stack.pop().expect("frame checked above");
                if let Some(parent) = stack.last_mut() {
                    parent.count += done.count;
                }
                if !done.rel.is_empty() {
                    self.subtree.insert(done.rel, done.count);
                }
                continue;
            };
            let rel = frame.rel.clone();

            let name = entry.file_name().to_string_lossy().to_string();
            if self.ignore_git && name == ".git" {
                continue;
            }
            let file_type = entry.file_type()?;
            let is_dir = file_type.is_dir();
            // 预算用完以后**只丢文件、保住目录骨架**：原来这里是整体停止，
            // 后面按遍历顺序还没轮到的目录就凭空消失了，看起来就是「目录变少」。
            // 现在目录行照样收进来，只是不再往里走、不再收它下面的文件。
            let over = self.truncated || self.total >= self.limit;
            if over && !is_dir {
                self.truncated = true;
                continue;
            }
            if over {
                self.truncated = true;
            }

            let metadata = entry.metadata().ok();
            let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
            let mtime = metadata
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(to_millis);

            self.map.entry(rel.clone()).or_default().push(Child {
                name: name.clone(),
                is_dir,
                size,
                mtime,
            });
            self.total += 1;
            if let Some(frame) = stack.last_mut() {
                frame.count += 1;
            }

            if is_dir {
                let child_rel = join_rel(&rel, &name);
                let depth = depth_of(&child_rel);
                let capped = depth >= MAX_DEPTH || self.max_depth.is_some_and(|cap| depth >= cap);
                if over || capped {
                    // Stop at the cap: the folder row is real, its inside is not.
                    self.dirs.insert(child_rel.clone());
                    self.subtree.insert(child_rel, 0);
                } else {
                    self.dirs.insert(child_rel.clone());
                    match read_sorted(&entry.path()) {
                        Ok(listing) => stack.push(Frame {
                            rel: child_rel,
                            entries: listing.into_iter(),
                            count: 0,
                        }),
                        Err(_) => {
                            self.subtree.insert(child_rel, 0);
                        }
                    }
                }
            }

            if self.total - last_report >= PROGRESS_STEP {
                last_report = self.total;
                progress(self.total);
            }
        }

        // Truncation or cancellation can leave frames unpopped; the counts for
        // those folders are unknown, which is exactly what a leaf reports.
        Ok(0)
    }
}

/// Split `a/b/c` into (`a/b`, `c`); a top-level entry has an empty parent.
fn split_rel(rel: &str) -> (&str, &str) {
    match rel.rsplit_once('/') {
        Some((parent, name)) => (parent, name),
        None => ("", rel),
    }
}

/// Build the same parent -> children map for an archive that `Walk` builds for a
/// folder. The manifest is flat, so one pass fills both the rows and the counts.
fn scan_archive_side(
    side: Side,
    root: &Path,
    limit: usize,
    max_depth: Option<usize>,
    cancel: Arc<AtomicBool>,
    progress: &mut dyn FnMut(DirProgress),
) -> io::Result<SideScan> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "扫描已取消"));
    }
    let mut source = crate::dirdiff::open_source(root)?;
    let manifest = source.scan()?;
    drop(source);

    let mut map: BTreeMap<String, Vec<Child>> = BTreeMap::new();
    let mut subtree: HashMap<String, usize> = HashMap::new();
    let mut dirs: HashSet<String> = HashSet::new();
    let mut total = 0usize;
    let mut truncated = false;
    dirs.insert(String::new());

    for entry in manifest {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "扫描已取消"));
        }
        // 和目录扫描一致：超出预算后文件不再收，目录骨架保留。
        let over = truncated || total >= limit;
        if over {
            truncated = true;
            if !entry.is_dir {
                continue;
            }
        }
        total += 1;
        let depth = depth_of(&entry.rel);
        let (parent, name) = split_rel(&entry.rel);
        // A shallow session stops at the root listing: deeper entries are known
        // to exist but are read when their folder is expanded.
        if max_depth.is_some_and(|cap| depth > cap) {
            continue;
        }
        map.entry(parent.to_string()).or_default().push(Child {
            name: name.to_string(),
            is_dir: entry.is_dir,
            size: entry.size,
            mtime: entry.mtime,
        });
        if entry.is_dir {
            dirs.insert(entry.rel.clone());
        }
        // Count every entry towards each ancestor, so an orphan folder can say
        // how many items live under it.
        let mut rel = entry.rel.as_str();
        while let Some((up, _)) = rel.rsplit_once('/') {
            dirs.insert(up.to_string());
            *subtree.entry(up.to_string()).or_default() += 1;
            rel = up;
        }
        if total.is_multiple_of(PROGRESS_STEP) {
            progress(DirProgress {
                side,
                scanned: total,
            });
        }
    }

    for list in map.values_mut() {
        list.sort_by(|a, b| a.name.cmp(&b.name));
    }
    progress(DirProgress {
        side,
        scanned: total,
    });
    Ok(SideScan {
        total,
        truncated,
        map,
        subtree,
        dirs,
    })
}

fn scan_side(
    side: Side,
    root: &Path,
    opts: DirOptions,
    limit: usize,
    max_depth: Option<usize>,
    cancel: Arc<AtomicBool>,
    progress: &mut dyn FnMut(DirProgress),
) -> io::Result<SideScan> {
    if !root.is_dir() {
        // An archive is a tree too: the paged view reads its manifest instead of
        // a folder listing, so zip/rar/7z compare against folders and each other.
        return scan_archive_side(side, root, limit, max_depth, cancel, progress);
    }
    let mut walk = Walk {
        map: BTreeMap::new(),
        subtree: HashMap::new(),
        dirs: HashSet::new(),
        total: 0,
        truncated: false,
        limit,
        ignore_git: opts.ignore_git,
        max_depth,
        cancel,
    };
    walk.walk(root, &mut |n| progress(DirProgress { side, scanned: n }))?;
    for list in walk.map.values_mut() {
        list.sort_by(|a, b| a.name.cmp(&b.name));
    }
    walk.map.retain(|_, list| !list.is_empty());
    Ok(SideScan {
        total: walk.total,
        truncated: walk.truncated,
        map: walk.map,
        subtree: walk.subtree,
        dirs: walk.dirs,
    })
}

/// Scan both sides and return a session whose root rows are ready.
pub fn open(
    left: &Path,
    right: &Path,
    opts: DirOptions,
    limit: usize,
    cancel: Arc<AtomicBool>,
    progress: &mut dyn FnMut(DirProgress),
) -> io::Result<DirSession> {
    open_with_depth(left, right, opts, limit, None, cancel, progress, None)
}

/// 同上，但内容校验（`ContentMode::Crc`）可以把算出来的校验值写进 `cache`，
/// 下次同样的文件直接用缓存判断，不必再读盘。
pub fn open_cached(
    left: &Path,
    right: &Path,
    opts: DirOptions,
    limit: usize,
    cancel: Arc<AtomicBool>,
    progress: &mut dyn FnMut(DirProgress),
    cache: Arc<std::sync::Mutex<CrcCache>>,
) -> io::Result<DirSession> {
    open_with_depth(
        left,
        right,
        opts,
        limit,
        None,
        cancel,
        progress,
        Some(cache),
    )
}

/// Read only the two root listings. The reply is ready in milliseconds even when
/// the trees below hold millions of files; call `open` afterwards to fill them in.
pub fn open_shallow(
    left: &Path,
    right: &Path,
    opts: DirOptions,
    limit: usize,
    cancel: Arc<AtomicBool>,
    progress: &mut dyn FnMut(DirProgress),
) -> io::Result<DirSession> {
    open_with_depth(left, right, opts, limit, Some(1), cancel, progress, None)
}

/// 只扫到第 `depth` 层，内容校验留给调用方（可用 [`DirSession::adopt_verdicts`]
/// 复用上一层已经读过的结论）。界面「一层一层往外长」就是靠它：
/// 第 1 层几毫秒回来先把目录甩上去，之后 2、3、4…… 每层回来再刷一次。
pub fn open_depth(
    left: &Path,
    right: &Path,
    opts: DirOptions,
    limit: usize,
    depth: usize,
    cancel: Arc<AtomicBool>,
    progress: &mut dyn FnMut(DirProgress),
) -> io::Result<DirSession> {
    open_with_depth(
        left,
        right,
        opts,
        limit,
        Some(depth.max(1)),
        cancel,
        progress,
        None,
    )
}

/// 参数多是因为这里要把「层数 / 中止开关 / 进度 / CRC 缓存」都串起来，
/// 对外的三入口（`open` / `open_cached` / `open_shallow`）各自省掉一部分。
#[allow(clippy::too_many_arguments)]
fn open_with_depth(
    left: &Path,
    right: &Path,
    opts: DirOptions,
    limit: usize,
    max_depth: Option<usize>,
    cancel: Arc<AtomicBool>,
    progress: &mut dyn FnMut(DirProgress),
    cache: Option<Arc<std::sync::Mutex<CrcCache>>>,
) -> io::Result<DirSession> {
    let started = Instant::now();
    let left_scan = scan_side(
        Side::Left,
        left,
        opts,
        limit,
        max_depth,
        cancel.clone(),
        progress,
    )?;
    let right_scan = scan_side(
        Side::Right,
        right,
        opts,
        limit,
        max_depth,
        cancel.clone(),
        progress,
    )?;

    let mut session = DirSession {
        left_label: left.display().to_string(),
        right_label: right.display().to_string(),
        left_total: left_scan.total,
        right_total: right_scan.total,
        truncated: left_scan.truncated || right_scan.truncated,
        elapsed_ms: started.elapsed().as_millis(),
        shallow: max_depth.is_some(),
        opts,
        limit,
        cancel,
        left_root: left.to_path_buf(),
        right_root: right.to_path_buf(),
        left: left_scan.map,
        right: right_scan.map,
        left_subtree: left_scan.subtree,
        right_subtree: right_scan.subtree,
        left_dirs: left_scan.dirs,
        right_dirs: right_scan.dirs,
        content: HashMap::new(),
        crcs: HashMap::new(),
        hashes: HashMap::new(),
        dir_status: HashMap::new(),
        stats: DirStats::default(),
        content_read: 0,
        content_from_cache: 0,
        skip: Patterns::default(),
        hidden: None,
    };
    session.index_directories();
    if opts.content.reads_content() && !session.shallow {
        // 内容校验只跑这一遍，结果缓存在 session 里；界面展开目录时不再读盘。
        // 大小不同的文件在索引阶段就已经判为不同，不会进这个循环。
        let cancel = session.cancel.clone();
        session.verify_contents(&cancel, progress, cache.as_ref());
        session.index_directories();
    }
    Ok(session)
}

/// 已经算好的内容结论（哪一对文件相同、两侧 CRC / SHA）。逐层推进时用它
/// 把上一层的结果搬进下一层，同一对文件只读一次盘。
#[derive(Debug, Clone, Default)]
pub struct Verdicts {
    pub content: HashMap<String, bool>,
    pub crcs: HashMap<String, (u32, u32)>,
    pub hashes: HashMap<String, (String, String)>,
}

impl DirSession {
    /// 导出当前的内容结论，交给下一层复用。
    pub fn verdicts(&self) -> Verdicts {
        Verdicts {
            content: self.content.clone(),
            crcs: self.crcs.clone(),
            hashes: self.hashes.clone(),
        }
    }

    /// 把上一轮（更浅 / 更旧）已经算好的内容结论搬过来：逐层推进时同一对文件
    /// 只读一次，而不是每加一层就把整棵树重读一遍。
    pub fn adopt_verdicts(&mut self, prev: &Verdicts) {
        for (rel, same) in &prev.content {
            self.content.entry(rel.clone()).or_insert(*same);
        }
        for (rel, crc) in &prev.crcs {
            self.crcs.entry(rel.clone()).or_insert(*crc);
        }
        for (rel, sha) in &prev.hashes {
            self.hashes.entry(rel.clone()).or_insert(sha.clone());
        }
    }

    /// 内容结论变了以后重算「每个目录的结论 / 统计」。内容校验完必须调一次。
    pub fn reindex(&mut self) {
        self.index_directories();
    }

    /// 手动复核一对文件之后写结论（O9）。
    ///
    /// 和 `verify_contents` 的区别：那个按档位批量校验「还没结论的文件」，这个
    /// 是用户右键点哪一对就只判哪一对，判完立刻重算目录结论——复制过来的文件
    /// 时间戳变了但内容一样，复核完这一行就不再算差异。
    pub fn set_content(&mut self, rel: &str, same: bool) {
        self.content.insert(rel.to_string(), same);
        self.index_directories();
    }

    /// 这一对文件当前记着的内容结论；没有结论（从没校验过）就是 `None`。
    pub fn content_of(&self, rel: &str) -> Option<bool> {
        self.content.get(rel).copied()
    }

    /// 批量写内容结论（右键「比较内容」把一整棵子树逐字节复核完之后一次性落地）。
    ///
    /// 逐条 `set_content` 会把整棵树重算 N 遍，这里只重算一次。
    pub fn set_contents(&mut self, pairs: &[(String, bool)]) {
        if pairs.is_empty() {
            return;
        }
        for (rel, same) in pairs {
            self.content.insert(rel.clone(), *same);
        }
        self.index_directories();
    }

    /// 某棵子树里「两侧都有、且没被过滤掉」的文件，返回（相对路径, 左侧大小），按路径排序。
    ///
    /// 目录比较平时只按大小 + 时间快速判，真要按内容复核一棵子树时，调用方得先知道
    /// 要读哪些文件——这条就是那张清单。
    pub fn files_under(&self, rel: &str) -> Vec<(String, u64)> {
        let prefix = if rel.is_empty() {
            String::new()
        } else {
            format!("{}/", rel.trim_end_matches('/'))
        };
        let mut out: Vec<(String, u64)> = Vec::new();
        for (dir, left) in &self.left {
            if dir != rel && !dir.starts_with(&prefix) {
                continue;
            }
            let Some(right) = self.right.get(dir) else {
                continue;
            };
            let by_name: HashMap<&str, &Child> =
                right.iter().map(|c| (c.name.as_str(), c)).collect();
            for a in left {
                if a.is_dir {
                    continue;
                }
                let Some(b) = by_name.get(a.name.as_str()) else {
                    continue;
                };
                if b.is_dir {
                    continue;
                }
                let child_rel = join_rel(dir, &a.name);
                if !self.skip.keeps(&child_rel, false) {
                    continue;
                }
                out.push((child_rel, a.size));
            }
        }
        out.sort();
        out
    }

    /// 把所有「大小相同、还没校验过」的文件两两读一遍，结果记进 `content`。
    ///
    /// 这是唯一会读文件内容的入口，调用方要保证它在后台线程上跑（界面在
    /// `background_executor` 里调 `open`，所以天然满足）。`progress` 报的是
    /// 「已校验个数」，`side` 固定 Left，纯粹为了复用同一个回调类型。
    ///
    /// 档位决定怎么校验：`Binary` 逐块比、第一个不同字节就停；`Crc` 两侧各算
    /// 一个 CRC32，`cache` 里大小 + 时间对得上就直接用缓存里的值，文件根本不打开。
    pub fn verify_contents(
        &mut self,
        cancel: &Arc<AtomicBool>,
        progress: &mut dyn FnMut(DirProgress),
        cache: Option<&Arc<std::sync::Mutex<CrcCache>>>,
    ) {
        self.verify_contents_inner(cancel, progress, cache, true);
    }

    /// 同上，但**不认「大小 + 修改时间都一样就当相同」这条捷径**：每一对同名文件
    /// 都按规则读一遍。目录扫描先出快清单（只筛疑似），随后拿这个在后台逐对确认
    /// —— 用户要的「扫描最快，内容比较时再确认不同」就是这两步。
    pub fn verify_contents_forced(
        &mut self,
        cancel: &Arc<AtomicBool>,
        progress: &mut dyn FnMut(DirProgress),
        cache: Option<&Arc<std::sync::Mutex<CrcCache>>>,
    ) {
        self.verify_contents_inner(cancel, progress, cache, false);
    }

    /// 按某一档内容规则判一对文件（目录右键「内容比较」走这条）。
    ///
    /// 跟 `verify_contents` 的差别：不看大小 / 修改时间对不对得上，也不吃
    /// 「大小 + 时间一致就当相同」那条捷径 —— 用户点「内容比较」就是要真的把
    /// 这两份按规则读一遍。快速档本身不读盘，复核时按「智能」口径读，
    /// 否则点了等于什么都没做。
    ///
    /// 返回 `None` 表示判不了（读盘 / 解包出错、取消），调用方保留原结论。
    pub fn judge_by_rule(
        left: &Path,
        right: &Path,
        content: ContentMode,
        cancel: &AtomicBool,
    ) -> Option<bool> {
        match content {
            ContentMode::Quick | ContentMode::Smart => smart_same(left, right, cancel),
            ContentMode::Binary => same_and_crc(left, right, cancel, None).map(|(same, _)| same),
            ContentMode::Crc => {
                crc_same(left, right, u64::MAX, cancel, None).map(|(same, _, _, _)| same)
            }
            ContentMode::Sha => {
                sha_same(left, right, u64::MAX, cancel, None).map(|(same, _, _, _)| same)
            }
        }
    }

    fn verify_contents_inner(
        &mut self,
        cancel: &Arc<AtomicBool>,
        progress: &mut dyn FnMut(DirProgress),
        cache: Option<&Arc<std::sync::Mutex<CrcCache>>>,
        use_stamp_gate: bool,
    ) {
        if !self.left_root.is_dir() || !self.right_root.is_dir() {
            // 归档没有可直接重开的路径，只能留着大小 + 时间的快速结论。
            return;
        }
        let mode = self.opts.content;
        // 被过滤框排掉的条目一律不校验：它们既不出现在列表里，也不参与父目录结论，
        // 读它们纯属浪费（node_modules 里那几万个 js 就是这么把确认阶段拖到几十秒的）。
        let hidden = self.hidden_set();
        let mut todo: Vec<(String, u64)> = Vec::new();
        for (rel, left) in &self.left {
            let Some(right) = self.right.get(rel) else {
                continue;
            };
            let by_name: HashMap<&str, &Child> =
                right.iter().map(|c| (c.name.as_str(), c)).collect();
            for a in left {
                if a.is_dir {
                    continue;
                }
                let Some(b) = by_name.get(a.name.as_str()) else {
                    continue;
                };
                if b.is_dir {
                    continue;
                }
                let child_rel = join_rel(rel, &a.name);
                if self.content.contains_key(&child_rel) {
                    continue;
                }
                if !self.skip.keeps(&child_rel, false) || has_hidden_ancestor(&hidden, &child_rel) {
                    continue;
                }
                // 「扫描只筛疑似」：大小与修改时间都对得上的对，直接当相同、一个字节都不读。
                // 智能档以前是「每一对都读」，几万个文件就要几万次读盘 + 解包，界面跟着卡；
                // 现在只把元数据对不上的（大小变了 / 时间变了）拉去按规则比内容。
                // 真要逐对抠，右键「比较内容」还能手工复核。
                // 只有智能档吃这条捷径：二进制 / CRC / SHA 是用户点名要的逐字节口径。
                if use_stamp_gate
                    && mode == ContentMode::Smart
                    && a.size == b.size
                    && a.mtime.is_some()
                    && a.mtime == b.mtime
                {
                    continue;
                }
                // CRC / SHA 档要的是「每对文件的校验值」，大小不同也要各算各的：
                // 用户看的是这一列有没有值，而不是只有大小相同才给值（r36）。
                let size = if a.size == b.size { a.size } else { u64::MAX };
                todo.push((child_rel, size));
            }
        }
        todo.sort();

        // 读盘并发（R3）：一批对分给几条线程各读各的，主线程只负责收结论。
        // 结论与单线程逐条比完全一致 —— 换的只是谁去读盘（每对文件互不相干）。
        let jobs = scan_jobs();
        let (left_root, right_root) = (self.left_root.clone(), self.right_root.clone());
        let mut done = 0usize;
        let mut from_cache = 0usize;
        for chunk in todo.chunks(SCAN_CHUNK) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            for (rel, verdict) in
                judge_chunk(&left_root, &right_root, chunk, mode, cancel, cache, jobs)
            {
                if let Some(pair) = verdict.crcs {
                    self.crcs.insert(rel.clone(), pair);
                }
                if let Some(pair) = verdict.hashes {
                    self.hashes.insert(rel.clone(), pair);
                }
                if verdict.cached {
                    from_cache += 1;
                }
                if let Some(same) = verdict.same {
                    self.content.insert(rel, same);
                }
            }
            done += chunk.len();
            progress(DirProgress {
                side: Side::Left,
                scanned: done,
            });
        }
        progress(DirProgress {
            side: Side::Left,
            scanned: done,
        });
        self.content_read = self.content.len();
        self.content_from_cache = from_cache;
    }

    /// 界面把一份文件逐行比完、结论是「两边内容真的一样」时回填：
    /// 把这行记成内容相同，再把所有目录的结论重算一遍 —— 某个目录里
    /// 最后一份差异被抹平之后，那个目录在「仅差异」里也就该整条消失了。
    pub fn mark_content_same(&mut self, rel: &str) {
        self.content.insert(rel.to_string(), true);
        self.index_directories();
    }

    /// 下发过滤框里的排除规则（UX-38）。
    ///
    /// 下发之后被排除的条目**不再存在**：列表里不出现，父目录的结论与摘要也不再理它。
    /// 规则没变就直接返回，免得每次重绘都把整棵树重算一遍。
    pub fn set_exclusions(&mut self, skip: Patterns) {
        if self.skip == skip {
            return;
        }
        self.skip = skip;
        self.hidden = None;
        self.index_directories();
    }

    pub fn exclusions(&self) -> &Patterns {
        &self.skip
    }

    /// 某侧磁盘上已整棵摘掉 `rel`：把这棵子树从内存索引移除并重算结论。
    pub fn drop_side(&mut self, is_left: bool, rel: &str) {
        if rel.is_empty() {
            return;
        }
        let prefix = format!("{rel}/");
        let mut removed = 0usize;
        if is_left {
            prune_map(&mut self.left, rel, &prefix, &mut removed);
            self.left_dirs
                .retain(|r| r != rel && !r.starts_with(&prefix));
            self.left_subtree
                .retain(|k, _| k != rel && !k.starts_with(&prefix));
            self.left_total = self.left_total.saturating_sub(removed);
        } else {
            prune_map(&mut self.right, rel, &prefix, &mut removed);
            self.right_dirs
                .retain(|r| r != rel && !r.starts_with(&prefix));
            self.right_subtree
                .retain(|k, _| k != rel && !k.starts_with(&prefix));
            self.right_total = self.right_total.saturating_sub(removed);
        }
        self.content
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
        self.crcs.retain(|k, _| k != rel && !k.starts_with(&prefix));
        self.hashes
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
        self.dir_status
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
        for ancestor in ancestors(rel) {
            let slot = if is_left {
                &mut self.left_subtree
            } else {
                &mut self.right_subtree
            };
            if let Some(n) = slot.get_mut(&ancestor) {
                *n = n.saturating_sub(removed);
            }
        }
        self.reindex();
    }

    /// 某侧磁盘上新增 / 改动了 `rel` 这棵子树：就地重读这一段元数据补进索引，
    /// 不整棵目录重扫。磁盘上已不存在时等价于 [`drop_side`]。
    pub fn relist_side(&mut self, is_left: bool, rel: &str) {
        self.drop_side(is_left, rel);
        let root = if is_left {
            &self.left_root
        } else {
            &self.right_root
        };
        let dir_path = root.join(rel);
        if !dir_path.is_dir() {
            return;
        }
        let (map, subtree, dirs, total) = if is_left {
            (
                &mut self.left,
                &mut self.left_subtree,
                &mut self.left_dirs,
                &mut self.left_total,
            )
        } else {
            (
                &mut self.right,
                &mut self.right_subtree,
                &mut self.right_dirs,
                &mut self.right_total,
            )
        };
        let mut stack: Vec<(String, PathBuf)> = vec![(rel.to_string(), dir_path.clone())];
        let (parent, name) = split_rel(rel);
        if let Ok(meta) = std::fs::metadata(&dir_path) {
            let is_dir = meta.is_dir();
            let child = Child {
                name: name.to_string(),
                is_dir,
                size: meta.len(),
                mtime: meta.modified().ok().and_then(to_millis),
            };
            let siblings = map.entry(parent.to_string()).or_default();
            match siblings.iter_mut().find(|c| c.name == name) {
                Some(existing) => *existing = child.clone(),
                None => siblings.push(child),
            }
            siblings.sort_by(|a, b| a.name.cmp(&b.name));
            if is_dir {
                dirs.insert(rel.to_string());
            }
            *total += 1;
            for ancestor in ancestors(rel) {
                *subtree.entry(ancestor).or_default() += 1;
            }
        }
        while let Some((dir_rel, dir_path)) = stack.pop() {
            let Ok(entries) = read_sorted(&dir_path) else {
                continue;
            };
            let mut children = Vec::new();
            for entry in entries {
                let Ok(meta) = entry.metadata() else { continue };
                let name = entry.file_name().to_string_lossy().to_string();
                let full = join_rel(&dir_rel, &name);
                let is_dir = meta.is_dir();
                children.push(Child {
                    name,
                    is_dir,
                    size: meta.len(),
                    mtime: meta.modified().ok().and_then(to_millis),
                });
                *total += 1;
                for ancestor in ancestors(&full) {
                    *subtree.entry(ancestor).or_default() += 1;
                }
                if is_dir {
                    dirs.insert(full.clone());
                    stack.push((full, entry.path()));
                }
            }
            if !children.is_empty() {
                children.sort_by(|a, b| a.name.cmp(&b.name));
                map.insert(dir_rel, children);
            }
        }
        self.reindex();
    }

    /// 某个目录的结论（按当前过滤规则算过的）。没有这个目录时按「不同」保守处理。
    pub fn dir_status_of(&self, rel: &str) -> Status {
        *self.dir_status.get(rel).unwrap_or(&Status::Different)
    }

    /// 被规则排掉的目录集合（含被排掉的祖先下面的整棵子树），带缓存。
    ///
    /// 界面每翻一页都要问一次「哪些目录被排掉了」；几万个目录 × 几十次翻页
    /// 就是十几秒的假卡顿，所以规则不变就复用同一份集合。
    fn hidden_set(&mut self) -> Arc<HashSet<String>> {
        if let Some(set) = &self.hidden {
            return set.clone();
        }
        let set = Arc::new(self.compute_hidden_dirs());
        self.hidden = Some(set.clone());
        set
    }

    fn compute_hidden_dirs(&self) -> HashSet<String> {
        let mut hidden: HashSet<String> = HashSet::new();
        if self.skip.is_empty() {
            return hidden;
        }
        let mut dirs: Vec<String> = self
            .left_dirs
            .iter()
            .chain(self.right_dirs.iter())
            .cloned()
            .collect();
        // 浅的先判：祖先落在集合里，子孙靠 `has_hidden_ancestor` 跟上。重复项无害。
        dirs.sort_by_key(|rel| depth_of(rel));
        for rel in dirs {
            if rel.is_empty() {
                continue;
            }
            if !self.skip.keeps(&rel, true) || has_hidden_ancestor(&hidden, &rel) {
                hidden.insert(rel);
            }
        }
        hidden
    }

    /// Walk the union tree bottom-up and give every folder a verdict.
    /// 统计与目录结论全部基于「同名子项的结论」汇总，文件夹自己的大小 / 创建时间 /
    /// 修改时间一概不参与：**同名文件夹里的文件按规则都一样，这个文件夹就是相同**。
    ///
    /// 还没按内容规则读过的那一对（扫描阶段只按大小筛出来的「疑似」）不算差异，
    /// 记进 [`DirStats::pending`]，父目录先不因为它变成「不同」——同一份文本只差
    /// CRLF / BOM 的对，字节数差几个，以前就是这么把整棵 docs 树误报成不同的。
    /// 快速档不读内容，它的口径本来就是「只看大小 + 时间」，那一档照旧按大小下结论。
    ///
    /// 被过滤掉的条目当成**不存在**（UX-38）：一个目录里看得见的东西全都相同，
    /// 那这个目录就是相同的，「仅差异」里整条消失——找差异的人不该被
    /// 「里面只有被排除的构建产物不同」的目录牵着走。
    fn index_directories(&mut self) {
        self.stats = DirStats::default();
        // Empty folders have no children map entry, so the dir set is the
        // authority on which folders exist at all.
        let mut dirs: Vec<String> = self.left_dirs.iter().cloned().collect();
        for rel in &self.right_dirs {
            if !self.left_dirs.contains(rel) {
                dirs.push(rel.clone());
            }
        }
        dirs.sort_by_key(|rel| std::cmp::Reverse(depth_of(rel)));
        let hidden = self.hidden_set();

        for rel in dirs {
            // 规则把整个目录排掉了：它自己不算、也不往父目录里报。
            if hidden.contains(&rel) {
                self.dir_status.insert(rel, Status::Same);
                continue;
            }
            let mut delta = DirStats::default();
            let mut all_same = true;

            {
                let l = self.left.get(&rel);
                let r = self.right.get(&rel);
                for (name, a, b) in union(&l, &r).into_iter() {
                    let child_rel = join_rel(&rel, name);
                    let is_dir = a.map(|v| v.is_dir).unwrap_or(false)
                        || b.map(|v| v.is_dir).unwrap_or(false);
                    if !self.skip.keeps(&child_rel, is_dir) || hidden.contains(&child_rel) {
                        continue;
                    }
                    match (a, b) {
                        (Some(a), Some(b)) if a.is_dir && b.is_dir => {
                            // A shallow session knows the folders exist but not
                            // what is inside them; call them same for now and let
                            // the deep scan correct this.
                            let status = if self.shallow {
                                *self.dir_status.get(&child_rel).unwrap_or(&Status::Same)
                            } else {
                                *self
                                    .dir_status
                                    .get(&child_rel)
                                    .unwrap_or(&Status::Different)
                            };
                            if status != Status::Same {
                                all_same = false;
                            }
                            count_stat(&mut delta, status);
                        }
                        (Some(a), Some(b)) if !a.is_dir && !b.is_dir => {
                            // 内容结论优先；没校验过的才退回按大小算。
                            match self.content.get(&child_rel).copied() {
                                Some(true) => {
                                    count_stat(&mut delta, Status::Same);
                                    if let (Some(x), Some(y)) = (a.mtime, b.mtime)
                                        && (x - y).abs() > MINOR_TOLERANCE_MS
                                    {
                                        delta.minor += 1;
                                    }
                                }
                                Some(false) => {
                                    all_same = false;
                                    count_stat(&mut delta, Status::Different);
                                }
                                // 元数据只能说明「疑似」：这一对还没按内容规则读过。
                                // 目录结论得等内容确认，先记成待确认，不把父目录拖进
                                // 「仅差异」—— 同一份文本只差 CRLF / BOM 的对，字节数
                                // 差几个，以前就是这么把整棵 docs 树误报成不同的。
                                // 快速档不读内容，它的口径本来就是只看大小 + 时间，
                                // 那一档照旧按大小下结论（`None` 走到下面的分支）。
                                None if self.opts.content != ContentMode::Quick => {
                                    delta.pending += 1;
                                }
                                None => {
                                    let same = a.size == b.size;
                                    if same {
                                        count_stat(&mut delta, Status::Same);
                                        if let (Some(x), Some(y)) = (a.mtime, b.mtime)
                                            && (x - y).abs() > MINOR_TOLERANCE_MS
                                        {
                                            delta.minor += 1;
                                        }
                                    } else {
                                        all_same = false;
                                        count_stat(&mut delta, Status::Different);
                                    }
                                }
                            }
                        }
                        (Some(_), Some(_)) => {
                            all_same = false;
                            count_stat(&mut delta, Status::Different);
                        }
                        (Some(_), None) => {
                            all_same = false;
                            count_stat(&mut delta, Status::LeftOnly);
                        }
                        (None, Some(_)) => {
                            all_same = false;
                            count_stat(&mut delta, Status::RightOnly);
                        }
                        (None, None) => {}
                    }
                }
            }

            self.stats.same += delta.same;
            self.stats.different += delta.different;
            self.stats.left_only += delta.left_only;
            self.stats.right_only += delta.right_only;
            self.stats.minor += delta.minor;
            self.stats.pending += delta.pending;
            self.dir_status.insert(
                rel,
                if all_same {
                    Status::Same
                } else {
                    Status::Different
                },
            );
        }
    }

    pub fn stats(&self) -> DirStats {
        self.stats
    }

    pub fn content_read(&self) -> usize {
        self.content_read
    }

    /// 这个会话用了哪一档内容比较（构建它的 `DirOptions::content`）。
    pub fn content_mode(&self) -> ContentMode {
        self.opts.content
    }

    /// 是否读过文件内容（`Quick` 档永远为 false）。
    pub fn content_check(&self) -> bool {
        self.opts.content.reads_content()
    }

    /// 有多少个文件的结论是直接从 CRC 缓存拿的（没有打开文件）。
    pub fn content_from_cache(&self) -> usize {
        self.content_from_cache
    }

    /// Compare one directory, returning `offset..offset+limit` rows of it.
    pub fn children(&mut self, rel: &str, offset: usize, limit: usize) -> Result<DirPage, String> {
        if !rel.is_empty()
            && (rel.split('/').any(|part| part == ".git" || part.is_empty())
                || rel.starts_with('/'))
        {
            return Err("该路径不对".to_string());
        }
        if !self.left_dirs.contains(rel) && !self.right_dirs.contains(rel) {
            return Err(format!("没有这个目录：{rel}"));
        }

        let mut entries = Vec::new();
        let deferred = 0usize;
        // 被过滤框排掉的条目在这里就不存在了：翻页计数、总行数、「N 项」都按看得见的算。
        let hidden = self.hidden_set();
        let mut kept_rows = 0usize;

        {
            let l = self.left.get(rel);
            let r = self.right.get(rel);
            // Folders first, then files, each group by name: the first page is
            // what a person navigates by, and it is usually the folders.
            let mut rows: Vec<(&str, Option<&Child>, Option<&Child>)> = union(&l, &r);
            rows.sort_by(|a, b| {
                let a_dir = a.1.map(|v| v.is_dir).unwrap_or(false)
                    || a.2.map(|v| v.is_dir).unwrap_or(false);
                let b_dir = b.1.map(|v| v.is_dir).unwrap_or(false)
                    || b.2.map(|v| v.is_dir).unwrap_or(false);
                b_dir.cmp(&a_dir).then_with(|| a.0.cmp(b.0))
            });
            let mut index = 0usize;
            for (name, a, b) in rows.into_iter() {
                let look_dir =
                    a.map(|v| v.is_dir).unwrap_or(false) || b.map(|v| v.is_dir).unwrap_or(false);
                let look_rel = join_rel(rel, name);
                if !self.skip.keeps(&look_rel, look_dir) || hidden.contains(&look_rel) {
                    continue;
                }
                kept_rows += 1;
                if index < offset {
                    index += 1;
                    continue;
                }
                if entries.len() >= limit {
                    break;
                }
                index += 1;

                let child_rel = join_rel(rel, name);
                let child_count = self
                    .left
                    .get(&child_rel)
                    .map(|v| v.len())
                    .unwrap_or(0)
                    .max(self.right.get(&child_rel).map(|v| v.len()).unwrap_or(0));
                let is_dir =
                    a.map(|v| v.is_dir).unwrap_or(false) || b.map(|v| v.is_dir).unwrap_or(false);

                let mut status = Status::Different;
                let mut kind_mismatch = false;
                let mut minor = false;

                match (a, b) {
                    (Some(a), Some(b)) if a.is_dir && b.is_dir => {
                        status = if self.shallow {
                            *self.dir_status.get(&child_rel).unwrap_or(&Status::Same)
                        } else {
                            *self
                                .dir_status
                                .get(&child_rel)
                                .unwrap_or(&Status::Different)
                        };
                    }
                    (Some(a), Some(b)) if !a.is_dir && !b.is_dir => {
                        // 只查缓存：有内容结论就听结论，没校验过（快速模式）才按大小算。
                        // 这里**不读盘**，界面每次重绘都会调进来，读盘会把 UI 线程卡死。
                        let same = pair_same_known(self.content.get(&child_rel), a.size, b.size);
                        status = if same {
                            Status::Same
                        } else {
                            Status::Different
                        };
                        if same
                            && let (Some(x), Some(y)) = (a.mtime, b.mtime)
                            && (x - y).abs() > MINOR_TOLERANCE_MS
                        {
                            minor = true;
                        }
                    }
                    (Some(_), Some(_)) => {
                        kind_mismatch = true;
                        status = Status::Different;
                    }
                    (Some(_), None) => status = Status::LeftOnly,
                    (None, Some(_)) => status = Status::RightOnly,
                    (None, None) => {}
                }

                let collapsed = if is_dir {
                    (*self.left_subtree.get(&child_rel).unwrap_or(&0))
                        .max(*self.right_subtree.get(&child_rel).unwrap_or(&0))
                } else {
                    0
                };

                let crc = self.crcs.get(&child_rel).copied();
                // 摘要只给前 8 位：列宽固定，够看出两侧一不一样。
                let sha = self.hashes.get(&child_rel);
                entries.push(DirNode {
                    rel: child_rel,
                    name: name.to_string(),
                    depth: depth_of(rel) + 1,
                    is_dir,
                    status,
                    left_size: a.map(|v| v.size),
                    right_size: b.map(|v| v.size),
                    left_mtime: a.and_then(|v| v.mtime),
                    right_mtime: b.and_then(|v| v.mtime),
                    left_crc: crc.map(|c| c.0),
                    right_crc: crc.map(|c| c.1),
                    left_sha: sha.map(|(l, _)| l.chars().take(8).collect()),
                    right_sha: sha.map(|(_, r)| r.chars().take(8).collect()),
                    children: child_count,
                    collapsed,
                    kind_mismatch,
                    minor,
                    provisional: is_dir,
                });
            }
        }

        Ok(DirPage {
            entries,
            offset,
            total: kept_rows,
            deferred,
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// 把这份会话的元数据清单拍成快照，交给 [`ScanStore`] 落盘。
    /// 内容校验结论（`content` / `crcs`）不带走——它们比清单更容易过期。
    pub fn snapshot(&self) -> ScanSnapshot {
        let stamp = |root: &PathBuf| -> Option<(u64, i64)> {
            let meta = fs::metadata(root).ok()?;
            let size = if meta.is_dir() { 0 } else { meta.len() };
            let mtime = meta.modified().ok().and_then(to_millis).unwrap_or(0);
            Some((size, mtime))
        };
        ScanSnapshot {
            left_label: self.left_label.clone(),
            right_label: self.right_label.clone(),
            left_total: self.left_total,
            right_total: self.right_total,
            truncated: self.truncated,
            left: self.left.clone(),
            right: self.right.clone(),
            left_subtree: self.left_subtree.clone(),
            right_subtree: self.right_subtree.clone(),
            left_dirs: self.left_dirs.clone(),
            right_dirs: self.right_dirs.clone(),
            left_stamp: stamp(&self.left_root),
            right_stamp: stamp(&self.right_root),
        }
    }
}

/// 这一对文件算不算内容相同。
///
/// 有内容结论（逐字节校验、手动复核、界面发现逐行一致后回填）就听结论的：
/// 写回 / 采用之后清单里还留着写回前的旧大小，再拿旧大小判一次会把已经一致
/// 的文件、以及它所在的目录继续算成差异（UX-24）。没有结论时才退回按大小算。
fn pair_same_known(content: Option<&bool>, left_size: u64, right_size: u64) -> bool {
    match content {
        Some(&same) => same,
        None => left_size == right_size,
    }
}

fn count_stat(stats: &mut DirStats, status: Status) {
    match status {
        Status::Same => stats.same += 1,
        Status::Different => stats.different += 1,
        Status::LeftOnly => stats.left_only += 1,
        Status::RightOnly => stats.right_only += 1,
    }
}

/// Merge two name-sorted child lists into one, keeping both sides' metadata.
fn union<'a>(
    left: &'a Option<&Vec<Child>>,
    right: &'a Option<&Vec<Child>>,
) -> Vec<(&'a str, Option<&'a Child>, Option<&'a Child>)> {
    let mut out = Vec::new();
    let l: &[Child] = left.as_ref().map(|v| v.as_slice()).unwrap_or(&[]);
    let r: &[Child] = right.as_ref().map(|v| v.as_slice()).unwrap_or(&[]);
    let (mut i, mut j) = (0, 0);
    while i < l.len() || j < r.len() {
        match (l.get(i), r.get(j)) {
            (Some(a), Some(b)) => match a.name.cmp(&b.name) {
                std::cmp::Ordering::Less => {
                    out.push((a.name.as_str(), Some(a), None));
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    out.push((b.name.as_str(), None, Some(b)));
                    j += 1;
                }
                std::cmp::Ordering::Equal => {
                    out.push((a.name.as_str(), Some(a), Some(b)));
                    i += 1;
                    j += 1;
                }
            },
            (Some(a), None) => {
                out.push((a.name.as_str(), Some(a), None));
                i += 1;
            }
            (None, Some(b)) => {
                out.push((b.name.as_str(), None, Some(b)));
                j += 1;
            }
            (None, None) => break,
        }
    }
    out
}

/// 一对文件的结论：并行读盘时算在栈上，回到主线程再落进会话（R3）。
#[derive(Default)]
struct PairVerdict {
    same: Option<bool>,
    crcs: Option<(u32, u32)>,
    hashes: Option<(String, String)>,
    cached: bool,
}

/// 读盘并发度：按核数，`FCMP_JOBS` 可覆盖。上限压住，别让几十条线程抢同一个盘。
fn scan_jobs() -> usize {
    if let Some(jobs) = std::env::var("FCMP_JOBS")
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
    {
        return jobs.clamp(1, 32);
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8)
}

/// 一批对分给几条线程各读各的，回来按原顺序排好（R3）。
fn judge_chunk(
    left_root: &Path,
    right_root: &Path,
    chunk: &[(String, u64)],
    mode: ContentMode,
    cancel: &Arc<AtomicBool>,
    cache: Option<&Arc<std::sync::Mutex<CrcCache>>>,
    jobs: usize,
) -> Vec<(String, PairVerdict)> {
    let judge =
        |rel: &str, size: u64| judge_pair(left_root, right_root, rel, size, mode, cancel, cache);
    let workers = jobs.min(chunk.len()).max(1);
    if workers == 1 {
        return chunk
            .iter()
            .map(|(rel, size)| (rel.clone(), judge(rel, *size)))
            .collect();
    }
    let mut out: Vec<(usize, String, PairVerdict)> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for stripe in 0..workers {
            let part: Vec<(usize, &(String, u64))> = chunk
                .iter()
                .enumerate()
                .skip(stripe)
                .step_by(workers)
                .collect();
            handles.push(scope.spawn(move || {
                part.into_iter()
                    .map(|(ix, (rel, size))| (ix, rel.clone(), judge(rel, *size)))
                    .collect::<Vec<_>>()
            }));
        }
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap_or_default())
            .collect()
    });
    out.sort_by_key(|(ix, ..)| *ix);
    out.into_iter()
        .map(|(_, rel, verdict)| (rel, verdict))
        .collect()
}

/// 按当前档位比一对同名文件，结论与统计都留在返回值里。
fn judge_pair(
    left_root: &Path,
    right_root: &Path,
    rel: &str,
    size: u64,
    mode: ContentMode,
    cancel: &Arc<AtomicBool>,
    cache: Option<&Arc<std::sync::Mutex<CrcCache>>>,
) -> PairVerdict {
    let left_path = left_root.join(rel);
    let right_path = right_root.join(rel);
    // 漏斗顺序（便宜的在前，贵的在后）：
    //   ① 名称配对 —— 外层已经做完；
    //   ② 大小不同 → 按文本判等（跳 BOM、折 CRLF/LF）。同一份文本、一侧带 BOM
    //      或换行符不同，字节数就差几个，这种对不能算差异，否则它的父目录会跟着
    //      出现在「仅差异」里，跟用户的用法相反；
    //   ③ 剩下的才读内容（逐块 / CRC / SHA）。CRC 缓存命中就零读盘，所以同一个
    //      目录第二次重扫本来就不读文件。
    // 目录结论永远由子项汇总，文件夹自身的时间戳不参与（见 `index_directories`）。
    let mut verdict = PairVerdict {
        same: match (mode, stat_sig(&left_path), stat_sig(&right_path)) {
            (ContentMode::Quick | ContentMode::Smart, ..) => None,
            (_, Ok((left_size, _)), Ok((right_size, _))) if left_size != right_size => {
                text_same(&left_path, &right_path, cancel)
            }
            _ => None,
        },
        ..Default::default()
    };
    if verdict.same.is_some() {
        return verdict;
    }
    match mode {
        ContentMode::Quick => {}
        ContentMode::Binary => {
            if let Some((same, crcs)) = same_and_crc(&left_path, &right_path, cancel, cache) {
                verdict.same = Some(same);
                verdict.crcs = crcs;
            }
        }
        ContentMode::Crc => {
            if let Some((same, cached, left_crc, right_crc)) =
                crc_same(&left_path, &right_path, size, cancel, cache)
            {
                verdict.same = Some(same);
                verdict.cached = cached;
                verdict.crcs = Some((left_crc, right_crc));
            }
        }
        ContentMode::Sha => {
            if let Some((same, cached, left_hex, right_hex)) =
                sha_same(&left_path, &right_path, size, cancel, cache)
            {
                verdict.same = Some(same);
                verdict.cached = cached;
                verdict.hashes = Some((left_hex, right_hex));
            }
        }
        // 智能档：Word 比正文、Excel 比单元格、文本折换行符，其余逐字节。
        // 它比二进制档慢（docx/xlsx 要解包），但「内容一样」才是结论。
        ContentMode::Smart => verdict.same = smart_same(&left_path, &right_path, cancel),
    }
    verdict
}

#[allow(dead_code)]
fn same_bytes(left: &Path, right: &Path, cancel: &AtomicBool) -> io::Result<bool> {
    let mut a = fs::File::open(left)?;
    let mut b = fs::File::open(right)?;
    let mut buf_a = vec![0u8; CHUNK];
    let mut buf_b = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "比较已取消"));
        }
        let na = read_chunk(&mut a, &mut buf_a)?;
        let nb = read_chunk(&mut b, &mut buf_b)?;
        if na != nb || buf_a[..na] != buf_b[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

/// 二进制档的「一趟两件事」：逐块比到第一个不同的字节就停，同时把比过的那部分
/// 喂给 CRC32。于是逐字节相同的文件拿到 (true, 两个 CRC32)，不同的文件立刻返回
/// (false, None)——校验值一列因此有值，而不用为它多读一遍盘。
fn same_and_crc(
    left: &Path,
    right: &Path,
    cancel: &AtomicBool,
    cache: Option<&Arc<std::sync::Mutex<CrcCache>>>,
) -> Option<(bool, Option<(u32, u32)>)> {
    let (lsize, lmtime) = stat_sig(left).ok()?;
    let (rsize, rmtime) = stat_sig(right).ok()?;
    if lsize != rsize {
        // 大小不同不等于内容不同：同一份文本，一侧带 UTF-8 BOM、或者一行是 CRLF
        // 一行是 LF，字节数就差几个。这种对按文本层判等 —— 文本视图对同一对文件
        // 说的也是 `files are identical`，目录里不能反过来说它们有差异。
        return Some((text_same(left, right, cancel).unwrap_or(false), None));
    }
    // 缓存里两侧都有现成的校验值：一个字节都不读。
    if let Some(cache) = cache
        && let Ok(mut guard) = cache.lock()
        && let (Some(a), Some(b)) = (
            guard.lookup(left, lsize, lmtime),
            guard.lookup(right, rsize, rmtime),
        )
    {
        return Some((a == b, Some((a, b))));
    }
    let mut a = fs::File::open(left).ok()?;
    let mut b = fs::File::open(right).ok()?;
    let mut buf_a = vec![0u8; CHUNK];
    let mut buf_b = vec![0u8; CHUNK];
    let mut crc_a = crc32fast::Hasher::new();
    let mut crc_b = crc32fast::Hasher::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let na = read_chunk(&mut a, &mut buf_a).ok()?;
        let nb = read_chunk(&mut b, &mut buf_b).ok()?;
        if na != nb || buf_a[..na] != buf_b[..nb] {
            // 已经不同：大文件就此打住（省掉整份读盘），小文件顺手把剩下的读完，
            // 让差异行在 CRC 列里也有值，而不是一片「—」。
            if lsize > CRC_FINISH_MAX {
                return Some((false, None));
            }
            crc_a.update(&buf_a[..na]);
            crc_b.update(&buf_b[..nb]);
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let ra = read_chunk(&mut a, &mut buf_a).ok()?;
                let rb = read_chunk(&mut b, &mut buf_b).ok()?;
                if ra > 0 {
                    crc_a.update(&buf_a[..ra]);
                }
                if rb > 0 {
                    crc_b.update(&buf_b[..rb]);
                }
                if ra == 0 && rb == 0 {
                    break;
                }
            }
            let (ca, cb) = (crc_a.finalize(), crc_b.finalize());
            if let Some(cache) = cache {
                if let Ok(mut guard) = cache.lock() {
                    guard.put(left, lsize, lmtime, ca);
                    guard.put(right, rsize, rmtime, cb);
                }
            }
            return Some((false, Some((ca, cb))));
        }
        if na == 0 {
            break;
        }
        crc_a.update(&buf_a[..na]);
        crc_b.update(&buf_b[..nb]);
    }
    let (ca, cb) = (crc_a.finalize(), crc_b.finalize());
    if let Some(cache) = cache {
        if let Ok(mut guard) = cache.lock() {
            guard.put(left, lsize, lmtime, ca);
            guard.put(right, rsize, rmtime, cb);
        }
    }
    Some((true, Some((ca, cb))))
}

/// 大小不同时愿意按文本判等的体积上限：再大的对基本不会是「只差 BOM / 换行符」，
/// 全读一遍不值当。
const TEXT_SAME_MAX: u64 = 64 * 1024 * 1024;

/// 智能档愿意解包比内容的 Office 文档上限。再大就按字节比：解析一个上百 MB 的
/// xlsx / docx 要好几秒，目录扫描里等不起。
const SMART_MAX_OFFICE: u64 = 24 * 1024 * 1024;

/// 智能档的一对：先按格式挑比法，挑不出来才退回逐字节。
///
/// - Word（.docx）：比**正文**（段落文本拼起来），zip 里的时间戳、修订作者、
///   不同的压缩级别都不参与 —— 这正是一份 word 文档「内容有没有变」的意思；
/// - Excel（.xlsx）：比**单元格**（按 `Sheet!Address` 对齐），同样不看内部结构；
/// - 其它两侧都是文本：折掉 BOM 与 CRLF/LF 后逐字节比（口径同文本视图）；
/// - 其余：逐字节。
///
/// 返回 `None` 表示「这一对判不了」（取消、读盘/解包出错），调用方不写结论。
pub(crate) fn smart_same(left: &Path, right: &Path, cancel: &AtomicBool) -> Option<bool> {
    use crate::office;

    // 太大的 Office 文档不解包：解析一个 100 MB 的 xlsx 要几秒，界面等不起。
    // 这种直接按字节比 —— 结论可能偏保守（同内容换了打包方式会报差异），但不会卡。
    let small = |path: &Path| stat_sig(path).map(|(size, _)| size <= SMART_MAX_OFFICE);
    if !(small(left).ok()? && small(right).ok()?) {
        return same_and_crc(left, right, cancel, None).map(|(same, _)| same);
    }

    if office::is_docx(left) && office::is_docx(right) {
        let (a, b) = (
            office::docx_text(left).ok()?,
            office::docx_text(right).ok()?,
        );
        return Some(a == b);
    }
    if office::is_xlsx(left) && office::is_xlsx(right) {
        let diff = office::xlsx_diff(left, right).ok()?;
        // 单元格、合并区都对齐过一遍，没有一处不同才算相同；比到一半被截断的
        // 不给「相同」的结论（宁可留着差异，也不谎报干净）。
        return Some(
            !diff.truncated
                && diff.different == 0
                && diff.left_only == 0
                && diff.right_only == 0
                && diff.merge_different == 0,
        );
    }
    // 剩下的是「不是 Word / Excel」的一对：先逐字节比一次（字节一样就完事，最便宜），
    // 字节不一样时**只有大小不同**才值得再折掉 BOM / CRLF 判一遍 —— 大小相同还字节
    // 不同，那就是两份真不一样的二进制（.gz、.pptx 之类），不能因为「不像文本」就
    // 判成不同，也不能反过来判成相同。
    if let Some((same, _)) = same_and_crc(left, right, cancel, None) {
        if same {
            return Some(true);
        }
    } else {
        return None;
    }
    let (lsize, _) = stat_sig(left).ok()?;
    let (rsize, _) = stat_sig(right).ok()?;
    if lsize != rsize {
        return text_same(left, right, cancel);
    }
    Some(false)
}

/// 两侧大小不同时，判它们是不是「同一份文本」：只看两件事——开头有没有 UTF-8 BOM、
/// 行尾是 CRLF 还是 LF。折完之后逐字节相同就是内容相同。
///
/// 口径跟文本视图一致（`files are identical`），所以目录里那些「只差换行符 / BOM」
/// 的对不再算差异，「仅差异」下也就不再列出来。
///
/// 不是文本的东西一律说「不相等」：任一侧出现 NUL 字节、或者整份不是合法 UTF-8、
/// 或者带 UTF-16 BOM（那是编码不同，不是换行不同），都不掺和。取消、读盘失败按
/// 「判不出来」返回 `None`，调用方落回「不同」。
fn text_same(left: &Path, right: &Path, cancel: &AtomicBool) -> Option<bool> {
    let (lsize, _) = stat_sig(left).ok()?;
    let (rsize, _) = stat_sig(right).ok()?;
    let (small, big) = if lsize <= rsize {
        (lsize, rsize)
    } else {
        (rsize, lsize)
    };
    // BOM 只差 3 个字节，CRLF→LF 最多把体积砍一半；差得离谱的连读都不读。
    if big > TEXT_SAME_MAX || small.saturating_mul(2).saturating_add(16) < big {
        return Some(false);
    }
    let mut a = TextProbe::open(left)?;
    let mut b = TextProbe::open(right)?;
    let mut steps = 0u32;
    loop {
        steps = steps.wrapping_add(1);
        if steps % 4096 == 0 && cancel.load(Ordering::Relaxed) {
            return None;
        }
        let (x, y) = (a.next(), b.next());
        if a.bad || b.bad {
            return Some(false);
        }
        match (x, y) {
            (Some(x), Some(y)) if x == y => {}
            (None, None) => return Some(true),
            _ => return Some(false),
        }
    }
}

/// 文本判等用的读取器：跳过开头的 UTF-8 BOM，把 CRLF（和孤零零的 CR）折成 LF，
/// 顺手确认整份是合法 UTF-8、并且没有 NUL —— 不满足就把 `bad` 置上，判等直接放弃。
struct TextProbe {
    file: fs::File,
    /// 从文件里读出来的原始字节。
    raw: Vec<u8>,
    /// 折完以后等着一层层吐出去的字节。
    out: Vec<u8>,
    /// `out` 里吐到第几个字节。
    pos: usize,
    /// 开头的 BOM 已经吃掉、还没处理完的那几个字节。
    pending: Vec<u8>,
    /// 这一对还没吐出来的 CR（等下一个字节看是不是 LF）。
    pending_cr: bool,
    /// 上一块末尾没凑齐的多字节尾巴。
    tail: Vec<u8>,
    eof: bool,
    bad: bool,
}

impl TextProbe {
    fn open(path: &Path) -> Option<Self> {
        let mut file = fs::File::open(path).ok()?;
        let mut head = [0u8; 3];
        let mut filled = 0usize;
        while filled < head.len() {
            match file.read(&mut head[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(_) => return None,
            }
        }
        let mut probe = TextProbe {
            file,
            raw: vec![0u8; CHUNK],
            out: Vec::with_capacity(CHUNK),
            pos: 0,
            pending: Vec::new(),
            pending_cr: false,
            tail: Vec::new(),
            eof: false,
            bad: false,
        };
        let bom = filled == 3 && head == [0xEF, 0xBB, 0xBF];
        // UTF-16 的 BOM：编码不同，不按文本判等。
        let wide = filled >= 2
            && ((head[0] == 0xFF && head[1] == 0xFE) || (head[0] == 0xFE && head[1] == 0xFF));
        if wide {
            probe.bad = true;
        } else if !bom {
            probe.pending.extend_from_slice(&head[..filled]);
        }
        Some(probe)
    }

    /// 再看一块：把原始字节校验 + 折叠成 `out`。返回有没有新的字节可吐。
    fn fill(&mut self) -> bool {
        loop {
            let chunk: Vec<u8> = if self.pending.is_empty() {
                if self.eof {
                    return false;
                }
                let got = match self.file.read(&mut self.raw) {
                    Ok(n) => n,
                    Err(_) => {
                        self.bad = true;
                        return false;
                    }
                };
                if got == 0 {
                    self.eof = true;
                    if !self.tail.is_empty() {
                        // 整份不是合法 UTF-8，尾巴凑不齐了。
                        self.bad = true;
                        return false;
                    }
                    if self.pending_cr {
                        self.pending_cr = false;
                        self.out.clear();
                        self.pos = 0;
                        self.out.push(b'\n');
                        return true;
                    }
                    return false;
                }
                self.raw[..got].to_vec()
            } else {
                std::mem::take(&mut self.pending)
            };

            self.out.clear();
            self.pos = 0;
            for &byte in &chunk {
                if byte == 0 {
                    self.bad = true;
                    return false;
                }
                // UTF-8 校验：凑不齐的多字节尾巴留到下一块。
                self.tail.push(byte);
                match std::str::from_utf8(&self.tail) {
                    Ok(_) => self.tail.clear(),
                    Err(err) if err.error_len().is_none() && self.tail.len() < 4 => {}
                    Err(_) => {
                        self.bad = true;
                        return false;
                    }
                }
                if self.pending_cr {
                    self.pending_cr = false;
                    // CRLF 折成一个 LF；CR 后面不是 LF，CR 自己也算一次换行。
                    self.out.push(b'\n');
                    if byte == b'\n' {
                        continue;
                    }
                }
                if byte == b'\r' {
                    self.pending_cr = true;
                } else {
                    self.out.push(byte);
                }
            }
            if !self.out.is_empty() {
                return true;
            }
            // 这一块全是 CR，继续往后读。
        }
    }

    /// 下一个归一化后的字节；`None` 表示读完了。
    fn next(&mut self) -> Option<u8> {
        loop {
            if self.pos < self.out.len() {
                let byte = self.out[self.pos];
                self.pos += 1;
                return Some(byte);
            }
            if !self.fill() {
                return None;
            }
        }
    }
}

/// 给不走 `DirSession` 的入口（命令行 `--dir`、外部脚本）用的一对文件判等：
/// 按文本口径算（跳 UTF-8 BOM、CRLF 折成 LF、孤立 CR 也算换行），二进制 / 超大文件
/// 一律判不同。跟界面里「智能 / 二进制」档的结论保持一致，避免同一对文件
/// 界面上算相同、命令行却报 `~`。
pub fn text_equivalent(left: &Path, right: &Path) -> bool {
    let cancel = AtomicBool::new(false);
    text_same(left, right, &cancel).unwrap_or(false)
}

fn read_chunk(file: &mut fs::File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// 文件的 `(大小, 修改时间毫秒)`：CRC 缓存就是按这两个值判断「还是不是同一个文件」。
fn stat_sig(path: &Path) -> io::Result<(u64, i64)> {
    let meta = fs::metadata(path)?;
    let mtime = meta.modified().ok().and_then(to_millis).unwrap_or(0);
    Ok((meta.len(), mtime))
}

/// CRC 档：两侧各拿一个 CRC32，相等就算内容相同。
///
/// 返回值第二项表示「这一对是不是靠缓存判出来的」——是的话一个字节都没读。
fn crc_same(
    left: &Path,
    right: &Path,
    size: u64,
    cancel: &AtomicBool,
    cache: Option<&Arc<std::sync::Mutex<CrcCache>>>,
) -> Option<(bool, bool, u32, u32)> {
    let (lsize, lmtime) = stat_sig(left).ok()?;
    let (rsize, rmtime) = stat_sig(right).ok()?;
    if size != u64::MAX && (lsize != size || rsize != size) {
        // 扫描完到这里文件被改过：大小都变了，直接判不同。
        return Some((false, false, 0, 0));
    }
    let size_matches = lsize == rsize;

    let mut cached = true;
    let mut value = |path: &Path, size: u64, mtime: i64| -> Option<u32> {
        if let Some(cache) = cache {
            let mut guard = cache.lock().ok()?;
            if let Some(crc) = guard.lookup(path, size, mtime) {
                return Some(crc);
            }
            cached = false;
            let crc = file_crc(path, cancel).ok()?;
            guard.put(path, size, mtime, crc);
            return Some(crc);
        }
        cached = false;
        file_crc(path, cancel).ok()
    };

    let left_crc = value(left, lsize, lmtime)?;
    let right_crc = value(right, rsize, rmtime)?;
    Some((
        size_matches && left_crc == right_crc,
        cached,
        left_crc,
        right_crc,
    ))
}

pub const DEFAULT_LIMIT: usize = 500_000;

/// SHA 档：两侧各拿一个 SHA-256，相等就算内容相同（同样可以吃缓存）。
fn sha_same(
    left: &Path,
    right: &Path,
    size: u64,
    cancel: &AtomicBool,
    cache: Option<&Arc<std::sync::Mutex<CrcCache>>>,
) -> Option<(bool, bool, String, String)> {
    let (lsize, lmtime) = stat_sig(left).ok()?;
    let (rsize, rmtime) = stat_sig(right).ok()?;
    if size != u64::MAX && (lsize != size || rsize != size) {
        return Some((false, false, String::new(), String::new()));
    }
    let size_matches = lsize == rsize;

    let mut cached = true;
    let mut value = |path: &Path, size: u64, mtime: i64| -> Option<String> {
        if let Some(cache) = cache {
            let mut guard = cache.lock().ok()?;
            if let Some(hex) = guard.lookup_sha(path, size, mtime) {
                return Some(hex);
            }
            cached = false;
            let hex = file_sha256(path, cancel).ok()?;
            guard.put_sha(path, size, mtime, hex.clone());
            return Some(hex);
        }
        cached = false;
        file_sha256(path, cancel).ok()
    };

    let left_hex = value(left, lsize, lmtime)?;
    let right_hex = value(right, rsize, rmtime)?;
    Some((
        size_matches && left_hex == right_hex,
        cached,
        left_hex,
        right_hex,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_merges_names() {
        let left = vec![
            Child {
                name: "a".into(),
                is_dir: false,
                size: 1,
                mtime: None,
            },
            Child {
                name: "c".into(),
                is_dir: false,
                size: 1,
                mtime: None,
            },
        ];
        let right = vec![Child {
            name: "b".into(),
            is_dir: false,
            size: 1,
            mtime: None,
        }];
        let l = Some(&left);
        let r = Some(&right);
        assert_eq!(union(&l, &r).len(), 3);
    }

    /// UX-38：一个目录里只有被过滤掉的构建产物不同，目录本身就该是「相同」。
    /// 用户的原话是「文件夹的差异主要看里面文件的内容」，看不见的东西不该继续算差异。
    #[test]
    fn excluded_build_output_does_not_keep_a_folder_different() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("src/app/bin/Release")).unwrap();
            std::fs::write(root.join("src/app/main.cs"), b"same").unwrap();
        }
        // 只有左侧有构建产物：不排除的话，src 整条都是差异。
        std::fs::write(left.join("src/app/bin/Release/app.exe"), b"binary").unwrap();

        let mut session = open(
            &left,
            &right,
            DirOptions::quick(),
            10_000,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            session.dir_status.get("src"),
            Some(&Status::Different),
            "没过滤时 bin 里的产物让 src 变差异"
        );
        let page = session.children("src/app", 0, 100).unwrap();
        assert!(
            page.entries.iter().any(|node| node.name == "bin"),
            "没过滤时 bin 是看得见的"
        );

        session.set_exclusions(Patterns::parse("bin/"));
        assert_eq!(
            session.dir_status.get(""),
            Some(&Status::Same),
            "把 bin 排掉之后整棵树都相同"
        );
        assert_eq!(session.dir_status.get("src/app"), Some(&Status::Same));
        let page = session.children("src/app", 0, 100).unwrap();
        assert!(
            !page.entries.iter().any(|node| node.name == "bin"),
            "被排除的目录不该再列出来"
        );
        assert_eq!(page.total, 1, "总行数也只算看得见的");
        // 统计跟着走：没有差异了。
        assert_eq!(session.stats().different, 0);
    }

    /// 预算用完以后，目录行必须还在（原来整体停下，后面的目录凭空消失）。
    #[test]
    fn truncation_keeps_the_dir_skeleton() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("sub")).unwrap();
            std::fs::write(root.join("a.txt"), b"a").unwrap();
            std::fs::write(root.join("sub/inner.txt"), b"b").unwrap();
        }
        let session = open(
            &left,
            &right,
            DirOptions::quick(),
            1,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
        )
        .unwrap();
        assert!(session.truncated, "上限 1 项必然截断");
        let mut session = session;
        let page = session.children("", 0, 100).unwrap();
        let names: Vec<&str> = page.entries.iter().map(|n| n.name.as_str()).collect();
        assert!(names.contains(&"sub"), "目录骨架要保留：{names:?}");
    }

    /// UX-24：子目录里仅一个「大小同、时间不同、内容同」的文件，回填一致后
    /// 该目录在「仅差异」下消失（目录结论变 Same，统计计入相同）。
    #[test]
    fn subdir_with_one_same_content_file_disappears_after_backfill() {
        use std::time::{Duration, SystemTime};
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("sub")).unwrap();
            std::fs::write(root.join("sub/a.txt"), b"hello").unwrap();
        }
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        for (path, secs) in [
            (left.join("sub/a.txt"), 1_700_000_000u64),
            (right.join("sub/a.txt"), 1_600_000_000u64),
        ] {
            std::fs::set_times(path, std::fs::FileTimes::new().set_modified(at(secs))).unwrap();
        }
        let mut session = open(
            &left,
            &right,
            DirOptions::plain(),
            100,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
        )
        .unwrap();
        let sub_status = |session: &mut DirSession| {
            session
                .children("", 0, 100)
                .unwrap()
                .entries
                .into_iter()
                .find(|e| e.name == "sub")
                .map(|e| e.status)
                .unwrap()
        };
        // 假设此前这一对已被判成不同（内容结论 false），目录跟着算差异。
        session.set_content("sub/a.txt", false);
        assert_eq!(sub_status(&mut session), Status::Different);
        // 界面上发现两边逐行一致，回填内容相同：目录立刻变回相同。
        session.mark_content_same("sub/a.txt");
        assert_eq!(
            sub_status(&mut session),
            Status::Same,
            "回填一致后子目录应从仅差异里消失"
        );
        assert_eq!(session.dir_status.get("sub"), Some(&Status::Same));
        assert_eq!(session.dir_status.get(""), Some(&Status::Same));
        let inner = session
            .children("sub", 0, 100)
            .unwrap()
            .entries
            .into_iter()
            .find(|e| e.name == "a.txt")
            .unwrap();
        assert_eq!(inner.status, Status::Same);
    }

    /// UX-24：写回 / 采用之后清单里的旧大小还没刷新（左边原来 3 字节、右边 4 字节），
    /// 只要内容结论已经回填成相同，文件与所在目录都不能再按旧大小算差异。
    #[test]
    fn stale_size_does_not_keep_a_resolved_subdir_different() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("sub")).unwrap();
        }
        std::fs::write(left.join("sub/a.txt"), b"abc").unwrap();
        std::fs::write(right.join("sub/a.txt"), b"abcd").unwrap();
        let mut session = open(
            &left,
            &right,
            DirOptions::plain(),
            100,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
        )
        .unwrap();
        let sub_status = |session: &mut DirSession| {
            session
                .children("", 0, 100)
                .unwrap()
                .entries
                .into_iter()
                .find(|e| e.name == "sub")
                .map(|e| e.status)
                .unwrap()
        };
        assert_eq!(sub_status(&mut session), Status::Different);
        // 用户采用了另一侧：磁盘上两边现在一样长也一样内容，但会话清单还是旧大小。
        std::fs::write(left.join("sub/a.txt"), b"abcd").unwrap();
        session.mark_content_same("sub/a.txt");
        assert_eq!(sub_status(&mut session), Status::Same);
        let inner = session
            .children("sub", 0, 100)
            .unwrap()
            .entries
            .into_iter()
            .find(|e| e.name == "a.txt")
            .unwrap();
        assert_eq!(inner.status, Status::Same);
    }

    /// UX-32：大小不同但文本等价（有无 BOM、CRLF↔LF）算内容相同 —— 文本视图对
    /// 同一对文件说的就是 `files are identical`，目录里不能反过来说它们有差异；
    /// 真正的差异（只差末尾换行、二进制里的 NUL）照旧算不同。
    #[test]
    fn bom_and_crlf_only_differences_are_the_same_content() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        for root in [&left, &right] {
            std::fs::create_dir_all(root).unwrap();
        }
        std::fs::write(left.join("crlf.txt"), b"a\r\nb\r\n").unwrap();
        std::fs::write(right.join("crlf.txt"), b"a\nb\n").unwrap();
        std::fs::write(left.join("bom.txt"), b"hello\n").unwrap();
        std::fs::write(right.join("bom.txt"), b"\xEF\xBB\xBFhello\n").unwrap();
        std::fs::write(left.join("eof.txt"), b"hello").unwrap();
        std::fs::write(right.join("eof.txt"), b"hello\n").unwrap();
        std::fs::write(left.join("bin.dat"), b"\x00\r\n").unwrap();
        std::fs::write(right.join("bin.dat"), b"\x00\n").unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let mut session = open(
            &left,
            &right,
            DirOptions::plain(),
            100,
            cancel.clone(),
            &mut |_| {},
        )
        .unwrap();
        session.verify_contents(&cancel, &mut |_| {}, None);
        session.reindex();
        let status_of = |session: &mut DirSession, name: &str| {
            session
                .children("", 0, 100)
                .unwrap()
                .entries
                .into_iter()
                .find(|e| e.name == name)
                .map(|e| e.status)
                .unwrap()
        };
        assert_eq!(status_of(&mut session, "crlf.txt"), Status::Same, "CRLF↔LF");
        assert_eq!(status_of(&mut session, "bom.txt"), Status::Same, "有无 BOM");
        assert_eq!(
            status_of(&mut session, "eof.txt"),
            Status::Different,
            "只差末尾换行还算不同"
        );
        assert_eq!(
            status_of(&mut session, "bin.dat"),
            Status::Different,
            "带 NUL 的二进制不按文本判等"
        );
    }

    /// 「大小不同、内容相同」的对在任何一档里都不该算差异，它的父目录也就不该在
    /// 「仅差异」里露头。CRC / SHA 档原来按原始字节算校验值，BOM / CRLF 对这种
    /// 只差几个字节的对会漏网，父目录跟着被判成差异。
    #[test]
    fn crc_and_sha_modes_also_hide_folders_whose_content_is_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("sub")).unwrap();
        }
        std::fs::write(left.join("sub/crlf.txt"), b"a\r\nb\r\n").unwrap();
        std::fs::write(right.join("sub/crlf.txt"), b"a\nb\n").unwrap();
        std::fs::write(left.join("sub/bom.txt"), b"hello\n").unwrap();
        std::fs::write(right.join("sub/bom.txt"), b"\xEF\xBB\xBFhello\n").unwrap();

        for mode in [
            crate::dirdiff::ContentMode::Crc,
            crate::dirdiff::ContentMode::Sha,
            crate::dirdiff::ContentMode::Binary,
        ] {
            let cancel = Arc::new(AtomicBool::new(false));
            let opts = DirOptions {
                content: mode,
                ..DirOptions::plain()
            };
            let mut session = open(&left, &right, opts, 100, cancel.clone(), &mut |_| {}).unwrap();
            session.verify_contents(&cancel, &mut |_| {}, None);
            session.reindex();
            let entries = session.children("", 0, 100).unwrap().entries;
            let sub = entries.iter().find(|e| e.name == "sub").unwrap();
            assert_eq!(
                sub.status,
                Status::Same,
                "{mode:?}: 子目录内容全同就该判相同"
            );
        }
    }

    /// 智能档（默认）不吃「大小 + 时间一致就算相同」这条捷径：宁可慢，也不能把改过内容
    /// 又改回时间戳的文件报成相同。要快就切「快速」档，要更硬就校验和 / 强校验。
    #[test]
    fn smart_mode_reads_content_even_when_size_and_mtime_agree() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        for root in [&left, &right] {
            std::fs::create_dir_all(root).unwrap();
        }
        std::fs::write(left.join("same.txt"), b"abc\n").unwrap();
        std::fs::write(right.join("same.txt"), b"abd\n").unwrap();
        // 把右边的时间戳改成跟左边一模一样：大小相同 + 时间相同。
        let stamp = std::fs::metadata(left.join("same.txt"))
            .unwrap()
            .modified()
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(right.join("same.txt"))
            .unwrap()
            .set_modified(stamp)
            .unwrap();

        let status_in = |mode| {
            let cancel = Arc::new(AtomicBool::new(false));
            let opts = DirOptions {
                content: mode,
                ..DirOptions::plain()
            };
            let mut session = open(&left, &right, opts, 100, cancel.clone(), &mut |_| {}).unwrap();
            session.verify_contents(&cancel, &mut |_| {}, None);
            session.reindex();
            session
                .children("", 0, 100)
                .unwrap()
                .entries
                .into_iter()
                .find(|e| e.name == "same.txt")
                .unwrap()
                .status
        };

        assert_eq!(
            status_in(crate::dirdiff::ContentMode::Binary),
            Status::Different,
            "智能档：大小 + 时间都对上，也要读一遍内容，字节不同就是差异"
        );
        assert_eq!(
            status_in(crate::dirdiff::ContentMode::Crc),
            Status::Different,
            "校验和档要读内容，字节不同就是差异"
        );
        assert_eq!(
            status_in(crate::dirdiff::ContentMode::Sha),
            Status::Different,
            "强校验档同样要读内容"
        );
    }

    /// 文本判等本身：孤零零的 CR 也算一次换行；NUL 与非 UTF-8 直接说不相等。
    #[test]
    fn text_probe_folds_line_endings_and_rejects_binary() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        let bin = dir.path().join("bin.dat");
        std::fs::write(&a, b"x\ry\r\nz").unwrap();
        std::fs::write(&b, b"x\ny\nz").unwrap();
        std::fs::write(&bin, b"x\0y").unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(text_same(&a, &b, &cancel), Some(true));
        assert_eq!(text_same(&a, &bin, &cancel), Some(false));
    }

    #[test]
    fn scan_store_roundtrip_and_invalidates_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        for root in [&left, &right] {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(root.join("a.txt"), b"a").unwrap();
        }
        let session = open(
            &left,
            &right,
            DirOptions::quick(),
            100,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
        )
        .unwrap();
        let snap = session.snapshot();
        let path = dir.path().join("scan-cache.bin");

        let mut store = ScanStore::default();
        store.put(snap);
        store.save(&path).unwrap();

        let mut back = ScanStore::load(&path);
        let left_s = left.display().to_string();
        let right_s = right.display().to_string();
        assert!(back.get(&left_s, &right_s).is_some(), "同路径同指纹应命中");
        assert_eq!(back.hits(), 1);

        // 根目录内容一变，指纹对不上，缓存必须作废（否则界面会摆过期结果）。
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(left.join("b.txt"), b"b").unwrap();
        assert!(back.get(&left_s, &right_s).is_none(), "根目录变了要作废");
        assert_eq!(back.len(), 0);
    }

    #[test]
    fn scan_store_skips_oversized_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ScanStore::default();
        store.put(ScanSnapshot {
            left_label: dir.path().display().to_string(),
            right_label: dir.path().display().to_string(),
            left_total: ScanStore::MAX_ITEMS + 1,
            right_total: 0,
            truncated: false,
            left: BTreeMap::new(),
            right: BTreeMap::new(),
            left_subtree: HashMap::new(),
            right_subtree: HashMap::new(),
            left_dirs: HashSet::new(),
            right_dirs: HashSet::new(),
            left_stamp: None,
            right_stamp: None,
        });
        assert!(store.is_empty(), "超过 4 万项的清单不入缓存");
    }

    #[test]
    fn drop_side_removes_subtree_and_relist_re_adds_it() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        std::fs::create_dir_all(left.join("pkg/sub")).unwrap();
        std::fs::write(left.join("pkg/a.txt"), b"a").unwrap();
        std::fs::write(left.join("pkg/sub/b.txt"), b"b").unwrap();
        std::fs::write(left.join("solo.txt"), b"solo").unwrap();
        std::fs::create_dir_all(&right).unwrap();

        let mut session = open(
            &left,
            &right,
            DirOptions::quick(),
            10_000,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
        )
        .unwrap();

        let names = |s: &mut DirSession| {
            s.children("", 0, 100)
                .unwrap()
                .entries
                .iter()
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        };
        assert!(names(&mut session).contains(&"pkg".to_string()));
        assert!(names(&mut session).contains(&"solo.txt".to_string()));

        session.drop_side(true, "pkg");
        assert!(!names(&mut session).contains(&"pkg".to_string()));
        assert!(names(&mut session).contains(&"solo.txt".to_string()));
        assert!(!session.left_dirs.contains("pkg/sub"));

        session.relist_side(true, "pkg");
        assert!(names(&mut session).contains(&"pkg".to_string()));
    }

    /// R3：几条线程各读各的，结论与单线程逐条比一模一样，顺序也照原清单。
    #[test]
    fn concurrent_judging_agrees_with_one_thread() {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = (dir.path().join("l"), dir.path().join("r"));
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        let mut pairs = Vec::new();
        for ix in 0..24 {
            let body = format!("file {ix}\n");
            let other = if ix % 3 == 0 {
                format!("file {ix} changed\n")
            } else {
                body.clone()
            };
            std::fs::write(left.join(format!("{ix}.txt")), &body).unwrap();
            std::fs::write(right.join(format!("{ix}.txt")), &other).unwrap();
            pairs.push((format!("{ix}.txt"), body.len() as u64));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let verdicts = |jobs: usize| {
            judge_chunk(
                &left,
                &right,
                &pairs,
                ContentMode::Binary,
                &cancel,
                None,
                jobs,
            )
            .into_iter()
            .map(|(rel, verdict)| (rel, verdict.same))
            .collect::<Vec<_>>()
        };
        let serial = verdicts(1);
        let parallel = verdicts(4);
        assert_eq!(serial, parallel);
        assert_eq!(
            parallel
                .iter()
                .map(|(rel, _)| rel.as_str())
                .collect::<Vec<_>>(),
            pairs
                .iter()
                .map(|(rel, _)| rel.as_str())
                .collect::<Vec<_>>(),
            "回来的顺序照原清单，不按线程先后"
        );
        assert_eq!(
            parallel
                .iter()
                .filter(|(_, same)| *same == Some(false))
                .count(),
            8
        );
    }
}
