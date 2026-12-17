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
        "↑↓ 换行 · ←→ 走光标 · Enter 换行 · Ctrl+Enter / Esc 关闭 · 命中即排除（不支持 ! 取反）· 支持 size>1M、newer:7d、older:30d · 右键「排除」自动加一行",
        "↑↓ change line · ←→ move caret · Enter new line · Ctrl+Enter / Esc close · matches are excluded (no ! negation) · supports size>1M, newer:7d, older:30d · right-click Exclude appends a line",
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
        "两侧要同为文件，或同为目录 / 归档",
        "Both sides must both be files, or both be folders / archives",
    ),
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
    (
        "排除这个目录（加入过滤）",
        "Exclude this folder (add to the filter)",
    ),
    (
        "排除这个文件（加入过滤）",
        "Exclude this file (add to the filter)",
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
        "填写左右路径后按回车或点「比较」",
        "Fill in both paths, then press Enter or click Compare",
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
        "文件过滤（通配）· 一行一条规则",
        "File filter (wildcards) · one rule per line",
    ),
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
        "先比大小与时间，对不上才读内容 · 推荐",
        "Size and time first, content only when they differ · recommended",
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
        "只比大小与时间，不读盘 · 最快，可能误判",
        "Size and time only, no disk reads · fastest, can misjudge",
    ),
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
    (
        "逐字节比并缓存 CRC32 · 重扫不再读盘",
        "Byte-by-byte with a CRC32 cache · re-scans don't read the disk",
    ),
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
    ("run 刚检查过", "run was just checked"),
    (
        "SHA-256 逐文件 · 最稳，最慢",
        "SHA-256 per file · most reliable, slowest",
    ),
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
];

/// 带变量的中文句子 → 英文句子骨架（整句里 `{}` 是变量位，英文里用 `{0}`、`{1}`…）。
static EN_PATTERNS: &[(&str, &str)] = &[];

#[cfg(test)]
mod tests {
    use super::exact;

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

    /// 扫 `main.rs` 原文里所有 `tr("…")` / `trs("…")` 的字面量。
    fn ui_literals(src: &str) -> Vec<String> {
        let chars: Vec<char> = src.chars().collect();
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < chars.len() {
            let head: String = chars[i..(i + 5).min(chars.len())].iter().collect();
            let start = if head.starts_with("trs(\"") {
                Some(i + 5)
            } else if head.starts_with("tr(\"") {
                Some(i + 4)
            } else {
                None
            };
            match start {
                Some(mut j) => {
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
                None => {}
            }
            i += 1;
        }
        out
    }

    /// 界面上的每条固定文案都要有英文，不然切到 English 会夹着中文。
    /// 新增漏翻的 `tr(...)` 会在这里红，不用靠肉眼。
    #[test]
    fn every_fixed_ui_string_has_english() {
        let mut missing: Vec<String> = ui_literals(include_str!("main.rs"))
            .into_iter()
            .filter(|s| {
                !s.trim().is_empty() && !s.trim_start().starts_with("//") && exact(s).is_none()
            })
            .collect();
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
    fn english_mode_keeps_unknown_strings_verbatim() {
        assert!(exact("这段中文故意不在词表里").is_none());
        assert_eq!(exact("保存"), Some("Save"));
    }
}
