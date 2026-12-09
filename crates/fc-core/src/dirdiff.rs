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

use crate::archive::{open_rar, open_sevenz, ZipSource};

const MAX_ENTRIES: usize = 200_000;
const CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Same,
    LeftOnly,
    RightOnly,
    Different,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct DirOptions {
    pub ignore_git: bool,
    pub content_check: bool,
}

impl DirOptions {
    pub fn plain() -> Self {
        Self {
            ignore_git: true,
            content_check: true,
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
    /// Identical descendants folded into this row.
    pub collapsed: usize,
    /// One side is a directory, the other a file.
    pub kind_mismatch: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct DirStats {
    pub same: usize,
    pub different: usize,
    pub left_only: usize,
    pub right_only: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirReport {
    pub entries: Vec<DirEntry>,
    pub stats: DirStats,
    pub elapsed_ms: u128,
    pub truncated: bool,
    pub errors: usize,
    pub left_label: String,
    pub right_label: String,
}

#[derive(Debug, Clone)]
pub struct ManifestEntry {
    pub rel: String,
    pub is_dir: bool,
    pub size: u64,
}

/// A comparable tree: a folder, an archive, later maybe a remote.
pub trait Source {
    fn scan(&mut self) -> std::io::Result<Vec<ManifestEntry>>;
    fn open(&mut self, rel: &str) -> std::io::Result<Box<dyn Read + '_>>;
    fn label(&self) -> String;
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
        walk_local(&self.root, "", &mut out)?;
        Ok(out)
    }

    fn open(&mut self, rel: &str) -> std::io::Result<Box<dyn Read + '_>> {
        let file = fs::File::open(self.root.join(rel))?;
        Ok(Box::new(BufReader::with_capacity(CHUNK, file)))
    }

    fn label(&self) -> String {
        self.root.display().to_string()
    }
}

fn walk_local(dir: &Path, rel: &str, out: &mut Vec<ManifestEntry>) -> std::io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            out.push(ManifestEntry {
                rel: child_rel.clone(),
                is_dir: true,
                size: 0,
            });
            walk_local(&entry.path(), &child_rel, out)?;
        } else {
            out.push(ManifestEntry {
                rel: child_rel,
                is_dir: false,
                size: entry.metadata().map(|m| m.len()).unwrap_or(0),
            });
        }
    }
    Ok(())
}

/// Open a path as a source: folders stay folders, archives are parsed as trees.
pub fn open_source(path: &Path) -> std::io::Result<Box<dyn Source>> {
    if path.is_dir() {
        return Ok(Box::new(LocalSource::new(path)));
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "zip" | "jar" | "war" | "apk" | "docx" | "xlsx" | "pptx" => {
            Ok(Box::new(ZipSource::open(path)?))
        }
        "rar" => open_rar(path),
        "7z" => open_sevenz(path),
        "tar" | "gz" | "tgz" | "bz2" | "xz" => Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!(
                "{}：暂不支持该归档格式（zip / rar / 7z 可直接当目录比较）",
                path.file_name().unwrap_or_default().to_string_lossy()
            ),
        )),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} 既不是目录，也不是可识别的归档",
                path.display()
            ),
        )),
    }
}

pub fn compare_dirs(left: &Path, right: &Path, opts: &DirOptions) -> std::io::Result<DirReport> {
    let mut left_source = open_source(left)?;
    let mut right_source = open_source(right)?;
    compare_sources(&mut *left_source, &mut *right_source, opts)
}

pub fn compare_sources(
    left: &mut dyn Source,
    right: &mut dyn Source,
    opts: &DirOptions,
) -> std::io::Result<DirReport> {
    let started = Instant::now();
    let left_manifest = left.scan()?;
    let right_manifest = right.scan()?;

    let mut builder = Builder {
        opts: *opts,
        left,
        right,
        left_map: HashMap::new(),
        right_map: HashMap::new(),
        left_children: HashMap::new(),
        right_children: HashMap::new(),
        entries: Vec::new(),
        stats: DirStats::default(),
        truncated: false,
    };
    builder.index(left_manifest, true);
    builder.index(right_manifest, false);
    builder.walk("", 0);

    Ok(DirReport {
        entries: builder.entries,
        stats: builder.stats,
        elapsed_ms: started.elapsed().as_millis(),
        truncated: builder.truncated,
        errors: 0,
        left_label: builder.left.label(),
        right_label: builder.right.label(),
    })
}

struct Builder<'a> {
    opts: DirOptions,
    left: &'a mut dyn Source,
    right: &'a mut dyn Source,
    left_map: HashMap<String, (bool, u64)>,
    right_map: HashMap<String, (bool, u64)>,
    left_children: HashMap<String, Vec<String>>,
    right_children: HashMap<String, Vec<String>>,
    entries: Vec<DirEntry>,
    stats: DirStats,
    truncated: bool,
}

impl<'a> Builder<'a> {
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
            map.insert(entry.rel, (entry.is_dir, entry.size));
        }
        for list in children.values_mut() {
            list.sort();
        }
    }

    fn walk(&mut self, parent: &str, depth: usize) -> (bool, usize) {
        if self.truncated || self.entries.len() >= MAX_ENTRIES {
            self.truncated = true;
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
            let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            if self.opts.ignore_git && name == ".git" {
                continue;
            }

            let left = self.left_map.get(&rel).copied();
            let right = self.right_map.get(&rel).copied();

            match (left, right) {
                (Some((l_dir, _)), Some((r_dir, _))) if l_dir && r_dir => {
                    let index = self.push(DirEntry {
                        rel: rel.clone(),
                        name,
                        depth: depth + 1,
                        is_dir: true,
                        status: Status::Different,
                        left_size: None,
                        right_size: None,
                        collapsed: 0,
                        kind_mismatch: false,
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
                (Some((l_dir, l_size)), Some((r_dir, r_size))) if !l_dir && !r_dir => {
                    let same = l_size == r_size
                        && (!self.opts.content_check || self.same_content(&rel));
                    self.push(DirEntry {
                        rel,
                        name,
                        depth: depth + 1,
                        is_dir: false,
                        status: if same { Status::Same } else { Status::Different },
                        left_size: Some(l_size),
                        right_size: Some(r_size),
                        collapsed: 0,
                        kind_mismatch: false,
                    });
                    if same {
                        self.stats.same += 1;
                        same_count += 1;
                    } else {
                        self.stats.different += 1;
                        all_same = false;
                    }
                }
                (Some((_, l_size)), Some((_, r_size))) => {
                    self.push(DirEntry {
                        rel,
                        name,
                        depth: depth + 1,
                        is_dir: left.map(|v| v.0).unwrap_or(false),
                        status: Status::Different,
                        left_size: Some(l_size),
                        right_size: Some(r_size),
                        collapsed: 0,
                        kind_mismatch: true,
                    });
                    self.stats.different += 1;
                    all_same = false;
                }
                (Some((l_dir, l_size)), None) => {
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
                        collapsed: count,
                        kind_mismatch: false,
                    });
                    self.stats.left_only += 1;
                    all_same = false;
                }
                (None, Some((r_dir, r_size))) => {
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
                        collapsed: count,
                        kind_mismatch: false,
                    });
                    self.stats.right_only += 1;
                    all_same = false;
                }
                (None, None) => {}
            }
        }

        (all_same, same_count)
    }

    fn same_content(&mut self, rel: &str) -> bool {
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
    let mut total = 0;
    if let Some(list) = children.get(rel) {
        for child in list {
            total += 1 + count_subtree(children, child);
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
