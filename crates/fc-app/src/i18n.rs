//! 界面语言：中文 / English。整个软件的界面文案都从这里出。
//!
//! 源码里照常写中文原句，`tr("…")` 在中文模式下原样返回；英文模式下按
//! `EN` 表换成英文，查不到就照原样显示中文（漏翻不会变成空白）。
//!
//! 带变量的句子先在源码里拼好：`trf(format!("已扫到 {} 行", n))`。`trf` 拿
//! 拼好的中文去和 `EN_PATTERNS` 的「中文骨架」（`{}` 是变量位置）对，对上
//! 就按 `{0}`、`{1}` 的顺序把变量填进英文骨架；对不上原样返回。

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// 界面语言：中文（默认）/ 英文。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Zh,
    En,
}

static LANG: AtomicU8 = AtomicU8::new(0);

pub fn lang() -> Lang {
    if LANG.load(Ordering::Relaxed) == 1 {
        Lang::En
    } else {
        Lang::Zh
    }
}

pub fn set_lang(lang: Lang) {
    LANG.store(if lang == Lang::En { 1 } else { 0 }, Ordering::Relaxed);
}

impl Lang {
    /// 存盘用的短名。
    pub fn key(self) -> &'static str {
        match self {
            Lang::Zh => "zh",
            Lang::En => "en",
        }
    }

    /// 认出存盘 / 环境变量里的写法；认不出返回 `None`。
    pub fn of(key: &str) -> Option<Lang> {
        match key.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "chinese" | "中文" => Some(Lang::Zh),
            "en" | "en-us" | "english" | "英文" => Some(Lang::En),
            _ => None,
        }
    }

    /// 语言选择器上那枚药丸的写法。
    pub fn label(self) -> &'static str {
        match self {
            Lang::Zh => "中文",
            Lang::En => "English",
        }
    }

    pub fn all() -> [Lang; 2] {
        [Lang::Zh, Lang::En]
    }
}

/// 把一句中文界面文案换成当前语言。
pub fn tr(zh: &str) -> String {
    if lang() == Lang::Zh {
        return zh.to_string();
    }
    match exact(zh) {
        Some(en) => en.to_string(),
        None => zh.to_string(),
    }
}

/// 跟 `tr` 一样，但给「必须是 `&'static str`」的地方用（函数返回 &'static str、
/// 结构体字段、`.contains(..)` 这类）。参数必须是字面量；没翻到就原样返回中文。
pub fn trs(zh: &'static str) -> &'static str {
    if lang() == Lang::Zh {
        return zh;
    }
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| EN.iter().copied().collect())
        .get(zh)
        .copied()
        .unwrap_or(zh)
}

/// 把拼好的中文句子按「骨架」换成英文；带变量时用这个。
pub fn trf(text: String) -> String {
    if lang() == Lang::Zh {
        return text;
    }
    if let Some(en) = exact(&text) {
        return en.to_string();
    }
    for (zh_pat, en_pat) in EN_PATTERNS {
        if let Some(filled) = fill(zh_pat, en_pat, &text) {
            return filled;
        }
    }
    text
}

fn exact(text: &str) -> Option<&'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| EN.iter().copied().collect())
        .get(text)
        .copied()
}

/// 用「中文骨架」`zh_pat`（`{}` 是变量位）去对一句普通文本；对上就把变量按
/// 顺序填进英文骨架 `en_pat`（`{0}`、`{1}`…）。普通文本里本来就有 `{}` 字符
/// 时可能对不上（返回 `None`，原样显示中文），不会崩。
fn fill(zh_pat: &str, en_pat: &str, text: &str) -> Option<String> {
    let parts: Vec<&str> = zh_pat.split("{}").collect();
    if parts.len() < 2 {
        return None;
    }
    let mut rest = text;
    let first = parts[0];
    if !rest.starts_with(first) {
        return None;
    }
    rest = &rest[first.len()..];
    let mut caps: Vec<&str> = Vec::with_capacity(parts.len() - 1);
    for (i, seg) in parts.iter().enumerate().skip(1) {
        let last = i + 1 == parts.len();
        if last {
            if seg.is_empty() {
                caps.push(rest);
            } else {
                if !rest.ends_with(seg) {
                    return None;
                }
                caps.push(&rest[..rest.len() - seg.len()]);
            }
        } else if seg.is_empty() {
            caps.push("");
        } else {
            let at = rest.find(seg)?;
            caps.push(&rest[..at]);
            rest = &rest[at + seg.len()..];
        }
    }
    let mut out = en_pat.to_string();
    for (i, cap) in caps.iter().enumerate() {
        out = out.replace(&format!("{{{i}}}"), cap);
    }
    Some(out)
}

/// 中文原句 → 英文（查表用；整句固定、不带变量的都放这里）。
static EN: &[(&str, &str)] = &[
    // ---- 窗口 / 外壳 ----
    ("快速比较", "Fast Compare"),
    ("文件与目录比较", "File & Folder Compare"),
    ("主页", "Home"),
    ("比较", "Compare"),
    ("保存当前比较", "Save comparison"),
    ("关闭标签", "Close tab"),
    ("新建标签", "New tab"),
    ("新建比较", "New comparison"),
    ("切换明暗主题", "Toggle light / dark theme"),
    ("外观与系统集成", "Appearance & system integration"),
    ("主题", "Theme"),
    ("明色", "Light"),
    ("暗色", "Dark"),
    ("右键菜单", "Explorer menu"),
    ("快捷键", "Shortcuts"),
    ("语言", "Language"),
    ("中文", "中文"),
    ("English", "English"),
    ("恢复默认", "Restore default"),
    ("更改键位", "Change keys"),
    ("按 Esc 取消", "Esc to cancel"),
    ("按任意键…", "Press a key…"),
    ("已改", "Changed"),
    ("默认", "Default"),
    ("已可用", " enabled"),
    ("比较", "Compare"),
    ("安装", "Install"),
    ("卸载", "Uninstall"),
    ("已安装", "Installed"),
    ("未安装", "Not installed"),
    ("空白", "Blank"),
    ("错误", "Error"),
    ("提示", "Tip"),
    ("取消", "Cancel"),
    ("确定", "OK"),
    ("完成", "Done"),
    ("关闭", "Close"),
    ("帮助", "Help"),
    ("关于", "About"),
    ("退出", "Quit"),
    ("最小化", "Minimize"),
    ("最大化", "Maximize"),
    ("还原", "Restore"),
    // ---- 工具栏 / 筛选 ----
    ("全部", "All"),
    ("仅差异", "Differences"),
    ("仅独有", "Unique only"),
    ("仅左边独有", "Left only"),
    ("仅右边独有", "Right only"),
    ("左边最新", "Left newer"),
    ("右边最新", "Right newer"),
    ("仅相同", "Identical"),
    ("展开", "Expand"),
    ("折叠", "Collapse"),
    ("展开 / 折叠", "Expand / Collapse"),
    ("刷新", "Refresh"),
    ("重新比较", "Recompare"),
    ("交换", "Swap"),
    ("交换左右", "Swap sides"),
    ("比较", "Compare"),
    ("过滤", "Filter"),
    ("文件过滤（通配）…", "File filter (wildcards)…"),
    (
        "文件过滤（通配）· 一行一条规则",
        "File filter (wildcards) · one rule per line",
    ),
    ("＋ 新规则", "+ New rule"),
    ("排除", "Exclude"),
    ("排除匹配 · 一行一条", "Exclude matches · one per line"),
    ("展开 / 收起", "Expand / Collapse"),
    ("打开比较", "Open for compare"),
    ("预览内容", "Preview"),
    ("复制到右侧", "Copy to right"),
    ("复制到左侧", "Copy to left"),
    ("移动到右侧", "Move to right"),
    ("移动到左侧", "Move to left"),
    ("复制路径", "Copy path"),
    ("在资源管理器中显示", "Show in Explorer"),
    ("重命名", "Rename"),
    ("删除", "Delete"),
    ("删除右侧这份（可撤销）", "Delete right copy (undoable)"),
    ("删除左侧这份（可撤销）", "Delete left copy (undoable)"),
    ("回收站", "Recycle Bin"),
    ("按内容复核这一对", "Verify this pair by content"),
    (
        "排除这个目录（加入过滤）",
        "Exclude this folder (add to filter)",
    ),
    (
        "排除这个文件（加入过滤）",
        "Exclude this file (add to filter)",
    ),
    ("重命名右侧这份…", "Rename right copy…"),
    ("重命名左侧这份…", "Rename left copy…"),
    ("在右侧这里新建文件夹…", "New folder in right here…"),
    ("在左侧这里新建文件夹…", "New folder in left here…"),
    ("把左侧这份复制到这里", "Copy left copy here"),
    ("把左侧这份移动到这里", "Move left copy here"),
    ("把右侧这份复制到这里", "Copy right copy here"),
    ("把右侧这份移动到这里", "Move right copy here"),
    ("选为左侧比较", "Pick as left compare item"),
    ("与此比较（新标签）", "Compare with this (new tab)"),
    ("把右侧这份删到回收站", "Move right copy to Recycle Bin"),
    ("把左侧这份删到回收站", "Move left copy to Recycle Bin"),
    // ---- 扫描规则 ----
    ("比较规则", "Compare rule"),
    ("智能", "Smart"),
    ("快速", "Fast"),
    ("校验和", "Checksum"),
    ("强校验", "Strong"),
    (
        "先比大小与时间，对不上才读内容 · 推荐",
        "Compare size & time first; read content only when they differ · recommended",
    ),
    (
        "只比大小与时间，不读盘 · 最快，可能误判",
        "Size & time only, never reads disk · fastest, may misjudge",
    ),
    (
        "逐字节比并缓存 CRC32 · 重扫不再读盘",
        "Byte-by-byte with cached CRC32 · rescans skip disk",
    ),
    (
        "SHA-256 逐文件 · 最稳，最慢",
        "SHA-256 per file · strongest, slowest",
    ),
    // ---- 状态 / 通用 ----
    ("还没有比较结果", "No comparison result yet"),
    (
        "填写左右路径后按回车或点「比较」",
        "Fill in both paths, then press Enter or click Compare",
    ),
    ("左右两边都要有路径", "Both sides need a path"),
    (
        "两侧要同为文件，或同为目录 / 归档",
        "Both sides must be files, or both folders / archives",
    ),
    ("左侧", "Left"),
    ("右侧", "Right"),
    ("两侧", "Both"),
    ("名称", "Name"),
    ("扩展名", "Extension"),
    ("大小", "Size"),
    ("修改时间", "Modified"),
    ("摘要", "Digest"),
    ("类型", "Type"),
    ("状态", "Status"),
    ("路径", "Path"),
    ("确定", "OK"),
    ("取消", "Cancel"),
    ("保存", "Save"),
    ("另存为…", "Save as…"),
    ("撤销", "Undo"),
    ("重做", "Redo"),
    ("查找", "Find"),
    ("替换", "Replace"),
    ("全部替换", "Replace all"),
    ("查找下一个", "Find next"),
    ("差异列表", "Difference list"),
    ("差异", "Differences"),
    ("相同", "Identical"),
    ("次要差异", "Minor differences"),
    ("仅左", "Left only"),
    ("仅右", "Right only"),
    ("新增", "Added"),
    ("删除", "Removed"),
    ("修改", "Changed"),
];

/// 带变量的中文句子 → 英文句子骨架（整句里 `{}` 是变量位，英文里用 `{0}`、`{1}`…）。
static EN_PATTERNS: &[(&str, &str)] = &[];
