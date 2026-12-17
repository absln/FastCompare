//! 书签（O7）：一个文件里「记住这几行」，跨重启还认得。
//!
//! 记的是「哪一侧 + 该侧第几行 + 文件的相对路径 + 这一侧文件的完整路径」。
//! 不记差异行下标 —— 下标在重比之后会漂，行号是这个文件自己的属性，重开也还指着同一行。
//!
//! 加上完整路径是为了 BUG-06：不同目录里的同名文件（`a/readme.txt` 与 `b/readme.txt`）
//! 以前会共享书签，跳过去落到别人家的第 3 行上。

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
    /// 这一侧文件的完整路径；老版本写下的书签没有这一项，按空串读回，行为照旧。
    #[serde(default)]
    pub file: String,
}

/// 运行时的一条书签。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub side: Side,
    pub line: usize,
    pub rel: String,
    pub file: String,
}

impl Mark {
    pub fn new(side: Side, line: usize, rel: &str, file: &str) -> Self {
        Mark {
            side,
            line,
            rel: rel.to_string(),
            file: file.to_string(),
        }
    }

    /// 这条书签是不是属于「现在正看着的这份文件」：路径为空的老书签只按 `rel` 认。
    pub fn in_file(&self, rel: &str, file: &str) -> bool {
        self.rel == rel && (self.file.is_empty() || self.file == file)
    }
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(base).join("fcmp").join("bookmarks.json"))
}

/// 读回来。文件没有、坏了都当空表 —— 书签丢了不该影响开文件。
pub fn load() -> Vec<Mark> {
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
            Mark {
                side,
                line: book.line,
                rel: book.rel,
                file: book.file,
            }
        })
        .collect()
}

/// 写回去：先写临时文件再改名，半截文件不会被下次读成「书签全空」。
pub fn save(list: &[Mark]) {
    let Some(path) = path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let rows: Vec<Bookmark> = list
        .iter()
        .map(|mark| Bookmark {
            side: match mark.side {
                Side::Left => "left".to_string(),
                Side::Right => "right".to_string(),
            },
            line: mark.line,
            rel: mark.rel.clone(),
            file: mark.file.clone(),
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
