//! Recent comparison sessions, kept next to the app config.
//!
//! A session is "what this tab was looking at": the two base paths, which
//! comparator ran, the view and the name filter. Recording it is what makes
//! the home page useful — reopening a session should not require picking two
//! folders again.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_RECENT: usize = 50;
const VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub left: String,
    pub right: String,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default = "default_comparator")]
    pub comparator: String,
    #[serde(default)]
    pub view: String,
    #[serde(default)]
    pub name_filter: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

fn default_comparator() -> String {
    "auto".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub recent: Vec<SessionRecord>,
}

fn default_version() -> u32 {
    VERSION
}

impl Default for SessionFile {
    fn default() -> Self {
        Self {
            version: VERSION,
            recent: Vec::new(),
        }
    }
}

pub struct SessionStore {
    path: PathBuf,
    file: Mutex<SessionFile>,
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl SessionStore {
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let file = match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<SessionFile>(&text) {
                Ok(mut parsed) => {
                    parsed.version = VERSION;
                    parsed
                }
                Err(_) => {
                    // A half-written or hand-edited file must not stop the app.
                    let bad = path.with_extension("json.bad");
                    let _ = fs::rename(&path, bad);
                    SessionFile::default()
                }
            },
            Err(_) => SessionFile::default(),
        };
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    pub fn list(&self) -> Vec<SessionRecord> {
        let Ok(file) = self.file.lock() else {
            return Vec::new();
        };
        let mut list = file.recent.clone();
        list.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        list
    }

    pub fn upsert(&self, mut record: SessionRecord) -> Result<(), String> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| "会话库正忙，稍后再试".to_string())?;
        if record.id.is_empty() {
            record.id = format!("s{}", now_millis());
        }
        if record.created_at == 0 {
            record.created_at = now_millis();
        }
        record.updated_at = now_millis();
        match file.recent.iter_mut().find(|item| item.id == record.id) {
            Some(slot) => {
                // An automatic save never clears a name the user typed.
                if record.name.is_none() {
                    record.name = slot.name.take();
                }
                *slot = record;
            }
            None => {
                // The same pair compared twice is one session, not two rows.
                if let Some(slot) = file.recent.iter_mut().find(|item| {
                    item.left == record.left
                        && item.right == record.right
                        && item.comparator == record.comparator
                }) {
                    let pinned = slot.pinned || record.pinned;
                    if record.name.is_none() {
                        record.name = slot.name.take();
                    }
                    *slot = record;
                    slot.pinned = pinned;
                } else {
                    file.recent.push(record);
                }
            }
        }
        file.recent.sort_by_key(|item| std::cmp::Reverse(item.updated_at));
        // Pinned rows survive the cap even when they are old.
        let mut kept = 0usize;
        file.recent.retain(|item| {
            if item.pinned {
                return true;
            }
            kept += 1;
            kept <= MAX_RECENT
        });
        self.save(&file)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| "会话库正忙，稍后再试".to_string())?;
        file.recent.retain(|item| item.id != id);
        self.save(&file)
    }

    pub fn pin(&self, id: &str, pinned: bool) -> Result<(), String> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| "会话库正忙，稍后再试".to_string())?;
        if let Some(item) = file.recent.iter_mut().find(|item| item.id == id) {
            item.pinned = pinned;
        }
        self.save(&file)
    }

    /// Set or clear the display name. Renaming does not count as using the
    /// session, so it must not move the row into a newer date group.
    pub fn rename(&self, id: &str, name: Option<&str>) -> Result<(), String> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| "会话库正忙，稍后再试".to_string())?;
        let item = file
            .recent
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or_else(|| "会话不存在，可能已被删除".to_string())?;
        let cleaned: String = name.unwrap_or("").trim().chars().take(200).collect();
        item.name = if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        };
        self.save(&file)
    }

    fn save(&self, file: &SessionFile) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let text = serde_json::to_string_pretty(file).map_err(|err| err.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, text).map_err(|err| err.to_string())?;
        fs::rename(&tmp, &self.path).map_err(|err| err.to_string())
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("fcmp-sessions-{tag}-{}.json", std::process::id()))
    }

    fn record(id: &str, left: &str, right: &str) -> SessionRecord {
        SessionRecord {
            id: id.to_string(),
            name: None,
            left: left.to_string(),
            right: right.to_string(),
            base: None,
            comparator: "dir".to_string(),
            view: "diff".to_string(),
            name_filter: "-*.pyc".to_string(),
            pinned: false,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn upsert_survives_a_reload() {
        let path = temp_path("reload");
        let _ = fs::remove_file(&path);
        {
            let store = SessionStore::load(&path);
            store.upsert(record("a", "/l", "/r")).unwrap();
        }
        let store = SessionStore::load(&path);
        let list = store.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].left, "/l");
        assert_eq!(list[0].name_filter, "-*.pyc");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn corrupt_file_is_set_aside_instead_of_failing() {
        let path = temp_path("corrupt");
        fs::write(&path, "{ not json").unwrap();
        let store = SessionStore::load(&path);
        assert!(store.list().is_empty());
        assert!(path.with_extension("json.bad").exists());
        let _ = fs::remove_file(path.with_extension("json.bad"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn pinned_rows_are_kept_past_the_cap() {
        let path = temp_path("cap");
        let _ = fs::remove_file(&path);
        let store = SessionStore::load(&path);
        let mut old = record("old", "/old", "/old2");
        old.pinned = true;
        store.upsert(old).unwrap();
        for i in 0..MAX_RECENT + 5 {
            store
                .upsert(record(&format!("s{i}"), "/l", "/r"))
                .unwrap();
        }
        let list = store.list();
        assert!(list.iter().any(|item| item.id == "old"));
        assert!(list.len() <= MAX_RECENT + 1);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn pinning_does_not_move_the_session_to_today() {
        let path = temp_path("pin-time");
        let _ = fs::remove_file(&path);
        let store = SessionStore::load(&path);
        store.upsert(record("a", "/l", "/r")).unwrap();
        let before = store.list()[0].updated_at;
        store.pin("a", true).unwrap();
        assert_eq!(store.list()[0].updated_at, before);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_typed_name_survives_reload_and_automatic_saves() {
        let path = temp_path("rename");
        let _ = fs::remove_file(&path);
        let store = SessionStore::load(&path);
        store.upsert(record("a", "/l", "/r")).unwrap();
        store.rename("a", Some("  发布前对比  ")).unwrap();
        // The tab saves again while the user is comparing; that save has no name.
        store.upsert(record("a", "/l", "/r")).unwrap();
        let list = SessionStore::load(&path).list();
        assert_eq!(list[0].name.as_deref(), Some("发布前对比"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn clearing_a_name_falls_back_to_the_paths() {
        let path = temp_path("clear");
        let _ = fs::remove_file(&path);
        let store = SessionStore::load(&path);
        store.upsert(record("a", "/l", "/r")).unwrap();
        store.rename("a", Some("临时")).unwrap();
        store.rename("a", Some("   ")).unwrap();
        assert!(store.list()[0].name.is_none());
        assert!(store.rename("missing", Some("x")).is_err());
        let _ = fs::remove_file(&path);
    }
}

#[cfg(test)]
mod dedupe_tests {
    use super::*;

    #[test]
    fn the_same_pair_twice_is_one_row() {
        let path = std::env::temp_dir().join(format!("fcmp-sessions-dedupe-{}.json", std::process::id()));
        let _ = fs::remove_file(&path);
        let store = SessionStore::load(&path);
        store.upsert(record_of("a", "/l", "/r", "dir")).unwrap();
        store.upsert(record_of("b", "/l", "/r", "dir")).unwrap();
        assert_eq!(store.list().len(), 1);
        let _ = fs::remove_file(&path);
    }

    fn record_of(id: &str, left: &str, right: &str, comparator: &str) -> SessionRecord {
        SessionRecord {
            id: id.to_string(),
            name: None,
            left: left.to_string(),
            right: right.to_string(),
            base: None,
            comparator: comparator.to_string(),
            view: "diff".to_string(),
            name_filter: String::new(),
            pinned: false,
            created_at: 0,
            updated_at: 0,
        }
    }
}