//! 会话记忆：把上一次比较的两侧路径写到 `%APPDATA%\fcmp\session.json`，
//! 下次不带参数启动时直接恢复，和 Tauri 版的会话行为一致。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    pub left: String,
    #[serde(default)]
    pub right: String,
    /// 上次选中的相对路径，恢复后自动打开。
    #[serde(default)]
    pub selected: String,
}

fn file() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))?;
    Some(base.join("fcmp").join("session.json"))
}

pub fn load() -> Saved {
    let Some(path) = file() else {
        return Saved::default();
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => Saved::default(),
    }
}

pub fn save(saved: &Saved) {
    let Some(path) = file() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(saved) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_json() {
        let saved = Saved {
            left: "C:\\a".to_string(),
            right: "C:\\b".to_string(),
            selected: "sub\\x.txt".to_string(),
        };
        let text = serde_json::to_string(&saved).unwrap();
        let back: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(back.left, "C:\\a");
        assert_eq!(back.selected, "sub\\x.txt");
    }
}
