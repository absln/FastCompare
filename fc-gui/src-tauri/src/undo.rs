//! Undo history for every write the GUI performs on a real file.
//!
//! Before a file is overwritten, its previous bytes are copied into a blob
//! beside the journal. Saving a new edit clears the redo branch for that file,
//! exactly like a text editor. History survives a restart, because a compare
//! tool that can overwrite files must also be able to take the change back
//! after the window was closed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// A deep tree is not part of content undo; that limit keeps the journal small.
const MAX_ENTRIES: usize = 40;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    path: String,
    label: String,
    blob: Option<String>,
    existed: bool,
    seq: u64,
    time_ms: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    #[serde(default)]
    next_seq: u64,
    #[serde(default)]
    undo: Vec<Entry>,
    #[serde(default)]
    redo: Vec<Entry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryView {
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_label: Option<String>,
    pub redo_label: Option<String>,
    pub path: Option<String>,
}

pub struct Snapshot {
    entry: Entry,
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub struct HistoryStore {
    dir: PathBuf,
    journal: PathBuf,
    state: Mutex<Journal>,
}

impl HistoryStore {
    pub fn load(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let journal = dir.join("journal.json");
        let mut state = fs::read_to_string(&journal)
            .ok()
            .and_then(|text| serde_json::from_str::<Journal>(&text).ok())
            .unwrap_or_default();
        // Blobs are ordinary temp files; a missing one must not make a whole
        // stack unusable, so drop only the damaged entry.
        state.undo.retain(|entry| valid(entry, &dir));
        state.redo.retain(|entry| valid(entry, &dir));
        Self {
            dir,
            journal,
            state: Mutex::new(state),
        }
    }

    /// Copy the target's current bytes aside before it is touched.
    pub fn snapshot(&self, path: &Path, label: &str) -> Result<Snapshot, String> {
        let existed = path.exists();
        if existed && path.is_dir() {
            return Err("内容撤销只针对文件".to_string());
        }
        let blob = if existed {
            fs::create_dir_all(&self.dir).map_err(|err| err.to_string())?;
            let name = format!("{}-{}.bin", now_millis(), unique_suffix());
            let target = self.dir.join(&name);
            fs::copy(path, &target).map_err(|err| format!("备份 {}: {err}", path.display()))?;
            Some(name)
        } else {
            None
        };
        Ok(Snapshot {
            entry: Entry {
                path: fs::canonicalize(path)
                    .unwrap_or_else(|_| path.to_path_buf())
                    .to_string_lossy()
                    .to_string(),
                label: label.to_string(),
                blob,
                existed,
                seq: 0,
                time_ms: now_millis(),
            },
        })
    }

    /// The write succeeded: put the snapshot on the undo stack.
    pub fn commit(&self, mut snapshot: Snapshot) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "撤销记录忙，稍后再试".to_string())?;
        state.next_seq += 1;
        snapshot.entry.seq = state.next_seq;
        let path = snapshot.entry.path.clone();
        // A new write is a new branch: redo entries for this file are obsolete.
        let mut dead = Vec::new();
        state.redo.retain(|entry| {
            if entry.path == path {
                if let Some(blob) = &entry.blob {
                    dead.push(blob.clone());
                }
                false
            } else {
                true
            }
        });
        state.undo.push(snapshot.entry);
        while state.undo.len() > MAX_ENTRIES {
            if let Some(entry) = state.undo.first() {
                if let Some(blob) = &entry.blob {
                    dead.push(blob.clone());
                }
            }
            state.undo.remove(0);
        }
        self.save(&state, &mut dead)
    }

    /// The write failed: throw the untouched snapshot away.
    pub fn abort(&self, snapshot: Snapshot) {
        if let Some(blob) = snapshot.entry.blob {
            let _ = fs::remove_file(self.dir.join(blob));
        }
    }

    pub fn undo(&self, left: &str, right: &str) -> Result<HistoryView, String> {
        self.rewind(left, right, false)
    }

    pub fn redo(&self, left: &str, right: &str) -> Result<HistoryView, String> {
        self.rewind(left, right, true)
    }

    pub fn view(&self, left: &str, right: &str) -> HistoryView {
        let Ok(state) = self.state.lock() else {
            return empty_view();
        };
        let pair = [left.to_string(), right.to_string()];
        let undo = latest(&state.undo, &pair);
        let redo = latest(&state.redo, &pair);
        HistoryView {
            can_undo: undo.is_some(),
            can_redo: redo.is_some(),
            undo_label: undo.map(|entry| entry.label.clone()),
            redo_label: redo.map(|entry| entry.label.clone()),
            path: undo.map(|entry| entry.path.clone()),
        }
    }

    fn rewind(&self, left: &str, right: &str, forward: bool) -> Result<HistoryView, String> {
        let pair = [left.to_string(), right.to_string()];
        let mut state = self
            .state
            .lock()
            .map_err(|_| "撤销记录忙，稍后再试".to_string())?;
        let source = if forward { &state.redo } else { &state.undo };
        let Some(entry) = latest(source, &pair).cloned() else {
            return Ok(self.view_locked(&state, &pair));
        };
        let path = PathBuf::from(&entry.path);
        // Capture the state we are about to replace so the other direction can
        // put it back.
        let reverse = self
            .snapshot(&path, &entry.label)
            .map_err(|err| format!("撤销前备份失败：{err}"))?;
        if let Err(err) = restore(&path, &entry, &self.dir) {
            self.abort(reverse);
            return Err(err);
        }
        let list = if forward {
            &mut state.redo
        } else {
            &mut state.undo
        };
        if let Some(index) = list.iter().position(|item| item.seq == entry.seq) {
            list.remove(index);
        }
        state.next_seq += 1;
        let mut reverse = reverse.entry;
        reverse.seq = state.next_seq;
        reverse.time_ms = now_millis();
        if forward {
            state.undo.push(reverse);
        } else {
            state.redo.push(reverse);
        }
        let mut dead = Vec::new();
        if let Some(blob) = &entry.blob {
            dead.push(blob.clone());
        }
        self.save(&state, &mut dead)?;
        Ok(self.view_locked(&state, &pair))
    }

    fn view_locked(&self, state: &Journal, pair: &[String; 2]) -> HistoryView {
        let undo = latest(&state.undo, pair);
        let redo = latest(&state.redo, pair);
        HistoryView {
            can_undo: undo.is_some(),
            can_redo: redo.is_some(),
            undo_label: undo.map(|entry| entry.label.clone()),
            redo_label: redo.map(|entry| entry.label.clone()),
            path: undo.map(|entry| entry.path.clone()),
        }
    }

    fn save(&self, state: &Journal, dead: &mut Vec<String>) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|err| err.to_string())?;
        let text = serde_json::to_string_pretty(state).map_err(|err| err.to_string())?;
        fs::write(self.journal.with_extension("json.tmp"), text).map_err(|err| err.to_string())?;
        fs::rename(
            self.journal.with_extension("json.tmp"),
            &self.journal,
        )
        .map_err(|err| err.to_string())?;
        for blob in dead.drain(..) {
            let _ = fs::remove_file(self.dir.join(blob));
        }
        Ok(())
    }
}

fn latest<'a>(list: &'a [Entry], pair: &[String; 2]) -> Option<&'a Entry> {
    list.iter()
        .filter(|entry| pair.iter().any(|path| same_path(path, &entry.path)))
        .max_by_key(|entry| entry.seq)
}

fn same_path(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    // A directory comparison writes files below the two roots; those writes
    // must still show up as undo for the open pair.
    if fs::metadata(left).map(|meta| meta.is_dir()).unwrap_or(false)
        && Path::new(right).starts_with(left)
    {
        return true;
    }
    match (
        fs::canonicalize(left).ok(),
        fs::canonicalize(right).ok(),
    ) {
        (Some(a), Some(b)) => a == b || (a.is_dir() && b.starts_with(&a)),
        _ => false,
    }
}

fn valid(entry: &Entry, dir: &Path) -> bool {
    match &entry.blob {
        Some(blob) => dir.join(blob).is_file(),
        None => !entry.existed,
    }
}

fn restore(path: &Path, entry: &Entry, dir: &Path) -> Result<(), String> {
    if let Some(blob) = &entry.blob {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        fs::copy(dir.join(blob), path)
            .map(|_| ())
            .map_err(|err| format!("恢复 {}: {err}", path.display()))
    } else {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("删除 {}: {err}", path.display())),
        }
    }
}

fn empty_view() -> HistoryView {
    HistoryView {
        can_undo: false,
        can_redo: false,
        undo_label: None,
        redo_label: None,
        path: None,
    }
}

fn unique_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fcmp-undo-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn undo_puts_the_original_bytes_back_and_redo_reapplies() {
        let dir = temp_dir("roundtrip");
        let file = dir.join("a.txt");
        fs::write(&file, b"one\n").unwrap();
        let store = HistoryStore::load(dir.join("hist"));
        let snap = store.snapshot(&file, "复制到右侧").unwrap();
        fs::write(&file, b"two\n").unwrap();
        store.commit(snap).unwrap();

        store.undo(&file.to_string_lossy(), "").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"one\n");
        store.redo(&file.to_string_lossy(), "").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"two\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_survives_a_reload_and_a_new_write_drops_redo() {
        let dir = temp_dir("reload");
        let file = dir.join("a.txt");
        fs::write(&file, b"one\n").unwrap();
        {
            let store = HistoryStore::load(dir.join("hist"));
            let snap = store.snapshot(&file, "保存右侧").unwrap();
            fs::write(&file, b"two\n").unwrap();
            store.commit(snap).unwrap();
            store.undo(&file.to_string_lossy(), "").unwrap();
        }
        let store = HistoryStore::load(dir.join("hist"));
        assert!(store.view(&file.to_string_lossy(), "").can_redo);
        let snap = store.snapshot(&file, "保存右侧").unwrap();
        fs::write(&file, b"three\n").unwrap();
        store.commit(snap).unwrap();
        assert!(!store.view(&file.to_string_lossy(), "").can_redo);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_below_a_compared_folder_shows_up_for_the_pair() {
        let dir = temp_dir("folder-pair");
        let left = dir.join("left");
        let right = dir.join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        let file = right.join("a.txt");
        fs::write(&file, b"one\n").unwrap();
        let store = HistoryStore::load(dir.join("hist"));
        let snap = store.snapshot(&file, "从归档复制").unwrap();
        fs::write(&file, b"two\n").unwrap();
        store.commit(snap).unwrap();

        let view = store.view(&left.to_string_lossy(), &right.to_string_lossy());
        assert!(view.can_undo, "folder pair sees the child write");
        store
            .undo(&left.to_string_lossy(), &right.to_string_lossy())
            .unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"one\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
