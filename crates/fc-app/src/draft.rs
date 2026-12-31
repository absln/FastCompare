//! 未保存改动的草稿（R8）：崩了、断电了，重开同一对文件还能接着改。
//!
//! 草稿只记「这一行该是什么」，不改磁盘；两侧文件在保存草稿之后被动过（长度或
//! 修改时间变了）就不认这份草稿 —— 行号早对不上了，硬塞回去只会写错地方。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::edit::Overrides;

#[derive(Serialize, Deserialize)]
struct Draft {
    /// 两侧文件当时的样子：(长度, 修改时间毫秒)。读回来时对不上就丢掉。
    stamp: Vec<(u64, i64)>,
    at: i64,
    edits: Overrides,
}

fn dir() -> PathBuf {
    crate::store::app_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("drafts")
}

fn stamp(paths: [&Path; 2]) -> Option<Vec<(u64, i64)>> {
    paths
        .iter()
        .map(|path| {
            let meta = std::fs::metadata(path).ok()?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|dur| dur.as_millis() as i64)
                .unwrap_or(0);
            Some((meta.len(), mtime))
        })
        .collect()
}

fn file(left: &Path, right: &Path) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    left.hash(&mut hasher);
    right.hash(&mut hasher);
    dir().join(format!("{:016x}.json", hasher.finish()))
}

/// 记下这一对文件的改动；两侧都干净时顺手把旧草稿删掉。
pub fn save(left: &Path, right: &Path, overrides: &Overrides) {
    if overrides.is_empty() {
        clear(left, right);
        return;
    }
    let Some(stamp) = stamp([left, right]) else {
        return;
    };
    let draft = Draft {
        stamp,
        at: fc_core::fsutil::now_secs(),
        edits: overrides.clone(),
    };
    let Ok(text) = serde_json::to_string(&draft) else {
        return;
    };
    let dir = dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(file(left, right), text);
}

/// 读回草稿：两侧文件还是当时那样才给。
pub fn load(left: &Path, right: &Path) -> Option<Overrides> {
    let text = std::fs::read_to_string(file(left, right)).ok()?;
    let draft: Draft = serde_json::from_str(&text).ok()?;
    if draft.stamp != stamp([left, right])? || draft.edits.is_empty() {
        return None;
    }
    Some(draft.edits)
}

pub fn clear(left: &Path, right: &Path) {
    let _ = std::fs::remove_file(file(left, right));
}

/// 清掉放太久的草稿，免得数据目录里攒一屋子。
pub fn prune(days: i64) {
    let limit = fc_core::fsutil::now_secs() - days * 86_400;
    let Ok(entries) = std::fs::read_dir(dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let stale = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Draft>(&text).ok())
            .is_some_and(|draft| draft.at < limit);
        if stale {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_round_trip_checks_the_stamp() {
        let root = std::env::temp_dir().join(format!("fcmp-draft-{}", std::process::id()));
        let left = root.join("a.txt");
        let right = root.join("b.txt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&left, "one\n").unwrap();
        std::fs::write(&right, "two\n").unwrap();

        let mut edits = Overrides::default();
        edits.left.insert(1, "uno".to_string());
        save(&left, &right, &edits);
        let back = load(&left, &right).expect("文件没动过，草稿该还在");
        assert_eq!(back.left.get(&1).map(String::as_str), Some("uno"));

        // 文件被改过：行号早对不上，草稿作废。
        std::fs::write(&right, "two\ntwo\n").unwrap();
        assert!(load(&left, &right).is_none());

        clear(&left, &right);
        let _ = std::fs::remove_dir_all(&root);
    }
}
