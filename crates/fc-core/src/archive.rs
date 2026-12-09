//! Zip-backed [`Source`]: lets a `.zip` (or any zip container such as
//! `.jar`/`.apk`/`.docx`) be compared exactly like a folder.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use zip::ZipArchive;

use crate::dirdiff::{ManifestEntry, Source};

pub struct ZipSource {
    archive: ZipArchive<BufReader<File>>,
    /// Directory rel -> child rels.
    children: HashMap<String, Vec<String>>,
    /// rel -> (is_dir, size)
    meta: HashMap<String, (bool, u64)>,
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
            let (rel, is_dir, size) = {
                let entry = self.archive.by_index(i).map_err(zip_err)?;
                let Some(path) = entry.enclosed_name() else {
                    // Absolute or `..` components: refuse to map it into the tree.
                    continue;
                };
                (
                    path_to_rel(&path),
                    entry.is_dir() || entry.name().ends_with('/'),
                    entry.size(),
                )
            };
            if rel.is_empty() {
                continue;
            }

            self.register_dir_chain(&rel);
            if is_dir {
                self.add_entry(&rel, true, size);
            } else {
                self.add_entry(&rel, false, size);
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
                self.add_entry(&child, true, 0);
            }
            parent = child;
        }
    }

    fn add_entry(&mut self, rel: &str, is_dir: bool, size: u64) {
        let parent = match rel.rfind('/') {
            Some(pos) => &rel[..pos],
            None => "",
        };
        let list = self.children.entry(parent.to_string()).or_default();
        if !list.iter().any(|existing| existing == rel) {
            list.push(rel.to_string());
        }
        self.meta.insert(rel.to_string(), (is_dir, size));
    }
}

impl Source for ZipSource {
    fn scan(&mut self) -> std::io::Result<Vec<ManifestEntry>> {
        let mut out = Vec::new();
        for (rel, (is_dir, size)) in &self.meta {
            out.push(ManifestEntry {
                rel: rel.clone(),
                is_dir: *is_dir,
                size: *size,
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

fn zip_err(err: zip::result::ZipError) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string())
}
