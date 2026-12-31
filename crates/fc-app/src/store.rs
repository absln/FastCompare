//! 会话管理：把「比较过的路径对」持久化到 `%APPDATA%\fcmp\session.json`。
//!
//! 里面有两件事：
//! - 上一次的比较（两侧路径 + 选中文件），不带参数启动时恢复；
//! - 用户主动保存的会话列表，可以命名、重开、删除。

use std::path::PathBuf;

use crate::i18n::trs;

use serde::{Deserialize, Serialize};

/// 一次比较用的规则（O12）：忽略选项、对齐算法、分段上下文、过滤。
/// 挂到会话条目和标签页上，打开时恢复；新建比较沿用当前默认值。
/// 字段全部 `serde(default)`：旧 `session.json` 没有这一项时照常读，按默认规则比较。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    #[serde(default)]
    pub ignore_ws: bool,
    #[serde(default)]
    pub ignore_case: bool,
    #[serde(default)]
    pub ignore_minor: bool,
    /// 忽略行规则原文（一行一条，`re:` 走正则）：命中的行不参与比较（R6）。
    #[serde(default)]
    pub lines: String,
    /// 正文字号（px）：`Ctrl+滚轮` 调的档位（R7）。0 = 用默认档。
    #[serde(default)]
    pub font: u32,
    /// 正文自动换行（R7）。
    #[serde(default)]
    pub wrap: bool,
    /// 对齐算法：`standard` / `myers` / `patience`，空 = 标准。
    #[serde(default)]
    pub align: String,
    #[serde(default = "default_context")]
    pub context: usize,
    #[serde(default)]
    pub filter: String,
    /// 表格对齐开着没有（CSV / TSV / xlsx 按主键配对行）。
    #[serde(default)]
    pub table: bool,
    /// 表格主键列，1 起（跟 Excel 列号一致）。
    #[serde(default = "default_table_key")]
    pub table_key: usize,
    /// 数值容差：`|左 - 右| <= table_tolerance` 判为相同。
    #[serde(default)]
    pub table_tolerance: f64,
    /// 列映射原文（`1:3, 3:1`，1 起）：表头改过名时靠它手工对列。空 = 自动。
    #[serde(default)]
    pub table_map: String,
    /// 忽略列的原文（`3,5`，按网格列号 1 起）：这些列不参与比较（M1）。
    #[serde(default)]
    pub table_hidden: String,
    /// 数值按显示精度判等的小数位，0 = 不看精度（M1）。
    #[serde(default)]
    pub table_precision: u32,
    /// 目录列表是不是扁平视图（所有文件按相对路径铺成一列）。
    #[serde(default)]
    pub flat: bool,
}

fn default_table_key() -> usize {
    1
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            ignore_ws: false,
            ignore_case: false,
            ignore_minor: false,
            lines: String::new(),
            font: 0,
            wrap: false,
            align: String::new(),
            context: default_context(),
            filter: String::new(),
            table: false,
            table_key: default_table_key(),
            table_tolerance: 0.0,
            table_map: String::new(),
            table_hidden: String::new(),
            table_precision: 0,
            flat: false,
        }
    }
}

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
    /// 这条会话自己的比较规则（O12）。`None` = 老的会话文件，没记过，打开时沿用当前设置。
    #[serde(default)]
    pub rules: Option<Rules>,
}

impl Session {
    /// 会话在列表 / 标签页上显示的名字：没改过名就是「左名 - 右名」（UX-40）。
    pub fn title(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.clone();
        }
        let left = short_name(&self.left);
        let right = short_name(&self.right);
        match (left.is_empty(), right.is_empty()) {
            (false, false) => format!("{left} - {right}"),
            (false, true) => left,
            (true, false) => right,
            (true, true) => trs("未命名会话").to_string(),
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
    /// 这个标签页自己的名字（UX-40）：空 = 显示「左名 - 右名」。
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub selected: String,
    #[serde(default)]
    pub expanded: Vec<String>,
    /// 手动对齐过的行对 `(左行下标, 右行下标)`，重启后照样钉着（O10）。
    #[serde(default)]
    pub pins: Vec<(usize, usize)>,
    /// 这个标签页自己的比较规则（O12），切回来照旧。
    #[serde(default)]
    pub rules: Option<Rules>,
    /// 网格列宽（R3）：表格视图里拖过列宽就记在这，切标签 / 重启都还是这套宽度。
    #[serde(default)]
    pub grid_cols: Vec<f32>,
    /// 这套列宽属于哪份文件（相对路径）。空 = 还没量过，下次打开按内容重量。
    #[serde(default)]
    pub grid_cols_rel: String,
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
    /// 过滤框里的规则原样存下来，重启后照旧生效（空 = 不过滤）。
    #[serde(default)]
    pub filter: String,
    /// 分段显示时差异块前后留几行相同行（3 / 5 / 10 / 0）。旧文件没有这一项时按 3 算
    /// —— `0` 本身是合法值（不留上下文），不能用 `Default` 区分。
    #[serde(default = "default_context")]
    pub context: usize,
    /// 文件视图的显示范围：`all` / `diff` / `same`。选了「仅差异」之后，
    /// 下一份文件比较、下次启动都还是「仅差异」——这个工具就是来找不一样的。
    #[serde(default)]
    pub line_filter: String,
    /// 用户在首页改过的快捷键：动作 id → 键位串（`ctrl+r`）。没改的动作不在这里。
    #[serde(default)]
    pub keys: std::collections::BTreeMap<String, String>,
    /// 目录比较规则：`smart` / `fast` / `crc` / `sha`。新开一对目录照上次这一档走。
    #[serde(default)]
    pub compare_rule: String,
    /// 老版本的「快速」档只比大小 + 时间就下结论，跟现在「扫描只筛疑似、结论按内容规则定」
    /// 不是一回事。这个标记保证只把存档里的 `fast` 迁到 `smart` 一次，之后用户自己再选
    /// 回「快速」不会被反复改掉。
    #[serde(default)]
    pub rule_migrated: bool,
    /// 界面语言：`zh` / `en`。空 = 默认中文（旧文件没有这一项）。
    #[serde(default)]
    pub lang: String,
    /// 更新源偏好：`auto` / `cnb` / `github`。空 = `auto`（CNB 优先，GitHub 兜底）。
    #[serde(default)]
    pub update_source: String,
    /// 按扩展名改过的文件比较方式（UX-56）：`json` → `text`、`docx` → `bin` 之类。
    /// 没记过的扩展名按格式自动分派（原来的行为），所以这里只存用户真正点名要改的。
    #[serde(default)]
    pub file_rules: std::collections::BTreeMap<String, String>,
}

fn default_context() -> usize {
    3
}

impl Saved {
    /// 某个扩展名改过的比较方式（UX-56）；没改过返回 `None` = 按格式自动分派。
    pub fn file_rule(&self, ext: &str) -> Option<&str> {
        self.file_rules
            .get(ext)
            .map(|rule| rule.as_str())
            .filter(|rule| !rule.is_empty() && *rule != "auto")
    }

    /// 记住 / 忘掉（`auto`）某个扩展名的比较方式。
    pub fn set_file_rule(&mut self, ext: &str, rule: &str) {
        if rule.is_empty() || rule == "auto" {
            self.file_rules.remove(ext);
        } else {
            self.file_rules.insert(ext.to_string(), rule.to_string());
        }
    }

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
                trs("已加星").to_string()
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

    /// 把某一对路径的比较规则记到它的会话条目上（O12）。没有这条会话就什么都不做
    /// ——自动会话是「比较一完成」才建的，建的时候会把当时的规则一起带上。
    pub fn set_rules(&mut self, left: &str, right: &str, rules: Rules) {
        if let Some(item) = self
            .sessions
            .iter_mut()
            .find(|item| item.left == left && item.right == right)
        {
            item.rules = Some(rules);
        }
    }

    /// 某一对路径上次用的规则；没记录过返回 `None`（老会话 / 没比较过）。
    pub fn rules_of(&self, left: &str, right: &str) -> Option<Rules> {
        self.sessions
            .iter()
            .find(|item| item.left == left && item.right == right)
            .and_then(|item| item.rules.clone())
    }

    /// 自动记一条会话（比较一完成就调）：同一对路径只把 `updated` 推到现在，
    /// 名字和星标一律不动；没见过的路径对新建一条，名字留空（标题按文件夹名自动生成）。
    /// 规则每次一起写进去：换过忽略选项 / 过滤之后，重启就按最后这套规则来（O12）。
    /// 返回是否新建。
    pub fn touch_pair(&mut self, left: &str, right: &str, updated: i64, rules: Rules) -> bool {
        let seen = self
            .sessions
            .iter_mut()
            .find(|item| item.left == left && item.right == right);
        let created = match seen {
            Some(item) => {
                item.updated = updated;
                item.rules = Some(rules);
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
                        rules: Some(rules),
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

/// 用户级配置根目录，三平台各按各的习惯：
///
/// - Windows：`%APPDATA%`，退一步 `%LOCALAPPDATA%`
/// - macOS / Linux：`$XDG_CONFIG_HOME`，退一步 `$HOME/.config`（Linux 惯例，macOS 上同样能用）
///
/// 以前只认 `APPDATA`，macOS 上它不存在 —— `app_dir()` 直接返回 `None`，会话、书签、
/// 撤销账本全都不落盘，用户装上去第一件事就是「怎么什么都不记得」。
pub fn data_base() -> Option<PathBuf> {
    if let Some(base) = std::env::var_os("APPDATA").or_else(|| std::env::var_os("LOCALAPPDATA")) {
        return Some(PathBuf::from(base));
    }
    if let Some(base) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(base));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
}

/// `%APPDATA%\FastCompare`：会话与 CRC 缓存都放这里。
/// 产品改名之前是 `%APPDATA%\fcmp`，首次启动把里面的文件搬过来，老会话不丢。
pub fn app_dir() -> Option<PathBuf> {
    let base = data_base()?;
    let dir = base.join("FastCompare");
    migrate_legacy_dir(&base, &dir);
    Some(dir)
}

/// 把 `%APPDATA%\fcmp` 里的东西搬到新目录：只复制、不删老的，搬一半崩了下次还能再来。
fn migrate_legacy_dir(base: &std::path::Path, dir: &std::path::Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let old = base.join("fcmp");
        if dir.exists() || !old.is_dir() {
            return;
        }
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&old) else {
            return;
        };
        for entry in entries.flatten() {
            let from = entry.path();
            let Some(name) = from.file_name() else {
                continue;
            };
            let to = dir.join(name);
            if to.exists() || !from.is_file() {
                continue;
            }
            let _ = std::fs::copy(&from, &to);
        }
    });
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
    let Ok(text) = serde_json::to_string_pretty(saved) else {
        return;
    };
    // 先写同目录的临时文件再改名（同卷 rename 是原子的）：写到一半被任务管理器
    // 杀掉或断电，留下的要么是旧的完整文件，要么是新的完整文件，不会出现半截 JSON。
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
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

    /// 路径分隔符跟平台走，免得断言只在 Windows 成立（Linux 上 `\\` 不是分隔符）
    const SEP: char = std::path::MAIN_SEPARATOR;

    fn session(id: &str, left: &str, right: &str, updated: i64) -> Session {
        Session {
            id: id.to_string(),
            name: String::new(),
            left: left.to_string(),
            right: right.to_string(),
            updated,
            pinned: false,
            rules: None,
        }
    }

    #[test]
    fn each_session_keeps_its_own_rules() {
        // 两对同类目录用不同规则：各自记各自的，谁也不覆盖谁（O12 验收）。
        let mut saved = Saved::default();
        let a = Rules {
            ignore_ws: true,
            filter: "*.bak".to_string(),
            ..Rules::default()
        };
        let b = Rules {
            ignore_case: true,
            context: 0,
            filter: "*.rs".to_string(),
            ..Rules::default()
        };
        saved.touch_pair("C:\\a1", "C:\\a2", 10, a.clone());
        saved.touch_pair("C:\\b1", "C:\\b2", 11, b.clone());
        assert_eq!(saved.rules_of("C:\\a1", "C:\\a2"), Some(a.clone()));
        assert_eq!(saved.rules_of("C:\\b1", "C:\\b2"), Some(b.clone()));

        // 只改其中一对，另一对不动。
        let c = Rules {
            ignore_minor: true,
            align: "patience".to_string(),
            ..Rules::default()
        };
        saved.set_rules("C:\\a1", "C:\\a2", c.clone());
        assert_eq!(saved.rules_of("C:\\a1", "C:\\a2"), Some(c.clone()));
        assert_eq!(saved.rules_of("C:\\b1", "C:\\b2"), Some(b.clone()));

        // 重启：整份落盘再读回来，规则还在（忽略选项 / 过滤 / 上下文 / 对齐算法）。
        let back: Saved = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(back.rules_of("C:\\a1", "C:\\a2"), Some(c));
        assert_eq!(back.rules_of("C:\\b1", "C:\\b2"), Some(b));
        // 没记过的路径对：没有规则，打开时沿用当前设置。
        assert_eq!(back.rules_of("C:\\x", "C:\\y"), None);
    }

    #[test]
    fn old_session_files_without_rules_still_load() {
        // 老的 session.json 没有 `rules` 这一项：照样读得进来，规则是 `None`。
        let text = r#"{"sessions":[{"id":"s1","left":"C:\\a","right":"C:\\b","updated":5}],"tabs":[{"left":"C:\\a","right":"C:\\b"}]}"#;
        let saved: Saved = serde_json::from_str(text).unwrap();
        assert_eq!(saved.sessions[0].rules, None);
        assert_eq!(saved.sessions[0].left, "C:\\a");
        assert!(saved.tabs[0].rules.is_none());
    }

    #[test]
    fn table_settings_travel_with_the_session() {
        // 表格对齐的主键与容差也挂在会话规则上：换标签 / 重开 / 重启都还原。
        let mut saved = Saved::default();
        let rules = Rules {
            table: true,
            table_key: 3,
            table_tolerance: 0.01,
            ..Rules::default()
        };
        saved.touch_pair("C:\\x", "C:\\y", 1, rules);
        let back: Saved = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        let got = back.rules_of("C:\\x", "C:\\y").unwrap();
        assert!(got.table, "表格对齐应当是开着的");
        assert_eq!(got.table_key, 3, "主键列 1 起");
        assert!((got.table_tolerance - 0.01).abs() < f64::EPSILON);

        // 老的规则 JSON 没有这三个字段：默认没开、主键第 1 列、容差 0。
        let old: Rules = serde_json::from_str(r#"{"ignore_ws":true}"#).unwrap();
        assert!(old.ignore_ws);
        assert!(!old.table);
        assert_eq!(old.table_key, 1);
        assert_eq!(old.table_tolerance, 0.0);
    }

    #[test]
    fn round_trips_through_json() {
        let saved = Saved {
            update_source: "cnb".to_string(),
            file_rules: std::collections::BTreeMap::from([(
                "json".to_string(),
                "text".to_string(),
            )]),
            left: "C:\\a".to_string(),
            right: "C:\\b".to_string(),
            selected: "sub\\x.txt".to_string(),
            tabs: vec![TabRec {
                left: "C:\\a".to_string(),
                right: "C:\\b".to_string(),
                name: "我的一对目录".to_string(),
                selected: "sub\\x.txt".to_string(),
                expanded: vec!["sub".to_string(), "sub\\deep".to_string()],
                pins: vec![(3, 7)],
                rules: Some(Rules {
                    ignore_case: true,
                    ..Rules::default()
                }),
                grid_cols: vec![120.0, 80.0],
                grid_cols_rel: "sub\\x.txt".to_string(),
            }],
            tab: 0,
            sessions: vec![session("s1", "C:\\a", "C:\\b", 5)],
            theme: "light".to_string(),
            filter: "*.bak /build".to_string(),
            context: 5,
            line_filter: "diff".to_string(),
            keys: Default::default(),
            compare_rule: "smart".to_string(),
            rule_migrated: true,
            lang: "en".to_string(),
        };
        let text = serde_json::to_string(&saved).unwrap();
        let back: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(back.left, "C:\\a");
        assert_eq!(back.selected, "sub\\x.txt");
        assert_eq!(back.sessions.len(), 1);
        assert_eq!(back.sessions[0].id, "s1");
        assert_eq!(back.tabs.len(), 1);
        assert_eq!(back.tabs[0].expanded, vec!["sub", "sub\\deep"]);
        assert_eq!(back.tabs[0].pins, vec![(3, 7)], "手动对齐跟着标签走");
        assert!(
            back.tabs[0].rules.as_ref().is_some_and(|r| r.ignore_case),
            "标签页自己的规则也一起落盘"
        );
        assert_eq!(back.filter, "*.bak /build", "过滤规则跟着会话走");
        assert_eq!(back.context, 5, "分段上下文行数也跟着会话走");
        assert_eq!(back.lang, "en", "界面语言也跟着会话走");
    }

    #[test]
    fn old_file_without_sessions_still_loads() {
        let back: Saved =
            serde_json::from_str(r#"{"left":"a","right":"b","selected":"c"}"#).unwrap();
        assert_eq!(back.left, "a");
        assert!(back.sessions.is_empty());
        assert!(back.tabs.is_empty(), "旧文件没有标签页记录");
        assert_eq!(back.tab, 0);
        assert!(back.filter.is_empty(), "旧文件没有过滤规则");
        assert_eq!(back.context, 3, "旧文件没有上下文档位，按默认 3 行");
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
        assert_eq!(saved.sessions[0].title(), "a - b", "留空回到按路径取名");

        saved.toggle_pin("s1");
        assert_eq!(saved.sessions[0].id, "s2", "取消置顶后回到按时间排");
    }

    #[test]
    fn title_falls_back_to_folder_names() {
        // 分隔符跟平台走：这三个断言在 Windows 与 Linux 上是同一件事
        let (left, right) = (
            format!("C:{}work{}left", SEP, SEP),
            format!("C:{}work{}right", SEP, SEP),
        );
        let mut item = session("s1", &left, &right, 1);
        assert_eq!(item.title(), "left - right");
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
        let (left, right) = (format!("C:{}a", SEP), format!("C:{}b", SEP));
        let mut saved = Saved::default();
        assert!(
            saved.touch_pair(&left, &right, 10, Rules::default()),
            "第一次是新建"
        );
        assert_eq!(saved.sessions.len(), 1);
        assert_eq!(saved.sessions[0].title(), "a - b", "没名字时按文件夹名");

        let id = saved.sessions[0].id.clone();
        saved.rename_session(&id, "发布对比");
        saved.toggle_pin(&id);

        assert!(
            !saved.touch_pair(&left, &right, 99, Rules::default()),
            "同一对路径不再新建"
        );
        assert_eq!(saved.sessions.len(), 1);
        assert_eq!(saved.sessions[0].id, id, "id 不变");
        assert_eq!(saved.sessions[0].name, "发布对比", "自动保存不动名字");
        assert!(saved.sessions[0].pinned, "自动保存不动星标");
        assert_eq!(saved.sessions[0].updated, 99, "只把时间推到现在");

        assert!(
            saved.touch_pair(&left, &format!("C:{}c", SEP), 50, Rules::default()),
            "换一侧就是另一条"
        );
        assert_eq!(saved.sessions.len(), 2);
        assert_eq!(saved.sessions[0].right, right, "置顶的仍排最前");
    }
}
