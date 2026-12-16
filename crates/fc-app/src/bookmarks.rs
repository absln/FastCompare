//! 书签（O7）：一个文件里「记住这几行」，跨重启还认得。
//!
//! 记的是「哪一侧 + 该侧第几行 + 文件的相对路径」，不记差异行下标 ——
//! 下标在重比之后会漂，行号是这个文件自己的属性，重开也还指着同一行。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::Side;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bookmark {
    /// `"left"` / `"right"`。
    pub side: String,
    /// 该侧文件里的第几行（1 起）。
    pub line: usize,
    /// 文件在比较里的相对路径（单文件比较就是文件名）。
    pub rel: String,
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(base).join("fcmp").join("bookmarks.json"))
}

/// 读回来。文件没有、坏了都当空表 —— 书签丢了不该影响开文件。
pub fn load() -> Vec<(Side, usize, String)> {
    let Some(path) = path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(list) = serde_json::from_str::<Vec<Bookmark>>(&text) else {
        return Vec::new();
    };
    list.into_iter()
        .map(|book| {
            let side = if book.side == "right" {
                Side::Right
            } else {
                Side::Left
            };
            (side, book.line, book.rel)
        })
        .collect()
}

/// 写回去：先写临时文件再改名，半截文件不会被下次读成「书签全空」。
pub fn save(list: &[(Side, usize, String)]) {
    let Some(path) = path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let rows: Vec<Bookmark> = list
        .iter()
        .map(|(side, line, rel)| Bookmark {
            side: match side {
                Side::Left => "left".to_string(),
                Side::Right => "right".to_string(),
            },
            line: *line,
            rel: rel.clone(),
        })
        .collect();
    let Ok(text) = serde_json::to_string_pretty(&rows) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}
