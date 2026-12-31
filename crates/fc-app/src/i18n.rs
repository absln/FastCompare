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
    MAP.get_or_init(|| {
        // 固定词表 + 模板表里「没有变量」的那些：`fileview` / `store` / `shellmenu`
        // 的短标签（「表格」「今天」）只登记在模板表里，这里一并认。
        let mut map: HashMap<&'static str, &'static str> = EN.iter().copied().collect();
        for (zh, en) in EN_PATTERNS {
            if !zh.contains("{}") {
                map.entry(zh).or_insert(en);
            }
        }
        map
    })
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
    // 挑「最具体」的那条：多变量、更长的骨架优先，免得短骨架（像「{} 行」）
    // 抢先吃掉长句子。长度相同按表里先出现的来。
    let mut best: Option<(usize, String)> = None;
    for (zh_pat, en_pat) in EN_PATTERNS {
        let Some(filled) = fill(zh_pat, en_pat, &text) else {
            continue;
        };
        if best.as_ref().is_none_or(|(len, _)| zh_pat.len() > *len) {
            best = Some((zh_pat.len(), filled));
        }
    }
    match best {
        Some((_, filled)) => filled,
        None => text,
    }
}

fn exact(text: &str) -> Option<&'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m: HashMap<&'static str, &'static str> = EN.iter().copied().collect();
        for (zh, en) in EN_PATTERNS {
            if !zh.contains("{}") {
                m.entry(*zh).or_insert(*en);
            }
        }
        m
    })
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
    // ---- 三态过滤与删除确认（UX-61） ----
    ("不生效", "Off"),
    ("排", "Ex"),
    ("含", "In"),
    ("无", "Off"),
    ("包含", "Include"),
    ("形状", "Shape"),
    ("口径", "Rule"),
    ("整条路径", "Full path"),
    ("只要名字", "Name only"),
    ("按扩展名", "By extension"),
    ("加入过滤", "Add filter"),
    ("加入过滤…", "Add to filter…"),
    ("选为比较项", "Pick for compare"),
    ("重命名…", "Rename…"),
    ("新建文件夹…", "New folder…"),
    ("删到回收站", "Move to trash"),
    (
        "从系统回收站还能捞回来；Ctrl+Z 不生效",
        "Recoverable from the system trash; Ctrl+Z does not apply",
    ),
    ("直接删除", "Delete directly"),
    (
        "先备份到临时槽，Ctrl+Z 可以撤回",
        "Backs up to a temp slot first, so Ctrl+Z can bring it back",
    ),
    ("删除归档内的项", "Delete items in the archive"),
    ("这一侧还没有目录", "This side has no folder yet"),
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
    ("主题样式", "Theme style"),
    ("跟随系统", "Follow system"),
    ("主题：跟随系统", "Theme: follow system"),
    ("明色", "Light"),
    ("暗色", "Dark"),
    ("右键菜单", "Explorer menu"),
    ("快捷键", "Shortcuts"),
    ("通用", "General"),
    ("外观", "Appearance"),
    ("界面语言", "Interface language"),
    ("默认比较规则", "Default compare rule"),
    ("操作系统集成", "System integration"),
    ("安装到系统", "Install"),
    ("从系统移除", "Remove"),
    ("打开完整键位表", "Open full shortcut list"),
    (
        "点一下键位，再按新键；Backspace 恢复默认，Esc 取消。",
        "Click a shortcut, then press the new keys; Backspace resets to default, Esc cancels.",
    ),
    ("设置", "Settings"),
    ("FastCompare · 设置", "FastCompare · Settings"),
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
        "内容比较（这一对，按规则）",
        "Compare contents (this pair, by rule)",
    ),
    (
        "内容比较（这个文件夹，按规则）",
        "Compare contents (this folder, by rule)",
    ),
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
    ("二进制", "Binary"),
    (
        "整份逐字节比，不解析格式 · 最快下结论",
        "Whole-file byte compare, no format parsing · quickest verdict",
    ),
    (
        "逐对比内容，大小与时间只当参考 · 推荐",
        "Compare content for every pair; size & time are hints · recommended",
    ),
    (
        "Word 比正文、Excel 比单元格、文本折换行符，其余逐字节 · 推荐",
        "Word text, Excel cells, text with line endings folded, else bytes · recommended",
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
    // ---- 文件比较方式（UX-56）----
    ("结构", "Structure"),
    ("按扩展名挑比较方式", "Pick the compare mode by extension"),
    (
        "这一对没有扩展名，只能按格式自动挑",
        "This pair has no extension; only automatic dispatch applies",
    ),
    (
        "这一对文件没有扩展名，比较方式只能按格式自动挑",
        "This pair has no extension; comparing can only be automatic",
    ),
    (
        "按扩展名挑：JSON/HTML/Word 按对象属性，CSV/xlsx 按格子，图片看图，其它按行或字节",
        "By extension: JSON/HTML/Word by properties, CSV/xlsx by cells, images as images, the rest by lines or bytes",
    ),
    (
        "一律按行读：跳过结构、表格、图片，行尾与 BOM 不参与差异",
        "Always by lines: skip structure, tables and images; line endings and BOM do not count",
    ),
    (
        "按对象属性（路径）对齐：JSON / HTML / Word 的字段级差异",
        "Align by properties (paths): field-level differences in JSON / HTML / Word",
    ),
    (
        "按行列格子比：CSV / TSV / xlsx 的单元格级差异",
        "Compare cell by cell: per-cell differences in CSV / TSV / xlsx",
    ),
    (
        "十六进制并排：逐字节看，任何格式都能用",
        "Side-by-side hex: byte by byte, works for any format",
    ),
    (
        "这类文件没有结构视图，按文本比较",
        "This kind has no structural view, comparing as text",
    ),
    (
        "两侧都读不出文本（不是 UTF-8，或文件读不了）",
        "Neither side reads as text (not UTF-8, or unreadable)",
    ),
    ("文本（指定）", "Text (chosen)"),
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
    ("保存", "Save"),
    ("另存为…", "Save as…"),
    ("撤销", "Undo"),
    (
        "已撤销：没有未保存的改动了",
        "Undone: no unsaved changes left",
    ),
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
    ("修改", "Changed"),
    (
        " · 快速档（大小 + 修改时间，没读内容）",
        " · Fast (size + mtime, no content read)",
    ),
    (" · 已暂停", " · Paused"),
    (" · 正在收手", " · Stopping"),
    (
        " · F2 编辑这一栏的当前行",
        " · F2 edits the current row on this side",
    ),
    ("，已按新规则重扫", ", re-scanned with the new rule"),
    ("，已按新路径重开比较", ", reopened with the new paths"),
    ("（可暂停 / 取消）", " (pausable / cancellable)"),
    ("（空）", "(empty)"),
    ("（空行）", "(blank line)"),
    ("（已回到第一处）", " (back at the first difference)"),
    ("（已回到最后一处）", " (back at the last difference)"),
    ("⟨ 上段", "⟨ Previous block"),
    ("←", "←"),
    ("← 同步到左侧", "← Copy to left"),
    ("→", "→"),
    (
        "↑ / ↓（Shift 连选，Ctrl+A 全选）",
        "↑ / ↓ (Shift to extend, Ctrl+A for all)",
    ),
    (
        "↑↓ 换行 · ←→ 走光标 · Enter 换行 · Ctrl+Enter / Esc 关闭 · 行首三档：排 / 含（+）/ 无（#），点小标记切换 · 支持 size>1M、newer:7d、older:30d",
        "↑↓ change line · ←→ move caret · Enter new line · Ctrl+Enter / Esc close · three grades at the start of a line: Ex / In (+) / Off (#), click the badge to switch · supports size>1M, newer:7d, older:30d",
    ),
    ("⇤ 首段", "⇤ First block"),
    ("+ 新增一行", "+ Add a line"),
    ("按下新键位…", "Press the new key…"),
    ("按这套对齐重比", "Re-compare with this alignment"),
    ("把多出来的那一行删掉", "Delete the extra line"),
    ("把这一段写到右侧", "Write this block to the right"),
    ("把这一段写到左侧", "Write this block to the left"),
    ("保存修改（Ctrl+S）", "Save changes (Ctrl+S)"),
    (
        "比较归档（zip / rar / 7z）",
        "Compare archives (zip / rar / 7z)",
    ),
    (
        "比较完一对目录 / 归档就会自动出现在这里，不需要手动保存。",
        "A compared pair of folders / archives shows up here automatically; no manual save needed.",
    ),
    ("编辑会话", "Edit session"),
    ("编辑这一行 / 保存", "Edit this row / save"),
    ("编辑这一行（右侧）", "Edit this row (right)"),
    ("编辑这一行（左侧）", "Edit this row (left)"),
    ("扁平", "Flat"),
    (
        "表格：网格 / 文本视图互换",
        "Table: toggle grid / text view",
    ),
    (
        "表格：网格视图（列宽可拖、可框选复制）· Ctrl+G 回文本",
        "Table: grid view (drag columns, box-select to copy) · Ctrl+G for text",
    ),
    (
        "表格：文本视图（可编辑、可写回）· Ctrl+G 回网格",
        "Table: text view (editable, writable back) · Ctrl+G for grid",
    ),
    ("表格对齐", "Table alignment"),
    (
        "表格对齐：按主键配对行、数值按容差判等",
        "Table alignment: pair rows by key, compare numbers within tolerance",
    ),
    (
        "表格对齐已关：按行位置逐行比",
        "Table alignment off: compare row by row",
    ),
    (
        "表格网格：调列宽 / 横滚",
        "Table grid: resize columns / scroll",
    ),
    (
        "表格网格：选格 / 框选",
        "Table grid: pick cells / box-select",
    ),
    ("并排", "Side by side"),
    ("不同", "Different"),
    ("查找 / 替换", "Find / replace"),
    (
        "查找：输入要搜的文字，Enter 下一个 / Shift+Enter 上一个 / Esc 关闭",
        "Find: type the text, Enter for next / Shift+Enter for previous / Esc to close",
    ),
    ("查找与视图", "Find and view"),
    (
        "差异段首行行首的 → / ←",
        "The → / ← at the start of a difference block",
    ),
    (
        "差异列表（点一行跳过去）",
        "Difference list (click a row to jump)",
    ),
    (
        "差异列表在文件比较视图里：先打开一个文件对比",
        "The difference list lives in the file view: open a file comparison first",
    ),
    (
        "差在这个数以内算相同，0 = 必须完全相等",
        "Differences within this count as equal; 0 = must match exactly",
    ),
    ("撤销 / 重做", "Undo / redo"),
    ("处差异", "differences"),
    ("打开 / 展开这一行", "Open / expand this row"),
    (
        "打开文件比较 / 展开目录",
        "Open file comparison / expand folder",
    ),
    ("大小写参与比较", "Case-sensitive"),
    (
        "单击 / Shift+单击，Ctrl+C 复制成 TSV",
        "Click / Shift+click; Ctrl+C copies as TSV",
    ),
    (
        "当前列表里没有可展开的目录",
        "No expandable folder in the current list",
    ),
    ("当前没有目录会话", "No folder session open"),
    (
        "当前这处写到右侧 / 左侧",
        "Write the current block to the right / left",
    ),
    (
        "当前只看「相同」，差异行被隐藏了 —— 切回「全部」或「仅差异」再点概览条",
        "Only identical rows are shown, differences are hidden — switch back to All or Differences, then click the overview bar",
    ),
    (
        "当前只看「相同」，差异行被隐藏了 —— 切回「全部」或「仅差异」再跳",
        "Only identical rows are shown, differences are hidden — switch back to All or Differences, then jump",
    ),
    (
        "第几列（1 起，和 Excel 的列号一致）",
        "Column number (1-based, same as Excel)",
    ),
    (
        "点任意会话在新标签里重开；☆ 置顶、✎ 改名、× 删除。数据在 %APPDATA%\\fcmp\\session.json",
        "Click a session to reopen it in a new tab; ☆ pin, ✎ rename, × delete. Data lives in %APPDATA%\\fcmp\\session.json",
    ),
    (
        "点一行跳过去 · Esc 关闭",
        "Click a row to jump · Esc to close",
    ),
    ("叠加", "Overlay"),
    (
        "读不出工作表名，逐格同步不了",
        "Can't read the sheet name, so per-cell sync isn't possible",
    ),
    ("读取…", "Loading…"),
    ("段", "block"),
    (
        "对面这一处的区间越界了，改不了",
        "The range for this block on the other side is out of bounds; can't change it",
    ),
    (
        "对面这一处没有对应的原文区间，改不了",
        "This block has no matching source range on the other side; can't change it",
    ),
    ("对象", "Object"),
    ("二进制 · ", "Binary · "),
    ("放到右侧", "Drop on the right"),
    ("放到左侧", "Drop on the left"),
    ("放弃修改", "Discard changes"),
    ("非空", "Non-empty"),
    ("分段显示差异", "Show differences in blocks"),
    ("复制", "Copy"),
    ("复制这一段文本", "Copy this block's text"),
    ("改", "Change"),
    (
        "改名后回车确定，Esc 取消",
        "Press Enter to rename, Esc to cancel",
    ),
    ("改选中那一栏", "Change the selected side"),
    (
        "改这一处（按 JSON 写法，字符串要带引号）：回车写入并重比 · Esc 取消",
        "Edit this block (JSON syntax, quote strings): Enter writes and re-compares · Esc cancels",
    ),
    (
        "改这一格：回车写入并重比 · Esc 取消",
        "Edit this cell: Enter writes and re-compares · Esc cancels",
    ),
    ("改左栏", "Change the left side"),
    (
        "给当前行挂 / 摘书签",
        "Bookmark / unbookmark the current row",
    ),
    (
        "给这次比较起个名字，回车确认",
        "Name this comparison, Enter to confirm",
    ),
    ("工作表", "Sheet"),
    (
        "工作簿：上一张 / 下一张工作表",
        "Workbook: previous / next sheet",
    ),
    ("公式", "Formula"),
    ("关掉弹层 / 取消确认", "Close the popover / cancel"),
    (
        "光标不在表体里：先用方向键或 F7 走到有差异的行",
        "The caret is outside the table body: use the arrow keys or F7 to reach a differing row",
    ),
    (
        "光标不在结构行上：先用方向键或 F7 走到有差异的行",
        "The caret is not on a structure row: use the arrow keys or F7 to reach a differing row",
    ),
    ("归档", "Archive"),
    (
        "归档里的成员没法单独重读，这一对复核不了",
        "Members inside an archive can't be re-read on their own, so this pair can't be re-checked",
    ),
    (
        "归档里的成员没法单独重读，这个文件夹复核不了",
        "Members inside an archive can't be re-read on their own, so this folder can't be re-checked",
    ),
    (
        "归档里的成员暂不支持按选区批量写：打开成员后逐段写回",
        "Batch-writing a selection into archive members isn't supported yet: open the member and write block by block",
    ),
    (
        "归档里的成员暂不支持一次同步：打开成员后逐段写回",
        "Syncing archive members all at once isn't supported yet: open the member and write block by block",
    ),
    (
        "过滤规则已复制到剪贴板",
        "Filter rules copied to the clipboard",
    ),
    ("过滤规则已剪切", "Filter rules cut"),
    ("还没有比较目录", "No folder compared yet"),
    ("还没有扫描结果", "Nothing scanned yet"),
    (
        "和选中的那一行开新比较",
        "Start a new comparison with the selected row",
    ),
    (
        "后面没有别的差异了 · Ctrl+P 往回找",
        "No more differences after this · Ctrl+P to go back",
    ),
    ("忽略次要差异", "Ignore minor differences"),
    ("忽略大小写", "Ignore case"),
    ("忽略空白", "Ignore whitespace"),
    ("忽略行规则", "Ignore line rules"),
    ("自动换行", "Wrap lines"),
    (
        "自动换行已打开：长行折到下一行",
        "Wrap lines on: long lines fold onto the next row",
    ),
    (
        "自动换行已关闭：长行按横向偏移看",
        "Wrap lines off: long lines are viewed with the horizontal shift",
    ),
    (
        "忽略行规则已清空，所有行都参与比较",
        "Line rules cleared; every line is compared again",
    ),
    (
        "忽略行规则：命中的行整行不参与比较",
        "Ignore line rules: a matching line never counts as a change",
    ),
    ("按这套规则重比", "Recompare with these rules"),
    (
        "一行一条 · `re:` 开头按正则 · 其余按通配（`*`、`?`）",
        "One rule per line · `re:` prefix for regex · otherwise wildcard (`*`, `?`)",
    ),
    (
        "一行一条，例如 -- * 或 re:^\\s*//",
        "One per line, e.g. -- * or re:^\\s*//",
    ),
    (
        "回车应用 · Esc 关闭 · 一行一条，`#` 开头当注释",
        "Enter applies · Esc closes · one rule per line, `#` starts a comment",
    ),
    (
        "换焦点侧（决定 F2 编辑哪一栏）",
        "Switch focus side (decides which column F2 edits)",
    ),
    (
        "换了文件，按 Enter 重新查找",
        "The file changed; press Enter to search again",
    ),
    (
        "回车确定 · Esc 取消 · 名称不能带 \\ / : * ? \" < > |",
        "Enter to confirm · Esc to cancel · the name can't contain \\\\ / : * ? \\\" < > |",
    ),
    (
        "回车写入并重新比较 · Esc 取消 · 空内容＝清空格子",
        "Enter writes and re-compares · Esc cancels · empty clears the cell",
    ),
    ("会话", "Sessions"),
    ("继续", "Resume"),
    (
        "检测到外部改动，正在重新比较…",
        "External change detected, re-comparing…",
    ),
    ("键位速查", "Keyboard shortcuts"),
    ("键位速查（F1）", "Keyboard shortcuts (F1)"),
    (
        "结构化视图里才这样改",
        "That edit only works in a structured view",
    ),
    (
        "结构视图：按层折叠（1 → 2 → 3 → 全部）",
        "Structure view: collapse by level (1 → 2 → 3 → all)",
    ),
    (
        "结构视图（JSON / HTML / Word）：只看差异",
        "Structure view (JSON / HTML / Word): differences only",
    ),
    ("就是这对路径，已重新扫描", "Same pair of paths, re-scanned"),
    ("开始比较…", "Starting the comparison…"),
    (
        "开一个空白比较，自己填左右路径；文件和目录都行。",
        "Start a blank comparison and fill in both paths yourself; files and folders both work.",
    ),
    ("空", "Empty"),
    ("空白参与比较", "Whitespace matters"),
    ("空格（Compare to）", "Space (Compare to)"),
    ("空文件", "Empty file"),
    ("两边都改了", "Changed on both sides"),
    ("两侧都", "both sides "),
    ("两侧都没有内容", "Neither side has content"),
    (
        "两侧都要有图片才能叠加",
        "Both sides need an image to overlay",
    ),
    (
        "两侧都要有图片才能算热力图",
        "Both sides need an image to build a heat map",
    ),
    (
        "两侧路径都填好才能保存会话",
        "Fill in both paths to save the session",
    ),
    (
        "两侧路径都要填：左边和右边",
        "Both paths are required: left and right",
    ),
    ("两侧相同", "Identical on both sides"),
    (
        "两侧已经一样，没有要同步的段",
        "Both sides already match; nothing to sync",
    ),
    (
        "两张表没有单元格差异",
        "No cell differences between the two tables",
    ),
    ("两张表没有数据行", "Neither table has data rows"),
    (
        "两张图并排，各自标尺寸与体积",
        "Two images side by side, each labelled with size and file size",
    ),
    (
        "列宽已改 · 拖表头列边界再调，网格 / 文本视图共用",
        "Column widths changed · drag a header edge to adjust; grid and text views share them",
    ),
    ("列映射", "Column mapping"),
    ("忽略列", "Ignored columns"),
    (
        "RAR 重建只保留成员与时间：注释 / 分卷 / 加密 / Unix 权限不保留",
        "A RAR rebuild keeps members and times only; comments, volumes, encryption and Unix permissions are not carried over",
    ),
    (
        "7z 重建只保留成员与时间：注释 / 分卷 / 加密 / Unix 权限不保留",
        "A 7z rebuild keeps members and times only; comments, volumes, encryption and Unix permissions are not carried over",
    ),
    ("导出比较报告", "Export comparison report"),
    ("比较报告.html", "comparison-report.html"),
    ("已取消导出报告", "Report export canceled"),
    ("导出报告已取消", "Report export canceled"),
    (
        "两边还没选齐，没有可导出的比较结果",
        "Pick both sides first; there is nothing to export yet",
    ),
    (
        "先比较一对文件或两个目录，再来导出报告",
        "Compare a file pair or two folders first, then export the report",
    ),
    (
        "这一对里有一边不是文本文件，报告只能导文本比较与目录比较",
        "One side of this pair is not a text file; reports cover text and folder comparisons only",
    ),
    (
        "文件比较的报告只有 HTML / CSV，JSON 用于目录报告",
        "File comparisons export HTML / CSV; JSON is for folder reports",
    ),
    (
        "不参与比较的列，逗号分隔，1 起；整列差异不算",
        "Columns to skip, comma separated, 1-based; differences there never count",
    ),
    ("显示精度", "Display precision"),
    (
        "小数位数，按这么多位四舍五入后判等；留空 = 比到尾差",
        "Decimals: numbers that round to the same figure count as equal; empty = compare exactly",
    ),
    (
        "留空 = 按两侧文件夹名自动取名",
        "Leave empty to name it after the two folders",
    ),
    (
        "路径框：改完比较 / 放弃",
        "Path boxes: compare after editing / discard",
    ),
    (
        "路径已粘贴 · 回车开始比较",
        "Path pasted · press Enter to compare",
    ),
    (
        "路径有变动，正在重新扫描（列表暂时保留旧的）…",
        "Paths changed, re-scanning (the list keeps the old content for now)…",
    ),
    (
        "落左半栏进左侧、落右半栏进右侧",
        "Drop on the left half for the left side, the right half for the right side",
    ),
    ("没有备份槽，不敢删", "No backup slot, so it won't delete"),
    ("没有匹配", "No matches"),
    ("没有其它有差异的文件了", "No other differing files"),
    ("没有选中的行", "No row selected"),
    ("没有要保存的修改", "Nothing to save"),
    ("这一侧没有要保存的修改", "Nothing to save on this side"),
    (
        "这一侧这一段已经一样，没有改",
        "This side already matches here, nothing changed",
    ),
    ("名称不能为空", "The name can't be empty"),
    (
        "名字、两侧路径、过滤规则都能改；改完回车应用，当前这对会按新设置重扫",
        "Name, both paths and filter rules are editable; press Enter to apply, and the current pair is re-scanned with the new settings",
    ),
    ("目录与标签", "Folders and tabs"),
    (
        "排除 / 复制路径 / 在本侧改名…",
        "Exclude / copy path / rename on this side…",
    ),
    ("全部展开", "Expand all"),
    ("全部折叠", "Collapse all"),
    ("缺少目标目录", "The target folder is missing"),
    ("热力图", "Heat map"),
    ("删除到回收站", "Delete to the recycle bin"),
    ("上面没有差异格子了", "No differing cells above"),
    (
        "上面已经确认这一侧有行",
        "This side is already known to have rows above",
    ),
    ("上一层", "Up one level"),
    // 悬停提示里的键位名（UX-50）。
    ("空格", "Space"),
    ("把这个选区写到左侧", "Write this selection to the left"),
    ("把这个选区写到右侧", "Write this selection to the right"),
    ("保存修改", "Save changes"),
    ("上一处差异", "Previous difference"),
    ("下一处差异", "Next difference"),
    ("上一处差异（Shift+F7）", "Previous difference (Shift+F7)"),
    ("上一个", "Previous"),
    (
        "上一件归档写入还没结束，稍等",
        "The previous archive write hasn't finished yet; one moment",
    ),
    (
        "上一批还没做完（可暂停 / 取消），等它结束再来",
        "The previous batch isn't done (you can pause / cancel); wait for it to finish",
    ),
    ("失败", "Failed"),
    (
        "使两侧相同（先确认再写）",
        "Make both sides identical (confirm, then write)",
    ),
    ("手动对齐一对行", "Manually align a pair of rows"),
    (
        "手动对齐只认行：Ctrl+G 切文本视图再 Ctrl+M",
        "Manual alignment works on rows: press Ctrl+G for the text view, then Ctrl+M",
    ),
    (
        "输入新文件夹名称，回车确定，Esc 取消",
        "Type the new folder name, Enter to confirm, Esc to cancel",
    ),
    ("输入要搜的文字", "Type the text to search for"),
    ("鼠标", "Mouse"),
    (
        "数据在 %APPDATA%\\fcmp\\session.json",
        "Data lives in %APPDATA%\\fcmp\\session.json",
    ),
    ("数值", "Number"),
    ("数值容差", "Numeric tolerance"),
    ("数组", "Array"),
    ("双击 / F2", "Double-click / F2"),
    ("双击目录里的行", "Double-click a row in the folder view"),
    (
        "替换：没有命中，先按 Enter 找一处",
        "Replace: no match yet, press Enter to find one first",
    ),
    (
        "替换：输入要找的文字与替换成什么，Enter 替一个，Ctrl+Enter 全部替换",
        "Replace: type what to find and what to use, Enter replaces one, Ctrl+Enter replaces all",
    ),
    (
        "替换：先在查找框里输入要找的文字",
        "Replace: type what to find in the find box first",
    ),
    ("替换（文本视图）", "Replace (text view)"),
    (
        "替换要改行文本：Ctrl+G 切文本视图后回车替换，这里先按单元格查",
        "Replacing changes line text: press Ctrl+G for the text view, then Enter to replace; here it searches by cell",
    ),
    (
        "替换在文本视图里：Ctrl+G 切过去",
        "Replace lives in the text view: press Ctrl+G to switch there",
    ),
    (
        "填左、右两个路径，按回车就开始；文件、目录、归档都可以",
        "Fill in the left and right paths and press Enter; files, folders and archives all work",
    ),
    ("跳到下一处差异", "Jump to the next difference"),
    ("停止", "Stop"),
    (
        "停止后续的目录与内容比较，已经扫出来的行都留着",
        "Stop further folder and content comparison; rows already scanned stay",
    ),
    ("同步到右侧 →", "Copy to right →"),
    (
        "图标诊断（FCMP_ICONS=1）",
        "Icon diagnostics (FCMP_ICONS=1)",
    ),
    (
        "拖表头列边界 / 底边滚动条、Shift+滚轮",
        "Drag a header edge / the bottom scrollbar, Shift+wheel",
    ),
    (
        "拖过来的东西本机找不到，没法比较",
        "What was dropped can't be found locally, so it can't be compared",
    ),
    ("拖文件或文件夹进来", "Drop files or folders here"),
    (
        "网格：改这一格（CSV / TSV）",
        "Grid: edit this cell (CSV / TSV)",
    ),
    (
        "网格：整块横向滚动",
        "Grid: scroll the whole table sideways",
    ),
    ("网格里才能这样同步", "That sync only works in the grid"),
    ("文本", "Text"),
    (
        "文本：选多行进选区 / 全选 / 取消",
        "Text: select rows / select all / clear",
    ),
    (
        "文本：移行 / 翻页 / 到头",
        "Text: move a row / page / go to the ends",
    ),
    ("文件", "File"),
    (
        "文件较大：编辑中不实时重算，按 Enter 立刻重比",
        "Large file: no live re-compare while editing, press Enter to re-compare at once",
    ),
    ("文件缺失", "File missing"),
    ("无法读取", "Can't read"),
    ("下段 ⟩", "Next block ⟩"),
    ("下面没有差异格子了", "No differing cells below"),
    ("下一处 / 上一处差异", "Next / previous difference"),
    ("下一处差异（F7）", "Next difference (F7)"),
    ("下一对 / 上一对差异文件", "Next / previous differing file"),
    ("下一个", "Next"),
    ("下一个 / 上一个查找命中", "Next / previous find hit"),
    ("下一个 / 上一个书签", "Next / previous bookmark"),
    (
        "先 Shift+↑↓ 选好，再 Ctrl+R / Ctrl+L（一次落盘、一步撤销）",
        "Select with Shift+↑↓ first, then Ctrl+R / Ctrl+L (one write, one undo step)",
    ),
    (
        "先把两侧路径都填上，再编辑会话",
        "Fill in both paths before editing the session",
    ),
    (
        "先对另一行选「选为左侧比较」",
        "Pick 'Use as left side' on another row first",
    ),
    (
        "先选一行（左右都行）再按 Ctrl+M",
        "Select a row (either side), then press Ctrl+M",
    ),
    ("先选中一行", "Select a row first"),
    ("先选中一行再加书签", "Select a row before bookmarking"),
    ("先选中一行再重命名", "Select a row before renaming"),
    ("显示行号", "Show line numbers"),
    ("写回与编辑", "Writing back and editing"),
    (
        "新规则：*.bak、/build、!keep.txt、size>1M…",
        "New rules: *.bak, /build, !keep.txt, size>1M…",
    ),
    (
        "一行一条规则，写法跟 .gitignore 一样：bin/、dist/、*.log、/build、size>1M…",
        "One rule per line, gitignore-style: bin/, dist/, *.log, /build, size>1M…",
    ),
    ("新建文件夹", "New folder"),
    ("新建文件夹（在根目录）", "New folder (at the root)"),
    (
        "新建文件夹在目录视图里：先回到目录列表",
        "New folders live in the folder view: go back to the list first",
    ),
    (
        "行编辑：下方插一行 / 删掉这一行",
        "Row editing: insert a row below / delete this row",
    ),
    (
        "行内编辑在文本视图里：Ctrl+G 切过去",
        "Inline editing lives in the text view: Ctrl+G to switch",
    ),
    (
        "行上右键（只作用于点的那一侧）",
        "Right-click a row (applies to the side you clicked)",
    ),
    ("选上一行 / 下一行", "Select the previous / next row"),
    (
        "选择归档（zip / rar / 7z）",
        "Choose an archive (zip / rar / 7z)",
    ),
    ("选择目录", "Choose a folder"),
    ("选择文件夹", "Choose a folder"),
    (
        "选中的行里没有差异",
        "The selected rows have no differences",
    ),
    (
        "选中的这几行里没有差异 —— 用 Shift+↑↓ 多选几行再按",
        "These selected rows have no differences — select a few with Shift+↑↓ and try again",
    ),
    ("移除 ✓", "Remove ✓"),
    ("移动", "Move"),
    ("已放弃路径修改", "Path changes discarded"),
    ("已放弃未保存的改动", "Unsaved changes discarded"),
    ("已复制这一段的文本", "Copied this block's text"),
    ("已关闭查找", "Find closed"),
    (
        "已关闭最后一个比较标签，回到主页",
        "Closed the last comparison tab, back at the home screen",
    ),
    (
        "已忽略大小写：只差大小写的行算次要差异",
        "Ignoring case: rows differing only in case count as minor differences",
    ),
    (
        "已忽略空白：只差空白的行算次要差异",
        "Ignoring whitespace: rows differing only in whitespace count as minor differences",
    ),
    ("已继续", "Resumed"),
    ("已加星", "Starred"),
    ("已切到明色主题", "Switched to the light theme"),
    ("已切回「全部」", "Back to All"),
    ("已切回暗色主题", "Switched back to the dark theme"),
    (
        "已切回这个标签：沿用上次的比较结果，F5 才重新比较",
        "Back on this tab: reusing the previous result, press F5 to compare again",
    ),
    ("已取消", "Cancelled"),
    ("已取消改键", "Key change cancelled"),
    (
        "已取消同步（没有写任何文件）",
        "Sync cancelled (no file was written)",
    ),
    ("已取消选区", "Selection cleared"),
    ("已取消这一行的编辑", "Row edit cancelled"),
    ("已取消左侧选择", "Left-side choice cleared"),
    ("已收起", "Collapsed"),
    ("已展开", "Expanded"),
    (
        "已中止比较（已经扫出来的行还留着）",
        "Comparison stopped (rows already scanned stay)",
    ),
    ("应用", "Apply"),
    ("右", "Right"),
    (
        "右边要比的目录或文件",
        "The folder or file to compare on the right",
    ),
    ("右增", "Added right"),
    ("语法着色", "Syntax highlighting"),
    ("预览", "Preview"),
    ("元素", "Element"),
    ("暂停", "Pause"),
    (
        "找不到对照的那一侧文件",
        "The matching file on the other side wasn't found",
    ),
    (
        "找不到要写回的文件",
        "The file to write back to wasn't found",
    ),
    ("找不到这一侧的文件", "This side's file wasn't found"),
    ("找不到这一行的路径", "The path for this row wasn't found"),
    (
        "找不到这一行的路径，改不了",
        "The path for this row wasn't found, so it can't be changed",
    ),
    ("找差异", "Find differences"),
    (
        "折叠只对 JSON / HTML / Word 结构视图有用（先双击打开这类文件）",
        "Collapsing only applies to JSON / HTML / Word structure views (double-click such a file first)",
    ),
    (
        "这不是表格（CSV / TSV / xlsx），没有网格视图",
        "This isn't a table (CSV / TSV / xlsx), so there's no grid view",
    ),
    (
        "这份视图没有原文区间，写不了",
        "This view has no source range, so nothing can be written",
    ),
    (
        "这份文件没有书签：选中一行按 Ctrl+F2 加",
        "No bookmarks in this file: select a row and press Ctrl+F2",
    ),
    (
        "这份文件只有相同行，没有可跳的差异段",
        "This file has only identical rows; nothing to jump to",
    ),
    (
        "这个视图里没有可对齐的行",
        "No rows can be aligned in this view",
    ),
    (
        "这些位置已经一样，没有要写的",
        "These places already match; nothing to write",
    ),
    ("这些项已经被排除了", "These items are already excluded"),
    (
        "这些行在来源侧都不存在",
        "None of these rows exist on the source side",
    ),
    (
        "这一侧不是 UTF-8 文本，结构化写回不支持",
        "This side isn't UTF-8 text, so structured write-back isn't supported",
    ),
    (
        "这一侧读不出工作表名（或这一行对面独有），逐格写回不了",
        "Can't read the sheet name on this side (or this row exists only on the other side), so per-cell write-back isn't possible",
    ),
    (
        "这一侧后面没有更多差异了",
        "No more differences after this on this side",
    ),
    ("这一侧没有对应的行", "This side has no matching row"),
    (
        "这一侧没有对应的行，换一侧再右键",
        "This side has no matching row; right-click on the other side",
    ),
    (
        "这一侧没有对应的行或列（对面独有），改不了",
        "This side has no matching row or column (the other side only), so it can't be changed",
    ),
    ("这一侧没有文件", "There's no file on this side"),
    (
        "这一侧没有这一处（对面独有），改不了",
        "This side doesn't have this block (the other side only), so it can't be changed",
    ),
    (
        "这一侧是分隔符文本，工作表名是空的",
        "This side is delimited text, so the sheet name is empty",
    ),
    (
        "这一侧这行不存在（对面独有），改不了",
        "This row doesn't exist on this side (the other side only), so it can't be changed",
    ),
    (
        "这一侧这行这列在原表里没有，改不了",
        "This row and column don't exist in the source table, so it can't be changed",
    ),
    (
        "这一处被当前筛选挡住了：切回「全部」再来",
        "This block is hidden by the current filter: switch back to All and try again",
    ),
    ("这一段全部展开", "Expand this whole block"),
    ("这一段写到右 / 左", "Write this block to the right / left"),
    (
        "这一段在那一侧没有内容",
        "This block has no content on the other side",
    ),
    ("这一格不同", "This cell differs"),
    (
        "这一列是从原文推出来的：只有「值」能改",
        "This column is derived from the source: only the value can be changed",
    ),
    (
        "这一行不是差异，没法整段写回",
        "This row isn't a difference, so it can't be written back as a block",
    ),
    (
        "这一行还没保存：先 Ctrl+S 保存或 Esc 取消，再拖进来",
        "This row isn't saved yet: press Ctrl+S to save or Esc to cancel, then drop it in",
    ),
    (
        "这一行两侧本来就对上了，不用对齐",
        "Both sides already line up on this row; no alignment needed",
    ),
    ("这一行没有可复制的文本", "This row has no text to copy"),
    (
        "这一行是折叠提示，先展开再编辑",
        "This row is a collapse hint; expand it before editing",
    ),
    (
        "这一行在这一侧没有内容，换一侧编辑，或先在对面添一行",
        "This row has no content on this side; edit the other side, or add a row there first",
    ),
    (
        "这一行在这一侧没有内容：换一侧插行，或先把对面那段写过来",
        "This row has no content on this side: insert a row on the other side, or write that block over first",
    ),
    (
        "这一行只标层级（元素 / 容器），改值请挑它的属性、文本或具体那一项",
        "This row only marks the level (element / container); to change a value, pick its attribute, text or item",
    ),
    ("整份复制到右侧", "Copy the whole file to the right"),
    ("整份复制到左侧", "Copy the whole file to the left"),
    ("正在读取…", "Loading…"),
    ("正在读取首层…", "Loading the first level…"),
    (
        "正在取消归档写入…（原归档不会改动）",
        "Cancelling the archive write… (the original archive stays untouched)",
    ),
    ("正在算热力图…", "Building the heat map…"),
    ("正在选择归档…", "Choosing an archive…"),
    ("正在选择目录…", "Choosing a folder…"),
    ("正在中止比较…", "Stopping the comparison…"),
    ("值", "Value"),
    (
        "只看差异只对 JSON / HTML / Word 结构视图有用（先双击打开这类文件）",
        "Differences-only applies to JSON / HTML / Word structure views (double-click such a file first)",
    ),
    (
        "只写选区盖住的那几段",
        "Write only the blocks the selection covers",
    ),
    (
        "只有文本 / 表格视图能整段写回",
        "Only text and table views can write a block back",
    ),
    ("只有文本视图可以编辑", "Only the text view can be edited"),
    (
        "已撤销：没有未保存的格子改动了",
        "Undone: no unsaved cell edits left",
    ),
    (
        "已撤销一步格子改动（还有未保存的改动）",
        "Undid one cell edit (there are still unsaved changes)",
    ),
    ("（未保存的演示改动）", "(demo unsaved change)"),
    ("表格改动", "cell edits"),
    ("会话名", "Session name"),
    (
        "会话名已恢复默认（左名 - 右名）",
        "Session name is back to the default (left - right)",
    ),
    (
        "回车确定 · Esc 取消 · 留空＝回到默认的「左名 - 右名」",
        "Enter to confirm · Esc to cancel · leave it empty for the default \"left - right\"",
    ),
    (
        "改会话名：回车确定，Esc 取消，留空回默认",
        "Rename this session: Enter to confirm, Esc to cancel, empty for the default",
    ),
    ("＋ 忽略清单", "+ Ignore list"),
    ("忽略清单已经齐了", "The ignore list is already complete"),
    (
        "只有文本视图能整段写回",
        "Only the text view can write a block back",
    ),
    (
        "只有文本视图能插行 / 删行",
        "Only the text view can insert or delete rows",
    ),
    (
        "只有一侧有内容时，空着那侧行首的 → / ←（等于删对面这行）",
        "When only one side has content, the → / ← at the empty side's row start (deletes the other side's row)",
    ),
    ("只在右边新增", "Added on the right only"),
    ("只在左边删掉", "Removed on the left only"),
    ("只这一侧有", "On this side only"),
    ("重命名 / 新建文件夹", "Rename / new folder"),
    (
        "重命名在目录视图里：先回到目录列表",
        "Renaming lives in the folder view: go back to the list first",
    ),
    ("重新读取", "Reload"),
    ("重新扫描…", "Re-scanning…"),
    ("重新扫描这一对", "Re-scan this pair"),
    ("主键列", "Key column"),
    (
        "主页：选一对路径开始比较，或点开下面的会话",
        "Home: pick a pair of paths to compare, or open a session below",
    ),
    ("自动", "Auto"),
    ("自动（按扩展名）", "Auto (by extension)"),
    ("左", "Left"),
    (
        "左边要比的目录或文件",
        "The folder or file to compare on the left",
    ),
    (
        "左侧半透明压在右侧上，对齐看形状",
        "The left image sits semi-transparent over the right to check shapes",
    ),
    (
        "左列:右列，逗号分隔，1 起；留空 = 按表头名自动",
        "left:right column pairs, comma separated, 1-based; empty = match by header name",
    ),
    ("左删", "Removed left"),
    ("左右对调", "Swap sides"),
    (
        "Alt+← / Alt+→；F2 编辑焦点侧这一行",
        "Alt+← / Alt+→; F2 edits this row on the focused side",
    ),
    (
        "Alt+↓ / Alt+↑（在目录里找下一个有差异的文件）",
        "Alt+↓ / Alt+↑ (find the next differing file in the folder)",
    ),
    ("bands 非空", "bands is not empty"),
    (
        "Ctrl+F / Ctrl+H（Esc 收起）",
        "Ctrl+F / Ctrl+H (Esc to close)",
    ),
    (
        "Ctrl+PgUp / Ctrl+PgDn（或点顶上标签）",
        "Ctrl+PgUp / Ctrl+PgDn (or click a tab above)",
    ),
    (
        "Ctrl+Shift+L（或点状态栏的「已处理 x/N」）",
        "Ctrl+Shift+L (or click the x/N reviewed badge in the status bar)",
    ),
    (
        "Ctrl+Shift+R/L（或 Ctrl+Alt+R/L）；表格里 CSV 按行、xlsx 按格",
        "Ctrl+Shift+R/L (or Ctrl+Alt+R/L); in tables CSV works by row, xlsx by cell",
    ),
    (
        "Ctrl+Z / Ctrl+Shift+Z（或 Ctrl+Y）",
        "Ctrl+Z / Ctrl+Shift+Z (or Ctrl+Y)",
    ),
    (
        "Enter / Esc（Tab 换到另一侧）",
        "Enter / Esc (Tab switches to the other side)",
    ),
    ("Enter 替一个", "Enter replaces one"),
    (
        "Enter（或右键「编辑」）/ Ctrl+S",
        "Enter (or right-click Edit) / Ctrl+S",
    ),
    ("Esc 或再按一次 F1 关闭", "Esc or F1 again to close"),
    ("F3 继续", "F3 continues"),
    (
        "F5（切标签不会重扫，沿用上次结果）",
        "F5 (switching tabs doesn't re-scan; the last result is reused)",
    ),
    (
        "F7 / Shift+F7（或 Ctrl+N / Ctrl+P）",
        "F7 / Shift+F7 (or Ctrl+N / Ctrl+P)",
    ),
    (
        "HTML 按内容比：去掉标签、解实体后逐行比较",
        "HTML by content: strip tags, decode entities, then compare line by line",
    ),
    ("HTML 按源码比", "HTML by source"),
    ("HTML 文本", "HTML text"),
    (
        "Shift+↑↓（或 Shift+点）/ Ctrl+A / Esc",
        "Shift+↑↓ (or Shift+click) / Ctrl+A / Esc",
    ),
    (
        "Tab 换段 · ↑↓ 换段（规则里换行）· Enter 应用 · Esc 取消 · 规则一行一条，命中即排除，也认 size>1M / newer:7d",
        "Tab changes a field · ↑↓ changes a field (new line inside the rules) · Enter applies · Esc cancels · one rule per line, matches are excluded, size>1M / newer:7d also work",
    ),
    (
        "Word 结构视图只读：改内容用 Ctrl+G 看原文",
        "The Word structure view is read-only: press Ctrl+G for the source to edit",
    ),
    (
        "Word 结构视图只读：块在 zip 的 XML 里，改内容用 Ctrl+G 看原文",
        "The Word structure view is read-only: blocks live in XML inside the zip, press Ctrl+G for the source to edit",
    ),
    (
        "xlsx 网格里不能直接敲值：Ctrl+R / Ctrl+L 把对面这一格搬过来（公式与格式一起），Ctrl+Shift+R/L 整表逐格同步，Ctrl+G 看原文",
        "Values can't be typed straight into the xlsx grid: Ctrl+R / Ctrl+L bring the other side's cell over (formula and formatting too), Ctrl+Shift+R/L syncs the whole sheet cell by cell, Ctrl+G shows the source",
    ),
    // ---- 版本与自动更新（UX-52）----
    ("版本", "Version"),
    ("检查更新", "Check for updates"),
    ("检查中…", "Checking…"),
    ("正在检查更新…", "Checking for updates…"),
    (
        "正在问 GitHub 有没有新版",
        "Asking GitHub whether a newer build exists",
    ),
    ("下载并安装", "Download and install"),
    ("下载中…", "Downloading…"),
    ("正在下载新版本…", "Downloading the new build…"),
    (
        "正在下载并校验新版本",
        "Downloading and verifying the new build",
    ),
    ("已装好，正在重启…", "Installed, restarting…"),
    ("重试", "Retry"),
    ("软件更新", "Software Update"),
    ("诊断日志", "Diagnostics"),
    ("打开日志目录", "Open log folder"),
    ("已打开日志目录", "Opened the log folder"),
    ("请求线程意外退出", "The request thread exited unexpectedly"),
    ("目录", "Folder"),
    ("没有可撤销的操作", "Nothing to undo"),
    ("没有可重做的操作", "Nothing to redo"),
    ("不是归档步骤", "Not an archive step"),
    (
        "这一笔没有重做备份（写入时归档已不在）",
        "No redo backup for this step (the archive was gone when written)",
    ),
    (
        "这一笔的旧容器备份不在了",
        "The old backup for this step is gone",
    ),
    (
        "归档步骤按快照回退",
        "Archive steps roll back as a whole snapshot",
    ),
    ("清单里没有版本", "The manifest has no version"),
    ("GitHub API 没有版本", "The GitHub API returned no version"),
];

/// 带变量的中文句子 → 英文句子骨架（整句里 `{}` 是变量位，英文里用 `{0}`、`{1}`…）。
static EN_PATTERNS: &[(&str, &str)] = &[
    ("检查失败：{}", "Check failed: {}"),
    (
        "已恢复上次未保存的改动（{} 处）",
        "Restored the edits left unsaved last time ({} places)",
    ),
    (
        "（右图 {}×{} 已缩放到 {}×{}）",
        " (right image {}×{} scaled to {}×{})",
    ),
    (
        "热力图已生成：{} 个像素不同{}",
        "Heatmap ready: {} pixels differ{}",
    ),
    (
        "{}×{} · {} 个像素不同（蓝少 → 红多）{}",
        "{}×{} · {} pixels differ (blue = small, red = large){}",
    ),
    ("正在导出报告到 {}", "Writing the report to {}"),
    ("报告已导出到 {}", "Report exported to {}"),
    ("报告写不进去：{}", "Could not write the report: {}"),
    ("导出失败：{}", "Export failed: {}"),
    ("设置窗打不开：{}", "Could not open the settings window: {}"),
    (
        "一次只比两个：用了前两个，另外 {} 个没放进来",
        "Only two can compare: the first two are used, {} left out",
    ),
    (
        "另一侧从 {} 换成它所在的目录",
        "The other side switched from {} to its containing folder",
    ),
    (
        "另一侧在 {} 里配上同名文件",
        "Matched the same-named file in {} on the other side",
    ),
    (
        "{} 里没有同名文件：改成比较两边的目录",
        "No same-named file in {}; comparing the two folders instead",
    ),
    // 三态过滤与合并后的删除确认（UX-61）。
    ("删除这 {} 项…", "Delete these {0} items…"),
    ("删除{}这 {} 项？", "Delete these {0} {1} items?"),
    ("删除{}这一项？", "Delete this item in the {0}?"),
    ("删除{}这个目录…", "Delete this folder in the {0}…"),
    ("删除{}这份…", "Delete this copy in the {0}…"),
    ("加入过滤（这 {} 项）…", "Add to filter (these {0} items)…"),
    ("加入过滤：{}", "Add to filter: {0}"),
    ("将写入：{}", "Will write: {0}"),
    ("已给{}加入过滤：{}", "Added to the {0} filter: {1}"),
    ("第 {} 条规则改成「{}」", "Rule {0} is now “{1}”"),
    (
        "在资源管理器中打开{}目录",
        "Open the {0} folder in the file manager",
    ),
    ("复制{}到{}", "Copy{0} to the {1}"),
    ("移动{}到{}", "Move{0} to the {1}"),
    ("{} 等 {} 项", "{0} and {1} items"),
    (" {} 项", " {0} items"),
    ("{} 项", "{0} items"),
    ("与「{}」比较", "Compare with “{0}”"),
    ("没有可删的项：{}", "Nothing to delete: {0}"),
    // 点目录表头排序（UX-60）。
    ("按{}排{}", "Sort by {0} ({1})"),
    // 右键「内容比较」的规则下拉（UX-57）。
    (
        "内容比较 {}：按哪一档规则读里面的文件（目录本身不算差异）",
        "Compare contents of {0}: which rule should read the files inside (folders themselves never count as a difference)",
    ),
    (
        "内容比较 {}：按哪一档规则读这一对",
        "Compare contents of {0}: which rule should read this pair",
    ),
    // 文件比较方式（UX-56）：工具栏那个「规则：xx」下拉。
    (
        "改的是 .{} 的默认比较方式",
        "Changing the default compare mode for .{}",
    ),
    ("{} 文件按「{}」比较", "{0} files compare as “{1}”"),
    ("{} 按「{}」比较 —— {}", "{0} compares as “{1}” — {2}"),
    // 悬停提示的外壳：动作名（键位）。动作名由调用方自己翻，这里只补括号（UX-50）。
    ("{}（{}）", "{} ({})"),
    (" · 二进制校验 {} 个文件", " · binary-checked {} files"),
    (
        " · 按格式比对 {} 个文件（Word 比正文、Excel 比单元格）",
        " · format-aware compare of {} files (Word text, Excel cells)",
    ),
    (" · 映射 {} 对", " · {} column pairs mapped"),
    (
        " · CRC 校验 {} 个文件（缓存命中 {}）",
        " · CRC-checked {} files ({} cached)",
    ),
    (
        " · SHA-256 校验 {} 个文件（缓存命中 {}）",
        " · SHA-256-checked {} files ({} cached)",
    ),
    ("，列映射 {} 对", ", {} column pairs mapped"),
    ("，数值容差 {}", ", tolerance {}"),
    (
        "；另有 {} 处对面没有对应位置，写不了",
        "; another {} places have no match on the other side, so they can't be written",
    ),
    (
        "；另有 {} 行对面没有对应行，写不了",
        "; another {} rows have no counterpart on the other side, so they can't be written",
    ),
    (
        "；未保存的 {} 处行内改动会先丢掉（同步以磁盘内容为准）",
        "; {} unsaved inline edits are dropped first (sync uses what's on disk)",
    ),
    (
        "；未保存的 {} 处行内改动会先丢掉（以磁盘内容为准）",
        "; {} unsaved inline edits are dropped first (disk content wins)",
    ),
    (
        "（另有 {} {}已经一样，跳过）",
        " (another {} {} already match, skipped)",
    ),
    ("{}  +{} 条", "{}  +{} items"),
    ("{} · {} 处", "{} · {} differences"),
    ("{} · {}（{} 项）", "{} · {} ({} items)"),
    ("{} · {}（Ctrl+Z 可撤销）", "{} · {} (Ctrl+Z to undo)"),
    (
        "{} · 回车在新标签里打开对比",
        "{} · Enter opens the comparison in a new tab",
    ),
    ("{} · 回车展开或收起", "{} · Enter expands or collapses"),
    ("{} · 名称", "{} · name"),
    (
        "{} · 双击在新标签里打开对比",
        "{} · double-click opens the comparison in a new tab",
    ),
    ("{} · 相同", "{} · identical"),
    (
        "{} · 已到扫描上限 {} 项，超出预算的文件未列出（目录仍在，可用 FCMP_SCAN_LIMIT 调高）",
        "{} · hit the scan limit at {} items; files beyond the budget aren't listed (the folder is still there, raise FCMP_SCAN_LIMIT)",
    ),
    ("{} · 已展开（{} 项）", "{} · expanded ({} items)"),
    ("{} {} 行 {}", "{} {} rows {}"),
    ("{} {} 行", "{} {} rows"),
    ("{} {}/{} 项{}", "{} {}/{} items{}"),
    ("{} 不存在", "{} doesn't exist"),
    ("{} 不是目录", "{} is not a folder"),
    ("{} 不在两侧的结果里", "{} isn't in either side's results"),
    ("{} 侧 · 第 {} 行", "{} side · row {}"),
    ("{} 结构视图没开（{}）", "{} structure view isn't open ({})"),
    (
        "{} 两侧不都是文件，没法按内容复核",
        "{} aren't both files, so they can't be re-checked by content",
    ),
    (
        "{} 两侧不都是文件夹，没法整棵复核",
        "{0} isn't a folder on both sides, so its subtree can't be re-checked",
    ),
    (
        "{} 下面没有需要复核的文件（要么都已验过，要么两侧没有同名文件）",
        "Nothing under {0} needs re-checking (already verified, or no same-named files on both sides)",
    ),
    (
        "{} 是目录，用鼠标点开即可",
        "{} is a folder; click it to open",
    ),
    ("{} 已经存在", "{} already exists"),
    (
        "{} 已经给了「{}」，换一个键位，或先把它改掉",
        "{} is already assigned to '{}'; pick another key, or change that one first",
    ),
    ("{} 已经没有上一层", "{} has no level above"),
    (
        "{} 在归档里，只能在当前标签里比",
        "{} is inside an archive; it can only be compared in the current tab",
    ),
    ("{}：{}（Ctrl+Z 可撤销）", "{}: {} (Ctrl+Z to undo)"),
    ("{}：{}/{} 项{}", "{}: {}/{} items{}"),
    (
        "{}：0/{} 项开始（可暂停 / 取消）",
        "{}: starting 0/{} (pausable / cancellable)",
    ),
    (
        "{}：本来就是这个值，没有写",
        "{}: that's already the value, nothing written",
    ),
    (
        "{}：点击后输入、粘贴路径，回车比较",
        "{}: click and type or paste a path, Enter compares",
    ),
    (
        "{}：内容确实不同（{} 字节不一样）",
        "{}: content really differs ({} bytes differ)",
    ),
    (
        "{}：内容相同（复核完，这一行不再算差异）",
        "{}: content is identical (re-checked, this row no longer counts as a difference)",
    ),
    (
        "{}：按「{}」复核了 {} 个文件，其中 {} 个内容相同、{} 个确实不同",
        "{0}: re-checked {2} files by “{1}” — {3} identical, {4} really different",
    ),
    (
        "正在按「{}」规则复核 {} 下的 {} 个文件…",
        "Re-checking the {2} files under {1} by the “{0}” rule …",
    ),
    (
        "{}：完成（Ctrl+Z 整份退回）",
        "{}: done (Ctrl+Z reverts the whole file)",
    ),
    (
        "{}：完成（Ctrl+Z 整份退回；{}）",
        "{}: done (Ctrl+Z reverts the whole archive; {})",
    ),
    (
        "{}：网格里只能改 CSV / TSV",
        "{}: only CSV / TSV can be edited in the grid",
    ),
    (
        "{}：网格里只能同步 CSV / TSV",
        "{}: only CSV / TSV can be synced in the grid",
    ),
    (
        "{}：写出来的内容跟原来一样，没有写",
        "{}: the result would match the original, nothing written",
    ),
    (
        "{}：这一侧这一段已经一样，没有写",
        "{}: this block already matches on this side, nothing written",
    ),
    (
        "{}：这一格本来就和对面一样，没有写",
        "{}: this cell already matches the other side, nothing written",
    ),
    (
        "{}：这一格本来就是这个值，没有写",
        "{}: this cell already holds that value, nothing written",
    ),
    (
        "{}：这一格没有变化，没有写",
        "{}: this cell didn't change, nothing written",
    ),
    ("{}：准备写入…", "{}: getting ready to write…"),
    (
        "{}（{} 行）· {}（Ctrl+Z 可撤销）",
        "{} ({} rows) · {} (Ctrl+Z to undo)",
    ),
    ("{}（{} 行）", "{} ({} rows)"),
    (
        "{}×{} · {} 个像素不同（蓝少 → 红多）",
        "{}×{} · {} pixels differ (blue = few, red = many)",
    ),
    (
        "{}侧 {}!{} 采用{}侧这一格",
        "{} side {}!{} takes this cell from the {} side",
    ),
    (
        "{}侧 {}采用{}侧这一格",
        "{} side {} takes this cell from the {} side",
    ),
    (
        "{}侧改结构里的一处",
        "{} side: change one place in the structure",
    ),
    (
        "{}侧这些格子已经和{}侧一样，没有要写的",
        "{} side: these cells already match the {} side, nothing to write",
    ),
    (
        "{}侧这些行已经一样，没有要写的",
        "{} side: these rows already match, nothing to write",
    ),
    (
        "{}侧这一处采用{}侧原文",
        "{} side: this block takes the {} side's source",
    ),
    ("{}到归档", "{} to archive"),
    ("{}还没有根目录", "{} has no root folder yet"),
    ("{}还没有目录", "{} has no folder yet"),
    ("{}没有 {}", "{} has no {}"),
    ("{}失败：{}", "{} failed: {}"),
    (
        "{}完成 {} 项，失败 {} 项：{}",
        "{} finished {} items, {} failed: {}",
    ),
    ("{} 条", "{} items"),
    ("{} 行", "{} rows"),
    ("{}比较", "{} comparison"),
    (
        "{}完成 {} 项（Ctrl+Z 逐条撤销）",
        "{} finished {} items (Ctrl+Z undoes them one by one)",
    ),
    ("{}已可用", "{} is ready"),
    (
        "{}有 {}，另一侧没有，就地打开",
        "{} has {}, the other side doesn't, opening it here",
    ),
    (
        "{}这些行在磁盘上已经不存在，没有可复制的路径",
        "{}: these rows no longer exist on disk, so there's no path to copy",
    ),
    (
        "「{}」两边内容一致：目录标签里按相同处理，「仅差异」下不再列出",
        "'{}' is identical on both sides: the folder tab treats it as equal and hides it under Differences only",
    ),
    (
        "「{}」两边内容一致：目录里按相同处理，「仅差异」下不再列出",
        "'{}' is identical on both sides: the folder treats it as equal and hides it under Differences only",
    ),
    ("「{}」已改成 {}", "'{}' changed to {}"),
    ("「{}」已恢复默认：{}", "'{}' reset to the default: {}"),
    (
        "⋯ 第 {}–{} 行相同（{} 行），点击展开",
        "⋯ rows {}–{} are identical ({} rows), click to expand",
    ),
    (
        "⋯ 第 {}–{} 行有差异（{} 行），点击展开",
        "⋯ rows {}–{} differ ({} rows), click to expand",
    ),
    (
        "▴ 收起下面这 {} 行相同（第 {}–{} 行）",
        "▴ collapse the {} identical rows below (rows {}–{})",
    ),
    (
        "▴ 收起下面这 {} 行有差异（第 {}–{} 行）",
        "▴ collapse the {} differing rows below (rows {}–{})",
    ),
    (
        "▾ 再展开 {} 行（还剩 {} 行）",
        "▾ expand {} more rows ({} left)",
    ),
    ("0x{:08X} 起的 {} 行", "{} rows starting at 0x{:08X}"),
    (
        "按当前表格规则，{}侧没有要改的格子",
        "Under the current table rules, no cells need changing on the {} side",
    ),
    (
        "按当前表格规则，{}侧没有要改的行",
        "Under the current table rules, no rows need changing on the {} side",
    ),
    (
        "按结构对齐，{}侧没有要改的地方",
        "With structure alignment, nothing needs changing on the {} side",
    ),
    (
        "按下「{}」的新键位；Backspace 恢复默认，Esc 取消",
        "Press the new key for '{}'; Backspace restores the default, Esc cancels",
    ),
    ("把{}这份复制到这里", "Copy the {} copy here"),
    (
        "把{}这份删到回收站",
        "Delete the {} copy to the recycle bin",
    ),
    ("把{}这份移动到这里", "Move the {} copy here"),
    ("把这一段写到{}侧", "Write this block to the {} side"),
    ("保存 {} 到 {}", "Save {} to {}"),
    ("保存到归档（{}）", "Save into the archive ({})"),
    ("保存失败：{}", "Save failed: {}"),
    ("保存行编辑（{} {} 行）", "Save the row edit ({} {} rows)"),
    (
        "比较规则：{} —— {}；按新规则重新扫描",
        "Compare rule: {} — {}; re-scanning with the new rule",
    ),
    (
        "编辑第 {} 行（{}）· Enter 确认 · Ctrl+Enter 下方插行 · Ctrl+Shift+K 删行 · Ctrl+S 保存",
        "Editing row {} ({}) · Enter confirms · Ctrl+Enter inserts a row below · Ctrl+Shift+K deletes a row · Ctrl+S saves",
    ),
    (
        "表格对齐：按第 {} 列主键配对{}{}",
        "Table alignment: pairing rows by key column {}{}{}",
    ),
    (
        "表格对齐：按第 {} 列主键配对{}{}{}",
        "Table alignment: pairing rows by key column {}{}{}{}",
    ),
    ("，忽略 {} 列", ", {} columns ignored"),
    (" · 忽略 {} 列", " · {} columns ignored"),
    ("忽略行 {}", "Ignore lines {}"),
    (
        "忽略 {} 条行规则：命中的行整行不参与比较",
        "Ignoring {} line rules: a matching line never counts as a change",
    ),
    ("行规则认不出来：{}", "Line rule not understood: {}"),
    ("正文字号 {} px", "Text size {} px"),
    (
        "这一侧没有要保存的修改，{}还有改动：点那一栏再按 Ctrl+S",
        "Nothing to save on this side; {} still has edits — click that column, then press Ctrl+S",
    ),
    ("，按 {} 位小数判等", ", equal at {} decimals"),
    (" · {} 位小数判等", " · equal at {} decimals"),
    (
        "表格对齐：按第 {} 列主键配对{}",
        "Table alignment: pairing rows by key column {}{}",
    ),
    ("操作失败：{}", "Operation failed: {}"),
    (
        "查找「{}」：这份文件里没有匹配",
        "Find '{}': no matches in this file",
    ),
    (
        "查找「{}」：这张表里没有匹配的单元格",
        "Find '{}': no matching cells in this table",
    ),
    (
        "查找「{}」· 第 {}/{} 个匹配 · 第 {} 行第 {} 列",
        "Find '{}' · match {}/{} · row {}, column {}",
    ),
    (
        "查找「{}」· 第 {}/{} 个匹配 · 第 {} 行",
        "Find '{}' · match {}/{} · row {}",
    ),
    (
        "查找「{}」· 第 {}/{} 个匹配 · 这一行现在不在视图里（切回「全部」或展开折叠段再看）",
        "Find '{}' · match {}/{} · that row isn't in view right now (switch back to All or expand the collapsed block)",
    ),
    ("差异列表 {} 处", "Difference list: {} blocks"),
    (
        "次要差异重新标出来：{} 行只差空白 / 大小写 · {}",
        "Minor differences marked again: {} rows differ only in whitespace / case · {}",
    ),
    ("从 {} 取出 {} 项", "Extract {} items from {}"),
    ("从归档取出（{} 项）", "Extract from the archive ({} items)"),
    ("从归档删除（{} 项）", "Delete from the archive ({} items)"),
    (
        "当前筛选（{}）下没有行：两侧共左 {} 项 / 右 {} 项，切到「全部」可以看到它们",
        "No rows under the current filter ({}): the two sides hold {} left / {} right items; switch to All to see them",
    ),
    (
        "当前筛选（{}）下没有行",
        "No rows under the current filter ({})",
    ),
    ("显示全部行", "Show all lines"),
    ("丢掉", "Discard"),
    ("（下次启动可接着传）", " (resume on next launch)"),
    ("搬运", "Transfer"),
    (
        "上次的搬运没法接着传（目录不见了）",
        "The last transfer cannot continue: its folders are gone",
    ),
    ("第 {} 格", "Cell {}"),
    ("第 {}–{} 栏 / 共 {} 栏", "Columns {}–{} of {}"),
    ("第 {} 栏 / 共 {} 栏", "Column {} of {}"),
    ("第 {} 列", "Column {}"),
    (
        "第 {} 行 · Shift+↑↓ 拉选区 · F7 跳到下一处差异",
        "Row {} · Shift+↑↓ selects a range · F7 jumps to the next difference",
    ),
    (
        "第 {} 行第 {} 列 · Ctrl+C 复制",
        "Row {}, column {} · Ctrl+C copies",
    ),
    ("第 {} 行第 {} 列", "Row {}, column {}"),
    (
        "第 {} 行已改（未保存 {} 行）· Ctrl+S 写回",
        "Row {} edited ({} rows unsaved) · Ctrl+S writes back",
    ),
    ("第 {} 行整行 · Ctrl+C 复制", "Whole row {} · Ctrl+C copies"),
    ("第 {} 行", "Row {}"),
    ("会话名改成「{}」", "Session name is now \"{}\""),
    ("已补上 {} 条忽略规则", "Added {} ignore rule(s)"),
    (
        "已清掉上次没做完的{}账本",
        "Discarded the unfinished {} journal",
    ),
    ("继续上次的{}（剩 {} 项）", "Resume last {} ({} left)"),
    ("第 {} 张", "Sheet {}"),
    ("第 {}–{} 行", "Rows {}–{}"),
    (
        "第 {}/{} 处差异 · 第 {} 行 · {}",
        "Difference {}/{} · row {} · {}",
    ),
    (
        "第 {}/{} 处差异 · 第 {} 行{}{}",
        "Difference {}/{} · row {}{}{}",
    ),
    ("第 {}/{} 处差异 · 第 {} 行", "Difference {}/{} · row {}"),
    ("第 {}/{} 个（按单元格）", "{} of {} (by cell)"),
    ("第 {}/{} 个匹配", "Match {} of {}"),
    ("读不了 {}：{}", "Can't read {}: {}"),
    ("读不了{}侧：{}", "Can't read the {} side: {}"),
    ("读取 {} …", "Loading {} …"),
    ("对齐 {} ⟳", "Aligning {} ⟳"),
    ("对齐算法：{}", "Alignment algorithm: {}"),
    ("复核失败：{}", "Re-check failed: {}"),
    ("复制 {} 条路径", "Copied {} paths"),
    ("复制失败：{}", "Copy failed: {}"),
    ("改 {}侧 {}{}", "Change {} side {}{}"),
    (
        "改选{}第 {} 行，另一侧选一行按 Ctrl+M",
        "Select row {} on the {} instead, and a row on the other side, then press Ctrl+M",
    ),
    ("工作表 {}/{}：{}", "Sheet {}/{}: {}"),
    ("归档 {}", "Archive {}"),
    // 资源管理器右键菜单的两项：「选择为比较」+「与 <左侧名字> 比较」。
    ("选择为比较", "Select for compare"),
    ("与左侧项比较", "Compare with the left item"),
    ("与 {} 比较", "Compare with {}"),
    ("归档可写 · {}", "Archive is writable · {}"),
    ("归档内改名 {} → {}", "Rename inside the archive {} → {}"),
    ("归档内新建 {}", "Create inside the archive {}"),
    ("规则：{} ▾", "Rule: {} ▾"),
    (
        "还没有左侧比较项：先对 {} 点「{}」",
        "Nothing on the left yet: click '{}' on {} first",
    ),
    (
        "横滚 {:.0} / {:.0} px · 拖表头列边界调列宽",
        "Scroll {:.0} / {:.0} px · drag a header edge to resize columns",
    ),
    (
        "后台扫描 / 二进制校验：{} 项…",
        "Background scan / binary check: {} items…",
    ),
    (
        "后台扫描 / 按格式比对内容：{} 项…",
        "Background scan / format-aware compare: {} items…",
    ),
    (
        "后台扫描 / CRC 校验：{} 项…",
        "Background scan / CRC check: {} items…",
    ),
    (
        "后台扫描 / SHA-256 校验：{} 项…",
        "Background scan / SHA-256 check: {} items…",
    ),
    ("后台扫描：{} 项…", "Background scan: {} items…"),
    ("回收站：完成 {} 项；{}", "Recycle bin: {} items done; {}"),
    ("会话「{}」已更新", "Session '{}' updated"),
    ("焦点：{}侧{}", "Focus: {} side{}"),
    (
        "已选定{}：Ctrl+S 只保存这一侧",
        "{} selected: Ctrl+S saves this side only",
    ),
    (
        "结构视图：{} · Ctrl+D 切回全部 · Ctrl+E 折叠层",
        "Structure view: {} · Ctrl+D back to all · Ctrl+E collapses a level",
    ),
    (
        "结构视图：{} · Ctrl+E 继续循环 · Ctrl+D 只看差异",
        "Structure view: {} · Ctrl+E keeps cycling · Ctrl+D differences only",
    ),
    (
        "两张图尺寸不同（{}×{} vs {}×{}），没法逐像素比",
        "The images differ in size ({}×{} vs {}×{}), so they can't be compared pixel by pixel",
    ),
    (
        "列表已到 {} 行显示上限，更深的内容没有铺进来（收起一些目录再展开别处即可）",
        "The list hit its {} row display limit, so deeper content isn't laid out (collapse some folders and expand elsewhere)",
    ),
    (
        "列映射「{}」认不出来（写法：左列:右列，逗号分隔，1 起），先按自动对齐",
        "Can't read the column mapping '{}' (write left:right pairs, comma separated, 1-based); using automatic alignment for now",
    ),
    ("默认比较规则：{} —— {}", "Default compare rule: {} — {}"),
    (
        "排除这 {} 项（加入过滤）",
        "Exclude these {} items (add to the filter)",
    ),
    ("批量{} {} 项", "Bulk {}: {} items"),
    (
        "批量{}完成 {} 项，失败 {} 项：{}",
        "Bulk {} finished {} items, {} failed: {}",
    ),
    (
        "批量{}完成 {} 项（Ctrl+Z 逐条撤销）",
        "Bulk {} finished {} items (Ctrl+Z undoes them one by one)",
    ),
    (
        "其中 {} 处差异 · Ctrl+R / Ctrl+L 只写这几段",
        "{} of them are differences · Ctrl+R / Ctrl+L writes only those blocks",
    ),
    ("切到 {}", "Switched to {}"),
    ("确认写入 {} 处 →{}", "Confirm writing {} places →{}"),
    ("热力图失败：{}", "Heat map failed: {}"),
    (
        "热力图已生成：{} 个像素不同",
        "Heat map ready: {} pixels differ",
    ),
    ("扫描失败：{}", "Scan failed: {}"),
    ("删除 {}（{} 项）", "Delete {} ({} items)"),
    ("删除{}这份（可撤销）", "Delete the {} copy (undoable)"),
    ("删除归档内 {} 项", "Delete {} items inside the archive"),
    ("删掉{}这一行", "Delete this row on the {}"),
    ("删掉了{}侧第 {}–{} 行", "Deleted rows {}–{} on the {} side"),
    ("删掉了{}侧第 {} 行", "Deleted row {} on the {} side"),
    ("上下文 {} ⟳", "Context {} ⟳"),
    ("使两侧相同 →{}", "Make both sides identical →{}"),
    (
        "使两侧相同：{} → {}（{} 段）",
        "Make both sides identical: {} → {} ({} blocks)",
    ),
    (
        "使两侧相同（表格）：{} → {}（{} 行）",
        "Make both sides identical (table): {} → {} ({} rows)",
    ),
    (
        "使两侧相同（表格逐格）：{} → {}（{} 格）",
        "Make both sides identical (cell by cell): {} → {} ({} cells)",
    ),
    (
        "使两侧相同（结构）：{} → {}（{} 处）",
        "Make both sides identical (structure): {} → {} ({} places)",
    ),
    ("收起全部 {} 段", "Collapse all {} blocks"),
    (
        "首层已就绪（左 {} 项，右 {} 项），后台继续…",
        "First level ready ({} left, {} right), continuing in the background…",
    ),
    ("书签 {}/{} · {}第 {} 行", "Bookmark {}/{} · {} row {}"),
    (
        "书签第 {} 行被折叠或筛掉了，先展开再看",
        "Bookmark row {} is collapsed or filtered out; expand it first",
    ),
    (
        "书签第 {} 行现在不在差异里，可能文件改过了",
        "Bookmark row {} isn't a difference any more; the file may have changed",
    ),
    (
        "替换：{} 栏这些命中行里没有可换的文字（换一侧或先选中那一栏）",
        "Replace: no replaceable text in the hits on the {} side (switch sides or select that side first)",
    ),
    ("跳到 {} · {}", "Jump to {} · {}"),
    (
        "跳到第 {} 行第 {} 列差异",
        "Jumped to the difference at row {}, column {}",
    ),
    ("同步失败：{}", "Sync failed: {}"),
    ("同步失败（第 {} {}）：{}", "Sync failed (row {} {}): {}"),
    ("拖列宽：第 {} 列", "Resize: column {}"),
    ("未保存 {} 行", "{} rows unsaved"),
    (
        "未知的 FCMP_DEBUG_ARCHIVE：{}",
        "Unknown FCMP_DEBUG_ARCHIVE: {}",
    ),
    (
        "无法备份归档，未写入：{}",
        "Can't back up the archive, nothing written: {}",
    ),
    ("无法读取：{}", "Can't read: {}"),
    (
        "先用上次的扫描清单（左 {} 项 / 右 {} 项），后台核对中…",
        "Using the previous scan list ({} left / {} right), checking in the background…",
    ),
    ("写回成员 {}", "Write back member {}"),
    ("写入 {}（{} 项）", "Write {} ({} items)"),
    ("写入归档（{} 项）", "Write into the archive ({} items)"),
    ("新建 {}（{}）", "Created {} ({})"),
    ("新建文件夹（在 {} 下）", "New folder (under {})"),
    ("选到 {}", "Selected {}"),
    (
        "选区 {} 行 × {} 列 · Ctrl+C 复制成 TSV",
        "Selection {} rows × {} columns · Ctrl+C copies as TSV",
    ),
    (
        "选区应用：{} → {}（{} 段）",
        "Apply to selection: {} → {} ({} blocks)",
    ),
    (
        "已把 {} {}写成{}{}（Ctrl+Z 可整体撤销）",
        "Wrote {} {} into {}{} (Ctrl+Z undoes the whole thing)",
    ),
    (
        "已把 {} {}改成{}{} · 未保存，Ctrl+S 才写盘（Ctrl+Z 可撤回）",
        "Changed {} {} on the {} side{} · not saved yet, Ctrl+S writes it (Ctrl+Z takes it back)",
    ),
    (
        "{}（{} 行）· 未保存，Ctrl+S 才写盘",
        "{} ({} lines) · not saved yet, Ctrl+S writes it",
    ),
    (
        "{} · {} · 未保存，Ctrl+S 才写盘（Ctrl+Z 可撤回）",
        "{} · {} · not saved yet, Ctrl+S writes it (Ctrl+Z takes it back)",
    ),
    (
        "{} · 未保存，Ctrl+S 才写盘（Ctrl+Z 可撤回）",
        "{} · not saved yet, Ctrl+S writes it (Ctrl+Z takes it back)",
    ),
    (
        "{}：写出来的内容跟原来一样，没有改",
        "{}: the result is identical, nothing changed",
    ),
    ("{} 1 格", "{} 1 cell"),
    ("保存表格改动（{}）", "Save cell edits ({})"),
    ("未保存 {}", "Unsaved {}"),
    (
        "{}：这一侧这一段已经一样，没有改",
        "{}: this side already matches here, nothing changed",
    ),
    (
        "这一侧这些{}已经一样，没有要改的",
        "These {} already match on this side, nothing to change",
    ),
    (
        "再点一次确认：把{}改成与{}一致（{} 处差异 · 1 个文件 · 约 {}{}；只改内存，可 Ctrl+Z 撤离）",
        "Click again to confirm: make {} match {} ({} differences · 1 file · about {}{}; memory only, Ctrl+Z takes it back)",
    ),
    (
        "；另有 {} 处未保存的改动会一起叠进去",
        "; {} unsaved changes will be stacked in as well",
    ),
    (
        "已撤销一步，还剩 {} 处未保存的改动",
        "Undid one step; {} unsaved changes left",
    ),
    (
        "已撤销{}侧一步（这一侧还剩 {} 处未保存）",
        "Undid one step on the {} side ({} unsaved left on this side)",
    ),
    // 更新源的看门狗：一条源超时不再拖死整条链路。
    ("{} 秒没有响应", "no response in {}s"),
    (
        "已撤销{}侧一步：这一侧没有未保存的改动了",
        "Undid one step on the {} side: no unsaved changes left there",
    ),
    (
        "已撤销{}侧一格改动（这一侧还有 {} 处未保存）",
        "Undid one cell edit on the {} side ({} unsaved left there)",
    ),
    (
        "已撤销{}侧一格改动：这一侧没有未保存的改动了",
        "Undid one cell edit on the {} side: no unsaved changes left there",
    ),
    (
        "已重做{}侧一步 · 未保存，Ctrl+S 才写盘",
        "Redid one step on the {} side · unsaved, Ctrl+S writes it out",
    ),
    (
        "已重做{}侧一格改动 · 未保存，Ctrl+S 才写盘",
        "Redid one cell edit on the {} side · unsaved, Ctrl+S writes it out",
    ),
    ("● 未保存 {}", "● Unsaved {}"),
    ("（未保存的演示改动）", "(demo unsaved change)"),
    ("{} 处", "{} places"),
    ("{} · {}", "{} · {}"),
    (
        "已把 {} 放到{}：另一侧还没有路径，再拖一个过来",
        "Put {} on the {}; the other side has no path yet, drag another one over",
    ),
    (
        "已把 {} 记为左侧，再给一个路径就开始比较",
        "{} is now the left side; give one more path to start comparing",
    ),
    (
        "已把 {} 记为左侧：去{}里对另一项点「{}」",
        "{} is now the left side: click '{}' on another item inside {}",
    ),
    ("已把 {} 项移入回收站", "Moved {} items to the recycle bin"),
    (
        "已保存：{} · 原文备份在 %TEMP%\\fcmp-undo",
        "Saved: {} · the original is backed up in %TEMP%\\fcmp-undo",
    ),
    ("已保存（{}）", "Saved ({})"),
    ("已保存（{} {} 行）", "Saved ({} {} rows)"),
    ("已保存（{} 1 格）", "Saved ({} 1 cell)"),
    ("保存到归档（{} {} 行）", "Saved into archive ({} {} rows)"),
    ("已保存会话「{}」", "Saved session '{}'"),
    ("已处理 {}/{} 处 · 剩 {}", "Reviewed {}/{} blocks · {} left"),
    ("已从{}菜单移除", "Removed from the {} menu"),
    ("{}菜单", "{} menu"),
    (
        "已对齐：左侧第 {} 行 ↔ 右侧第 {} 行（继续 Ctrl+M 可再钉，Esc 取消暂存）",
        "Aligned: left row {} ↔ right row {} (Ctrl+M pins more, Esc clears pending)",
    ),
    (
        "已复制 {} 行 × {} 列（{} 侧，制表符分隔）",
        "Copied {} rows × {} columns ({} side, tab separated)",
    ),
    ("已复制{} {} 条路径", "Copied {} paths on the {}"),
    (
        "已复制路径 {}（{} 行在{}已不存在）",
        "Copied path {} ({} rows no longer exist in the {})",
    ),
    ("已复制路径 {}", "Copied path {}"),
    (
        "已忽略次要差异：{} 行只差空白 / 大小写，按相同处理 · {}",
        "Ignoring minor differences: {} rows differ only in whitespace / case, treated as equal · {}",
    ),
    (
        "已加进右键菜单：先对一项点「{}」，再对另一项点「{}」",
        "Added to the right-click menu: click '{}' on one item, then '{}' on another",
    ),
    (
        "已加书签：第 {} 行（F8 下一个 · Shift+F8 上一个）",
        "Bookmarked: row {} (F8 for next · Shift+F8 for previous)",
    ),
    (
        "已排除 {} 项（过滤框里多了 {} 条规则，点开过滤框删掉即恢复）",
        "Excluded {} items ({} rules added to the filter; open the filter and delete them to restore)",
    ),
    (
        "已取消{}：做完 {} 项，剩下的 {} 项没动（做过的可 Ctrl+Z 撤销）",
        "{} cancelled: {} items done, the remaining {} untouched (Ctrl+Z undoes what ran)",
    ),
    ("已去掉第 {} 行的书签", "Removed the bookmark on row {}"),
    (
        "已扫到 {} 行，继续往深走…",
        "Scanned {} rows so far, going deeper…",
    ),
    ("已删除会话「{}」", "Deleted session '{}'"),
    (
        "已替换 {} 处（{} 行，未保存 {} 行）· Ctrl+S 写回",
        "Replaced {} occurrences ({} rows, {} rows unsaved) · Ctrl+S writes back",
    ),
    (
        "已选 {} 项 · 操作条上的复制 / 移动 / 删除对全部生效",
        "{} items selected · copy / move / delete on the action bar apply to all",
    ),
    ("已选 {} 个文件", "{} files selected"),
    ("已选 {} 项", "{} items selected"),
    (
        "已选 {} 项（左 {} / 右 {}）",
        "{} items selected (left {} / right {})",
    ),
    (
        "已选 {} 项（左 {} / 右 {}）· 复制 / 移动 / 删除只对{}生效",
        "{} items selected (left {} / right {}) · copy / move / delete apply to the {} side",
    ),
    (
        "已选 {} 行 · {} · Esc 取消选区",
        "{} rows selected · {} · Esc clears the selection",
    ),
    (
        "已选{}第 {} 行，去另一侧选一行按 Ctrl+M 对齐",
        "Selected row {} on the {}; select a row on the other side and press Ctrl+M to align",
    ),
    (
        "已选为左侧：{} · 再按空格选右侧，或右键「与此比较」",
        "Chosen as the left side: {} · press space to pick the right side, or right-click 'Compare with this'",
    ),
    (
        "已选为左侧：{}；再右键另一行「与此比较」",
        "Chosen as the left side: {}; now right-click another row and pick 'Compare with this'",
    ),
    ("已在资源管理器中定位 {}", "Revealed {} in the file manager"),
    (
        "已暂停 · 队列还有 {} 件，点「继续」接着做",
        "Paused · {} items left in the queue, click Resume to continue",
    ),
    (
        "已暂停 · 队列还有 {} 件",
        "Paused · {} items left in the queue",
    ),
    (
        "已暂停 · 还有 {} 项，点「继续」接着做",
        "Paused · {} items left, click Resume to continue",
    ),
    (
        "已暂停：当前这件做完就停，队列还剩 {} 件",
        "Paused: stopping after the current item, {} left in the queue",
    ),
    (
        "已展开前 {} 个目录（超过 400 个的部分不自动展开）",
        "Expanded the first {} folders (beyond 400 aren't expanded automatically)",
    ),
    ("已展开{}", "Expanded {}"),
    ("预览失败：{}", "Preview failed: {}"),
    ("预览 {}", "Preview {}"),
    (
        "在{}侧第 {} 行下方插了一行",
        "Inserted a row below row {} on the {} side",
    ),
    ("在{}这里新建文件夹…", "New folder here in {}…"),
    ("在{}这一行下方插一行", "Insert a row below this row in {}"),
    ("展开 {} 个目录", "Expanded {} folders"),
    ("折叠 {} 个目录", "Collapsed {} folders"),
    (
        "这处差异被当前筛选（{}）挡住了，改回「全部」再看",
        "This difference is hidden by the current filter ({}); switch back to All to see it",
    ),
    (
        "这一侧这些{}已经一样，没有要写的",
        "These {} already match on this side, nothing to write",
    ),
    ("正在{}…", "{} in progress…"),
    (
        "正在按「{}」规则复核 {} …",
        "Re-checking {} by the “{}” rule …",
    ),
    (
        "{}：按「{}」规则内容相同（这一行不再算差异）",
        "{}: identical under the “{}” rule (this row no longer counts as a difference)",
    ),
    (
        "{}：按「{}」规则确实不同",
        "{}: really different under the “{}” rule",
    ),
    (
        "{} 复核不了：读盘出错，这一对保留原结论",
        "{} cannot be re-checked: read error, this pair keeps its earlier verdict",
    ),
    (
        "正在取消{}…（手上这一项做完就停，剩下的 {} 项不动，不会留半成品）",
        "Cancelling {}… (stops after the current item, the remaining {} stay untouched, nothing half-written)",
    ),
    ("正在新建 {} …", "Creating {} …"),
    ("正在重命名 {} → {} …", "Renaming {} → {} …"),
    ("只显示前 {} 行", "Showing the first {} rows only"),
    ("重命名 {}（{}）", "Renamed {} ({})"),
    ("重命名 {} → {} …", "Renaming {} → {} …"),
    ("重命名{}这份…", "Rename the {} copy…"),
    ("主键 {} · 容差 {}{}", "Key {} · tolerance {}{}"),
    ("主键 {} · 容差 {}{}{}{}", "Key {} · tolerance {}{}{}{}"),
    ("自动（{}）", "Auto ({})"),
    ("左 {} / 右 {}", "Left {} / right {}"),
    (
        "左 {} 项 / 右 {} 项，{} 毫秒 · 相同 {}，不同 {}，仅左 {}，仅右 {}{}{}",
        "{} left / {} right items in {} ms · {} same, {} different, {} left only, {} right only{}{}",
    ),
    (
        "，待确认 {} 项（按规则读过内容才定稿）",
        ", {} awaiting content check (settled once read by the rules)",
    ),
    (
        "FCMP_DEBUG_STRUCT 认不出「{}」",
        "FCMP_DEBUG_STRUCT can't read '{}'",
    ),
    (
        "再点一次确认：把{}侧按{}侧原文改写 {} 处（1 个文件 · 约 {}{}；只替换那几段字节，键顺序 / 缩进 / 换行都不动；Ctrl+Z 可整体撤销）",
        "Click again to confirm: rewrite {} places on the {} side from the {} side's source (1 file · about {}{}; only those bytes change, key order / indentation / line endings stay; Ctrl+Z undoes it all)",
    ),
    (
        "再点一次确认：把{}侧按{}侧原文改写 {} 行（1 个文件 · 约 {}{}；列数 / 分隔符不同时{}侧会跟{}侧一致；Ctrl+Z 可整体撤销{}）",
        "Click again to confirm: rewrite {} rows on the {} side from the {} side's source (1 file · about {}{}; if columns / delimiters differ the {} side follows the {} side; Ctrl+Z undoes it all{})",
    ),
    (
        "再点一次确认：把{}侧按{}侧逐格改写 {} 格（公式 / 数字格式一起搬；1 个文件 · 约 {}{}；别的格、样式表、合并区都不动；Ctrl+Z 可整体撤销{}）",
        "Click again to confirm: rewrite {} cells on the {} side from the {} side (formulas / number formats come too; 1 file · about {}{}; other cells, styles and merged areas stay; Ctrl+Z undoes it all{})",
    ),
    (
        "再点一次确认：把{}改成与{}一致（{} 处差异 · 1 个文件 · 约 {}{}；可用 Ctrl+Z 整体撤销）",
        "Click again to confirm: make {} match {}({} differences · 1 file · about {}{}; Ctrl+Z undoes it all)",
    ),
    (
        "左 {} 项 / 右 {} 项，{} 毫秒 · 相同 {}，不同 {}，仅左 {}，仅右 {}{}",
        "{} left / {} right items in {} ms · {} same, {} different, {} left only, {} right only{}",
    ),
    ("左 {}", "Left {}"),
    ("右 {}", "Right {}"),
    ("重命名 {}", "Renamed {}"),
    // ── 文件视图 / 会话 / 右键菜单（`model.rs`、`fileview.rs`、`store.rs`、`shellmenu.rs`）──
    ("有", "yes"),
    ("无", "no"),
    ("完全相同", "identical"),
    ("存在差异", "differs"),
    ("数值必须完全相等", "Numbers must match exactly"),
    ("（Ctrl+G 看原文）", "(Ctrl+G for the source)"),
    ("未命名会话", "Untitled session"),
    ("今天", "Today"),
    ("昨天", "Yesterday"),
    ("表格", "Table"),
    ("图片", "Image"),
    ("二进制", "Binary"),
    ("归档内文本", "Text in archive"),
    ("Word 文档", "Word document"),
    ("缺失", "missing"),
    ("文本（大文件）", "Text (large file)"),
    ("资源管理器右键", "Explorer context menu"),
    ("访达右键", "Finder context menu"),
    ("文件管理器右键", "File manager context menu"),
    ("二进制或不可读", "Binary or unreadable"),
    (
        "表格读取失败（不是 UTF-8 文本，或工作簿读不出来）",
        "Table read failed (not UTF-8 text, or the workbook can't be read)",
    ),
    (
        "两侧都读不到这个文件",
        "This file can't be read on either side",
    ),
    ("两侧都没有这个文件", "This file is missing on both sides"),
    (
        "归档里的 Word 暂不支持结构视图",
        "Word inside archives isn't supported in the structure view yet",
    ),
    (
        "{}左 {} 行 / 右 {} 行 · 相同 {}，左删 {}，右增 {}",
        "{}left {} / right {} lines · {} same, {} removed, {} added",
    ),
    (
        "左 {} 行 / 右 {} 行 · 相同 {}，左删 {}，右增 {}",
        "Left {} / right {} lines · {} same, {} removed, {} added",
    ),
    (
        "左 {} 行 / 右 {} 行 · 相同 {}，左删 {}，右增 {}，次要 {}",
        "Left {} / right {} lines · {} same, {} removed, {} added, {} minor",
    ),
    (
        "{}左 {} 行 / 右 {} 行 · 相同 {}，左删 {}，右增 {}（已忽略 {} 行次要差异）",
        "{}left {} / right {} lines · {} same, {} removed, {} added ({} minor lines ignored)",
    ),
    (
        "{}左 {} 行 / 右 {} 行 · 相同 {}，左删 {}，右增 {}，次要 {}",
        "{}left {} / right {} lines · {} same, {} removed, {} added, {} minor",
    ),
    (
        "两侧都不是可读文本：左 {}，右 {}",
        "Neither side is readable text: left {}, right {}",
    ),
    (
        "右侧没有这个文件，以上是左侧全文（{} 行）",
        "This file is missing on the right; the whole left side is shown above ({} lines)",
    ),
    (
        "左侧没有这个文件，以上是右侧全文（{} 行）",
        "This file is missing on the left; the whole right side is shown above ({} lines)",
    ),
    ("仅左侧 · {} 行", "Left only · {} lines"),
    ("仅右侧 · {} 行", "Right only · {} lines"),
    (
        "末尾换行不同 · 左{} / 右{} · ",
        "Final newline differs · left {} / right {} · ",
    ),
    (
        "末尾换行不同：左侧{}、右侧{} —— 每行内容一样，只差文件最后一个换行符",
        "Final newline differs: left {}, right {} — every line matches, only the file's very last newline differs",
    ),
    (
        "文件较大，只对比前 {} 行（左 {} 行 / 右 {} 行）",
        "Large file: only the first {} lines are compared ({} left / {} right lines)",
    ),
    (
        "差异过长，只显示前 {} 行",
        "The difference is long: only the first {} lines are shown",
    ),
    ("{} 行以内 · ", "first {} lines · "),
    (
        "文件较大，界面只对比开头 {} 行；整份比较请用 fcmp 命令行或 --mapped",
        "Large file: the UI compares only the first {} lines; use the fcmp command line or --mapped for the whole file",
    ),
    ("{} 字节", "{} bytes"),
    ("工作表「{}」 · ", "Sheet '{}' · "),
    (
        "工作表第 {} 张 {} ↔ {} · ",
        "Sheet {} of the workbook {} ↔ {} · ",
    ),
    (
        "右表没有「{}」，按第 {} 张 {} 比 · ",
        "The right workbook has no '{}'; comparing as sheet {} {} · ",
    ),
    (
        "按主键第 {} 列对齐 · 相同 {} / 不同 {} / 仅左 {} / 仅右 {}",
        "aligned by key column {} · {} same / {} different / {} left only / {} right only",
    ),
    (
        "相同 {} / 不同 {} / 仅左 {} / 仅右 {}",
        "{} same / {} different / {} left only / {} right only",
    ),
    ("（{} 行顺序不同）", "({} lines out of order)"),
    ("（{} 个键顺序不同）", "({} keys out of order)"),
    ("数值容差 {}", "Tolerance {}"),
    (
        "{} 个工作表 · 不同 {}，仅左 {}，仅右 {}，相同 {}{}",
        "{} sheets · {} different, {} left only, {} right only, {} same{}",
    ),
    ("（已截断）", "(truncated)"),
    ("{} 缺失", "{} missing"),
    ("{} 无法读取", "{} unreadable"),
    (
        "左 {} 字节 / 右 {} 字节 · {} · 差异 {} 字节 / {} 行",
        "{} left / {} right bytes · {} · {} bytes / {} lines differ",
    ),
    (" · 首处差异 0x{}", " · first difference at 0x{}"),
    ("读取失败：{}", "Read failed: {}"),
    ("表格读取失败：{}", "Table read failed: {}"),
    // ---- 版本与自动更新（UX-52）----
    (
        "选「CNB」先试 CNB，连不上再退回 GitHub；选「GitHub」反过来，两条互为兜底。",
        "Pick CNB to try CNB first and fall back to GitHub; pick GitHub for the reverse. Each backs up the other.",
    ),
    ("更新源：{}", "Update source: {0}"),
    ("当前版本 {}", "Version {0}"),
    ("已是最新（{}）", "Up to date ({0})"),
    ("已是最新版本 {}", "Up to date: {0}"),
    (
        "有新版本 {}（当前 {}）",
        "New version {0} available (current {1})",
    ),
    (
        "有新版本 {}：到主页点「下载并安装」",
        "New version {0} is available — click Download and install on Home",
    ),
    ("下载中 {}%", "Downloading {0}%"),
    ("更新中 {}%", "Updating {0}%"),
    ("检查更新失败：{}", "Update check failed: {0}"),
    ("更新失败：{}", "Update failed: {0}"),
    ("已更新到 {}，正在重启", "Updated to {0}, restarting"),
    ("已更新到 {}，正在重启…", "Updated to {0}, restarting…"),
    ("有新版本：{}", "New version: {0}"),
    // ---- 「关于」页的卡片（对齐 DbGlass 的选项窗）----
    ("更新源", "Update source"),
    ("GitHub 仓库", "GitHub repository"),
    ("版本 {}", "Version {0}"),
    ("更新日志", "Changelog"),
    ("更新日志已复制", "Changelog copied"),
    ("下载 {} / {}（{}%）", "Downloading {0} / {1} ({2}%)"),
    ("已下载 {}", "Downloaded {0}"),
    (
        "目录 / 文件 / 归档三路比较，只盯着不一样的地方",
        "Three-way compare for folders, files and archives — only the differences matter",
    ),
    // ---- 「关于」页更新卡的状态行：`trf` 走模板表，带变量的骨架都得登记 ----
    (
        "还没检查过；点「检查更新」看看有没有新版本",
        "Not checked yet — click Check for updates",
    ),
    (
        "有新版本 {} 可以安装",
        "New version {0} is available to install",
    ),
    ("正在下载新版本… {}%", "Downloading the new build… {0}%"),
    ("{} 已装好，正在重启", "{0} installed, restarting"),
    // ---- 目录 / 文件操作层：状态行、撤销重做标签、文件报错 ----
    (
        "已{} {} → {}（{} 个文件，{} 个目录）",
        "Copied {0} {1} → {2} ({3} files, {4} dirs)",
    ),
    (
        "已移动到对侧 {}（{} 个文件）",
        "Moved to the other side {} ({} files)",
    ),
    ("备份失败：{}", "Backup failed: {}"),
    ("已删除 {}（可撤销）", "Deleted {} (undoable)"),
    (
        "备份被覆盖的原件失败：{}",
        "Failed to back up the overwritten original: {}",
    ),
    (
        "已新建目录 {}（Ctrl+Z 撤销）",
        "Created folder {} (Ctrl+Z to undo)",
    ),
    ("重命名 {} → {}", "Rename {} → {}"),
    (
        "已重命名为 {}（Ctrl+Z 撤销）",
        "Renamed to {} (Ctrl+Z to undo)",
    ),
    (
        "已把 {} 移入回收站（去资源管理器可恢复）",
        "Moved {} to the recycle bin (restore from Explorer)",
    ),
    ("已撤销：{}（Ctrl+Y 可重做）", "Undone: {} (Ctrl+Y to redo)"),
    ("已重做：{}", "Redone: {}"),
    ("新建失败：{}", "Create failed: {}"),
    ("{} 和它的备份都不在了", "{} and its backup are both gone"),
    ("{} 的备份已经不在了", "The backup for {} is gone"),
    ("还原失败：{}", "Restore failed: {}"),
    ("{} 不在了", "{} is gone"),
    ("备份 {} 失败：{}", "Backing up {} failed: {}"),
    ("移动 {}", "Move {}"),
    ("删除 {}", "Delete {}"),
    ("新建 {}", "Create {}"),
    ("{} 打不开：{}", "Can't open {}: {}"),
    (
        "{} 是目录，不能按文件写回",
        "{} is a folder, can't write back as a file",
    ),
    (
        "{} 是只读文件，去掉只读属性再写",
        "{} is read-only; clear the read-only flag before writing",
    ),
    ("{} 不在了：{}", "{} is gone: {}"),
    (
        "{} 刚被设成只读，去掉只读属性再写",
        "{} was set to read-only; clear the flag before writing",
    ),
    (
        "{} 在比较期间被别的程序改过，重新比较一遍再写",
        "{} was changed by another program during comparison; compare again before writing",
    ),
    (
        "{} 现在没有写权限（只读或被系统保护），换个位置或改属性再写",
        "{} has no write permission (read-only or protected); pick another location or change the attributes",
    ),
    (
        "{} 现在写不进去（可能正被别的程序占用），关掉那个程序再试：{}",
        "{} can't be written now (it may be in use by another program); close that program and retry: {}",
    ),
    (
        "磁盘剩余空间不够：需要约 {}，只剩 {}（{}）",
        "Not enough disk space: needs about {}, only {} left ({})",
    ),
    (
        "写 {} 失败：{}（目标文件没有被改动）",
        "Writing {} failed: {} (the target file was left untouched)",
    ),
    (
        "写 {} 失败：{}，目标内容已变化——原文件备份在 %TEMP%\\fcmp-undo",
        "Writing {} failed: {}, the target changed — the original is backed up in %TEMP%\\fcmp-undo",
    ),
    ("不安全的相对路径：{}", "Unsafe relative path: {}"),
    ("非法名称：{}", "Invalid name: {}"),
    ("成员 {} 不在 {} 下面", "Member {} is not under {}"),
    ("{} 中找不到 {}", "{} not found in {}"),
    (
        "目录太大（超过 4000 个子目录），先打包成归档再比",
        "Folder too large (over 4000 subfolders); pack it into an archive first",
    ),
    (
        "{}：已取消，原归档未改动",
        "{}: cancelled, the archive was left unchanged",
    ),
    ("原文里找不到第 {} 行", "Line {} not found in the original"),
    ("不是文本文件：{}", "Not a text file: {}"),
    ("停在 {}（{}）", "Stuck at {} ({})"),
    ("停在 {}（GitHub API）", "Stuck at {} (GitHub API)"),
    (
        "清单源：{}；GitHub API：{}",
        "Manifest sources: {}; GitHub API: {}",
    ),
    ("所有源都装不上：{}", "All sources failed to install: {}"),
    ("写注册表失败：{}", "Failed to write registry: {}"),
];

#[cfg(test)]
mod tests {
    use super::{EN, EN_PATTERNS, exact};

    fn sources() -> [(&'static str, &'static str); 12] {
        [
            ("main.rs", include_str!("main.rs")),
            ("fileview.rs", include_str!("fileview.rs")),
            ("model.rs", include_str!("model.rs")),
            ("settings.rs", include_str!("settings.rs")),
            ("shellmenu.rs", include_str!("shellmenu.rs")),
            ("store.rs", include_str!("store.rs")),
            ("update.rs", include_str!("update.rs")),
            ("ops.rs", include_str!("ops.rs")),
            ("apply.rs", include_str!("apply.rs")),
            ("archive_ops.rs", include_str!("archive_ops.rs")),
            ("edit.rs", include_str!("edit.rs")),
            ("shellmenu/win.rs", include_str!("shellmenu/win.rs")),
        ]
    }

    /// 把 Rust 字符串字面量里的转义还原成运行时看到的样子。
    fn unescape(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len());
        let mut it = raw.chars();
        while let Some(c) = it.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        }
        out
    }

    /// 扫一份源码里所有 `tr("…")` / `trs("…")` 的字面量。
    fn ui_literals(src: &str) -> Vec<String> {
        let chars: Vec<char> = src.chars().collect();
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < chars.len() {
            let head: String = chars[i..(i + 5).min(chars.len())].iter().collect();
            let prev = i.checked_sub(1).map(|p| chars[p]);
            let boundary =
                prev.is_none() || !prev.unwrap().is_alphanumeric() && prev.unwrap() != '_';
            let start = if boundary && head.starts_with("trs(\"") {
                Some(i + 5)
            } else if boundary && head.starts_with("tr(\"") {
                Some(i + 4)
            } else {
                None
            };
            if let Some(mut j) = start {
                let mut raw = String::new();
                while j < chars.len() {
                    let c = chars[j];
                    if c == '\\' {
                        raw.push(c);
                        if j + 1 < chars.len() {
                            raw.push(chars[j + 1]);
                        }
                        j += 2;
                        continue;
                    }
                    if c == '"' {
                        break;
                    }
                    raw.push(c);
                    j += 1;
                }
                out.push(unescape(&raw));
                i = j;
            }
            i += 1;
        }
        out
    }

    /// 界面上的每条固定文案都要有英文，不然切到 English 会夹着中文。
    /// 新增漏翻的 `tr(...)` 会在这里红，不用靠肉眼。
    #[test]
    fn every_fixed_ui_string_has_english() {
        let mut missing: Vec<String> = Vec::new();
        for (_, src) in sources() {
            missing.extend(ui_literals(src).into_iter().filter(|s| {
                !s.trim().is_empty() && !s.trim_start().starts_with("//") && exact(s).is_none()
            }));
        }
        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "缺英文的界面文案 {} 条：{:?}",
            missing.len(),
            &missing[..missing.len().min(12)]
        );
    }

    #[test]
    fn no_duplicate_keys() {
        let mut seen = std::collections::HashSet::new();
        let mut dups: Vec<&str> = Vec::new();
        for (zh, _) in EN {
            if !seen.insert(*zh) {
                dups.push(zh);
            }
        }
        assert!(dups.is_empty(), "固定文案重复 key：{dups:?}");

        let mut seen = std::collections::HashSet::new();
        let mut dups: Vec<&str> = Vec::new();
        for (zh, _) in EN_PATTERNS {
            if !seen.insert(*zh) {
                dups.push(zh);
            }
        }
        assert!(dups.is_empty(), "模板重复 key：{dups:?}");
    }

    #[test]
    fn english_mode_keeps_unknown_strings_verbatim() {
        assert!(exact("这段中文故意不在词表里").is_none());
        assert_eq!(exact("保存"), Some("Save"));
    }

    /// 带变量的句子按骨架比：所有 `{…}` 都折成 `{}`。
    fn skeleton_of(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '{' {
                let mut closed = false;
                for next in chars.by_ref() {
                    if next == '}' {
                        closed = true;
                        break;
                    }
                }
                if closed {
                    out.push_str("{}");
                } else {
                    out.push('{');
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    /// `trf(format!(...))` 里的每张骨架都要有英文，不然英文模式下这类句子会掉回中文。
    #[test]
    fn every_templated_ui_string_has_english() {
        let head = "trf(format!(";
        let mut missing: Vec<String> = Vec::new();
        for (_, src) in sources() {
            let bytes = src.as_bytes();
            let mut cursor = 0usize;
            while let Some(offset) = src[cursor..].find(head) {
                let mut at = cursor + offset + head.len();
                while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                    at += 1;
                }
                if at < bytes.len() && bytes[at] == b'"' {
                    at += 1;
                    let mut literal = String::new();
                    while at < bytes.len() {
                        if bytes[at] == b'\\' && at + 1 < bytes.len() {
                            literal.push_str(&src[at..at + 2]);
                            at += 2;
                            continue;
                        }
                        if bytes[at] == b'"' {
                            break;
                        }
                        let ch = src[at..].chars().next().unwrap();
                        literal.push(ch);
                        at += ch.len_utf8();
                    }
                    let skeleton = skeleton_of(&unescape(&literal));
                    if !skeleton.trim().is_empty()
                        && !EN_PATTERNS
                            .iter()
                            .any(|(zh, _)| skeleton_of(zh) == skeleton)
                    {
                        missing.push(skeleton);
                    }
                }
                cursor = at.max(cursor + 1);
            }
        }
        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "缺英文的模板 {} 条：{:?}",
            missing.len(),
            &missing[..missing.len().min(12)]
        );
    }
}
