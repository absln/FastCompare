//! 整批复制 / 移动的记账（R4）。
//!
//! 账本记下「从哪搬到哪、一共哪些条目、已经做完哪些」，每做完一项就落一次盘；
//! 中途取消或断电之后，下次启动还能接着传。正常做完就把账本删掉。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::store;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Copy,
    Move,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Journal {
    pub kind: Kind,
    pub from: PathBuf,
    pub to: PathBuf,
    /// 整批的条目（相对路径），顺序就是用户点下去的顺序。
    pub rels: Vec<String>,
    /// 已经做完的条目，按做完的先后。
    #[serde(default)]
    pub done: Vec<String>,
}

impl Journal {
    /// 还没做的条目：账本里没记成「做完」的都算。
    pub fn pending(&self) -> Vec<String> {
        self.rels
            .iter()
            .filter(|rel| !self.done.iter().any(|done| done == *rel))
            .cloned()
            .collect()
    }

    pub fn left(&self) -> usize {
        self.pending().len()
    }
}

fn file() -> Option<PathBuf> {
    Some(store::app_dir()?.join("transfer-journal.json"))
}

/// 读上次留下的账本；两侧目录都已经不在了就当它不存在，顺手清掉。
pub fn load() -> Option<Journal> {
    let text = std::fs::read_to_string(file()?).ok()?;
    let journal: Journal = serde_json::from_str(&text).ok()?;
    if journal.rels.is_empty()
        || journal.left() == 0
        || !journal.from.is_dir()
        || !journal.to.is_dir()
    {
        clear();
        return None;
    }
    Some(journal)
}

pub fn save(journal: &Journal) {
    let Some(path) = file() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(journal) {
        let _ = std::fs::write(path, text);
    }
}

pub fn clear() {
    if let Some(path) = file() {
        let _ = std::fs::remove_file(path);
    }
}

/// 一批搬运开工前的账本；`from` / `to` 是两侧根目录。
pub fn begin(kind: Kind, from: &Path, to: &Path, rels: &[String]) -> Journal {
    let journal = Journal {
        kind,
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        rels: rels.to_vec(),
        done: Vec::new(),
    };
    save(&journal);
    journal
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Journal {
        Journal {
            kind: Kind::Copy,
            from: PathBuf::from("l"),
            to: PathBuf::from("r"),
            rels: vec!["a".into(), "b".into(), "c".into()],
            done: vec!["a".into()],
        }
    }

    #[test]
    fn pending_skips_the_done_ones_and_keeps_the_order() {
        let journal = sample();
        assert_eq!(journal.pending(), vec!["b".to_string(), "c".to_string()]);
        assert_eq!(journal.left(), 2);
    }

    /// 做完的条目重复记两次也只算一项（重试会重复追加）。
    #[test]
    fn left_counts_each_entry_once() {
        let mut journal = sample();
        journal.done.push("a".into());
        assert_eq!(journal.left(), 2);
    }

    #[test]
    fn round_trips_through_json() {
        let text = serde_json::to_string(&sample()).unwrap();
        let back: Journal = serde_json::from_str(&text).unwrap();
        assert_eq!(back.kind, Kind::Copy);
        assert_eq!(back.pending().len(), 2);
        // 老账本里没有 `done` 也能读（整批都还没做）。
        let old: Journal =
            serde_json::from_str(r#"{"kind":"move","from":"l","to":"r","rels":["a"]}"#).unwrap();
        assert_eq!(old.left(), 1);
        assert_eq!(old.pending(), vec!["a".to_string()]);
    }
}
