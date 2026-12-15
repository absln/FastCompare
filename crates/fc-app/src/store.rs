//! 会话管理：把「比较过的路径对」持久化到 `%APPDATA%\fcmp\session.json`。
//!
//! 里面有两件事：
//! - 上一次的比较（两侧路径 + 选中文件），不带参数启动时恢复；
//! - 用户主动保存的会话列表，可以命名、重开、删除。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// 一条保存下来的会话。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Session {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub left: String,
    #[serde(default)]
    pub right: String,
    /// 最近一次打开 / 保存的时间（Unix 秒）。
    #[serde(default)]
    pub updated: i64,
    /// 置顶：星标过的会话排在列表最前面。
    #[serde(default)]
    pub pinned: bool,
}

impl Session {
    pub fn title(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.clone();
        }
        let left = short_name(&self.left);
        let right = short_name(&self.right);
        match (left.is_empty(), right.is_empty()) {
            (false, false) => format!("{left} ↔ {right}"),
            (false, true) => left,
            (true, false) => right,
            (true, true) => "未命名会话".to_string(),
        }
    }
}

fn short_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 一个比较标签页记下来的东西：两侧路径、上次打开的文件、展开过的目录。
/// 重启后按这份记录把标签页原样摆回来，展开状态也一并恢复。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TabRec {
    #[serde(default)]
    pub left: String,
    #[serde(default)]
    pub right: String,
    #[serde(default)]
    pub selected: String,
    #[serde(default)]
    pub expanded: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    pub left: String,
    #[serde(default)]
    pub right: String,
    /// 上次选中的相对路径，恢复后自动打开。
    #[serde(default)]
    pub selected: String,
    /// 上次开着的标签页，`tab` 是当时选中的那个。
    #[serde(default)]
    pub tabs: Vec<TabRec>,
    #[serde(default)]
    pub tab: usize,
    /// 用户保存的会话，最近更新的排前面。
    #[serde(default)]
    pub sessions: Vec<Session>,
    /// 主题：`light` 或空（暗色）。换主题后下次启动照旧。
    #[serde(default)]
    pub theme: String,
}

impl Saved {
    /// 把一条会话写进去：同 id 覆盖，否则插到最前；置顶的一律排在前面。
    pub fn upsert_session(&mut self, session: Session) {
        if let Some(existing) = self.sessions.iter_mut().find(|item| item.id == session.id) {
            *existing = session;
        } else {
            self.sessions.insert(0, session);
        }
        self.sort_sessions();
    }

    /// 列表顺序：置顶优先，其次按更新时间倒序。
    pub fn sort_sessions(&mut self) {
        self.sessions
            .sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.updated.cmp(&a.updated)));
    }

    /// 星标 / 取消星标一条会话。
    pub fn toggle_pin(&mut self, id: &str) {
        if let Some(item) = self.sessions.iter_mut().find(|item| item.id == id) {
            item.pinned = !item.pinned;
        }
        self.sort_sessions();
    }

    /// 给一条会话改名字（空名字表示回到「按路径自动取名」）。
    pub fn rename_session(&mut self, id: &str, name: &str) {
        if let Some(item) = self.sessions.iter_mut().find(|item| item.id == id) {
            item.name = name.trim().to_string();
        }
    }

    pub fn remove_session(&mut self, id: &str) {
        self.sessions.retain(|item| item.id != id);
    }

    /// 主页会话列表的分组：加星的单独一组「已加星」排最前，其余按本地日期分桶
    /// （今天 / 昨天 / 2026-12-13，最近的一天在前）。组内沿用 `sessions` 的排序
    /// （置顶优先、其次按更新时间倒序）。未加星的条目最多 20 条，加星的不受上限影响。
    pub fn home_groups(&self, now: i64) -> Vec<(String, Vec<&Session>)> {
        let mut groups: Vec<(String, Vec<&Session>)> = Vec::new();
        let mut recent = 0usize;
        for item in &self.sessions {
            let label = if item.pinned {
                "已加星".to_string()
            } else if recent >= 20 {
                continue;
            } else {
                recent += 1;
                fc_core::fsutil::day_label(item.updated, now)
            };
            match groups.iter_mut().find(|(name, _)| *name == label) {
                Some((_, items)) => items.push(item),
                None => groups.push((label, vec![item])),
            }
        }
        groups
    }

    /// 同一对路径已经保存过，返回它，免得重复添加。
    pub fn find_pair(&self, left: &str, right: &str) -> Option<&Session> {
        self.sessions
            .iter()
            .find(|item| item.left == left && item.right == right)
    }

    /// 自动记一条会话（比较一完成就调）：同一对路径只把 `updated` 推到现在，
    /// 名字和星标一律不动；没见过的路径对新建一条，名字留空（标题按文件夹名自动生成）。
    /// 返回是否新建。
    pub fn touch_pair(&mut self, left: &str, right: &str, updated: i64) -> bool {
        let seen = self
            .sessions
            .iter_mut()
            .find(|item| item.left == left && item.right == right);
        let created = match seen {
            Some(item) => {
                item.updated = updated;
                false
            }
            None => {
                self.sessions.insert(
                    0,
                    Session {
                        id: new_id(),
                        name: String::new(),
                        left: left.to_string(),
                        right: right.to_string(),
                        updated,
                        pinned: false,
                    },
                );
                true
            }
        };
        self.sort_sessions();
        created
    }
}

fn file() -> Option<PathBuf> {
    app_dir().map(|dir| dir.join("session.json"))
}

/// `%APPDATA%\fcmp`：会话与 CRC 缓存都放这里。
pub fn app_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))?;
    Some(base.join("fcmp"))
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

/// 会话 id：时间戳足够区分，不必引入 uuid 依赖。
pub fn new_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("s{now}")
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, left: &str, right: &str, updated: i64) -> Session {
        Session {
            id: id.to_string(),
            name: String::new(),
            left: left.to_string(),
            right: right.to_string(),
            updated,
            pinned: false,
        }
    }

    #[test]
    fn round_trips_through_json() {
        let saved = Saved {
            left: "C:\\a".to_string(),
            right: "C:\\b".to_string(),
            selected: "sub\\x.txt".to_string(),
            tabs: vec![TabRec {
                left: "C:\\a".to_string(),
                right: "C:\\b".to_string(),
                selected: "sub\\x.txt".to_string(),
                expanded: vec!["sub".to_string(), "sub\\deep".to_string()],
            }],
            tab: 0,
            sessions: vec![session("s1", "C:\\a", "C:\\b", 5)],
            theme: "light".to_string(),
        };
        let text = serde_json::to_string(&saved).unwrap();
        let back: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(back.left, "C:\\a");
        assert_eq!(back.selected, "sub\\x.txt");
        assert_eq!(back.sessions.len(), 1);
        assert_eq!(back.sessions[0].id, "s1");
        assert_eq!(back.tabs.len(), 1);
        assert_eq!(back.tabs[0].expanded, vec!["sub", "sub\\deep"]);
    }

    #[test]
    fn old_file_without_sessions_still_loads() {
        let back: Saved =
            serde_json::from_str(r#"{"left":"a","right":"b","selected":"c"}"#).unwrap();
        assert_eq!(back.left, "a");
        assert!(back.sessions.is_empty());
        assert!(back.tabs.is_empty(), "旧文件没有标签页记录");
        assert_eq!(back.tab, 0);
    }

    #[test]
    fn upsert_replaces_and_sorts() {
        let mut saved = Saved::default();
        saved.upsert_session(session("s1", "a", "b", 10));
        saved.upsert_session(session("s2", "c", "d", 20));
        assert_eq!(saved.sessions[0].id, "s2", "最近更新的排前面");

        let mut updated = session("s1", "a2", "b2", 30);
        updated.name = "改过".to_string();
        saved.upsert_session(updated);
        assert_eq!(saved.sessions.len(), 2, "同 id 覆盖，不新增");
        assert_eq!(saved.sessions[0].id, "s1");
        assert_eq!(saved.sessions[0].name, "改过");
    }

    #[test]
    fn remove_and_find_pair() {
        let mut saved = Saved::default();
        saved.upsert_session(session("s1", "a", "b", 10));
        assert!(saved.find_pair("a", "b").is_some());
        saved.remove_session("s1");
        assert!(saved.find_pair("a", "b").is_none());
    }

    #[test]
    fn pin_and_rename() {
        let mut saved = Saved::default();
        saved.upsert_session(session("s1", "a", "b", 10));
        saved.upsert_session(session("s2", "c", "d", 20));
        saved.toggle_pin("s1");
        assert_eq!(saved.sessions[0].id, "s1", "置顶的排最前");

        saved.rename_session("s1", "  发布对比  ");
        assert_eq!(saved.sessions[0].name, "发布对比", "名字去掉首尾空格");

        saved.rename_session("s1", "");
        assert_eq!(saved.sessions[0].title(), "a ↔ b", "留空回到按路径取名");

        saved.toggle_pin("s1");
        assert_eq!(saved.sessions[0].id, "s2", "取消置顶后回到按时间排");
    }

    #[test]
    fn title_falls_back_to_folder_names() {
        let mut item = session("s1", "C:\\work\\left", "C:\\work\\right", 1);
        assert_eq!(item.title(), "left ↔ right");
        item.name = "发布对比".to_string();
        assert_eq!(item.title(), "发布对比");
    }

    #[test]
    fn home_groups_put_pinned_first_then_split_by_day() {
        let now = 1_797_400_000; // 固定时刻，只比较相对关系
        let day = 86_400;
        let mut saved = Saved::default();
        saved.upsert_session(session("s1", "a", "b", now - day * 3));
        saved.upsert_session(session("s2", "c", "d", now - 60));
        saved.upsert_session(session("s3", "e", "f", now - day));
        saved.upsert_session(session("s4", "g", "h", now - day * 2));
        saved.toggle_pin("s4");

        let groups = saved.home_groups(now);
        let labels: Vec<&str> = groups.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(labels[0], "已加星", "加星的单独一组，排最前");
        assert_eq!(groups[0].1.len(), 1);
        assert_eq!(groups[0].1[0].id, "s4");
        assert!(labels.contains(&"今天"), "当天更新的进「今天」");
        assert!(labels.contains(&"昨天"));
        assert_eq!(groups.len(), 4, "已加星 + 今天 + 昨天 + 更早的一天");

        // 组内顺序沿用 sessions 的排序：今天里更新的那条在前。
        let today = groups
            .iter()
            .find(|(name, _)| name == "今天")
            .map(|(_, items)| {
                items
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect::<Vec<_>>()
            })
            .unwrap();
        assert_eq!(today, vec!["s2"]);
    }

    #[test]
    fn home_groups_cap_recent_at_twenty_but_keep_pinned() {
        let now = 1_797_400_000;
        let mut saved = Saved::default();
        for i in 0..30 {
            saved.upsert_session(session(&format!("s{i:02}"), "l", "r", now - i as i64 * 60));
        }
        saved.toggle_pin("s29");
        let groups = saved.home_groups(now);
        let total: usize = groups.iter().map(|(_, items)| items.len()).sum();
        assert_eq!(total, 21, "20 条未加星 + 1 条加星");
        assert_eq!(groups[0].0, "已加星");
        assert!(
            groups
                .iter()
                .skip(1)
                .flat_map(|(_, items)| items.iter())
                .all(|item| !item.pinned),
            "加星的不会重复出现在日期组里"
        );
    }

    #[test]
    fn touch_pair_adds_once_and_keeps_name_and_pin() {
        let mut saved = Saved::default();
        assert!(saved.touch_pair("C:\\a", "C:\\b", 10), "第一次是新建");
        assert_eq!(saved.sessions.len(), 1);
        assert_eq!(saved.sessions[0].title(), "a ↔ b", "没名字时按文件夹名");

        let id = saved.sessions[0].id.clone();
        saved.rename_session(&id, "发布对比");
        saved.toggle_pin(&id);

        assert!(
            !saved.touch_pair("C:\\a", "C:\\b", 99),
            "同一对路径不再新建"
        );
        assert_eq!(saved.sessions.len(), 1);
        assert_eq!(saved.sessions[0].id, id, "id 不变");
        assert_eq!(saved.sessions[0].name, "发布对比", "自动保存不动名字");
        assert!(saved.sessions[0].pinned, "自动保存不动星标");
        assert_eq!(saved.sessions[0].updated, 99, "只把时间推到现在");

        assert!(saved.touch_pair("C:\\a", "C:\\c", 50), "换一侧就是另一条");
        assert_eq!(saved.sessions.len(), 2);
        assert_eq!(saved.sessions[0].right, "C:\\b", "置顶的仍排最前");
    }
}
