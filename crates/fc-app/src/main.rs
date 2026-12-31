//! `fcmp` on GPUI: one native window, no web view.
//!
//! The shell owns three things and nothing else:
//! - two path fields and the scan that runs behind them,
//! - a flattened tree of `fc-core` rows, expanded on click,
//! - a line view of the selected file pair.
//!
//! Scans and file reads run on GPUI's background executor, so typing and
//! scrolling stay responsive while a 100k-entry folder is being read. All the
//! actual comparison logic lives in `fc-core`, which the CLI uses too.

// 发布版是 Windows GUI 子系统：双击 FastCompare.exe 不再弹控制台黑框。
// debug 构建保留控制台，方便 `cargo run` 看 `debug_event` 等输出。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// ====================================================================
// ==== 1 模块 · 导入 · 常量与调色板 ====
// ====================================================================
mod apply;
mod archive_ops;
mod bookmarks;
mod crashlog;
mod dpi;
mod draft;
mod dropzone;
mod edit;
mod fileview;
mod highlight;
mod i18n;
mod icons;
mod instance;
mod model;
mod ops;
mod pattern;
mod settings;
mod shellmenu;
mod store;
mod theme;
mod transfer_journal;
mod update;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, FocusHandle, Focusable, FontWeight as Weight,
    KeyDownEvent, Keystroke, MouseButton, Pixels, ScrollDelta, ScrollEvent, ScrollStrategy,
    SharedString, Subscription, TitlebarOptions, UniformListScrollHandle, Window, WindowBounds,
    WindowControlArea, WindowOptions, div, img, list, px, size, uniform_list,
};
use highlight::{Lang, changed_mask, pieces};
use i18n::{tr, trf, trs};
use model::{LineKind, MAX_ROWS, SectionRow, TreeRow, Verdict, build_rows};
use shellmenu::{PICK_LEGEND, with_legend};

/// 界面里所有颜色都从这里出：暗色主题原样，明色主题把亮度翻过来（见 `theme`）。
fn rgb(hex: u32) -> gpui::Rgba {
    gpui::rgb(theme::color(hex))
}

/// 资源管理器里「与 X 比较」的那个 `X`：目录取目录名、文件取文件名。
/// 路径末尾的分隔符先去掉，免得 `D:\dev\RustGrid\` 变成空名字；
/// 整条路径取不出最后一段（比如根 `D:\`）就退回整条路径。
fn anchor_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rsplit(['\\', '/']).next() {
        Some(tail) if !tail.is_empty() => tail,
        _ => {
            if trimmed.is_empty() {
                path
            } else {
                trimmed
            }
        }
    }
}

use fc_core::align::Align;
use fc_core::dircmp::{self, DirSession};
use fc_core::dirdiff::{ContentMode, DirOptions};
use fc_core::preview::Preview;
use fileview::FileView;
use ops::Ops;

/// CRC 校验值缓存的位置：和 `session.json` 同一个目录。
fn crc_cache_path() -> std::path::PathBuf {
    store::app_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("crc-cache.json")
}

/// 目录扫描清单缓存的位置（几十万项的清单不进去，见 `ScanStore::MAX_ITEMS`）。
fn scan_cache_path() -> std::path::PathBuf {
    store::app_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("scan-cache.bin")
}

const BG: u32 = 0x14161a;
const PANEL: u32 = 0x1b1e24;
const FIELD: u32 = 0x22262e;
const FIELD_ACTIVE: u32 = 0x2d3340;
const BORDER: u32 = 0x2c313a;
const FG: u32 = 0xe6e8eb;
const DIM: u32 = 0x8b93a1;
const ACCENT: u32 = 0x3d7eff;
const SAME: u32 = 0x9aa3b2;
const DIFF: u32 = 0xe0a55c;
const LEFT_ONLY: u32 = 0xe06c75;
const RIGHT_ONLY: u32 = 0x8fc46a;
const MINOR: u32 = 0x6fa8dc;

/// 一次扫描最多索引多少个条目（默认 150 万，可用 `FCMP_SCAN_LIMIT` 调高）。
/// 分页引擎一次只在窗口里放一屏，这个数只决定「一整棵树能索引到多深」。
/// 设小了会出现「排在后面、其实没扫到的目录顶着差异」的假象。
const SCAN_LIMIT: usize = 1_500_000;

/// 每次扫描的条目上限。到顶之后只停文件、目录骨架照旧保留（不会再出现
/// 「扫着扫着某些目录就不见了」）；`FCMP_SCAN_LIMIT=500000` 可以调高。
///
/// 默认 150 万：这个量级下「名称 / 大小 / 时间」清单只占几百 MB 内存，但足够把
/// `D:\dev` 这种几十个项目、上百万文件的母目录一次扫完。上限设小了会出现更糟的
/// 假象——排在后面、还没读完的目录（AgentLoop、Gateway…）会一直顶着「差异」。
fn scan_limit() -> usize {
    std::env::var("FCMP_SCAN_LIMIT")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|n| *n >= 1_000)
        .unwrap_or(SCAN_LIMIT)
}

/// 分段显示时差异块前后保留的相同行数（默认值；工具栏可改，随会话存）。
const SECTION_CONTEXT: usize = 3;
/// 工具栏可选的上下文行数，点一下换下一个。
const CONTEXT_CHOICES: [usize; 4] = [3, 5, 10, 0];
/// 正文字号（px）默认值与可调范围：字母以 `.text_sm()` 的 14px 为基准，行高自动跟着字走。
const FONT_DEFAULT: f32 = 14.0;
const FONT_MIN: f32 = 9.0;
const FONT_MAX: f32 = 28.0;

/// 文本视图的跳转：折行以后行高不再一致，统一按「把这一行放到顶部 / 中部」表达。
trait LineListScroll {
    fn scroll_to_item(&self, ix: usize, strategy: ScrollStrategy);
}

impl LineListScroll for gpui::ListState {
    fn scroll_to_item(&self, ix: usize, strategy: ScrollStrategy) {
        self.scroll_to(gpui::ListOffset {
            item_ix: ix,
            offset_in_item: px(0.0),
        });
        if matches!(strategy, ScrollStrategy::Center) {
            let viewport = f32::from(self.viewport_bounds().size.height);
            self.scroll_by(px(-viewport * 0.35));
        }
    }
}
/// 大段相同行一次铺多少行，剩下的给一行「继续展开」。
const FOLD_STEP: usize = 200;
/// 目录表格的列宽：两侧半栏共用同一套数字，表头和数据行才对得上。
const COL_STATUS: f32 = 18.0;
const COL_TYPE: f32 = 28.0;
const COL_SIZE: f32 = 80.0;
const COL_TIME: f32 = 128.0;
const COL_EXT: f32 = 66.0;
const ROW_INDENT: f32 = 12.0;

/// 路径框不再定死像素宽：左右两组各占一半（r36），长路径按字符数从头部截断。
const PATH_FIELD_CHARS: usize = 56;

/// 图片视图的三种看法：并排、叠加、热力图。
// ====================================================================
// ==== 2 枚举与数据结构 ====
// ====================================================================
#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageMode {
    Side,
    Overlay,
    Heat,
}

impl ImageMode {
    fn label(self) -> &'static str {
        match self {
            ImageMode::Side => trs("并排"),
            ImageMode::Overlay => trs("叠加"),
            ImageMode::Heat => trs("热力图"),
        }
    }
}

/// 算好的热力图：落盘的 PNG 与一句摘要。
#[derive(Clone)]
struct HeatState {
    path: PathBuf,
    summary: String,
}

/// 主区域显示目录表还是文件差异。
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Dir,
    File,
}

/// 目录表的筛选：只看差异、只看某一侧等，对应工具栏上的筛选条。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    Diff,
    Only,
    LeftOnly,
    RightOnly,
    LeftNewer,
    RightNewer,
    Same,
}

impl Default for Filter {
    /// 新开的目录比较默认「仅差异」：这个工具是用来找不一样的，
    /// 一上来就把上千行「一样」铺满屏幕，真正要看的差异反而要往下翻。
    fn default() -> Self {
        Filter::Diff
    }
}

impl Filter {
    /// 下拉里的全部选项，顺序照 `fc.md`。
    const ALL: [Filter; 8] = [
        Filter::All,
        Filter::Diff,
        Filter::Only,
        Filter::LeftOnly,
        Filter::RightOnly,
        Filter::LeftNewer,
        Filter::RightNewer,
        Filter::Same,
    ];

    fn matches(self, row: &TreeRow, ignore_minor: bool) -> bool {
        let verdict = row.verdict;
        match self {
            Filter::All => true,
            // 「仅差异」= 没一样的都算差异：改过的是差异，一侧才有也是差异 ——
            // 只留「有差异」会把独有项藏起来，翻半天找不到少的那份文件。
            Filter::Diff => match verdict {
                Verdict::Same => false,
                Verdict::Minor => !ignore_minor,
                Verdict::Different | Verdict::LeftOnly | Verdict::RightOnly => true,
            },
            Filter::Only => matches!(verdict, Verdict::LeftOnly | Verdict::RightOnly),
            Filter::LeftOnly => verdict == Verdict::LeftOnly,
            Filter::RightOnly => verdict == Verdict::RightOnly,
            Filter::LeftNewer => match (row.left_mtime, row.right_mtime) {
                (Some(left), Some(right)) => left > right,
                _ => false,
            },
            Filter::RightNewer => match (row.left_mtime, row.right_mtime) {
                (Some(left), Some(right)) => right > left,
                _ => false,
            },
            // 「忽略次要差异」时，次要行在目录里也算相同：切到「仅相同」能看到它们。
            Filter::Same => verdict == Verdict::Same || (ignore_minor && verdict == Verdict::Minor),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Filter::All => trs("全部"),
            Filter::Diff => trs("仅差异"),
            Filter::Only => trs("仅独有"),
            Filter::LeftOnly => trs("仅左边独有"),
            Filter::RightOnly => trs("仅右边独有"),
            Filter::LeftNewer => trs("左边最新"),
            Filter::RightNewer => trs("右边最新"),
            Filter::Same => trs("仅相同"),
        }
    }
}

/// 目录表的排序列：点表头换列，再点同一列翻方向。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SortKey {
    Name,
    /// 类型 = 扩展名（原「扩展名」列，用户口径改叫「类型」）。
    Type,
    Size,
    Time,
}

impl SortKey {
    fn label(self) -> &'static str {
        match self {
            SortKey::Name => trs("名称"),
            SortKey::Type => trs("类型"),
            SortKey::Size => trs("大小"),
            SortKey::Time => trs("修改时间"),
        }
    }

    /// 这一行在这一列上拿什么比：名字一律小写（`B` 与 `b` 不该分成两段）。
    /// 大小 / 时间这一列没有文字可排，给空串——不然名字会抢在数值前面。
    fn text(self, row: &TreeRow) -> String {
        match self {
            SortKey::Name => row.name.to_lowercase(),
            SortKey::Type => {
                if row.is_dir {
                    String::new()
                } else {
                    std::path::Path::new(&row.name)
                        .extension()
                        .map(|e| e.to_string_lossy().to_lowercase())
                        .unwrap_or_default()
                }
            }
            SortKey::Size | SortKey::Time => String::new(),
        }
    }

    fn num(self, row: &TreeRow) -> u64 {
        match self {
            // 目录没有「总大小」这一说，一律按 0 算；有大小就算两侧里大的那个
            // （「左边 3 KB、右边 9 MB」这一行该排在 9 MB 那一段）。
            SortKey::Size => row.left_size.unwrap_or(0).max(row.right_size.unwrap_or(0)),
            _ => 0,
        }
    }

    fn time(self, row: &TreeRow) -> i64 {
        match self {
            SortKey::Time => row
                .left_mtime
                .unwrap_or(0)
                .max(row.right_mtime.unwrap_or(0)),
            _ => 0,
        }
    }
}

/// 同层两行在一列上的先后：按列值比，列值相同就按名字（名字永远升序，
/// 这样「同大小的两行」不会因为翻方向而随机抖动）。
///
/// 目录永远排在文件前面，翻方向也不动这一条（文件堆里翻目录比翻文件更常见，
/// 而目录没有大小 / 时间可比）。
fn cmp_same_level(left: &TreeRow, right: &TreeRow, key: SortKey, asc: bool) -> std::cmp::Ordering {
    let by_dir = right.is_dir.cmp(&left.is_dir);
    if by_dir != std::cmp::Ordering::Equal {
        return by_dir;
    }
    let head = match key {
        SortKey::Name | SortKey::Type => key.text(left).cmp(&key.text(right)),
        SortKey::Size => key.num(left).cmp(&key.num(right)),
        SortKey::Time => key.time(left).cmp(&key.time(right)),
    };
    let head = if asc { head } else { head.reverse() };
    head.then(left.name.to_lowercase().cmp(&right.name.to_lowercase()))
}

/// 一行的父目录（相对路径去掉最后一段）；顶层是空串。
fn parent_rel(rel: &str) -> &str {
    match rel.rfind(['/', '\\']) {
        Some(at) => &rel[..at],
        None => "",
    }
}

/// 把一屏行按「每一层各自按列排序」重排，子树不离家。
///
/// 做法不是拿整行硬比（那样「a 里的文件」和「b 目录」会互相打架，
/// 排序比较器也不满足传递性，最后一屏会乱成一片），而是：
/// 先按父目录分组、每组内部用 `cmp_same_level` 排，再从顶层开始按
/// 「父行 → 它的子行」深度优先铺回去 —— 顺序永远是一棵能读的树。
/// 扁平视图里没有父行，铺不到的组按父目录名接在后面（相当于「先按目录、再按列」）。
fn sort_rows(rows: &mut [TreeRow], sort: (SortKey, bool)) {
    let (key, asc) = sort;
    let mut groups: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (ix, row) in rows.iter().enumerate() {
        groups
            .entry(parent_rel(&row.rel).to_string())
            .or_default()
            .push(ix);
    }
    for list in groups.values_mut() {
        list.sort_by(|&a, &b| cmp_same_level(&rows[a], &rows[b], key, asc));
    }
    let mut order: Vec<usize> = Vec::with_capacity(rows.len());
    let mut seen = vec![false; rows.len()];
    // 深度优先：不用递归（目录可能很深），显式栈按「逆序压」保证弹出顺序正确。
    let mut stack: Vec<usize> = groups
        .get("")
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .rev()
        .collect();
    // 扁平视图 / 单侧目录：父行不在屏幕上的组也要铺出来，按父目录名排一遍。
    let mut orphans: Vec<(String, Vec<usize>)> = groups
        .iter()
        .filter(|(parent, _)| {
            parent.as_str() != "" && !rows.iter().any(|row| row.rel == **parent && row.is_dir)
        })
        .map(|(parent, list)| (parent.clone(), list.clone()))
        .collect();
    orphans.sort_by_key(|(parent, _)| parent.to_lowercase());
    while let Some(ix) = stack.pop() {
        if seen[ix] {
            continue;
        }
        seen[ix] = true;
        order.push(ix);
        let row = &rows[ix];
        if row.is_dir {
            if let Some(children) = groups.get(&row.rel) {
                for &child in children.iter().rev() {
                    if !seen[child] {
                        stack.push(child);
                    }
                }
            }
        }
    }
    for (_, list) in orphans {
        for ix in list {
            if !seen[ix] {
                seen[ix] = true;
                order.push(ix);
            }
        }
    }
    // 兜底：谁都没铺到的行（父目录既不在屏幕上、也没进 orphans）照原顺序接在最后。
    for (ix, hit) in seen.iter().enumerate() {
        if !hit {
            order.push(ix);
        }
    }
    let sorted: Vec<TreeRow> = order.into_iter().map(|ix| rows[ix].clone()).collect();
    for (slot, row) in rows.iter_mut().zip(sorted) {
        *slot = row;
    }
}

/// 一次全量对齐比「对面那栏跟着动」值钱不了这么多，状态行会退化成「按 Enter 重比」。
const LIVE_LIMIT: usize = 20_000;

/// 实时重比要不要让路：按整份文件的行数算，不按「界面对齐出来的行数」算 ——
/// 视图本身只对齐前 `ALIGN_LIMIT` 行，用显示行数判永远判不到。
fn live_budget_exceeded(left: usize, right: usize) -> bool {
    left.max(right) > LIVE_LIMIT
}

/// 文件视图的行过滤：全部 / 只看差异 / 只看相同，对应文件工具栏。
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineFilter {
    All,
    Diff,
    Same,
}

impl LineFilter {
    fn label(self) -> &'static str {
        match self {
            LineFilter::All => trs("全部"),
            LineFilter::Diff => trs("仅差异"),
            LineFilter::Same => trs("仅相同"),
        }
    }

    /// 存盘用的短名（`session.json` 里就写这个）。
    fn key(self) -> &'static str {
        match self {
            LineFilter::All => "all",
            LineFilter::Diff => "diff",
            LineFilter::Same => "same",
        }
    }

    /// 「忽略次要差异」打开时，只差空白 / 大小写的行算作相同：
    /// 仅差异里不再出现它，仅相同里能看到它 —— 与摘要、目录筛选同一个口径。
    fn matches(self, kind: LineKind, ignore_minor: bool) -> bool {
        let changed = kind.is_change() || (kind == LineKind::Minor && !ignore_minor);
        match self {
            LineFilter::All => true,
            LineFilter::Diff => changed,
            LineFilter::Same => !changed,
        }
    }
}

/// 这一份文件视图是不是「逐行完全一样」：只有逐行视图才有这个结论，
/// 图片 / 十六进制 / 表格 / 说明页都不参与「回填目录」。
fn view_is_identical(view: &FileView) -> bool {
    match view {
        FileView::Lines { diff, .. } => diff
            .lines
            .iter()
            .all(|line| !line.kind.is_change() && line.kind != LineKind::Minor),
        _ => false,
    }
}

/// 按过滤框文本筛行：大小 / 时间规则（`size>1M`、`newer:7d`）先摘出来，
/// 剩下的按通配规则**命中即排除**；目录被排除时整棵子树一起藏，
/// 否则会出现「父目录没了、孩子还挂在那儿」。没有「只看匹配」档，也不认 `!` 取反（UX-26）。
fn apply_text_filter(rows: &mut Vec<TreeRow>, text: &str) {
    let (limits, name_text) = pattern::Limits::take(text);
    if !limits.is_empty() {
        rows.retain(|row| limits.keeps(row));
    }
    let patterns = pattern::Patterns::parse(&name_text);
    if patterns.is_empty() {
        return;
    }
    let mut drop = vec![false; rows.len()];
    let mut cut: Option<usize> = None;
    for (ix, row) in rows.iter().enumerate() {
        if let Some(depth) = cut {
            if row.depth > depth {
                drop[ix] = true;
                continue;
            }
            cut = None;
        }
        if !patterns.keeps(&row.rel, row.is_dir) {
            drop[ix] = true;
            if row.is_dir {
                cut = Some(row.depth);
            }
        }
    }
    let mut ix = 0;
    rows.retain(|_| {
        let keep_it = !drop[ix];
        ix += 1;
        keep_it
    });
}

/// 浮层菜单的落点：从期望左上角 `(x, y)` 往下弹，右边放不下就翻到点击点左侧，
/// 下边放不下就翻到点击点上方；翻完仍不足（视口比菜单还小）就贴边留 4 px。
/// `viewport` 是窗口逻辑尺寸 `(宽, 高)`，返回菜单实际的 `(left, top)`。
fn place_menu(x: f32, y: f32, w: f32, h: f32, viewport: (f32, f32)) -> (f32, f32) {
    const GAP: f32 = 4.0;
    let (vw, vh) = viewport;
    let mut left = if x + w <= vw - GAP { x } else { x - w };
    if left + w > vw - GAP {
        left = vw - w - GAP;
    }
    if left < GAP {
        left = GAP;
    }
    let mut top = if y + h <= vh - GAP { y } else { y - h };
    if top + h > vh - GAP {
        top = vh - h - GAP;
    }
    if top < GAP {
        top = GAP;
    }
    (left, top)
}

/// 右键「内容比较」可选的四档：只列真想读盘的档位（「快速」不读盘，放在这里没意义）。
fn verify_choices() -> [(ContentMode, &'static str, &'static str); 4] {
    [
        (
            ContentMode::Smart,
            trs("智能"),
            trs("Word 比正文、Excel 比单元格、文本折换行符，其余逐字节 · 推荐"),
        ),
        (
            ContentMode::Binary,
            trs("二进制"),
            trs("整份逐字节比，不解析格式 · 最快下结论"),
        ),
        (
            ContentMode::Crc,
            trs("校验和"),
            trs("逐字节比并缓存 CRC32 · 重扫不再读盘"),
        ),
        (
            ContentMode::Sha,
            trs("强校验"),
            trs("SHA-256 逐文件 · 最稳，最慢"),
        ),
    ]
}

/// 把两棵树里**两侧都有、名字相同、且都是文件**的条目递归收下来（UX-57）。
///
/// 目录本身不参与比较：同名目录只负责往下走，一个文件都不落空就不算差异来源。
/// 只看磁盘，不看界面展开到哪一层；已经被按内容验过「相同」的文件跳过，
/// 被过滤规则排掉的条目也跳过（跟列表里看不到的保持一致）。
fn collect_pairs(
    left: &Path,
    right: &Path,
    rel: &str,
    skip: &pattern::Patterns,
    already_same: &[String],
) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = Vec::new();
    walk_pairs(left, right, rel, skip, already_same, &mut out, 0);
    out.sort();
    out
}

fn walk_pairs(
    left: &Path,
    right: &Path,
    rel: &str,
    skip: &pattern::Patterns,
    already_same: &[String],
    out: &mut Vec<(String, u64)>,
    depth: usize,
) {
    // 防御性上限：符号链接成环时不至于跑到天荒地老（目录比较本身最多也就几十层）。
    if depth > 64 {
        return;
    }
    let (Ok(left_entries), Ok(right_entries)) = (std::fs::read_dir(left), std::fs::read_dir(right))
    else {
        return;
    };
    let rights: std::collections::HashMap<String, PathBuf> = right_entries
        .filter_map(|entry| entry.ok())
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().to_string(),
                entry.path(),
            )
        })
        .collect();
    for entry in left_entries.filter_map(|entry| entry.ok()) {
        let name = entry.file_name().to_string_lossy().to_string();
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", rel.trim_end_matches('/'), name)
        };
        let Some(right_path) = rights.get(&name) else {
            continue;
        };
        let left_path = entry.path();
        let left_is_dir = left_path.is_dir();
        if left_is_dir != right_path.is_dir() {
            continue;
        }
        if !skip.keeps(&child_rel, left_is_dir) {
            continue;
        }
        if left_is_dir {
            walk_pairs(
                &left_path,
                right_path,
                &child_rel,
                skip,
                already_same,
                out,
                depth + 1,
            );
            continue;
        }
        if already_same.iter().any(|one| one == &child_rel) {
            continue;
        }
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        out.push((child_rel, size));
    }
}

/// `full` 落在 `dir` 里面时返回相对路径（统一用 `/` 分隔）；不在里面返回 `None`。
/// 用来把文件对标签的结论回填给来源目录标签（两侧路径 = 目录 + 同一个相对路径）。
fn rel_under(dir: &str, full: &str) -> Option<String> {
    let norm = |text: &str| {
        text.trim()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string()
    };
    let (dir, full) = (norm(dir), norm(full));
    if dir.is_empty() || full.is_empty() {
        return None;
    }
    // Windows 路径大小写不敏感：同一对目录一处写 `C:\Dev`、另一处写 `c:\dev`，
    // 也得认成同一个来源，否则文件比完「相同」回填不到目录标签上。
    let (dir_cmp, full_cmp) = if cfg!(windows) {
        (dir.to_lowercase(), full.to_lowercase())
    } else {
        (dir.clone(), full.clone())
    };
    let rest_cmp = full_cmp.strip_prefix(&dir_cmp)?;
    if !rest_cmp.starts_with('/') {
        return None;
    }
    // 前缀是按小写比的，长度可能变（非 ASCII 大小写转换会变字节数），
    // 所以按「剩余字符数」从原串尾巴上取，别用字节下标切。
    let tail_chars = rest_cmp.chars().count();
    let start = full.chars().count().saturating_sub(tail_chars);
    let rest: String = full.chars().skip(start).collect();
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_string())
    }
}

/// 存盘里那串短名 → 文件视图的显示范围；认不出（老会话文件是空串）就当作没设过。
fn line_filter_of(key: &str) -> Option<LineFilter> {
    match key {
        "all" => Some(LineFilter::All),
        "diff" => Some(LineFilter::Diff),
        "same" => Some(LineFilter::Same),
        _ => None,
    }
}

/// 首页「快捷键」里能改的那几个动作：`(id, 说明, 默认键位)`。
/// id 只用来存盘和查表，改说明文字不影响老配置。
const KEY_ACTIONS: &[(&str, &str, &str)] = &[
    ("adopt_right", "当前差异写到右侧", "ctrl+r"),
    ("adopt_left", "当前差异写到左侧", "ctrl+l"),
    ("save", "保存改动", "ctrl+s"),
    ("undo", "撤销", "ctrl+z"),
    ("redo", "重做", "ctrl+y"),
    ("find", "查找", "ctrl+f"),
    ("next_diff", "下一处差异", "f7"),
    ("prev_diff", "上一处差异", "shift+f7"),
    ("refresh", "重新比较", "f5"),
    ("theme", "切换明暗主题", "ctrl+t"),
    ("pin_line", "手动对齐行（先点左，再点右）", "ctrl+m"),
];

/// 一个按键 → 存盘用的键位串（`ctrl+shift+f7`）。顺序固定，方便比较。
fn combo_of(keystroke: &Keystroke) -> String {
    combo_parts(
        keystroke.modifiers.control,
        keystroke.modifiers.alt,
        keystroke.modifiers.shift,
        &keystroke.key,
    )
}

/// `combo_of` 的本体：三个修饰键 + 键名，拼成 `ctrl+alt+shift+key`。
fn combo_parts(ctrl: bool, alt: bool, shift: bool, key: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if ctrl {
        parts.push("ctrl".to_string());
    }
    if alt {
        parts.push("alt".to_string());
    }
    if shift {
        parts.push("shift".to_string());
    }
    let key = key.to_lowercase();
    if key.is_empty() {
        return String::new();
    }
    parts.push(key);
    parts.join("+")
}

/// 某个动作的默认键位（表里没写就是空串）。
fn default_key(id: &str) -> &'static str {
    KEY_ACTIONS
        .iter()
        .find(|(action, ..)| *action == id)
        .map(|(_, _, keys)| *keys)
        .unwrap_or("")
}

/// 存盘的键位串（`ctrl+shift+f7`）→ 悬停提示里给人看的 `Ctrl+Shift+F7`。
fn pretty_key(combo: &str) -> String {
    combo
        .split('+')
        .filter(|part| !part.is_empty())
        .map(|part| match part {
            "ctrl" => "Ctrl".to_string(),
            "shift" => "Shift".to_string(),
            "alt" => "Alt".to_string(),
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
            "left" => "←".to_string(),
            "right" => "→".to_string(),
            "space" => trs("空格").to_string(),
            other => other.to_uppercase(),
        })
        .collect::<Vec<String>>()
        .join("+")
}

/// 目录比较规则：BC 那套「快速 / 内容 / 校验」口径，收成四档。
/// 决定扫描时读不读内容、读到什么程度；选过的档位记住，下次开新目录照旧。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CompareRule {
    /// 智能（默认）：按格式比对内容 —— Word 比正文、Excel 比单元格、文本折掉
    /// BOM 与 CRLF/LF，其余逐字节；大小 + 时间只当「疑似」的线索，不当结论。
    Smart,
    /// 快速：只比大小 + 时间，一个字节都不读。
    Fast,
    /// 校验和：逐字节比，顺手算 CRC32 并缓存，重扫复用。
    Checksum,
    /// 强校验：SHA-256，最慢也最硬。
    Strong,
}

impl CompareRule {
    const ALL: [CompareRule; 4] = [
        CompareRule::Smart,
        CompareRule::Fast,
        CompareRule::Checksum,
        CompareRule::Strong,
    ];

    fn key(self) -> &'static str {
        match self {
            CompareRule::Smart => "smart",
            CompareRule::Fast => "fast",
            CompareRule::Checksum => "crc",
            CompareRule::Strong => "sha",
        }
    }

    fn label(self) -> &'static str {
        match self {
            CompareRule::Smart => trs("智能"),
            CompareRule::Fast => trs("快速"),
            CompareRule::Checksum => trs("校验和"),
            CompareRule::Strong => trs("强校验"),
        }
    }

    /// 下拉里补一句人话，说清这一档会付出多少代价。
    fn hint(self) -> &'static str {
        match self {
            CompareRule::Smart => {
                trs("Word 比正文、Excel 比单元格、文本折换行符，其余逐字节 · 推荐")
            }
            CompareRule::Fast => trs("只比大小与时间，不读盘 · 最快，可能误判"),
            CompareRule::Checksum => trs("逐字节比并缓存 CRC32 · 重扫不再读盘"),
            CompareRule::Strong => trs("SHA-256 逐文件 · 最稳，最慢"),
        }
    }

    /// 落到引擎的内容档位。
    fn content(self) -> ContentMode {
        match self {
            CompareRule::Smart => ContentMode::Smart,
            CompareRule::Fast => ContentMode::Quick,
            CompareRule::Checksum => ContentMode::Crc,
            CompareRule::Strong => ContentMode::Sha,
        }
    }

    fn of(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|rule| rule.key() == key)
    }
}

/// 目录行上的操作，对应操作条上的按钮。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    CopyToRight,
    CopyToLeft,
    MoveToRight,
    MoveToLeft,
    Delete,
    Preview,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Side {
    Left,
    Right,
}

impl Side {
    fn flip(self) -> Self {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }
}

/// 正在就地编辑的那一行：哪一侧、哪个差异行、缓冲区与光标。
#[derive(Clone, Debug)]
struct LineEdit {
    index: usize,
    side: Side,
    text: String,
    /// 光标位置，按字符算（不是字节）。
    caret: usize,
}

/// 会话编辑表单：一条会话的**名字、两侧路径、过滤规则**一起改。
/// 三个输入行 + 一块「一行一条」的过滤规则区，`field` 记住焦点在哪一段。
#[derive(Clone, Debug)]
struct SessionForm {
    id: String,
    name: String,
    left: String,
    right: String,
    /// 过滤规则原文（一行一条）。
    filter: String,
    /// 焦点：0 名称 / 1 左侧 / 2 右侧 / 3 过滤规则。
    field: usize,
    /// 每段自己的光标（行, 字符列）：单行段只用第 0 行。
    cursors: [(usize, usize); 4],
}

impl SessionForm {
    fn text(&self) -> &str {
        match self.field {
            0 => &self.name,
            1 => &self.left,
            2 => &self.right,
            _ => &self.filter,
        }
    }

    /// 规则段才允许多行：路径和名字只有一行。
    fn multiline(&self) -> bool {
        self.field == 3
    }

    fn slot(&mut self) -> &mut String {
        match self.field {
            0 => &mut self.name,
            1 => &mut self.left,
            2 => &mut self.right,
            _ => &mut self.filter,
        }
    }

    fn insert(&mut self, typed: &str) {
        let field = self.field.min(3);
        let mut cursor = self.cursors[field];
        rule_insert(self.slot(), &mut cursor, typed);
        self.cursors[field] = cursor;
    }

    fn backspace(&mut self) {
        let field = self.field.min(3);
        let mut cursor = self.cursors[field];
        rule_backspace(self.slot(), &mut cursor);
        self.cursors[field] = cursor;
    }

    fn delete(&mut self) {
        let field = self.field.min(3);
        let mut cursor = self.cursors[field];
        rule_delete(self.slot(), &mut cursor);
        self.cursors[field] = cursor;
    }

    fn mv(&mut self, key: &str) {
        let field = self.field.min(3);
        let multi = self.multiline();
        let mut cursor = self.cursors[field];
        rule_move(self.text(), &mut cursor, key, multi);
        self.cursors[field] = cursor;
    }
}

/// 一条规则占一行：`split('\n')` 就是规则表，空行会被 `pattern::Patterns` 跳过。
fn rule_lines(text: &str) -> Vec<&str> {
    text.split('\n').collect()
}

/// 一份全新的比较用哪套规则：忽略选项全默认，过滤框预置构建产物
/// （`bin/`、`obj/`、`target/`、`node_modules/`），别让编译输出把整棵目录拖成「不同」。
fn default_rules() -> store::Rules {
    store::Rules {
        filter: pattern::DEFAULT_RULES.to_string(),
        ..store::Rules::default()
    }
}

/// 第 `line` 行的字节区间（不含行尾换行）；行号越界就落到末尾的空位。
fn rule_line_span(text: &str, line: usize) -> (usize, usize) {
    let mut start = 0;
    for (i, seg) in text.split('\n').enumerate() {
        if i == line {
            return (start, start + seg.len());
        }
        start += seg.len() + 1;
    }
    (text.len(), text.len())
}

/// (行, 字符列) → 字节偏移：列按字符算，越界夹到行尾。
fn rule_offset(text: &str, line: usize, col: usize) -> usize {
    let (start, end) = rule_line_span(text, line);
    text[start..end]
        .char_indices()
        .nth(col)
        .map(|(at, _)| start + at)
        .unwrap_or(end)
}

/// 字节偏移 → (行, 字符列)。
fn rule_line_col(text: &str, offset: usize) -> (usize, usize) {
    let at = offset.min(text.len());
    let line = text[..at].matches('\n').count();
    let start = text[..at].rfind('\n').map(|ix| ix + 1).unwrap_or(0);
    (line, text[start..at].chars().count())
}

/// 在光标处插入（可以是多行文本），光标停在插入内容之后。
fn rule_insert(text: &mut String, cursor: &mut (usize, usize), typed: &str) {
    let at = rule_offset(text, cursor.0, cursor.1);
    text.insert_str(at, typed);
    *cursor = rule_line_col(text, at + typed.len());
}

/// 退格：行首再退就把上一行和这一行接起来（和任何编辑器一样）。
fn rule_backspace(text: &mut String, cursor: &mut (usize, usize)) {
    let at = rule_offset(text, cursor.0, cursor.1);
    if at == 0 {
        return;
    }
    let prev = text[..at]
        .char_indices()
        .last()
        .map(|(ix, _)| ix)
        .unwrap_or(0);
    text.replace_range(prev..at, "");
    *cursor = rule_line_col(text, prev);
}

/// 删除键：行尾再删就把下一行接上来。
fn rule_delete(text: &mut String, cursor: &mut (usize, usize)) {
    let at = rule_offset(text, cursor.0, cursor.1);
    let Some(ch) = text[at..].chars().next() else {
        return;
    };
    text.replace_range(at..at + ch.len_utf8(), "");
    *cursor = rule_line_col(text, at);
}

/// 方向键：左右在行内走，跨越行首 / 行尾就到上一行末 / 下一行首；
/// 上下换行、尽量保住列号，`allow_lines = false` 时（单行字段）什么都不做。
fn rule_move(text: &str, cursor: &mut (usize, usize), key: &str, allow_lines: bool) {
    let (line, col) = *cursor;
    let lines = text.split('\n').count();
    let line_len = |ix: usize| {
        let (start, end) = rule_line_span(text, ix);
        text[start..end].chars().count()
    };
    match key {
        "left" => {
            if col > 0 {
                *cursor = (line, col - 1);
            } else if allow_lines && line > 0 {
                *cursor = (line - 1, line_len(line - 1));
            }
        }
        "right" => {
            if col < line_len(line) {
                *cursor = (line, col + 1);
            } else if allow_lines && line + 1 < lines {
                *cursor = (line + 1, 0);
            }
        }
        "up" if allow_lines && line > 0 => {
            *cursor = (line - 1, col.min(line_len(line - 1)));
        }
        "down" if allow_lines && line + 1 < lines => {
            *cursor = (line + 1, col.min(line_len(line + 1)));
        }
        "home" => *cursor = (line, 0),
        "end" => *cursor = (line, line_len(line)),
        _ => {}
    }
}

/// 选区的字节区间：`anchor` 是不动的那端、`caret` 是光标那端；没有选区（或两端重合）就是 None。
fn rule_sel_span(
    text: &str,
    anchor: Option<(usize, usize)>,
    caret: (usize, usize),
) -> Option<(usize, usize)> {
    let anchor = anchor?;
    let a = rule_offset(text, anchor.0, anchor.1);
    let b = rule_offset(text, caret.0, caret.1);
    if a == b {
        None
    } else {
        Some((a.min(b), a.max(b)))
    }
}

/// 有选区就先删掉选区、光标落到选区起点；返回到底删没删。
fn rule_erase_sel(
    text: &mut String,
    anchor: &mut Option<(usize, usize)>,
    cursor: &mut (usize, usize),
) -> bool {
    let span = rule_sel_span(text, *anchor, *cursor);
    *anchor = None;
    let Some((start, end)) = span else {
        return false;
    };
    text.replace_range(start..end, "");
    *cursor = rule_line_col(text, start);
    true
}

/// 打字 / 粘贴：先吃掉选区再插入（选中的内容会被替换掉，和正常输入框一样）。
fn rule_typed(
    text: &mut String,
    anchor: &mut Option<(usize, usize)>,
    cursor: &mut (usize, usize),
    typed: &str,
) {
    rule_erase_sel(text, anchor, cursor);
    rule_insert(text, cursor, typed);
}

/// 全选：锚点放文首，光标放文末。
fn rule_select_all(text: &str) -> (Option<(usize, usize)>, (usize, usize)) {
    (Some((0, 0)), rule_line_col(text, text.len()))
}

/// 第 `line` 行落在选区里的字符列区间 `[a, b)`：整行都在选区里就返回整行；
/// 这一行完全没被选到就是 None（渲染时用来画那块蓝色底）。
fn rule_line_sel(
    text: &str,
    anchor: Option<(usize, usize)>,
    caret: (usize, usize),
    line: usize,
) -> Option<(usize, usize)> {
    let (start, end) = rule_sel_span(text, anchor, caret)?;
    let (ls, le) = rule_line_span(text, line);
    let len = text[ls..le].chars().count();
    if start <= ls && end >= le {
        return Some((0, len));
    }
    if end <= ls || start >= le {
        return None;
    }
    let a = text[ls..start.max(ls)].chars().count();
    let b = text[ls..end.min(le)].chars().count();
    if a >= b { None } else { Some((a, b)) }
}

/// 右键菜单：记下弹出位置、作用的那一行，以及**点在左半栏还是右半栏**。
/// 左右是两套文件系统，菜单里的一切动作都只针对点击的那一侧。
#[derive(Clone)]
struct Menu {
    x: f32,
    y: f32,
    rel: String,
    is_dir: bool,
    side: Side,
    /// 点击的那一侧到底有没有这个东西（只有一侧才有的行，另一侧是空的）。
    present: bool,
    /// 点在列表空白处（不是某一行）：菜单只给「新建 / 打开这一侧」这类全局项（UX-61）。
    blank: bool,
}

/// 右键「内容比较」之后先弹的「按哪一档规则读」（UX-57）。
///
/// 以前这一项直接按工具栏上当前那档开跑；现在先问一句，选完才去读盘，
/// 而且**不改**工具栏的全局档位——这一次读盘用哪档是就地决定的。
#[derive(Clone)]
struct VerifyMenu {
    x: f32,
    y: f32,
    rel: String,
    is_dir: bool,
}

/// 一条过滤规则的口径（UX-61）：排除 / 包含 / 先关掉。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RuleKind {
    Exclude,
    Include,
    Off,
}

impl RuleKind {
    /// 行首前缀：排除不写（老写法），包含 `+`，关掉 `#`。
    fn prefix(self) -> &'static str {
        match self {
            RuleKind::Exclude => "",
            RuleKind::Include => "+",
            RuleKind::Off => "#",
        }
    }

    /// 规则框里那枚小标记上的字。
    fn badge(self) -> &'static str {
        match self {
            RuleKind::Exclude => trs("排"),
            RuleKind::Include => trs("含"),
            RuleKind::Off => trs("无"),
        }
    }

    /// 点一下换下一档：排除 → 包含 → 无 → 排除。
    fn next(self) -> Self {
        match self {
            RuleKind::Exclude => RuleKind::Include,
            RuleKind::Include => RuleKind::Off,
            RuleKind::Off => RuleKind::Exclude,
        }
    }
}

/// 读一行规则的口径（只看行首那一个字符）。
fn rule_kind_of(line: &str) -> RuleKind {
    let line = line.trim_start();
    if line.starts_with('+') {
        RuleKind::Include
    } else if line.starts_with('#') {
        RuleKind::Off
    } else {
        RuleKind::Exclude
    }
}

/// 把一行规则改成指定口径（先剥掉旧前缀，再按新口径加）。
fn rule_with_kind(line: &str, kind: RuleKind) -> String {
    let body = line.trim_start();
    let body = body
        .strip_prefix('+')
        .or_else(|| body.strip_prefix('#'))
        .or_else(|| body.strip_prefix('!'))
        .unwrap_or(body);
    format!("{}{}", kind.prefix(), body)
}

/// 一侧的选择（UX-62）：光标行 + 多选集合 + 整段选的锚点。
///
/// 两侧各一套，活动侧那套放在 `App::selected` / `App::multi` / `App::multi_anchor`，
/// 另一侧挂起在 `App::other_sel`，切侧时整套互换。
#[derive(Clone, Default)]
struct SideSel {
    cursor: Option<String>,
    multi: Vec<String>,
    anchor: Option<String>,
}

/// 外部改动重比前记下的位置（R2）：重读同一对文件后按原文找回那一处，
/// 光标与视口别再跳回第一处差异。
#[derive(Clone, Debug, Default)]
struct Restore {
    left: String,
    right: String,
    /// 光标那一行两侧的原文（单侧的行另一侧是空串）。
    key: (String, String),
    /// 重比前光标所在的视觉行、视口首行（都按 `visible_rows` 的下标）。
    focus: usize,
    top: usize,
}

/// 视觉行 → 两侧原文：重比之后靠它认出「还是同一处」（R2）。
fn row_key(diff: &model::FileDiff, row: model::SectionRow) -> Option<(String, String)> {
    let text = |ix: usize| {
        diff.lines
            .get(ix)
            .map(|line| (line.kind, line.text.as_str()))
    };
    Some(match row {
        model::SectionRow::Line(ix) => {
            let (kind, body) = text(ix)?;
            match kind {
                model::LineKind::Removed => (body.to_string(), String::new()),
                model::LineKind::Added => (String::new(), body.to_string()),
                _ => (body.to_string(), body.to_string()),
            }
        }
        model::SectionRow::Pair(left, right) => (
            text(left).map_or_else(String::new, |(_, body)| body.to_string()),
            text(right).map_or_else(String::new, |(_, body)| body.to_string()),
        ),
        _ => return None,
    })
}

/// 在新视图里找回 `anchor` 那一行：原文一模一样里挑离原下标最近的那条。
fn restore_row(
    diff: &model::FileDiff,
    rows: &[model::SectionRow],
    anchor: &Restore,
) -> Option<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| row_key(diff, **row).is_some_and(|key| key == anchor.key))
        .min_by_key(|(ix, _)| ix.abs_diff(anchor.focus))
        .map(|(ix, _)| ix)
}

/// 别的一行在「选中 / 多选 / 都不是」三态里的哪一种（画半栏底色用）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CellHot {
    None,
    Selected,
    Marked,
}

/// 删除确认框：点「删到回收站」或「直接删除」即按对应口径执行，仅「取消」留在框内。
#[derive(Clone)]
struct DeleteConfirm {
    x: f32,
    y: f32,
    rels: Vec<String>,
    side: Side,
}

/// 「加入过滤」确认框里可选的三形状（文件三种、目录两种）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FilterShape {
    /// 整条相对路径 / 完整文件名。
    Full,
    /// 只写名字（`a.txt` 这样在任意层都命中）。
    Name,
    /// `*.扩展名`（只有文件有）。
    Ext,
}

/// 「加入过滤…」确认框（UX-61）：右键菜单不再直接塞一条规则，先问一句形状与口径。
#[derive(Clone)]
struct FilterPick {
    /// 菜单弹出的位置，确认框照着这个位置摆。
    x: f32,
    y: f32,
    /// 这次要加规则的路径（可能是一批）。
    rels: Vec<String>,
    /// 名字筛选用的、这些路径的侧（只影响状态行措辞）。
    side: Side,
    shape: FilterShape,
    kind: RuleKind,
}

/// 右键菜单上的动作。
#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Open,
    Preview,
    CopyToRight,
    CopyToLeft,
    MoveToRight,
    MoveToLeft,
    Delete,
    Rename,
    NewFolder,
    CopyPath,
    /// 把这一行（或整批多选）排除出比较：实质是往「过滤名称」里加一条 `!` 规则。
    Exclude,
    /// 只把这一对文件按内容重判一次（O9）：复制导致时间戳变了、内容其实一样的文件，
    /// 复核完就不该再算差异。
    VerifyContent,
    /// 把一个文件夹底下的文件对全部按内容重判一次（「？比较内容」）：快速档只比
    /// 大小 + 时间，行尾 CRLF/LF 这种差几字节的会被判成不同，复核完整棵子树才作数。
    VerifyContentDir,
    Reveal,
    PickLeft,
    CompareWith,
}

/// 归档写作业：一件作业最多重写一次容器（对应撤销栈的一条记录）。
enum Job {
    /// 把 `source`（归档或目录）里的这些子树写进 `target` 容器，同名先删。
    CopyIn {
        source: PathBuf,
        target: PathBuf,
        rels: Vec<String>,
    },
    /// 把容器里的这些子树写到真实目录 `root` 下。
    CopyOut {
        source: PathBuf,
        root: PathBuf,
        rels: Vec<String>,
    },
    /// 从容器里删掉这些成员（目录含整棵子树）。
    Remove { target: PathBuf, rels: Vec<String> },
    /// 容器内改名：整棵子树搬到新名字下。
    Rename {
        target: PathBuf,
        from: String,
        to: String,
    },
    /// 容器内新建目录。
    Mkdir { target: PathBuf, rel: String },
    /// 把一份字节写成容器里的成员（成员保存 / 整份复制 / 差异段写回）。
    WriteMember {
        target: PathBuf,
        rel: String,
        bytes: Vec<u8>,
    },
}

impl Job {
    /// 这件作业要动哪个容器；`CopyOut` 只写磁盘，返回 `None`（不记撤销）。
    fn target(&self) -> Option<&Path> {
        match self {
            Job::CopyIn { target, .. }
            | Job::Remove { target, .. }
            | Job::Rename { target, .. }
            | Job::Mkdir { target, .. }
            | Job::WriteMember { target, .. } => Some(target),
            Job::CopyOut { .. } => None,
        }
    }

    fn label(&self) -> String {
        match self {
            Job::CopyIn { target, rels, .. } => trf(format!(
                "写入 {}（{} 项）",
                archive_ops::file_label(target),
                rels.len()
            )),
            Job::CopyOut { source, rels, .. } => trf(format!(
                "从 {} 取出 {} 项",
                archive_ops::file_label(source),
                rels.len()
            )),
            Job::Remove { target, rels } => trf(format!(
                "删除 {}（{} 项）",
                archive_ops::file_label(target),
                rels.len()
            )),
            Job::Rename { target, from, .. } => trf(format!(
                "重命名 {from}（{}）",
                archive_ops::file_label(target)
            )),
            Job::Mkdir { target, rel } => {
                trf(format!("新建 {rel}（{}）", archive_ops::file_label(target)))
            }
            Job::WriteMember { target, rel, .. } => {
                trf(format!("保存 {rel} 到 {}", archive_ops::file_label(target)))
            }
        }
    }

    fn stage(&self) -> String {
        match self {
            Job::CopyIn { rels, .. } => trf(format!("写入归档（{} 项）", rels.len())),
            Job::CopyOut { rels, .. } => trf(format!("从归档取出（{} 项）", rels.len())),
            Job::Remove { rels, .. } => trf(format!("从归档删除（{} 项）", rels.len())),
            Job::Rename { from, to, .. } => trf(format!("归档内改名 {from} → {to}")),
            Job::Mkdir { rel, .. } => trf(format!("归档内新建 {rel}")),
            Job::WriteMember { rel, .. } => trf(format!("写回成员 {rel}")),
        }
    }

    /// 真正干活：读 → 拼 writes / dirs / removes → 交给引擎重写。
    fn run(
        &self,
        progress: &mut dyn FnMut(fc_core::archive::ArchiveProgress) -> bool,
    ) -> Result<(), String> {
        match self {
            Job::CopyIn {
                source,
                target,
                rels,
            } => {
                let mut writes: Vec<(String, Vec<u8>)> = Vec::new();
                let mut dirs: Vec<String> = Vec::new();
                let mut remove: Vec<String> = Vec::new();
                for rel in rels {
                    let tree = archive_ops::read_any_tree(source, rel)?;
                    writes.extend(tree.files);
                    dirs.extend(tree.dirs);
                    remove.push(rel.clone());
                }
                archive_ops::rewrite(target, &writes, &dirs, &remove, progress)
            }
            Job::CopyOut { source, root, rels } => {
                for rel in rels {
                    let tree = archive_ops::read_tree(source, rel)?;
                    archive_ops::write_out(root, &tree)?;
                }
                Ok(())
            }
            Job::Remove { target, rels } => archive_ops::rewrite(target, &[], &[], rels, progress),
            Job::Rename { target, from, to } => {
                let tree = archive_ops::read_tree(target, from)?;
                let moved = archive_ops::remap_tree(&tree, from, to)?;
                archive_ops::rewrite(
                    target,
                    &moved.files,
                    &moved.dirs,
                    std::slice::from_ref(from),
                    progress,
                )
            }
            Job::Mkdir { target, rel } => {
                archive_ops::rewrite(target, &[], std::slice::from_ref(rel), &[], progress)
            }
            Job::WriteMember { target, rel, bytes } => {
                archive_ops::rewrite(target, &[(rel.clone(), bytes.clone())], &[], &[], progress)
            }
        }
    }
}

/// 后台线程报上来的进度。
#[derive(Default)]
struct JobProgress {
    stage: String,
    done: usize,
    total: usize,
    name: String,
}

/// 正在跑的一件归档写作业。
struct ArchiveRun {
    cancel: Arc<AtomicBool>,
    shared: Arc<Mutex<JobProgress>>,
    outcome: Arc<Mutex<Option<Result<(), String>>>>,
    target: Option<PathBuf>,
    label: String,
    started: std::time::Instant,
}

/// 目录侧的三种写操作（R2-4）。整批交给后台线程顺序做，主线程只看进度。
/// 单项内部不打断——半个复制出来的文件比没做更糟，所以暂停和取消都落在「项与项之间」。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DiskKind {
    Copy,
    Move,
    Delete,
}

/// 一批目录搬运（R2-4）：后台线程逐项做，主线程每 100 ms 读一次进度。
///
/// 为什么不在主线程逐项做（第一版就是这么写的）：一个 1 GB 的文件复制就会把界面
/// 冻住零点几秒到几秒，「暂停」按钮根本点不动，用户以为程序卡死。挪到线程里之后，
/// 进度、暂停、取消每帧都能响应。
struct DiskPlan {
    kind: DiskKind,
    /// 来源根（删除时就是要删的那个根）。
    from: PathBuf,
    /// 目标根；删除时没有。
    to: Option<PathBuf>,
    rels: Vec<String>,
    label: String,
    preselect: Option<String>,
    /// 已经动过手的项数（后台线程加，主线程读）。
    tried: Arc<AtomicUsize>,
    /// 做成了的 rel（收尾时按顺序补记账本，撤销照常）。
    ok: Arc<Mutex<Vec<String>>>,
    /// 失败项「rel：原因」。
    errors: Arc<Mutex<Vec<String>>>,
    /// 删除用的备份槽，与 `rels` 一一对应。
    slots: Vec<PathBuf>,
    pause: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    /// 后台线程跑完了（做完 / 取消都算）。
    finished: Arc<AtomicBool>,
    /// 整批搬运的账本（R4）：每做完一项落一次盘，中途断了下次还能接着传。
    journal: Option<transfer_journal::Journal>,
}

impl DiskPlan {
    fn new(
        kind: DiskKind,
        from: PathBuf,
        to: Option<PathBuf>,
        rels: Vec<String>,
        label: &str,
        preselect: Option<String>,
        slots: Vec<PathBuf>,
    ) -> Self {
        Self {
            kind,
            from,
            to,
            rels,
            label: label.to_string(),
            preselect,
            tried: Arc::new(AtomicUsize::new(0)),
            ok: Arc::new(Mutex::new(Vec::new())),
            errors: Arc::new(Mutex::new(Vec::new())),
            slots,
            pause: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(false)),
            journal: None,
        }
    }

    fn total(&self) -> usize {
        self.rels.len()
    }

    fn done(&self) -> usize {
        self.tried.load(Ordering::Relaxed).min(self.rels.len())
    }

    fn left(&self) -> usize {
        self.total().saturating_sub(self.done())
    }

    fn ratio(&self) -> f32 {
        if self.rels.is_empty() {
            0.0
        } else {
            (self.done() as f32 / self.rels.len() as f32).clamp(0.0, 1.0)
        }
    }

    fn canceled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// 后台线程：逐项做，项与项之间看暂停 / 取消。
    fn run(mut self) {
        let kind = self.kind;
        let from = self.from.clone();
        let to = self.to.clone();
        let rels = std::mem::take(&mut self.rels);
        let slots = std::mem::take(&mut self.slots);
        let tried = self.tried.clone();
        let ok = self.ok.clone();
        let errors = self.errors.clone();
        let pause = self.pause.clone();
        let cancel = self.cancel.clone();
        let finished = self.finished.clone();
        let mut journal = self.journal.take();
        std::thread::spawn(move || {
            for (ix, rel) in rels.iter().enumerate() {
                // 暂停：原地等，取消优先。
                while pause.load(Ordering::SeqCst) && !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
                if cancel.load(Ordering::SeqCst) {
                    break;
                }
                // 取消要能在文件中间生效：`copy_until` 每 1 MB 问一次，
                // 收手时把半成品删掉，用户不会看到「取消了但长出半个 2 GB 文件」。
                let stop = || cancel.load(Ordering::SeqCst);
                let outcome: std::io::Result<()> = match kind {
                    DiskKind::Copy => to.as_ref().map_or_else(
                        || Err(std::io::Error::other(tr("缺少目标目录"))),
                        |to| {
                            // 目标已有同名项：先备份原件，撤销才能还回去（不是删掉了事）。
                            if let Some(slot) = slots.get(ix) {
                                let target = to.join(rel);
                                if target.exists() {
                                    let _ = std::fs::remove_dir_all(slot);
                                    let _ = std::fs::remove_file(slot);
                                    crate::ops::backup_any(&target, slot)
                                        .map_err(std::io::Error::other)?;
                                }
                            }
                            fc_core::ops::copy_until(&from, to, rel, &stop).map(|_| ())
                        },
                    ),
                    DiskKind::Move => to.as_ref().map_or_else(
                        || Err(std::io::Error::other(tr("缺少目标目录"))),
                        |to| {
                            fc_core::ops::copy_until(&from, to, rel, &stop)
                                .and_then(|_| fc_core::ops::delete(&from, rel).map(|_| ()))
                        },
                    ),
                    DiskKind::Delete => {
                        let source = from.join(rel);
                        match slots.get(ix) {
                            None => Err(std::io::Error::other(tr("没有备份槽，不敢删"))),
                            Some(_) if !source.exists() => {
                                Err(std::io::Error::other(trf(format!("{rel} 不存在"))))
                            }
                            Some(slot) => crate::ops::backup_any(&source, slot)
                                .map_err(std::io::Error::other)
                                .and_then(|()| fc_core::ops::delete(&from, rel).map(|_| ())),
                        }
                    }
                };
                // 被取消打断的那一项：半成品已经删了，既不算做完也不算失败。
                if cancel.load(Ordering::SeqCst)
                    && outcome
                        .as_ref()
                        .is_err_and(|err| err.kind() == std::io::ErrorKind::Interrupted)
                {
                    break;
                }
                match outcome {
                    Ok(()) => {
                        if let Ok(mut list) = ok.lock() {
                            list.push(rel.clone());
                        }
                    }
                    Err(err) => {
                        if let Ok(mut list) = errors.lock() {
                            list.push(format!("{rel}：{err}"));
                        }
                    }
                }
                tried.fetch_add(1, Ordering::Relaxed);
                // 做成与失败都算「处理过」：账本里记上，接着传时不会重试同一项。
                if let Some(journal) = journal.as_mut() {
                    journal.done.push(rel.clone());
                    transfer_journal::save(journal);
                }
            }
            // 整批都处理过了就删账本；还有没做的（取消 / 关窗口）就留着。
            if let Some(journal) = journal {
                if journal.pending().is_empty() {
                    transfer_journal::clear();
                } else {
                    transfer_journal::save(&journal);
                }
            }
            finished.store(true, Ordering::SeqCst);
        });
    }
}

/// 新建文件夹 / 重命名共用的输入弹窗。
#[derive(Clone)]
struct Prompt {
    kind: PromptKind,
    text: String,
}

/// 差异列表里的一行：第几处、哪种差异、落在两侧哪一行、第一行长什么样。
#[derive(Clone)]
struct DiffEntry {
    /// 这一段的段首在 `diff.lines` 里的下标（点击落点）。
    start: usize,
    kind: &'static str,
    left: Option<usize>,
    right: Option<usize>,
    summary: String,
}
/// 「使两侧相同」的待确认状态：光有处数没法判断影响面，所以把文件数与字节数
/// 一起算出来放在确认条上（BUG-11 / S-05）。
#[derive(Clone, Copy, PartialEq, Eq)]
struct SyncPending {
    from: Side,
    hunks: usize,
    files: usize,
    bytes: u64,
}

/// 网格里「使两侧相同」要做什么（只算不写，UX-08）。
///
/// 分隔符文本（CSV / TSV）按行搬——把对侧原文那一行整行写过来，其余行、编码、
/// 换行风格都不动；xlsx 按格搬——把对侧那一格的 `<c>` 整段照抄过来，公式与样式一起。
/// 结构化写回要的一侧原文：(根路径, 归档内相对路径, 是否归档, 全文)。
type StructSide = (PathBuf, String, bool, String);

/// 结构化同步的计划：(要写的 (路径, 新原文), 写不了的处数, 新文本字节数)。
type StructPlan = (Vec<(String, String)>, usize, u64);

enum GridPlan {
    Rows {
        changes: std::collections::BTreeMap<usize, String>,
        orphan: usize,
        bytes: u64,
    },
    /// xlsx：要搬的格子（`工作表`, `B4`），逐格照抄对侧那段 `<c>`（UX-09）。
    Cells {
        cells: Vec<(String, String)>,
        orphan: usize,
        bytes: u64,
    },
}

/// 网格整份搬行：哪些原文行要改成什么。
///
/// `target_is_left` 指目标是左侧。只碰「网格判定有差异、且两侧都有这一行」的行；
/// 表头有差异时连表头那行一起搬。返回 `(原文行号 1 起 → 新行文本, 对面独有写不了的行数)`，
/// 行号口径与 `edit::patched_bytes` 一致。
fn grid_row_edits(
    grid: &fc_core::table::Grid,
    target_is_left: bool,
    target_text: &str,
    target_lines: &[String],
    source_text: &str,
    source_lines: &[String],
) -> (std::collections::BTreeMap<usize, String>, usize) {
    let mut changes = std::collections::BTreeMap::new();
    let mut orphan = 0usize;
    if !grid.header_diff.is_empty() {
        push_row_change(
            &mut changes,
            &mut orphan,
            target_text,
            target_lines,
            source_text,
            source_lines,
            0,
            0,
        );
    }
    for row in &grid.rows {
        if !row.differs() {
            continue;
        }
        let (trow, srow) = if target_is_left {
            (row.left_row, row.right_row)
        } else {
            (row.right_row, row.left_row)
        };
        match (trow, srow) {
            (Some(trow), Some(srow)) => push_row_change(
                &mut changes,
                &mut orphan,
                target_text,
                target_lines,
                source_text,
                source_lines,
                trow,
                srow,
            ),
            _ => orphan += 1,
        }
    }
    (changes, orphan)
}

/// 把源表第 `srow` 行的原文搬成目标表第 `trow` 行要写的新文本；两侧行对不上时记一笔
/// 「写不了」（对面独有 / 原文行号找不到）。
#[allow(clippy::too_many_arguments)]
fn push_row_change(
    changes: &mut std::collections::BTreeMap<usize, String>,
    orphan: &mut usize,
    target_text: &str,
    target_lines: &[String],
    source_text: &str,
    source_lines: &[String],
    trow: usize,
    srow: usize,
) {
    let (Some(traw), Some(sraw)) = (
        fc_core::table::raw_line_of_row(target_text, trow),
        fc_core::table::raw_line_of_row(source_text, srow),
    ) else {
        *orphan += 1;
        return;
    };
    let Some(new) = source_lines.get(sraw) else {
        *orphan += 1;
        return;
    };
    if target_lines.get(traw) == Some(new) {
        return;
    }
    changes.insert(traw + 1, new.clone());
}

/// 文件名是不是 Excel 工作簿（网格里只做整份替换的判据）。
fn is_excel_name(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "xlsx" | "xlsm"))
}

/// 读一侧的字节：归档成员从归档里取，别的一律当普通文件读。
fn read_side_bytes(base: &std::path::Path, rel: &str, archive: bool) -> Result<Vec<u8>, String> {
    if archive {
        return archive_ops::read_any_entry(base, rel);
    }
    let path = if rel.is_empty() {
        base.to_path_buf()
    } else {
        base.join(rel)
    };
    std::fs::read(&path).map_err(|err| trf(format!("读不了 {}：{err}", path.display())))
}

/// 文件视图里右键点某一行后的菜单：位置、它是第几个差异行、点的是哪一栏。
#[derive(Clone)]
struct LineMenu {
    x: f32,
    y: f32,
    diff_ix: usize,
    side: Side,
}

#[derive(Clone)]
enum PromptKind {
    /// 在 `parent`（空表示根）下面建一个新目录。
    NewFolder { parent: String },
    /// 把某一侧的 `rel` 改名。
    Rename { rel: String, side: Side },
    /// 网格里就地改一格（CSV / TSV）：`pos` 是网格行号，`col` 是网格列号。
    CellEdit { pos: usize, col: usize, side: Side },
    /// 给当前标签页 / 会话改名（UX-40）：标签双击进来，回车确定。
    TabName,
}

/// 一个比较标签页只记住两侧路径和选中的文件，切回来时重新扫描，
/// 可以同时挂多个比较任务。展开过的目录也记着，切回来照样展开。
#[derive(Clone, Default)]
struct Tab {
    left: String,
    right: String,
    /// 标签页 / 会话的名字。空 = 用默认名「左名 - 右名」（UX-40）；
    /// 改过之后标签一直显示这个名字，落盘跟着走。
    name: String,
    selected: Option<String>,
    /// 这个标签页里手动展开过的目录（相对路径）。
    expanded: Vec<String>,
    /// 没有路径的标签页就是「新建比较」的空白页。
    blank: bool,
    /// 这个标签页里手动对齐过的行对（`(左行下标, 右行下标)`，从 0 数）。
    /// 存在标签上，切走再切回来照样生效（O10）。
    pins: Vec<(usize, usize)>,
    /// 这个标签页自己的比较规则（忽略选项 / 对齐算法 / 上下文 / 过滤，O12）。
    /// 两对文件用不同规则时互不干扰，切回来照旧。
    rules: store::Rules,
    /// 网格列宽（R3）：拖过列宽就记在这个标签上，切走再切回来、重启都还是这套宽度。
    grid_cols: Vec<f32>,
    /// 这套列宽是哪份文件的（空格 = 还没量）。文件一换列宽就得重新按内容量。
    grid_cols_rel: String,
    /// 上次离开这个标签时的扫描结果（内存里，不落盘）：切回来直接铺上，
    /// 目录树 / 展开状态 / 结论都是原样，不再重扫一遍盘。F5 才重新比较。
    cache: Option<DirSession>,
}

impl Tab {
    /// 标签页上显示的字：用户改过名就用它，没改过就是「左名 - 右名」（UX-40）。
    /// 会话列表里的默认名也是同一套（`store::Session::title`），两处不会打架。
    fn title(&self) -> String {
        if self.blank || self.left.trim().is_empty() && self.right.trim().is_empty() {
            return tr("新建比较").to_string();
        }
        let custom = self.name.trim();
        if !custom.is_empty() {
            return custom.to_string();
        }
        let name = |path: &str| -> String {
            std::path::Path::new(path)
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| path.to_string())
        };
        match (self.left.trim().is_empty(), self.right.trim().is_empty()) {
            (false, false) => format!("{} - {}", name(&self.left), name(&self.right)),
            (false, true) => name(&self.left),
            (true, false) => name(&self.right),
            (true, true) => tr("新建比较").to_string(),
        }
    }
}

// ====================================================================
// ==== 3 Fcmp 状态与构造 ====
// ====================================================================
struct Fcmp {
    focus: FocusHandle,
    left_path: String,
    right_path: String,
    /// 当前标签页 / 会话的名字（UX-40）：空 = 用默认的「左名 - 右名」。
    /// 标签双击能改，改完标签、会话列表、落盘的会话条目三处一致。
    tab_name: String,
    editing: Option<Side>,
    session: Option<DirSession>,
    expanded: HashSet<String>,
    rows: Vec<TreeRow>,
    selected: Option<String>,
    /// 选中的行是在左半栏还是右半栏点的，决定复制 / 移动只给一个方向。
    selected_side: Option<Side>,
    /// 选中文件的内容视图：文本 / 表格 / 图片 / 二进制，由 `fileview` 决定。
    file: Option<FileView>,
    /// 目录比较的内容档位：快速（只比名称 / 大小 / 修改时间）→ 二进制（逐块读、
    /// 第一个不同字节就停）→ CRC（读完整个文件，但校验值可缓存、下次不读盘）。
    /// 默认快速：绝大多数文件靠元数据就能判掉，根本不打开。
    content: ContentMode,
    /// CRC 校验值缓存（`%APPDATA%\fcmp\crc-cache.json`），CRC 档跨运行复用。
    crc: Arc<std::sync::Mutex<fc_core::CrcCache>>,
    /// 目录扫描清单缓存（`%APPDATA%\fcmp\scan-cache.bin`）：同一对路径的元数据
    /// 清单留一份，下次进来先拿它铺满列表，后台照常重扫核对。
    scan_cache: fc_core::ScanStore,
    /// 文本视图的按行对齐算法：标准（LCS）/ Myers / Patience。
    align: Align,
    /// 比较规则：忽略行内空白 / 忽略大小写。开了之后「只差空白或大小写」的行
    /// 会被配成同一行、标成浅色的次要差异。
    ignore_ws: bool,
    ignore_case: bool,
    /// 忽略行规则（R6）：命中的行整行不参与比较。`ignore_lines_text` 是界面上那份原文，
    /// `ignore_lines` 是编译好的规则表，两边同步。
    ignore_lines_text: String,
    ignore_lines: Option<std::sync::Arc<fc_core::LineMatcher>>,
    /// 忽略行规则弹层开着没有。
    lines_open: bool,
    /// 把次要差异当普通相同行（BC 的「忽略不重要差异」）。
    ignore_minor: bool,
    /// HTML 按内容比（O6）：开了就把 .html/.htm 摊成纯文本再逐行比，
    /// 关着就是源码比较。只对 html/htm 生效，别的文件没感觉。
    html_text: bool,
    /// 表格对齐（O5）：开着时 CSV / TSV 按主键把行配对再比，关着就是普通按行文本比较。
    table_mode: bool,
    /// 表格主键列（0 起，跟 Excel 的列号差 1）。
    table_key: usize,
    /// 表格数值容差：差在这个数以内算相同。
    table_tolerance: f64,
    /// 表格设置弹层开着，以及正在改哪个字段（0 = 主键列，1 = 容差，2 = 列映射，
    /// 3 = 忽略列，4 = 显示精度）。
    table_open: bool,
    table_field: usize,
    table_key_text: String,
    table_tol_text: String,
    /// 用户手写的列映射原文（`1:3, 3:1`，1 起）：表头改过名、自动配不上时靠它指。
    /// 空 = 自动（有表头按表头名配，否则按位置）。
    table_map_text: String,
    /// 不参与比较的列，原文 `3,5`（网格列号 1 起，M1）。
    table_hidden_text: String,
    /// 数值按显示精度判等的小数位原文，空 = 不看精度（M1）。
    table_prec_text: String,
    /// xlsx 看第几张工作表（0 起），以及这份工作簿的工作表名（多张时工具栏才出切换）。
    /// `sheet_for` 记着这份名单是为哪一对文件取的——换文件才归零，切表不归零。
    sheet_index: usize,
    sheet_names: Vec<String>,
    sheet_for: String,
    /// 每张工作表的差异行数（`(表名, 行数)`），后台算好供标签上标数字。
    /// `sheet_counts_key` 记着这批数字配的是哪一对文件 + 哪套表格设置，键变了就重数。
    sheet_counts: Vec<(String, usize)>,
    sheet_counts_key: String,
    /// 手动对齐过的行对 `(左行下标, 右行下标)`，从 0 数（O10）。重建视图时重新应用。
    pins: Vec<(usize, usize)>,
    /// 点了第一行、等着点第二行的「手动对齐」暂存位。
    pin_pick: Option<(Side, usize)>,
    /// 目录表格的排序：按哪一列、什么方向。点表头换列 / 再点同一列表头翻方向。
    dir_sort: (SortKey, bool),
    /// 正在等的「加入过滤」确认框（UX-61）：右键点了之后先问一句按哪种形状加。
    filter_pick: Option<FilterPick>,
    /// 正在等的删除确认框（UX-61）：回收站 / 直接删 / 含过滤项在这儿选。
    delete_confirm: Option<DeleteConfirm>,
    /// 目录列表的扁平视图：不展开树，把所有文件按相对路径铺成一列（BC 的 Flat View）。
    flat: bool,
    /// 后台扫描已经数到多少项（扫描 / 校验进度，状态行用它显示「还活着」）。
    scan_progress: Arc<std::sync::atomic::AtomicUsize>,
    /// 正在跑的那次比较的中止开关；「停止」按钮把它置位，扫描线程在每个目录、
    /// 每个待校验文件上检查它。
    cancel_scan: Option<Arc<AtomicBool>>,
    /// 正在生成 / 写出的比较报告（M4）；置位就放弃这次导出。
    exporting: Option<Arc<AtomicBool>>,
    /// 当前标签是「两个文件直接比」，没有目录会话，两侧就是路径框里的那两个文件。
    pair: bool,
    status: SharedString,
    busy: bool,
    /// 正在开着「选目录 / 选归档」对话框，防止连点开出好几个。
    picking: bool,
    /// 从主页点「比较文件夹 / 比较归档」进来时连着开两侧对话框：
    /// 左边选完自动接着选右边，省掉一次「选目录」。
    chain_pick: bool,
    /// 键盘上下移动时把选中的行滚进视野。
    tree_scroll: UniformListScrollHandle,
    /// 同一次物理点击会被分发多次（GPUI 的重复投递），记下上一次按下用于去重。
    last_press: Option<(std::time::Instant, usize, f32, f32)>,
    /// Bumped for every new scan so a slow reply from an older one is ignored.
    token: u64,
    /// 命令行第三个参数：扫描完成后直接选中这个相对路径。
    preselect: Option<String>,
    /// 目录表 / 文件差异视图。
    view: View,
    /// 目录表的筛选条件。
    filter: Filter,
    /// 筛选下拉的弹出位置（窗口坐标），`None` 表示收着。
    filter_menu: Option<(f32, f32)>,
    /// 手动指定的着色语言；`None` 表示按扩展名自动判定。
    lang_override: Option<Lang>,
    lang_menu: Option<(f32, f32)>,
    /// 标题栏「主题样式」下拉的弹出位置（窗口坐标），`None` 表示收着。
    theme_menu: Option<(f32, f32)>,
    /// 跨文件跳差异时记下方向：文件读完后自动滚到首处（或末处）差异。
    jump_after_load: Option<bool>,
    /// 写回后重读时，从「刚写过的这一行」往后找下一处（UX-01）。
    jump_after_load_line: Option<usize>,
    /// 外部改动触发的重读要拉回原位（R2），见 [`Restore`]。
    restore: Option<Restore>,
    /// 因为「写回 / 同步 / 复制」触发了重新加载时，加载完成要顶回状态行的那句提示。
    /// 否则 `view.summary()` 会把「写好了，可 Ctrl+Z」当场盖掉（BUG-09 / BUG-11）。
    pending_note: Option<SharedString>,
    /// 未保存的行改动（键是原始行号）与整段替换，和正在编辑的那一行。
    overrides: edit::Overrides,
    /// 还没 Ctrl+S 的改动可以按侧一步步撤回：左侧、右侧各一条栈。
    /// 每次动某一侧之前，把**这一侧**的旧状态压进去，另一侧不受影响。
    undo_edits: [Vec<edit::SideEdits>; 2],
    /// 按侧重做栈：刚被撤销的那一步压在这里，Ctrl+Y / Ctrl+Shift+Z 取回来。
    redo_edits: [Vec<edit::SideEdits>; 2],
    /// 网格（CSV / TSV / xlsx）里还没 Ctrl+S 的整份字节：两侧各一份「磁盘字节 + 所有格子改动」。
    /// 网格按路径读，所以在内存里改了格子就存到这儿，重画时优先用它。
    grid_bytes: [Option<Vec<u8>>; 2],
    /// 网格改动的撤销栈：每改一格，把**那一侧**改动前的整份字节压进去（`None`＝回到磁盘原文）。
    grid_undo: [Vec<Option<Vec<u8>>>; 2],
    /// 网格改动的重做栈，和 `grid_undo` 成对。
    grid_redo: [Vec<Option<Vec<u8>>>; 2],
    line_edit: Option<LineEdit>,
    /// 实时重比的防抖轮次：每敲一键 +1，只有最后那一次定时器到点才真重算（BUG-15）。
    live_epoch: usize,
    last_file_click: Option<(std::time::Instant, usize, Side)>,
    /// 目录表里上一次点中的行，用来认「双击」：单击只选中，双击才在新标签打开对比。
    last_row_click: Option<(std::time::Instant, usize, Side)>,
    /// 名称过滤框是否处于输入状态。
    filtering: bool,
    /// 过滤规则（通配），一行一条；`pattern::Patterns` 认空格 / 逗号 / 分号 / 换行当分隔符，
    /// 所以老的「一行空格隔开」照样能读，新的写法是可以一行一条地改。
    filter_text: String,
    /// 首页「快捷键」里改过的键位（动作 id → 键位串）；没改的按 `KEY_ACTIONS` 的默认值。
    keys: std::collections::BTreeMap<String, String>,
    /// 鼠标拖选的行锚点：按下时记住，拖过别的行就把选区拉到那儿，松手清掉。
    sel_drag: Option<usize>,
    /// 正在等用户按键的那个动作 id（首页点过它之后进入这个状态）。
    key_pick: Option<String>,
    /// 目录比较规则（智能 / 快速 / 校验和 / 强校验），跟着上次的选择走。
    rule: CompareRule,
    /// 「比较规则」下拉的展开位置（窗口坐标）；`None` 表示没开。
    rule_menu: Option<(f32, f32)>,
    /// 文件视图「比较方式」下拉的展开位置（UX-56）；`None` 表示没开。
    file_rule_menu: Option<(f32, f32)>,
    /// 右键「内容比较」的规则下拉（UX-57）；`None` 表示没开。
    verify_menu: Option<VerifyMenu>,
    /// 过滤弹层里的光标（行号, 该行内的字符列）：多行规则编辑靠它定位。
    filter_cursor: (usize, usize),
    /// 过滤弹层的选区锚点（不动的那端）；`None` 表示没选区。
    /// 有选区时打字 / 退格 / 粘贴都会先吃掉选中的部分，和正常输入框一样。
    filter_anchor: Option<(usize, usize)>,
    /// 过滤弹层里正按着左键划选：按下记锚点，划到哪光标跟到哪（和普通文本框一样）。
    filter_drag: bool,
    /// 过滤弹层每一行文字在窗口里的位置：渲染时由 canvas 记下，
    /// 鼠标点进某一行就能把光标落到点中的那个字符上（而不是永远跳到行尾）。
    filter_row_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// 目录列表那一块的实际矩形（右键点空白处要用它换算「点到第几行之后了」）。
    dir_list_box: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// 目录行的写操作与撤销栈。
    ops: Ops,
    /// 预览面板；Esc 关闭。
    preview: Option<Box<Preview>>,
    /// 十六进制视图当前的起始行，用来翻页和跳转。
    hex_start: usize,
    /// 顶部标签页；`active` 指向当前这一个。
    tabs: Vec<Tab>,
    active: usize,
    /// 语法着色开关（按扩展名判定语言）。
    syntax: bool,
    /// 右键菜单；`Esc` 或点别处关闭。
    menu: Option<Menu>,
    /// 「选为左侧比较」选中的绝对路径，等待与另一行配对。
    pending_left: Option<String>,
    /// 会话列表与最近一次比较，整体对应 `%APPDATA%\fcmp\session.json`。
    saved: store::Saved,
    /// 「主页」标签页开着：不显示任何比较，只摆新建入口和会话列表。
    home: bool,
    /// 会话面板是否打开。
    show_sessions: bool,
    /// 设置窗（独立窗口）是否开着（标题栏 `⚙` / `Ctrl+,`，见 `settings.rs`）。
    show_settings: bool,
    /// 设置窗句柄：`None` 表示没开。关窗后置回 `None`，下次点 `⚙` 重开。
    settings_window: Option<gpui::WindowHandle<gpui_kit::component::Root>>,
    /// 设置窗当前分类。
    settings_tab: settings::SettingsTab,
    /// 通用页三个 gpui-kit 下拉（语言 / 主题 / 比较规则），首开时建实体。
    lang_combo: Option<gpui::Entity<settings::ComboState>>,
    theme_combo: Option<gpui::Entity<settings::ComboState>>,
    rule_combo: Option<gpui::Entity<settings::ComboState>>,
    /// 关于页更新源下拉，同一个 gpui-kit Select 类型。
    source_combo: Option<gpui::Entity<settings::ComboState>>,
    /// 下拉实体的事件订阅，随宿主一起断。
    combo_subs: Vec<Subscription>,
    /// 会话面板里正在给当前比较起名字。
    naming: bool,
    /// 会话编辑表单：名字、两侧路径、过滤规则一起改（`None` = 没开）。
    session_form: Option<SessionForm>,
    name_text: String,
    /// 主页会话列表里被收起的组（组名：「已加星」「今天」「昨天」「2026-12-13」）。只在内存里，不落盘。
    home_closed: std::collections::HashSet<String>,
    /// 文件视图的行过滤与行号开关。
    line_filter: LineFilter,
    /// 表格真网格（R3）：各列宽度（px，按 `diff.columns` 下标）、选区（起/止 行列）、
    /// 当前格、横向偏移（像素）、正在拖的列（列号 + 按下时的 x）、正在拖选。
    grid_cols: Vec<f32>,
    /// 上面这套列宽属于哪个相对路径（空格表示还没量过）。换文件列宽要重量，
    /// 同一份文件（切标签回来、重启恢复、改规则重算）沿用——不能拿「刚重置过」
    /// 的审阅状态去猜，否则切回来永远是默认宽度（R3 补）。
    grid_cols_rel: String,
    grid_sel: Option<((usize, usize), (usize, usize))>,
    grid_cursor: (usize, usize),
    grid_x: f32,
    grid_drag: Option<(usize, f32, f32)>,
    grid_cell_drag: bool,
    /// 改完一格重比之后要落回的光标位置（`(行, 列)`）：重比会把光标打回 A1，
    /// 写回后得自己站回原处（`debug_after_load` 里取用一次即清）。
    grid_restore: Option<(usize, usize)>,
    /// 网格视图自己的滚动句柄（和文本视图分开，切换视图不互相带跑位置）。
    grid_scroll: UniformListScrollHandle,
    /// 网格列表区的几何（left, top, 半栏宽），canvas 每帧刷新：拖动框选按指针推行列。
    grid_geom: std::rc::Rc<std::cell::Cell<Option<(f32, f32, f32)>>>,
    /// 网格当前能横滚多远（px）：表格视图每帧刷，工具栏据此决定要不要出 ◀ ▶。
    grid_max: std::rc::Rc<std::cell::Cell<f32>>,
    /// 网格内查找的命中格 `(行, 列)` 与当前第几个（与文本视图的 `find_hits` 各算各的）。
    grid_hits: Vec<(usize, usize)>,
    grid_find_at: usize,
    /// 表格用真网格还是文本视图：Ctrl+G 切。网格看得清列，文本能行内编辑与写回。
    grid_text: bool,
    /// 结构视图（JSON / HTML / Word）的显示开关：Ctrl+D 只看差异、Ctrl+E 按层折叠（FMT-06）。
    struct_filter: fc_core::structview::Filter,
    /// 路径框的光标：字符下标（不是字节）。编辑时它决定插入点、退格删哪个字。
    path_caret: usize,
    /// 路径框的选区锚点（不动的那端，同为字符下标）：`None` 表示没有选区。
    path_anchor: Option<usize>,
    /// 路径框里正按着左键划选。
    path_drag: bool,
    /// 渲染时记下两个路径框的矩形（左 / 右）：点进去才能把光标落到点中的字符上。
    path_bounds: std::rc::Rc<std::cell::RefCell<[Option<gpui::Bounds<gpui::Pixels>>; 2]>>,
    /// 编辑时这半栏从第几个字符开始显示（长路径靠它把光标留在可见区）。
    path_shift: std::rc::Rc<std::cell::RefCell<[usize; 2]>>,
    /// 点进路径框那一刻的原文：Esc 退出编辑时原样还回去，编辑不落地。
    path_backup: Option<(Side, String)>,
    /// 正有文件从系统里拖在窗口上：记下指针落在哪半边，松开就放到那一侧。
    drop_side: Option<Side>,
    show_numbers: bool,
    /// 正文字号（px）：`Ctrl+滚轮` 调的档位，随会话存（R7）。
    font_px: f32,
    /// 自动换行（R7）：长行折到下一行，关着就按横向偏移看。
    wrap: bool,
    /// 分段显示：只列差异块及其上下文，中间的相同行折叠。
    sections_on: bool,
    /// 分段时差异块前后留几行相同行（3 / 5 / 10 / 0，随会话存）。
    context: usize,
    /// 已展开的相同行段：段起点 → **已经铺出多少行**。大段不一次全铺，一次 200 行。
    open_gaps: HashMap<usize, usize>,
    /// 差异跳转记住的位置（过滤后列表里的下标）。
    line_focus: usize,
    line_list: gpui::ListState,
    /// 这一帧算好的行表：列表逐项渲染共用一份（每项各算一遍会把一帧拖成十几遍）。
    rows_cache: RefCell<Option<Rc<Vec<SectionRow>>>>,
    /// 列表这一帧实际铺出来的可见行区间（`start..end`，可见行下标）。
    /// 行高不再一致（折行），按滚动锚点 + 视口高度算，比拿像素除行高可靠。
    line_view: Cell<(usize, usize)>,
    /// 表格模式钉住的表头行让掉了几行（N）：列表第 i 项其实是 `rows[i + N]`。
    /// 渲染时算一次存这儿，跳转/概览条拖拽按同一个偏移换回列表下标。
    list_skip: Cell<usize>,
    /// 鼠标正停在概览条的第几根刻度上（r45）：状态行临时改写成这一处的信息。
    hover_band: Option<usize>,
    /// 悬停前状态行的原文，鼠标移开照原样还回去。
    status_hold: Option<SharedString>,
    /// 文件视图查找条（Ctrl+F，r47）。
    find_open: bool,
    find_text: String,
    /// 命中的可见行下标（升序，二分查得着 → 判高亮不用每行扫一遍）。
    find_hits: Vec<usize>,
    /// 当前停在第几个命中（0 起）。
    find_at: usize,
    /// 换了文件 / 换了视图范围，命中表已经作废，等下一次 Enter 或改词重算。
    find_stale: bool,
    /// 上一次跳转顺手替用户做了什么（展开折叠段 / 切回「全部」），写在查找条上。
    /// 不放状态行：那行本来就被按钮挤得很窄，再加字就被裁掉了（r51）。
    find_note: String,
    /// 替换条（O7）：替换成什么、是否展开、键盘现在归哪个框。
    /// 替换只改内存里的 `overrides`，Ctrl+S 才写回文件 —— 跟行内编辑一套规矩。
    replace_open: bool,
    /// 键位速查浮层（F1）：整窗遮罩上列一张「干什么 → 按什么」的表。
    help_open: bool,
    replace_text: String,
    /// true = 键盘输入进替换框，false = 进查找框。
    replace_focus: bool,
    /// 书签（O7）：(侧, 该侧第几行, 文件相对路径)。按行号记，文件改了也能对上；
    /// 跨重启存在 `%APPDATA%\fcmp\bookmarks.json`。
    bookmarks: Vec<bookmarks::Mark>,
    /// 概览条拖动（r48）：在这条上按下后按住拖，指针离开这 13 px 也继续跟。
    band_drag: bool,
    /// 拖动开始时这份视图有多少视觉行（拖动期间不变，省得每个鼠标事件都重算）。
    band_drag_len: usize,
    /// 概览条在窗口里的位置（top / height，px），由 canvas 每帧 prepaint 刷新。
    band_geom: std::rc::Rc<std::cell::Cell<Option<(f32, f32)>>>,
    /// 文件视图横向移动的像素数：行太长时把行内文字整体左移，行号列不动，
    /// 左右两栏一起移，中线不动，所以两边的同一行永远对得上。
    x_shift: f32,
    /// 扫描完成后要重新展开的目录（切标签页、重启恢复时用）。
    pending_expanded: Vec<String>,
    /// 新建文件夹 / 重命名的输入弹窗。
    prompt: Option<Prompt>,
    /// 多选：Ctrl 点逐行加选、Shift 点整段选，批量复制 / 移动 / 删除都吃这一份。
    multi: Vec<String>,
    /// 多选属于哪一侧：左右是两个不同的文件系统，换到另一侧点就从头开始选。
    multi_side: Option<Side>,
    /// Shift 整段选的起点。
    multi_anchor: Option<String>,
    /// 另一侧（非活动侧）的选择（UX-62）：活动侧那一套仍在 `selected` / `multi` /
    /// `multi_anchor` 上，切侧时两套整套互换 —— 左右各选各的，互不冲掉。
    other_sel: SideSel,
    /// 文本视图的选区（UX-07）：起止都是**可见行**下标，`Shift+↑↓` / `Shift+点` 拉，
    /// `Ctrl+R/L` 只写选中这几段，`Esc` 取消。
    sel: Option<(usize, usize)>,
    /// 焦点侧（UX-07）：`Alt+←/→` 切的这一侧，决定 `F2` 编辑哪一栏，路径框那侧描边。
    focus_side: Option<Side>,
    /// 自动重新比较用的指纹：两侧根目录与选中文件的 (路径, 大小, 修改时间)。
    stamp: Vec<(String, u64, u64)>,
    /// 指纹里跟着一起探的展开目录（扫描那一刻的快照）。
    /// 展开 / 收起本身不算外部改动，所以探针集合只在扫描完成后更新，
    /// 否则「每展开一个目录就重扫一遍」。
    stamp_rels: Vec<String>,
    /// 扫描中按钮的闪烁相位：400ms 翻一次，让人一眼看出「后台还在跑」。
    scan_blink: bool,
    /// 文件视图的右键菜单。
    line_menu: Option<LineMenu>,
    /// 审阅进度（R1-3）：这份文件一共几处差异，以及这个数属于哪个文件。
    review_rel: Option<String>,
    review_total: Option<usize>,
    /// 「使两侧相同」的两步确认：`Some((以哪一侧为准, 会改动几处))`。
    /// 第一下只算清范围并换成确认态，第二下才真写字——一次同步会覆盖很多行，
    /// 不能点一下就动手。
    /// 「使两侧相同」的第一下：确认条要交代清楚改哪个方向、几处、几个文件、大约多少字节。
    sync_pending: Option<SyncPending>,
    /// 差异列表浮层（UX-04）：序号 + 类型 + 位置 + 首行摘要，点一行跳过去。
    diff_list_open: bool,
    /// 图片视图当前怎么看，以及算好的热力图。
    image_mode: ImageMode,
    heat: Option<HeatState>,
    /// 正在跑的归档写作业，以及等着跑的（多选批量时一件一件来，各自记一条撤销）。
    archive_run: Option<ArchiveRun>,
    archive_queue: Vec<Job>,
    archive_queue_label: String,
    archive_queue_preselect: Option<String>,
    /// 队列暂停（O7）：当前件做完就停，下一件等「继续」。
    archive_paused: bool,
    /// 目录侧搬运的队列（R2-4）：复制 / 移动 / 删除逐项做，项与项之间可暂停、可取消。
    /// 和归档队列共用 `archive_paused`、共用操作条上那组「暂停 / 继续 / 取消」。
    disk_plan: Option<DiskPlan>,
    /// 上次没做完的整批搬运（R4）：启动时从账本读出来，用户点「接着传」才动手。
    resume: Option<transfer_journal::Journal>,
    /// 搬运循环的代号：暂停再继续会起新循环，老循环看到代号变了就自己退出。
    disk_gen: u64,
    /// 「移动到归档」成功后要删掉的来源（目录侧，删了进撤销栈）。
    archive_after_delete: Vec<(PathBuf, Vec<String>)>,
    /// 插行 / 删行之后，文件重新读出来时把光标落在这个位置继续编辑。
    focus_after_load: Option<(Side, usize)>,
    /// 单实例：别的进程通过本机端口递过来的路径。
    incoming: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    /// 资源管理器右键菜单当前是否装着（写注册表比较慢，缓存下来）。
    menu_installed: bool,
    /// 检查更新 / 下载安装的状态（UX-52）：启动时静默查一次，主页那一行显示结果。
    update: update::State,
}

impl Focusable for Fcmp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// 概览条上的一根刻度：一处差异段。
/// `start` / `len` 是「可见行」里的位置（点击落地用），
/// `lo` / `hi` 是它在 `diff.lines` 里的行区间（画刻度用 —— 折叠起来的那一大段
/// 在可见行里只占 1 行，按可见行算比例会把整条概览条画歪）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HunkBand {
    start: usize,
    len: usize,
    lo: usize,
    hi: usize,
    kind: HunkKind,
}

/// 这一段差异是哪一类：两侧都改、只有左侧被删、只有右侧新增。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HunkKind {
    Changed,
    Removed,
    Added,
}

impl HunkKind {
    /// 概览条上的颜色：红 = 两侧都有改动，橙 = 左侧被删，绿 = 右侧新增。
    fn color(self) -> u32 {
        match self {
            HunkKind::Changed => 0x9c3b43,
            HunkKind::Removed => 0xc4703a,
            HunkKind::Added => 0x2f7d4c,
        }
    }

    /// 同一段里混着删和增，就当成「改动」。
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (HunkKind::Changed, _) | (_, HunkKind::Changed) => HunkKind::Changed,
            (HunkKind::Removed, HunkKind::Added) | (HunkKind::Added, HunkKind::Removed) => {
                HunkKind::Changed
            }
            _ => self,
        }
    }
}

impl Fcmp {
    fn new(cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let mut app = Self {
            focus,
            left_path: String::new(),
            right_path: String::new(),
            tab_name: String::new(),
            editing: None,
            session: None,
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            selected_side: None,
            file: None,
            pair: false,
            // 比较规则：默认「智能」——先比名称 / 大小 / 修改时间，对不上才逐块读内容。
            // 存盘里那档优先；环境变量只留给验收（强制某一档）。
            content: if std::env::var("FCMP_DIR_SHA").is_ok() {
                ContentMode::Sha
            } else if std::env::var("FCMP_DIR_CRC").is_ok() {
                ContentMode::Crc
            } else if std::env::var("FCMP_DIR_QUICK").is_ok() {
                ContentMode::Quick
            } else {
                ContentMode::Smart
            },
            crc: Arc::new(std::sync::Mutex::new(fc_core::CrcCache::load(
                crc_cache_path(),
            ))),
            scan_cache: fc_core::ScanStore::load(&scan_cache_path()),
            align: Align::Standard,
            ignore_ws: false,
            ignore_case: false,
            ignore_lines_text: String::new(),
            ignore_lines: None,
            lines_open: false,
            ignore_minor: std::env::var("FCMP_DEBUG_IGNORE_MINOR").is_ok(),
            html_text: false,
            table_mode: false,
            table_key: 0,
            grid_cols: Vec::new(),
            grid_cols_rel: String::new(),
            grid_sel: None,
            grid_cursor: (0, 0),
            grid_x: 0.0,
            grid_drag: None,
            grid_cell_drag: false,
            grid_restore: None,
            grid_scroll: UniformListScrollHandle::new(),
            grid_geom: std::rc::Rc::new(std::cell::Cell::new(None)),
            grid_max: std::rc::Rc::new(std::cell::Cell::new(0.0)),
            grid_hits: Vec::new(),
            grid_find_at: 0,
            grid_text: false,
            struct_filter: fc_core::structview::Filter::default(),
            table_tolerance: 0.0,
            table_open: false,
            table_field: 0,
            table_key_text: String::new(),
            table_tol_text: String::new(),
            table_map_text: String::new(),
            table_hidden_text: String::new(),
            table_prec_text: String::new(),
            sheet_index: 0,
            sheet_names: Vec::new(),
            sheet_for: String::new(),
            sheet_counts: Vec::new(),
            sheet_counts_key: String::new(),
            pins: Vec::new(),
            pin_pick: None,
            dir_sort: (SortKey::Name, true),
            filter_pick: None,
            delete_confirm: None,
            flat: false,
            scan_progress: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            cancel_scan: None,
            exporting: None,
            status: tr("填写左右路径后按回车或点「比较」").into(),
            busy: false,
            picking: false,
            chain_pick: false,
            tree_scroll: UniformListScrollHandle::new(),
            last_press: None,
            token: 0,
            preselect: None,
            view: View::Dir,
            filter: Filter::default(),
            filter_menu: None,
            lang_override: None,
            lang_menu: None,
            theme_menu: None,
            jump_after_load: None,
            jump_after_load_line: None,
            restore: None,
            pending_note: None,
            overrides: edit::Overrides::default(),
            undo_edits: [Vec::new(), Vec::new()],
            redo_edits: [Vec::new(), Vec::new()],
            grid_bytes: [None, None],
            grid_undo: [Vec::new(), Vec::new()],
            grid_redo: [Vec::new(), Vec::new()],
            line_edit: None,
            live_epoch: 0,
            last_file_click: None,
            last_row_click: None,
            // 开屏就把过滤框弹出来，纯粹给截图验收用（FCMP_DEBUG_FILTER_BOX=1）。
            filtering: std::env::var("FCMP_DEBUG_FILTER_BOX").is_ok(),
            filter_text: String::new(),
            keys: std::collections::BTreeMap::new(),
            key_pick: None,
            sel_drag: None,
            rule: CompareRule::Smart,
            rule_menu: None,
            file_rule_menu: None,
            verify_menu: None,
            filter_cursor: (0, 0),
            filter_anchor: None,
            filter_drag: false,
            filter_row_bounds: Rc::new(RefCell::new(Vec::new())),
            dir_list_box: Rc::new(Cell::new(None)),
            ops: Ops::persistent(),
            preview: None,
            hex_start: 0,
            tabs: vec![Tab::default()],
            active: 0,
            syntax: true,
            menu: None,
            pending_left: None,
            saved: store::Saved::default(),
            home: false,
            show_sessions: false,
            show_settings: false,
            settings_window: None,
            settings_tab: settings::SettingsTab::default(),
            lang_combo: None,
            theme_combo: None,
            rule_combo: None,
            source_combo: None,
            combo_subs: Vec::new(),
            naming: false,
            session_form: None,
            name_text: String::new(),
            home_closed: std::collections::HashSet::new(),
            line_filter: LineFilter::All,
            path_caret: 0,
            path_anchor: None,
            path_drag: false,
            path_bounds: std::rc::Rc::new(std::cell::RefCell::new([None, None])),
            path_shift: std::rc::Rc::new(std::cell::RefCell::new([0, 0])),
            path_backup: None,
            show_numbers: true,
            font_px: FONT_DEFAULT,
            wrap: false,
            sections_on: true,
            context: SECTION_CONTEXT,
            open_gaps: HashMap::new(),
            line_focus: 0,
            line_list: gpui::ListState::new(0, gpui::ListAlignment::Top, px(600.0)),
            rows_cache: RefCell::new(None),
            line_view: Cell::new((0, 0)),
            list_skip: Cell::new(0),
            hover_band: None,
            status_hold: None,
            find_open: false,
            find_text: String::new(),
            find_hits: Vec::new(),
            find_at: 0,
            find_stale: false,
            find_note: String::new(),
            replace_open: false,
            help_open: false,
            replace_text: String::new(),
            replace_focus: false,
            bookmarks: crate::bookmarks::load(),
            band_drag: false,
            band_drag_len: 0,
            band_geom: std::rc::Rc::new(std::cell::Cell::new(None)),
            x_shift: 0.0,
            pending_expanded: Vec::new(),
            prompt: None,
            multi: Vec::new(),
            multi_side: None,
            multi_anchor: None,
            other_sel: SideSel::default(),
            sel: None,
            focus_side: None,
            stamp: Vec::new(),
            stamp_rels: Vec::new(),
            scan_blink: false,
            line_menu: None,
            review_rel: None,
            review_total: None,
            sync_pending: None,
            diff_list_open: false,
            image_mode: ImageMode::Side,
            heat: None,
            archive_run: None,
            archive_queue: Vec::new(),
            archive_queue_label: String::new(),
            archive_paused: false,
            disk_plan: None,
            resume: None,
            disk_gen: 0,
            archive_queue_preselect: None,
            archive_after_delete: Vec::new(),
            focus_after_load: None,
            incoming: None,
            menu_installed: false,
            drop_side: None,
            update: update::State {
                // 一进来「关于」就有日志可看：本版本自带的那段（编进二进制，离线也有）
                notes: update::local_notes(),
                ..update::State::default()
            },
        };
        // 会话列表和上次的路径一起读进来。
        app.saved = store::load();
        // 上次没做完的整批搬运（R4）：账本还在就摆到工具栏上等用户决定接着传还是丢掉。
        app.resume = transfer_journal::load();
        // 更新源偏好只有一处用处（清单的尝试顺序），读盘时顺手装进 `update`
        update::set_source_pref(&app.saved.update_source);
        // 界面语言：上次的选择；`FCMP_LANG=zh|en` 可临时盖掉（验收 / 脚本用）。
        if let Some(lang) = i18n::Lang::of(&app.saved.lang) {
            i18n::set_lang(lang);
        }
        if let Ok(fill) = std::env::var("FCMP_LANG")
            && let Some(lang) = i18n::Lang::of(&fill)
        {
            i18n::set_lang(lang);
        }
        // 过滤框跟着上次的规则走（下面那个 `FCMP_DEBUG_FILTER_TEXT` 会再盖一次）。
        // 老会话里的 `!bin` 是当年「排除」的写法，UX-26 之后 `!` 成了字面字符，
        // 这里顺手迁成 `bin`，不然 bin / obj / output 会重新挤进列表（UX-39）。
        app.filter_text = pattern::migrate_bangs(&app.saved.filter);
        // 分段上下文行数也跟着上次走（旧会话文件没有这一项时默认 3）。
        if CONTEXT_CHOICES.contains(&app.saved.context) {
            app.context = app.saved.context;
        }
        // 文件视图的显示范围也跟着上次走：上次选了「仅差异」，这次打开还是「仅差异」。
        if let Some(filter) = line_filter_of(&app.saved.line_filter) {
            app.line_filter = filter;
        }
        // 首页改过的快捷键也照上次用。
        app.keys = app.saved.keys.clone();
        // 目录比较规则也跟着上次那一档；验收用的环境变量优先，不被存盘盖掉。
        if let Some(rule) = CompareRule::of(&app.saved.compare_rule) {
            app.rule = rule;
        }
        // 一次性迁移：老存档里的「快速」是「只比大小 + 时间就下结论」的那个旧口径，
        // 现在改成「扫描只筛疑似、结论由内容规则定」，所以把它挪到「智能」。迁过一次
        // 就打标记，之后用户自己再挑「快速」不会再被改。
        if !app.saved.rule_migrated {
            if app.rule == CompareRule::Fast {
                app.rule = CompareRule::Smart;
            }
            app.saved.rule_migrated = true;
            app.saved.compare_rule = app.rule.key().to_string();
        }
        if std::env::var("FCMP_DIR_SHA").is_err()
            && std::env::var("FCMP_DIR_CRC").is_err()
            && std::env::var("FCMP_DIR_QUICK").is_err()
        {
            app.content = app.rule.content();
        }
        // 主题跟着上次的选择走（`light` 才开明色，其余都是暗色）。
        theme::set_light(app.saved.theme == "light");
        // 截图 / 验收用：`FCMP_DEBUG_THEME=light|dark` 直接定住主题。
        match std::env::var("FCMP_DEBUG_THEME").as_deref() {
            Ok("light") => {
                theme::set_light(true);
                app.saved.theme = "light".to_string();
            }
            Ok("dark") => {
                theme::set_light(false);
                app.saved.theme = String::new();
            }
            _ => {}
        }
        // 资源管理器右键菜单装没装，开窗时看一次就够。
        app.menu_installed = shellmenu::is_installed();
        // 截图 / 验收用：`FCMP_DEBUG_SHELL=install|uninstall|visible-on|visible-off`。
        match std::env::var("FCMP_DEBUG_SHELL").as_deref() {
            Ok("install") => {
                let _ = shellmenu::install();
                app.menu_installed = shellmenu::is_installed();
            }
            Ok("uninstall") => {
                let _ = shellmenu::uninstall();
                app.menu_installed = shellmenu::is_installed();
            }
            // `FCMP_DEBUG_SHELL=visible-on|<名字>` / `visible-off`：验收「与 X 比较」的标题。
            // 走 `accept_paths` 那条真实链路：埋下左侧之后，后面存会话时也不会把它冲掉。
            Ok(spec) if spec.starts_with("visible-on") => {
                if let Some(name) = spec.split_once(':').map(|(_, name)| name) {
                    app.accept_paths(vec![format!("left\t{name}")], cx);
                }
            }
            Ok("visible-off") => shellmenu::set_anchor(None),
            _ => {}
        }

        // 截图 / 验收用：`FCMP_DEBUG_FILTER_TEXT=*.rs` 预填过滤框。
        // `FCMP_DEBUG_FILTER_INCLUDE` 已废弃（UX-26：过滤统一「命中即排除」），
        // 旧脚本设了也不再有效。
        if let Ok(text) = std::env::var("FCMP_DEBUG_FILTER_TEXT") {
            app.filter_text = text;
        }
        // 截图 / 验收用：`FCMP_DEBUG_TABLE=1:0.01` 直接开表格对齐（列从 1 数）。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_TABLE") {
            let mut parts = spec.split(':');
            let key = parts
                .next()
                .and_then(|text| text.trim().parse::<usize>().ok())
                .unwrap_or(1);
            let tolerance = parts
                .next()
                .and_then(|text| text.trim().parse::<f64>().ok())
                .unwrap_or(0.0);
            app.table_mode = true;
            app.table_key = key.max(1) - 1;
            app.table_tolerance = tolerance.abs();
        }
        // 截图 / 验收用：`FCMP_DEBUG_TABLE_MAP=1:3,3:1` 直接带上手工列映射（1 起）。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_TABLE_MAP")
            && !parse_table_map(&spec).is_empty()
        {
            app.table_mode = true;
            app.table_map_text = spec.trim().to_string();
        }
        // 截图 / 验收用：`FCMP_DEBUG_TABLE_OPEN=1` 直接摆开表格设置弹层（光标停在列映射那行）。
        if std::env::var("FCMP_DEBUG_TABLE_OPEN").is_ok() {
            app.table_open = true;
            app.table_field = 2;
            app.table_key_text = (app.table_key + 1).to_string();
            app.table_tol_text = format!("{}", app.table_tolerance);
        }
        let args: Vec<String> = std::env::args().skip(1).collect();
        // 资源管理器递过来的两个动词（`--left` / `--with`）各自带上路径。
        let verbatim = instance::launch_lines(&args);
        let verbs = verbatim.iter().any(|line| line.contains('\t'));
        if !verbs && args.len() >= 2 {
            app.left_path = args[0].clone();
            app.right_path = args[1].clone();
            app.preselect = args.get(2).cloned();
            app.start_scan(cx);
        } else if !app.saved.tabs.is_empty() {
            // 上次开着的标签页全部摆回来，停在原来选中的那一个。
            app.tabs = app
                .saved
                .tabs
                .iter()
                .map(|rec| Tab {
                    left: rec.left.clone(),
                    right: rec.right.clone(),
                    name: rec.name.clone(),
                    selected: if rec.selected.trim().is_empty() {
                        None
                    } else {
                        Some(rec.selected.clone())
                    },
                    expanded: rec.expanded.clone(),
                    blank: rec.left.trim().is_empty() && rec.right.trim().is_empty(),
                    pins: rec.pins.clone(),
                    // 标签页自己的规则：重启回来还是这套忽略选项 / 过滤（O12）。
                    rules: rec.rules.clone().unwrap_or_default(),
                    grid_cols: rec.grid_cols.clone(),
                    grid_cols_rel: rec.grid_cols_rel.clone(),
                    // 重启回来是另一进程的事：没有内存里的扫描结果，切到这个标签要正常扫。
                    cache: None,
                })
                .collect();
            app.active = app.saved.tab.min(app.tabs.len().saturating_sub(1));
            let tab = app.tabs[app.active].clone();
            app.left_path = tab.left;
            app.right_path = tab.right;
            app.tab_name = tab.name;
            app.preselect = tab.selected;
            app.pending_expanded = tab.expanded.clone();
            // 列宽跟它属于的那份文件一起恢复：重启回来还是上次拖开的宽度（R3）。
            app.grid_cols = tab.grid_cols.clone();
            app.grid_cols_rel = tab.grid_cols_rel.clone();
            // 恢复标签页时连它的规则一起换上（O12）。
            app.apply_rules(&tab.rules);
            if !app.left_path.trim().is_empty() && !app.right_path.trim().is_empty() {
                app.start_scan(cx);
            }
        } else if !app.saved.left.trim().is_empty() && !app.saved.right.trim().is_empty() {
            // 没有参数时恢复上一次的比较，接着上次的路径干。
            app.left_path = app.saved.left.clone();
            app.right_path = app.saved.right.clone();
            if !app.saved.selected.trim().is_empty() {
                app.preselect = Some(app.saved.selected.clone());
            }
            // 上次这对路径用过的规则也恢复（O12）：重启后不用重新勾忽略选项。
            if let Some(rules) = app.saved.rules_of(&app.saved.left, &app.saved.right) {
                app.apply_rules(&rules);
            }
            app.start_scan(cx);
        }
        // 单实例：占住端口，之后再有 fcmp-gpui 起来就把路径递到这里。
        app.incoming = instance::listen();
        app.start_incoming(cx);
        // 启动参数是资源管理器的动词，直接摆成这个比较。
        if verbs {
            app.accept_paths(verbatim, cx);
        }
        // 手里没有任何要看的比较（没参数、也没恢复出两侧路径）时，落在「主页」上：
        // 新建入口和会话列表都在那儿，不用再去猜右上角那个「会话」按钮。
        app.home = app.left_path.trim().is_empty()
            && app.right_path.trim().is_empty()
            && app.preview.is_none()
            && app
                .saved
                .tabs
                .iter()
                .all(|rec| rec.left.trim().is_empty() && rec.right.trim().is_empty());
        // 截图 / 验收用：`FCMP_DEBUG_DROP=left|<路径>` 把路径当成从系统里拖到该侧，
        // `left|A|B` 是一次丢两个，多段用 `;;` 隔开（等于连拖几次）。它走的是
        // `on_drop` 之后同一个 `drop_into`，验的是「落下来怎么比」，不是 OLE 那层。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_DROP") {
            for part in spec.split(";;") {
                let mut pieces = part.split('|');
                let side = if pieces.next().unwrap_or("").trim() == "right" {
                    Side::Right
                } else {
                    Side::Left
                };
                let paths: Vec<std::path::PathBuf> = pieces
                    .map(|path| std::path::PathBuf::from(path.trim()))
                    .filter(|path| !path.as_os_str().is_empty())
                    .collect();
                if !paths.is_empty() {
                    app.drop_into(paths, side, cx);
                }
            }
        }
        app.sync_tab();
        app.start_watch(cx);
        // 启动后静默查一次新版（UX-52）：网络不通、仓库里还没有 release 都不打扰用户，
        // 只在主页那一行留下「已是最新」或「有新版本」。
        // 调试钩子摆了假状态时不查：真查完会把假状态盖掉（截图验收就没法截了）。
        if std::env::var("FCMP_DEBUG_UPDATE").is_err() {
            app.start_update_check(false, cx);
        }
        app
    }

    /// 单实例通道：别的进程递来的路径当成用户在资源管理器里点的。
    fn start_incoming(&mut self, cx: &mut Context<Self>) {
        let Some(rx) = self.incoming.take() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                let mut batch: Vec<String> = Vec::new();
                while let Ok(mut lines) = rx.try_recv() {
                    batch.append(&mut lines);
                }
                if batch.is_empty() {
                    continue;
                }
                let alive = this
                    .update(cx, |this, cx| this.accept_paths(batch, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// 资源管理器递来的一批「动词 + 路径」：`left` 埋锚点，`with` 与锚点配对，
    /// 不带动词的路径先排队，等第二个来就比。
    fn accept_paths(&mut self, lines: Vec<String>, cx: &mut Context<Self>) {
        let mut paired = false;
        for line in lines {
            // 不带路径的再次启动：只把窗口叫到前台，不多开窗口。
            if line == "focus" {
                cx.activate(true);
                continue;
            }
            if let Some(path) = line.strip_prefix("left\t") {
                self.pending_left = Some(path.to_string());
                self.status = trf(format!(
                    "已把 {path} 记为左侧：去{}里对另一项点「{}」",
                    shellmenu::platform_label(),
                    with_legend(Some(anchor_name(path)))
                ))
                .into();
            } else if let Some(path) = line.strip_prefix("with\t") {
                match self.pending_left.take() {
                    Some(left) => {
                        self.open_pair(left, path.to_string(), cx);
                        paired = true;
                    }
                    None => {
                        self.status =
                            trf(format!("还没有左侧比较项：先对 {path} 点「{PICK_LEGEND}」"))
                                .into();
                    }
                }
            } else {
                match self.pending_left.take() {
                    Some(left) => {
                        self.open_pair(left, line.clone(), cx);
                        paired = true;
                    }
                    None => {
                        self.pending_left = Some(line.clone());
                        self.status =
                            trf(format!("已把 {line} 记为左侧，再给一个路径就开始比较")).into();
                    }
                }
            }
        }
        // 菜单第二项的标题跟着左侧走：「与 <左侧名字> 比较」；没有左侧就藏起来。
        shellmenu::set_anchor(self.pending_left.as_deref().map(anchor_name));
        if !paired {
            cx.notify();
        }
    }

    /// 从系统里拖进来的路径：一个就换指针那半边，两个就左一个右一个。
    /// 拖进来之后要看到目录内容：从文件视图退回去，别把上一次的文件留在屏幕上。
    fn leave_file_view(&mut self) {
        if self.view != View::Dir || self.file.is_some() {
            self.view = View::Dir;
            self.file = None;
            self.overrides.clear();
            self.line_edit = None;
            self.pins.clear();
            self.pin_pick = None;
            self.sync_pending = None;
            self.hex_start = 0;
        }
    }

    fn drop_into(&mut self, paths: Vec<std::path::PathBuf>, side: Side, cx: &mut Context<Self>) {
        // 正在编辑、还没保存：这一投会把未保存的行冲掉，先挡住，别悄悄丢用户的东西。
        if self.line_edit.is_some() {
            self.status = tr("这一行还没保存：先 Ctrl+S 保存或 Esc 取消，再拖进来").into();
            cx.notify();
            return;
        }
        let other_side = if side == Side::Left {
            self.right_path.clone()
        } else {
            self.left_path.clone()
        };
        let Some(plan) = dropzone::plan(&paths, side == Side::Left, &other_side) else {
            self.status = tr("拖过来的东西本机找不到，没法比较").into();
            cx.notify();
            return;
        };
        if let Ok(log) = std::env::var("FCMP_DEBUG_DROP_LOG") {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                let _ = writeln!(
                    file,
                    "side={:?} cur=({:?},{:?}) plan=({:?},{:?}) note={:?}",
                    side, self.left_path, self.right_path, plan.left, plan.right, plan.note
                );
            }
        }
        if !plan.one_sided() {
            // 两个路径：当成一次新建比较（当前标签是空白页就就地用它）。
            let same = plan.left.trim() == self.left_path.trim()
                && plan.right.trim() == self.right_path.trim();
            // 就是现在这对路径：不放空话，直接重扫一遍，把目录内容刷新出来。
            self.leave_file_view();
            if same {
                self.start_scan(cx);
                self.status = tr("就是这对路径，已重新扫描").into();
                return;
            }
            self.open_pair(plan.left, plan.right, cx);
            if let Some(note) = plan.note {
                self.status = note.into();
            }
            return;
        }
        // 一个路径：换这一侧，另一侧按规则配好（目录配目录、文件配同名）。
        // 两侧都按 plan 落：`note` 里说的调整（把文件侧换成目录、给文件侧配同名）
        // 就是 plan 对另一侧做的改动，不能只写落下来那一侧。
        let dropped = if side == Side::Left {
            plan.left.clone()
        } else {
            plan.right.clone()
        };
        if !plan.left.trim().is_empty() {
            self.left_path = plan.left.clone();
        }
        if !plan.right.trim().is_empty() {
            self.right_path = plan.right.clone();
        }
        self.pending_expanded.clear();
        self.editing = None;
        self.path_backup = None;
        // 落下来的可能是目录：先退回目录视图，否则屏幕上还挂着上一次的文件比较。
        self.leave_file_view();
        let other_empty = if side == Side::Left {
            self.right_path.trim().is_empty()
        } else {
            self.left_path.trim().is_empty()
        };
        if other_empty {
            // 另一侧还没有路径：先离开主页把这一侧摆出来，等第二个路径。
            self.home = false;
            self.view = View::Dir;
            self.status = trf(format!(
                "已把 {} 放到{}：另一侧还没有路径，再拖一个过来",
                tail_path(&dropped, 40),
                if side == Side::Left {
                    tr("左侧")
                } else {
                    tr("右侧")
                }
            ))
            .into();
            self.persist();
            cx.notify();
            return;
        }
        self.start_scan(cx);
        if let Some(note) = plan.note {
            self.status = note.into();
        }
    }

    /// 拿一对路径开一个比较：当前标签是空白页就就地用它，否则新开一个。
    fn open_pair(&mut self, left: String, right: String, cx: &mut Context<Self>) {
        self.sync_tab();
        if !self
            .tabs
            .get(self.active)
            .map(|tab| tab.blank)
            .unwrap_or(true)
        {
            self.tabs.push(Tab {
                blank: true,
                rules: default_rules(),
                ..Default::default()
            });
            self.active = self.tabs.len() - 1;
            self.reset_compare();
            // 新标签是空白的：名字也清掉，别把上一个会话的名字带过来（UX-50）。
            self.tab_name.clear();
            // 新比较一律从默认规则起步（过滤框预置构建产物），别把上一对的规则带过来。
            self.apply_rules(&default_rules());
        }
        self.left_path = left;
        self.right_path = right;
        self.preselect = None;
        self.pending_expanded.clear();
        self.editing = None;
        self.status = tr("开始比较…").into();
        self.start_scan(cx);
    }

    /// 顶栏 / 标题栏的「明色 · 暗色」快捷键：在两者之间翻，选择记进会话文件。
    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let light = !theme::is_light();
        theme::set_light(light);
        self.saved.theme = if light { "light" } else { "dark" }.to_string();
        self.status = if light {
            tr("已切到明色主题")
        } else {
            tr("已切回暗色主题")
        }
        .into();
        self.persist();
        cx.notify();
    }

    /// 主题选择：`system` / `light` / `dark`。老会话文件里空串是「暗色」。
    fn theme_setting(&self) -> &'static str {
        match self.saved.theme.as_str() {
            "light" => "light",
            "system" => "system",
            _ => "dark",
        }
    }

    /// 换主题：写进会话文件后立刻重画。`system` 不在这里定明暗，
    /// 交给 `render` 每帧按窗口外观校准（系统换主题能当场跟上）。
    fn set_theme_setting(&mut self, value: &'static str, cx: &mut Context<Self>) {
        self.saved.theme = value.to_string();
        if value != "system" {
            theme::set_light(value == "light");
        }
        self.status = match value {
            "system" => tr("主题：跟随系统"),
            "light" => tr("已切到明色主题"),
            _ => tr("已切回暗色主题"),
        }
        .into();
        self.persist();
        cx.notify();
    }

    /// 主题样式按钮的图标：跟随系统是半明半暗，明色是太阳，暗色是月亮。
    fn theme_glyph(&self) -> &'static str {
        match self.theme_setting() {
            "light" => "☀",
            "system" => "◐",
            _ => "☾",
        }
    }

    /// 某个动作现在用的键位：首页改过就用改过的，没改过用默认。
    fn binding(&self, id: &str) -> String {
        self.keys
            .get(id)
            .cloned()
            .unwrap_or_else(|| default_key(id).to_string())
    }

    /// 悬停提示：动作名 + 当前键位，「重新比较（F5）」这样。首页把键位改掉了，
    /// 提示跟着改成新键位，不用维护两份文案（UX-50）。
    fn tip(&self, label: &str, action: &str) -> String {
        let key = pretty_key(&self.binding(action));
        if key.is_empty() {
            label.to_string()
        } else {
            trf(format!("{label}（{key}）"))
        }
    }

    /// 这个键位串对应哪个动作（首页把两个动作改成同一个键位时，按表里靠前的那个走）。
    fn key_action(&self, combo: &str) -> Option<&'static str> {
        if combo.is_empty() {
            return None;
        }
        KEY_ACTIONS
            .iter()
            .find(|(id, ..)| self.binding(id) == combo)
            .map(|(id, _, _)| *id)
    }

    /// 执行一个「可自定义」的动作。返回 false 表示当前上下文用不了，键位继续往下走。
    fn run_key(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        match id {
            "adopt_right" => {
                if !matches!(self.file, Some(FileView::Lines { .. })) {
                    return false;
                }
                if self.sel.is_some() {
                    self.apply_selection(Side::Right, cx);
                } else {
                    self.adopt_current(Side::Right, cx);
                }
                true
            }
            "adopt_left" => {
                if !matches!(self.file, Some(FileView::Lines { .. })) {
                    return false;
                }
                if self.sel.is_some() {
                    self.apply_selection(Side::Left, cx);
                } else {
                    self.adopt_current(Side::Left, cx);
                }
                true
            }
            "save" => {
                self.save_edits(cx);
                true
            }
            "undo" => {
                self.undo(cx);
                true
            }
            "redo" => {
                self.redo(cx);
                true
            }
            "find" => {
                if !self.findable() {
                    return false;
                }
                if self.find_open {
                    self.close_find(cx);
                } else {
                    self.open_find(false, cx);
                }
                true
            }
            "next_diff" => {
                if !matches!(self.file, Some(FileView::Lines { .. })) {
                    return false;
                }
                self.jump_line(true, cx);
                true
            }
            "prev_diff" => {
                if !matches!(self.file, Some(FileView::Lines { .. })) {
                    return false;
                }
                self.jump_line(false, cx);
                true
            }
            "refresh" => {
                self.status = tr("重新扫描…").into();
                self.start_scan(cx);
                true
            }
            "theme" => {
                self.toggle_theme(cx);
                true
            }
            "pin_line" => {
                if !matches!(self.file, Some(FileView::Lines { .. })) {
                    return false;
                }
                self.pin_current_line(cx);
                true
            }
            _ => false,
        }
    }

    /// 首页「快捷键」里点了某一项之后，等用户按下新键位。
    /// 返回 true 表示这次按键已经被这次改键吃掉了。
    fn key_pick_input(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.key_pick.clone() else {
            return false;
        };
        if keystroke.key == "escape" {
            self.key_pick = None;
            self.status = tr("已取消改键").into();
            cx.notify();
            return true;
        }
        // Backspace / Delete：恢复这个动作的默认键位。
        if matches!(keystroke.key.as_str(), "backspace" | "delete") {
            self.keys.remove(&id);
            self.key_pick = None;
            let label = KEY_ACTIONS
                .iter()
                .find(|(action, ..)| *action == id)
                .map(|(_, label, _)| *label)
                .unwrap_or(id.as_str());
            self.status = trf(format!("「{label}」已恢复默认：{}", default_key(&id))).into();
            self.persist();
            cx.notify();
            return true;
        }
        let combo = combo_of(keystroke);
        if combo.is_empty() {
            return true;
        }
        // 同一个键位只能挂一个动作：撞上了就提示，不偷偷把别人顶掉。
        if let Some((other, label, _)) = KEY_ACTIONS
            .iter()
            .find(|(action, ..)| *action != id && self.binding(action) == combo)
        {
            let _ = other;
            self.status = trf(format!(
                "{combo} 已经给了「{label}」，换一个键位，或先把它改掉"
            ))
            .into();
            cx.notify();
            return true;
        }
        self.keys.insert(id.clone(), combo.clone());
        self.key_pick = None;
        let label = KEY_ACTIONS
            .iter()
            .find(|(action, ..)| *action == id)
            .map(|(_, label, _)| *label)
            .unwrap_or(id.as_str());
        self.status = trf(format!("「{label}」已改成 {combo}")).into();
        self.persist();
        cx.notify();
        true
    }

    /// 顶栏「右键菜单」：装 / 卸资源管理器里的两个动词（只写 HKCU）。
    fn toggle_menu(&mut self, cx: &mut Context<Self>) {
        let result = if self.menu_installed {
            shellmenu::uninstall()
        } else {
            shellmenu::install()
        };
        match result {
            Ok(()) => {
                self.menu_installed = !self.menu_installed;
                self.status = if self.menu_installed {
                    trf(format!(
                        "已加进右键菜单：先对一项点「{PICK_LEGEND}」，再对另一项点「{}」",
                        with_legend(self.pending_left.as_deref().map(anchor_name))
                    ))
                    .into()
                } else {
                    trf(format!("已从{}菜单移除", shellmenu::platform_label())).into()
                };
                shellmenu::set_anchor(if self.menu_installed {
                    self.pending_left.as_deref().map(anchor_name)
                } else {
                    None
                });
            }
            Err(err) => self.status = err.into(),
        }
        cx.notify();
    }

    /// 两个路径的指纹：目录看自身 mtime，文件看大小 + mtime，任一项变了就重扫。
    // ====================================================================
    // ==== 4 生命周期 · 会话 · 持久化 · 标签页 ====
    // ====================================================================
    fn stamp_now(&self) -> Vec<(String, u64, u64)> {
        let mut out = Vec::new();
        let mut probe = |path: PathBuf| {
            if let Ok(meta) = std::fs::metadata(&path) {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|dur| dur.as_nanos() as u64)
                    .unwrap_or(0);
                out.push((path.to_string_lossy().to_string(), meta.len(), mtime));
            }
        };
        for side in [Side::Left, Side::Right] {
            if let Some(base) = self.base(side) {
                probe(base.clone());
                // 再看一眼展开着的目录：里面增删文件，目录的 mtime 就会变。
                // 这里**不能**把当前选中的文件放进来——选中只是一次点击，
                // 不是外部改动，放进来就会「点一行、两秒后整棵树重扫一遍」，
                // 展开状态和滚动位置全被打断（表现成「只能展开前几个目录」）。
                if base.is_dir() {
                    for rel in &self.stamp_rels {
                        probe(base.join(rel));
                    }
                }
            }
        }
        out
    }

    /// 重新记一次指纹：探针集合跟着当前的展开状态一起换新。
    fn refresh_stamp(&mut self) {
        let mut rels = expanded_list(&self.expanded);
        rels.sort();
        rels.truncate(512);
        self.stamp_rels = rels;
        self.stamp = self.stamp_now();
    }

    /// 自动重新比较：每 2 秒探一次指纹，外部改动就重扫一遍，展开状态和选中行都保留。
    fn start_watch(&self, cx: &mut Context<Self>) {
        if std::env::var("FCMP_NO_WATCH").is_ok() {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let tick = this.update(cx, |this, cx| {
                    // 有未保存的改动就顺手记进草稿，崩了也丢不了（R8）。
                    this.remember_draft();
                    if this.session.is_none() || this.busy {
                        return false;
                    }
                    // 正在编辑就不打断，免得把未保存的行冲掉。
                    if this.line_edit.is_some() || !this.overrides.is_empty() {
                        return false;
                    }
                    let now = this.stamp_now();
                    if now == this.stamp {
                        return false;
                    }
                    this.refresh_stamp();
                    this.status = tr("检测到外部改动，正在重新比较…").into();
                    this.pending_expanded = expanded_list(&this.expanded);
                    this.preselect = this.selected.clone();
                    this.start_scan(cx);
                    true
                });
                if tick.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// 把「上次比较 + 标签页 + 会话列表」写回磁盘。
    fn persist(&self) {
        self.remember_draft();
        let tabs: Vec<store::TabRec> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| {
                // 活动标签页用内存里的最新状态（展开的目录、规则、名字可能刚变过）。
                let (left, right, name, selected, expanded, pins, rules, grid_cols, grid_cols_rel) =
                    if ix == self.active {
                        (
                            self.left_path.clone(),
                            self.right_path.clone(),
                            self.tab_name.clone(),
                            self.selected.clone().unwrap_or_default(),
                            expanded_list(&self.expanded),
                            self.pins.clone(),
                            self.current_rules(),
                            self.grid_cols.clone(),
                            self.grid_cols_rel.clone(),
                        )
                    } else {
                        (
                            tab.left.clone(),
                            tab.right.clone(),
                            tab.name.clone(),
                            tab.selected.clone().unwrap_or_default(),
                            tab.expanded.clone(),
                            tab.pins.clone(),
                            tab.rules.clone(),
                            tab.grid_cols.clone(),
                            tab.grid_cols_rel.clone(),
                        )
                    };
                store::TabRec {
                    left,
                    right,
                    name,
                    selected,
                    expanded,
                    pins,
                    rules: Some(rules),
                    grid_cols,
                    grid_cols_rel,
                }
            })
            .collect();
        // 资源管理器里「与 <左侧名字> 比较」只在有左侧时露出来。
        shellmenu::set_anchor(self.pending_left.as_deref().map(anchor_name));
        // 当前这对路径的规则也一起写回它的会话条目：重启后从会话打开还是这套规则（O12）。
        let rules = self.current_rules();
        let mut sessions = self.saved.sessions.clone();
        let (cur_left, cur_right) = (self.left_path.trim(), self.right_path.trim());
        if let Some(item) = sessions
            .iter_mut()
            .find(|item| item.left == cur_left && item.right == cur_right)
        {
            item.rules = Some(rules);
        }
        store::save(&store::Saved {
            left: self.left_path.clone(),
            right: self.right_path.clone(),
            selected: self.selected.clone().unwrap_or_default(),
            tabs,
            tab: self.active,
            sessions,
            theme: self.saved.theme.clone(),
            // 过滤规则一起存：重启后照旧生效，不用每次重敲。
            filter: self.filter_text.clone(),
            context: self.context,
            // 文件视图的「全部 / 仅差异 / 仅相同」也记住，下次打开别的文件照旧。
            line_filter: self.line_filter.key().to_string(),
            // 首页改过的快捷键也一起存。
            keys: self.keys.clone(),
            // 目录比较规则：下次开一对新目录照这一档走。
            compare_rule: self.rule.key().to_string(),
            // 已经迁过「快速 → 智能」这一次了，别再动用户后来自己挑的档。
            rule_migrated: true,
            // 界面语言也跟着存：重启后照旧。
            lang: i18n::lang().key().to_string(),
            // 更新源偏好（设置窗里选的）。
            update_source: update::source_pref(),
            // 按扩展名改过的文件比较方式（UX-56）：跟界面语言、更新源这些全局设置一样存。
            file_rules: self.saved.file_rules.clone(),
        });
    }

    /// 把当前两侧路径、选中项和展开的目录写回活动标签页。
    fn sync_tab(&mut self) {
        let tab = Tab {
            left: self.left_path.clone(),
            right: self.right_path.clone(),
            name: self.tab_name.clone(),
            selected: self.selected.clone(),
            expanded: expanded_list(&self.expanded),
            blank: self.left_path.trim().is_empty() && self.right_path.trim().is_empty(),
            pins: self.pins.clone(),
            rules: self.current_rules(),
            grid_cols: self.grid_cols.clone(),
            grid_cols_rel: self.grid_cols_rel.clone(),
            // 扫描结果是「这一次比较的内存态」，只留给切回来时复用，不落盘。
            cache: self.session.clone(),
        };
        if let Some(slot) = self.tabs.get_mut(self.active) {
            *slot = tab;
        }
    }

    /// 清空比较状态，供切换标签页和新建标签页复用。
    fn reset_compare(&mut self) {
        self.session = None;
        self.rows.clear();
        self.expanded.clear();
        self.clear_selection();
        self.file = None;
        self.preview = None;
        self.hex_start = 0;
        self.view = View::Dir;
        // 换了比较对象：上一份文件的「审阅基数」和返回目录的锚点都作废，
        // 否则切标签后列宽 / 已处理计数会被当成同一份文件沿用（R1-3、R3）。
        self.review_rel = None;
        self.token += 1;
    }

    fn switch_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        // 从「主页」点回一个比较标签时要真的重扫一遍，所以先记下当时是不是在主页。
        let from_home = self.home;
        self.home = false;
        if !from_home && index == self.active {
            return;
        }
        self.sync_tab();
        let tab = self.tabs[index].clone();
        self.active = index;
        self.reset_compare();
        // 命中的行下标是上一个文件的事，换标签先作废（查找条开着的话下一次
        // Enter / 输入会按新文件重算，见 `find_step` / `find_apply`）。
        self.find_hits.clear();
        self.find_at = 0;
        self.find_stale = self.find_open;
        self.find_note.clear();
        // 横向位置是这一份文件的事，换标签从头看起。
        self.x_shift = 0.0;
        self.left_path = tab.left;
        self.right_path = tab.right;
        self.tab_name = tab.name;
        self.preselect = tab.selected;
        // 手动对齐的行对跟着标签走：切回来还是钉在一起（O10）。
        self.pins = tab.pins.clone();
        self.pin_pick = None;
        // 比较规则也跟着标签走：两对文件各用各的忽略选项 / 过滤，互不干扰（O12）。
        self.apply_rules(&tab.rules);
        // 网格列宽跟着标签走：这个标签拖过的宽度，切回来照旧（R3）。
        self.grid_cols = tab.grid_cols.clone();
        self.grid_cols_rel = tab.grid_cols_rel.clone();
        self.grid_x = 0.0;
        // 展开状态等扫描完再套回去（扫描开始会先清空）。
        self.pending_expanded = tab.expanded.clone();
        if self.left_path.trim().is_empty() && self.right_path.trim().is_empty() {
            self.status = tr("填写左右路径后按回车或点「比较」").into();
            self.persist();
            cx.notify();
        } else if let Some(cached) = tab.cache.clone() {
            // 这个标签上次的结果还在内存里：直接铺回去，展开状态、选中行、结论都是原样。
            // 切标签只是一个视图动作，不该顺带重扫一遍盘——要重扫是用户按 F5 的事，
            // 或者由外部改动探测（每 2 秒的指纹比对）来触发。
            self.session = Some(cached);
            self.expanded = tab.expanded.iter().cloned().collect();
            self.pending_expanded.clear();
            self.busy = false;
            self.rebuild_rows();
            self.refresh_stamp();
            self.status = tr("已切回这个标签：沿用上次的比较结果，F5 才重新比较").into();
            self.persist();
            cx.notify();
        } else {
            self.start_scan(cx);
        }
    }

    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            // 最后一个比较标签也能关：关完回常驻的「主页」。
            self.home = true;
            self.active = 0;
            self.reset_compare();
            // 会话结束，归档解包缓存也就没用了，顺手把临时目录放掉。
            fc_core::archive::clear_extraction_cache();
            self.tab_name.clear();
            self.pending_expanded.clear();
            self.left_path.clear();
            self.right_path.clear();
            self.clear_selection();
            self.editing = None;
            self.status = tr("已关闭最后一个比较标签，回到主页").into();
            self.persist();
            cx.notify();
            return;
        }
        if index < self.active {
            self.active -= 1;
        } else if index == self.active {
            let next = index.min(self.tabs.len() - 1);
            self.active = usize::MAX;
            self.switch_tab(next, cx);
            return;
        }
        self.sync_tab();
        self.persist();
        cx.notify();
    }

    fn new_tab(&mut self, cx: &mut Context<Self>) {
        self.sync_tab();
        self.home = false;
        self.tabs.push(Tab {
            blank: true,
            pins: Vec::new(),
            rules: default_rules(),
            ..Default::default()
        });
        self.active = self.tabs.len() - 1;
        self.reset_compare();
        // 空白标签没有会话名：清掉上一个的名字，标签才回到默认（UX-50）。
        self.tab_name.clear();
        // 新标签也从默认规则起步：过滤框预置构建产物，忽略选项回到默认。
        self.apply_rules(&default_rules());
        self.pending_expanded.clear();
        self.left_path.clear();
        self.right_path.clear();
        self.preselect = None;
        self.path_backup = Some((Side::Left, String::new()));
        self.editing = Some(Side::Left);
        self.path_caret = 0;
        self.path_anchor = None;
        self.status = tr("填写左右路径后按回车或点「比较」").into();
        self.persist();
        cx.notify();
    }

    fn path_mut(&mut self, side: Side) -> &mut String {
        match side {
            Side::Left => &mut self.left_path,
            Side::Right => &mut self.right_path,
        }
    }

    fn path_ref(&self, side: Side) -> &String {
        match side {
            Side::Left => &self.left_path,
            Side::Right => &self.right_path,
        }
    }

    /// 路径框的选区（字符区间，起 < 止）；没有选区就是 `None`。
    fn path_sel(&self) -> Option<(usize, usize)> {
        let anchor = self.path_anchor?;
        (anchor != self.path_caret)
            .then(|| (anchor.min(self.path_caret), anchor.max(self.path_caret)))
    }

    /// 正在编辑的那一栏的字符数。
    fn path_chars(&self) -> usize {
        match self.editing {
            Some(side) => self.path_ref(side).chars().count(),
            None => 0,
        }
    }

    /// 把路径框里的选区删掉（没选区就什么都不动），返回删除后的光标位置。
    fn path_take_selection(&mut self) -> usize {
        let Some(side) = self.editing else {
            return self.path_caret;
        };
        let Some((start, end)) = self.path_sel() else {
            return self.path_caret;
        };
        let text = self.path_mut(side);
        let byte = |chars: usize| {
            text.char_indices()
                .nth(chars)
                .map(|(at, _)| at)
                .unwrap_or(text.len())
        };
        let (from, to) = (byte(start), byte(end));
        text.replace_range(from..to, "");
        self.path_anchor = None;
        self.path_caret = start;
        start
    }

    /// 在光标处插入文字（有选区先吃掉选区），光标停在插入内容之后 —— 跟正常输入框一致。
    fn path_insert(&mut self, text: &str) {
        if self.editing.is_none() {
            return;
        }
        let at = self.path_take_selection();
        let Some(side) = self.editing else {
            return;
        };
        let buffer = self.path_mut(side);
        let byte = buffer
            .char_indices()
            .nth(at)
            .map(|(at, _)| at)
            .unwrap_or(buffer.len());
        buffer.insert_str(byte, text);
        self.path_caret = at + text.chars().count();
        self.path_anchor = None;
    }

    /// 退格：有选区删选区，否则删光标前一个字。
    fn path_backspace(&mut self) {
        if self.path_sel().is_some() {
            self.path_take_selection();
            return;
        }
        if self.path_caret == 0 {
            return;
        }
        self.path_anchor = Some(self.path_caret - 1);
        self.path_take_selection();
    }

    /// Delete：有选区删选区，否则删光标后一个字。
    fn path_delete_forward(&mut self) {
        if self.path_sel().is_some() {
            self.path_take_selection();
            return;
        }
        if self.path_caret + 1 > self.path_chars() {
            return;
        }
        self.path_anchor = Some(self.path_caret + 1);
        self.path_take_selection();
    }

    /// 移动光标：`extend` 为真（Shift）时拉选区，否则把选区收掉。
    fn path_move_caret(&mut self, to: usize, extend: bool) {
        let to = to.min(self.path_chars());
        if extend {
            if self.path_anchor.is_none() {
                self.path_anchor = Some(self.path_caret);
            }
        } else {
            self.path_anchor = None;
        }
        self.path_caret = to;
    }

    fn path_select_all(&mut self) {
        let len = self.path_chars();
        self.path_anchor = Some(0);
        self.path_caret = len;
    }

    /// 路径框里横向坐标 `x` 落在第几个字符上：点选落光标、按住划选都走这一个算法。
    fn path_col_at(&self, window: &mut Window, side: Side, x: Pixels) -> usize {
        let text = self.path_ref(side).clone();
        let slot = if side == Side::Left { 0 } else { 1 };
        let shift = self.path_shift.borrow()[slot];
        let visible: String = text.chars().skip(shift).take(PATH_FIELD_CHARS).collect();
        if visible.is_empty() {
            return shift;
        }
        let Some(bounds) = self.path_bounds.borrow()[slot] else {
            return shift + visible.chars().count();
        };
        // 框内左侧留白 `px_2`（8px），换算成文字里的相对坐标。
        let rel = if x < bounds.origin.x {
            px(0.0)
        } else {
            x - bounds.origin.x - px(8.0)
        };
        let runs = [gpui::TextRun {
            len: visible.len(),
            font: gpui::font(".SystemUIFont"),
            color: rgb(FG).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        let layout = window
            .text_system()
            .layout_line(&visible, px(12.0), &runs, None);
        let at = layout.closest_index_for_x(rel).min(visible.len());
        shift + visible[..at].chars().count()
    }

    /// 点表头：换一列就按这一列升序，再点同一列翻方向。
    fn set_sort(&mut self, key: SortKey, cx: &mut Context<Self>) {
        self.dir_sort = match self.dir_sort {
            (current, asc) if current == key => (key, !asc),
            _ => (key, true),
        };
        self.rebuild_rows();
        let (_, asc) = self.dir_sort;
        self.status = trf(format!(
            "按{}排{}",
            key.label(),
            if asc { "升序" } else { "降序" }
        ))
        .into();
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        match self.session.as_mut() {
            Some(session) => {
                // 过滤框里的排除规则先下发到引擎（UX-38）：目录结论、统计、翻页计数
                // 都按「看得见的世界」算，父目录不再被被排除的构建产物拖成差异。
                let (_, name_text) = pattern::Limits::take(&self.filter_text);
                let pats = pattern::Patterns::parse(&name_text);
                if session.exclusions() != &pats {
                    let t = std::time::Instant::now();
                    session.set_exclusions(pats);
                    debug_event(&format!(
                        "ui-step: 套用过滤规则 {} ms",
                        t.elapsed().as_millis()
                    ));
                }
                let t_rows = std::time::Instant::now();
                if self.flat {
                    model::build_flat_rows(session, &mut self.rows);
                } else {
                    build_rows(session, &self.expanded, &mut self.rows);
                }
                debug_event(&format!(
                    "ui-step: build_rows {} ms（{} 行）",
                    t_rows.elapsed().as_millis(),
                    self.rows.len()
                ));
                let filter = self.filter;
                self.rows
                    .retain(|row| filter.matches(row, self.ignore_minor));
                apply_text_filter(&mut self.rows, &self.filter_text);
                // 排序放在筛选之后：被藏起来的行不占位置，也不会把同层顺序带歪。
                sort_rows(&mut self.rows, self.dir_sort);
                // 脚本验收用：把「过滤之后到底还剩哪些行」原样吐出来，
                // 光看行数说不清「独有项是不是也被留下了」。
                if std::env::var_os("FCMP_DEBUG_DIR_ROWS").is_some() {
                    let list: Vec<String> = self
                        .rows
                        .iter()
                        .take(60)
                        .map(|row| format!("{}={:?}", row.rel, row.verdict))
                        .collect();
                    debug_event(&format!(
                        "dir-rows filter={} 共 {} 行｜{}",
                        filter.label(),
                        self.rows.len(),
                        list.join(" ")
                    ));
                }
            }
            None => self.rows.clear(),
        }
        // 行数到顶时把话说清楚——不提示的话，看起来就像「有些东西不见了」。
        if self.rows.len() >= MAX_ROWS {
            self.status = trf(format!(
                "列表已到 {MAX_ROWS} 行显示上限，更深的内容没有铺进来（收起一些目录再展开别处即可）"
            ))
            .into();
        }
    }

    /// 目录行的操作条：复制 / 移动 / 删除 / 预览 / 撤销。
    /// 名称过滤框：点击后直接输入，Esc 退出输入。
    // ====================================================================
    // ==== 5 过滤 · 目录扫描 · 目录树 · 行交互 ====
    // ====================================================================
    fn filter_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.filtering;
        let rules: Vec<&str> = rule_lines(&self.filter_text)
            .into_iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .collect();
        let empty = rules.is_empty();
        // 一行一条的规则在按钮里放不下：显示第一条 + 还有几条，点开就能逐行改。
        let shown = match (rules.first(), rules.len()) {
            (None, _) => tr("文件过滤（通配）…").to_string(),
            (Some(first), 1) => first.to_string(),
            (Some(first), n) => trf(format!("{first}  +{} 条", n - 1)),
        };
        div()
            .id("filter-box")
            .flex()
            .items_center()
            .gap_1()
            .w(px(190.0))
            .min_w(px(90.0))
            .flex_shrink(1.0)
            .px_2()
            .py_0p5()
            .rounded_md()
            .border_1()
            .border_color(rgb(if active { ACCENT } else { BORDER }))
            .bg(rgb(if active { FIELD_ACTIVE } else { FIELD }))
            .text_xs()
            .text_color(rgb(if empty { DIM } else { FG }))
            .cursor_text()
            // 有规则时在左边挂一枚小标记：有 `+` 规则就是白名单（包含），否则是排除。
            .when(!empty, |this| {
                let include = rules
                    .iter()
                    .any(|line| rule_kind_of(line) == RuleKind::Include);
                this.child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .bg(rgb(if include { 0x1e3a2f } else { 0x4a2a24 }))
                        .text_color(rgb(if include { 0x7fd6a2 } else { 0xf0a08a }))
                        .child(if include { tr("包含") } else { tr("排除") }),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(SharedString::from(shown)),
            )
            .when(!empty, |this| {
                this.child(
                    div()
                        .id("filter-clear")
                        .px_1()
                        .text_color(rgb(DIM))
                        .cursor_pointer()
                        .child("×")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, window, cx| {
                                this.filter_text.clear();
                                this.filter_cursor = (0, 0);
                                this.filter_anchor = None;
                                this.filtering = true;
                                this.rebuild_rows();
                                this.persist();
                                window.focus(&this.focus, cx);
                                cx.notify();
                            }),
                        ),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, cx| {
                    this.filtering = true;
                    this.editing = None;
                    // 光标落到最后一条规则的末尾：点开就能接着写。
                    let line = rule_lines(&this.filter_text).len().saturating_sub(1);
                    let end = rule_line_span(&this.filter_text, line).1;
                    this.filter_cursor = rule_line_col(&this.filter_text, end);
                    this.filter_anchor = None;
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// 过滤规则弹层：一行一条，直接改、改完立刻重扫。
    /// 右上角 `×`、点弹层外面、「完成」三个出口都能关（不再只能靠 Esc）。
    /// 过滤规则第 `ix` 行里，横向坐标 `x` 落在第几个字符上。
    /// 点选落光标、按住划选都走这一个算法，免得两处偏差互相打架。
    fn filter_col_at(&self, window: &mut Window, ix: usize, x: Pixels) -> usize {
        let text = rule_lines(&self.filter_text)
            .get(ix)
            .copied()
            .unwrap_or("")
            .to_string();
        if text.is_empty() {
            return 0;
        }
        let Some(bounds) = self.filter_row_bounds.borrow().get(ix).copied() else {
            return text.chars().count();
        };
        let rel = if x < bounds.origin.x {
            px(0.0)
        } else {
            x - bounds.origin.x
        };
        let runs = [gpui::TextRun {
            len: text.len(),
            font: gpui::font(".SystemUIFont"),
            color: rgb(FG).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        let layout = window
            .text_system()
            .layout_line(&text, px(12.0), &runs, None);
        let at = layout.closest_index_for_x(rel).min(text.len());
        text[..at].chars().count()
    }

    fn filter_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lines: Vec<String> = rule_lines(&self.filter_text)
            .iter()
            .map(|line| line.to_string())
            .collect();
        let active = self.filter_cursor.0.min(lines.len().saturating_sub(1));
        // 一支普通的多行文本框：行与行之间不留缝、没有行号、没有逐行删除按钮，
        // 想删就直接框选 + Backspace，像在 .gitignore 里改东西一样。
        let mut list = div().flex().flex_col();
        for (ix, line) in lines.iter().enumerate() {
            let focused = ix == active;
            let chars: Vec<char> = line.chars().collect();
            let len = chars.len();
            let col = if focused {
                self.filter_cursor.1.min(len)
            } else {
                len
            };
            // 这一行落在选区里的字符列；没有选区、或者这一行没被选到就是 None。
            let sel = if focused {
                rule_line_sel(
                    &self.filter_text,
                    self.filter_anchor,
                    self.filter_cursor,
                    ix,
                )
            } else {
                None
            };
            // 光标画成一根竖条（不再夹一个 `▏` 字符进去），空行也一定看得见；
            // 只有光标所在的那一行画，别的行不画——一支文本框只有一根光标。
            let caret = || {
                if !focused {
                    return div().w(px(0.0)).into_any_element();
                }
                div()
                    .w(px(1.5))
                    .h(px(14.0))
                    .flex_shrink_0()
                    .bg(rgb(ACCENT))
                    .into_any_element()
            };
            let piece = |from: usize, to: usize| -> AnyElement {
                div()
                    .flex_shrink_0()
                    .child(SharedString::from(
                        chars[from..to].iter().collect::<String>(),
                    ))
                    .into_any_element()
            };
            // 选中的那一段：蓝底，和系统文本框的选中色一个观感。
            let picked = |from: usize, to: usize| -> AnyElement {
                div()
                    .flex_shrink_0()
                    .rounded_sm()
                    .bg(rgb(0x2f4f7a))
                    .child(SharedString::from(
                        chars[from..to].iter().collect::<String>(),
                    ))
                    .into_any_element()
            };
            let empty = line.trim().is_empty();
            let mut body = div()
                .flex()
                .items_center()
                .min_w_0()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(if empty { DIM } else { FG }));
            if empty {
                // 空行：光标照画（此前这里只有灰字提示，看着像「没有输入光标」）。
                if focused {
                    body = body.child(caret());
                    // 占位提示只画在光标那一行，空白行多了也不会满屏灰字。
                    body = body.child(div().text_color(rgb(DIM)).child(SharedString::from(tr(
                        "一行一条规则，写法跟 .gitignore 一样：bin/、dist/、*.log、/build、size>1M…",
                    ))));
                }
            } else {
                match sel {
                    None => {
                        if col > 0 {
                            body = body.child(piece(0, col));
                        }
                        body = body.child(caret());
                        if col < len {
                            body = body.child(piece(col, len));
                        }
                    }
                    Some((a, b)) if col <= a => {
                        if a > 0 {
                            body = body.child(piece(0, a));
                        }
                        body = body.child(caret());
                        body = body.child(picked(a, b));
                        if b < len {
                            body = body.child(piece(b, len));
                        }
                    }
                    Some((a, b)) => {
                        if a > 0 {
                            body = body.child(piece(0, a));
                        }
                        body = body.child(picked(a, b));
                        if col > b {
                            body = body.child(piece(b, col));
                        }
                        body = body.child(caret());
                        if col < len {
                            body = body.child(piece(col, len));
                        }
                    }
                }
            }
            // 渲染时把这一行文字的位置记下来：点进这一行才能把光标落到点中的字符上。
            let store = self.filter_row_bounds.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("filter-rule-{ix}")))
                    .flex()
                    .items_center()
                    .h(px(20.0))
                    // 整块规则框是一支多行文本框，行只是它里面的行：行自己不画边框、
                    // 不铺底色、不留行号，看着就是一段可以随便改的多行文本。
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.filtering = true;
                            let len = rule_lines(&this.filter_text)
                                .get(ix)
                                .map(|line| line.chars().count())
                                .unwrap_or(0);
                            let col = this.filter_col_at(window, ix, event.position.x);
                            if event.click_count >= 2 {
                                // 双击：整行选中（复制粘贴靠它）。
                                this.filter_anchor = Some((ix, 0));
                                this.filter_cursor = (ix, len);
                                this.filter_drag = false;
                            } else if event.modifiers.shift && this.filter_anchor.is_some() {
                                this.filter_cursor = (ix, col);
                                this.filter_drag = true;
                            } else if event.modifiers.shift {
                                this.filter_anchor = Some(this.filter_cursor);
                                this.filter_cursor = (ix, col);
                                this.filter_drag = true;
                            } else {
                                // 单击落光标，同时把落点当选区起点：按住左右 / 上下划就能拉一段。
                                this.filter_anchor = Some((ix, col));
                                this.filter_cursor = (ix, col);
                                this.filter_drag = true;
                            }
                            window.focus(&this.focus, cx);
                            cx.notify();
                        }),
                    )
                    // 按住划选：光标跟手走，锚点不动，选区就从按下那一点拉到当前点。
                    .on_mouse_move(cx.listener(
                        move |this, event: &gpui::MouseMoveEvent, window, cx| {
                            if !this.filter_drag {
                                return;
                            }
                            let col = this.filter_col_at(window, ix, event.position.x);
                            if this.filter_cursor == (ix, col) {
                                return;
                            }
                            this.filter_cursor = (ix, col);
                            cx.notify();
                        },
                    ))
                    // 松手就结束这次划选，否则下一次移动鼠标还会接着拉。
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event: &gpui::MouseUpEvent, _window, cx| {
                            if this.filter_drag {
                                this.filter_drag = false;
                                cx.notify();
                            }
                        }),
                    )
                    // 行首那枚小标记：点一下换口径（排 → 含 → 无），规则框里就能看出
                    // 这一条是排除、白名单还是先关掉（UX-61）。
                    .child({
                        let kind = rule_kind_of(line);
                        div()
                            .id(SharedString::from(format!("filter-kind-{ix}")))
                            .flex_shrink_0()
                            .w(px(16.0))
                            .mr_1()
                            .justify_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(rgb(match kind {
                                RuleKind::Exclude => 0x4a2a24,
                                RuleKind::Include => 0x1e3a2f,
                                RuleKind::Off => 0x2a2f38,
                            }))
                            .text_color(rgb(match kind {
                                RuleKind::Exclude => 0xf0a08a,
                                RuleKind::Include => 0x7fd6a2,
                                RuleKind::Off => DIM,
                            }))
                            .child(kind.badge())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _event, window, cx| {
                                    cx.stop_propagation();
                                    this.set_rule_kind(ix, cx);
                                    window.focus(&this.focus, cx);
                                }),
                            )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .relative()
                            .overflow_hidden()
                            .child(body)
                            .child(
                                gpui::canvas(
                                    move |bounds, _window, _cx| {
                                        let mut all = store.borrow_mut();
                                        if all.len() <= ix {
                                            all.resize(ix + 1, bounds);
                                        }
                                        all[ix] = bounds;
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .top_0()
                                .left_0()
                                .w_full()
                                .h_full(),
                            ),
                    ),
            );
        }

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.45))
            .flex()
            .flex_col()
            .items_center()
            .pt(px(96.0))
            // 点弹层外面 = 关闭（规则早就在改的时候生效了，关掉只是收起窗口）。
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.close_filter_box(cx);
                }),
            )
            // 鼠标在别处松开也算划选结束（行外松手不会走行的 on_mouse_up）。
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &gpui::MouseUpEvent, _window, cx| {
                    if this.filter_drag {
                        this.filter_drag = false;
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .w(px(620.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(ACCENT))
                    .bg(rgb(PANEL))
                    // 点弹层自己不穿透到「关闭」。
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, _event, _window, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(FG))
                                            .child(tr("文件过滤（通配）· 一行一条规则")),
                                    )
                                    .child(div().text_xs().text_color(rgb(DIM)).child(
                                        SharedString::from(trf(format!("{} 条", lines.len()))),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("filter-close")
                                            .px_1()
                                            .rounded_sm()
                                            .text_color(rgb(DIM))
                                            .cursor_pointer()
                                            .hover(|style| {
                                                style.bg(rgb(0x2a2f38)).text_color(rgb(FG))
                                            })
                                            .child("×")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _event, _window, cx| {
                                                    cx.stop_propagation();
                                                    this.close_filter_box(cx);
                                                }),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        // 一支多行文本框：一行一条规则，回车换行，Tab 不抢焦点。
                        div()
                            .id("filter-rules")
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .px_2()
                            .py_2()
                            .min_h(px(96.0))
                            .max_h(px(320.0))
                            .overflow_y_scroll()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .bg(rgb(FIELD))
                            .cursor_text()
                            .child(list),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            // 一键补齐常用忽略清单：老会话的过滤里常常只有 bin/obj，
                            // 编译输出、IDE 状态、日志、缓存就漏在外面（UX-41 / UX-42）。
                            .child(
                                div()
                                    .id("filter-build-junk")
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .text_xs()
                                    .text_color(rgb(FG))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(0x2a2f38)))
                                    .child(tr("＋ 忽略清单"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, window, cx| {
                                            cx.stop_propagation();
                                            let mut lines: Vec<String> = rule_lines(&this.filter_text)
                                                .iter()
                                                .map(|line| line.trim().to_string())
                                                .filter(|line| !line.is_empty())
                                                .collect();
                                            let mut added = 0;
                                            for rule in pattern::DEFAULT_RULES.split('\n') {
                                                let bare = rule.trim_end_matches('/');
                                                let covered = lines.iter().any(|line| {
                                                    line.trim_end_matches('/') == bare
                                                });
                                                if !covered {
                                                    lines.push(rule.to_string());
                                                    added += 1;
                                                }
                                            }
                                            if added > 0 {
                                                this.filter_text = lines.join("\n");
                                                this.filter_cursor =
                                                    (lines.len() - 1, 0);
                                                this.filter_anchor = None;
                                                this.filtering = true;
                                                this.rebuild_rows();
                                                this.persist();
                                            }
                                            this.status = if added > 0 {
                                                trf(format!("已补上 {added} 条忽略规则"))
                                            } else {
                                                tr("忽略清单已经齐了").to_string()
                                            }
                                            .into();
                                            window.focus(&this.focus, cx);
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id("filter-done")
                                    .flex_shrink_0()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(ACCENT))
                                    .text_xs()
                                    .text_color(rgb(0xffffff))
                                    .cursor_pointer()
                                    .child(tr("完成"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            cx.stop_propagation();
                                            this.close_filter_box(cx);
                                        }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(
                                tr("↑↓ 换行 · ←→ 走光标 · Enter 换行 · Ctrl+Enter / Esc 关闭 · 行首三档：排 / 含（+）/ 无（#），点小标记切换 · 支持 size>1M、newer:7d、older:30d"),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 收起过滤弹层：按当前规则重扫一次，把规则和用法一起存盘。
    fn close_filter_box(&mut self, cx: &mut Context<Self>) {
        if !self.filtering {
            return;
        }
        self.filtering = false;
        // 全是空行等于没规则，顺手清干净，工具栏那枚按钮才会回到占位文案。
        if self
            .filter_text
            .split('\n')
            .all(|line| line.trim().is_empty())
        {
            self.filter_text.clear();
        }
        self.filter_cursor = (0, 0);
        self.filter_anchor = None;
        self.filter_drag = false;
        self.rebuild_rows();
        self.persist();
        cx.notify();
    }

    /// 会话编辑弹层：名字 / 两侧路径 / 过滤规则（一行一条）一起改。
    /// 会话是「一对路径 + 一套规则」的记录，三样都能改才算真的编辑会话。
    fn session_form_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = div().flex().flex_col().gap_2().p_4();
        rows = rows
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_sm().text_color(rgb(FG)).child(tr("编辑会话")))
                            .child(div().text_xs().text_color(rgb(DIM)).child(
                                tr("名字、两侧路径、过滤规则都能改；改完回车应用，当前这对会按新设置重扫"),
                            )),
                    )
                    .child(
                        div()
                            .id("session-form-close")
                            .px_1()
                            .rounded_sm()
                            .text_color(rgb(DIM))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                            .child("×")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.session_form = None;
                                    cx.notify();
                                }),
                            ),
                    ),
            )
            .child(self.session_field_row(
                0,
                trs("名称"),
                trs("留空 = 按两侧文件夹名自动取名"),
                cx,
            ))
            .child(self.session_field_row(1, trs("左侧"), trs("左边要比的目录或文件"), cx))
            .child(self.session_field_row(2, trs("右侧"), trs("右边要比的目录或文件"), cx))
            .child(self.session_filter_rows(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("session-form-cancel")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                            .child(tr("取消"))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.session_form = None;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("session-form-apply")
                            .flex_shrink_0()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(ACCENT))
                            .text_xs()
                            .text_color(rgb(0xffffff))
                            .cursor_pointer()
                            .child(tr("应用"))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.commit_session_form(cx);
                                }),
                            ),
                    ),
            )
            .child(div().text_xs().text_color(rgb(DIM)).child(
                tr("Tab 换段 · ↑↓ 换段（规则里换行）· Enter 应用 · Esc 取消 · 规则一行一条，命中即排除，也认 size>1M / newer:7d"),
            ));

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.45))
            .flex()
            .flex_col()
            .items_center()
            .pt(px(72.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.session_form = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(680.0))
                    .max_h(px(620.0))
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(ACCENT))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, _event, _window, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .child(rows),
            )
            .into_any_element()
    }

    /// 会话表单里的一条单行字段：点一下就把光标放进去（放行尾），输入走 `session_form_key`。
    fn session_field_row(
        &self,
        field: usize,
        label: &str,
        hint: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(form) = self.session_form.as_ref() else {
            return div().into_any_element();
        };
        let focused = form.field == field;
        let (text, cursor) = match field {
            0 => (&form.name, form.cursors[0]),
            1 => (&form.left, form.cursors[1]),
            _ => (&form.right, form.cursors[2]),
        };
        let chars: Vec<char> = text.chars().collect();
        let col = if focused {
            cursor.1.min(chars.len())
        } else {
            chars.len()
        };
        let before: String = chars[..col].iter().collect();
        let after: String = chars[col..].iter().collect();
        let mut body = div()
            .flex()
            .items_center()
            .min_w_0()
            .whitespace_nowrap()
            .text_xs()
            .text_color(rgb(if text.is_empty() { DIM } else { FG }));
        if text.is_empty() {
            body = body.child(SharedString::from(hint.to_string()));
        } else {
            if !before.is_empty() {
                body = body.child(SharedString::from(before));
            }
            if focused {
                body = body.child(div().text_color(rgb(ACCENT)).child("▏"));
            }
            if !after.is_empty() {
                body = body.child(SharedString::from(after));
            }
        }
        div()
            .id(SharedString::from(format!("session-form-field-{field}")))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(if focused { ACCENT } else { BORDER }))
            .bg(rgb(if focused { FIELD_ACTIVE } else { FIELD }))
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, window, cx| {
                    cx.stop_propagation();
                    if let Some(form) = this.session_form.as_mut() {
                        form.field = field;
                        let text = match field {
                            0 => form.name.clone(),
                            1 => form.left.clone(),
                            _ => form.right.clone(),
                        };
                        form.cursors[field.min(3)] = rule_line_col(&text, text.len());
                    }
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(52.0))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(label.to_string())),
            )
            .child(div().flex_1().min_w_0().overflow_hidden().child(body))
            .into_any_element()
    }

    /// 会话表单里的过滤规则区：一行一条，行尾 × 删掉这条，底下 + 加一条。
    fn session_filter_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = self.session_form.as_ref() else {
            return div().into_any_element();
        };
        let focused = form.field == 3;
        let lines: Vec<String> = rule_lines(&form.filter)
            .iter()
            .map(|line| line.to_string())
            .collect();
        let active = form.cursors[3].0.min(lines.len().saturating_sub(1));
        let mut list = div().flex().flex_col();
        for (ix, line) in lines.iter().enumerate() {
            let hot = focused && ix == active;
            let chars: Vec<char> = line.chars().collect();
            let col = if hot {
                form.cursors[3].1.min(chars.len())
            } else {
                chars.len()
            };
            let before: String = chars[..col].iter().collect();
            let after: String = chars[col..].iter().collect();
            let mut body = div()
                .flex()
                .items_center()
                .min_w_0()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(if line.trim().is_empty() { DIM } else { FG }));
            if line.trim().is_empty() {
                body = body.child(SharedString::from(
                    tr("新规则：*.bak、/build、!keep.txt、size>1M…").to_string(),
                ));
            } else {
                if !before.is_empty() {
                    body = body.child(SharedString::from(before));
                }
                if hot {
                    body = body.child(div().text_color(rgb(ACCENT)).child("▏"));
                }
                if !after.is_empty() {
                    body = body.child(SharedString::from(after));
                }
            }
            list = list.child(
                div()
                    .id(SharedString::from(format!("session-form-rule-{ix}")))
                    .flex()
                    .items_center()
                    .h(px(20.0))
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener({
                            let at = chars.len();
                            move |this, _event, window, cx| {
                                cx.stop_propagation();
                                if let Some(form) = this.session_form.as_mut() {
                                    form.field = 3;
                                    form.cursors[3] = (ix, at);
                                }
                                window.focus(&this.focus, cx);
                                cx.notify();
                            }
                        }),
                    )
                    .child(div().flex_1().min_w_0().overflow_hidden().child(body)),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(52.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(tr("过滤")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x8a93a0))
                            .child(SharedString::from(tr("排除匹配 · 一行一条"))),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("session-form-add-rule")
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .text_xs()
                            .text_color(rgb(FG))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0x2a2f38)))
                            .child(tr("+ 新增一行"))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(form) = this.session_form.as_mut() {
                                        let line = rule_lines(&form.filter).len();
                                        form.filter.push('\n');
                                        form.field = 3;
                                        form.cursors[3] = (line, 0);
                                    }
                                    window.focus(&this.focus, cx);
                                    cx.notify();
                                }),
                            ),
                    ),
            )
            .child(
                div()
                    .id("session-form-rules")
                    .flex()
                    .flex_col()
                    .px_2()
                    .py_1()
                    .max_h(px(170.0))
                    .overflow_y_scroll()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(FIELD))
                    .cursor_text()
                    .child(list),
            )
            .into_any_element()
    }

    /// 忽略行规则弹层（R6）：一行一条，回车应用、Esc 关掉。
    fn lines_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let empty = self.ignore_lines_text.is_empty();
        let shown = if empty {
            tr("一行一条，例如 -- * 或 re:^\\s*//").to_string()
        } else {
            self.ignore_lines_text.clone()
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.45))
            .flex()
            .flex_col()
            .items_center()
            .pt(px(110.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, cx| {
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(560.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(ACCENT))
                    .bg(rgb(PANEL))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(FG))
                            .child(tr("忽略行规则：命中的行整行不参与比较")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(tr("一行一条 · `re:` 开头按正则 · 其余按通配（`*`、`?`）")),
                    )
                    .child(
                        div()
                            .min_h(px(72.0))
                            .p_2()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(ACCENT))
                            .bg(rgb(FIELD))
                            .text_sm()
                            .text_color(rgb(if empty { DIM } else { FG }))
                            .child(SharedString::from(shown)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("lines-apply")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(ACCENT))
                                    .text_sm()
                                    .text_color(rgb(0xffffff))
                                    .cursor_pointer()
                                    .child(tr("按这套规则重比"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.commit_lines_rules(cx)
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("lines-cancel")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .text_sm()
                                    .text_color(rgb(DIM))
                                    .cursor_pointer()
                                    .child(tr("取消"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.lines_open = false;
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(tr("回车应用 · Esc 关闭 · 一行一条，`#` 开头当注释")),
                    ),
            )
            .into_any_element()
    }

    /// 表格设置弹层（O5）：主键列和数值容差，回车确认、Tab 换字段、Esc 关掉。
    fn table_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let field = |label: &str,
                     hint: &str,
                     text: &str,
                     active: bool,
                     ix: usize,
                     cx: &mut Context<Self>| {
            let shown = if text.is_empty() {
                hint.to_string()
            } else {
                text.to_string()
            };
            let mut row = div()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(rgb(if active { ACCENT } else { BORDER }))
                .bg(rgb(FIELD))
                .child(
                    div()
                        .w(px(72.0))
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(rgb(FG))
                        .child(SharedString::from(label.to_string())),
                )
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(rgb(if text.is_empty() { DIM } else { FG }))
                        .child(SharedString::from(shown)),
                );
            row = row.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, window, cx| {
                    this.table_field = ix;
                    this.table_open = true;
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
            );
            row
        };

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.45))
            .flex()
            .flex_col()
            .items_center()
            .pt(px(110.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, cx| {
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(520.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(ACCENT))
                    .bg(rgb(PANEL))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(FG))
                            .child(tr("表格对齐：按主键配对行、数值按容差判等")),
                    )
                    .child(field(
                        trs("主键列"),
                        trs("第几列（1 起，和 Excel 的列号一致）"),
                        &self.table_key_text,
                        self.table_field == 0,
                        0,
                        cx,
                    ))
                    .child(field(
                        trs("数值容差"),
                        trs("差在这个数以内算相同，0 = 必须完全相等"),
                        &self.table_tol_text,
                        self.table_field == 1,
                        1,
                        cx,
                    ))
                    .child(field(
                        trs("列映射"),
                        trs("左列:右列，逗号分隔，1 起；留空 = 按表头名自动"),
                        &self.table_map_text,
                        self.table_field == 2,
                        2,
                        cx,
                    ))
                    .child(field(
                        trs("忽略列"),
                        trs("不参与比较的列，逗号分隔，1 起；整列差异不算"),
                        &self.table_hidden_text,
                        self.table_field == 3,
                        3,
                        cx,
                    ))
                    .child(field(
                        trs("显示精度"),
                        trs("小数位数，按这么多位四舍五入后判等；留空 = 比到尾差"),
                        &self.table_prec_text,
                        self.table_field == 4,
                        4,
                        cx,
                    ))
                    .children(self.sheet_picker(cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("table-apply")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(ACCENT))
                                    .text_sm()
                                    .text_color(rgb(0xffffff))
                                    .cursor_pointer()
                                    .child(tr("按这套对齐重比"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.commit_table_settings(cx)
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("table-cancel")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .text_sm()
                                    .text_color(rgb(DIM))
                                    .cursor_pointer()
                                    .child(tr("取消"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.table_open = false;
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
                    .child(div().text_xs().text_color(rgb(DIM)).child(tr(
                        "回车确认 · Tab 换一格 · Esc 关闭 · 列映射写「左:右」，逗号分隔，1 起",
                    ))),
            )
            .into_any_element()
    }

    /// 展开所有可见目录（最多 400 个，免得一次铺成全表把界面拖死）。
    fn expand_all(&mut self, cx: &mut Context<Self>) {
        const BUDGET: usize = 400;
        let mut dirs: Vec<String> = Vec::new();
        if let Some(session) = self.session.as_mut() {
            let mut queue: Vec<String> = vec![String::new()];
            let mut head = 0;
            while head < queue.len() && dirs.len() < BUDGET {
                let parent = queue[head].clone();
                head += 1;
                let Ok(page) = session.children(&parent, 0, BUDGET) else {
                    continue;
                };
                for node in page.entries {
                    if dirs.len() >= BUDGET {
                        break;
                    }
                    if !node.is_dir {
                        continue;
                    }
                    dirs.push(node.rel.clone());
                    queue.push(node.rel);
                }
            }
        }
        if dirs.is_empty() {
            self.status = tr("当前列表里没有可展开的目录").into();
            cx.notify();
            return;
        }
        let count = dirs.len();
        self.expanded.extend(dirs);
        self.rebuild_rows();
        self.status = if count >= 400 {
            trf(format!(
                "已展开前 {count} 个目录（超过 400 个的部分不自动展开）"
            ))
            .into()
        } else {
            trf(format!("展开 {count} 个目录")).into()
        };
        cx.notify();
    }

    /// 折叠所有已展开的目录。
    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        let count = self.expanded.len();
        self.expanded.clear();
        self.rebuild_rows();
        self.status = trf(format!("折叠 {count} 个目录")).into();
        cx.notify();
    }

    /// 左右互换后重新比较。
    fn swap_sides(&mut self, cx: &mut Context<Self>) {
        std::mem::swap(&mut self.left_path, &mut self.right_path);
        self.after_path_change(cx);
    }

    /// Shallow scan first so rows appear immediately, then the full scan in the
    /// background. Both run off the UI thread.
    fn start_scan(&mut self, cx: &mut Context<Self>) {
        // 开始比较就离开主页：从资源管理器拖一对路径进来时不该还停在主页上。
        self.home = false;
        let left = PathBuf::from(self.left_path.trim());
        let right = PathBuf::from(self.right_path.trim());
        if self.left_path.trim().is_empty() || self.right_path.trim().is_empty() {
            self.status = tr("左右两边都要有路径").into();
            cx.notify();
            return;
        }
        // 两侧都是普通文件（不是 zip / rar / 7z 这类容器）时直接比内容，
        // 不再走目录面板——资源管理器里「比较」两个文件就是这条路。
        if both_plain_files(&left, &right) {
            self.open_files(left, right, cx);
            return;
        }
        self.pair = false;
        if left.is_file() != right.is_file() {
            self.status = tr("两侧要同为文件，或同为目录 / 归档").into();
            self.busy = false;
            cx.notify();
            return;
        }

        self.token += 1;
        let token = self.token;
        self.busy = true;
        self.editing = None;
        self.scan_progress
            .store(0, std::sync::atomic::Ordering::Relaxed);
        let counted = self.scan_progress.clone();
        // 一次比较一个中止开关：工具栏「停止」置位，两侧扫描各自在循环里检查。
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_scan = Some(cancel.clone());
        let cancel_left = cancel.clone();
        let cancel_right = cancel.clone();
        let limit = scan_limit();

        // 同一对路径的重扫（自动重扫、切回标签、手动重新加载）不清空列表：
        // 旧清单留在屏幕上顶到新结果回来为止，界面不会先缩成光秃秃的首层。
        let want_left = left.to_string_lossy().to_string();
        let want_right = right.to_string_lossy().to_string();
        let same_pair = self.session.as_ref().is_some_and(|session| {
            session.left_label.trim() == want_left.trim()
                && session.right_label.trim() == want_right.trim()
        });

        // 扫描清单缓存：同一对路径、根目录指纹没变，就把上次的元数据清单先铺出来。
        // 它只是「名字 / 大小 / 修改时间」，和快速档结论一致；后台照样整份重扫核对。
        let mut seeded = false;
        if let Some(snap) = self.scan_cache.get(&want_left, &want_right) {
            let session = snap.into_session(limit);
            let (l, r) = (session.left_total, session.right_total);
            if !same_pair {
                self.expanded.clear();
                self.clear_selection();
                self.file = None;
            }
            self.session = Some(session);
            self.apply_pending_expanded();
            self.rebuild_rows();
            self.status = trf(format!(
                "先用上次的扫描清单（左 {l} 项 / 右 {r} 项），后台核对中…"
            ))
            .into();
            seeded = true;
            debug_event("scan-cache: 命中，先铺旧清单");
        }
        if !same_pair && !seeded {
            self.session = None;
            self.rows.clear();
            self.expanded.clear();
            self.clear_selection();
            self.file = None;
            self.status = tr("正在读取首层…").into();
        } else if !seeded {
            self.status = tr("路径有变动，正在重新扫描（列表暂时保留旧的）…").into();
        }

        let shallow_left = left.clone();
        let shallow_right = right.clone();
        let shallow = cx.background_executor().spawn(async move {
            // 首层只要名字，永远不读文件内容。
            dircmp::open_shallow(
                &shallow_left,
                &shallow_right,
                DirOptions {
                    ignore_git: true,
                    content: ContentMode::Quick,
                },
                limit,
                cancel_left,
                &mut |_| {},
            )
            .map_err(|err| err.to_string())
        });

        // 第二遍：完整清单（只有元数据）。内容校验按档位跑——快速档一个文件都不打开，
        // 二进制档对「大小相同」的文件逐块比，CRC 档借用 / 回填校验值缓存。
        // 它本来就在后台线程上，界面拿首层先展示，扫描期间照样能点、能展开。
        let content = self.content;
        let crc = self.crc.clone();
        let progress = counted.clone();
        // 过滤规则跟着扫描一起下发：列表里看不见的条目（node_modules 里那几万个 js）
        // 不参与内容确认，否则「确认不同」这一步要白读几十秒。
        let scan_skip = {
            let (_, name_text) = pattern::Limits::take(&self.filter_text);
            pattern::Patterns::parse(&name_text)
        };
        // 逐层推进：第 1 层（首层）上面那个任务已经负责，这里从第 2 层开始，
        // 每扫完一层就把结果交给界面先画出来，再继续往深走。
        // 「这一层」通过 stage 交给界面（session 整个让出去），后台只留内容结论，
        // 所以同一对文件只读一次盘，界面却能一层一层地长出来。
        let stage: Arc<std::sync::Mutex<Option<dircmp::DirSession>>> =
            Arc::new(std::sync::Mutex::new(None));
        let stage_pair = stage.clone();
        let full = cx.background_executor().spawn(async move {
            let opts = DirOptions {
                ignore_git: true,
                content,
            };
            let mut verdicts = dircmp::Verdicts::default();
            let mut prev_total: Option<usize> = None;
            let mut deepest: Option<dircmp::DirSession> = None;
            let mut depth = 2usize;
            debug_event(&format!("full-start: 规则 {content:?}"));
            while depth <= 64 {
                if cancel_right.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let mut sink = |step: dircmp::DirProgress| {
                    progress.store(step.scanned, std::sync::atomic::Ordering::Relaxed);
                };
                let mut session = dircmp::open_depth(
                    &left,
                    &right,
                    opts,
                    limit,
                    depth,
                    cancel_right.clone(),
                    &mut sink,
                )
                .map_err(|err| err.to_string())?;
                debug_event(&format!(
                    "depth-ok: {depth} 层，左 {} 右 {}（{} 毫秒）",
                    session.left_total, session.right_total, session.elapsed_ms
                ));
                // 上一层判过的对直接从结论里搬，不重读文件。
                session.adopt_verdicts(&verdicts);
                let total = session.left_total + session.right_total;
                // 这一层没有比上一层多出任何条目 → 已经到底了。
                let bottom = prev_total == Some(total) || depth >= 64;
                prev_total = Some(total);
                // 内容比较不随层跑，全部留到这一层的最后一次性做完。
                //
                // 只复核**疑似**：大小不同、或者修改时间对不上的那一对，按当前规则读内容
                // 定论；大小与修改时间都一样的对直接沿用元数据结论，一个字节都不读。
                // 早先这里是 `verify_contents_forced`（不认元数据捷径，每对都读一遍），
                // 在 50 万项的树上等于把半棵树读一遍——几十秒起步，界面跟着发木，而且
                // 往往还没走到用户正看的那一屏，行上就一直挂着扫描阶段的「不同」
                // （README 这种「同一份文本、只是 CRLF/LF 差几十字节」的对就是这么被误报的）。
                // 真要逐对抠，右键「比较内容」还能把一棵子树按强制口径复核一遍。
                if bottom && content.reads_content() {
                    // 先按当前过滤规则把清单收窄，再交给界面（第一屏就已经是过滤后的样子）。
                    session.set_exclusions(scan_skip.clone());
                    if let Ok(mut slot) = stage_pair.lock() {
                        *slot = Some(session.clone());
                    }
                    session.verify_contents(&cancel_right, &mut sink, Some(&crc));
                    session.reindex();
                    debug_event(&format!(
                        "confirm-done: 逐对比了 {} 个文件，不同 {}",
                        session.content_read(),
                        session.stats().different
                    ));
                }
                verdicts = session.verdicts();
                if bottom {
                    // 收尾前把暂存位清掉，免得界面拿「只按元数据」的那份盖掉确认结果。
                    if let Ok(mut slot) = stage_pair.lock() {
                        *slot = None;
                    }
                    deepest = Some(session);
                    break;
                }
                if let Ok(mut slot) = stage_pair.lock() {
                    *slot = Some(session);
                }
                // 只分两趟：第 2 层先画出来让人有东西看，然后一口气扫到底。
                // 每多一层就要把整棵树重走一遍（几万次 readdir），逐层 +1 的话
                // 界面前十几秒全花在重复走目录上 —— 内容比较不再随层跑，没必要一层一层来。
                depth = 64;
            }
            // 缓存写盘放在后台线程收尾，界面不用等它。
            if !matches!(content, ContentMode::Quick)
                && let Ok(cache) = crc.lock()
            {
                let _ = cache.save();
            }
            match deepest {
                Some(session) => Ok(session),
                None => Err(tr("取消").to_string()),
            }
        });

        // 扫描期间每 400ms 把「已扫多少项」写到状态行：既是进度，也让人一眼看出
        // 界面没死（后台线程在跑，按钮照样能点）。
        let ticker = self.scan_progress.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(400))
                    .await;
                let stop = this
                    .update(cx, |this, cx| {
                        // 闪烁相位：扫描中按钮每 400ms 换一次亮度。
                        this.scan_blink = !this.scan_blink;
                        if !this.busy || this.token != token {
                            return true;
                        }
                        let n = ticker.load(Ordering::Relaxed);
                        // 后台刚扫完一层就把这一层铺到屏幕上：目录先长出来，
                        // 差异结论随后一层比一层准，不用等整棵树扫完。
                        let handed = stage.lock().ok().and_then(|mut slot| slot.take());
                        if let Some(session) = handed {
                            this.session = Some(session);
                            this.apply_pending_expanded();
                            this.rebuild_rows();
                            this.status =
                                trf(format!("已扫到 {} 行，继续往深走…", this.rows.len())).into();
                            cx.notify();
                            return false;
                        }
                        let stopping = this
                            .cancel_scan
                            .as_ref()
                            .is_some_and(|cancel| cancel.load(Ordering::Relaxed));
                        if stopping {
                            this.status = tr("正在中止比较…").into();
                            cx.notify();
                            return false;
                        }
                        if n > 0 {
                            this.status = match this.content {
                                ContentMode::Quick => trf(format!("后台扫描：{n} 项…")).into(),
                                ContentMode::Binary => {
                                    trf(format!("后台扫描 / 二进制校验：{n} 项…")).into()
                                }
                                ContentMode::Crc => {
                                    trf(format!("后台扫描 / CRC 校验：{n} 项…")).into()
                                }
                                ContentMode::Sha => {
                                    trf(format!("后台扫描 / SHA-256 校验：{n} 项…")).into()
                                }
                                ContentMode::Smart => {
                                    trf(format!("后台扫描 / 按格式比对内容：{n} 项…")).into()
                                }
                            };
                            cx.notify();
                        }
                        false
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        })
        .detach();

        // 截图 / 验收用：`FCMP_DEBUG_STOP=2000` 在开始比较 2 秒后自动点一次「停止」。
        let stop_after = std::env::var("FCMP_DEBUG_STOP")
            .ok()
            .and_then(|ms| ms.parse::<u64>().ok());
        if let Some(ms) = stop_after {
            static STOPPED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !STOPPED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(ms))
                        .await;
                    this.update(cx, |this, cx| {
                        if this.busy {
                            this.stop_scan(cx);
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
        debug_event("spawned: 两遍扫描都发出去了");

        cx.spawn(async move |this, cx| {
            let first = shallow.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                match first {
                    Ok(session) => {
                        // 屏幕上已经有清单了（缓存铺的、或者上一次的结果），
                        // 就别拿「只有首层」的结果把它换掉——那正是列表看着变少的原因。
                        if this.session.is_some() {
                            debug_event("shallow-skip: 已有清单，首层不覆盖");
                            cx.notify();
                            return;
                        }
                        debug_event("shallow-ok: 首层已挂上");
                        this.status = trf(format!(
                            "首层已就绪（左 {} 项，右 {} 项），后台继续…",
                            session.left_total, session.right_total
                        ))
                        .into();
                        this.session = Some(session);
                        this.apply_pending_expanded();
                        this.rebuild_rows();
                    }
                    Err(err) => {
                        let cancelled = err.contains(trs("取消"));
                        debug_event(if cancelled {
                            "shallow-cancelled: 首层被中止"
                        } else {
                            "shallow-err: 首层读不出来"
                        });
                        // 屏幕上已经有完整清单时，首层失败不影响它，等全量那份就行。
                        if this.session.is_some() {
                            cx.notify();
                            return;
                        }
                        this.busy = false;
                        this.status = if cancelled {
                            tr("已中止比较（已经扫出来的行还留着）").into()
                        } else {
                            trf(format!("无法读取：{err}")).into()
                        };
                        if cancelled {
                            // 中止后把指纹对齐到当下，否则「自动重新比较」会把这
                            // 次中止当成外部改动，2 秒后又把扫描拉起来。
                            this.stamp = this.stamp_now();
                        }
                    }
                }
                cx.notify();
            })
            .ok();

            let second = full.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                match second {
                    Ok(session) => {
                        debug_event("full-ok: 全量扫描完成");
                        let stats = session.stats();
                        let mode = match session.content_mode() {
                            ContentMode::Quick => {
                                tr(" · 快速档（大小 + 修改时间，没读内容）").to_string()
                            }
                            ContentMode::Binary => {
                                trf(format!(" · 二进制校验 {} 个文件", session.content_read()))
                            }
                            ContentMode::Crc => trf(format!(" · CRC 校验 {} 个文件（缓存命中 {}）",
                                session.content_read(),
                                session.content_from_cache()
                            )),
                            ContentMode::Sha => trf(format!(" · SHA-256 校验 {} 个文件（缓存命中 {}）",
                                session.content_read(),
                                session.content_from_cache()
                            )),
                            ContentMode::Smart => trf(format!(
                                " · 按格式比对 {} 个文件（Word 比正文、Excel 比单元格）",
                                session.content_read()
                            )),
                        };
                        // 还没按内容规则读过的对：既不说相同也不说不同，单独报个数。
                        // 它们是「疑似」，确认阶段跑完就归零（`DirStats::pending`）。
                        let pending = if stats.pending > 0 {
                            trf(format!("，待确认 {} 项（按规则读过内容才定稿）", stats.pending))
                        } else {
                            String::new()
                        };
                        this.status = trf(format!(
                            "左 {} 项 / 右 {} 项，{} 毫秒 · 相同 {}，不同 {}，仅左 {}，仅右 {}{}{}",
                            session.left_total,
                            session.right_total,
                            session.elapsed_ms,
                            stats.same,
                            stats.different,
                            stats.left_only,
                            stats.right_only,
                            mode,
                            pending
                        ))
                        .into();
                        // 到扫描上限时明说，别让人以为是目录自己少了（目录骨架是保留的，
                        // 丢的只是超预算的文件）。
                        if session.truncated {
                            this.status = trf(format!("{} · 已到扫描上限 {} 项，超出预算的文件未列出（目录仍在，可用 FCMP_SCAN_LIMIT 调高）",
                                this.status, limit
                            ))
                            .into();
                        }
                        // 扫描清单落盘：下次同一对路径先进来先铺列表，再后台核对。
                        let t_snap = std::time::Instant::now();
                        let snap = session.snapshot();
                        this.scan_cache.put(snap);
                        debug_event(&format!(
                            "ui-step: 快照 + 缓存 {} ms",
                            t_snap.elapsed().as_millis()
                        ));
                        let cache_copy = this.scan_cache.clone();
                        cx.background_executor()
                            .spawn(async move {
                                let _ = cache_copy.save(&scan_cache_path());
                            })
                            .detach();
                        this.session = Some(session);
                        let t_rows = std::time::Instant::now();
                        this.apply_pending_expanded();
                        this.rebuild_rows();
                        debug_event(&format!(
                            "ui-step: 重建行 {} ms（{} 行）",
                            t_rows.elapsed().as_millis(),
                            this.rows.len()
                        ));
                        this.refresh_stamp();
                        // 比较成功就自动记进会话列表，不用再点「保存当前比较」。
                        this.touch_session();
                        // `FCMP_DEBUG_MULTI=1`：选上前三个文件，便于截多选态。
                        if std::env::var("FCMP_DEBUG_MULTI").is_ok() {
                            let files: Vec<String> = this
                                .rows
                                .iter()
                                .filter(|row| !row.is_dir)
                                .take(3)
                                .map(|row| row.rel.clone())
                                .collect();
                            if !files.is_empty() {
                                this.multi = files.clone();
                                this.multi_anchor = files.first().cloned();
                                this.selected = files.first().cloned();
                                this.status = trf(format!("已选 {} 项 · 操作条上的复制 / 移动 / 删除对全部生效",
                                    files.len()
                                ))
                                .into();
                            }
                        } else {
                            this.apply_preselect(cx);
                        }
                        // `FCMP_DEBUG_PROMPT=new` / `rename`：直接摆出输入弹窗（截图用）。
                        if let Ok(kind) = std::env::var("FCMP_DEBUG_PROMPT") {
                            if kind == "rename" {
                                this.open_rename(None, cx);
                            } else {
                                this.open_new_folder(None, cx);
                            }
                        }
                        this.sync_tab();
                        this.persist();
                        debug_event(&format!("ui-step: 存盘完成 {} ms", t_rows.elapsed().as_millis()));
                        // 截图 / 验收用：`FCMP_DEBUG_SESSIONS=1` 时直接把会话面板打开。
                        if std::env::var("FCMP_DEBUG_SESSIONS").is_ok() {
                            this.show_sessions = true;
                        }
                        // `FCMP_DEBUG_FILTER=1` 直接把筛选下拉摆出来。
                        if std::env::var("FCMP_DEBUG_FILTER").is_ok() {
                            this.filter_menu = Some((30.0, 300.0));
                        }
                        // `FCMP_DEBUG_LANG=1` 直接把着色语言下拉摆出来。
                        if std::env::var("FCMP_DEBUG_LANG").is_ok() {
                            this.lang_menu = Some((1010.0, 700.0));
                        }
                        // `FCMP_DEBUG_EXPAND=all`：进界面就全部展开，截图用。
                        if std::env::var("FCMP_DEBUG_EXPAND").is_ok() {
                            this.expand_all(cx);
                        }
                        // `FCMP_DEBUG_RULES=+*.rs|#*.md`：进界面就把过滤规则换成这几条（`|` 分隔），
                        // 验收三态过滤与「加入过滤」弹框，不用合成点击（UX-61）。
                        if let Ok(spec) = std::env::var("FCMP_DEBUG_RULES") {
                            this.filter_text = spec.replace('|', "\n");
                            this.rebuild_rows();
                            let kinds: Vec<String> = rule_lines(&this.filter_text)
                                .iter()
                                .map(|line| format!("{line}={:?}", rule_kind_of(line)))
                                .collect();
                            debug_event(&format!("rules {}", kinds.join(" ")));
                        }
                        // `FCMP_DEBUG_MENU=0:left`：进界面就在这一行弹右键菜单，截图用（UX-61）。
                        if let Ok(spec) = std::env::var("FCMP_DEBUG_MENU") {
                            let mut parts = spec.split(':');
                            let ix: usize = parts
                                .next()
                                .and_then(|one| one.trim().parse().ok())
                                .unwrap_or(0);
                            let side = match parts.next().unwrap_or("left") {
                                "right" => Side::Right,
                                _ => Side::Left,
                            };
                            this.open_menu(ix, side, 360.0, 260.0, cx);
                        }
                        // `FCMP_DEBUG_PICK=1`：把「加入过滤…」确认框直接摆出来。
                        if std::env::var("FCMP_DEBUG_PICK").is_ok() {
                            if let Some(row) = this.rows.first().cloned() {
                                // open_filter_pick 是从菜单里进来的，先把菜单摆上，位置也照菜单。
                                this.menu = Some(Menu {
                                    x: 620.0,
                                    y: 300.0,
                                    rel: row.rel.clone(),
                                    is_dir: row.is_dir,
                                    side: Side::Left,
                                    present: true,
                                    blank: false,
                                });
                                this.open_filter_pick(
                                    vec![row.rel.clone()],
                                    row.is_dir,
                                    Side::Left,
                                    cx,
                                );
                            }
                        }
                        // `FCMP_DEBUG_DELETE=1`：把删除确认框直接摆出来。
                        if std::env::var("FCMP_DEBUG_DELETE").is_ok() {
                            if let Some(row) = this.rows.first().cloned() {
                                this.open_delete_confirm(
                                    vec![row.rel.clone()],
                                    Side::Left,
                                    620.0,
                                    300.0,
                                    cx,
                                );
                            }
                        }
                        // `FCMP_DEBUG_SEL='left:main.rs+README.md|right:notes.txt'`：
                        // 进界面就在两侧各摆一套选择，验「左右各选各的」（UX-62）。
                        if let Ok(spec) = std::env::var("FCMP_DEBUG_SEL") {
                            for part in spec.split('|') {
                                let Some((side_text, list)) = part.split_once(':') else {
                                    continue;
                                };
                                let side = if side_text.trim() == "right" {
                                    Side::Right
                                } else {
                                    Side::Left
                                };
                                this.focus_on(side);
                                let rels: Vec<String> = list
                                    .split('+')
                                    .map(|one| one.trim().to_string())
                                    .filter(|one| !one.is_empty())
                                    .collect();
                                this.selected = rels.first().cloned();
                                this.multi = rels.clone();
                                this.multi_side = if rels.is_empty() { None } else { Some(side) };
                                this.multi_anchor = rels.first().cloned();
                            }
                            let (l, r) = this.picked_counts();
                            debug_event(&format!(
                                "sel 左光标={:?} 左多选={:?} 右光标={:?} 右多选={:?} 计={l}/{r}",
                                this.cursor_on(Side::Left),
                                this.multi_on(Side::Left).len(),
                                this.cursor_on(Side::Right),
                                this.multi_on(Side::Right).len()
                            ));
                        }
                        // `FCMP_DEBUG_CLICK='1:right|2:left:ctrl'`：照真实路径合成几次行点击
                        // （走 `on_row_click`，含换侧那一步），验「点对面不冲掉这一侧」（UX-62）。
                        if let Ok(spec) = std::env::var("FCMP_DEBUG_CLICK") {
                            for part in spec.split('|') {
                                let bits: Vec<&str> = part.split(':').collect();
                                let ix: usize = bits[0].trim().parse().unwrap_or(0);
                                let side = match bits.get(1).map(|one| one.trim()) {
                                    Some("right") => Side::Right,
                                    _ => Side::Left,
                                };
                                let mut modifiers = gpui::Modifiers::default();
                                match bits.get(2).map(|one| one.trim()) {
                                    Some("ctrl") => modifiers.control = true,
                                    Some("shift") => modifiers.shift = true,
                                    _ => {}
                                }
                                this.on_row_click(ix, side, modifiers, cx);
                                let (l, r) = this.picked_counts();
                                debug_event(&format!(
                                    "click {ix}:{side:?} 左光标={:?} 左多选={} 右光标={:?} 右多选={} 计={l}/{r}",
                                    this.cursor_on(Side::Left),
                                    this.multi_on(Side::Left).len(),
                                    this.cursor_on(Side::Right),
                                    this.multi_on(Side::Right).len()
                                ));
                            }
                        }
                        // `FCMP_DEBUG_SORT=size:desc`：进界面就把目录表按这一列（升/降）排，
                        // 免得为了验表头排序去合成点击（UX-60）。
                        if let Ok(spec) = std::env::var("FCMP_DEBUG_SORT") {
                            let (key, asc) = spec
                                .split_once(':')
                                .map(|(key, dir)| (key, dir != "desc"))
                                .unwrap_or((spec.as_str(), true));
                            let key = match key {
                                "type" => Some(SortKey::Type),
                                "size" => Some(SortKey::Size),
                                "time" => Some(SortKey::Time),
                                "name" => Some(SortKey::Name),
                                _ => None,
                            };
                            if let Some(key) = key {
                                this.dir_sort = (key, asc);
                                this.rebuild_rows();
                                debug_event(&format!("dir-sort {key:?} asc={asc}"));
                            }
                        }
                        // `FCMP_DEBUG_OP=delete|undo|redo`：脚本化跑一步写操作，验收
                        // 撤销栈与重做栈（撤销会重新扫描，所以只跑一次）。
                        if let Ok(op) = std::env::var("FCMP_DEBUG_OP") {
                            static DONE: std::sync::atomic::AtomicBool =
                                std::sync::atomic::AtomicBool::new(false);
                            if !DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                match op.as_str() {
                                    "undo" => this.undo(cx),
                                    "redo" => this.redo(cx),
                                    _ => {
                                        if let Some(row) =
                                            this.rows.iter().find(|row| !row.is_dir).cloned()
                                        {
                                            this.selected = Some(row.rel.clone());
                                            this.selected_side = Some(Side::Left);
                                            this.run_op(Action::Delete, cx);
                                        }
                                    }
                                }
                            }
                        }
                        // `FCMP_DEBUG_ARCHIVE=copy|move|delete|mkdir:名|rename:名`：脚本化跑一次
                        // 归档写操作，验收容器重写与撤销（只跑一次，写会重扫）。
                        if let Ok(spec) = std::env::var("FCMP_DEBUG_ARCHIVE") {
                            static ARCHIVED: std::sync::atomic::AtomicBool =
                                std::sync::atomic::AtomicBool::new(false);
                            if !ARCHIVED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                this.debug_archive(&spec, cx);
                            }
                        }
                    }
                    Err(err) => {
                        let cancelled = err.contains(trs("取消"));
                        debug_event(&format!("full-err: {err}"));
                        debug_event(if cancelled {
                            "full-cancelled: 全量扫描被中止"
                        } else {
                            "full-err: 全量扫描失败"
                        });
                        this.status = if cancelled {
                            tr("已中止比较（已经扫出来的行还留着）").into()
                        } else {
                            trf(format!("扫描失败：{err}")).into()
                        };
                        if cancelled {
                            // 同首层：让自动重新比较从「现在」重新算指纹。
                            this.refresh_stamp();
                        }
                    }
                }
                this.busy = false;
                this.cancel_scan = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 工具栏「停止」：置位中止开关，扫描线程在下一个目录 / 下一个待校验文件上退出。
    fn stop_scan(&mut self, cx: &mut Context<Self>) {
        let Some(cancel) = &self.cancel_scan else {
            return;
        };
        cancel.store(true, Ordering::Relaxed);
        self.status = tr("正在中止比较…").into();
        cx.notify();
    }

    /// 扫描完成后把「切标签页 / 重启时记下的」展开目录套回去。
    fn apply_pending_expanded(&mut self) {
        if self.pending_expanded.is_empty() {
            return;
        }
        for rel in std::mem::take(&mut self.pending_expanded) {
            self.expanded.insert(rel);
        }
    }

    /// 命令行第三个参数：把祖先目录都展开后选中该文件，直接展示内容差异。
    fn apply_preselect(&mut self, cx: &mut Context<Self>) {
        let Some(raw) = self.preselect.take() else {
            return;
        };
        let want = raw.trim_matches(['/', '\\']).replace('/', "\\");
        let parts: Vec<&str> = want.split('\\').collect();
        for cut in 1..parts.len() {
            self.expanded.insert(parts[..cut].join("\\"));
            self.expanded.insert(parts[..cut].join("/"));
        }
        self.rebuild_rows();
        let found = self
            .rows
            .iter()
            .position(|row| row.rel.replace('/', "\\") == want)
            .or_else(|| self.rows.iter().position(|row| row.rel.ends_with(&want)));
        if let Some(ix) = found {
            if self.rows[ix].is_dir {
                self.status = trf(format!("{want} 是目录，用鼠标点开即可")).into();
                cx.notify();
                return;
            }
            self.on_row_click(ix, Side::Left, gpui::Modifiers::default(), cx);
            // 截图 / 验收用：`FCMP_DEBUG_MENU=1` 时直接把右键菜单摆出来，
            // 因为合成的鼠标消息进不了 GPUI 窗口，菜单只能这样看。
            if std::env::var("FCMP_DEBUG_MENU").is_ok() && self.menu.is_none() {
                self.open_menu(ix, Side::Left, 620.0, 300.0, cx);
            }
            // 同理 `FCMP_DEBUG_LINES=diff|same|jump` 用来验收文件工具栏。
            if let Ok(mode) = std::env::var("FCMP_DEBUG_LINES") {
                match mode.as_str() {
                    "diff" => self.line_filter = LineFilter::Diff,
                    "same" => self.line_filter = LineFilter::Same,
                    "jump" => self.jump_line(true, cx),
                    _ => {}
                }
            }
            // `FCMP_DEBUG_JUMP=next|prev`：直接演一次跨文件跳差异。
            if let Ok(dir) = std::env::var("FCMP_DEBUG_JUMP") {
                match dir.as_str() {
                    "next" => self.jump_next_file(true, cx),
                    "prev" => self.jump_next_file(false, cx),
                    _ => {}
                }
            }
        } else {
            self.status = trf(format!("{want} 不在两侧的结果里")).into();
            cx.notify();
        }
    }

    /// 过滤掉同一次点击被重复投递的事件，并在这里认「双击」。
    ///
    /// 两件事必须用不同的判据，之前混在一起才导致「双击没反应」：
    /// 同一次物理点击被 gpui 投递两遍时，两次的坐标**完全一样**、间隔只有几毫秒；
    /// 而真正的双击在 200–400 ms 之后、坐标会差几个像素。所以重复投递按
    /// 「坐标相同 + 间隔 < 60 ms」判，双击按「同一行同一侧 + 间隔 < 500 ms」判。
    fn row_pressed(
        &mut self,
        index: usize,
        x: f32,
        y: f32,
        side: Side,
        modifiers: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        let now = std::time::Instant::now();
        if let Some((at, last_index, last_x, last_y)) = self.last_press {
            let same_spot = (last_x - x).abs() < 0.5 && (last_y - y).abs() < 0.5;
            if last_index == index && same_spot && now.duration_since(at).as_millis() < 60 {
                debug_event(&format!("row_pressed: duplicate for {index}, ignored"));
                return;
            }
        }
        self.last_press = Some((now, index, x, y));
        let double = matches!(self.last_row_click, Some((at, ix, s))
            if ix == index && s == side && now.duration_since(at).as_millis() < 500);
        if double {
            // 双击结束，再点一下要重新开始计数。
            self.last_row_click = None;
            debug_event(&format!("row {index} double click → 新标签打开"));
            return self.activate_row(index, side, modifiers, cx);
        }
        self.last_row_click = Some((now, index, side));
        self.on_row_click(index, side, modifiers, cx);
    }

    /// 「打开」这一行的语义：目录＝展开（双击时只展开不收起），文件＝在新标签里
    /// 做内容比较。双击、回车、右键「打开」都走这里，单击只负责选中。
    fn activate_row(
        &mut self,
        index: usize,
        side: Side,
        modifiers: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        if row.is_dir {
            // 双击目录时第一次点击已经把它展开了，这里再切换一次会立刻收回去。
            self.focus_on(side);
            self.selected = Some(row.rel.clone());
            if !self.expanded.contains(&row.rel) {
                self.expanded.insert(row.rel.clone());
                self.rebuild_rows();
            }
            self.status = trf(format!("{} · 已展开（{} 项）", row.rel, row.children)).into();
            cx.notify();
            return;
        }
        let _ = modifiers;
        self.open_row_in_tab(index, side, cx);
    }

    /// 把一行文件放到**新标签**里做内容比较，目录标签原样留着。
    /// 归档里的一侧（文件在 zip / rar / 7z 里）拼不出磁盘路径，只有一侧存在时
    /// 也没有「一对文件」可言，这两种情况退回就地打开。
    fn open_row_in_tab(&mut self, index: usize, side: Side, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        if row.is_dir {
            return;
        }
        // 打开就是「点的那一侧」发起：左侧那一格双击，就以左侧这份为准去找对侧同名文件。
        self.focus_on(side);
        let rel = row.rel.clone();
        let (left_root, right_root, in_archive) = match self.session.as_ref() {
            Some(session) => (
                PathBuf::from(&session.left_label),
                PathBuf::from(&session.right_label),
                PathBuf::from(&session.left_label).is_file()
                    || PathBuf::from(&session.right_label).is_file(),
            ),
            None => return,
        };
        if in_archive {
            self.status = trf(format!("{rel} 在归档里，只能在当前标签里比")).into();
            self.open_diff(index, cx);
            return;
        }
        let left = left_root.join(&rel);
        let right = right_root.join(&rel);
        if !(left.is_file() && right.is_file()) {
            // 只在一侧存在：就地打开，缺口那一栏照样看得见，状态行写清楚开的是哪一侧。
            let only = if left.is_file() {
                tr("左侧")
            } else if right.is_file() {
                tr("右侧")
            } else {
                tr("两侧都")
            };
            self.status = trf(format!("{only}有 {rel}，另一侧没有，就地打开")).into();
            self.open_diff(index, cx);
            return;
        }
        let left_text = left.to_string_lossy().to_string();
        let right_text = right.to_string_lossy().to_string();
        // 先把当前目录标签的状态记下来，再新开一个文件对标签。
        self.sync_tab();
        self.tabs.push(Tab {
            left: left_text.clone(),
            right: right_text.clone(),
            name: String::new(),
            selected: Some(row.name.clone()),
            expanded: Vec::new(),
            blank: false,
            pins: Vec::new(),
            // 文件对比较沿用当前这套规则（O12）。
            rules: self.current_rules(),
            grid_cols: Vec::new(),
            grid_cols_rel: String::new(),
            cache: None,
        });
        self.active = self.tabs.len() - 1;
        self.reset_compare();
        // 文件对标签是「这一份文件」，不是目录会话：名字清掉，标签照路径显示
        // 「左文件 - 右文件」，别顶着来源目录的会话名（UX-50）。
        self.tab_name.clear();
        self.home = false;
        self.left_path = left_text;
        self.right_path = right_text;
        self.preselect = None;
        self.editing = None;
        // 交给 `start_scan` 分派：两个普通文件→直接比内容；两个归档→当目录树比成员。
        self.start_scan(cx);
    }

    fn on_row_click(
        &mut self,
        index: usize,
        side: Side,
        modifiers: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        debug_event(&format!(
            "on_row_click index={index} rows={} selected={:?}",
            self.rows.len(),
            self.selected
        ));
        let Some(row) = self.rows.get(index).cloned() else {
            debug_event("on_row_click: no row at index");
            return;
        };
        debug_event(&format!(
            "on_row_click rel={} is_dir={} verdict={:?}",
            row.rel, row.is_dir, row.verdict
        ));
        // 点到哪一侧，哪一侧就成了活动侧：两侧各留一套选择，换侧不冲掉对面（UX-62）。
        self.focus_on(side);
        // Ctrl 点加选 / Shift 点整段选：只改多选集合，不展开目录、不打开文件。
        if modifiers.control || modifiers.shift {
            if modifiers.shift {
                match self
                    .multi_anchor
                    .clone()
                    .and_then(|anchor| self.rows.iter().position(|row| row.rel == anchor))
                {
                    Some(from) => {
                        let (start, end) = if from <= index {
                            (from, index)
                        } else {
                            (index, from)
                        };
                        self.multi = self.rows[start..=end]
                            .iter()
                            .map(|row| row.rel.clone())
                            .collect();
                    }
                    None => {
                        self.multi = vec![row.rel.clone()];
                        self.multi_anchor = Some(row.rel.clone());
                    }
                }
            } else if let Some(pos) = self.multi.iter().position(|one| one == &row.rel) {
                self.multi.remove(pos);
                if self.multi_anchor.as_deref() == Some(row.rel.as_str()) {
                    self.multi_anchor = self.multi.last().cloned();
                }
            } else {
                self.multi.push(row.rel.clone());
                self.multi_anchor = Some(row.rel.clone());
            }
            self.selected = Some(row.rel.clone());
            self.selected_side = Some(side);
            self.multi_side = Some(side);
            let count = self.multi.len();
            let (picked_l, picked_r) = self.picked_counts();
            let side_name = if side == Side::Left {
                tr("左侧")
            } else {
                tr("右侧")
            };
            self.status = if count > 1 {
                trf(format!(
                    "已选 {count} 项（左 {picked_l} / 右 {picked_r}）· 复制 / 移动 / 删除只对{side_name}生效"
                ))
                .into()
            } else {
                trf(format!("已选 {count} 项（左 {picked_l} / 右 {picked_r}）")).into()
            };
            cx.notify();
            return;
        }

        // 普通点击把多选收回这一行。
        self.multi = vec![row.rel.clone()];
        self.multi_side = Some(side);
        self.multi_anchor = Some(row.rel.clone());

        if row.is_dir {
            self.selected_side = Some(side);
            let opened = if self.expanded.contains(&row.rel) {
                self.expanded.remove(&row.rel);
                false
            } else {
                self.expanded.insert(row.rel.clone());
                true
            };
            self.rebuild_rows();
            self.status = trf(format!(
                "{} · {}（{} 项）",
                row.rel,
                if opened {
                    tr("已展开")
                } else {
                    tr("已收起")
                },
                row.children
            ))
            .into();
            cx.notify();
            return;
        }

        self.selected = Some(row.rel.clone());
        self.selected_side = Some(side);
        // 单击只选中：不读盘、不切视图。内容比较交给双击 / 回车 / 右键「打开」，
        // 那三个都走 `activate_row`，在新标签里开一对文件。
        if self.view != View::Dir || self.file.is_some() {
            self.view = View::Dir;
            self.file = None;
            self.overrides.clear();
            self.line_edit = None;
        }
        self.status = trf(format!("{} · 双击在新标签里打开对比", row.rel)).into();
        cx.notify();
    }

    /// 两个文件直接比：不进目录面板，按扩展名分派到文本 / 表格 / 图片 / 十六进制视图。
    // ====================================================================
    // ==== 6 文件比较 · 编辑保存 · 归档任务 ====
    // ====================================================================
    fn open_files(&mut self, left: PathBuf, right: PathBuf, cx: &mut Context<Self>) {
        // 同一对文件重读（外部改动触发的自动重比）时先记下眼睛在哪一行，
        // 比完拉回原处；换了一对文件就不带过去（R2）。
        self.restore = {
            let pair = (
                left.to_string_lossy().to_string(),
                right.to_string_lossy().to_string(),
            );
            self.pair
                .then(|| {
                    let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                        return None;
                    };
                    let rows = self.visible_rows();
                    let focus = self.line_focus.min(rows.len().saturating_sub(1));
                    let key = row_key(diff, *rows.get(focus)?)?;
                    Some(Restore {
                        left: pair.0,
                        right: pair.1,
                        key,
                        focus,
                        top: self.line_view.get().0.min(focus),
                    })
                })
                .flatten()
        };
        self.token += 1;
        let token = self.token;
        self.sync_pending = None;
        self.jump_after_load = None;
        self.jump_after_load_line = None;
        self.pair = true;
        self.busy = true;
        self.session = None;
        self.rows.clear();
        self.expanded.clear();
        self.editing = None;
        self.overrides.clear();
        self.grid_bytes = [None, None];
        self.clear_edit_history();
        self.line_edit = None;
        self.pins.clear();
        self.pin_pick = None;
        self.view = View::File;
        self.hex_start = 0;
        self.line_focus = 0;
        self.sel = None;
        self.open_gaps.clear();
        self.heat = None;
        self.file = None;
        self.clear_selection();
        self.selected = left
            .file_name()
            .map(|name| name.to_string_lossy().to_string());
        self.selected_side = Some(Side::Left);
        self.status = tr("读取…").into();
        self.refresh_sheets();
        self.persist();
        cx.notify();

        let align = self.align;
        let opts = self.diff_opts();
        let html_text = self.html_text;
        let table = self.table_settings();
        let grid = !self.grid_text;
        let struct_filter = self.struct_filter;
        // UX-56：用户给这个扩展名改过比较方式就照那一档出视图，改过的话连
        // 「网格 / 文本」这个开关都不看 —— 人家点名要十六进制，就别再给行视图。
        let rule = self.pair_rule();
        let table_any = self.table_mode_any();
        let pair_key = (
            left.to_string_lossy().to_string(),
            right.to_string_lossy().to_string(),
        );
        let task = cx.background_executor().spawn(async move {
            if rule != fileview::Rule::Auto {
                return fileview::forced(
                    rule,
                    &left,
                    &right,
                    align,
                    &opts,
                    html_text,
                    &table_any,
                    struct_filter,
                );
            }
            let mut json_note = None;
            // 结构化视图（FMT-02 JSON / FMT-04 Word / FMT-05 HTML）：网格模式下按路径配对，
            // `Ctrl+G` 仍可切回原文。
            let struct_kind = fileview::kind_of_path(&left).or(fileview::kind_of_path(&right));
            if let Some(kind) = struct_kind.filter(|_| grid) {
                let sides = (
                    fileview::SideInput::Local(left.clone()),
                    fileview::SideInput::Local(right.clone()),
                );
                match fileview::struct_grid(kind, &sides.0, &sides.1, struct_filter) {
                    Ok(view) => return view,
                    // 语法坏了不是错误页面，退回文本比，并在摘要里说一句为什么。
                    Err(err) => {
                        json_note = Some(trf(format!("{} 结构视图没开（{err}）", kind.label())))
                    }
                }
            }
            let mut view = match table {
                // 表格对齐（O5）：CSV / TSV 先按主键配对，再逐行比。
                // R3：默认走真网格（按列画格子），Ctrl+G 切回文本视图。
                Some(mode) if grid => fileview::table_grid(&left, &right, &mode, &opts),
                Some(mode) => fileview::table_view(&left, &right, &mode, align, &opts),
                None => fileview::build_sides(
                    fileview::SideInput::Local(left),
                    fileview::SideInput::Local(right),
                    align,
                    &opts,
                    html_text,
                ),
            };
            if let (Some(note), fileview::FileView::Lines { diff, .. }) = (json_note, &mut view) {
                diff.summary = format!("{note} · {}", diff.summary);
            }
            view
        });
        cx.spawn(async move |this, cx| {
            let view = task.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                this.busy = false;
                let summary = trf(view.summary_with(this.ignore_minor));
                // 两边真的逐行一样（没被忽略规则抹掉的差异）：这对文件在目录里就是「相同」。
                // 文件对标签是从目录行的双击开出来的，比完得把结论回填给来源目录标签 ——
                // 不然后面切回目录，那一行还挂着扫描阶段的「不同」（UX-49）。
                let identical = view_is_identical(&view)
                    && !this.ignore_ws
                    && !this.ignore_case
                    && !this.ignore_minor;
                // 这次加载是「写完之后的重读」时，状态行要留住那句写回提示，
                // 不能被「左 12 行 / 右 12 行，3 处差异」冲掉。
                let kept = this.pending_note.take();
                this.status = match &kept {
                    Some(note) => note.clone(),
                    None => summary.into(),
                };
                this.install_view(view);
                if identical {
                    this.note_file_same(kept.is_none(), cx);
                }
                this.kick_sheet_counts(cx);
                this.debug_after_load(cx);
                let restored = this.restore.take().is_some_and(|anchor| {
                    anchor.left == pair_key.0
                        && anchor.right == pair_key.1
                        && this.apply_restore(&anchor, cx)
                });
                if !restored {
                    this.x_shift = 0.0;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 选中某个文件行，并在后台准备它的内容视图（文本 / 表格 / 图片 / 二进制）。
    fn open_diff(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        // 换了文件就把上一份文件的未保存改动丢掉，免得写到别的文件上；
        // 手动对齐的行对也只属于上一份文件，一起清掉（O10）。
        if self.selected.as_deref() != Some(row.rel.as_str()) {
            self.overrides.clear();
            self.grid_bytes = [None, None];
            self.clear_edit_history();
            self.line_edit = None;
            self.pins.clear();
            self.pin_pick = None;
            self.sync_pending = None;
        }
        self.selected = Some(row.rel.clone());
        self.view = View::File;
        self.hex_start = 0;
        self.line_focus = 0;
        self.sel = None;
        self.open_gaps.clear();
        let (Some(session), rel) = (self.session.as_ref(), row.rel.clone()) else {
            return;
        };
        // 一侧是归档（zip / rar / 7z）时，成员要从归档里读字节，不能当磁盘路径拼。
        let side_of = |label: &str| -> fileview::SideInput {
            let root = PathBuf::from(label);
            if root.is_file() {
                fileview::SideInput::Member {
                    archive: root,
                    rel: rel.clone(),
                }
            } else {
                fileview::SideInput::Local(root.join(&rel))
            }
        };
        let left = side_of(&session.left_label);
        let right = side_of(&session.right_label);
        // 上次在这一份上崩过：磁盘没变就把草稿放回来（R8）。
        let restored = (self.overrides.is_empty())
            .then(|| self.draft_paths(&rel))
            .flatten()
            .and_then(|(left, right)| draft::load(&left, &right));
        if let Some(edits) = restored.clone() {
            self.overrides = edits;
        }
        let overrides = self.overrides.clone();
        self.status = match &restored {
            Some(edits) => trf(format!("已恢复上次未保存的改动（{} 处）", edits.len())).into(),
            None => trf(format!("读取 {rel} …")).into(),
        };
        self.file = None;
        // 换了文件，上一张热力图作废。
        self.heat = None;
        self.refresh_sheets();
        self.persist();
        cx.notify();

        let token = self.token;
        let align = self.align;
        let opts = self.diff_opts();
        let html_text = self.html_text;
        let table = self.table_settings();
        // 有未保存的行内改动时不进网格：改动只存在文本行上，网格里看不到会当成没改。
        let grid = !self.grid_text && self.overrides.is_empty();
        // 网格里没保存的格子改动：按内存内容重画，别拿磁盘原文把改动盖掉。
        let gbytes = self.grid_bytes.clone();
        let struct_filter = self.struct_filter;
        // UX-56：同一套「按扩展名改过的比较方式」。归档成员只认自动分派 ——
        // 十六进制 / 文本能从字节读，结构 / 表格要磁盘路径，这里不硬来。
        let rule = self.pair_rule();
        let table_any = self.table_mode_any();
        let local_pair = match (&left, &right) {
            (fileview::SideInput::Local(l), fileview::SideInput::Local(r)) => {
                Some((l.clone(), r.clone()))
            }
            _ => None,
        };
        let task = cx.background_executor().spawn(async move {
            if rule != fileview::Rule::Auto
                && overrides.is_empty()
                && let Some((l, r)) = local_pair.as_ref()
            {
                return fileview::forced(
                    rule,
                    l,
                    r,
                    align,
                    &opts,
                    html_text,
                    &table_any,
                    struct_filter,
                );
            }
            let mut json_note = None;
            // 结构化视图（FMT-02 JSON / FMT-04 Word / FMT-05 HTML）：两侧都能读出内容
            // （含归档成员，Word 除外）就按路径配对。
            if let Some(kind) = fileview::side_struct_kind(&left)
                .or(fileview::side_struct_kind(&right))
                .filter(|_| grid && overrides.is_empty())
            {
                match fileview::struct_grid(kind, &left, &right, struct_filter) {
                    Ok(view) => return view,
                    Err(err) => {
                        json_note = Some(trf(format!("{} 结构视图没开（{err}）", kind.label())))
                    }
                }
            }
            // 表格对齐（O5）：两侧都在磁盘上、且都是 CSV / TSV 才走表格视图。
            // 有未保存的行内改动时退回文本视图（改动只存在于文本行上）。
            if let (Some(mode), fileview::SideInput::Local(l), fileview::SideInput::Local(r)) =
                (table, &left, &right)
                && overrides.is_empty()
            {
                let view = if grid {
                    fileview::table_grid_sides(
                        &left,
                        &right,
                        gbytes[0].as_deref(),
                        gbytes[1].as_deref(),
                        &mode,
                        &opts,
                    )
                } else {
                    fileview::table_view(l, r, &mode, align, &opts)
                };
                return view;
            }
            let mut view = if overrides.is_empty() {
                fileview::build_sides(left, right, align, &opts, html_text)
            } else {
                fileview::build_edited_sides(left, right, &overrides, align, &opts, html_text)
            };
            if let (Some(note), fileview::FileView::Lines { diff, .. }) = (json_note, &mut view) {
                diff.summary = format!("{note} · {}", diff.summary);
            }
            view
        });

        cx.spawn(async move |this, cx| {
            let view = task.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                let summary = trf(view.summary_with(this.ignore_minor));
                // 两边真的逐行一样（没有被忽略规则抹掉的差异）：回到目录时这行就是「相同」。
                let identical = view_is_identical(&view)
                    && !this.ignore_ws
                    && !this.ignore_case
                    && !this.ignore_minor;
                let kept = this.pending_note.take();
                this.status = match &kept {
                    Some(note) => note.clone(),
                    None => summary.into(),
                };
                this.install_view(view);
                if identical {
                    this.note_file_same(kept.is_none(), cx);
                }
                this.kick_sheet_counts(cx);
                this.debug_after_load(cx);
                this.x_shift = 0.0;
                // 跨文件跳过来时，落地就滚到第一处（或最后一处）差异；
                // 写回后的重读则从「刚写的那一行」往后找，直接停在下一处待处理差异上。
                if let Some(forward) = this.jump_after_load.take() {
                    this.line_focus = if forward { usize::MAX } else { 0 };
                    if let Some(no) = this.jump_after_load_line.take()
                        && let Some(ix) = this.row_index_of_line_no(no)
                    {
                        this.line_focus = ix;
                    }
                    this.jump_line(forward, cx);
                } else {
                    this.jump_after_load_line = None;
                }
                // 插行之后重新读出来，光标落到新空行上接着编辑。
                if let Some((side, no)) = this.focus_after_load.take() {
                    this.focus_line_no(side, no, cx);
                }
                // `FCMP_DEBUG_EDIT=left:2` / `right:4`：读完之后直接进编辑态（截图用）。
                if let Ok(spec) = std::env::var("FCMP_DEBUG_EDIT") {
                    this.debug_start_edit(&spec, cx);
                    // `FCMP_DEBUG_SAVE=1`：接着改一段并落盘，验整条保存链路（只跑一次）。
                    static SAVED: std::sync::Once = std::sync::Once::new();
                    if std::env::var("FCMP_DEBUG_SAVE").is_ok() {
                        let mut fire = false;
                        SAVED.call_once(|| fire = true);
                        if fire {
                            if let Some(edit) = this.line_edit.as_mut() {
                                edit.text.push_str(" // fcmp");
                                edit.caret = edit.text.chars().count();
                            }
                            this.commit_line_edit(cx);
                            this.save_edits(cx);
                        }
                    }
                }
                // `FCMP_DEBUG_HUNK=right:8`：读完后把第 8 行所在的一段整段写到右侧（验收用）。
                if let Ok(spec) = std::env::var("FCMP_DEBUG_HUNK") {
                    static WROTE: std::sync::Once = std::sync::Once::new();
                    let mut fire = false;
                    WROTE.call_once(|| fire = true);
                    if fire {
                        this.debug_write_hunk(&spec, cx);
                    }
                }
                // `FCMP_DEBUG_IMG=overlay|heat`：直接切图片看法（截图用）。
                if let Ok(mode) = std::env::var("FCMP_DEBUG_IMG")
                    && matches!(this.file, Some(FileView::Image { .. }))
                {
                    let want = match mode.as_str() {
                        "overlay" => Some(ImageMode::Overlay),
                        "heat" => Some(ImageMode::Heat),
                        "side" => Some(ImageMode::Side),
                        _ => None,
                    };
                    if let Some(want) = want {
                        set_image_mode(this, want, cx);
                    }
                }
                // `FCMP_DEBUG_DIFF_LIST=1`：读完直接把差异列表浮层摆开（截图 / 验收用）。
                // 合成的按键进不了 GPUI 窗口，`Ctrl+Shift+L` 只能用这条代替。
                if std::env::var("FCMP_DEBUG_DIFF_LIST").is_ok() {
                    this.diff_list_open = true;
                }
                // `FCMP_DEBUG_LINE_MENU=1`：直接摆出文件行的右键菜单（截图用）。
                if std::env::var("FCMP_DEBUG_LINE_MENU").is_ok()
                    && let Some(FileView::Lines { diff, .. }) = this.file.as_ref()
                {
                    let first = diff.lines.iter().position(|line| {
                        !matches!(line.kind, LineKind::Same | LineKind::Minor | LineKind::Note)
                    });
                    if let Some(ix) = first {
                        this.open_line_menu(ix, Side::Left, 520.0, 360.0, cx);
                    }
                }
                // `FCMP_DEBUG_ROW=ins:left:2` / `del:right:3`：读完后插一行或删一行（验收用，只跑一次）。
                if let Ok(spec) = std::env::var("FCMP_DEBUG_ROW") {
                    static ROW: std::sync::Once = std::sync::Once::new();
                    let mut fire = false;
                    ROW.call_once(|| fire = true);
                    if fire {
                        this.debug_row(&spec, cx);
                    }
                }
                // `FCMP_DEBUG_STRUCT=step:right|sync:right|adopt:left`：结构化视图里跑一遍
                // （验收用；合成不出 Ctrl+Shift+R/L，只能靠这条）——`debug_after_load` 里实现。
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 验收用：结构化视图里按 `what:side[:值]` 跑一遍。
    /// `step:right` 只出确认条，`sync:right` 真写，`adopt:left` 单处采用，`edit:left:<原文>` 改一处。
    fn debug_struct(&mut self, spec: &str, cx: &mut Context<Self>) {
        let parts: Vec<&str> = spec.splitn(3, ':').collect();
        let what = parts.first().copied().unwrap_or_default();
        let side = match parts.get(1).copied().unwrap_or("right") {
            "left" => Side::Left,
            _ => Side::Right,
        };
        debug_event(&format!(
            "struct-hook what={what} side={} view={:?}",
            side_label(side),
            self.structural_kind()
        ));
        match what {
            "step" => self.struct_sync_step(side, cx),
            "sync" => {
                self.struct_sync_step(side, cx);
                self.struct_sync_all(side, cx);
            }
            "adopt" => self.grid_adopt_cell(side, cx),
            // `only` / `fold1` / `fold2` / `plain`：只看差异 / 折叠到第 1、2 层 / 全展开（FMT-06）。
            "only" | "fold1" | "fold2" | "plain" => {
                self.struct_filter = match what {
                    "only" => fc_core::structview::Filter {
                        only_diff: true,
                        max_depth: None,
                    },
                    "fold1" => fc_core::structview::Filter {
                        only_diff: false,
                        max_depth: Some(1),
                    },
                    "fold2" => fc_core::structview::Filter {
                        only_diff: false,
                        max_depth: Some(2),
                    },
                    _ => fc_core::structview::Filter::default(),
                };
                debug_event(&format!(
                    "struct-hook filter={}",
                    self.struct_filter.label()
                ));
                self.reload_file_view(cx);
            }
            "edit" => {
                let value = parts.get(2).copied().unwrap_or_default().to_string();
                let (pos, col) = self.grid_cursor;
                let col = match self.file.as_ref() {
                    Some(FileView::Grid(data)) => Self::struct_value_col(data),
                    _ => col,
                };
                match self.file.as_ref() {
                    Some(FileView::Grid(data)) if data.grid.rows.get(pos).is_some() => {
                        self.commit_cell_edit(pos, col, side, value, cx)
                    }
                    _ => {
                        self.status = tr("结构化视图里才这样改").into();
                        cx.notify();
                    }
                }
            }
            _ => {
                self.status = trf(format!("FCMP_DEBUG_STRUCT 认不出「{what}」")).into();
                cx.notify();
            }
        }
    }

    /// 截图 / 验收用：`ins:left:2` 在第 2 行下方插一行，`del:right:3` 删掉右第 3 行。
    fn debug_row(&mut self, spec: &str, cx: &mut Context<Self>) {
        let parts: Vec<&str> = spec.split(':').collect();
        if parts.len() != 3 {
            return;
        }
        let side = match parts[1] {
            "left" => Side::Left,
            _ => Side::Right,
        };
        let Ok(no) = parts[2].parse::<usize>() else {
            return;
        };
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return;
        };
        let Some(ix) = diff.lines.iter().position(|line| match side {
            Side::Left => line.left_no == Some(no),
            Side::Right => line.right_no == Some(no),
        }) else {
            return;
        };
        self.edit_row(ix, side, parts[0] == "ins", None, cx);
    }

    /// 截图 / 验收用：按 `copy` / `move` / `delete` / `mkdir:名字` / `rename:名字` 跑一次归档写。
    fn debug_archive(&mut self, spec: &str, cx: &mut Context<Self>) {
        let (op, arg) = match spec.split_once(':') {
            Some((op, arg)) => (op, arg),
            None => (spec, ""),
        };
        debug_event(&format!("debug_archive op={op} arg={arg}"));
        match op {
            "copy" | "move" => {
                let rels = self.batch_rels();
                if rels.is_empty() {
                    self.status = tr("没有选中的行").into();
                    cx.notify();
                    return;
                }
                let move_it = op == "move";
                self.transfer(Side::Left, Side::Right, rels, move_it, cx);
            }
            "delete" => self.run_op(Action::Delete, cx),
            "mkdir" => {
                let parent = self
                    .selected
                    .clone()
                    .filter(|rel| self.rows.iter().any(|row| &row.rel == rel && row.is_dir))
                    .unwrap_or_default();
                self.prompt = Some(Prompt {
                    kind: PromptKind::NewFolder { parent },
                    text: arg.to_string(),
                });
                self.commit_prompt(cx);
            }
            "rename" => {
                let Some(rel) = self.selected.clone() else {
                    return;
                };
                let Some(side) = self.write_side(&rel) else {
                    return;
                };
                self.prompt = Some(Prompt {
                    kind: PromptKind::Rename { rel, side },
                    text: arg.to_string(),
                });
                self.commit_prompt(cx);
            }
            other => {
                self.status = trf(format!("未知的 FCMP_DEBUG_ARCHIVE：{other}")).into();
                cx.notify();
            }
        }
    }

    /// 截图 / 验收用：按 `left:3` / `right:4` / `3` 直接进入某一行编辑态。
    fn debug_start_edit(&mut self, spec: &str, cx: &mut Context<Self>) {
        let (side, rest) = match spec.split_once(':') {
            Some(("right", rest)) => (Side::Right, rest),
            Some(("left", rest)) => (Side::Left, rest),
            _ => (Side::Left, spec),
        };
        let Ok(no) = rest.trim().parse::<usize>() else {
            return;
        };
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return;
        };
        let Some(ix) = diff.lines.iter().position(|line| match side {
            Side::Left => line.left_no == Some(no),
            Side::Right => line.right_no == Some(no),
        }) else {
            return;
        };
        self.start_line_edit(ix, side, cx);
    }

    /// 验收用：`right:8` / `left:8` 把第 8 行所在的一段整段写到指定一侧。
    fn debug_write_hunk(&mut self, spec: &str, cx: &mut Context<Self>) {
        let (target, rest) = match spec.split_once(':') {
            Some(("right", rest)) => (Side::Right, rest),
            Some(("left", rest)) => (Side::Left, rest),
            _ => (Side::Right, spec),
        };
        let Ok(no) = rest.trim().parse::<usize>() else {
            return;
        };
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return;
        };
        let Some(ix) = diff
            .lines
            .iter()
            .position(|line| line.left_no == Some(no) || line.right_no == Some(no))
        else {
            return;
        };
        self.write_hunk(ix, target, cx);
    }

    /// 文件视图里点一行：单击记住位置，双击就地编辑那一侧的行。
    fn file_click(&mut self, diff_ix: usize, pos: usize, side: Side, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        let double = matches!(self.last_file_click, Some((at, ix, s))
            if ix == diff_ix && s == side && now.duration_since(at).as_millis() < 450);
        self.last_file_click = Some((now, diff_ix, side));
        // 鼠标按住拖过别的行：整段选上，不当成单击换行（拖完松手在行上清掉锚点）。
        if let Some(anchor) = self.sel_drag {
            self.sel = Some((anchor, pos));
            self.line_focus = pos;
            self.selected_side = Some(side);
            self.focus_side = Some(side);
            let note = self.selection_note();
            self.status = note.into();
            cx.notify();
            return;
        }
        self.line_focus = pos;
        self.selected_side = Some(side);
        // 点哪一栏，焦点就落到哪一栏（UX-07）：`F2` 跟着编辑这一侧。
        self.focus_side = Some(side);
        self.sel = None;
        if double {
            self.start_line_edit(diff_ix, side, cx);
        } else {
            cx.notify();
        }
    }

    // ====================================================================
    // ==== 3.5 选区与焦点侧（UX-07）====
    // ====================================================================

    /// 文件行号（左优先、右兜底）：状态行写「第几行」用。
    fn file_line_no(&self, diff_ix: usize) -> Option<usize> {
        match self.file.as_ref() {
            Some(FileView::Lines { diff, .. }) => diff
                .lines
                .get(diff_ix)
                .and_then(|line| line.left_no.or(line.right_no)),
            _ => None,
        }
    }

    /// 选区落到文件行坐标里的区间 `[起, 止]`（折叠条 / 分批条也算它代表的那几行）。
    fn selection_lines(&self) -> Option<(usize, usize)> {
        let (a, b) = self.sel?;
        let rows = self.visible_rows();
        if rows.is_empty() {
            return None;
        }
        let lo = a.min(b).min(rows.len() - 1);
        let hi = a.max(b).min(rows.len() - 1);
        let mut span: Option<(usize, usize)> = None;
        for row in &rows[lo..=hi] {
            if let Some((first, last)) = Self::row_file_span(row) {
                span = merge_span(span, (first, last));
            }
        }
        span
    }

    /// 选区盖住了哪几段差异（`hunk_spans` 里的区间）。
    fn selected_hunks(&self) -> Vec<(usize, usize)> {
        let Some((lo, hi)) = self.selection_lines() else {
            return Vec::new();
        };
        hunks_in(lo, hi, &self.all_hunks())
    }

    /// 选区的状态行说明：选了几行、里面几处差异、按什么键能只写这几段。
    fn selection_note(&self) -> String {
        let Some((a, b)) = self.sel else {
            return String::new();
        };
        let count = a.max(b) - a.min(b) + 1;
        let hunks = self.selected_hunks().len();
        let where_to = if hunks == 0 {
            tr("选中的行里没有差异").to_string()
        } else {
            trf(format!("其中 {hunks} 处差异 · Ctrl+R / Ctrl+L 只写这几段"))
        };
        trf(format!("已选 {count} 行 · {where_to} · Esc 取消选区"))
    }

    /// 把光标挪到第 `pos` 个可见行；`extend` 时从原位置（没选区就当前行）拉出选区。
    fn move_row(&mut self, pos: usize, extend: bool, cx: &mut Context<Self>) {
        let rows = self.visible_rows();
        if rows.is_empty() {
            return;
        }
        let pos = pos.min(rows.len() - 1);
        if extend {
            let anchor = self.sel.map(|(a, _)| a).unwrap_or(self.line_focus);
            self.sel = Some((anchor, pos));
        } else {
            self.sel = None;
        }
        self.line_focus = pos;
        self.line_list
            .scroll_to_item(self.item_ix(pos), ScrollStrategy::Center);
        // 状态行跟着光标走：有选区就说选了几行、里面几处差异；没有就说现在是第几行。
        // （以前只有 F7 会写状态，用箭头挪完光标还挂着上一处的「第 x/y 处差异」。）
        let note = if self.sel.is_some() {
            self.selection_note()
        } else {
            let no = rows.get(pos).and_then(|row| match row {
                SectionRow::Line(ix) => self.file_line_no(*ix),
                SectionRow::Pair(l, _) => self.file_line_no(*l),
                _ => None,
            });
            // 只报「现在是第几行」：diff 的行是「左删一行 + 右增一行」分开记的，
            // 拿它当「共几行」会报得比文件实际行数多，不如不报。
            trf(format!(
                "第 {} 行 · Shift+↑↓ 拉选区 · F7 跳到下一处差异",
                no.map(|no| no.to_string())
                    .unwrap_or_else(|| "?".to_string())
            ))
        };
        if !note.is_empty() {
            self.status = note.into();
        }
        cx.notify();
    }

    /// 当前页有多少行（翻页键一次走这么多）：取列表报上来的视口高度，兜底 20 行。
    fn page_rows(&self) -> usize {
        let (start, end) = self.line_view.get();
        end.saturating_sub(start).max(5)
    }

    /// `Alt+←/→`：切焦点侧。焦点决定 `F2` 编辑哪一栏，路径框那一侧描边亮一档。
    fn focus_pane(&mut self, side: Side, cx: &mut Context<Self>) {
        self.focus_side = Some(side);
        self.selected_side = Some(side);
        let label = if side == Side::Left {
            tr("左")
        } else {
            tr("右")
        };
        let tail = if matches!(self.file, Some(FileView::Lines { .. })) {
            trs(" · F2 编辑这一栏的当前行")
        } else {
            ""
        };
        self.status = trf(format!("焦点：{label}侧{tail}")).into();
        cx.notify();
    }

    /// 点在文件面板的空白处 / 提示处也算选中那一栏：没有行可点的时候，
    /// `Ctrl+S` 与 `F2` 也得知道是哪一侧。`announce` 为假时只改侧、不动状态行
    /// （行上那一下自己已经写了提示，别被盖掉）。
    fn pick_pane(&mut self, side: Side, announce: bool, cx: &mut Context<Self>) {
        if self.selected_side == Some(side) && self.focus_side == Some(side) {
            return;
        }
        self.selected_side = Some(side);
        self.focus_side = Some(side);
        if announce {
            let label = if side == Side::Left {
                tr("左侧")
            } else {
                tr("右侧")
            };
            self.status = trf(format!("已选定{label}：Ctrl+S 只保存这一侧")).into();
        }
        cx.notify();
    }

    /// `F2`（文本视图）：就地编辑焦点侧当前这一行。
    fn edit_focused_line(&mut self, cx: &mut Context<Self>) {
        let side = self.focus_side.or(self.selected_side).unwrap_or(Side::Left);
        if !matches!(self.file, Some(FileView::Lines { .. })) {
            self.status = tr("行内编辑在文本视图里：Ctrl+G 切过去").into();
            cx.notify();
            return;
        }
        let rows = self.visible_rows();
        let Some(row) = rows.get(self.line_focus) else {
            return;
        };
        let ix = match row {
            SectionRow::Line(ix) => Some(*ix),
            SectionRow::Pair(l, r) => {
                if side == Side::Left {
                    Some(*l)
                } else {
                    Some(*r)
                }
            }
            _ => None,
        };
        let Some(ix) = ix else {
            self.status = tr("这一行是折叠提示，先展开再编辑").into();
            cx.notify();
            return;
        };
        self.start_line_edit(ix, side, cx);
    }

    /// 进入某一行的就地编辑。
    fn start_line_edit(&mut self, diff_ix: usize, side: Side, cx: &mut Context<Self>) {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            self.status = tr("只有文本视图可以编辑").into();
            cx.notify();
            return;
        };
        let Some(line) = diff.lines.get(diff_ix) else {
            return;
        };
        let no = match side {
            Side::Left => line.left_no,
            Side::Right => line.right_no,
        };
        let Some(no) = no else {
            self.status = tr("这一行在这一侧没有内容，换一侧编辑，或先在对面添一行").into();
            cx.notify();
            return;
        };
        let text = self
            .overrides
            .of(side)
            .get(&no)
            .cloned()
            .unwrap_or_else(|| line.text.clone());
        let caret = text.chars().count();
        self.line_edit = Some(LineEdit {
            index: diff_ix,
            side,
            text,
            caret,
        });
        // 编辑的那一行滚进视野中央。
        if let Some(pos) = self.visible_rows().iter().position(|row| match row {
            SectionRow::Line(ix) => *ix == diff_ix,
            SectionRow::Pair(l, r) => *l == diff_ix || *r == diff_ix,
            SectionRow::Gap { .. } | SectionRow::Fold { .. } | SectionRow::More { .. } => false,
        }) {
            self.line_focus = pos;
            self.line_list
                .scroll_to_item(self.item_ix(pos), ScrollStrategy::Center);
        }
        self.status = trf(format!(
            "编辑第 {no} 行（{}）· Enter 确认 · Ctrl+Enter 下方插行 · Ctrl+Shift+K 删行 · Ctrl+S 保存",
            if side == Side::Left { tr("左") } else { tr("右") }
        ))
        .into();
        cx.notify();
    }

    /// 编辑框里每敲一个键，就把这一行的当前文本当成临时改动重算一遍差异：
    /// 对面那栏的配对、差异计数、概览条立刻跟着变（BC 的实时重比，不必等 Enter）。
    /// 临时改动只进副本，不写进 `overrides`，所以 Esc 取消后 Ctrl+S 不会把它带进文件。
    ///
    /// 防抖：连续敲键时只保留最后一次，停手 300 ms 再重算。否则每敲一个字符就把
    /// 两份文件重对齐一遍，大文件里按键会明显发涩（BUG-15）。
    fn live_preview(&mut self, cx: &mut Context<Self>) {
        /// 停手多久才重算：太短仍会一顿一顿，太长「对面那栏跟着变」就看不出来了。
        const DEBOUNCE_MS: u64 = 300;
        if self.line_edit.is_none() {
            return;
        }
        self.live_epoch = self.live_epoch.wrapping_add(1);
        let epoch = self.live_epoch;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(DEBOUNCE_MS))
                .await;
            this.update(cx, |this, cx| {
                // 又敲了键（或被别的动作打断）：这一轮作废，交给最后一轮。
                if this.live_epoch != epoch || this.line_edit.is_none() {
                    return;
                }
                this.live_preview_now(cx);
            })
            .ok();
        })
        .detach();
    }

    fn live_preview_now(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.line_edit.clone() else {
            return;
        };
        let Some(rel) = self.selected.clone() else {
            return;
        };
        let no = {
            let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                return;
            };
            if live_budget_exceeded(diff.left_total, diff.right_total) {
                self.status = tr("文件较大：编辑中不实时重算，按 Enter 立刻重比").into();
                cx.notify();
                return;
            }
            let Some(line) = diff.lines.get(edit.index) else {
                return;
            };
            match edit.side {
                Side::Left => line.left_no,
                Side::Right => line.right_no,
            }
        };
        let Some(no) = no else {
            return;
        };
        let mut overrides = self.overrides.clone();
        overrides.of_mut(edit.side).insert(no, edit.text.clone());
        let (left, right) = self.side_inputs(&rel);
        let align = self.align;
        let opts = self.diff_opts();
        let html_text = self.html_text;
        let view = match (left, right) {
            (Some(left), Some(right)) => {
                fileview::build_edited_sides(left, right, &overrides, align, &opts, html_text)
            }
            _ => return,
        };
        // 重算之后行下标会漂，按「这一侧的第几行」重新认回同一行，编辑框才不会跑掉。
        let index = match &view {
            FileView::Lines { diff, .. } => diff.lines.iter().position(|line| match edit.side {
                Side::Left => line.left_no == Some(no),
                Side::Right => line.right_no == Some(no),
            }),
            _ => None,
        };
        self.install_view(view);
        self.line_edit = Some(LineEdit {
            index: index.unwrap_or(edit.index),
            ..edit
        });
        // 折叠状态刻意保留：重算后相同行段还是按「第几行开始」认，行号没大动就照样收着。
        // 以前这里 `open_gaps.clear()`，每敲一个键就把用户展开的段全收回去（BUG-15）。
        cx.notify();
    }

    /// 把编辑框里的文本记成该行的改动，然后重算这一份文件的差异。
    fn commit_line_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.line_edit.take() else {
            return;
        };
        let no = {
            let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                return;
            };
            let Some(line) = diff.lines.get(edit.index) else {
                return;
            };
            match edit.side {
                Side::Left => line.left_no,
                Side::Right => line.right_no,
            }
        };
        let Some(no) = no else {
            return;
        };
        self.note_edit_undo(edit.side);
        self.set_line_text(edit.side, no, edit.text.clone());
        self.refresh_edited(cx);
        self.status = trf(format!(
            "第 {no} 行已改（未保存 {} 行）· Ctrl+S 写回",
            self.overrides.len()
        ))
        .into();
        cx.notify();
    }

    /// 动内存里的改动之前，先把**这一侧**的旧状态压进它自己的撤销栈：
    /// Ctrl+Z 一步步退，另一侧已经改的内容不受影响（最多 200 步）。
    fn note_edit_undo(&mut self, side: Side) {
        let slot = side_slot(side);
        let snap = self.overrides.side(side);
        if self.undo_edits[slot].len() >= 200 {
            self.undo_edits[slot].remove(0);
        }
        self.undo_edits[slot].push(snap);
        // 新改动一进来，这一侧原来能重做的分支就作废（和编辑器一致）。
        self.redo_edits[slot].clear();
    }

    /// 记「这一行现在是这个文本」。
    ///
    /// 这一侧还没有整段替换时记成单行改动（行号对着磁盘原文件）；已经有了就得记成
    /// 一行的整段替换 —— 否则回放时行号会和替换后的视图错位。
    fn set_line_text(&mut self, side: Side, no: usize, text: String) {
        if self.overrides.has_splices(side) {
            self.overrides.splices_mut(side).push(edit::Splice {
                at: no.saturating_sub(1),
                until: no,
                lines: vec![text],
            });
        } else {
            self.overrides.of_mut(side).insert(no, text);
        }
    }

    /// 记一整段替换：`at..until` 换成 `lines`，只改内存，Ctrl+S 才写盘。
    fn splice_edit(&mut self, side: Side, at: usize, until: usize, lines: Vec<String>) {
        self.overrides
            .splices_mut(side)
            .push(edit::Splice { at, until, lines });
    }

    /// 网格里读某一侧的当前内容：有未保存的格子改动就用内存那份，否则读原文。
    fn read_grid_side(
        &self,
        side: Side,
        base: &std::path::Path,
        rel: &str,
        archive: bool,
    ) -> Result<Vec<u8>, String> {
        if let Some(bytes) = self.grid_bytes_of(side) {
            return Ok(bytes.to_vec());
        }
        read_side_bytes(base, rel, archive)
    }

    /// 网格里有没有还没保存的格子改动。
    fn has_grid_edits(&self) -> bool {
        self.grid_bytes.iter().any(Option::is_some)
    }

    fn grid_bytes_of(&self, side: Side) -> Option<&[u8]> {
        let at = if side == Side::Left { 0 } else { 1 };
        self.grid_bytes[at].as_deref()
    }

    /// 动网格内存之前，先把**这一侧**的整份字节快照压进撤销栈（Ctrl+Z 一格一格退）。
    fn note_grid_undo(&mut self, side: Side) {
        let slot = side_slot(side);
        let snap = self.grid_bytes[slot].clone();
        if self.grid_undo[slot].len() >= 200 {
            self.grid_undo[slot].remove(0);
        }
        self.grid_undo[slot].push(snap);
        self.grid_redo[slot].clear();
    }

    /// 记下这一侧网格的新内容（只改内存；Ctrl+S 才落盘）。
    fn set_grid_bytes(&mut self, side: Side, bytes: Vec<u8>) {
        let at = if side == Side::Left { 0 } else { 1 };
        self.grid_bytes[at] = Some(bytes);
    }

    /// 按内存里的字节把网格重画一遍（不走 open_files / open_diff：那两个会把改动清掉）。
    fn refresh_grid(&mut self, cx: &mut Context<Self>) {
        let Some(rel) = self.selected.clone() else {
            cx.notify();
            return;
        };
        let (Some(left), Some(right)) = self.side_inputs(&rel) else {
            cx.notify();
            return;
        };
        let Some(mode) = self.table_settings() else {
            cx.notify();
            return;
        };
        let opts = self.diff_opts();
        let lb = self.grid_bytes[0].clone();
        let rb = self.grid_bytes[1].clone();
        let view =
            fileview::table_grid_sides(&left, &right, lb.as_deref(), rb.as_deref(), &mode, &opts);
        let (pos, col) = self.grid_cursor;
        self.install_view(view);
        self.grid_cursor = (pos, col);
        self.grid_restore = Some((pos, col));
        cx.notify();
    }

    /// Ctrl+S 时把网格的两侧改动写回去（本地文件走 `ops`，归档成员整份换）。
    /// 只保存当前所在侧的格子改动，另一侧留在内存。
    fn save_grid_side(&mut self, side: Side, cx: &mut Context<Self>) {
        let slot = side_slot(side);
        let Some(bytes) = self.grid_bytes[slot].clone() else {
            self.status = tr("这一侧没有要保存的修改").into();
            cx.notify();
            return;
        };
        let Some((base, rel, archive)) = self.grid_target(side) else {
            self.status = tr("找不到这一侧的文件").into();
            cx.notify();
            return;
        };
        let name = side_label(side);
        if archive {
            self.grid_bytes[slot] = None;
            self.grid_undo[slot].clear();
            self.grid_redo[slot].clear();
            self.start_jobs(
                vec![Job::WriteMember {
                    target: base,
                    rel: rel.clone(),
                    bytes,
                }],
                trf(format!("保存到归档（{}）", name)),
                Some(rel),
                cx,
            );
            return;
        }
        let path = if rel.is_empty() {
            base.clone()
        } else {
            base.join(&rel)
        };
        match apply::commit(
            &mut self.ops,
            &path,
            bytes,
            trf(format!("保存表格改动（{}）", name)),
        ) {
            Ok(true) => {
                self.grid_bytes[slot] = None;
                self.grid_undo[slot].clear();
                self.grid_redo[slot].clear();
                if let Some(index) = self.cursor_index() {
                    self.open_diff(index, cx);
                }
                self.status = trf(format!("已保存（{} 1 格）", name)).into();
                cx.notify();
            }
            Ok(false) => {}
            Err(err) => {
                self.status = trf(format!("保存失败：{}", err)).into();
                cx.notify();
            }
        }
    }

    /// 当前比较规则：忽略空白 / 忽略大小写。界面把「只差空白或大小写」的行
    /// 配成同一行并标成次要差异，所以这一对开关直接决定次要差异的多少。
    fn diff_opts(&self) -> fc_core::DiffOptions {
        fc_core::DiffOptions {
            ws: if self.ignore_ws {
                fc_core::WsPolicy::All
            } else {
                fc_core::WsPolicy::None
            },
            ignore_case: self.ignore_case,
            ignore_blank: false,
            ignore_lines: self.ignore_lines.clone(),
        }
    }

    /// 换一种对齐算法：标准 → Myers → Patience → 标准，然后把当前文件按新算法重算。
    fn cycle_align(&mut self, cx: &mut Context<Self>) {
        self.align = match self.align {
            Align::Standard => Align::Myers,
            Align::Myers => Align::Patience,
            Align::Patience => Align::Standard,
        };
        self.status = trf(format!("对齐算法：{}", self.align.label())).into();
        self.remember_rules();
        self.recompare_current(cx);
    }

    /// 改了比较规则（对齐算法 / 忽略空白 / 忽略大小写）之后，把当前文件重算一遍。
    /// 把建好的视图装上去：手动对齐的行对在这里重新应用一次（O10），
    /// 这样刷新、改选项、编辑后重建视图，钉过的行仍然钉在一起。
    /// 外部改动重比完：把光标与视口拉回原来那一处（R2）。返回是否真的找回来了。
    fn apply_restore(&mut self, anchor: &Restore, cx: &mut Context<Self>) -> bool {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return false;
        };
        let rows = self.visible_rows();
        let Some(found) = restore_row(diff, &rows, anchor) else {
            return false;
        };
        let top = (anchor.top + found)
            .saturating_sub(anchor.focus)
            .min(rows.len() - 1);
        self.line_focus = found;
        self.line_list
            .scroll_to_item(self.item_ix(top), ScrollStrategy::Top);
        debug_event(&format!(
            "restore: 光标回到第 {found} 行（原 {}）",
            anchor.focus
        ));
        cx.notify();
        true
    }

    fn install_view(&mut self, mut view: FileView) {
        if !self.pins.is_empty() {
            fileview::apply_pins(&mut view, &self.pins);
        }
        // 审阅进度（R1-3）：「共几处」在第一次打开这份文件时定下来，之后重算 / 应用
        // 都不再改基数——否则每处理一处总数跟着少一处，「已处理」永远回到 0。
        let same_file = self.review_rel.is_some() && self.review_rel == self.selected;
        // 换了视图就把网格的临时状态重来：列宽按新内容量一遍，选区回到左上。
        if let FileView::Grid(data) = &view {
            // 同一份文件（切回标签、重启恢复、改规则重算）沿用拖过的列宽；换了文件才按内容重量。
            // 认「这份列宽属于谁」，不能用 reset 过的审阅状态猜。
            let fresh = grid_widths(&data.grid);
            let keep = keep_grid_cols(
                &self.grid_cols,
                &self.grid_cols_rel,
                self.selected.as_deref(),
                &fresh,
            );
            self.grid_cols = if keep { self.grid_cols.clone() } else { fresh };
            self.grid_cols_rel = self.selected.clone().unwrap_or_default();
            self.grid_x = 0.0;
            self.grid_drag = None;
            self.grid_cell_drag = false;
            let rows = data.grid.rows.len();
            if self.grid_cursor.0 >= rows {
                self.grid_cursor = (0, 0);
                self.grid_sel = None;
            }
        }
        // 审阅进度（R1-3）：「共几处」在第一次打开这份文件时定下来，之后重算 / 应用
        // 都不再改基数——否则每处理一处总数跟着少一处，「已处理」永远回到 0。
        let hunks = match &view {
            FileView::Lines { diff, .. } => hunk_spans(diff).len(),
            _ => 0,
        };
        if !same_file {
            self.review_rel = self.selected.clone();
            self.review_total = Some(hunks);
        }
        self.file = Some(view);
    }

    /// 手动对齐（O10，Ctrl+M）：第一次按记住这一侧的第几行，第二次按另一侧的一行，
    /// 就把这两行钉进同一行（同一 hunk，一行显示）。行号换成从 0 数存。
    fn pin_current_line(&mut self, cx: &mut Context<Self>) {
        let Some((side, line_no, _rel)) = self.pointer_line() else {
            self.status = tr("先选一行（左右都行）再按 Ctrl+M").into();
            return cx.notify();
        };
        let kind = match self.file.as_ref() {
            Some(FileView::Lines { diff, .. }) => diff
                .lines
                .iter()
                .find(|line| match side {
                    Side::Left => line.left_no == Some(line_no),
                    Side::Right => line.right_no == Some(line_no),
                })
                .map(|line| line.kind),
            _ => None,
        };
        if kind.is_none() {
            self.status = tr("这个视图里没有可对齐的行").into();
            return cx.notify();
        }
        if kind == Some(LineKind::Same) {
            self.status = tr("这一行两侧本来就对上了，不用对齐").into();
            return cx.notify();
        }
        let side_label = if side == Side::Left {
            tr("左侧")
        } else {
            tr("右侧")
        };
        match self.pin_pick {
            None => {
                self.pin_pick = Some((side, line_no - 1));
                self.status = trf(format!(
                    "已选{side_label}第 {line_no} 行，去另一侧选一行按 Ctrl+M 对齐"
                ))
                .into();
            }
            Some((first_side, _first_no)) if first_side == side => {
                self.pin_pick = Some((side, line_no - 1));
                self.status = trf(format!(
                    "改选{side_label}第 {line_no} 行，另一侧选一行按 Ctrl+M"
                ))
                .into();
            }
            Some((first_side, first_no)) => {
                let (left0, right0) = match first_side {
                    Side::Left => (first_no, line_no - 1),
                    Side::Right => (line_no - 1, first_no),
                };
                self.pin_pick = None;
                if !self.pins.contains(&(left0, right0)) {
                    self.pins.push((left0, right0));
                }
                self.recompare_current(cx);
                self.status = trf(format!(
                    "已对齐：左侧第 {} 行 ↔ 右侧第 {} 行（继续 Ctrl+M 可再钉，Esc 取消暂存）",
                    left0 + 1,
                    right0 + 1
                ))
                .into();
                return cx.notify();
            }
        }
        cx.notify();
    }

    /// 文本视图比完发现两边内容一致：把结论回填进目录会话（祖先目录顺带重算），
    /// 「仅差异」下这行、以及因此变干净的目录立刻不在了。`quiet` 为真时不改写状态行
    /// （刚写完盘的那次重读要留住写回提示）。
    fn note_file_same(&mut self, quiet: bool, cx: &mut Context<Self>) {
        // 先在本标签自己的会话里回填（目录标签里就地打开文件时走这条），
        // 再把结论回填给「左右两侧正好是这对文件父目录」的所有目录标签 ——
        // 文件是另开标签、甚至是从别的标签比出来的，也一样要回填，否则切回
        // 目录标签时它用的还是旧会话缓存，子目录仍挂在「仅差异」里。
        let mut hit: Option<String> = None;
        if !self.pair
            && let Some(rel) = self.selected.clone()
            && !self
                .rows
                .iter()
                .any(|row| row.rel == rel && row.verdict == Verdict::Same)
            && let Some(session) = self.session.as_mut()
        {
            session.mark_content_same(&rel);
            self.rebuild_rows();
            hit = Some(rel);
        }
        if let Some(rel) = self.note_pair_same(cx).or(hit) {
            if !quiet {
                self.status = trf(format!(
                    "「{rel}」两边内容一致：目录里按相同处理，「仅差异」下不再列出"
                ))
                .into();
            }
            cx.notify();
        }
    }

    /// 文件对标签比完发现两边一致：把「内容相同」回填给来源目录标签的会话缓存。
    /// 文件对两侧恰好是某个目录标签两侧加上同一个相对路径时认作来源；回填后
    /// 那个文件与它所在的每一级目录在「仅差异」下都不再出现（UX-24）。
    /// 返回命中的相对路径。
    fn note_pair_same(&mut self, _cx: &mut Context<Self>) -> Option<String> {
        let left = self.left_path.trim().to_string();
        let right = self.right_path.trim().to_string();
        let mut hit: Option<String> = None;
        for (ix, tab) in self.tabs.iter_mut().enumerate() {
            if ix == self.active {
                continue;
            }
            let Some(cache) = tab.cache.as_mut() else {
                continue;
            };
            let (Some(rel_l), Some(rel_r)) =
                (rel_under(&tab.left, &left), rel_under(&tab.right, &right))
            else {
                continue;
            };
            if rel_l != rel_r || cache.content_of(&rel_l) == Some(true) {
                continue;
            }
            cache.mark_content_same(&rel_l);
            hit = Some(rel_l);
        }
        hit
    }

    fn recompare_current(&mut self, cx: &mut Context<Self>) {
        if self.pair {
            let (left, right) = (
                PathBuf::from(self.left_path.clone()),
                PathBuf::from(self.right_path.clone()),
            );
            self.open_files(left, right, cx);
        } else if let Some(rel) = self.selected.clone() {
            let index = self.rows.iter().position(|row| row.rel == rel);
            if let Some(index) = index {
                self.open_diff(index, cx);
            }
        } else {
            cx.notify();
        }
    }

    fn toggle_ignore_ws(&mut self, cx: &mut Context<Self>) {
        self.ignore_ws = !self.ignore_ws;
        self.status = if self.ignore_ws {
            tr("已忽略空白：只差空白的行算次要差异").into()
        } else {
            tr("空白参与比较").into()
        };
        self.remember_rules();
        self.recompare_current(cx);
    }

    fn toggle_ignore_case(&mut self, cx: &mut Context<Self>) {
        self.ignore_case = !self.ignore_case;
        self.status = if self.ignore_case {
            tr("已忽略大小写：只差大小写的行算次要差异").into()
        } else {
            tr("大小写参与比较").into()
        };
        self.remember_rules();
        self.recompare_current(cx);
    }

    /// 换一份忽略行规则：解析不出来就只留原文、规则不生效（重比前不会静默改口径）。
    fn set_ignore_lines(&mut self, text: String) {
        self.ignore_lines = fc_core::LineMatcher::parse(&text)
            .ok()
            .filter(|rules| !rules.is_empty())
            .map(std::sync::Arc::new);
        self.ignore_lines_text = text;
    }

    /// 字号档位：`step` 为 0 时回默认档；行高由字自己撑，不用另算。
    fn zoom_font(&mut self, step: i32, cx: &mut Context<Self>) {
        self.font_px = match step {
            0 => FONT_DEFAULT,
            _ => (self.font_px + step as f32).clamp(FONT_MIN, FONT_MAX),
        };
        self.status = trf(format!("正文字号 {} px", self.font_px.round() as u32)).into();
        // 字号变了行高也变，列表量过的行高作废。
        self.line_list.remeasure();
        self.remember_rules();
        cx.notify();
    }

    /// 自动换行：长行折到下一行（日志、单行 JSON 不用再横向挪）。
    fn toggle_wrap(&mut self, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        self.status = if self.wrap {
            tr("自动换行已打开：长行折到下一行").into()
        } else {
            tr("自动换行已关闭：长行按横向偏移看").into()
        };
        self.line_list.remeasure();
        self.remember_rules();
        cx.notify();
    }

    /// 半栏正文一行放得下几个字符：等宽字体按字号估字宽，至少 8 个。
    fn wrap_cols(&self, cell_w: f32) -> usize {
        let gutter = if self.show_numbers { 70.0 } else { 26.0 };
        let chars = ((cell_w - gutter).max(40.0) / (self.font_px * 0.55)).floor();
        (chars as usize).max(8)
    }

    /// 折行正文：按能放下的字符数切成若干视觉行，语法着色和改动底色跨行照样保留。
    fn wrapped_body(
        &self,
        text: &str,
        toks: &[highlight::Tok],
        mask: Option<&[bool]>,
        fg: u32,
        changed_bg: u32,
        cell_w: f32,
    ) -> AnyElement {
        let cols = self.wrap_cols(cell_w);
        let mut lines: Vec<AnyElement> = Vec::new();
        let mut spans: Vec<AnyElement> = Vec::new();
        let mut used = 0usize;
        let flush = |spans: &mut Vec<AnyElement>, lines: &mut Vec<AnyElement>| {
            lines.push(
                div()
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .children(spans.drain(..))
                    .into_any_element(),
            );
        };
        for piece in pieces(text, toks, mask, fg) {
            let mut rest = piece.text.as_str();
            loop {
                let take = cols.saturating_sub(used).min(rest.chars().count());
                if take == 0 {
                    flush(&mut spans, &mut lines);
                    used = 0;
                    continue;
                }
                let cut = rest
                    .char_indices()
                    .nth(take)
                    .map(|(ix, _)| ix)
                    .unwrap_or(rest.len());
                let (head, tail) = rest.split_at(cut);
                let mut span = div().whitespace_nowrap().text_color(rgb(piece.color));
                if piece.changed {
                    span = span.bg(rgb(changed_bg));
                }
                spans.push(
                    span.child(SharedString::from(head.to_string()))
                        .into_any_element(),
                );
                used += take;
                rest = tail;
                if rest.is_empty() {
                    break;
                }
                flush(&mut spans, &mut lines);
                used = 0;
            }
        }
        if !spans.is_empty() || lines.is_empty() {
            flush(&mut spans, &mut lines);
        }
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .children(lines)
            .into_any_element()
    }

    fn open_lines_rules(&mut self, cx: &mut Context<Self>) {
        self.lines_open = true;
        cx.notify();
    }

    /// 提交忽略行规则：认不出来就把弹层留着、把错说清楚，别按半套规则去比。
    fn commit_lines_rules(&mut self, cx: &mut Context<Self>) {
        match fc_core::LineMatcher::parse(&self.ignore_lines_text) {
            Ok(rules) => {
                let count = rules.len();
                self.ignore_lines = (!rules.is_empty()).then(|| std::sync::Arc::new(rules));
                self.lines_open = false;
                self.status = if count == 0 {
                    tr("忽略行规则已清空，所有行都参与比较").into()
                } else {
                    trf(format!("忽略 {count} 条行规则：命中的行整行不参与比较")).into()
                };
                self.remember_rules();
                self.recompare_current(cx);
            }
            Err(err) => {
                self.status = trf(format!("行规则认不出来：{err}")).into();
                cx.notify();
            }
        }
    }

    /// 打开时次要差异按相同处理：摘要、目录筛选、「仅差异」、概览条一起换口径，
    /// 不只是换个颜色（BUG-03）。
    fn toggle_ignore_minor(&mut self, cx: &mut Context<Self>) {
        self.ignore_minor = !self.ignore_minor;
        self.remember_rules();
        self.rebuild_rows();
        self.sync_tab();
        let minor = match self.file.as_ref() {
            Some(FileView::Lines { diff, .. }) => diff
                .lines
                .iter()
                .filter(|line| line.kind == LineKind::Minor)
                .count(),
            _ => 0,
        };
        let summary = self
            .file
            .as_ref()
            .map(|view| trf(view.summary_with(self.ignore_minor)));
        self.status = if self.ignore_minor {
            trf(format!(
                "已忽略次要差异：{minor} 行只差空白 / 大小写，按相同处理 · {}",
                summary.unwrap_or_default()
            ))
            .into()
        } else {
            trf(format!(
                "次要差异重新标出来：{minor} 行只差空白 / 大小写 · {}",
                summary.unwrap_or_default()
            ))
            .into()
        };
        cx.notify();
    }

    /// 当前这套比较规则（O12）：忽略选项、对齐算法、分段上下文、过滤。
    fn current_rules(&self) -> store::Rules {
        store::Rules {
            ignore_ws: self.ignore_ws,
            ignore_case: self.ignore_case,
            ignore_minor: self.ignore_minor,
            lines: self.ignore_lines_text.clone(),
            font: self.font_px.round() as u32,
            wrap: self.wrap,
            align: match self.align {
                Align::Standard => String::new(),
                Align::Myers => "myers".to_string(),
                Align::Patience => "patience".to_string(),
            },
            context: self.context,
            filter: self.filter_text.clone(),
            table: self.table_mode,
            table_key: self.table_key + 1,
            table_tolerance: self.table_tolerance,
            table_map: self.table_map_text.clone(),
            table_hidden: self.table_hidden_text.clone(),
            table_precision: parse_table_precision(&self.table_prec_text).unwrap_or(0),
            flat: self.flat,
        }
    }

    /// 换上一套规则；上下文行数只接受合法档位（档位表在 `CONTEXT_CHOICES`）。
    fn apply_rules(&mut self, rules: &store::Rules) {
        self.ignore_ws = rules.ignore_ws;
        self.ignore_case = rules.ignore_case;
        self.ignore_minor = rules.ignore_minor;
        self.set_ignore_lines(rules.lines.clone());
        if rules.font > 0 {
            self.font_px = (rules.font as f32).clamp(FONT_MIN, FONT_MAX);
        }
        self.wrap = rules.wrap;
        self.align = match rules.align.as_str() {
            "myers" => Align::Myers,
            "patience" => Align::Patience,
            _ => Align::Standard,
        };
        if CONTEXT_CHOICES.contains(&rules.context) {
            self.context = rules.context;
        }
        self.filter_text = pattern::migrate_bangs(&rules.filter);
        // 表格对齐：主键列存的是「1 起」的口径，界面里用 0 起。
        self.table_mode = rules.table;
        self.table_key = rules.table_key.max(1) - 1;
        self.table_tolerance = rules.table_tolerance.abs();
        self.table_map_text = rules.table_map.clone();
        self.table_hidden_text = rules.table_hidden.clone();
        self.table_prec_text = if rules.table_precision > 0 {
            rules.table_precision.to_string()
        } else {
            String::new()
        };
        self.flat = rules.flat;
    }

    /// 规则一改就记到「当前这对路径的会话」上并落盘：下次打开同一条会话、
    /// 或者重启恢复标签页，用的还是这套规则（O12）。
    fn remember_rules(&mut self) {
        let left = self.left_path.trim().to_string();
        let right = self.right_path.trim().to_string();
        if left.is_empty() || right.is_empty() {
            return;
        }
        let rules = self.current_rules();
        self.saved.set_rules(&left, &right, rules);
        self.persist();
    }

    /// 当前比较的是不是 HTML（决定工具栏要不要出「HTML 文本」这个开关）。
    fn current_is_html(&self) -> bool {
        let is_html = |path: &str| {
            Path::new(path)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "html" | "htm"))
        };
        if self.pair {
            return is_html(&self.left_path) || is_html(&self.right_path);
        }
        self.selected.as_deref().is_some_and(is_html)
    }

    /// 当前比较的是不是可以按主键配对的行列表格：CSV / TSV 这类分隔符文本，或 xlsx。
    fn current_is_table(&self) -> bool {
        let is_table = |path: &str| {
            let path = Path::new(path);
            fc_core::table::is_table_text(path)
                || path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "xlsx" | "xlsm"))
        };
        if self.pair {
            return is_table(&self.left_path) || is_table(&self.right_path);
        }
        self.selected.as_deref().is_some_and(is_table)
    }

    /// 表格对齐设置；没开表格模式（或当前不是表格）就是 `None`。
    fn table_settings(&self) -> Option<fileview::TableMode> {
        if !self.table_mode || !self.current_is_table() {
            return None;
        }
        Some(fileview::TableMode {
            key: self.table_key,
            tolerance: self.table_tolerance,
            sheet: self.sheet_index,
            map: parse_table_map(&self.table_map_text),
            hidden: parse_table_hidden(&self.table_hidden_text),
            precision: parse_table_precision(&self.table_prec_text),
        })
    }

    /// 当前这一对文件里，左侧那张工作簿的工作表名（多张时工具栏才出切换条）。
    /// 换了一对文件（`sheet_for` 变了）就把「看第几张」归零，切表则保持。
    fn refresh_sheets(&mut self) {
        let path = if self.pair {
            Some(PathBuf::from(self.left_path.clone()))
        } else {
            let rel = self.selected.clone().unwrap_or_default();
            let root = self
                .session
                .as_ref()
                .map(|session| PathBuf::from(session.left_label.clone()));
            root.map(|root| if root.is_file() { root } else { root.join(rel) })
        };
        let key = path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_default();
        if key != self.sheet_for {
            self.sheet_for = key;
            self.sheet_index = 0;
            self.sheet_names.clear();
        }
        let Some(path) = path else {
            return;
        };
        let is_excel = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "xlsx" | "xlsm"));
        if !is_excel {
            self.sheet_names.clear();
            self.sheet_index = 0;
            return;
        }
        self.sheet_names = fc_core::office::sheet_names(&path).unwrap_or_default();
        if self.sheet_index >= self.sheet_names.len() {
            self.sheet_index = self.sheet_names.len().saturating_sub(1);
        }
    }

    /// 切到上一张 / 下一张工作表，按当前设置重算这一对文件（xlsx 多表时不比就只能看第一张）。
    fn step_sheet(&mut self, delta: isize, cx: &mut Context<Self>) {
        let total = self.sheet_names.len();
        if total < 2 {
            return;
        }
        let at = (self.sheet_index as isize + delta).rem_euclid(total as isize) as usize;
        if at == self.sheet_index {
            return;
        }
        self.sheet_index = at;
        let name = self
            .sheet_names
            .get(at)
            .cloned()
            .unwrap_or_else(|| trf(format!("第 {} 张", at + 1)));
        self.status = trf(format!("工作表 {}/{}：{name}", at + 1, total)).into();
        self.recompare_current(cx);
        cx.notify();
    }

    /// 表格设置弹层里的「工作表」一行：工作簿不止一张表时才出现。
    /// 用 `‹ 2/3 · 汇总 ›` 直接翻，不要求打字——一条数字输入框解决不了「看哪张表」。
    fn sheet_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let total = self.sheet_names.len();
        if total < 2 {
            return None;
        }
        let at = self.sheet_index.min(total - 1);
        let name = self
            .sheet_names
            .get(at)
            .cloned()
            .unwrap_or_else(|| trf(format!("第 {} 张", at + 1)));
        let arrow = |glyph: &'static str, delta: isize, id: &'static str| {
            div()
                .id(id)
                .w(px(22.0))
                .h(px(22.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .text_sm()
                .text_color(rgb(FG))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                .child(SharedString::from(glyph))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, _window, cx| this.step_sheet(delta, cx)),
                )
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .bg(rgb(FIELD))
                .child(
                    div()
                        .w(px(56.0))
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(rgb(FG))
                        .child(SharedString::from(tr("工作表"))),
                )
                .child(arrow("‹", -1, "sheet-prev"))
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(rgb(FG))
                        .child(SharedString::from(format!("{}/{total} · {name}", at + 1))),
                )
                .child(arrow("›", 1, "sheet-next"))
                .into_any_element(),
        )
    }

    /// 网格顶上那排工作表标签（工作簿不止一张表时才出）：表名 + 差异数，
    /// 点一下就看这张表。数字是后台数出来的，没数完就先显 `…`。
    fn sheet_tabs(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let total = self.sheet_names.len();
        if total < 2 {
            return None;
        }
        let mut strip = div()
            .id("sheet-tabs")
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .flex_shrink_0()
            .w_full()
            .bg(rgb(0x1b2028))
            .border_b_1()
            .border_color(rgb(BORDER));
        for (ix, name) in self.sheet_names.iter().enumerate() {
            let active = ix == self.sheet_index;
            // 单元格差异视图（xlsx 默认）直接数差分格；网格视图用后台按表格口径数出来的行数。
            let count = match self.file.as_ref() {
                Some(FileView::Sheet(sheet)) => Some(
                    sheet
                        .cells
                        .iter()
                        .filter(|delta| {
                            delta.sheet.trim() == name.trim()
                                && !matches!(delta.kind, fc_core::office::CellKind::Same)
                        })
                        .count(),
                ),
                _ => self
                    .sheet_counts
                    .iter()
                    .find(|(sheet, _)| sheet.trim() == name.trim())
                    .map(|(_, rows)| *rows),
            };
            let label = match count {
                Some(0) => trf(format!("{name} · 相同")),
                Some(diffs) => trf(format!("{name} · {diffs} 处")),
                None => format!("{name} · …"),
            };
            let (bg, fg) = if active {
                (rgb(FIELD_ACTIVE), rgb(FG))
            } else {
                (rgb(PANEL), rgb(DIM))
            };
            strip = strip.child(
                div()
                    .id(SharedString::from(format!("sheet-tab-{ix}")))
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(bg)
                    .text_xs()
                    .text_color(fg)
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(SharedString::from(label))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            let delta = ix as isize - this.sheet_index as isize;
                            if delta != 0 {
                                this.step_sheet(delta, cx);
                            }
                        }),
                    ),
            );
        }
        Some(strip.into_any_element())
    }

    /// 后台数每张工作表的差异行数（切表标签上显示）。键 = 两侧路径 + 表格设置，
    /// 变了才重算；归档里的工作簿不数（要临时解包，不值当）。
    fn kick_sheet_counts(&mut self, cx: &mut Context<Self>) {
        if self.sheet_names.len() < 2 || self.sheet_counts_key == self.sheet_for {
            return;
        }
        let (Some(left), Some(right)) = (
            self.side_disk_path(Side::Left),
            self.side_disk_path(Side::Right),
        ) else {
            self.sheet_counts.clear();
            return;
        };
        let key = format!(
            "{}\u{0}{}|{}|{}|{}|{}",
            self.sheet_for,
            self.table_key,
            self.table_tolerance,
            self.ignore_case,
            self.table_hidden_text.trim(),
            self.table_prec_text.trim()
        );
        self.sheet_counts_key = key;
        self.sheet_counts.clear();
        let mode = fileview::TableMode {
            key: self.table_key,
            tolerance: self.table_tolerance,
            sheet: 0,
            map: parse_table_map(&self.table_map_text),
            hidden: parse_table_hidden(&self.table_hidden_text),
            precision: parse_table_precision(&self.table_prec_text),
        };
        let ignore_case = self.ignore_case;
        cx.spawn(async move |this, cx| {
            let counts = cx
                .background_executor()
                .spawn(async move { fileview::sheet_counts(&left, &right, &mode, ignore_case) })
                .await;
            this.update(cx, |this, cx| {
                this.sheet_counts = counts;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 读完之后给脚本留的两个口子（截图 / 链路验收用）：
    /// `FCMP_DEBUG_SHEET=2` 切到第 3 张工作表；`FCMP_DEBUG_CELL=left:3:1` 摆出改格弹窗、
    /// `FCMP_DEBUG_CELL_SET=left:3:1:99` 直接写一格（后者只跑一次，避免写回后重读再写）。
    fn debug_after_load(&mut self, cx: &mut Context<Self>) {
        // 改完一格重比后站回原来那格（重比会把光标打回 A1）。
        if let Some((row, col)) = self.grid_restore.take()
            && let Some(FileView::Grid(data)) = self.file.as_ref()
            && data
                .grid
                .rows
                .get(row)
                .is_some_and(|row| row.left.len() > col)
        {
            self.grid_cursor = (row, col);
            self.grid_sel = Some(((row, col), (row, col)));
        }
        // 结构化视图的当前筛法 + 留了几行：`FCMP_DEBUG_STRUCT=only|fold1|fold2|plain`
        // 的验收就看这行日志（FMT-06）。
        if let Some(FileView::Grid(data)) = self.file.as_ref()
            && data.structural.is_some()
        {
            debug_event(&format!(
                "struct-view filter={} rows={} summary={}",
                self.struct_filter.label(),
                data.grid.rows.len(),
                data.summary
            ));
        }
        // 读出来的是哪种视图 + 摘要：`FCMP_DEBUG_FILE_RULE` 切档之后的验收就看这一行（UX-56）。
        if let Some(view) = self.file.as_ref() {
            debug_event(&format!(
                "file-view kind={} rule={} status={}",
                view.kind_label(),
                self.pair_rule().key(),
                self.status
            ));
        }
        if let Ok(spec) = std::env::var("FCMP_DEBUG_SHEET")
            && let Ok(ix) = spec.trim().parse::<usize>()
            && ix < self.sheet_names.len()
        {
            self.sheet_index = ix;
        }
        // `FCMP_DEBUG_FOCUS=right`：读完后把焦点放到某一侧（截焦点描边用）。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_FOCUS") {
            self.focus_side = Some(if spec.trim() == "right" {
                Side::Right
            } else {
                Side::Left
            });
        }
        // `FCMP_DEBUG_FILE_RULE=text|bin|struct|table|auto`：读完就换这一档（UX-56 验收）。
        // 只认第一次 —— 换档本身会触发重读，钩子不能跟着无限循环。
        if let Some(rule) = debug_once_file_rule() {
            debug_event(&format!("file-rule switch={}", rule.key()));
            return self.set_pair_rule(rule, cx);
        }
        // `FCMP_DEBUG_SELECT=3:9`：读完后拉起选区（按可见行下标，0 起），截图 / 验收用。
        // 与 `FCMP_DEBUG_APPLY` 一起用就是「只写选区覆盖的那几段」的脚本化验收。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_SELECT")
            && let Some((a, b)) = spec.split_once(':')
        {
            let a = a.trim().parse::<usize>().unwrap_or(0);
            let b = b.trim().parse::<usize>().unwrap_or(a);
            self.sel = Some((a, b));
            self.line_focus = a.min(b);
            let note = self.selection_note();
            debug_event(&format!(
                "sel-hook rows={} sel={:?} note={note}",
                self.visible_rows().len(),
                self.sel
            ));
            if !note.is_empty() {
                self.status = note.into();
            }
        }
        // `FCMP_DEBUG_APPLY=right|left`：把选区里的几段写到那一侧（只跑一次，免得写回后重读再写）。
        static SEL_APPLIED: std::sync::Once = std::sync::Once::new();
        SEL_APPLIED.call_once(|| {
            let Ok(spec) = std::env::var("FCMP_DEBUG_APPLY") else {
                return;
            };
            let target = if spec.trim() == "left" {
                Side::Left
            } else {
                Side::Right
            };
            self.apply_selection(target, cx);
        });
        // `FCMP_DEBUG_GRID_POS=1:2`：把网格光标放到第 2 行第 3 列（0 起），截图 /
        // 单格采用验收用——别的钩子都按光标所在的那一格动手。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_GRID_POS")
            && let Some((r, c)) = spec.split_once(':')
        {
            let r = r.trim().parse::<usize>().unwrap_or(0);
            let c = c.trim().parse::<usize>().unwrap_or(0);
            self.grid_cursor = (r, c);
            self.grid_sel = Some(((r, c), (r, c)));
            debug_event(&format!("grid-pos cursor=({r}, {c})"));
        }
        // `FCMP_DEBUG_GRID_STEP=right|left`：只出确认条、不写（截图确认文案用）。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_GRID_STEP") {
            let from = if spec.trim() == "right" {
                Side::Right
            } else {
                Side::Left
            };
            self.grid_sync_step(from, cx);
            debug_event(&format!("grid-step from={from:?} note={}", self.status));
        }
        // `FCMP_DEBUG_GRID_SYNC=right|left`：网格里直接跑一遍「使两侧相同」（先出确认条
        // 再真写），脚本化验收 CSV 行级同步与 xlsx 逐格同步用（只跑一次）。
        // 先等网格真出来再动手：这两个钩子在「开始读」时也会被调到一次。
        let grid_ready = matches!(self.file, Some(FileView::Grid(_)));
        static GRID_SYNC_ONCE: std::sync::Once = std::sync::Once::new();
        if grid_ready {
            GRID_SYNC_ONCE.call_once(|| {
                let Ok(spec) = std::env::var("FCMP_DEBUG_GRID_SYNC") else {
                    return;
                };
                let from = if spec.trim() == "right" {
                    Side::Right
                } else {
                    Side::Left
                };
                self.grid_sync_step(from, cx);
                let planned = self.status.clone();
                debug_event(&format!("grid-sync-step from={from:?} note={planned}"));
                self.grid_sync_all(from, cx);
                debug_event(&format!("grid-sync-done note={}", self.status));
            });
        }
        // `FCMP_DEBUG_GRID_ADOPT=right|left`：网格里把对面那一格写进目标侧（单格采用）。
        static GRID_ADOPT_ONCE: std::sync::Once = std::sync::Once::new();
        if grid_ready {
            GRID_ADOPT_ONCE.call_once(|| {
                let Ok(spec) = std::env::var("FCMP_DEBUG_GRID_ADOPT") else {
                    return;
                };
                let target = if spec.trim() == "left" {
                    Side::Left
                } else {
                    Side::Right
                };
                self.grid_adopt_cell(target, cx);
                debug_event(&format!(
                    "grid-adopt target={target:?} note={}",
                    self.status
                ));
            });
        }
        // `FCMP_DEBUG_STRUCT=step:right` / `sync:right` / `adopt:left` / `edit:left:<原文>`：
        // 结构化视图（JSON 起）里跑一遍——带修饰键的组合键在本机合成不出来，只能靠这条。
        static STRUCT_ONCE: std::sync::Once = std::sync::Once::new();
        STRUCT_ONCE.call_once(|| {
            let Ok(spec) = std::env::var("FCMP_DEBUG_STRUCT") else {
                return;
            };
            self.debug_struct(&spec, cx);
        });
        static CELL_ONCE: std::sync::Once = std::sync::Once::new();
        CELL_ONCE.call_once(|| {
            let spec =
                std::env::var("FCMP_DEBUG_CELL_SET").or_else(|_| std::env::var("FCMP_DEBUG_CELL"));
            let Ok(spec) = spec else {
                return;
            };
            let mut parts = spec.split(':');
            let side = match parts.next().unwrap_or("left").trim() {
                "right" => Side::Right,
                _ => Side::Left,
            };
            let row = parts
                .next()
                .and_then(|text| text.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let col = parts
                .next()
                .and_then(|text| text.trim().parse::<usize>().ok())
                .unwrap_or(0);
            match parts.next() {
                Some(value) => self.commit_cell_edit(row, col, side, value.to_string(), cx),
                None => self.open_cell_edit(row, col, side, cx),
            }
        });
    }

    /// 这一侧当前文件在磁盘上的路径；归档成员或没选中就是 `None`。
    fn side_disk_path(&self, side: Side) -> Option<PathBuf> {
        if self.pair {
            let raw = match side {
                Side::Left => &self.left_path,
                Side::Right => &self.right_path,
            };
            let path = PathBuf::from(raw.trim());
            return path.is_file().then_some(path);
        }
        let base = self.base(side)?;
        if archive_ops::is_archive(&base) {
            return None;
        }
        Some(base.join(self.selected.clone()?))
    }

    /// 这一侧当前文件的落点 `(基准, 相对路径, 是不是归档成员)`：两文件直比时
    /// 相对路径为空、基准就是那个文件；目录比较时基准是根、相对路径是选中项。
    fn grid_target(&self, side: Side) -> Option<(PathBuf, String, bool)> {
        if self.pair {
            let raw = match side {
                Side::Left => &self.left_path,
                Side::Right => &self.right_path,
            };
            let path = PathBuf::from(raw.trim());
            return (!path.as_os_str().is_empty()).then(|| (path, String::new(), false));
        }
        let base = self.base(side)?;
        let rel = self.selected.clone()?;
        let archive = archive_ops::is_archive(&base);
        Some((base, rel, archive))
    }

    /// 双击网格里的一格：能写的格式（CSV / TSV）就地弹输入框；别的格式说清为什么。
    /// 网格第 `pos` 行在原表里的行号（1 起，Excel 口径）：有表头时列表第 1 行是原表第 2 行。
    /// 明细栏与改写弹窗都按这个号说话，别一个按列表、一个按文件行，用户会看糊涂。
    fn grid_row_no(&self, pos: usize) -> usize {
        match &self.file {
            Some(FileView::Grid(data)) => data
                .grid
                .rows
                .get(pos)
                .and_then(|row| row.left_row.or(row.right_row))
                .map(|no| no + 1)
                .unwrap_or(pos + 1),
            _ => pos + 1,
        }
    }

    fn open_cell_edit(&mut self, pos: usize, col: usize, side: Side, cx: &mut Context<Self>) {
        if self.structural_kind().is_some() {
            return self.open_struct_edit(pos, col, side, cx);
        }
        let Some(FileView::Grid(data)) = self.file.as_ref() else {
            return;
        };
        let Some(row) = data.grid.rows.get(pos) else {
            return;
        };
        let cells = if side == Side::Left {
            &row.left
        } else {
            &row.right
        };
        let Some(text) = cells.get(col).cloned() else {
            return;
        };
        // 这一侧这一行在原表里的行号：对面独有 / 本侧独有的行也能改，只要本侧有。
        let exists = match side {
            Side::Left => row.left_row.is_some(),
            Side::Right => row.right_row.is_some(),
        };
        if !exists {
            self.status = tr("这一侧这行不存在（对面独有），改不了").into();
            return cx.notify();
        }
        let Some((base, rel, archive)) = self.grid_target(side) else {
            self.status = tr("找不到这一侧的文件").into();
            return cx.notify();
        };
        let path = if rel.is_empty() {
            base
        } else {
            base.join(&rel)
        };
        let name = if archive {
            PathBuf::from(&rel)
        } else {
            path.clone()
        };
        if !fc_core::table::is_table_text(&name) {
            self.status = if name
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "xlsx" | "xlsm"))
            {
                tr("xlsx 网格里不能直接敲值：Ctrl+R / Ctrl+L 把对面这一格搬过来（公式与格式一起），Ctrl+Shift+R/L 整表逐格同步，Ctrl+G 看原文").into()
            } else {
                trf(format!("{}：网格里只能改 CSV / TSV", name.display())).into()
            };
            return cx.notify();
        }
        self.grid_cursor = (pos, col);
        self.grid_sel = Some(((pos, col), (pos, col)));
        self.prompt = Some(Prompt {
            kind: PromptKind::CellEdit { pos, col, side },
            text,
        });
        self.status = tr("改这一格：回车写入并重比 · Esc 取消").into();
        cx.notify();
    }

    /// 提交单元格改写：只换那一行的那一格，走统一写回事务（备份 + Ctrl+Z 一步撤销）。
    fn commit_cell_edit(
        &mut self,
        pos: usize,
        col: usize,
        side: Side,
        value: String,
        cx: &mut Context<Self>,
    ) {
        // 结构化视图：写的是「这一处的值原文」，写回走区间替换。
        if self.structural_kind().is_some() {
            if self.structural_kind() == Some(fc_core::structview::Kind::Word) {
                self.status = tr("Word 结构视图只读：改内容用 Ctrl+G 看原文").into();
                return cx.notify();
            }
            // 元素行 / 容器行的区间是整段标签或整棵子树：写下去会把结构写坏，一律拒。
            let guard = match self.file.as_ref() {
                Some(FileView::Grid(data)) => {
                    let kind_text = Self::row_kind_of(data, pos);
                    kind_text == trs("元素")
                        || kind_text.starts_with(trs("对象"))
                        || kind_text.starts_with(trs("数组"))
                }
                _ => false,
            };
            if guard {
                self.status =
                    tr("这一行只标层级（元素 / 容器），改值请挑它的属性、文本或具体那一项").into();
                return cx.notify();
            }
            let path = match self.file.as_ref() {
                Some(FileView::Grid(data)) => {
                    data.grid.rows.get(pos).and_then(Self::struct_path_of)
                }
                _ => None,
            };
            let Some(path) = path else {
                self.status = tr("找不到这一行的路径，改不了").into();
                return cx.notify();
            };
            let note = trf(format!("{}侧改结构里的一处", side_label(side)));
            return self.struct_write(side, vec![(path, value)], note, cx);
        }
        let target = (|| -> Option<(usize, usize)> {
            let Some(FileView::Grid(data)) = self.file.as_ref() else {
                return None;
            };
            let row = data.grid.rows.get(pos)?;
            let (left_col, right_col) = data.grid.map.get(col).copied()?;
            let table_col = if side == Side::Left {
                left_col
            } else {
                right_col
            }?;
            let table_row = if side == Side::Left {
                row.left_row
            } else {
                row.right_row
            }?;
            Some((table_row, table_col))
        })();
        let Some((table_row, table_col)) = target else {
            self.status = tr("这一侧这行这列在原表里没有，改不了").into();
            return cx.notify();
        };
        let Some((base, rel, archive)) = self.grid_target(side) else {
            self.status = tr("找不到这一侧的文件").into();
            return cx.notify();
        };
        let path = if rel.is_empty() {
            base.clone()
        } else {
            base.join(&rel)
        };
        let side_label = if side == Side::Left {
            tr("左")
        } else {
            tr("右")
        };
        let note = trf(format!(
            "改 {side_label}侧 {}{}",
            table_col_letter(col),
            self.grid_row_no(pos)
        ));
        // 有未保存的格子改动时以内存里那份为底，否则读原文。
        let bytes = match self.grid_bytes_of(side).map(<[u8]>::to_vec) {
            Some(bytes) => Ok(bytes),
            None if archive => archive_ops::read_any_entry(&base, &rel),
            None => {
                std::fs::read(&path).map_err(|err| trf(format!("读不了 {}：{err}", path.display())))
            }
        };
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(err) => {
                self.status = trf(format!("{note}失败：{err}")).into();
                return cx.notify();
            }
        };
        match edit::cell_bytes(&bytes, table_row, table_col, &value) {
            Ok((_, 0)) => {
                self.status = trf(format!("{note}：这一格本来就是这个值，没有写")).into();
                cx.notify();
            }
            Ok((new_bytes, _)) => {
                // 只改内存：格子改动进 `grid_bytes`，不碰盘，Ctrl+S 才写回，Ctrl+Z 可撤。
                self.note_grid_undo(side);
                self.set_grid_bytes(side, new_bytes);
                let note_line = trf(format!("{note} · 未保存，Ctrl+S 才写盘（Ctrl+Z 可撤回）"));
                self.status = note_line.clone().into();
                self.sync_pending = None;
                self.pending_note = None;
                self.jump_after_load = None;
                self.jump_after_load_line = None;
                self.grid_restore = Some((pos, col));
                self.refresh_grid(cx);
                self.status = note_line.into();
                cx.notify();
            }
            Err(err) => {
                self.status = trf(format!("{note}失败：{err}")).into();
                cx.notify();
            }
        }
    }

    /// 网格整份同步要做什么（只算不写）：分隔符文本按行搬，xlsx 只能整份替换。
    fn grid_plan(&self, from: Side) -> Result<GridPlan, String> {
        let target = match from {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let Some(FileView::Grid(data)) = self.file.as_ref() else {
            return Err(tr("网格里才能这样同步"));
        };
        let Some((tbase, trel, tarchive)) = self.grid_target(target) else {
            return Err(tr("找不到要写回的文件"));
        };
        let Some((sbase, srel, sarchive)) = self.grid_target(from) else {
            return Err(tr("找不到对照的那一侧文件"));
        };
        let tname = if trel.is_empty() {
            tbase.clone()
        } else {
            PathBuf::from(&trel)
        };
        let sname = if srel.is_empty() {
            sbase.clone()
        } else {
            PathBuf::from(&srel)
        };
        // xlsx / xlsm：逐格搬对侧那一段 `<c>`（公式、类型、样式一起过来）。
        if is_excel_name(&tname) || is_excel_name(&sname) {
            let (left_sheet, right_sheet) = data
                .sheets
                .clone()
                .ok_or_else(|| tr("读不出工作表名，逐格同步不了").to_string())?;
            let sheet = if target == Side::Left {
                left_sheet
            } else {
                right_sheet
            };
            if sheet.trim().is_empty() {
                return Err(tr("这一侧是分隔符文本，工作表名是空的"));
            }
            let mut cells: Vec<(String, String)> = Vec::new();
            let mut bytes = 0u64;
            let mut orphan = 0usize;
            for row in &data.grid.rows {
                if !row.differs() {
                    continue;
                }
                let (target_row, source_row) = if target == Side::Left {
                    (row.left_row, row.right_row)
                } else {
                    (row.right_row, row.left_row)
                };
                let Some(target_row) = target_row else {
                    orphan += 1;
                    continue;
                };
                if source_row.is_none() {
                    orphan += 1;
                    continue;
                }
                for (col, columns) in data.grid.map.iter().enumerate() {
                    let (target_col, source_value) = if target == Side::Left {
                        (columns.0, row.right.get(col))
                    } else {
                        (columns.1, row.left.get(col))
                    };
                    let Some(target_col) = target_col else {
                        continue;
                    };
                    let target_value = if target == Side::Left {
                        row.left.get(col)
                    } else {
                        row.right.get(col)
                    };
                    if target_value == source_value {
                        continue;
                    }
                    bytes += source_value.map(|value| value.len() as u64).unwrap_or(0);
                    cells.push((
                        sheet.clone(),
                        format!("{}{}", table_col_letter(target_col), target_row + 1),
                    ));
                }
            }
            return Ok(GridPlan::Cells {
                cells,
                orphan,
                bytes,
            });
        }
        if !fc_core::table::is_table_text(&tname) {
            return Err(trf(format!(
                "{}：网格里只能同步 CSV / TSV",
                tname.display()
            )));
        }
        // 网格里有未保存的格子改动时，以内存那份为底算，别再拿磁盘原文去覆盖它。
        let tbytes = self.read_grid_side(target, &tbase, &trel, tarchive)?;
        let sbytes = self.read_grid_side(from, &sbase, &srel, sarchive)?;
        let tlines = edit::lines_of(&tbytes)?;
        let slines = edit::lines_of(&sbytes)?;
        let ttext = tlines.join("\n");
        let stext = slines.join("\n");
        let (changes, orphan) = grid_row_edits(
            &data.grid,
            target == Side::Left,
            &ttext,
            &tlines,
            &stext,
            &slines,
        );
        let bytes = changes.values().map(|line| line.len() as u64 + 1).sum();
        Ok(GridPlan::Rows {
            changes,
            orphan,
            bytes,
        })
    }

    /// 这份网格是不是结构化视图（JSON 起）：是的话「改一格 / 采用 / 整份同步」走区间替换，
    /// 不能走 CSV 那套（那会把带引号的字符串当普通格子切开，写完文件就烂了）。
    fn structural_kind(&self) -> Option<fc_core::structview::Kind> {
        match self.file.as_ref() {
            Some(FileView::Grid(data)) => data.structural,
            _ => None,
        }
    }

    /// 结构化网格里「值」是第几列（表头找「值」，找不到就退最后一列）。
    fn struct_value_col(data: &fileview::GridData) -> usize {
        data.grid
            .header
            .iter()
            .position(|name| name.trim() == tr("值"))
            .unwrap_or_else(|| data.grid.columns.saturating_sub(1))
    }

    /// 一行的路径（第 2 列；两边都一样，对面独有也取得到）。
    fn struct_path_of(row: &fc_core::table::GridRow) -> Option<String> {
        let cells = if row.left.is_empty() {
            &row.right
        } else {
            &row.left
        };
        let path = cells.get(1)?.clone();
        (!path.is_empty()).then_some(path)
    }

    /// 一侧的原文 + 它所在的文件。结构化写回只认 UTF-8：乱码写回去就是毁文件。
    fn struct_side_text(&self, side: Side) -> Result<StructSide, String> {
        let (base, rel, archive) = self
            .grid_target(side)
            .ok_or_else(|| tr("找不到这一侧的文件").to_string())?;
        let bytes = read_side_bytes(&base, &rel, archive)?;
        let text = String::from_utf8(bytes)
            .map_err(|_| tr("这一侧不是 UTF-8 文本，结构化写回不支持").to_string())?;
        Ok((base, rel, archive, text))
    }

    /// 结构化视图的写回：按路径替换那几段字节 → 走统一事务（备份 + 一步撤销）。
    fn struct_write(
        &mut self,
        target: Side,
        edits: Vec<(String, String)>,
        note: String,
        cx: &mut Context<Self>,
    ) {
        let (pos, col) = self.grid_cursor;
        let spans = match self.file.as_ref() {
            Some(FileView::Grid(data)) => match &data.spans {
                Some(spans) => {
                    if target == Side::Left {
                        spans.left.clone()
                    } else {
                        spans.right.clone()
                    }
                }
                None => Vec::new(),
            },
            _ => return cx.notify(),
        };
        let (base, rel, archive, text) = match self.struct_side_text(target) {
            Ok(pair) => pair,
            Err(msg) => {
                self.status = trf(format!("{note}失败：{msg}")).into();
                return cx.notify();
            }
        };
        let kind = self
            .structural_kind()
            .unwrap_or(fc_core::structview::Kind::Json);
        let new_text = match fc_core::structview::patch_values(kind, &text, &spans, &edits) {
            Ok(text) => text,
            Err(msg) => {
                self.status = trf(format!("{note}失败：{msg}")).into();
                return cx.notify();
            }
        };
        if new_text == text {
            self.status = trf(format!("{note}：本来就是这个值，没有写")).into();
            return cx.notify();
        }
        if archive {
            let label = format!("{note} · {rel}");
            self.status = trf(format!("正在{note}…")).into();
            self.grid_restore = Some((pos, col));
            let preselect = Some(rel.clone());
            self.start_jobs(
                vec![Job::WriteMember {
                    target: base,
                    rel,
                    bytes: new_text.into_bytes(),
                }],
                label,
                preselect,
                cx,
            );
        } else {
            self.commit_grid_bytes(
                target,
                &base,
                &rel,
                new_text.into_bytes(),
                note,
                (pos, col),
                cx,
            );
        }
    }

    /// 结构化网格里 `Ctrl+R/L`：把对面这一处原文（含引号、数字写法）搬过来。
    fn struct_adopt_cell(&mut self, target: Side, cx: &mut Context<Self>) {
        let (pos, _col) = self.grid_cursor;
        let (path, row_match) = match self.file.as_ref() {
            Some(FileView::Grid(data)) => match data.grid.rows.get(pos) {
                Some(row) => (
                    Self::struct_path_of(row),
                    if target == Side::Left {
                        row.left_row
                    } else {
                        row.right_row
                    },
                ),
                None => (None, None),
            },
            _ => (None, None),
        };
        let Some(path) = path else {
            self.status = tr("光标不在结构行上：先用方向键或 F7 走到有差异的行").into();
            return cx.notify();
        };
        if row_match.is_none() {
            self.status = tr("这一侧没有这一处（对面独有），改不了").into();
            return cx.notify();
        }
        if self.structural_kind() == Some(fc_core::structview::Kind::Word) {
            self.status = tr("Word 结构视图只读：改内容用 Ctrl+G 看原文").into();
            return cx.notify();
        }
        let source = match target {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let (_, _, _, source_text) = match self.struct_side_text(source) {
            Ok(pair) => pair,
            Err(msg) => {
                self.status = trf(format!("读不了{}侧：{msg}", side_label(source))).into();
                return cx.notify();
            }
        };
        let source_spans = match self.file.as_ref() {
            Some(FileView::Grid(data)) => data.spans.as_ref().map(|spans| {
                if source == Side::Left {
                    spans.left.clone()
                } else {
                    spans.right.clone()
                }
            }),
            _ => None,
        };
        let Some(span) = source_spans
            .as_ref()
            .and_then(|spans| spans.iter().find(|(key, _)| key == &path))
            .map(|(_, span)| *span)
        else {
            self.status = tr("对面这一处没有对应的原文区间，改不了").into();
            return cx.notify();
        };
        let Some(raw) = source_text.get(span.0..span.1) else {
            self.status = tr("对面这一处的区间越界了，改不了").into();
            return cx.notify();
        };
        let note = trf(format!(
            "{}侧这一处采用{}侧原文",
            side_label(target),
            side_label(source)
        ));
        self.struct_write(target, vec![(path, raw.to_string())], note, cx);
    }

    /// 结构化网格整份同步要改哪几处（只算不写）。
    fn struct_sync_edits(&self, from: Side) -> Result<StructPlan, String> {
        if self.structural_kind() == Some(fc_core::structview::Kind::Word) {
            return Err(
                tr("Word 结构视图只读：块在 zip 的 XML 里，改内容用 Ctrl+G 看原文").to_string(),
            );
        }
        let Some(FileView::Grid(data)) = self.file.as_ref() else {
            return Err(tr("网格里才能这样同步").to_string());
        };
        let Some(spans) = data.spans.as_ref() else {
            return Err(tr("这份视图没有原文区间，写不了").to_string());
        };
        let target = match from {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let source_spans = if from == Side::Left {
            &spans.left
        } else {
            &spans.right
        };
        let target_spans = if target == Side::Left {
            &spans.left
        } else {
            &spans.right
        };
        let (_, _, _, source_text) = self.struct_side_text(from)?;
        let value_col = Self::struct_value_col(data);
        let plan = fc_core::structview::sync_edits(
            &data.grid.rows,
            value_col,
            &source_text,
            from == Side::Left,
            source_spans,
            &|path: &str| target_spans.iter().any(|(key, _)| key == path),
        );
        debug_event(&format!(
            "struct-sync-plan from={:?} edits={} orphan={} bytes={}",
            from,
            plan.edits.len(),
            plan.orphan,
            plan.bytes
        ));
        Ok((plan.edits, plan.orphan, plan.bytes))
    }

    /// 结构行「类型」列的文字（元素 / 属性 / 文本 / 对象 · 3 项 …）。
    fn row_kind_of(data: &crate::fileview::GridData, pos: usize) -> String {
        data.grid
            .rows
            .get(pos)
            .and_then(|row| row.left.get(2).or_else(|| row.right.get(2)))
            .cloned()
            .unwrap_or_default()
    }

    /// 结构化视图里双击 / `F2`：只有「值」那一列能改，别的列是从原文推出来的。
    fn open_struct_edit(&mut self, pos: usize, col: usize, side: Side, cx: &mut Context<Self>) {
        let (value_col, text, exists) = match self.file.as_ref() {
            Some(FileView::Grid(data)) => {
                let value_col = Self::struct_value_col(data);
                let Some(row) = data.grid.rows.get(pos) else {
                    return cx.notify();
                };
                if col != value_col {
                    self.status = tr("这一列是从原文推出来的：只有「值」能改").into();
                    return cx.notify();
                }
                if data.structural == Some(fc_core::structview::Kind::Word) {
                    self.status = tr("Word 结构视图只读：改内容用 Ctrl+G 看原文").into();
                    return cx.notify();
                }
                // 元素行 / 容器行没有「值」：改它会连整段标签或整棵子树一起换掉，不干。
                let kind_text = Self::row_kind_of(data, pos);
                if kind_text == trs("元素")
                    || kind_text.starts_with(trs("对象"))
                    || kind_text.starts_with(trs("数组"))
                {
                    self.status =
                        tr("这一行只标层级（元素 / 容器），改值请挑它的属性、文本或具体那一项")
                            .into();
                    return cx.notify();
                }
                let exists = match side {
                    Side::Left => row.left_row.is_some(),
                    Side::Right => row.right_row.is_some(),
                };
                let cell = if side == Side::Left {
                    row.left.get(col).cloned()
                } else {
                    row.right.get(col).cloned()
                };
                (value_col, cell, exists)
            }
            _ => return cx.notify(),
        };
        if !exists {
            self.status = tr("这一侧没有这一处（对面独有），改不了").into();
            return cx.notify();
        }
        // 预填**原文**（带引号 / 数字写法），这样「改一格」看到的就是文件里那一段。
        let path = match self.file.as_ref() {
            Some(FileView::Grid(data)) => data.grid.rows.get(pos).and_then(Self::struct_path_of),
            _ => None,
        };
        let raw = (|| -> Option<String> {
            let path = path?;
            let (_, _, _, text) = self.struct_side_text(side).ok()?;
            let spans = match self.file.as_ref() {
                Some(FileView::Grid(data)) => data.spans.as_ref()?,
                _ => return None,
            };
            let table = if side == Side::Left {
                &spans.left
            } else {
                &spans.right
            };
            let span = table
                .iter()
                .find(|(key, _)| key == &path)
                .map(|(_, s)| *s)?;
            text.get(span.0..span.1).map(str::to_string)
        })();
        let text = raw.or(text).unwrap_or_default();
        self.grid_cursor = (pos, value_col);
        self.grid_sel = Some(((pos, value_col), (pos, value_col)));
        self.prompt = Some(Prompt {
            kind: PromptKind::CellEdit {
                pos,
                col: value_col,
                side,
            },
            text,
        });
        self.status =
            tr("改这一处（按 JSON 写法，字符串要带引号）：回车写入并重比 · Esc 取消").into();
        cx.notify();
    }

    /// 网格里 `Ctrl+Shift+R/L`：第一下只出确认条，第二下才写。
    fn grid_sync_step(&mut self, from: Side, cx: &mut Context<Self>) {
        // 结构化视图（JSON）走区间替换这一条，别用 CSV 的行级搬法。
        if self.structural_kind().is_some() {
            return self.struct_sync_step(from, cx);
        }
        if self
            .sync_pending
            .is_some_and(|pending| pending.from == from)
        {
            return self.grid_sync_all(from, cx);
        }
        let plan = match self.grid_plan(from) {
            Ok(plan) => plan,
            Err(msg) => {
                self.status = msg.into();
                return cx.notify();
            }
        };
        let target = match from {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let unsaved = self.overrides.len();
        let heads_up = if unsaved > 0 {
            trf(format!(
                "；未保存的 {unsaved} 处行内改动会先丢掉（以磁盘内容为准）"
            ))
        } else {
            String::new()
        };
        match plan {
            GridPlan::Rows {
                changes,
                orphan,
                bytes,
            } => {
                if changes.is_empty() {
                    self.status = trf(format!(
                        "按当前表格规则，{}侧没有要改的行",
                        side_label(target)
                    ))
                    .into();
                    return cx.notify();
                }
                let rows = changes.len();
                let skipped = if orphan > 0 {
                    trf(format!("；另有 {orphan} 行对面没有对应行，写不了"))
                } else {
                    String::new()
                };
                self.sync_pending = Some(SyncPending {
                    from,
                    hunks: rows,
                    files: 1,
                    bytes,
                });
                self.status = trf(format!(
                    "再点一次确认：把{}侧按{}侧原文改写 {rows} 行（1 个文件 · 约 {}{skipped}；列数 / 分隔符不同时{}侧会跟{}侧一致；Ctrl+Z 可整体撤销{heads_up}）",
                    side_label(target),
                    side_label(from),
                    apply::human_bytes(bytes),
                    side_label(target),
                    side_label(from),
                ))
                .into();
            }
            GridPlan::Cells {
                cells,
                orphan,
                bytes,
            } => {
                if cells.is_empty() {
                    self.status = trf(format!(
                        "按当前表格规则，{}侧没有要改的格子",
                        side_label(target)
                    ))
                    .into();
                    return cx.notify();
                }
                let count = cells.len();
                let skipped = if orphan > 0 {
                    trf(format!("；另有 {orphan} 行对面没有对应行，写不了"))
                } else {
                    String::new()
                };
                self.sync_pending = Some(SyncPending {
                    from,
                    hunks: count,
                    files: 1,
                    bytes,
                });
                self.status = trf(format!(
                    "再点一次确认：把{}侧按{}侧逐格改写 {count} 格（公式 / 数字格式一起搬；1 个文件 · 约 {}{skipped}；别的格、样式表、合并区都不动；Ctrl+Z 可整体撤销{heads_up}）",
                    side_label(target),
                    side_label(from),
                    apply::human_bytes(bytes),
                ))
                .into();
            }
        }
        cx.notify();
    }

    /// 结构化视图的两步确认：第一下只说清要改几处，第二下真写。
    fn struct_sync_step(&mut self, from: Side, cx: &mut Context<Self>) {
        if self
            .sync_pending
            .is_some_and(|pending| pending.from == from)
        {
            return self.struct_sync_all(from, cx);
        }
        let target = match from {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let (edits, orphan, bytes) = match self.struct_sync_edits(from) {
            Ok(plan) => plan,
            Err(msg) => {
                self.status = msg.into();
                return cx.notify();
            }
        };
        if edits.is_empty() {
            self.status = trf(format!(
                "按结构对齐，{}侧没有要改的地方",
                side_label(target)
            ))
            .into();
            return cx.notify();
        }
        let skipped = if orphan > 0 {
            trf(format!("；另有 {orphan} 处对面没有对应位置，写不了"))
        } else {
            String::new()
        };
        self.sync_pending = Some(SyncPending {
            from,
            hunks: edits.len(),
            files: 1,
            bytes,
        });
        self.status = trf(format!(
            "再点一次确认：把{}侧按{}侧原文改写 {} 处（1 个文件 · 约 {}{skipped}；只替换那几段字节，键顺序 / 缩进 / 换行都不动；Ctrl+Z 可整体撤销）",
            side_label(target),
            side_label(from),
            edits.len(),
            apply::human_bytes(bytes),
        ))
        .into();
        cx.notify();
    }

    /// 结构化的整份同步真动手。
    fn struct_sync_all(&mut self, from: Side, cx: &mut Context<Self>) {
        self.sync_pending = None;
        let (edits, _, _) = match self.struct_sync_edits(from) {
            Ok(plan) => plan,
            Err(msg) => {
                self.status = msg.into();
                return cx.notify();
            }
        };
        if edits.is_empty() {
            self.status = tr("这些位置已经一样，没有要写的").into();
            return cx.notify();
        }
        let target = match from {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let note = trf(format!(
            "使两侧相同（结构）：{} → {}（{} 处）",
            side_label(from),
            side_label(target),
            edits.len()
        ));
        self.struct_write(target, edits, note, cx);
    }

    /// 网格整份同步真动手：折算一次落盘、记一步撤销（UX-08 的统一事务）。
    fn grid_sync_all(&mut self, from: Side, cx: &mut Context<Self>) {
        if self.structural_kind().is_some() {
            return self.struct_sync_all(from, cx);
        }
        self.sync_pending = None;
        let target = match from {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let plan = match self.grid_plan(from) {
            Ok(plan) => plan,
            Err(msg) => {
                self.status = msg.into();
                return cx.notify();
            }
        };
        let Some((tbase, trel, tarchive)) = self.grid_target(target) else {
            self.status = tr("找不到要写回的文件").into();
            return cx.notify();
        };
        let Some((sbase, srel, sarchive)) = self.grid_target(from) else {
            self.status = tr("找不到对照的那一侧文件").into();
            return cx.notify();
        };
        let pos_col = self.grid_cursor;
        match plan {
            GridPlan::Rows { changes, .. } => {
                let tbytes = match self.read_grid_side(target, &tbase, &trel, tarchive) {
                    Ok(bytes) => bytes,
                    Err(msg) => {
                        self.status = trf(format!("同步失败：{msg}")).into();
                        return cx.notify();
                    }
                };
                let (new_bytes, rows) = match edit::patched_bytes(&tbytes, &changes) {
                    Ok(pair) => pair,
                    Err(msg) => {
                        self.status = trf(format!("同步失败：{msg}")).into();
                        return cx.notify();
                    }
                };
                if rows == 0 {
                    self.status = trf(format!(
                        "{}侧这些行已经一样，没有要写的",
                        side_label(target)
                    ))
                    .into();
                    return cx.notify();
                }
                let note = trf(format!(
                    "使两侧相同（表格）：{} → {}（{rows} 行）",
                    side_label(from),
                    side_label(target)
                ));
                if tarchive {
                    let label = format!("{note} · {trel}");
                    self.status = trf(format!("正在{note}…")).into();
                    self.grid_restore = Some(pos_col);
                    let preselect = Some(trel.clone());
                    self.start_jobs(
                        vec![Job::WriteMember {
                            target: tbase,
                            rel: trel,
                            bytes: new_bytes,
                        }],
                        label,
                        preselect,
                        cx,
                    );
                } else {
                    self.commit_grid_bytes(target, &tbase, &trel, new_bytes, note, pos_col, cx);
                }
            }
            GridPlan::Cells { cells, .. } => {
                let tbytes = match self.read_grid_side(target, &tbase, &trel, tarchive) {
                    Ok(bytes) => bytes,
                    Err(msg) => {
                        self.status = trf(format!("同步失败：{msg}")).into();
                        return cx.notify();
                    }
                };
                let sbytes = match self.read_grid_side(from, &sbase, &srel, sarchive) {
                    Ok(bytes) => bytes,
                    Err(msg) => {
                        self.status = trf(format!("同步失败：{msg}")).into();
                        return cx.notify();
                    }
                };
                let count = cells.len();
                let new_bytes = match fc_core::office::copy_cells_bytes(&sbytes, &tbytes, &cells) {
                    Ok(Some(bytes)) => bytes,
                    Ok(None) => {
                        self.status = trf(format!(
                            "{}侧这些格子已经和{}侧一样，没有要写的",
                            side_label(target),
                            side_label(from)
                        ))
                        .into();
                        return cx.notify();
                    }
                    Err(msg) => {
                        self.status = trf(format!("同步失败：{msg}")).into();
                        return cx.notify();
                    }
                };
                let note = trf(format!(
                    "使两侧相同（表格逐格）：{} → {}（{count} 格）",
                    side_label(from),
                    side_label(target)
                ));
                if tarchive {
                    let label = format!("{note} · {trel}");
                    self.status = trf(format!("正在{note}…")).into();
                    self.grid_restore = Some(pos_col);
                    let preselect = Some(trel.clone());
                    self.start_jobs(
                        vec![Job::WriteMember {
                            target: tbase,
                            rel: trel,
                            bytes: new_bytes,
                        }],
                        label,
                        preselect,
                        cx,
                    );
                } else {
                    self.commit_grid_bytes(target, &tbase, &trel, new_bytes, note, pos_col, cx);
                }
            }
        }
    }

    /// 表格改动只留在内存（`grid_bytes`）：不碰盘、可撤销，Ctrl+S 才写回。
    ///
    /// 8 个参数确实多，但都是「写哪一侧 / 写到哪 / 写什么 / 写完怎么记账」的直陈；
    /// 拆成结构体只是把同一批字段搬个家，等真要再加参数时再拆。
    #[allow(clippy::too_many_arguments)]
    fn commit_grid_bytes(
        &mut self,
        target: Side,
        base: &std::path::Path,
        rel: &str,
        bytes: Vec<u8>,
        note: String,
        pos_col: (usize, usize),
        cx: &mut Context<Self>,
    ) {
        let path = if rel.is_empty() {
            base.to_path_buf()
        } else {
            base.join(rel)
        };
        if self.grid_bytes_of(target) == Some(bytes.as_slice()) {
            self.status = trf(format!("{note}：写出来的内容跟原来一样，没有改")).into();
            return cx.notify();
        }
        self.note_grid_undo(target);
        self.set_grid_bytes(target, bytes);
        let done = trf(format!(
            "{note} · {} · 未保存，Ctrl+S 才写盘（Ctrl+Z 可撤回）",
            path.display()
        ));
        self.after_grid_write(done, pos_col.0, pos_col.1, cx);
    }

    /// 内存里改完之后的收尾：提示留住、按内存内容重画、回到刚才那一格。
    fn after_grid_write(
        &mut self,
        note_line: String,
        pos: usize,
        col: usize,
        cx: &mut Context<Self>,
    ) {
        self.status = note_line.clone().into();
        self.sync_pending = None;
        self.pending_note = None;
        self.jump_after_load = None;
        self.jump_after_load_line = None;
        self.grid_restore = Some((pos, col));
        self.refresh_grid(cx);
        self.status = note_line.into();
        cx.notify();
    }

    /// 网格里 `Ctrl+R/L`：把对面这一格写进目标侧这一格（CSV / TSV，一步撤销）。
    fn grid_adopt_cell(&mut self, target: Side, cx: &mut Context<Self>) {
        // 结构化视图（JSON）：按路径搬对面那一处的原文，不走 CSV 的「按格子切」。
        if self.structural_kind().is_some() {
            return self.struct_adopt_cell(target, cx);
        }
        let Some(FileView::Grid(data)) = self.file.as_ref() else {
            return;
        };
        let (pos, col) = self.grid_cursor;
        let Some(row) = data.grid.rows.get(pos) else {
            self.status = tr("光标不在表体里：先用方向键或 F7 走到有差异的行").into();
            return cx.notify();
        };
        let source_left = target == Side::Right;
        let picked = (|| -> Option<(usize, usize, String)> {
            let (left_col, right_col) = data.grid.map.get(col).copied()?;
            let target_col = if source_left { right_col } else { left_col }?;
            let table_row = if source_left {
                row.right_row?
            } else {
                row.left_row?
            };
            let value = if source_left {
                row.left.get(col)?.clone()
            } else {
                row.right.get(col)?.clone()
            };
            Some((table_row, target_col, value))
        })();
        let Some((table_row, table_col, value)) = picked else {
            debug_event(&format!(
                "grid-adopt-miss cursor={:?} cols={:?} row=({:?},{:?}) left={:?} right={:?}",
                (pos, col),
                data.grid.map.get(col),
                row.left_row,
                row.right_row,
                row.left.len(),
                row.right.len()
            ));
            self.status = tr("这一侧没有对应的行或列（对面独有），改不了").into();
            return cx.notify();
        };
        let Some((base, rel, archive)) = self.grid_target(target) else {
            self.status = tr("找不到这一侧的文件").into();
            return cx.notify();
        };
        let name = if rel.is_empty() {
            base.clone()
        } else {
            PathBuf::from(&rel)
        };
        if is_excel_name(&name) {
            let Some((sheet, address)) = Self::grid_excel_cell(data, target, pos, col) else {
                self.status = tr("这一侧读不出工作表名（或这一行对面独有），逐格写回不了").into();
                return cx.notify();
            };
            return self.grid_adopt_excel(
                target,
                &sheet,
                &address,
                &base,
                &rel,
                archive,
                (pos, col),
                cx,
            );
        }
        if !fc_core::table::is_table_text(&name) {
            self.status = trf(format!("{}：网格里只能改 CSV / TSV", name.display())).into();
            return cx.notify();
        }
        let note = trf(format!(
            "{}侧 {}采用{}侧这一格",
            side_label(target),
            table_col_letter(col),
            side_label(if source_left { Side::Left } else { Side::Right })
        ));
        let bytes = match read_side_bytes(&base, &rel, archive) {
            Ok(bytes) => bytes,
            Err(msg) => {
                self.status = trf(format!("{note}失败：{msg}")).into();
                return cx.notify();
            }
        };
        match edit::cell_bytes(&bytes, table_row, table_col, &value) {
            Ok((_, 0)) => {
                self.status = trf(format!("{note}：这一格本来就是这个值，没有写")).into();
                cx.notify();
            }
            Ok((new_bytes, _)) if archive => {
                let label = format!("{note} · {rel}");
                self.status = trf(format!("正在{note}…")).into();
                self.grid_restore = Some((pos, col));
                let preselect = Some(rel.clone());
                self.start_jobs(
                    vec![Job::WriteMember {
                        target: base,
                        rel: rel.clone(),
                        bytes: new_bytes,
                    }],
                    label,
                    preselect,
                    cx,
                );
            }
            Ok((new_bytes, _)) => {
                self.commit_grid_bytes(target, &base, &rel, new_bytes, note, (pos, col), cx);
            }
            Err(msg) => {
                self.status = trf(format!("{note}失败：{msg}")).into();
                cx.notify();
            }
        }
    }

    /// 网格某一行某一列在某一侧工作簿里是哪一格：`(工作表名, "B4")`。
    /// 表格是按地址铺开的，所以 Excel 行号 = 表行号 + 1（表头就是第 1 行）。
    fn grid_excel_cell(
        data: &fileview::GridData,
        side: Side,
        pos: usize,
        col: usize,
    ) -> Option<(String, String)> {
        let (left_sheet, right_sheet) = data.sheets.as_ref()?;
        let sheet = if side == Side::Left {
            left_sheet
        } else {
            right_sheet
        };
        if sheet.trim().is_empty() {
            return None;
        }
        let row = data.grid.rows.get(pos)?;
        let (left_col, right_col) = data.grid.map.get(col).copied()?;
        let (table_row, table_col) = if side == Side::Left {
            (row.left_row?, left_col?)
        } else {
            (row.right_row?, right_col?)
        };
        Some((
            sheet.clone(),
            format!("{}{}", table_col_letter(table_col), table_row + 1),
        ))
    }

    /// xlsx 单格采用（UX-09）：把对面那一格的 `<c>` 整段照抄过来——公式、类型、
    /// 数字格式一起走，不是把显示值当文本塞进去。
    #[allow(clippy::too_many_arguments)]
    fn grid_adopt_excel(
        &mut self,
        target: Side,
        sheet: &str,
        address: &str,
        base: &std::path::Path,
        rel: &str,
        archive: bool,
        pos_col: (usize, usize),
        cx: &mut Context<Self>,
    ) {
        let source = if target == Side::Left {
            Side::Right
        } else {
            Side::Left
        };
        let Some((sbase, srel, sarchive)) = self.grid_target(source) else {
            self.status = tr("找不到对照的那一侧文件").into();
            return cx.notify();
        };
        let note = trf(format!(
            "{}侧 {sheet}!{address} 采用{}侧这一格",
            side_label(target),
            side_label(source)
        ));
        let tbytes = match self.read_grid_side(target, base, rel, archive) {
            Ok(bytes) => bytes,
            Err(msg) => {
                self.status = trf(format!("{note}失败：{msg}")).into();
                return cx.notify();
            }
        };
        let sbytes = match self.read_grid_side(source, &sbase, &srel, sarchive) {
            Ok(bytes) => bytes,
            Err(msg) => {
                self.status = trf(format!("{note}失败：{msg}")).into();
                return cx.notify();
            }
        };
        let cells = [(sheet.to_string(), address.to_string())];
        match fc_core::office::copy_cells_bytes(&sbytes, &tbytes, &cells) {
            Ok(None) => {
                self.status = trf(format!("{note}：这一格本来就和对面一样，没有写")).into();
                cx.notify();
            }
            Ok(Some(new_bytes)) if archive => {
                let label = format!("{note} · {rel}");
                self.status = trf(format!("正在{note}…")).into();
                self.grid_restore = Some(pos_col);
                let preselect = Some(rel.to_string());
                self.start_jobs(
                    vec![Job::WriteMember {
                        target: base.to_path_buf(),
                        rel: rel.to_string(),
                        bytes: new_bytes,
                    }],
                    label,
                    preselect,
                    cx,
                );
            }
            Ok(Some(new_bytes)) => {
                self.commit_grid_bytes(target, base, rel, new_bytes, note, pos_col, cx);
            }
            Err(msg) => {
                self.status = trf(format!("{note}失败：{msg}")).into();
                cx.notify();
            }
        }
    }

    /// 网格底部明细栏：当前格在哪、两侧各是什么、公式与值分开、这格算不算差异。
    fn grid_detail(&self, data: &fileview::GridData) -> AnyElement {
        let (row_ix, col) = self.grid_cursor;
        let Some(row) = data.grid.rows.get(row_ix) else {
            return div().into_any_element();
        };
        let left = row.left.get(col).map(String::as_str).unwrap_or("");
        let right = row.right.get(col).map(String::as_str).unwrap_or("");
        let header = data.grid.header.get(col).map(String::as_str).unwrap_or("");
        let show = |text: &str| -> String {
            let text = text.trim();
            if text.is_empty() {
                return tr("（空）").to_string();
            }
            if text.chars().count() > 40 {
                let head: String = text.chars().take(40).collect();
                return format!("{head}…");
            }
            text.to_string()
        };
        let formula = left
            .split_once(" ⇒ ")
            .or_else(|| right.split_once(" ⇒ "))
            .map(|(formula, value)| (formula.to_string(), value.to_string()));
        let kind = if formula.is_some() {
            tr("公式")
        } else {
            let probe = if !left.trim().is_empty() { left } else { right };
            let probe = probe.trim().replace(',', "");
            if probe.is_empty() {
                tr("空")
            } else if probe.parse::<f64>().is_ok() {
                tr("数值")
            } else {
                tr("文本")
            }
        };
        let (state, color) = if left.trim() == right.trim() {
            (tr("两侧相同"), DIM)
        } else if row.diff_cols.contains(&col) {
            (tr("这一格不同"), 0xd9645f)
        } else {
            (tr("只这一侧有"), 0x8a93a1)
        };
        let mut bar = div()
            .id("grid-detail")
            .flex()
            .items_center()
            .gap_3()
            .px_2()
            .h(px(22.0))
            .flex_shrink_0()
            .w_full()
            .bg(rgb(0x161a21))
            .border_t_1()
            .border_color(rgb(BORDER))
            .text_xs()
            .text_color(rgb(FG))
            .child(
                div()
                    .text_color(rgb(ACCENT))
                    .child(SharedString::from(format!(
                        "{}{}",
                        table_col_letter(col),
                        self.grid_row_no(row_ix)
                    ))),
            );
        if !header.is_empty() {
            bar = bar.child(
                div()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(format!("[{header}]"))),
            );
        }
        let side_text = |label: &str, no: Option<usize>, text: &str| -> String {
            match no {
                Some(no) => trf(format!("{label} {no} 行 {text}")),
                None => format!("{label} — {text}"),
            }
        };
        bar = bar
            .child(div().child(SharedString::from(side_text(
                trs("左"),
                row.left_row.map(|no| no + 1),
                &show(left),
            ))))
            .child(div().child(SharedString::from(side_text(
                trs("右"),
                row.right_row.map(|no| no + 1),
                &show(right),
            ))));
        if let Some((formula, value)) = formula {
            bar = bar.child(
                div()
                    .text_color(rgb(0x9bb0c9))
                    .child(SharedString::from(format!("{formula} ⇒ {value}"))),
            );
        }
        bar.child(div().text_color(rgb(DIM)).child(SharedString::from(kind)))
            .child(
                div()
                    .text_color(rgb(color))
                    .child(SharedString::from(state)),
            )
            .into_any_element()
    }

    /// 「表格对齐」开关：开了 CSV / TSV 按主键配对再比，关着还是普通按行文本比较。
    fn toggle_table_mode(&mut self, cx: &mut Context<Self>) {
        self.table_mode = !self.table_mode;
        self.status = if self.table_mode {
            trf(format!(
                "表格对齐：按第 {} 列主键配对{}",
                self.table_key + 1,
                if self.table_tolerance > 0.0 {
                    trf(format!("，数值容差 {}", self.table_tolerance))
                } else {
                    String::new()
                }
            ))
            .into()
        } else {
            tr("表格对齐已关：按行位置逐行比").into()
        };
        self.recompare_current(cx);
        self.remember_rules();
    }

    /// 打开「表格设置」弹层：主键列、容差、列映射都从当前值回填。
    fn open_table_settings(&mut self, cx: &mut Context<Self>) {
        self.table_open = true;
        self.table_field = 0;
        self.table_key_text = (self.table_key + 1).to_string();
        self.table_tol_text = if self.table_tolerance > 0.0 {
            format!("{}", self.table_tolerance)
        } else {
            "0".to_string()
        };
        self.table_hidden_text = parse_table_hidden(&self.table_hidden_text)
            .iter()
            .map(|col| (col + 1).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        self.table_prec_text = self.table_prec_text.trim().to_string();
        cx.notify();
    }

    /// 提交表格设置：按当前值重算。主键列与列映射都从 1 数（跟 Excel 列号一致）。
    fn commit_table_settings(&mut self, cx: &mut Context<Self>) {
        let key: usize = self.table_key_text.trim().parse().unwrap_or(1).max(1);
        let tolerance = self
            .table_tol_text
            .trim()
            .parse::<f64>()
            .unwrap_or(0.0)
            .abs();
        let map_text = self.table_map_text.trim().to_string();
        let map = parse_table_map(&map_text);
        let hidden = parse_table_hidden(&self.table_hidden_text);
        let precision = parse_table_precision(&self.table_prec_text);
        self.table_key = key - 1;
        self.table_tolerance = tolerance;
        self.table_map_text = map_text.clone();
        self.table_hidden_text = hidden
            .iter()
            .map(|col| (col + 1).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        self.table_prec_text = self.table_prec_text.trim().to_string();
        self.table_open = false;
        self.table_mode = true;
        let map_note = if map_text.is_empty() {
            String::new()
        } else if map.is_empty() {
            // 写了但一条都认不出来：别静默按自动比，用户会以为映射生效了。
            self.status = trf(format!(
                "列映射「{map_text}」认不出来（写法：左列:右列，逗号分隔，1 起），先按自动对齐"
            ))
            .into();
            cx.notify();
            self.recompare_current(cx);
            return;
        } else {
            trf(format!("，列映射 {} 对", map.len()))
        };
        let more = format!(
            "{}{}",
            if hidden.is_empty() {
                String::new()
            } else {
                trf(format!("，忽略 {} 列", hidden.len()))
            },
            precision
                .map(|places| trf(format!("，按 {} 位小数判等", places)))
                .unwrap_or_default()
        );
        self.status = trf(format!(
            "表格对齐：按第 {key} 列主键配对{}{map_note}{more}",
            if tolerance > 0.0 {
                trf(format!("，数值容差 {tolerance}"))
            } else {
                String::new()
            }
        ))
        .into();
        self.recompare_current(cx);
        self.remember_rules();
    }

    /// HTML 按内容比 / 按源码比（O6）。切换后立刻重算当前文件。
    fn toggle_html_text(&mut self, cx: &mut Context<Self>) {
        self.html_text = !self.html_text;
        self.status = if self.html_text {
            tr("HTML 按内容比：去掉标签、解实体后逐行比较").into()
        } else {
            tr("HTML 按源码比").into()
        };
        self.recompare_current(cx);
    }

    /// 改动只在内存里：把改动套进去重新对齐一遍，界面立刻反应。
    fn refresh_edited(&mut self, cx: &mut Context<Self>) {
        let Some(rel) = self.selected.clone() else {
            return;
        };
        let overrides = self.overrides.clone();
        let (left, right) = self.side_inputs(&rel);
        let align = self.align;
        let opts = self.diff_opts();
        let html_text = self.html_text;
        let view = match (left, right) {
            (Some(left), Some(right)) => {
                fileview::build_edited_sides(left, right, &overrides, align, &opts, html_text)
            }
            _ => return,
        };
        self.status = trf(view.summary_with(self.ignore_minor)).into();
        self.install_view(view);
        self.kick_sheet_counts(cx);
        self.debug_after_load(cx);
        self.open_gaps.clear();
        self.x_shift = 0.0;
        cx.notify();
    }

    /// 当前选中文件在两侧的读法：归档里当成员读，目录里当磁盘文件读。
    fn side_inputs(&self, rel: &str) -> (Option<fileview::SideInput>, Option<fileview::SideInput>) {
        let Some(session) = self.session.as_ref() else {
            // 「两个文件直接比」没有会话，两侧就是路径框里的那两个文件。
            if self.pair {
                let left = PathBuf::from(self.left_path.trim());
                let right = PathBuf::from(self.right_path.trim());
                return (
                    Some(fileview::SideInput::Local(left)),
                    Some(fileview::SideInput::Local(right)),
                );
            }
            return (None, None);
        };
        let one = |label: &str| -> fileview::SideInput {
            let root = PathBuf::from(label);
            if root.is_file() {
                fileview::SideInput::Member {
                    archive: root,
                    rel: rel.to_string(),
                }
            } else {
                fileview::SideInput::Local(root.join(rel))
            }
        };
        (
            Some(one(&session.left_label)),
            Some(one(&session.right_label)),
        )
    }

    /// 当前保存要作用在哪一侧：正在编辑的行 → 选中的半栏 → 兜底左。
    fn current_side(&self) -> Side {
        self.line_edit
            .as_ref()
            .map(|edit| edit.side)
            .or(self.selected_side)
            .or(self.focus_side)
            .unwrap_or(Side::Left)
    }

    /// 清掉这一侧的内存改动与撤销/重做栈，另一侧原样保留。
    fn clear_side_edits(&mut self, side: Side) {
        let slot = side_slot(side);
        self.overrides.put_side(side, edit::SideEdits::default());
        self.undo_edits[slot].clear();
        self.redo_edits[slot].clear();
        self.grid_undo[slot].clear();
        self.grid_redo[slot].clear();
    }

    /// Ctrl+S：只把当前所在侧的改动写回文件，另一侧留在内存；归档成员整份换。
    fn save_edits(&mut self, cx: &mut Context<Self>) {
        // 网格（CSV / TSV / xlsx）的格子改动是整份字节，单独一条保存路。
        if self.has_grid_edits() {
            self.save_grid_side(self.current_side(), cx);
            return;
        }
        let side = self.current_side();
        if !self.overrides.has_side(side) {
            // 选中的这一侧没改动、另一侧有：别只说「没有要保存的修改」，
            // 不然看着满屏改动却按不动 Ctrl+S，会以为保存坏了。
            self.status = if self.overrides.has_side(side.flip()) {
                trf(format!(
                    "这一侧没有要保存的修改，{}还有改动：点那一栏再按 Ctrl+S",
                    side_label(side.flip())
                ))
                .into()
            } else {
                tr("这一侧没有要保存的修改").into()
            };
            cx.notify();
            return;
        }
        let Some((base, rel, archive)) = self.grid_target(side) else {
            self.status = tr("找不到要写回的文件").into();
            cx.notify();
            return;
        };
        let changes = self.overrides.of(side).clone();
        let splices = self.overrides.splices(side).to_vec();
        let name = side_label(side);

        if archive {
            match archive_ops::read_any_entry(&base, &rel)
                .and_then(|bytes| edit::patched_bytes_with(&bytes, &changes, &splices))
            {
                Ok((_, 0)) => {
                    self.status = tr("这一侧这一段已经一样，没有改").into();
                    cx.notify();
                }
                Ok((bytes, count)) => {
                    self.clear_side_edits(side);
                    self.start_jobs(
                        vec![Job::WriteMember {
                            target: base,
                            rel: rel.clone(),
                            bytes,
                        }],
                        trf(format!("保存到归档（{} {} 行）", name, count)),
                        Some(rel),
                        cx,
                    );
                }
                Err(err) => {
                    self.status = trf(format!("保存失败：{}", err)).into();
                    cx.notify();
                }
            }
            return;
        }

        let path = if rel.is_empty() {
            base.clone()
        } else {
            base.join(&rel)
        };
        let wrote = std::fs::read(&path)
            .map_err(|err| trf(format!("读不了 {}：{err}", path.display())))
            .and_then(|bytes| edit::patched_bytes_with(&bytes, &changes, &splices))
            .and_then(|(bytes, count)| {
                apply::commit(
                    &mut self.ops,
                    &path,
                    bytes,
                    trf(format!("保存行编辑（{name} {count} 行）")),
                )
                .map(|wrote| (wrote, count))
            });
        match wrote {
            Ok((true, count)) => {
                self.clear_side_edits(side);
                if self.line_edit.as_ref().map(|e| e.side) == Some(side) {
                    self.line_edit = None;
                }
                self.sync_pending = None;
                self.remember_draft();
                self.refresh_edited(cx);
                self.status = trf(format!("已保存（{} {} 行）", name, count)).into();
                cx.notify();
            }
            Ok((false, _)) => {
                self.status = tr("这一侧这一段已经一样，没有改").into();
                cx.notify();
            }
            Err(err) => {
                self.status = trf(format!("保存失败：{}", err)).into();
                cx.notify();
            }
        }
    }

    /// 丢掉未保存的改动。
    fn discard_edits(&mut self, cx: &mut Context<Self>) {
        if self.overrides.is_empty() && !self.has_grid_edits() {
            return;
        }
        let grid = self.has_grid_edits();
        self.overrides.clear();
        self.remember_draft();
        self.grid_bytes = [None, None];
        self.clear_edit_history();
        self.line_edit = None;
        if grid {
            self.refresh_grid(cx);
        } else if let Some(index) = self.cursor_index() {
            self.open_diff(index, cx);
        }
        self.status = tr("已放弃未保存的改动").into();
        cx.notify();
    }

    /// 任意一侧是归档（zip / rar / 7z）时，写操作走容器重写。
    fn archive_mode(&self) -> bool {
        self.side_is_archive(Side::Left) || self.side_is_archive(Side::Right)
    }

    /// 归档侧的名字，操作条上的小徽标用（例如 `left.zip zip + right.rar rar`）。
    fn archive_side_label(&self) -> String {
        let Some(session) = self.session.as_ref() else {
            return String::new();
        };
        let mut parts = Vec::new();
        for label in [&session.left_label, &session.right_label] {
            let path = Path::new(label);
            if path.is_file() {
                parts.push(format!(
                    "{} {}",
                    archive_ops::file_label(path),
                    archive_ops::format_label(path)
                ));
            }
        }
        parts.join(" + ")
    }

    /// 某一侧是不是归档容器。
    fn side_is_archive(&self, side: Side) -> bool {
        self.base(side)
            .is_some_and(|base| archive_ops::is_archive(&base))
    }

    /// 这一侧有没有这个成员 / 文件（归档看成员表，目录看磁盘）。
    fn side_has(&self, base: &Path, rel: &str) -> bool {
        if archive_ops::is_archive(base) {
            archive_ops::tree_exists(base, rel).unwrap_or(false)
        } else {
            base.join(rel).exists()
        }
    }

    /// 有归档写作业或目录搬运在跑 / 等着跑。
    fn archive_busy(&self) -> bool {
        self.archive_run.is_some() || !self.archive_queue.is_empty() || self.disk_plan.is_some()
    }

    /// 排一串归档写作业：一件一件跑，每件各记一条撤销。
    fn start_jobs(
        &mut self,
        jobs: Vec<Job>,
        label: String,
        preselect: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if jobs.is_empty() {
            return;
        }
        if self.archive_busy() {
            self.status = tr("上一件归档写入还没结束，稍等").into();
            cx.notify();
            return;
        }
        self.archive_queue = jobs;
        self.archive_queue_label = label;
        self.archive_queue_preselect = preselect;
        self.next_job(cx);
        // 验收用：`FCMP_DEBUG_ARCHIVE_CANCEL=800` 启动后 800ms 自动按「取消」。
        if let Some(ms) = std::env::var("FCMP_DEBUG_ARCHIVE_CANCEL")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
        {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(ms))
                    .await;
                let _ = this.update(cx, |this, cx| this.cancel_archive(cx));
            })
            .detach();
        }
    }

    /// 取下一件作业，起后台线程去写；写完由轮询收尾。
    fn next_job(&mut self, cx: &mut Context<Self>) {
        // 暂停只在件与件之间生效：当前件做完就停，后面的一件不许开始。
        if self.archive_paused {
            self.status = trf(format!(
                "已暂停 · 队列还有 {} 件，点「继续」接着做",
                self.archive_queue.len()
            ))
            .into();
            cx.notify();
            return;
        }
        let Some(job) = self.archive_queue.first() else {
            return;
        };
        let target = job.target().map(Path::to_path_buf);
        let label = job.label();
        let stage = job.stage();
        // 先把容器整份备份进撤销栈；备份不了就不写。
        if let Some(target) = target.as_ref()
            && let Err(err) = self.ops.note_archive_write(target, label.clone())
        {
            self.archive_queue.clear();
            self.status = trf(format!("无法备份归档，未写入：{err}")).into();
            cx.notify();
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(JobProgress {
            stage,
            ..JobProgress::default()
        }));
        let outcome: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
        self.archive_run = Some(ArchiveRun {
            cancel: cancel.clone(),
            shared: shared.clone(),
            outcome: outcome.clone(),
            target,
            label: label.clone(),
            started: std::time::Instant::now(),
        });
        self.status = trf(format!("{label}：准备写入…")).into();
        cx.notify();

        // 从队列里摘下来交给线程（`archive_queue` 剩下的接着排）。
        let next = self.archive_queue.remove(0);
        let thread_shared = shared.clone();
        let thread_outcome = outcome.clone();
        std::thread::spawn(move || {
            let flag = cancel.clone();
            // 验收用：`FCMP_DEBUG_ARCHIVE_SLOW=40` 让每步慢 40ms，好截到进度条。
            let slow = std::env::var("FCMP_DEBUG_ARCHIVE_SLOW")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
            let mut tick = |progress: fc_core::archive::ArchiveProgress| -> bool {
                if slow > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(slow));
                }
                if let Ok(mut slot) = thread_shared.lock() {
                    slot.done = progress.done;
                    slot.total = progress.total;
                    slot.name = progress.name.clone();
                }
                !flag.load(Ordering::SeqCst)
            };
            let result = next.run(&mut tick);
            if let Ok(mut slot) = thread_shared.lock() {
                slot.stage = if result.is_ok() {
                    tr("完成")
                } else {
                    tr("失败")
                }
                .to_string();
            }
            if let Ok(mut slot) = thread_outcome.lock() {
                *slot = Some(result);
            }
        });

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                let stop = this
                    .update(cx, |this, cx| this.poll_archive_run(cx))
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        })
        .detach();
    }

    /// 每 120ms 抬一次进度；跑完就收尾（补重做备份 / 撤掉失败那条 / 接着下一件）。
    fn poll_archive_run(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(run) = self.archive_run.as_ref() else {
            return true;
        };
        let finished = run
            .outcome
            .lock()
            .map(|slot| slot.is_some())
            .unwrap_or(true);
        if !finished {
            let (stage, done, total, name) = {
                let Ok(slot) = run.shared.lock() else {
                    return false;
                };
                (slot.stage.clone(), slot.done, slot.total, slot.name.clone())
            };
            let percent = (done * 100).checked_div(total).unwrap_or(0);
            self.status = if total > 0 {
                format!("{stage}：{done}/{total}（{percent}%） {name}").into()
            } else if name.is_empty() {
                stage.into()
            } else {
                format!("{stage}：{name}").into()
            };
            cx.notify();
            return false;
        }
        let Some(run) = self.archive_run.take() else {
            // 重入竞态：轮询过程中 run 已被取走，直接返回，不再重复消费。
            return true;
        };
        let target = run.target.clone();
        let outcome = run
            .outcome
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .unwrap_or(Ok(()));
        match outcome {
            Ok(()) => {
                if let Some(target) = run.target.as_ref() {
                    self.ops.complete_archive_write(target);
                }
            }
            Err(err) => {
                if run.target.is_some() {
                    self.ops.forget_last();
                }
                self.archive_queue.clear();
                self.status = trf(format!("{}失败：{err}", run.label)).into();
                self.preselect = self.selected.clone();
                self.start_scan(cx);
                return true;
            }
        }
        if self.archive_queue.is_empty() {
            // 「移动到归档」：归档写成功了，才去删来源目录里的那几项。
            if !self.archive_after_delete.is_empty() {
                let pending = std::mem::take(&mut self.archive_after_delete);
                for (base, rels) in pending {
                    for rel in rels {
                        let _ = self.ops.delete(&base, &rel);
                    }
                }
            }
            let label = std::mem::take(&mut self.archive_queue_label);
            let keep = self.archive_queue_preselect.take();
            self.preselect = keep.or_else(|| self.selected.clone());
            // RAR / 7z 是整份重建：写回保不住的元数据在这儿明说，不静默丢。
            let loss = target
                .as_deref()
                .and_then(fc_core::archive::rebuild_loss)
                .map(|loss| tr(loss).to_string());
            self.status = match loss {
                Some(loss) => trf(format!("{label}：完成（Ctrl+Z 整份退回；{loss}）")).into(),
                None => trf(format!("{label}：完成（Ctrl+Z 整份退回）")).into(),
            };
            self.start_scan(cx);
        } else {
            self.next_job(cx);
        }
        true
    }

    /// 「取消」：当前这件立刻停（引擎会把临时容器丢掉，原归档不动），后面排队的一并撤掉。
    fn cancel_archive(&mut self, cx: &mut Context<Self>) {
        // 目录搬运：正在做的那一项做完就收手，后面的不动（不留半成品）。
        if let Some(plan) = self.disk_plan.as_ref() {
            plan.cancel.store(true, Ordering::SeqCst);
            plan.pause.store(false, Ordering::SeqCst);
            let left = plan.left();
            self.archive_paused = false;
            self.status = SharedString::from(trf(format!(
                "正在取消{}…（手上这一项做完就停，剩下的 {left} 项不动，不会留半成品）",
                plan.label
            )));
            cx.notify();
            return;
        }
        if let Some(run) = self.archive_run.as_ref() {
            run.cancel.store(true, Ordering::SeqCst);
        }
        self.archive_queue.clear();
        self.archive_paused = false;
        self.status = tr("正在取消归档写入…（原归档不会改动）").into();
        cx.notify();
    }

    /// 「暂停」（O7）：当前这一件写完就停，队列不再开始下一件。
    /// 写回走到一半硬停会把归档写坏，所以只在件与件之间停 —— 状态行说清楚。
    fn pause_archive(&mut self, cx: &mut Context<Self>) {
        self.archive_paused = true;
        if let Some(plan) = self.disk_plan.as_ref() {
            plan.pause.store(true, Ordering::SeqCst);
            self.status = SharedString::from(trf(format!(
                "已暂停 · 还有 {} 项，点「继续」接着做",
                plan.left()
            )));
            cx.notify();
            return;
        }
        let left = self.archive_queue.len() + usize::from(self.archive_run.is_some());
        self.status = trf(format!("已暂停：当前这件做完就停，队列还剩 {left} 件")).into();
        cx.notify();
    }

    /// 「继续」：把暂停的队列接上。手上已经没在跑就直接起下一件。
    fn resume_archive(&mut self, cx: &mut Context<Self>) {
        self.archive_paused = false;
        if let Some(plan) = self.disk_plan.as_ref() {
            plan.pause.store(false, Ordering::SeqCst);
            self.status = tr("已继续").into();
            cx.notify();
            return;
        }
        if self.archive_run.is_none() && !self.archive_queue.is_empty() {
            self.next_job(cx);
            return;
        }
        self.status = tr("已继续").into();
        cx.notify();
    }

    /// 排一批目录搬运（R2-4）：复制 / 移动 / 删除都交给后台线程逐项做，
    /// 进度进操作条，过程中随时可以暂停、继续、取消，不会留下半成品。
    fn start_disk_plan(&mut self, plan: DiskPlan, cx: &mut Context<Self>) {
        if plan.rels.is_empty() {
            return;
        }
        if self.archive_busy() {
            self.status = tr("上一批还没做完（可暂停 / 取消），等它结束再来").into();
            cx.notify();
            return;
        }
        // 删除要先把备份槽占好（撤销靠它把旧内容搬回来），删完再记账。
        // 复制也一样：目标位置已经有同名项时，先占槽，由后台线程在动手前备份原件。
        let mut plan = plan;
        let needs_slots = plan.kind == DiskKind::Delete
            || (plan.kind == DiskKind::Copy
                && plan
                    .to
                    .as_ref()
                    .is_some_and(|to| plan.rels.iter().any(|rel| to.join(rel).exists())));
        if needs_slots && plan.slots.is_empty() {
            let rels = plan.rels.clone();
            plan.slots = rels.iter().map(|rel| self.ops.reserve_slot(rel)).collect();
        }
        // 整批复制 / 移动先落一份账本（R4）：每做完一项写一次，中途取消、关窗口、
        // 断电之后下次启动还能接着传。
        let tracked = match plan.kind {
            DiskKind::Copy => Some(transfer_journal::Kind::Copy),
            DiskKind::Move => Some(transfer_journal::Kind::Move),
            DiskKind::Delete => None,
        };
        if plan.journal.is_none()
            && let (Some(kind), Some(to)) = (tracked, plan.to.as_ref())
        {
            plan.journal = Some(transfer_journal::begin(kind, &plan.from, to, &plan.rels));
        }
        self.resume = None;
        self.archive_paused = false;
        self.status = SharedString::from(trf(format!(
            "{}：0/{} 项开始（可暂停 / 取消）",
            plan.label,
            plan.total()
        )));
        let runner = DiskPlan::new(
            plan.kind,
            plan.from.clone(),
            plan.to.clone(),
            plan.rels.clone(),
            &plan.label,
            plan.preselect.clone(),
            plan.slots.clone(),
        );
        // 界面用的那份拿同一组原子量，后台线程另起一份跑。
        let runner = DiskPlan {
            tried: plan.tried.clone(),
            ok: plan.ok.clone(),
            errors: plan.errors.clone(),
            pause: plan.pause.clone(),
            cancel: plan.cancel.clone(),
            finished: plan.finished.clone(),
            journal: plan.journal.clone(),
            ..runner
        };
        self.disk_plan = Some(plan);
        runner.run();
        cx.notify();
        self.pump_disk_plan(cx);
    }

    /// 接着上次没做完的整批搬运（R4）：只补没做的那些项，做过的照账本跳过。
    fn resume_transfer(&mut self, cx: &mut Context<Self>) {
        let Some(journal) = self.resume.take() else {
            return;
        };
        let pending = journal.pending();
        if pending.is_empty() || !journal.from.is_dir() || !journal.to.is_dir() {
            transfer_journal::clear();
            self.status = tr("上次的搬运没法接着传（目录不见了）").into();
            return cx.notify();
        }
        let (kind, label) = match journal.kind {
            transfer_journal::Kind::Copy => (DiskKind::Copy, tr("复制").to_string()),
            transfer_journal::Kind::Move => (DiskKind::Move, tr("移动").to_string()),
        };
        let preselect = pending.first().cloned();
        let plan = DiskPlan {
            journal: Some(journal.clone()),
            ..DiskPlan::new(
                kind,
                journal.from.clone(),
                Some(journal.to.clone()),
                pending,
                &label,
                preselect,
                Vec::new(),
            )
        };
        self.start_disk_plan(plan, cx);
    }

    /// 丢掉上次没做完的账本（R4）：已经搬过去的东西不动，只是不再提这件事。
    fn discard_transfer(&mut self, cx: &mut Context<Self>) {
        let verb = self.resume.take().map_or_else(
            || tr("搬运").to_string(),
            |journal| match journal.kind {
                transfer_journal::Kind::Copy => tr("复制").to_string(),
                transfer_journal::Kind::Move => tr("移动").to_string(),
            },
        );
        transfer_journal::clear();
        self.status = trf(format!("已清掉上次没做完的{verb}账本")).into();
        cx.notify();
    }

    /// 每 100ms 看一眼后台线程做到哪儿了：没完就刷进度，完了就收尾。
    /// 暂停后再继续不用起重循环 —— 线程自己在「项与项之间」等着。
    fn pump_disk_plan(&mut self, cx: &mut Context<Self>) {
        self.disk_gen = self.disk_gen.wrapping_add(1);
        let generation = self.disk_gen;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let stop = this
                    .update(cx, |this, cx| {
                        if this.disk_gen != generation {
                            return true;
                        }
                        this.poll_disk_plan(cx)
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        })
        .detach();
    }

    /// 刷一次搬运进度；后台线程收工就收尾。返回 true 表示循环可以退出。
    fn poll_disk_plan(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(plan) = self.disk_plan.as_ref() else {
            return true;
        };
        let finished = plan.finished.load(Ordering::SeqCst);
        let (label, done, total) = (plan.label.clone(), plan.done(), plan.total());
        if !finished {
            self.status = SharedString::from(trf(format!(
                "{label}：{done}/{total} 项{}",
                if self.archive_paused {
                    tr(" · 已暂停")
                } else if plan.canceled() {
                    tr(" · 正在收手")
                } else {
                    tr("（可暂停 / 取消）")
                }
            )));
            cx.notify();
            return false;
        }
        let Some(plan) = self.disk_plan.take() else {
            return true;
        };
        // 收尾：把后台线程做成的每一项补记账本，撤销照常一条一条来。
        let done_rels = plan.ok.lock().map(|list| list.clone()).unwrap_or_default();
        let errors = plan
            .errors
            .lock()
            .map(|list| list.clone())
            .unwrap_or_default();
        let verb = plan.label.clone();
        for rel in &done_rels {
            match plan.kind {
                DiskKind::Copy => {
                    if let Some(to) = plan.to.as_ref() {
                        let backup = plan
                            .rels
                            .iter()
                            .position(|at| at == rel)
                            .and_then(|ix| plan.slots.get(ix))
                            .filter(|slot| slot.exists())
                            .cloned();
                        self.ops.record_copy(&plan.from, to, rel, &verb, backup);
                    }
                }
                DiskKind::Move => {
                    if let Some(to) = plan.to.as_ref() {
                        self.ops.record_move(&plan.from, to, rel);
                    }
                }
                DiskKind::Delete => {
                    if let Some(ix) = plan.rels.iter().position(|at| at == rel)
                        && let Some(slot) = plan.slots.get(ix)
                    {
                        self.ops.record_delete(slot.clone(), &plan.from, rel);
                    }
                }
            }
        }
        let done = done_rels.len();
        let canceled = plan.canceled();
        let left = plan.total().saturating_sub(done + errors.len());
        self.archive_paused = false;
        self.preselect = plan.preselect.clone().or_else(|| self.selected.clone());
        let message = if canceled {
            // 账本里还有没做的项：工具栏上立刻摆出「接着传」，不用等重启。
            self.resume = transfer_journal::load();
            let tail = if self.resume.is_some() {
                tr("（下次启动可接着传）")
            } else {
                String::new()
            };
            let text = trf(format!(
                "已取消{}：做完 {} 项，剩下的 {} 项没动（做过的可 Ctrl+Z 撤销）",
                plan.label, done, left
            )) + &tail;
            SharedString::from(text)
        } else if errors.is_empty() {
            SharedString::from(trf(format!(
                "{}完成 {done} 项（Ctrl+Z 逐条撤销）",
                plan.label
            )))
        } else {
            SharedString::from(trf(format!(
                "{}完成 {done} 项，失败 {} 项：{}",
                plan.label,
                errors.len(),
                errors.join("；")
            )))
        };
        let from_is_left = self.base(Side::Left).is_some_and(|b| *b == plan.from);
        let to_is_left = !from_is_left;
        if let Some(session) = self.session.as_mut() {
            for rel in &done_rels {
                match plan.kind {
                    DiskKind::Delete => session.drop_side(from_is_left, rel),
                    DiskKind::Copy => session.relist_side(to_is_left, rel),
                    DiskKind::Move => {
                        session.drop_side(from_is_left, rel);
                        session.relist_side(to_is_left, rel);
                    }
                }
            }
        }
        self.rebuild_rows();
        // 就地更新后把结果写回状态行，用户能直接看到做完几项。
        self.status = message;
        cx.notify();
        true
    }

    /// 操作条上的进度条、「暂停 / 继续」与「取消」（O7 / R2-4）。
    /// 归档写入和目录搬运共用这一条：用户只要学会一个地方就够了。
    fn archive_progress(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(plan) = self.disk_plan.as_ref() {
            let text = trf(format!(
                "{} {}/{} 项{}",
                plan.label,
                plan.done(),
                plan.total(),
                if self.archive_paused {
                    trs(" · 已暂停")
                } else if plan.canceled() {
                    trs(" · 正在收手")
                } else {
                    ""
                }
            ));
            return self.job_bar(SharedString::from(text), plan.ratio(), cx);
        }
        let queue = self.archive_queue.len();
        let Some(run) = self.archive_run.as_ref() else {
            if queue == 0 {
                return div().into_any_element();
            }
            // 暂停之后当前件已经做完、队列还压着几件：这里留一个「继续」，
            // 否则界面上什么都看不出来，用户以为作业丢了。
            return div()
                .id("archive-paused-bar")
                .flex()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .px_2()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .bg(rgb(FIELD))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(FG))
                        .child(SharedString::from(trf(format!(
                            "已暂停 · 队列还有 {queue} 件"
                        )))),
                )
                .child(
                    div()
                        .id("archive-resume")
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .text_xs()
                        .text_color(rgb(ACCENT))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                        .child(tr("继续"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.resume_archive(cx)),
                        ),
                )
                .into_any_element();
        };
        let (stage, done, total) = run
            .shared
            .lock()
            .map(|slot| (slot.stage.clone(), slot.done, slot.total))
            .unwrap_or_default();
        let ratio = if total > 0 {
            (done as f32 / total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let percent = (ratio * 100.0).round() as usize;
        let elapsed = run.started.elapsed().as_secs_f32();
        self.job_bar(
            SharedString::from(format!("{stage} {done}/{total} {percent}% · {elapsed:.1}s")),
            ratio,
            cx,
        )
    }

    /// 一条进度条 + 说明字 + 「暂停 / 继续」+「取消」。归档作业和目录搬运都用它。
    fn job_bar(&self, text: SharedString, ratio: f32, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("archive-progress")
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_0p5()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(FIELD))
            // 工具栏是 flex 行，宽度吃紧时子元素会被压扁 —— 压扁之后文字还在画，
            // 但 hitbox 已经只剩几个像素，「暂停」点了没反应（实测）。这一条整块不许缩。
            .flex_shrink_0()
            .child(
                div()
                    .w(px(120.0))
                    .h(px(6.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgb(FIELD_ACTIVE))
                    .child(
                        div()
                            .w(px(120.0 * ratio))
                            .h(px(6.0))
                            .rounded_full()
                            .bg(rgb(ACCENT)),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgb(FG))
                    .child(text),
            )
            .child(
                div()
                    .id("archive-pause")
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(if self.archive_paused { ACCENT } else { FG }))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(if self.archive_paused {
                        tr("继续")
                    } else {
                        tr("暂停")
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            if this.archive_paused {
                                this.resume_archive(cx)
                            } else {
                                this.pause_archive(cx)
                            }
                        }),
                    ),
            )
            .child(
                div()
                    .id("archive-cancel")
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(0xe0a55c))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(tr("取消"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| this.cancel_archive(cx)),
                    ),
            )
            .into_any_element()
    }

    /// 复制 / 移动一批行：归档侧变成作业，纯目录侧变成一批「目录搬运」计划（可暂停）。
    /// 返回（要排的归档作业，目录搬运计划，失败说明）。
    fn transfer_plan(
        &mut self,
        from: Side,
        to: Side,
        rels: &[String],
        move_it: bool,
    ) -> (Vec<Job>, Option<DiskPlan>, Vec<String>) {
        let (Some(from_base), Some(to_base)) = (self.base(from), self.base(to)) else {
            return (Vec::new(), None, vec![tr("还没有扫描结果").to_string()]);
        };
        let mut jobs = Vec::new();
        let errors = Vec::new();
        let from_archive = archive_ops::is_archive(&from_base);
        let to_archive = archive_ops::is_archive(&to_base);
        // 两边都是真实目录：排一批目录搬运（R2-4），逐项做，过程中可暂停 / 取消。
        if !from_archive && !to_archive {
            let real: Vec<String> = rels
                .iter()
                .filter(|rel| self.side_has(&from_base, rel))
                .cloned()
                .collect();
            if real.is_empty() {
                return (jobs, None, vec![tr("这些行在来源侧都不存在").to_string()]);
            }
            let preselect = real.first().cloned();
            let plan = DiskPlan::new(
                if move_it {
                    DiskKind::Move
                } else {
                    DiskKind::Copy
                },
                from_base,
                Some(to_base),
                real,
                if move_it {
                    trs("移动")
                } else {
                    trs("复制")
                },
                preselect,
                Vec::new(),
            );
            return (jobs, Some(plan), errors);
        }
        // 只搬真正存在的那几项。
        let real: Vec<String> = rels
            .iter()
            .filter(|rel| self.side_has(&from_base, rel))
            .cloned()
            .collect();
        if real.is_empty() {
            return (jobs, None, vec![tr("这些行在来源侧都不存在").to_string()]);
        }
        if to_archive {
            jobs.push(Job::CopyIn {
                source: from_base.clone(),
                target: to_base.clone(),
                rels: real.clone(),
            });
        } else {
            jobs.push(Job::CopyOut {
                source: from_base.clone(),
                root: to_base.clone(),
                rels: real.clone(),
            });
        }
        if move_it {
            if from_archive {
                jobs.push(Job::Remove {
                    target: from_base.clone(),
                    rels: real.clone(),
                });
            } else {
                // 目录这边删要进撤销栈；等归档写成功了再删，免得写失败还把源删了。
                self.archive_after_delete
                    .push((from_base.clone(), real.clone()));
            }
        }
        (jobs, None, errors)
    }

    /// 当前要显示的行：分段视图下是「差异行 + 折叠段」，只看某类时就是纯行下标。
    // ====================================================================
    // ==== 7 差异导航 · 概览条 · 查找 · 折叠 ====
    // ====================================================================
    fn visible_rows(&self) -> Vec<SectionRow> {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return Vec::new();
        };
        // 「仅差异 / 仅相同」：命中的行照原样铺出来，被筛掉的连续行折成一条
        // 「⋯ N 行相同，点击展开」（UX-47）——以前是直接扔掉，一大段相同内容连
        // 个痕迹都不留，看着像文件被截断了。展开状态和分段视图共用 `open_gaps`。
        let rows: Vec<SectionRow> = if self.line_filter != LineFilter::All {
            let filter = self.line_filter;
            let ignore_minor = self.ignore_minor;
            model::filtered_sections(
                &diff.lines,
                |line| filter.matches(line.kind, ignore_minor),
                &self.open_gaps,
            )
        } else if !self.sections_on {
            (0..diff.lines.len()).map(SectionRow::Line).collect()
        } else {
            model::sections(&diff.lines, self.context, &self.open_gaps)
        };
        // 「左删一行 + 右增一行」压成同一行显示，左右才对得齐；配不上的那侧单独占一行。
        model::pair_sections(&diff.lines, rows)
    }

    /// 把 `rows` 里的第 `pos` 行画出来（列表和吸顶表头共用同一份画法，样式不会走样）。
    fn row_at(
        &self,
        rows: &[SectionRow],
        pos: usize,
        half_w: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let line_at = |ix: usize| {
            self.file.as_ref().and_then(|view| match view {
                FileView::Lines { diff, .. } => diff.lines.get(ix),
                _ => None,
            })
        };
        Some(match rows.get(pos).copied()? {
            SectionRow::Line(ix) => {
                let line = line_at(ix);
                // 相同行 / 提示行两侧都画同一段文字；单侧的行只画那一侧。
                let (l, r) = match line.map(|line| line.kind) {
                    Some(LineKind::Removed) => (line.map(|line| (ix, line)), None),
                    Some(LineKind::Added) => (None, line.map(|line| (ix, line))),
                    _ => (line.map(|line| (ix, line)), line.map(|line| (ix, line))),
                };
                self.diff_row(pos, l, r, half_w, cx)
            }
            SectionRow::Pair(lix, rix) => self.diff_row(
                pos,
                line_at(lix).map(|line| (lix, line)),
                line_at(rix).map(|line| (rix, line)),
                half_w,
                cx,
            ),
            SectionRow::Gap { start, len } => self.gap_row(start, len, cx),
            SectionRow::Fold { start, len } => self.fold_row(start, len, cx),
            SectionRow::More {
                start,
                shown,
                total,
            } => self.more_row(start, shown, total, cx),
        })
    }

    /// 可见行下标 → 列表下标（表格模式钉住表头时，列表前面让掉了几行）。
    fn item_ix(&self, pos: usize) -> usize {
        pos + self.list_skip.get()
    }

    /// 视口覆盖的行区间：折行后行高不一，用列表的滚动锚点 + 视口高度换算，
    /// 不拿像素除行高（除出来在高行上会少算一大截）。
    fn line_span(&self, rows_len: usize) -> (usize, usize) {
        if rows_len == 0 {
            return (0, 0);
        }
        let first = self
            .line_list
            .logical_scroll_top()
            .item_ix
            .min(rows_len - 1);
        let line_h = self
            .line_list
            .bounds_for_item(first)
            .map(|bounds| f32::from(bounds.size.height))
            .filter(|h| *h > 1.0)
            .unwrap_or(self.font_px * 1.7);
        let viewport = f32::from(self.line_list.viewport_bounds().size.height);
        let viewport = if viewport > 1.0 { viewport } else { 480.0 };
        let count = ((viewport / line_h.max(1.0)).ceil() as usize).max(1);
        (first, (first + count).min(rows_len))
    }

    /// 表格模式：把表头钉在列表顶上（R2-2），像 Excel 的「冻结首行」。
    ///
    /// 为什么不用「滚动到第几行再决定画不画」：gpui 的滚动只重绘列表本身，
    /// 不会重跑 `file_view`，靠视口行号算出来的东西在滚动时永远不更新（实测
    /// 视口已经到第 42 行，`file_view` 里读到的还是第 0 行）。所以这里走死办法：
    /// 表头**一直**钉着，列表里把这行摘掉，两者都不依赖滚动状态。
    ///
    /// 返回 (钉住的那一行, 列表开头要让掉的行数)。
    fn table_head(
        &self,
        rows: &[SectionRow],
        half_w: f32,
        cx: &mut Context<Self>,
    ) -> (Option<AnyElement>, usize) {
        if !(self.table_mode && self.current_is_table()) {
            return (None, 0);
        }
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return (None, 0);
        };
        let is_head = |ix: &usize| {
            diff.lines
                .get(*ix)
                .is_some_and(|line| line.left_no == Some(1) || line.right_no == Some(1))
        };
        let head_row = |row: &SectionRow| match row {
            SectionRow::Line(ix) => is_head(ix),
            SectionRow::Pair(lix, rix) => is_head(lix) || is_head(rix),
            _ => false,
        };
        let Some(pos) = rows.iter().position(head_row) else {
            // 筛选（仅差异）把表头滤掉了：照 diff 里的表头行再画一份，列名照样看得见。
            let Some(ix) = diff
                .lines
                .iter()
                .position(|line| line.left_no == Some(1) || line.right_no == Some(1))
            else {
                return (None, 0);
            };
            return (self.row_at(&[SectionRow::Line(ix)], 0, half_w, cx), 0);
        };
        // 表头贴着顶时把它从列表里摘掉，否则顶上会并排两条一模一样的行
        // （表格视图的表头行本身会连着出现两次：一次是列名，一次是首行数据）。
        let skip = if pos == 0 {
            rows.iter()
                .take_while(|row| head_row(row))
                .count()
                .clamp(1, rows.len().saturating_sub(1))
        } else {
            0
        };
        (self.row_at(rows, pos, half_w, cx), skip)
    }

    /// 每段差异的起始行下标（按文件行顺序）。连续改动算一段，
    /// 相同行与折叠提示都把段隔开 —— 与「整段写回」用的是同一套切法。
    /// 把可见行里连续的差异行归成「段」，给概览条画刻度。
    /// 判连续不光看行是否挨着、还要看文件行号是否接着 —— 「仅差异」筛选下，
    /// 第 10 行的差异和第 100 行的差异会排在一起，不能并成一段。
    fn hunk_bands(rows: &[SectionRow], diff: &model::FileDiff) -> Vec<HunkBand> {
        let mut bands: Vec<HunkBand> = Vec::new();
        // 上一行在 diff.lines 里占到的最大下标；非差异行清零。
        let mut prev_end: Option<usize> = None;
        for (pos, row) in rows.iter().enumerate() {
            let span = match row {
                SectionRow::Pair(l, r) => {
                    let (lo, hi) = if l <= r { (*l, *r) } else { (*r, *l) };
                    diff.lines
                        .get(lo)
                        .map(|_| (lo, hi, HunkKind::Changed))
                        .filter(|_| diff.lines.get(hi).is_some())
                }
                SectionRow::Line(ix) => diff.lines.get(*ix).and_then(|line| {
                    let kind = match line.kind {
                        LineKind::Removed => HunkKind::Removed,
                        LineKind::Added => HunkKind::Added,
                        _ => return None,
                    };
                    Some((*ix, *ix, kind))
                }),
                SectionRow::Gap { .. } | SectionRow::Fold { .. } | SectionRow::More { .. } => None,
            };
            let Some((lo, hi, kind)) = span else {
                prev_end = None;
                continue;
            };
            // 紧接、以及和上一行有重叠（配过对的行下标会跟下一行叠在一起）都算同一段。
            let joined = matches!(prev_end, Some(end) if lo <= end + 1);
            match bands.last_mut() {
                Some(last) if joined => {
                    last.len = pos + 1 - last.start;
                    last.hi = hi;
                    last.kind = last.kind.merge(kind);
                }
                _ => bands.push(HunkBand {
                    start: pos,
                    len: 1,
                    lo,
                    hi,
                    kind,
                }),
            }
            prev_end = Some(hi);
        }
        bands
    }

    /// 概览条刻度的悬停气泡文字（r44）：第几处、第几行、什么性质。
    fn band_tip(at: usize, total: usize, no: Option<usize>, kind: HunkKind) -> String {
        trf(format!(
            "第 {}/{} 处差异 · 第 {} 行 · {}",
            at + 1,
            total,
            no.map(|no| no.to_string())
                .unwrap_or_else(|| "?".to_string()),
            match kind {
                HunkKind::Changed => tr("两边都改了"),
                HunkKind::Removed => tr("只在左边删掉"),
                HunkKind::Added => tr("只在右边新增"),
            }
        ))
    }

    /// 离光标最近的一段（光标落在相同行时用，r46）。按文件行算距离，
    /// 折叠着的那段相同行也算进去 —— 用户看到的是「离我这行最近的一处改动」。
    fn nearest_band(&self, rows: &[SectionRow], bands: &[HunkBand]) -> Option<usize> {
        let (lo, _hi) = rows.get(self.line_focus).and_then(Self::row_file_span)?;
        Self::nearest_band_of(lo, bands)
    }

    /// 「离这一行最近的段」：先看谁把它夹在中间，再看前后哪头近。落在段内直接算它。
    fn nearest_band_of(line: usize, bands: &[HunkBand]) -> Option<usize> {
        bands
            .iter()
            .enumerate()
            .min_by_key(|(_, band)| {
                if line < band.lo {
                    band.lo - line
                } else {
                    line.saturating_sub(band.hi)
                }
            })
            .map(|(at, _)| at)
    }

    /// 当前停着的那一段（`line_focus` 落在哪根刻度里）。
    fn current_band(&self, bands: &[HunkBand]) -> Option<usize> {
        bands.iter().position(|band| {
            self.line_focus >= band.start && self.line_focus < band.start + band.len
        })
    }

    /// 概览条：一整条按比例铺开，每处差异段一根刻度，点任意位置跳到**离落点最近的那一段**。
    /// 一行在文件行坐标里占的区间 `[起, 止]`；折叠条 / 分批条按它代表的那几行算。
    fn row_file_span(row: &SectionRow) -> Option<(usize, usize)> {
        match row {
            SectionRow::Line(ix) => Some((*ix, *ix)),
            SectionRow::Pair(l, r) => Some(((*l).min(*r), (*l).max(*r))),
            SectionRow::Gap { start, len } | SectionRow::Fold { start, len } => {
                Some((*start, start + len.saturating_sub(1)))
            }
            SectionRow::More { start, shown, .. } => Some((start + shown, start + shown)),
        }
    }

    /// 当前视口落在文件行的哪一段（`[起, 止]`）。可见行区间按滚动锚点换算
    /// （`line_view`），不靠滚动像素除以行高 —— 折行以后行高不一样，除出来是歪的。
    /// 折叠条 / 分批条不算「看到的行」，它们是摘要，挤进来会
    /// 让视口带一下涨到整条，反而看不出实际读到哪儿。
    fn view_span(&self, rows: &[SectionRow]) -> Option<(usize, usize)> {
        if rows.is_empty() {
            return None;
        }
        let (start, end) = self.line_view.get();
        let start = start.min(rows.len() - 1);
        let end = end.clamp(start + 1, rows.len());
        let mut top = None;
        let mut bottom = None;
        for row in &rows[start..end] {
            if !matches!(row, SectionRow::Line(_) | SectionRow::Pair(..)) {
                continue;
            }
            if let Some((first, last)) = Self::row_file_span(row) {
                if top.is_none() {
                    top = Some(first);
                }
                bottom = Some(last);
            }
        }
        match (top, bottom) {
            (Some(top), Some(bottom)) => Some((top, bottom.max(top))),
            _ => None,
        }
    }

    /// 竖向概览条：贴在文本列表右边，像编辑器里的 minimap。
    /// 整份文件的差异分布 + 点哪跳哪 + 视口带（现在看的是哪一段）。
    /// 早先横在列表顶上，内容一长就不好瞄，改到右边。
    fn overview_strip(
        &self,
        rows: &[SectionRow],
        diff: &model::FileDiff,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const BAR_W: f32 = 8.0;
        let total = diff.lines.len().max(1);
        let bands = Self::hunk_bands(rows, diff);
        let here = self.current_band(&bands);
        // 光标停在相同行时，离它最近的那一段用半透明强调色（r46）。
        let near = if here.is_none() {
            self.nearest_band(rows, &bands)
        } else {
            None
        };
        // 高度取上一帧量到的（canvas prepaint 记的）；第一帧还没量到就按 600 估。
        let height = self
            .band_geom
            .get()
            .map(|(_, h)| h)
            .filter(|h| *h > 40.0)
            .unwrap_or(600.0);
        let mut strip = div()
            .id("overview-strip")
            .relative()
            .flex()
            .flex_col()
            .w(px(BAR_W))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(0x14171c))
            .border_l_1()
            .border_color(rgb(BORDER))
            .cursor_pointer();
        let mut cursor = 0.0_f32;
        for (at, band) in bands.iter().enumerate() {
            // 按整份文件的行走比例，折叠 / 展开 / 「仅差异」筛选都不影响分布。
            let top = band.lo as f32 / total as f32 * height;
            let bar = ((band.hi + 1 - band.lo) as f32 / total as f32 * height).max(3.0);
            if top > cursor {
                strip = strip.child(div().w_full().h(px(top - cursor)).flex_shrink_0());
            }
            let color = if Some(at) == here {
                rgb(ACCENT)
            } else if Some(at) == near {
                gpui::rgba(0x3d7eff80)
            } else {
                rgb(band.kind.color())
            };
            let no = diff
                .lines
                .get(band.lo)
                .and_then(|line| line.left_no.or(line.right_no));
            let tip = Self::band_tip(at, bands.len(), no, band.kind);
            let tip_key = tip.clone();
            strip = strip.child(
                div()
                    .id(("band-tip", at))
                    .w_full()
                    .h(px(bar))
                    .flex_shrink_0()
                    .px(px(2.0))
                    .hover(|style| style.bg(gpui::rgba(0xffffff22)))
                    // 信息写在状态行，不用内建 tooltip（tooltip 会压住开头几个字）。
                    .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                        if *hovered {
                            if this.hover_band == Some(at) {
                                return;
                            }
                            if this.hover_band.is_none() {
                                this.status_hold = Some(this.status.clone());
                            }
                            this.hover_band = Some(at);
                            this.status = tip.clone().into();
                            cx.notify();
                        } else if this.hover_band == Some(at) {
                            this.hover_band = None;
                            if let Some(prev) = this.status_hold.take() {
                                if this.status.as_ref() == tip_key {
                                    this.status = prev;
                                }
                            }
                            cx.notify();
                        }
                    }))
                    .child(div().w_full().h_full().bg(color).rounded_sm()),
            );
            cursor = top + bar;
        }
        strip = strip.child(div().flex_1());
        // 视口带 + 查找命中：canvas 自己画。canvas 不生成 hitbox，点击照样落到条身上。
        let geom_pre = self.band_geom.clone();
        let geom_paint = self.band_geom.clone();
        let view = self.view_span(rows);
        let hits = self.find_hits.clone();
        let dragging = self.band_drag;
        let drag_rows = self.band_drag_len;
        let me = cx.entity();
        let tracker = gpui::canvas(
            move |bounds, _window, _cx| {
                let top = f32::from(bounds.origin.y);
                let h = f32::from(bounds.size.height);
                if h > 0.0 {
                    geom_pre.set(Some((top, h)));
                }
            },
            move |_bounds, _state, window, _cx| {
                if !dragging {
                    return;
                }
                let geom = geom_paint.clone();
                let mover = me.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, _phase, _window, cx| {
                    if !event.dragging() {
                        mover.update(cx, |this, cx| {
                            if this.band_drag {
                                this.band_drag = false;
                                cx.notify();
                            }
                        });
                        return;
                    }
                    let Some((top, height)) = geom.get() else {
                        return;
                    };
                    let Some(row) =
                        Self::band_drag_row(f32::from(event.position.y), top, height, drag_rows)
                    else {
                        return;
                    };
                    mover.update(cx, |this, cx| {
                        this.line_list
                            .scroll_to_item(this.item_ix(row), ScrollStrategy::Top);
                        cx.notify();
                    });
                });
                let upper = me.clone();
                window.on_mouse_event(move |_event: &gpui::MouseUpEvent, _phase, _window, cx| {
                    upper.update(cx, |this, cx| {
                        if this.band_drag {
                            this.band_drag = false;
                            cx.notify();
                        }
                    });
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let painter = gpui::canvas(
            |_bounds, _window, _cx| {},
            move |bounds, _state, window, _cx| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                if h <= 0.0 || w <= 0.0 {
                    return;
                }
                let mut slab = |lo: usize, hi: usize, color: gpui::Rgba, min: f32| {
                    let y = lo as f32 / total as f32 * h;
                    let bh = ((hi + 1 - lo) as f32 / total as f32 * h)
                        .max(min)
                        .min(h - y);
                    if bh <= 0.0 {
                        return;
                    }
                    let rect = gpui::Bounds {
                        origin: gpui::point(bounds.origin.x, bounds.origin.y + px(y)),
                        size: gpui::size(px(w), px(bh)),
                    };
                    window.paint_quad(gpui::fill(rect, color));
                };
                // 查找命中：黄细刻，点一下就跳最近的那个命中（r50）。
                for &ix in &hits {
                    slab(ix, ix, gpui::rgba(0xc9a227cc), 2.0);
                }
                // 视口带：正拖着概览条时实心强调色，松手回到半透明（r48）。
                if let Some((a, b)) = view {
                    slab(a, b, gpui::rgba(0x8ab4ff66), 6.0);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        strip
            .child(tracker)
            .child(painter)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                    let total = match this.file.as_ref() {
                        Some(FileView::Lines { diff, .. }) => diff.lines.len().max(1),
                        _ => 1,
                    };
                    let Some((top, h)) = this.band_geom.get() else {
                        return;
                    };
                    if h <= 0.0 {
                        return;
                    }
                    // 概览条按文件行走比例，落点也换算成文件行。
                    let frac = ((f32::from(event.position.y) - top) / h).clamp(0.0, 1.0);
                    let file_pos = ((frac * total as f32).round() as usize).min(total - 1);
                    // 按下就开始一次拖动：后面的移动交给窗口级监听（r48）。
                    this.band_drag = true;
                    this.band_drag_len = this.visible_rows().len();
                    // 落点紧贴着某个查找命中就先跳那个命中（r50）。
                    let tol = ((6.0 / h.max(1.0)) * total as f32).ceil() as usize;
                    if let Some(idx) = Self::nearest_hit(&this.find_hits, file_pos, tol.max(1)) {
                        this.find_goto(idx, cx);
                        return;
                    }
                    this.goto_band(file_pos, cx);
                }),
            )
            // 概览条自己吃掉滚轮，指针停在它上面滚轮就不动了（r46 修）。
            // 接过来按行转发给列表：一格滚轮 ≈ 3 行，像素级滚动按 20 px 折一行。
            .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _window, cx| {
                let rows = this.visible_rows();
                if rows.len() < 2 {
                    return;
                }
                let lines = match event.delta {
                    gpui::ScrollDelta::Lines(p) => p.y,
                    gpui::ScrollDelta::Pixels(p) => f32::from(p.y) / 20.0,
                };
                if lines.abs() < 0.01 {
                    return;
                }
                // 滚轮向前（delta 为正）是把内容往回拉，顶部行号要减小。
                let listed = rows.len().saturating_sub(this.list_skip.get());
                let top = this.line_view.get().0 as f32;
                let target = (top - lines)
                    .round()
                    .clamp(0.0, listed.saturating_sub(1) as f32)
                    as usize;
                this.line_list.scroll_to_item(target, ScrollStrategy::Top);
                cx.stop_propagation();
                cx.notify();
            }))
            .into_any_element()
    }

    /// 概览条拖动落点 → 视觉行号（r48）。`y` 是窗口坐标，`top` / `height` 是
    /// 概览条在窗口里的位置和高度，`rows_len` 是这份视图的视觉行数。
    /// 超出条的两端就贴住首行 / 末行，不会算到负数或越界。
    fn band_drag_row(y: f32, top: f32, height: f32, rows_len: usize) -> Option<usize> {
        if rows_len == 0 || height <= 0.0 || !y.is_finite() || !top.is_finite() {
            return None;
        }
        let frac = ((y - top) / height).clamp(0.0, 1.0);
        let last = rows_len - 1;
        Some(((frac * rows_len as f32).round() as usize).min(last))
    }

    /// 离 `file_pos` 不超过 `tol_rows` 行的最近一个查找命中，返回它在 `find_hits`
    /// 里的下标（r50）。黄细刻只有几 px 宽，用户瞄着它点，落点换算成文件行后
    /// 会差几行，所以给一个行容差，别让「点了没反应」这种事发生。
    fn nearest_hit(hits: &[usize], file_pos: usize, tol_rows: usize) -> Option<usize> {
        if hits.is_empty() {
            return None;
        }
        let idx = match hits.binary_search(&file_pos) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) if i >= hits.len() => hits.len() - 1,
            Err(i) => {
                if file_pos - hits[i - 1] <= hits[i] - file_pos {
                    i - 1
                } else {
                    i
                }
            }
        };
        (hits[idx].abs_diff(file_pos) <= tol_rows).then_some(idx)
    }

    /// 概览条点击：`file_pos` 是落点对应的文件行，落到离它最近的那一段的段首。
    fn goto_band(&mut self, file_pos: usize, cx: &mut Context<Self>) {
        let rows = self.visible_rows();
        if rows.is_empty() {
            return;
        }
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return;
        };
        let bands = Self::hunk_bands(&rows, diff);
        if bands.is_empty() {
            self.status = if matches!(self.line_filter, LineFilter::Same) {
                tr("当前只看「相同」，差异行被隐藏了 —— 切回「全部」或「仅差异」再点概览条").into()
            } else {
                tr("这份文件只有相同行，没有可跳的差异段").into()
            };
            cx.notify();
            return;
        }
        let gap_to = |band: &HunkBand| {
            if file_pos < band.lo {
                band.lo - file_pos
            } else {
                file_pos.saturating_sub(band.hi)
            }
        };
        let Some((at, band)) = bands
            .iter()
            .enumerate()
            .min_by_key(|(_, band)| gap_to(band))
            .map(|(at, band)| (at, *band))
        else {
            return;
        };
        self.line_focus = band.start;
        self.line_list
            .scroll_to_item(self.item_ix(band.start), ScrollStrategy::Top);
        let no = rows.get(band.start).and_then(|row| match row {
            SectionRow::Line(ix) => diff.lines.get(*ix),
            SectionRow::Pair(l, _) => diff.lines.get(*l),
            _ => None,
        });
        let no = no.and_then(|line| line.left_no.or(line.right_no));
        self.status = trf(format!(
            "第 {}/{} 处差异 · 第 {} 行",
            at + 1,
            bands.len(),
            no.map(|no| no.to_string())
                .unwrap_or_else(|| "?".to_string())
        ))
        .into();
        cx.notify();
    }

    /// 整份文件里哪些行命中（r49）：返回 `diff.lines` 的下标，升序。
    /// 直接扫全部行，不看当前铺出来什么 —— 折叠着的相同段里也搜得到，
    /// 跳过去时再自动展开那一段（见 `find_goto`）。
    fn find_hits_in(lines: &[model::DiffLine], needle: &str) -> Vec<usize> {
        if needle.is_empty() {
            return Vec::new();
        }
        let needle = needle.to_lowercase();
        lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.text.to_lowercase().contains(&needle))
            .map(|(ix, _)| ix)
            .collect()
    }

    /// 某条文件行现在是第几个可见行（配对行只要有一侧是它就命中）。
    fn find_row_pos(&self, file_ix: usize) -> Option<usize> {
        self.visible_rows().iter().position(|row| match row {
            SectionRow::Line(ix) => *ix == file_ix,
            SectionRow::Pair(l, r) => *l == file_ix || *r == file_ix,
            _ => false,
        })
    }

    /// 一段文件行的区间说法，跟折叠条（`fold_row` / 展开条）一字不差 ——
    /// 都用「第 a–b 行」这套段内序号，两处说法不一样只会让人更糊涂。
    fn gap_span_text(start: usize, len: usize) -> String {
        trf(format!("第 {}–{} 行", start + 1, start + len.max(1)))
    }

    /// 这条文件行落在哪个折叠段上、那段多长（没被折叠就不返回）。
    fn fold_span_of(&self, file_ix: usize) -> Option<(usize, usize)> {
        self.visible_rows().iter().find_map(|row| match row {
            SectionRow::Gap { start, len } | SectionRow::Fold { start, len } => {
                (*start <= file_ix && file_ix < start + len).then_some((*start, *len))
            }
            SectionRow::More {
                start,
                shown,
                total,
            } => (*shown < *total)
                .then_some((*start, *total))
                .filter(|_| start + *shown <= file_ix && file_ix < start + total),
            _ => None,
        })
    }

    /// 重新算一遍命中（r47，r49 起搜整份文件）。大小写不敏感。
    /// 这个视图能不能用查找条：文本行视图按行找，网格按单元格找（替换只在行视图）。
    fn findable(&self) -> bool {
        matches!(
            self.file,
            Some(FileView::Lines { .. }) | Some(FileView::Grid(_))
        )
    }

    fn find_apply(&mut self, cx: &mut Context<Self>) {
        self.find_hits.clear();
        self.find_at = 0;
        self.grid_hits.clear();
        self.grid_find_at = 0;
        self.find_stale = false;
        self.find_note.clear();
        if self.find_text.is_empty() {
            self.status =
                tr("查找：输入要搜的文字，Enter 下一个 / Shift+Enter 上一个 / Esc 关闭").into();
            cx.notify();
            return;
        }
        let needle = self.find_text.clone();
        // 网格视图：按单元格找，命中是「第几行第几列」（R3）。
        if let Some(FileView::Grid(data)) = self.file.as_ref() {
            self.grid_hits = Self::grid_hits_in(&data.grid, &needle);
            if self.grid_hits.is_empty() {
                self.status = trf(format!(
                    "查找「{}」：这张表里没有匹配的单元格",
                    self.find_text
                ))
                .into();
                cx.notify();
                return;
            }
            self.grid_find_goto(0, cx);
            return;
        }
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            cx.notify();
            return;
        };
        self.find_hits = Self::find_hits_in(&diff.lines, &needle);
        if self.find_hits.is_empty() {
            self.status = trf(format!("查找「{}」：这份文件里没有匹配", self.find_text)).into();
            cx.notify();
            return;
        }
        self.find_goto(0, cx);
    }

    /// 走到第 `i` 个命中：滚到中间，状态行写清第几个、第几行。
    /// 命中行躺在折叠段里时先把那一段整段展开，否则「搜到了却看不到」。
    /// 命中行被「仅差异 / 仅相同」筛掉时自动切回「全部」再跳过去 —— 用户按
    /// Enter / F3 的意思就是「带我去看这一行」，不该只丢一句提示（r51）。
    fn find_goto(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(&file_ix) = self.find_hits.get(i) else {
            return;
        };
        self.find_at = i;
        self.find_note.clear();
        let mut pos = self.find_row_pos(file_ix);
        if pos.is_none()
            && let Some((start, len)) = self.fold_span_of(file_ix)
        {
            self.open_gaps.insert(start, usize::MAX);
            pos = self.find_row_pos(file_ix);
            if pos.is_some() {
                // 说清视图为什么忽然变长了，别让人以为是乱滚。
                self.find_note = trf(format!("已展开{}", Self::gap_span_text(start, len)));
            }
        }
        if pos.is_none() && !matches!(self.line_filter, LineFilter::All) {
            self.line_filter = LineFilter::All;
            self.line_focus = 0;
            pos = self.find_row_pos(file_ix);
            if pos.is_some() {
                self.find_note = tr("已切回「全部」").to_string();
            }
        }
        let no = self.file.as_ref().and_then(|file| match file {
            FileView::Lines { diff, .. } => diff
                .lines
                .get(file_ix)
                .and_then(|line| line.left_no.or(line.right_no)),
            _ => None,
        });
        let total = self.find_hits.len();
        let Some(pos) = pos else {
            self.status = trf(format!(
                "查找「{}」· 第 {}/{} 个匹配 · 这一行现在不在视图里（切回「全部」或展开折叠段再看）",
                self.find_text,
                i + 1,
                total
            ))
            .into();
            cx.notify();
            return;
        };
        self.line_focus = pos;
        self.line_list
            .scroll_to_item(self.item_ix(pos), ScrollStrategy::Center);
        self.status = trf(format!(
            "查找「{}」· 第 {}/{} 个匹配 · 第 {} 行",
            self.find_text,
            i + 1,
            total,
            no.map(|no| no.to_string())
                .unwrap_or_else(|| "?".to_string())
        ))
        .into();
        cx.notify();
    }

    /// 上 / 下一个命中，到末尾回绕。
    fn find_step(&mut self, dir: i32, cx: &mut Context<Self>) {
        // 网格视图走它自己那套命中（行, 列）。
        if matches!(self.file, Some(FileView::Grid(_))) {
            if self.grid_hits.is_empty() {
                return self.find_apply(cx);
            }
            let len = self.grid_hits.len() as i32;
            let next = (self.grid_find_at as i32 + dir).rem_euclid(len) as usize;
            return self.grid_find_goto(next, cx);
        }
        if self.find_hits.is_empty() {
            return self.find_apply(cx);
        }
        let len = self.find_hits.len() as i32;
        let next = (self.find_at as i32 + dir).rem_euclid(len) as usize;
        self.find_goto(next, cx);
    }

    /// 在一张网格里找出所有含 `needle` 的单元格（大小写不敏感），按行列顺序去重。
    fn grid_hits_in(grid: &fc_core::table::Grid, needle: &str) -> Vec<(usize, usize)> {
        let ned = needle.to_lowercase();
        let mut hits = Vec::new();
        for (r, row) in grid.rows.iter().enumerate() {
            for (c, cell) in row.left.iter().enumerate() {
                if cell.to_lowercase().contains(&ned) {
                    hits.push((r, c));
                }
            }
            for (c, cell) in row.right.iter().enumerate() {
                if cell.to_lowercase().contains(&ned) {
                    hits.push((r, c));
                }
            }
        }
        hits.sort_unstable();
        hits.dedup();
        hits
    }

    /// 跳到第 `i` 个命中格：先把列横滚到看得见的位置，再把行滚到中间，然后选中那颗格子。
    fn grid_find_goto(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(&(row, col)) = self.grid_hits.get(i) else {
            return;
        };
        self.grid_find_at = i;
        let cols = self.grid_cols_now();
        if let Some(&width) = cols.get(col) {
            let left: f32 = cols.iter().take(col).sum();
            let half = self.grid_geom.get().map(|g| g.2).unwrap_or(560.0);
            let max = self.grid_max_x(&cols, half);
            let view = (half - GRID_GUTTER).max(120.0);
            if left < self.grid_x {
                self.grid_x = left.clamp(0.0, max);
            } else if left + width > self.grid_x + view {
                self.grid_x = (left + width - view).clamp(0.0, max);
            }
        }
        self.grid_cursor = (row, col);
        self.grid_sel = Some(((row, col), (row, col)));
        self.selected_side.get_or_insert(Side::Left);
        self.grid_scroll.scroll_to_item(row, ScrollStrategy::Center);
        let total = self.grid_hits.len();
        self.status = trf(format!(
            "查找「{}」· 第 {}/{} 个匹配 · 第 {} 行第 {} 列",
            self.find_text,
            i + 1,
            total,
            row + 1,
            col + 1
        ))
        .into();
        cx.notify();
    }

    /// 在一行里把 `needle` 全部换成 `with`，大小写不敏感（跟查找一致）。
    /// 只是文本替换，不动差异结构；替换结果照行内编辑的老规矩先进 `overrides`。
    fn replace_in_line(line: &str, needle: &str, with: &str) -> String {
        if needle.is_empty() {
            return line.to_string();
        }
        let hay = line.to_lowercase();
        let ned = needle.to_lowercase();
        if hay.len() != line.len() {
            // 极少见：大小写转换改变了字节数（某些 Unicode 字符）。退回大小写敏感替换，
            // 宁可少换几个，也不要切坏字符边界。
            return line.replace(needle, with);
        }
        let mut out = String::with_capacity(line.len());
        let mut at = 0usize;
        while at < line.len() {
            let Some(pos) = hay[at..].find(&ned) else {
                out.push_str(&line[at..]);
                break;
            };
            let start = at + pos;
            let end = start + ned.len();
            if !line.is_char_boundary(start) || !line.is_char_boundary(end) {
                let mut next = start + 1;
                while next < line.len() && !line.is_char_boundary(next) {
                    next += 1;
                }
                out.push_str(&line[at..next]);
                at = next;
                continue;
            }
            out.push_str(&line[at..start]);
            out.push_str(with);
            at = end;
        }
        out
    }

    /// 数一行里能换掉几处（口径与 `replace_in_line` 完全一致）：
    /// 「已替换 N 处」说的是出现次数，不是行数（BUG-07）。
    fn count_in_line(line: &str, needle: &str) -> usize {
        if needle.is_empty() {
            return 0;
        }
        let hay = line.to_lowercase();
        let ned = needle.to_lowercase();
        if hay.len() != line.len() {
            return line.matches(needle).count();
        }
        let mut count = 0usize;
        let mut at = 0usize;
        while at < line.len() {
            let Some(pos) = hay[at..].find(&ned) else {
                break;
            };
            let start = at + pos;
            let end = start + ned.len();
            if !line.is_char_boundary(start) || !line.is_char_boundary(end) {
                let mut next = start + 1;
                while next < line.len() && !line.is_char_boundary(next) {
                    next += 1;
                }
                at = next;
                continue;
            }
            count += 1;
            at = end;
        }
        count
    }

    /// 只重算命中表，不跳。替换之后用：命中位置全变了，但别把人拽回第一个。
    fn find_refresh(&mut self) {
        self.find_hits.clear();
        self.find_at = 0;
        self.find_stale = false;
        if let Some(FileView::Lines { diff, .. }) = self.file.as_ref() {
            self.find_hits = Self::find_hits_in(&diff.lines, &self.find_text);
        }
    }

    /// 替换：只改当前这一个命中，或全部命中（O7）。改的是选中侧那一栏，
    /// 只进内存（`overrides`），按 Ctrl+S 才写回文件 —— 跟行内编辑一致。
    fn replace_hit(&mut self, all: bool, cx: &mut Context<Self>) {
        if self.find_text.is_empty() {
            self.status = tr("替换：先在查找框里输入要找的文字").into();
            cx.notify();
            return;
        }
        let side = self.selected_side.unwrap_or(Side::Left);
        let targets: Vec<usize> = if all {
            self.find_hits.clone()
        } else {
            self.find_hits
                .get(self.find_at)
                .copied()
                .into_iter()
                .collect()
        };
        if targets.is_empty() {
            self.status = tr("替换：没有命中，先按 Enter 找一处").into();
            cx.notify();
            return;
        }
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return;
        };
        let mut edits: Vec<(usize, String)> = Vec::new();
        // 命中的「处」数：一行里有 3 个命中就算 3 处，状态行不再拿行数冒充。
        let mut hits = 0usize;
        for file_ix in &targets {
            let Some(line) = diff.lines.get(*file_ix) else {
                continue;
            };
            let no = match side {
                Side::Left => line.left_no,
                Side::Right => line.right_no,
            };
            let Some(no) = no else {
                continue;
            };
            let current = self
                .overrides
                .of(side)
                .get(&no)
                .cloned()
                .unwrap_or_else(|| line.text.clone());
            let next = Self::replace_in_line(&current, &self.find_text, &self.replace_text);
            if next != current {
                hits += Self::count_in_line(&current, &self.find_text);
                edits.push((no, next));
            }
        }
        if edits.is_empty() {
            self.status = trf(format!(
                "替换：{} 栏这些命中行里没有可换的文字（换一侧或先选中那一栏）",
                if side == Side::Left {
                    tr("左")
                } else {
                    tr("右")
                }
            ))
            .into();
            cx.notify();
            return;
        }
        let count = edits.len();
        self.note_edit_undo(side);
        for (no, text) in edits {
            self.set_line_text(side, no, text);
        }
        // 重算之后旧的下标全作废：重算命中表，再跳到「上一次那一行之后」的下一处。
        let anchor = targets.first().copied();
        self.refresh_edited(cx);
        self.find_refresh();
        let next = anchor.and_then(|old| self.find_hits.iter().copied().find(|ix| *ix > old));
        match next {
            Some(ix) => {
                if let Some(pos) = self.find_hits.iter().position(|hit| *hit == ix) {
                    self.find_goto(pos, cx);
                }
            }
            None if !self.find_hits.is_empty() => self.find_goto(0, cx),
            None => cx.notify(),
        }
        self.status = trf(format!(
            "已替换 {hits} 处（{count} 行，未保存 {} 行）· Ctrl+S 写回",
            self.overrides.len()
        ))
        .into();
        cx.notify();
    }

    /// 当前选中的那一行：哪一侧、该侧第几行、哪份文件 —— 书签按这套记账。
    fn pointer_line(&self) -> Option<(Side, usize, String)> {
        let rel = self.selected.clone()?;
        let side = self.selected_side.unwrap_or(Side::Left);
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return None;
        };
        let row = self.visible_rows().get(self.line_focus).copied()?;
        let file_ix = match row {
            SectionRow::Line(ix) => ix,
            SectionRow::Pair(l, r) => {
                if matches!(side, Side::Left) {
                    l
                } else {
                    r
                }
            }
            _ => return None,
        };
        let line = diff.lines.get(file_ix)?;
        let no = match side {
            Side::Left => line.left_no.or(line.right_no)?,
            Side::Right => line.right_no.or(line.left_no)?,
        };
        Some((side, no, rel))
    }

    /// 这一侧这份文件的完整路径：书签靠它分辨「同名但不同目录」的文件（BUG-06）。
    fn mark_file(&self, side: Side, rel: &str) -> String {
        if let Some(root) = self.base(side) {
            return root.join(rel).to_string_lossy().into_owned();
        }
        // 一对文件直接比时没有目录会话，路径框里那一侧本身就是文件。
        let raw = match side {
            Side::Left => self.left_path.trim(),
            Side::Right => self.right_path.trim(),
        };
        if raw.is_empty() {
            return String::new();
        }
        let path = PathBuf::from(raw);
        let path = if path.is_dir() { path.join(rel) } else { path };
        path.to_string_lossy().into_owned()
    }

    /// Ctrl+F2：给当前行挂书签 / 摘掉书签。书签跨重启保留。
    fn toggle_bookmark(&mut self, cx: &mut Context<Self>) {
        let Some((side, no, rel)) = self.pointer_line() else {
            self.status = tr("先选中一行再加书签").into();
            cx.notify();
            return;
        };
        let file = self.mark_file(side, &rel);
        let hit = self.bookmarks.iter().position(|mark| {
            mark.side == side && mark.line == no && mark.rel == rel && mark.file == file
        });
        match hit {
            Some(pos) => {
                self.bookmarks.remove(pos);
                self.status = trf(format!("已去掉第 {no} 行的书签")).into();
            }
            None => {
                self.bookmarks
                    .push(bookmarks::Mark::new(side, no, &rel, &file));
                self.status = trf(format!(
                    "已加书签：第 {no} 行（F8 下一个 · Shift+F8 上一个）"
                ))
                .into();
            }
        }
        bookmarks::save(&self.bookmarks);
        cx.notify();
    }

    /// F8 / Shift+F8：在本文件的书签之间前后跳。没有书签就说清怎么加。
    fn jump_bookmark(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(rel) = self.selected.clone() else {
            return;
        };
        // 只认「这份文件、这一侧」的书签：同名文件分属不同目录时不串（BUG-06）。
        let mut lines: Vec<(Side, usize)> = self
            .bookmarks
            .iter()
            .filter(|mark| mark.in_file(&rel, &self.mark_file(mark.side, &rel)))
            .map(|mark| (mark.side, mark.line))
            .collect();
        if lines.is_empty() {
            self.status = tr("这份文件没有书签：选中一行按 Ctrl+F2 加").into();
            cx.notify();
            return;
        }
        lines.sort_unstable_by_key(|(side, no)| (*no, matches!(side, Side::Right)));
        lines.dedup();
        let cur = self.pointer_line().map(|(_, no, _)| no);
        let target = match (forward, cur) {
            (true, Some(cur)) => lines
                .iter()
                .copied()
                .find(|(_, no)| *no > cur)
                .unwrap_or(lines[0]),
            (false, Some(cur)) => lines
                .iter()
                .rev()
                .copied()
                .find(|(_, no)| *no < cur)
                .unwrap_or_else(|| *lines.last().expect("lines 非空")),
            (_, None) => lines[0],
        };
        let (target_side, target) = target;
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return;
        };
        // 定位按书签自己的那一侧找行：左侧书签不会落到右侧同号行上。
        let Some(file_ix) = diff.lines.iter().position(|line| match target_side {
            Side::Left => line.left_no == Some(target),
            Side::Right => line.right_no == Some(target),
        }) else {
            self.status = trf(format!("书签第 {target} 行现在不在差异里，可能文件改过了")).into();
            cx.notify();
            return;
        };
        let Some(pos) = self.find_row_pos(file_ix) else {
            self.status = trf(format!("书签第 {target} 行被折叠或筛掉了，先展开再看")).into();
            cx.notify();
            return;
        };
        let which = lines
            .iter()
            .position(|(side, no)| *side == target_side && *no == target)
            .unwrap_or(0)
            + 1;
        // 光标也换到书签那一侧，否则跳到了却在另一栏闪。
        self.selected_side = Some(target_side);
        self.line_focus = pos;
        self.line_list
            .scroll_to_item(self.item_ix(pos), ScrollStrategy::Center);
        self.status = trf(format!(
            "书签 {which}/{} · {}第 {target} 行",
            lines.len(),
            if target_side == Side::Left {
                tr("左")
            } else {
                tr("右")
            }
        ))
        .into();
        cx.notify();
    }

    /// 查找条（r47）：输入的文字、第几个命中、上 / 下 / 关。自己画，不弹系统对话框。
    /// 展开替换时下面多一行「替换成什么 + 替换 + 全部替换」（O7）。
    fn find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        // 命中集合跟视图走：网格按单元格，文本按行。
        let grid_view = matches!(self.file, Some(FileView::Grid(_)));
        let (hits_len, at) = if grid_view {
            (self.grid_hits.len(), self.grid_find_at)
        } else {
            (self.find_hits.len(), self.find_at)
        };
        let count = if self.find_text.is_empty() {
            tr("输入要搜的文字").to_string()
        } else if self.find_stale {
            tr("换了文件，按 Enter 重新查找").to_string()
        } else if hits_len == 0 {
            tr("没有匹配").to_string()
        } else if grid_view {
            trf(format!("第 {}/{} 个（按单元格）", at + 1, hits_len))
        } else {
            trf(format!("第 {}/{} 个匹配", at + 1, hits_len))
        };
        let nav = |id: &'static str, label: &'static str, dir: i32, cx: &mut Context<Self>| {
            div()
                .id(id)
                .px_2()
                .py_0p5()
                .rounded_md()
                .cursor_pointer()
                .text_color(rgb(FG))
                .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, _window, cx| this.find_step(dir, cx)),
                )
                .into_any_element()
        };
        // 查找框点一下就接管键盘（替换框展开时两框互相切换焦点）。
        let field_style = |focused: bool| {
            let mut node = div()
                .flex_1()
                .min_w_0()
                .px_2()
                .py_0p5()
                .rounded_md()
                .bg(rgb(FIELD_ACTIVE))
                .text_color(rgb(FG));
            if focused {
                node = node.border_1().border_color(rgb(ACCENT));
            }
            node
        };
        let mut row = div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .text_xs()
            .child(div().text_color(rgb(DIM)).child(tr("查找")))
            .child(
                field_style(!self.replace_focus)
                    .id("find-field")
                    .child(SharedString::from(format!("{}▏", self.find_text)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.replace_focus = false;
                            cx.notify();
                        }),
                    ),
            )
            .child(div().text_color(rgb(DIM)).child(SharedString::from(count)))
            // 有命中时提一句可按 F3 接着找（r50），不用手一直敲 Enter。
            .child(div().text_color(rgb(DIM)).child(if hits_len == 0 {
                ""
            } else {
                trs("F3 继续")
            }))
            // 上一次跳转顺手展开了什么 / 切回了什么（r51）：写在条上，比挤进
            // 状态行清楚 —— 状态行右边被工具栏按钮压着，再加字就被裁掉了。
            .child(
                div()
                    .text_color(rgb(0xc9a227))
                    .child(SharedString::from(self.find_note.clone())),
            )
            // 替换行：展开 / 收起（Ctrl+H 也能直接展开）。网格里只能找、不能替，
            // 入口留着但点不动——点了说清去哪儿替，别让人以为坏了。
            .child(if grid_view {
                div()
                    .id("replace-toggle")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .text_color(rgb(DIM))
                    .opacity(0.45)
                    .child(tr("替换（文本视图）"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.status = tr("替换在文本视图里：Ctrl+G 切过去").into();
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("replace-toggle")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(rgb(if self.replace_open { ACCENT } else { DIM }))
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(tr("替换"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.replace_open = !this.replace_open;
                            this.replace_focus = this.replace_open;
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            })
            .child(nav("find-prev", "↑", -1, cx))
            .child(nav("find-next", "↓", 1, cx))
            .child(
                div()
                    .id("find-close")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(rgb(DIM))
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child("✕")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.find_open = false;
                            this.find_hits.clear();
                            this.status = tr("已关闭查找").into();
                            cx.notify();
                        }),
                    ),
            );

        let mut col = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .bg(rgb(FIELD))
            .border_b_1()
            .border_color(rgb(BORDER));
        if self.replace_open && !grid_view {
            let action =
                |id: &'static str, label: &'static str, all: bool, cx: &mut Context<Self>| {
                    div()
                        .id(id)
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .text_color(rgb(FG))
                        .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                        .child(label)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _event, _window, cx| this.replace_hit(all, cx)),
                        )
                        .into_any_element()
                };
            row = row.child(div().w_0().flex_shrink_0());
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .pb_1()
                    .text_xs()
                    .child(div().w(px(28.0)).flex_shrink_0())
                    .child(
                        field_style(self.replace_focus)
                            .id("replace-field")
                            .child(SharedString::from(format!("{}▏", self.replace_text)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, _window, cx| {
                                    this.replace_focus = true;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .text_color(rgb(DIM))
                            .child(if self.selected_side.is_some() {
                                tr("改选中那一栏")
                            } else {
                                tr("改左栏")
                            }),
                    )
                    .child(div().text_color(rgb(DIM)).child(tr("Enter 替一个")))
                    .child(action("replace-one", trs("替换"), false, cx))
                    .child(action("replace-all", trs("全部替换"), true, cx)),
            );
        }
        col.child(row).into_any_element()
    }

    /// 每段差异的起始文件行下标（按文件行顺序），和概览条共用 `hunk_bands` 一套判段规则，
    /// 免得「按段跳」和「概览条刻度」将来两处走岔。
    fn hunk_starts(rows: &[SectionRow], diff: &model::FileDiff) -> Vec<usize> {
        Self::hunk_bands(rows, diff)
            .into_iter()
            .map(|band| band.lo)
            .collect()
    }

    /// 跳上一处 / 下一处「差异段」——按整段跳，不是按单行跳
    /// （一句话改动会同时出「左侧一行 + 右侧一行」，按行跳会在段内原地打转）。
    /// 到了末尾 / 开头就回绕到另一端；这份文件没有差异段时接着跳到相邻的差异文件。
    fn jump_line(&mut self, forward: bool, cx: &mut Context<Self>) {
        let rows = self.visible_rows();
        if rows.is_empty() {
            return;
        }
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return;
        };
        let starts = Self::hunk_starts(&rows, diff);
        if starts.is_empty() {
            // 这份文件里一处差异都没有：交给跨文件跳。
            self.jump_next_file(forward, cx);
            return;
        }
        if matches!(self.line_filter, LineFilter::Same) {
            self.status =
                tr("当前只看「相同」，差异行被隐藏了 —— 切回「全部」或「仅差异」再跳").into();
            cx.notify();
            return;
        }
        // 当前停在哪个文件行（可见行下标 → 文件行下标）。
        let cur = rows.get(self.line_focus).and_then(|row| match row {
            SectionRow::Line(ix) => Some(*ix),
            SectionRow::Pair(l, _) => Some(*l),
            SectionRow::Gap { .. } | SectionRow::Fold { .. } | SectionRow::More { .. } => None,
        });
        let (target, wrapped) = match (forward, cur) {
            (true, Some(ix)) => match starts.iter().copied().find(|start| *start > ix) {
                Some(next) => (next, false),
                None => (starts[0], true),
            },
            (false, Some(ix)) => match starts.iter().rev().copied().find(|start| *start < ix) {
                Some(prev) => (prev, false),
                None => (starts[starts.len() - 1], true),
            },
            (true, None) => (starts[0], false),
            (false, None) => (starts[starts.len() - 1], false),
        };
        let Some(pos) = rows.iter().position(|row| match row {
            SectionRow::Line(ix) => *ix == target,
            // 配对行：段首落在左侧那一行上。
            SectionRow::Pair(l, r) => *l == target || *r == target,
            SectionRow::Gap { .. } | SectionRow::Fold { .. } | SectionRow::More { .. } => false,
        }) else {
            // 分段视图下段首一定在列表里；走到这里说明被某个筛选挡住了。
            self.status = trf(format!(
                "这处差异被当前筛选（{}）挡住了，改回「全部」再看",
                self.line_filter.label()
            ))
            .into();
            cx.notify();
            return;
        };
        self.line_focus = pos;
        self.line_list
            .scroll_to_item(self.item_ix(pos), ScrollStrategy::Center);
        let at = starts
            .iter()
            .position(|start| *start == target)
            .unwrap_or(0);
        let no = diff.lines[target].left_no.or(diff.lines[target].right_no);
        self.status = trf(format!(
            "第 {}/{} 处差异 · 第 {} 行{}{}",
            at + 1,
            starts.len(),
            no.map(|no| no.to_string())
                .unwrap_or_else(|| "?".to_string()),
            "",
            if wrapped {
                if forward {
                    trs("（已回到第一处）")
                } else {
                    trs("（已回到最后一处）")
                }
            } else {
                ""
            }
        ))
        .into();
        cx.notify();
    }

    /// 从当前文件往后（或往前）找下一个有差异的文件行。
    fn next_diff_file(&self, forward: bool) -> Option<usize> {
        let current = self
            .selected
            .as_ref()
            .and_then(|rel| self.rows.iter().position(|row| &row.rel == rel));
        let is_diff_file = |row: &TreeRow| !row.is_dir && row.verdict != Verdict::Same;
        match (forward, current) {
            (true, Some(at)) => (at + 1..self.rows.len())
                .find(|ix| is_diff_file(&self.rows[*ix]))
                .or_else(|| (0..at).find(|ix| is_diff_file(&self.rows[*ix]))),
            (false, Some(at)) => (0..at)
                .rev()
                .find(|ix| is_diff_file(&self.rows[*ix]))
                .or_else(|| {
                    (at + 1..self.rows.len())
                        .rev()
                        .find(|ix| is_diff_file(&self.rows[*ix]))
                }),
            _ => (0..self.rows.len()).find(|ix| is_diff_file(&self.rows[*ix])),
        }
    }

    /// 跨文件跳差异：打开相邻的差异文件，到位后自动滚到第一处（或最后一处）差异。
    fn jump_next_file(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(index) = self.next_diff_file(forward) else {
            self.status = tr("没有其它有差异的文件了").into();
            cx.notify();
            return;
        };
        let rel = self.rows[index].rel.clone();
        self.jump_after_load = Some(forward);
        self.status = trf(format!(
            "跳到 {} · {rel}",
            if forward {
                tr("下一个")
            } else {
                tr("上一个")
            }
        ))
        .into();
        self.open_diff(index, cx);
    }

    /// 行太长时把行内文字整体左右移动（行号列与中线不动，两栏永远对得上）。
    fn shift_x(&mut self, delta: f32, cx: &mut Context<Self>) {
        let max = self.max_x_shift();
        let next = (self.x_shift + delta).clamp(0.0, max);
        if (next - self.x_shift).abs() > 0.5 {
            self.x_shift = next;
            cx.notify();
        }
    }

    /// 最多能往右看到哪儿：最长行比半栏看得见的部分还宽出的那一点。到头正好露出行尾，
    /// 不会推到一片空白上去。
    fn max_x_shift(&self) -> f32 {
        let Some(FileView::Lines { cols, .. }) = self.file.as_ref() else {
            return 0.0;
        };
        (*cols as f32 * 7.9 - 520.0).max(0.0)
    }

    /// 分段上下文行数换一档：3 → 5 → 10 → 0 → 3。段的边界全变了，展开状态一起清掉。
    fn cycle_context(&mut self, cx: &mut Context<Self>) {
        let at = CONTEXT_CHOICES
            .iter()
            .position(|value| *value == self.context)
            .unwrap_or(0);
        self.context = CONTEXT_CHOICES[(at + 1) % CONTEXT_CHOICES.len()];
        self.open_gaps.clear();
        self.line_focus = 0;
        self.remember_rules();
        cx.notify();
    }

    /// 展开一段折叠掉的相同行（一次一批，默认 200 行），并把「收起」把手滚到视野顶部 ——
    /// 展开前后视线落在同一条窄上，不会因为插入几百行而跳得找不到北。
    fn open_gap(&mut self, start: usize, cx: &mut Context<Self>) {
        if self.open_gaps.insert(start, FOLD_STEP).is_none() {
            if let Some(pos) = self
                .visible_rows()
                .iter()
                .position(|row| matches!(row, SectionRow::Fold { start: at, .. } if *at == start))
            {
                self.line_focus = pos;
                self.line_list
                    .scroll_to_item(self.item_ix(pos), ScrollStrategy::Top);
            }
            cx.notify();
        }
    }

    /// 「继续展开」：这一段再铺一批下去。刚铺出来的第一行顶到视野顶部，
    /// 视线接着上一批往下走，而不是跳回段首。
    fn expand_more(&mut self, start: usize, shown: usize, total: usize, cx: &mut Context<Self>) {
        let next = (shown + FOLD_STEP).min(total);
        if next <= shown {
            return;
        }
        self.open_gaps.insert(start, next);
        // 原来那条「继续展开」所在的位置就是这一批的起点。
        if let Some(pos) = self
            .visible_rows()
            .iter()
            .position(|row| matches!(row, SectionRow::Line(at) if *at == start + shown))
        {
            self.line_focus = pos;
            self.line_list
                .scroll_to_item(self.item_ix(pos), ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// 这一整段一次全铺开（几千行也不分批了，用户明确要全看）。
    fn expand_all_gap(&mut self, start: usize, cx: &mut Context<Self>) {
        self.open_gaps.insert(start, usize::MAX);
        cx.notify();
    }

    /// 把展开过的相同行段收回折叠态，滚到那条「⋯ N 行相同」上。
    fn close_gap(&mut self, start: usize, cx: &mut Context<Self>) {
        if self.open_gaps.remove(&start).is_some() {
            if let Some(pos) = self
                .visible_rows()
                .iter()
                .position(|row| matches!(row, SectionRow::Gap { start: at, .. } if *at == start))
            {
                self.line_focus = pos;
                self.line_list
                    .scroll_to_item(self.item_ix(pos), ScrollStrategy::Top);
            }
            cx.notify();
        }
    }

    /// 收起所有手动展开的折叠段。
    fn close_gaps(&mut self, cx: &mut Context<Self>) {
        if !self.open_gaps.is_empty() {
            self.open_gaps.clear();
            cx.notify();
        }
    }

    /// 折叠条上的那句话：默认「行相同」；「仅相同」筛掉的是差异行，
    /// 再写「相同」就自相矛盾了（UX-47）。
    fn gap_text(&self, start: usize, len: usize) -> String {
        if self.line_filter == LineFilter::Same {
            trf(format!(
                "⋯ 第 {}–{} 行有差异（{len} 行），点击展开",
                start + 1,
                start + len
            ))
        } else {
            trf(format!(
                "⋯ 第 {}–{} 行相同（{len} 行），点击展开",
                start + 1,
                start + len
            ))
        }
    }

    /// 折叠掉的一串相同行：一条窄条，点一下原地展开。带上行号区间，不用点开就知道是哪段。
    fn gap_row(&self, start: usize, len: usize, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(SharedString::from(format!("gap-{start}")))
            .w_full()
            .py_0p5()
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .border_y_1()
            .border_color(rgb(BORDER))
            .bg(rgb(0x181b21))
            .text_xs()
            .text_color(rgb(DIM))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(FIELD_ACTIVE)).text_color(rgb(FG)))
            .child(SharedString::from(self.gap_text(start, len)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| this.open_gap(start, cx)),
            )
            .into_any_element()
    }

    /// 已展开的相同行段的「收起」把手：一条更淡的窄条，点一下这一段又折回去。
    fn fold_row(&self, start: usize, len: usize, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(SharedString::from(format!("fold-{start}")))
            .w_full()
            .py_0p5()
            .flex()
            .items_center()
            .gap_2()
            .pl_2()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(0x15181d))
            .text_xs()
            .text_color(rgb(DIM))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(FIELD_ACTIVE)).text_color(rgb(FG)))
            .child(SharedString::from(
                if self.line_filter == LineFilter::Same {
                    trf(format!(
                        "▴ 收起下面这 {len} 行有差异（第 {}–{} 行）",
                        start + 1,
                        start + len
                    ))
                } else {
                    trf(format!(
                        "▴ 收起下面这 {len} 行相同（第 {}–{} 行）",
                        start + 1,
                        start + len
                    ))
                },
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| this.close_gap(start, cx)),
            )
            .into_any_element()
    }

    /// 大段分批展开时压在末尾的那一行：还有多少行没铺、点一下再铺一批、右端可一次全铺。
    fn more_row(
        &self,
        start: usize,
        shown: usize,
        total: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let left = total.saturating_sub(shown);
        div()
            .id(SharedString::from(format!("more-{start}-{shown}")))
            .w_full()
            .py_0p5()
            .flex()
            .items_center()
            .justify_center()
            .gap_3()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(0x1a1e25))
            .text_xs()
            .text_color(rgb(DIM))
            .child(
                div()
                    .id(SharedString::from(format!("more-next-{start}-{shown}")))
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded_md()
                    .px_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)).text_color(rgb(FG)))
                    .child(SharedString::from(trf(format!(
                        "▾ 再展开 {} 行（还剩 {left} 行）",
                        FOLD_STEP.min(left)
                    ))))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.expand_more(start, shown, total, cx)
                        }),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("more-all-{start}-{shown}")))
                    .rounded_md()
                    .px_2()
                    .cursor_pointer()
                    .text_color(rgb(0x6f8fb5))
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)).text_color(rgb(ACCENT)))
                    .child(SharedString::from(tr("这一段全部展开")))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.expand_all_gap(start, cx)
                        }),
                    ),
            )
            .into_any_element()
    }

    /// 整份文件复制到对侧（文件工具栏的「整文件左右复制」）。
    // ====================================================================
    // ==== 8 文件操作 · 右键菜单 · 会话面板 · 行编辑 · 键盘 ====
    // ====================================================================
    fn copy_whole(&mut self, to_right: bool, cx: &mut Context<Self>) {
        // 「两个文件直接比」：整份复制就是把这个文件写到另一个路径上。
        if self.pair {
            let left = PathBuf::from(self.left_path.trim());
            let right = PathBuf::from(self.right_path.trim());
            let (from, to) = if to_right {
                (left, right)
            } else {
                (right, left)
            };
            let label = if to_right {
                tr("复制到右侧")
            } else {
                tr("复制到左侧")
            };
            // 目标已存在就走统一事务：先备份、进撤销栈、原子写。
            // 目标还不存在时保留 fs::copy（新建出来的文件没有「旧内容」可救）。
            let written = if to.exists() {
                std::fs::read(&from)
                    .map_err(|err| trf(format!("读不了 {}：{err}", from.display())))
                    .and_then(|bytes| {
                        apply::commit(&mut self.ops, &to, bytes, label.as_str()).map(|_| ())
                    })
            } else {
                std::fs::copy(&from, &to)
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            };
            return match written {
                Ok(()) => {
                    let done = trf(format!("{label}：{}（Ctrl+Z 可撤销）", to.display()));
                    self.overrides.clear();
                    self.pending_note = Some(done.into());
                    self.open_files(
                        PathBuf::from(self.left_path.trim()),
                        PathBuf::from(self.right_path.trim()),
                        cx,
                    );
                }
                Err(err) => {
                    self.status = trf(format!("复制失败：{err}")).into();
                    cx.notify();
                }
            };
        }
        let Some(rel) = self.selected.clone() else {
            return;
        };
        let from = self.base(if to_right { Side::Left } else { Side::Right });
        let to = self.base(if to_right { Side::Right } else { Side::Left });
        let (Some(from), Some(to)) = (from, to) else {
            self.status = tr("还没有扫描结果").into();
            cx.notify();
            return;
        };
        let label = if to_right {
            tr("复制到右侧")
        } else {
            tr("复制到左侧")
        };
        let to_archive = archive_ops::is_archive(&to);
        if to_archive || archive_ops::is_archive(&from) {
            match archive_ops::read_any_entry(&from, &rel) {
                Ok(bytes) => {
                    if to_archive {
                        self.start_jobs(
                            vec![Job::WriteMember {
                                target: to,
                                rel: rel.clone(),
                                bytes,
                            }],
                            label.to_string(),
                            Some(rel),
                            cx,
                        );
                    } else {
                        let path = to.join(&rel);
                        if let Some(parent) = path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        // 归档成员 → 本地：目标已存在时必须走事务（备份 + 撤销 + 原子写）。
                        let written = if path.exists() {
                            apply::commit(&mut self.ops, &path, bytes, label.as_str()).map(|_| ())
                        } else {
                            std::fs::write(&path, bytes).map_err(|err| err.to_string())
                        };
                        match written {
                            Ok(()) => {
                                self.status = format!("{label}：{}", path.display()).into();
                                self.preselect = Some(rel);
                                self.start_scan(cx);
                            }
                            Err(err) => {
                                self.status = trf(format!("复制失败：{err}")).into();
                                cx.notify();
                            }
                        }
                    }
                }
                Err(err) => {
                    self.status = trf(format!("复制失败：{err}")).into();
                    cx.notify();
                }
            }
            return;
        }
        match self.ops.copy(&from, &to, &rel, &label) {
            Ok(message) => {
                self.status = message.into();
                self.preselect = Some(rel);
                self.start_scan(cx);
            }
            Err(err) => {
                self.status = trf(format!("复制失败：{err}")).into();
                cx.notify();
            }
        }
    }

    /// 重新读取当前文件（外部改动后手动刷新）。
    fn refresh_file(&mut self, cx: &mut Context<Self>) {
        // 重新读盘之后，旧的差异位置就不可信了，确认条与待跳位置一起作废。
        self.sync_pending = None;
        self.jump_after_load = None;
        self.jump_after_load_line = None;
        if self.pair {
            let left = PathBuf::from(self.left_path.trim());
            let right = PathBuf::from(self.right_path.trim());
            self.open_files(left, right, cx);
            return;
        }
        if let Some(index) = self.cursor_index() {
            self.open_diff(index, cx);
        }
    }

    /// 文件视图的工具栏：行过滤、行号、着色、跳差异、整文件复制、刷新。
    /// 十六进制视图换一段行（翻页 / 跳到下一处差异）。
    fn seek_hex(&mut self, start: usize, cx: &mut Context<Self>) {
        let Some(FileView::Hex(hex)) = self.file.as_ref() else {
            return;
        };
        // 数据源可能是磁盘文件，也可能是归档里读出来的字节，统一交给它自己取。
        let source = hex.source.clone();
        self.hex_start = start;

        let token = self.token;
        let task = cx
            .background_executor()
            .spawn(async move { (source.rows(start, fileview::HEX_PAGE), source.summary()) });

        cx.spawn(async move |this, cx| {
            let (rows, summary) = task.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                if let Some(FileView::Hex(hex)) = this.file.as_mut() {
                    hex.rows = rows;
                    hex.start = start;
                    hex.summary = summary;
                    this.status = this
                        .file
                        .as_ref()
                        .map(|view| trf(view.summary()))
                        .unwrap_or_default()
                        .into();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// 跳到当前位置之后的下一处二进制差异。
    fn jump_next_diff(&mut self, cx: &mut Context<Self>) {
        let Some(FileView::Hex(hex)) = self.file.as_ref() else {
            return;
        };
        let source = hex.source.clone();
        let from = self.hex_start + 1;
        let task = cx
            .background_executor()
            .spawn(async move { source.next_diff(from) });
        cx.spawn(async move |this, cx| {
            let found = task.await;
            this.update(cx, |this, cx| match found {
                Some(row) => this.seek_hex(row, cx),
                None => {
                    this.status = tr("这一侧后面没有更多差异了").into();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// 当前选中的行（目录行、文件行都算）。
    fn selected_row(&self) -> Option<TreeRow> {
        let rel = self.selected.as_ref()?;
        self.rows.iter().find(|row| &row.rel == rel).cloned()
    }

    /// 写操作落在哪一侧：优先点在的那一栏，那一侧不存在就换另一侧。
    fn write_side(&self, rel: &str) -> Option<Side> {
        let preferred = self.selected_side.unwrap_or(Side::Left);
        let other = match preferred {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let has = |side: Side| {
            self.base(side)
                .is_some_and(|base| self.side_has(&base, rel))
        };
        if has(preferred) {
            Some(preferred)
        } else if has(other) {
            Some(other)
        } else {
            self.base(preferred).map(|_| preferred)
        }
    }

    /// Ctrl+Shift+N / 操作条「新建」：在选中目录（或它的父目录）下建一个文件夹。
    /// `side` 为 `None` 时用当前选中侧；右键菜单会明确指定点的那一侧。
    fn open_new_folder(&mut self, side: Option<Side>, cx: &mut Context<Self>) {
        if let Some(side) = side {
            self.focus_on(side);
        }
        let parent = match self.selected.clone() {
            Some(rel) => {
                let is_dir = self.rows.iter().any(|row| row.rel == rel && row.is_dir);
                if is_dir {
                    rel
                } else {
                    parent_of_dir(&rel).unwrap_or_default()
                }
            }
            None => String::new(),
        };
        self.menu = None;
        self.prompt = Some(Prompt {
            kind: PromptKind::NewFolder { parent },
            text: String::new(),
        });
        self.status = tr("输入新文件夹名称，回车确定，Esc 取消").into();
        cx.notify();
    }

    /// F2 / 操作条「重命名」：给选中行改名，只改它所在的那一侧。
    /// `side` 明确给定时就只改那一侧，不再「这一侧没有就换另一侧」。
    fn open_rename(&mut self, side: Option<Side>, cx: &mut Context<Self>) {
        if let Some(side) = side {
            self.focus_on(side);
        }
        let Some(rel) = self.selected.clone() else {
            self.status = tr("先选中一行再重命名").into();
            cx.notify();
            return;
        };
        let Some(side) = side.or_else(|| self.write_side(&rel)) else {
            self.status = tr("还没有比较目录").into();
            cx.notify();
            return;
        };
        let name = rel
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(rel.as_str())
            .to_string();
        self.menu = None;
        self.prompt = Some(Prompt {
            kind: PromptKind::Rename { rel, side },
            text: name,
        });
        self.status = tr("改名后回车确定，Esc 取消").into();
        cx.notify();
    }

    /// 回收站删除：只删 `side` 这一侧（右键点的是哪边就删哪边），不进撤销栈，
    /// 资源管理器里可以还原；归档成员没有回收站，直接删（可撤销）。
    fn recycle_rows(&mut self, rels: &[String], side: Side, cx: &mut Context<Self>) {
        let mut done = 0usize;
        let mut errors = Vec::new();
        let mut jobs = Vec::new();
        let mut dropped: Vec<String> = Vec::new();
        let where_ = if side == Side::Left {
            tr("左侧")
        } else {
            tr("右侧")
        };
        for rel in rels {
            let Some(base) = self.base(side) else {
                errors.push(trf(format!("{where_}还没有目录")));
                continue;
            };
            if !self.side_has(&base, rel) {
                errors.push(trf(format!("{where_}没有 {rel}")));
                continue;
            }
            if archive_ops::is_archive(&base) {
                jobs.push(Job::Remove {
                    target: base,
                    rels: vec![rel.clone()],
                });
                continue;
            }
            match self.ops.recycle(&base, rel) {
                Ok(_) => {
                    done += 1;
                    dropped.push(rel.clone());
                }
                Err(err) => errors.push(format!("{rel}：{err}")),
            }
        }
        if !jobs.is_empty() {
            // 归档成员删掉后没有回收站，但能 Ctrl+Z。
            let keep = rels.first().cloned();
            self.start_jobs(jobs, trf(format!("删除归档内 {} 项", rels.len())), keep, cx);
            return;
        }
        if errors.is_empty() {
            self.status = trf(format!("已把 {done} 项移入回收站")).into();
        } else {
            self.status = trf(format!("回收站：完成 {done} 项；{}", errors.join("；"))).into();
        }
        self.multi.clear();
        self.multi_anchor = None;
        let is_left = side == Side::Left;
        if let Some(session) = self.session.as_mut() {
            for rel in &dropped {
                session.drop_side(is_left, rel);
            }
        }
        self.rebuild_rows();
        cx.notify();
    }

    /// 给当前标签页改名（UX-40）：标签、会话列表、落盘的会话条目一起改。
    ///
    /// 名字是「这一对路径的会话」的属性，所以改名顺手更新同一对路径的会话条目；
    /// 留空就回到默认的「左名 - 右名」。
    fn rename_tab(&mut self, name: String, cx: &mut Context<Self>) {
        self.tab_name = name.trim().to_string();
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.name = self.tab_name.clone();
        }
        let (left, right) = (
            self.left_path.trim().to_string(),
            self.right_path.trim().to_string(),
        );
        // 同一对路径的会话条目一起改名：主页列表和标签页显示的永远是同一个名字。
        let ids: Vec<String> = self
            .saved
            .sessions
            .iter()
            .filter(|item| item.left == left && item.right == right)
            .map(|item| item.id.clone())
            .collect();
        for id in &ids {
            self.saved.rename_session(id, &self.tab_name);
        }
        self.saved.sort_sessions();
        self.status = if self.tab_name.is_empty() {
            tr("会话名已恢复默认（左名 - 右名）").into()
        } else {
            trf(format!("会话名改成「{}」", self.tab_name)).into()
        };
        self.persist();
        cx.notify();
    }

    /// 输入弹窗回车：真的去建目录或改名；归档侧变成作业。
    fn commit_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        if let PromptKind::CellEdit { pos, col, side } = &prompt.kind {
            // 单元格改写不 trim：首尾空格本身就是内容。
            let (pos, col, side, value) = (*pos, *col, *side, prompt.text.clone());
            self.commit_cell_edit(pos, col, side, value, cx);
            return;
        }
        let text = prompt.text.trim().to_string();
        if text.is_empty() {
            // 会话名清空就是回到默认的「左名 - 右名」，不算错。
            if matches!(prompt.kind, PromptKind::TabName) {
                self.rename_tab(String::new(), cx);
                return;
            }
            self.status = tr("名称不能为空").into();
            self.prompt = Some(prompt);
            cx.notify();
            return;
        }
        let outcome: Result<(String, Option<String>), String> = match prompt.kind {
            // 单元格改写上面已经处理完，走不到这里。
            PromptKind::CellEdit { .. } => return,
            PromptKind::TabName => {
                self.rename_tab(text, cx);
                return;
            }
            PromptKind::NewFolder { parent } => {
                let side = self.selected_side.unwrap_or(Side::Left);
                let base = self
                    .base(side)
                    .or_else(|| self.base(Side::Left))
                    .or_else(|| self.base(Side::Right));
                match base {
                    Some(base) if archive_ops::is_archive(&base) => {
                        archive_ops::child_rel(&parent, &text).and_then(|new_rel| {
                            if !parent.is_empty()
                                && !archive_ops::tree_is_dir(&base, &parent).unwrap_or(false)
                            {
                                return Err(trf(format!("{parent} 不是目录")));
                            }
                            if archive_ops::tree_exists(&base, &new_rel)? {
                                return Err(trf(format!("{new_rel} 已经存在")));
                            }
                            self.start_jobs(
                                vec![Job::Mkdir {
                                    target: base.clone(),
                                    rel: new_rel.clone(),
                                }],
                                tr("新建文件夹").to_string(),
                                Some(new_rel.clone()),
                                cx,
                            );
                            Ok((trf(format!("正在新建 {new_rel} …")), Some(new_rel)))
                        })
                    }
                    Some(base) => self.ops.create_dir(&base, &parent, &text).map(|message| {
                        let rel = if parent.is_empty() {
                            text.clone()
                        } else {
                            format!("{parent}\\{text}")
                        };
                        (message, Some(rel))
                    }),
                    None => Err(tr("还没有比较目录").to_string()),
                }
            }
            PromptKind::Rename { rel, side } => self
                .base(side)
                .ok_or_else(|| tr("还没有比较目录").to_string())
                .and_then(|base| {
                    if archive_ops::is_archive(&base) {
                        let new_rel = archive_ops::renamed_rel(&rel, &text)?;
                        if archive_ops::tree_exists(&base, &new_rel)? {
                            return Err(trf(format!("{new_rel} 已经存在")));
                        }
                        self.start_jobs(
                            vec![Job::Rename {
                                target: base.clone(),
                                from: rel.clone(),
                                to: new_rel.clone(),
                            }],
                            tr("重命名").to_string(),
                            Some(new_rel.clone()),
                            cx,
                        );
                        return Ok((
                            trf(format!("正在重命名 {rel} → {new_rel} …")),
                            Some(new_rel),
                        ));
                    }
                    self.ops.rename(&base, &rel, &text).map(|message| {
                        let parent = parent_of_dir(&rel);
                        let renamed = match parent {
                            Some(parent) => format!("{parent}\\{text}"),
                            None => text.clone(),
                        };
                        (message, Some(renamed))
                    })
                }),
        };
        match outcome {
            Ok((message, rel)) => {
                self.status = message.into();
                if self.archive_run.is_none() && self.archive_queue.is_empty() {
                    self.preselect = rel;
                    self.start_scan(cx);
                }
            }
            Err(err) => {
                self.status = trf(format!("操作失败：{err}")).into();
                cx.notify();
            }
        }
    }

    /// 键位速查（F1）：一张表，左边是「干什么」，右边是「按什么」。
    ///
    /// 不做成按钮塞进工具栏（那行早就满了），只留 F1 这一个口子；工具栏上那个 `?`
    /// 只是给不知道 F1 的人一条路。
    fn help_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let groups: [(&str, &[(&str, &str)]); 5] = [
            (
                trs("找差异"),
                &[
                    (
                        trs("下一处 / 上一处差异"),
                        trs("F7 / Shift+F7（或 Ctrl+N / Ctrl+P）"),
                    ),
                    (trs("下一个 / 上一个书签"), "F8 / Shift+F8"),
                    (trs("给当前行挂 / 摘书签"), "Ctrl+F2"),
                    (trs("下一个 / 上一个查找命中"), "F3 / Shift+F3"),
                    (
                        trs("差异列表（点一行跳过去）"),
                        trs("Ctrl+Shift+L（或点状态栏的「已处理 x/N」）"),
                    ),
                    (
                        trs("下一对 / 上一对差异文件"),
                        trs("Alt+↓ / Alt+↑（在目录里找下一个有差异的文件）"),
                    ),
                    (
                        trs("文本：选多行进选区 / 全选 / 取消"),
                        trs("Shift+↑↓（或 Shift+点）/ Ctrl+A / Esc"),
                    ),
                ],
            ),
            (
                trs("写回与编辑"),
                &[
                    (trs("当前这处写到右侧 / 左侧"), "Ctrl+R / Ctrl+L"),
                    (
                        trs("只写选区盖住的那几段"),
                        trs("先 Shift+↑↓ 选好，再 Ctrl+R / Ctrl+L（一次落盘、一步撤销）"),
                    ),
                    (
                        trs("使两侧相同（先确认再写）"),
                        trs("Ctrl+Shift+R/L（或 Ctrl+Alt+R/L）；表格里 CSV 按行、xlsx 按格"),
                    ),
                    (trs("手动对齐一对行"), "Ctrl+M"),
                    (
                        trs("编辑这一行 / 保存"),
                        trs("Enter（或右键「编辑」）/ Ctrl+S"),
                    ),
                    (
                        trs("行编辑：下方插一行 / 删掉这一行"),
                        "Ctrl+Enter / Ctrl+Shift+K",
                    ),
                    (
                        trs("撤销 / 重做"),
                        trs("Ctrl+Z / Ctrl+Shift+Z（或 Ctrl+Y）"),
                    ),
                ],
            ),
            (
                trs("查找与视图"),
                &[
                    (trs("查找 / 替换"), trs("Ctrl+F / Ctrl+H（Esc 收起）")),
                    (trs("文本：移行 / 翻页 / 到头"), "↑↓ / PgUp PgDn / Home End"),
                    (
                        trs("换焦点侧（决定 F2 编辑哪一栏）"),
                        trs("Alt+← / Alt+→；F2 编辑焦点侧这一行"),
                    ),
                    (trs("表格：网格 / 文本视图互换"), "Ctrl+G"),
                    (trs("结构视图（JSON / HTML / Word）：只看差异"), "Ctrl+D"),
                    (trs("结构视图：按层折叠（1 → 2 → 3 → 全部）"), "Ctrl+E"),
                    (trs("网格：整块横向滚动"), "Ctrl+← / Ctrl+→"),
                    (trs("网格：改这一格（CSV / TSV）"), trs("双击 / F2")),
                    (
                        trs("工作簿：上一张 / 下一张工作表"),
                        trs("Ctrl+PgUp / Ctrl+PgDn（或点顶上标签）"),
                    ),
                    (
                        trs("重新扫描这一对"),
                        trs("F5（切标签不会重扫，沿用上次结果）"),
                    ),
                    (trs("左右对调"), "Ctrl+U"),
                    (trs("关掉弹层 / 取消确认"), "Esc"),
                    (trs("键位速查"), "F1"),
                ],
            ),
            (
                trs("目录与标签"),
                &[
                    (
                        trs("选上一行 / 下一行"),
                        trs("↑ / ↓（Shift 连选，Ctrl+A 全选）"),
                    ),
                    (trs("和选中的那一行开新比较"), trs("空格（Compare to）")),
                    (trs("打开 / 展开这一行"), "Enter"),
                    (trs("重命名 / 新建文件夹"), "F2 / Ctrl+Shift+N"),
                    (
                        trs("路径框：改完比较 / 放弃"),
                        trs("Enter / Esc（Tab 换到另一侧）"),
                    ),
                    (
                        trs("拖文件或文件夹进来"),
                        trs("落左半栏进左侧、落右半栏进右侧"),
                    ),
                ],
            ),
            (
                trs("鼠标"),
                &[
                    (trs("这一段写到右 / 左"), trs("差异段首行行首的 → / ←")),
                    (
                        trs("把多出来的那一行删掉"),
                        trs("只有一侧有内容时，空着那侧行首的 → / ←（等于删对面这行）"),
                    ),
                    (trs("打开文件比较 / 展开目录"), trs("双击目录里的行")),
                    (
                        trs("排除 / 复制路径 / 在本侧改名…"),
                        trs("行上右键（只作用于点的那一侧）"),
                    ),
                    (
                        trs("表格网格：选格 / 框选"),
                        trs("单击 / Shift+单击，Ctrl+C 复制成 TSV"),
                    ),
                    (
                        trs("表格网格：调列宽 / 横滚"),
                        trs("拖表头列边界 / 底边滚动条、Shift+滚轮"),
                    ),
                ],
            ),
        ];

        let mut panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .w(px(760.0))
            .max_w_full()
            .max_h_full()
            .p_4()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().text_color(rgb(FG)).child(tr("键位速查")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(tr("Esc 或再按一次 F1 关闭")),
                    ),
            );
        for (title, rows) in groups.iter() {
            let mut block = div().flex().flex_col().gap_1().child(
                div()
                    .text_xs()
                    .text_color(rgb(ACCENT))
                    .child(SharedString::from(*title)),
            );
            for (what, how) in rows.iter() {
                block = block.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(rgb(FG))
                                .child(SharedString::from(*what)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1()
                                .rounded_sm()
                                .bg(rgb(FIELD))
                                .text_xs()
                                .text_color(rgb(FG))
                                .child(SharedString::from(*how)),
                        ),
                );
            }
            panel = panel.child(block);
        }

        div()
            .id("help-overlay")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.5))
            .flex()
            .items_center()
            .justify_center()
            .child(panel)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.help_open = false;
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// 输入弹窗本体：居中一个小面板，一个输入框加两个按钮。
    fn prompt_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(prompt) = self.prompt.as_ref() else {
            return div().into_any_element();
        };
        let title = match &prompt.kind {
            PromptKind::NewFolder { parent } => {
                if parent.is_empty() {
                    SharedString::from(tr("新建文件夹（在根目录）"))
                } else {
                    SharedString::from(trf(format!("新建文件夹（在 {parent} 下）")))
                }
            }
            PromptKind::Rename { rel, .. } => SharedString::from(trf(format!("重命名 {rel}"))),
            PromptKind::TabName => SharedString::from(tr("会话名")),
            PromptKind::CellEdit { pos, col, side } => {
                let name = match side {
                    Side::Left => tr("左"),
                    Side::Right => tr("右"),
                };
                SharedString::from(trf(format!(
                    "改 {name}侧 {}{}",
                    table_col_letter(*col),
                    self.grid_row_no(*pos)
                )))
            }
        };
        let hint: &str = match &prompt.kind {
            PromptKind::CellEdit { .. } => trs("回车写入并重新比较 · Esc 取消 · 空内容＝清空格子"),
            PromptKind::TabName => trs("回车确定 · Esc 取消 · 留空＝回到默认的「左名 - 右名」"),
            _ => trs("回车确定 · Esc 取消 · 名称不能带 \\ / : * ? \" < > |"),
        };
        let text = SharedString::from(prompt.text.clone());

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.45))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w(px(420.0))
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .child(div().text_sm().text_color(rgb(FG)).child(title))
                    .child(
                        div()
                            .id("prompt-input")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(ACCENT))
                            .bg(rgb(FIELD))
                            .text_sm()
                            .text_color(rgb(FG))
                            .child(text),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().text_xs().text_color(rgb(DIM)).child(hint))
                            .child(
                                div()
                                    .id("prompt-cancel")
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .text_xs()
                                    .text_color(rgb(DIM))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                                    .child(tr("取消"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.prompt = None;
                                            this.status = tr("已取消").into();
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("prompt-ok")
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(rgb(ACCENT))
                                    .text_xs()
                                    .text_color(rgb(0x101216))
                                    .cursor_pointer()
                                    .hover(|style| style.opacity(0.9))
                                    .child(tr("确定"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.commit_prompt(cx)
                                        }),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 把「活动侧」换到 `side`（UX-62）：当前这套选择先存进 `other_sel`，再把对方那套取出来。
    ///
    /// 两边各一套选择就靠这一次互换：所有既有的 `selected` / `multi` / `multi_anchor`
    /// 都仍然只表示「活动侧」，不用逐处改；换侧时两套整体对调，互不覆盖。
    fn focus_on(&mut self, side: Side) {
        if self.selected_side == Some(side) {
            return;
        }
        if self.selected_side.is_none() {
            // 还没认过活动侧：手上这套就是这一侧的，不涉及互换。
            self.selected_side = Some(side);
            self.multi_side = if self.multi.is_empty() {
                None
            } else {
                Some(side)
            };
            return;
        }
        let now = SideSel {
            cursor: self.selected.take(),
            multi: std::mem::take(&mut self.multi),
            anchor: self.multi_anchor.take(),
        };
        let mut next = std::mem::replace(&mut self.other_sel, now);
        self.selected = next.cursor.take();
        self.multi = std::mem::take(&mut next.multi);
        self.multi_anchor = next.anchor.take();
        self.selected_side = Some(side);
        self.multi_side = if self.multi.is_empty() {
            None
        } else {
            Some(side)
        };
    }

    /// 某一侧现在的光标行（不管它是活动侧还是挂起的那一侧）。
    fn cursor_on(&self, side: Side) -> Option<&str> {
        if self.selected_side == Some(side) {
            self.selected.as_deref()
        } else {
            self.other_sel.cursor.as_deref()
        }
    }

    /// 某一侧现在的多选集合。
    fn multi_on(&self, side: Side) -> &[String] {
        if self.selected_side == Some(side) {
            &self.multi
        } else {
            &self.other_sel.multi
        }
    }

    /// 这一行在这一侧算「选中」还是「多选里的一员」（画哪一栏的底色）。
    fn hot_of(&self, row: &str, side: Side) -> CellHot {
        if self.cursor_on(side) == Some(row) {
            CellHot::Selected
        } else if self.multi_on(side).iter().any(|one| one == row) {
            CellHot::Marked
        } else {
            CellHot::None
        }
    }

    /// 两侧一共选了多少项（状态行用）。
    fn picked_counts(&self) -> (usize, usize) {
        let pick = |side: Side| {
            let multi = self.multi_on(side);
            if multi.len() > 1 {
                multi.len()
            } else if self.cursor_on(side).is_some() {
                1
            } else {
                0
            }
        };
        (pick(Side::Left), pick(Side::Right))
    }

    /// 清掉两侧的选择。
    fn clear_selection(&mut self) {
        self.selected = None;
        self.selected_side = None;
        self.multi.clear();
        self.multi_side = None;
        self.multi_anchor = None;
        self.other_sel = SideSel::default();
    }

    /// 批量操作的目标：多选优先，否则就是当前这一行。
    fn batch_rels(&self) -> Vec<String> {
        if self.multi.len() > 1 {
            // 父目录和它里面的行同时选中时只保留父目录，免得同一条路径搬两遍。
            self.multi
                .iter()
                .filter(|rel| {
                    !self.multi.iter().any(|other| {
                        other.as_str() != rel.as_str() && rel.starts_with(&format!("{other}\\"))
                    })
                })
                .cloned()
                .collect()
        } else {
            self.selected.iter().cloned().collect()
        }
    }

    /// 多选时的批量复制 / 移动 / 删除：归档侧合成一件作业（一次重写），磁盘侧逐条做。
    fn run_batch(&mut self, action: Action, rels: &[String], cx: &mut Context<Self>) {
        let Some(left_base) = self.base(Side::Left) else {
            return;
        };
        let Some(right_base) = self.base(Side::Right) else {
            return;
        };
        let keep = rels.first().cloned();
        let name = match action {
            Action::CopyToRight | Action::CopyToLeft => tr("复制"),
            Action::MoveToRight | Action::MoveToLeft => tr("移动"),
            _ => tr("删除"),
        };
        let mut jobs: Vec<Job> = Vec::new();
        let mut disk: Option<DiskPlan> = None;
        let mut errors: Vec<String> = Vec::new();
        let mut done = 0usize;
        match action {
            Action::CopyToRight | Action::CopyToLeft | Action::MoveToRight | Action::MoveToLeft => {
                let (from, to) = if matches!(action, Action::CopyToRight | Action::MoveToRight) {
                    (Side::Left, Side::Right)
                } else {
                    (Side::Right, Side::Left)
                };
                let move_it = matches!(action, Action::MoveToRight | Action::MoveToLeft);
                let (mut planned, plan, mut plan_errors) =
                    self.transfer_plan(from, to, rels, move_it);
                jobs.append(&mut planned);
                disk = plan;
                errors.append(&mut plan_errors);
                if jobs.is_empty() && disk.is_none() && errors.is_empty() {
                    done = rels.len();
                }
            }
            Action::Delete => {
                // 批量删除也只动选中那一侧（r36）。
                let side = self.selected_side.unwrap_or(Side::Left);
                let where_ = if side == Side::Left {
                    tr("左侧")
                } else {
                    tr("右侧")
                };
                let base = if side == Side::Left {
                    left_base.clone()
                } else {
                    right_base.clone()
                };
                let archive = archive_ops::is_archive(&base);
                let mut hits = Vec::new();
                for rel in rels {
                    if self.side_has(&base, rel) {
                        hits.push(rel.clone());
                    } else {
                        errors.push(trf(format!("{where_}没有 {rel}")));
                    }
                }
                if !hits.is_empty() {
                    if archive {
                        jobs.push(Job::Remove {
                            target: base,
                            rels: hits,
                        });
                    } else {
                        // 目录侧删除也排成一批（R2-4）：几百项时能暂停、能取消。
                        let preselect = hits.first().cloned();
                        disk = Some(DiskPlan::new(
                            DiskKind::Delete,
                            base,
                            None,
                            hits,
                            trs("删除"),
                            preselect,
                            Vec::new(),
                        ));
                    }
                }
            }
            Action::Preview => {}
        }
        self.multi.clear();
        self.multi_anchor = None;
        if let Some(plan) = disk {
            self.start_disk_plan(plan, cx);
            return;
        }
        if !jobs.is_empty() {
            self.start_jobs(jobs, trf(format!("批量{name} {} 项", rels.len())), keep, cx);
            return;
        }
        self.preselect = keep;
        self.status = if errors.is_empty() {
            trf(format!("批量{name}完成 {done} 项（Ctrl+Z 逐条撤销）")).into()
        } else {
            trf(format!(
                "批量{name}完成 {done} 项，失败 {} 项：{}",
                errors.len(),
                errors.join("；")
            ))
            .into()
        };
        self.rebuild_rows();
        cx.notify();
    }

    /// 复制 / 移动一行的统一入口：归档侧排作业，纯目录走老路。
    fn transfer(
        &mut self,
        from: Side,
        to: Side,
        rels: Vec<String>,
        move_it: bool,
        cx: &mut Context<Self>,
    ) {
        let keep = rels.first().cloned().or_else(|| self.selected.clone());
        let name = if move_it { tr("移动") } else { tr("复制") };
        let (mut jobs, disk, errors) = self.transfer_plan(from, to, &rels, move_it);
        if !errors.is_empty() {
            self.status = trf(format!("{name}失败：{}", errors.join("；"))).into();
            cx.notify();
            return;
        }
        if let Some(plan) = disk {
            self.multi.clear();
            self.multi_anchor = None;
            self.start_disk_plan(plan, cx);
            return;
        }
        if jobs.is_empty() {
            self.preselect = keep;
            self.status = trf(format!("{name}完成 {} 项（Ctrl+Z 逐条撤销）", rels.len())).into();
            self.rebuild_rows();
            cx.notify();
            return;
        }
        self.multi.clear();
        self.multi_anchor = None;
        let label = trf(format!("{name}到归档"));
        self.start_jobs(std::mem::take(&mut jobs), label, keep, cx);
    }

    fn run_op(&mut self, action: Action, cx: &mut Context<Self>) {
        // 多选时三件写操作走批量通道。
        if matches!(
            action,
            Action::CopyToRight
                | Action::CopyToLeft
                | Action::MoveToRight
                | Action::MoveToLeft
                | Action::Delete
        ) {
            let rels = self.batch_rels();
            if rels.len() > 1 {
                return self.run_batch(action, &rels, cx);
            }
        }
        let Some(row) = self.selected_row() else {
            self.status = tr("先选中一行").into();
            cx.notify();
            return;
        };
        let rel = row.rel.clone();
        let Some(left_base) = self.session.as_ref().map(|s| PathBuf::from(&s.left_label)) else {
            return;
        };
        let right_base = self
            .session
            .as_ref()
            .map(|s| PathBuf::from(&s.right_label))
            .unwrap_or_default();

        let outcome: Result<String, String> = match action {
            Action::CopyToRight => {
                return self.transfer(Side::Left, Side::Right, vec![rel], false, cx);
            }
            Action::CopyToLeft => {
                return self.transfer(Side::Right, Side::Left, vec![rel], false, cx);
            }
            Action::MoveToRight => {
                return self.transfer(Side::Left, Side::Right, vec![rel], true, cx);
            }
            Action::MoveToLeft => {
                return self.transfer(Side::Right, Side::Left, vec![rel], true, cx);
            }
            Action::Delete => {
                // 只删「选中那一侧」（r36）：点左半栏删左边、点右半栏删右边，
                // 不再两边一起删；要换侧按空格。
                let side = self.selected_side.unwrap_or(Side::Left);
                let base = if side == Side::Left {
                    left_base.clone()
                } else {
                    right_base.clone()
                };
                let where_ = if side == Side::Left {
                    tr("左侧")
                } else {
                    tr("右侧")
                };
                if base.as_os_str().is_empty() || !self.side_has(&base, &rel) {
                    Err(trf(format!("{where_}没有 {rel}")))
                } else if archive_ops::is_archive(&base) {
                    self.multi.clear();
                    self.multi_anchor = None;
                    self.start_jobs(
                        vec![Job::Remove {
                            target: base,
                            rels: vec![rel.clone()],
                        }],
                        tr("删除").to_string(),
                        Some(rel.clone()),
                        cx,
                    );
                    return;
                } else {
                    // 目录侧删除也走搬运队列（R2-4）：队列里有进度、可暂停、可取消。
                    self.multi.clear();
                    self.multi_anchor = None;
                    self.start_disk_plan(
                        DiskPlan::new(
                            DiskKind::Delete,
                            base,
                            None,
                            vec![rel.clone()],
                            trs("删除"),
                            Some(rel.clone()),
                            Vec::new(),
                        ),
                        cx,
                    );
                    return;
                }
            }
            Action::Preview => {
                // 预览看的就是「你点的那一侧」：那一侧没有才退回另一侧。
                let left_has = left_base.join(&rel).exists();
                let right_has = right_base.join(&rel).exists();
                let want_left = !matches!(self.selected_side, Some(Side::Right));
                let base = if want_left && left_has {
                    left_base.clone()
                } else if !want_left && right_has {
                    right_base.clone()
                } else if left_has {
                    left_base.clone()
                } else {
                    right_base.clone()
                };
                let rel_for_task = rel.clone();
                let task = cx.background_executor().spawn(async move {
                    fc_core::preview::preview(&base, &rel_for_task, 128 * 1024)
                        .map_err(|err| err.to_string())
                });
                let token = self.token;
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    this.update(cx, |this, cx| {
                        if this.token != token {
                            return;
                        }
                        match result {
                            Ok(preview) => {
                                this.status = trf(format!("预览 {rel}")).into();
                                this.preview = Some(Box::new(preview));
                            }
                            Err(err) => this.status = trf(format!("预览失败：{err}")).into(),
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
                return;
            }
        };

        match outcome {
            Ok(message) => {
                self.status = message.into();
                self.multi.clear();
                self.multi_anchor = None;
                self.preselect = Some(rel);
                self.start_scan(cx);
            }
            Err(err) => {
                self.status = trf(format!("操作失败：{err}")).into();
                cx.notify();
            }
        }
    }

    /// 撤销 / 重做作用在**哪一侧**：正在编辑的那一行 → 点过 / 选中的那半栏 →
    /// 只有一侧有未保存改动时就是那一侧 → 兜底左侧。
    ///
    /// 两侧各有各的编辑，Ctrl+Z 不该把对面刚改的内容一起收回去（用户为这个提过）。
    fn edit_side(&self) -> Side {
        let preferred = self
            .line_edit
            .as_ref()
            .map(|edit| edit.side)
            .or(self.selected_side)
            .or(self.focus_side)
            .unwrap_or(Side::Left);
        let other = match preferred {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        match (self.side_dirty(preferred), self.side_dirty(other)) {
            (true, false) => preferred,
            (false, true) => other,
            _ => preferred,
        }
    }

    /// 撤销 / 重做要作用的那一侧：优先用户当前这一侧；这一侧没有可退的步骤，
    /// 就落到另一侧（`edit_side` 会跟着「哪侧还脏」跑，刚撤完一侧就换边了）。
    fn step_side(&self, prefer: Side, stacked: [bool; 2]) -> Option<Side> {
        let slot = side_slot(prefer);
        let pick = if stacked[slot] {
            slot
        } else if stacked[1 - slot] {
            1 - slot
        } else {
            return None;
        };
        Some(if pick == 0 { Side::Left } else { Side::Right })
    }

    /// 这一侧有没有还没保存的改动（行内改动或表格格子改动）。
    fn side_dirty(&self, side: Side) -> bool {
        self.overrides.has_side(side) || self.grid_bytes[side_slot(side)].is_some()
    }

    /// 还没保存的改动总数：行内改动按处算，表格改动按侧算一格。
    fn unsaved_len(&self) -> usize {
        self.overrides.len() + self.grid_bytes.iter().filter(|b| b.is_some()).count()
    }

    /// 标签页 / 标题栏上的「未保存」标记：没有改动就是 `None`。
    fn unsaved_badge(&self) -> Option<String> {
        if self.unsaved_len() == 0 {
            return None;
        }
        let sides: Vec<&'static str> = [Side::Left, Side::Right]
            .into_iter()
            .filter(|side| self.side_dirty(*side))
            .map(side_label)
            .collect();
        Some(trf(format!("● 未保存 {}", sides.join(" / "))))
    }

    /// 改动落盘 / 换文件 / 放弃时，把两侧的撤销重做历史一起清掉。
    fn clear_edit_history(&mut self) {
        self.undo_edits = [Vec::new(), Vec::new()];
        self.redo_edits = [Vec::new(), Vec::new()];
        self.grid_undo = [Vec::new(), Vec::new()];
        self.grid_redo = [Vec::new(), Vec::new()];
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        let side = self.edit_side();
        let slot = side_slot(side);
        // 网格里的格子改动（CSV / TSV / xlsx）：只退这一侧的整份字节，对面不动。
        if matches!(self.file, Some(FileView::Grid(_)))
            && let Some(prev) = self.grid_undo[slot].pop()
        {
            let current = self.grid_bytes[slot].clone();
            self.grid_redo[slot].push(current);
            self.grid_bytes[slot] = prev;
            self.sync_pending = None;
            let left = self.overrides.side_len(side) + usize::from(self.grid_bytes[slot].is_some());
            self.status = if left == 0 {
                trf(format!(
                    "已撤销{}侧一格改动：这一侧没有未保存的改动了",
                    side_label(side)
                ))
            } else {
                trf(format!(
                    "已撤销{}侧一格改动（这一侧还有 {left} 处未保存）",
                    side_label(side)
                ))
            }
            .into();
            self.refresh_grid(cx);
            return;
        }
        // 内存里的行内改动：两侧各一条栈，只把这一侧退回上一步。
        // 注意 `edit_side` 会跟着「哪侧还脏」走（刚撤完一边它就换了），所以这里按栈自己挑侧。
        let stacked = [
            !self.undo_edits[side_slot(Side::Left)].is_empty(),
            !self.undo_edits[side_slot(Side::Right)].is_empty(),
        ];
        if let Some(side) = self.step_side(side, stacked)
            && let Some(prev) = self.undo_edits[side_slot(side)].pop()
        {
            let slot = side_slot(side);
            let current = self.overrides.side(side);
            self.redo_edits[slot].push(current);
            self.overrides.put_side(side, prev);
            let left = self.overrides.side_len(side);
            self.line_edit = None;
            self.sync_pending = None;
            self.status = if left == 0 {
                trf(format!(
                    "已撤销{}侧一步：这一侧没有未保存的改动了",
                    side_label(side)
                ))
            } else {
                trf(format!(
                    "已撤销{}侧一步（这一侧还剩 {left} 处未保存）",
                    side_label(side)
                ))
            }
            .into();
            self.refresh_edited(cx);
            return;
        }
        // 两侧都没有「没落盘」的改动，才轮到目录操作（复制 / 移动 / 删除）那本账。
        let keep = self.selected.clone();
        match self.ops.undo() {
            Ok(message) => {
                self.status = message.into();
                self.preselect = keep;
                self.start_scan(cx);
            }
            Err(err) => {
                self.status = err.into();
                cx.notify();
            }
        }
    }

    /// 重做刚刚撤销的一步：先还「内存里这一侧」的改动，再轮到目录操作。
    fn redo(&mut self, cx: &mut Context<Self>) {
        let side = self.edit_side();
        let slot = side_slot(side);
        if matches!(self.file, Some(FileView::Grid(_)))
            && let Some(next) = self.grid_redo[slot].pop()
        {
            let current = self.grid_bytes[slot].clone();
            self.grid_undo[slot].push(current);
            self.grid_bytes[slot] = next;
            self.sync_pending = None;
            self.status = trf(format!(
                "已重做{}侧一格改动 · 未保存，Ctrl+S 才写盘",
                side_label(side)
            ))
            .into();
            self.refresh_grid(cx);
            return;
        }
        let stacked = [
            !self.redo_edits[side_slot(Side::Left)].is_empty(),
            !self.redo_edits[side_slot(Side::Right)].is_empty(),
        ];
        if let Some(side) = self.step_side(side, stacked)
            && let Some(next) = self.redo_edits[side_slot(side)].pop()
        {
            let slot = side_slot(side);
            let current = self.overrides.side(side);
            self.undo_edits[slot].push(current);
            self.overrides.put_side(side, next);
            self.line_edit = None;
            self.sync_pending = None;
            self.status = trf(format!(
                "已重做{}侧一步 · 未保存，Ctrl+S 才写盘",
                side_label(side)
            ))
            .into();
            self.refresh_edited(cx);
            return;
        }
        let keep = self.selected.clone();
        match self.ops.redo() {
            Ok(message) => {
                self.status = message.into();
                self.preselect = keep;
                self.start_scan(cx);
            }
            Err(err) => {
                self.status = err.into();
                cx.notify();
            }
        }
    }

    /// 某一侧的基础目录，没扫描成功时返回 `None`。
    fn base(&self, side: Side) -> Option<PathBuf> {
        self.session.as_ref().map(|session| match side {
            Side::Left => PathBuf::from(&session.left_label),
            Side::Right => PathBuf::from(&session.right_label),
        })
    }

    /// 这一份文件在磁盘上的两侧真身；归档成员、单侧缺失都没有可直接落盘的路径，
    /// 也就不记草稿。
    fn draft_paths(&self, rel: &str) -> Option<(PathBuf, PathBuf)> {
        let pick = |side: Side| {
            let base = self.base(side)?;
            let path = if base.is_file() { base } else { base.join(rel) };
            path.is_file().then_some(path)
        };
        Some((pick(Side::Left)?, pick(Side::Right)?))
    }

    /// 把当前这一份的未保存改动记进草稿，两侧都干净就顺手删掉旧草稿（R8）。
    fn remember_draft(&self) {
        let Some(rel) = self.selected.as_deref() else {
            return;
        };
        let Some((left, right)) = self.draft_paths(rel) else {
            return;
        };
        draft::save(&left, &right, &self.overrides);
    }

    /// 当前会话里有一侧是归档文件：里面的成员没有可直接重读的磁盘路径，
    /// 内容复核、按内容重判这类动作在这里做不了。
    fn in_archive(&self) -> bool {
        self.session.as_ref().is_some_and(|session| {
            PathBuf::from(&session.left_label).is_file()
                || PathBuf::from(&session.right_label).is_file()
        })
    }

    /// 某一行的绝对路径：优先取存在的一侧。
    fn abs_path(&self, rel: &str) -> Option<PathBuf> {
        let left = self.base(Side::Left)?.join(rel);
        if left.exists() {
            return Some(left);
        }
        let right = self.base(Side::Right)?.join(rel);
        right.exists().then_some(right)
    }

    /// 某一行的绝对路径，**严格按点的那一侧**拼（UX-57）。
    ///
    /// 左右是两套文件系统，同名文件往往两边都有。以前「在资源管理器中显示」走的是
    /// `abs_path`（优先左），所以在右栏右键一个两边都有的目录，打开的还是左边那个。
    fn abs_path_on(&self, rel: &str, side: Side) -> Option<PathBuf> {
        let path = self.base(side)?.join(rel);
        path.exists().then_some(path)
    }

    /// 复制路径：一行就一行，多选就一次全给，一行一条（Windows 换行），
    /// 并且严格按「点的是哪一侧」拼：左边点出来的是左边那棵树的路径。
    fn copy_paths(&mut self, rels: &[String], side: Side, cx: &mut Context<Self>) {
        let label = match side {
            Side::Left => tr("左侧"),
            Side::Right => tr("右侧"),
        };
        let Some(base) = self.base(side) else {
            self.status = trf(format!("{label}还没有根目录")).into();
            return cx.notify();
        };
        // 归档里的成员拼不出磁盘路径，用「归档::成员」这种一眼能认出来的写法。
        let in_archive = base.is_file();
        let mut lines: Vec<String> = Vec::new();
        let mut missing = 0usize;
        for rel in rels {
            let path = base.join(rel);
            if in_archive {
                lines.push(format!("{}::{}", base.display(), rel));
            } else if path.exists() {
                lines.push(path.to_string_lossy().to_string());
            } else {
                missing += 1;
            }
        }
        if lines.is_empty() {
            self.status = trf(format!("{label}这些行在磁盘上已经不存在，没有可复制的路径")).into();
            return cx.notify();
        }
        let text = lines.join("\r\n");
        let count = lines.len();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status = if count > 1 {
            trf(format!("已复制{label} {count} 条路径")).into()
        } else if missing > 0 {
            trf(format!(
                "已复制路径 {}（{} 行在{label}已不存在）",
                lines[0], missing
            ))
            .into()
        } else {
            trf(format!("已复制路径 {}", lines[0])).into()
        };
        cx.notify();
    }

    /// 右键「内容比较」先弹规则下拉（UX-57）：这一步只记下位置与目标，选完才去读盘。
    fn open_verify_menu(
        &mut self,
        rel: &str,
        is_dir: bool,
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        if self.in_archive() {
            self.status = tr("归档里的成员没法单独重读，这一对复核不了").into();
            return cx.notify();
        }
        self.verify_menu = Some(VerifyMenu {
            x,
            y,
            rel: rel.to_string(),
            is_dir,
        });
        cx.notify();
    }

    /// 按内容复核一对文件（O9 / UX-56）：把两侧读一遍判是否真的一样，结论写回会话并重画这一行——
    /// 复制出来时间戳变了、内容一样的文件复核完就不再算差异，统计也跟着变。
    ///
    /// 读盘用哪一档由右键弹出的下拉当场选定（UX-57），不动工具栏的全局档位。
    fn verify_content_row(
        &mut self,
        rel: &str,
        mode: ContentMode,
        rule_label: &'static str,
        cx: &mut Context<Self>,
    ) {
        if self.in_archive() {
            self.status = tr("归档里的成员没法单独重读，这一对复核不了").into();
            return cx.notify();
        }
        let (Some(left_root), Some(right_root)) = (self.base(Side::Left), self.base(Side::Right))
        else {
            self.status = tr("当前没有目录会话").into();
            return cx.notify();
        };
        let left = left_root.join(rel);
        let right = right_root.join(rel);
        if !left.is_file() || !right.is_file() {
            self.status = trf(format!("{rel} 两侧不都是文件，没法按内容复核")).into();
            return cx.notify();
        }
        let rel = rel.to_string();
        let token = self.token;
        self.status = trf(format!("正在按「{}」规则复核 {} …", rule_label, rel)).into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let verdict = cx
                .background_executor()
                .spawn(async move {
                    let flag = AtomicBool::new(false);
                    fc_core::dircmp::DirSession::judge_by_rule(&left, &right, mode, &flag)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                match verdict {
                    Some(same) => {
                        if let Some(session) = this.session.as_mut() {
                            session.set_content(&rel, same);
                        }
                        this.rebuild_rows();
                        this.status = if same {
                            trf(format!(
                                "{}：按「{}」规则内容相同（这一行不再算差异）",
                                rel, rule_label
                            ))
                            .into()
                        } else {
                            trf(format!("{}：按「{}」规则确实不同", rel, rule_label)).into()
                        };
                    }
                    None => {
                        this.status =
                            trf(format!("{rel} 复核不了：读盘出错，这一对保留原结论")).into()
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 把一个文件夹底下的文件对整棵按内容复核一遍（右键「内容比较」，UX-56 / UX-57）。
    ///
    /// 三件事说清楚：
    /// 1. 读盘用哪一档由右键弹出的下拉当场选定，不动工具栏的全局档位；
    /// 2. **目录本身不参与比较** —— 同名目录只负责递归下去，判断只发生在成对的文件上；
    /// 3. 清单直接扫磁盘，不看界面展开到哪一层，所以没展开过的子目录也一并读完。
    fn verify_content_dir(
        &mut self,
        rel: &str,
        mode: ContentMode,
        rule_label: &'static str,
        cx: &mut Context<Self>,
    ) {
        if self.in_archive() {
            self.status = tr("归档里的成员没法单独重读，这个文件夹复核不了").into();
            return cx.notify();
        }
        let (Some(left_root), Some(right_root)) = (self.base(Side::Left), self.base(Side::Right))
        else {
            self.status = tr("当前没有目录会话").into();
            return cx.notify();
        };
        if !left_root.join(rel).is_dir() || !right_root.join(rel).is_dir() {
            self.status = trf(format!("{rel} 两侧不都是文件夹，没法整棵复核")).into();
            return cx.notify();
        }
        // 已经按内容验过「相同」的那些不用再读一遍：复核要解决的是假差异。
        let skip = self
            .session
            .as_ref()
            .map(|session| session.exclusions().clone())
            .unwrap_or_default();
        let done_content: Vec<String> = self
            .session
            .as_ref()
            .map(|session| {
                session
                    .files_under(rel)
                    .into_iter()
                    .filter(|(child, _)| session.content_of(child) == Some(true))
                    .map(|(child, _)| child)
                    .collect()
            })
            .unwrap_or_default();
        let todo: Vec<(String, u64)> = collect_pairs(
            &left_root.join(rel),
            &right_root.join(rel),
            rel,
            &skip,
            &done_content,
        );
        let name = rel.to_string();
        if todo.is_empty() {
            self.status = trf(format!(
                "{name} 下面没有需要复核的文件（要么都已验过，要么两侧没有同名文件）"
            ))
            .into();
            return cx.notify();
        }
        let total = todo.len();
        let token = self.token;
        let cancel = self.cancel_scan.clone();
        self.status = trf(format!(
            "正在按「{}」规则复核 {} 下的 {} 个文件…",
            rule_label, name, total
        ))
        .into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_executor()
                .spawn(async move {
                    // 规则判定不看取消标志就返回 None，这里给一个「永不取消」的标志：
                    // 上面的循环每读一对前都会自己看一眼真正的取消标志。
                    let flag = AtomicBool::new(false);
                    let mut out: Vec<(String, bool)> = Vec::new();
                    for (child, _size) in todo {
                        if cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
                            break;
                        }
                        let left = left_root.join(&child);
                        let right = right_root.join(&child);
                        // 读不出来就跳过：那一对保持原结论，不要把「读失败」当「相同」。
                        if let Some(same) =
                            fc_core::dircmp::DirSession::judge_by_rule(&left, &right, mode, &flag)
                        {
                            out.push((child, same));
                        }
                    }
                    out
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                let same = done.iter().filter(|(_, ok)| *ok).count();
                let checked = done.len();
                if let Some(session) = this.session.as_mut() {
                    session.set_contents(&done);
                }
                this.rebuild_rows();
                this.status = trf(format!(
                    "{}：按「{}」复核了 {} 个文件，其中 {} 个内容相同、{} 个确实不同",
                    name,
                    rule_label,
                    checked,
                    same,
                    checked.saturating_sub(same)
                ))
                .into();
                cx.notify();
            });
        })
        .detach();
    }

    /// 右键点在行上：选中它并弹出菜单。
    fn open_menu(&mut self, index: usize, side: Side, x: f32, y: f32, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        // 点在哪儿就以哪儿为准：选中行、选中侧、菜单内容全都跟着这一侧走。
        // 换侧只换活动侧，对面那一套选择原样挂着（UX-62）。
        self.focus_on(side);
        self.selected = Some(row.rel.clone());
        // 右键点在多选之外的行上，这一侧的多选就收回这一行；点在多选之内则保留整批。
        if !self.multi.iter().any(|one| one == &row.rel) {
            self.multi = vec![row.rel.clone()];
            self.multi_side = Some(side);
            self.multi_anchor = Some(row.rel.clone());
        }
        let present = match side {
            Side::Left => row.verdict != Verdict::RightOnly,
            Side::Right => row.verdict != Verdict::LeftOnly,
        };
        self.menu = Some(Menu {
            x,
            y,
            rel: row.rel,
            is_dir: row.is_dir,
            side,
            present,
            blank: false,
        });
        cx.notify();
    }

    /// 右键点在列表空白处（UX-61）：也弹菜单，只给「这一侧的新建 / 打开目录」。
    fn open_blank_menu(&mut self, side: Side, x: f32, y: f32, cx: &mut Context<Self>) {
        self.focus_on(side);
        self.menu = Some(Menu {
            x,
            y,
            rel: String::new(),
            is_dir: true,
            side,
            present: false,
            blank: true,
        });
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    fn menu_action(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.clone() else {
            return;
        };
        self.menu = None;
        let rel = menu.rel.clone();

        match action {
            MenuAction::Open => {
                if menu.blank {
                    // 空白处没有「打开」这一项，真点到也不算错。
                } else if menu.is_dir {
                    self.toggle_dir(&rel, cx);
                } else if let Some(index) = self.rows.iter().position(|row| row.rel == rel) {
                    self.focus_on(menu.side);
                    self.selected = Some(rel);
                    self.open_row_in_tab(index, menu.side, cx);
                    return;
                }
            }
            MenuAction::Preview => return self.run_op(Action::Preview, cx),
            MenuAction::CopyToRight => return self.run_op(Action::CopyToRight, cx),
            MenuAction::CopyToLeft => return self.run_op(Action::CopyToLeft, cx),
            MenuAction::MoveToRight => return self.run_op(Action::MoveToRight, cx),
            MenuAction::MoveToLeft => return self.run_op(Action::MoveToLeft, cx),
            // 删除（UX-61）：只留一个入口，进来先问「回收站 / 可撤回 / 含过滤项」。
            MenuAction::Delete => {
                let rels = if self.multi.len() > 1 && self.multi.iter().any(|one| one == &rel) {
                    self.batch_rels()
                } else {
                    vec![rel.clone()]
                };
                return self.open_delete_confirm(rels, menu.side, menu.x, menu.y, cx);
            }
            MenuAction::Rename => return self.open_rename(Some(menu.side), cx),
            MenuAction::NewFolder => return self.open_new_folder(Some(menu.side), cx),
            MenuAction::CopyPath => {
                // 点在这一行上、而这一行本来就在多选集合里 → 复选的全部路径一起进剪贴板。
                let rels = if self.multi.len() > 1 && self.multi.iter().any(|one| one == &rel) {
                    self.batch_rels()
                } else {
                    vec![rel.clone()]
                };
                return self.copy_paths(&rels, menu.side, cx);
            }
            // 加入过滤（UX-61）：先开确认框选形状与口径，点「加入」才写规则。
            MenuAction::Exclude => {
                let rels = if self.multi.len() > 1 && self.multi.iter().any(|one| one == &rel) {
                    self.batch_rels()
                } else {
                    vec![rel.clone()]
                };
                return self.open_filter_pick(rels, menu.is_dir, menu.side, cx);
            }
            MenuAction::VerifyContent => {
                return self.open_verify_menu(&rel, false, menu.x, menu.y, cx);
            }
            MenuAction::VerifyContentDir => {
                return self.open_verify_menu(&rel, true, menu.x, menu.y, cx);
            }
            MenuAction::Reveal => match self.abs_path_on(&rel, menu.side) {
                Some(path) => {
                    cx.reveal_path(&path);
                    self.status = trf(format!("已在资源管理器中定位 {rel}")).into();
                }
                None => self.status = tr("找不到这一行的路径").into(),
            },
            MenuAction::PickLeft => match self.abs_path_on(&rel, menu.side) {
                Some(path) => {
                    let text = path.to_string_lossy().to_string();
                    self.status =
                        trf(format!("已选为左侧：{text}；再右键另一行「与此比较」")).into();
                    self.pending_left = Some(text);
                }
                None => self.status = tr("找不到这一行的路径").into(),
            },
            MenuAction::CompareWith => {
                match (self.pending_left.clone(), self.abs_path_on(&rel, menu.side)) {
                    (Some(left), Some(right)) => {
                        let right = right.to_string_lossy().to_string();
                        self.sync_tab();
                        self.tabs.push(Tab {
                            left: left.clone(),
                            right: right.clone(),
                            name: String::new(),
                            selected: None,
                            expanded: Vec::new(),
                            blank: false,
                            pins: Vec::new(),
                            rules: self.current_rules(),
                            grid_cols: Vec::new(),
                            grid_cols_rel: String::new(),
                            cache: None,
                        });
                        self.active = self.tabs.len() - 1;
                        self.reset_compare();
                        // 新开的这一对文件没有会话名：标签照路径显示（UX-50）。
                        self.tab_name.clear();
                        self.left_path = left;
                        self.right_path = right;
                        self.preselect = None;
                        self.pending_left = None;
                        self.start_scan(cx);
                        return;
                    }
                    _ => self.status = tr("先对另一行选「选为左侧比较」").into(),
                }
            }
        }
        cx.notify();
    }

    /// 空格键 = Compare to：第一次按记住这一行，第二次按就和它开一个新比较标签。
    fn space_compare(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let Some(path) = self.abs_path(&row.rel) else {
            self.status = tr("找不到这一行的路径").into();
            cx.notify();
            return;
        };
        let text = path.to_string_lossy().to_string();
        match self.pending_left.clone() {
            Some(left) if left == text => {
                self.pending_left = None;
                self.status = tr("已取消左侧选择").into();
            }
            Some(left) => {
                self.sync_tab();
                self.tabs.push(Tab {
                    left: left.clone(),
                    right: text.clone(),
                    name: String::new(),
                    selected: None,
                    expanded: Vec::new(),
                    blank: false,
                    pins: Vec::new(),
                    rules: self.current_rules(),
                    grid_cols: Vec::new(),
                    cache: None,
                    grid_cols_rel: String::new(),
                });
                self.active = self.tabs.len() - 1;
                self.reset_compare();
                // 空格开的这一对文件同样没有会话名：标签照路径显示（UX-50）。
                self.tab_name.clear();
                self.left_path = left;
                self.right_path = text;
                self.preselect = None;
                self.pending_left = None;
                self.start_scan(cx);
                return;
            }
            None => {
                self.status = trf(format!(
                    "已选为左侧：{text} · 再按空格选右侧，或右键「与此比较」"
                ))
                .into();
                self.pending_left = Some(text);
            }
        }
        cx.notify();
    }

    /// 目录行展开 / 收起（菜单里的「打开」复用）。
    fn toggle_dir(&mut self, rel: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(rel) {
            self.expanded.insert(rel.to_string());
        }
        self.rebuild_rows();
        cx.notify();
    }

    /// 把当前两侧路径存成一条会话；同一对路径重复保存就更新它。
    /// 目录 / 归档比较一完成就写进会话列表：同一对路径只把时间推到现在，
    /// 用户起的名字和星标都不动（`store::Saved::touch_pair` 负责去重）。
    /// 文件对比较不进列表——那是单个文件的对照，不是「一对路径的会话」。
    fn touch_session(&mut self) {
        let left = self.left_path.trim().to_string();
        let right = self.right_path.trim().to_string();
        if left.is_empty() || right.is_empty() {
            return;
        }
        self.saved
            .touch_pair(&left, &right, store::now_secs(), self.current_rules());
    }

    fn save_current_session(&mut self, name: String, cx: &mut Context<Self>) {
        let left = self.left_path.trim().to_string();
        let right = self.right_path.trim().to_string();
        if left.is_empty() || right.is_empty() {
            self.status = tr("两侧路径都填好才能保存会话").into();
            cx.notify();
            return;
        }
        // 同一对路径已经存过：复用 id，星标状态也保留。
        let existing = self.saved.find_pair(&left, &right).cloned();
        let id = existing
            .as_ref()
            .map(|item| item.id.clone())
            .unwrap_or_else(store::new_id);
        let pinned = existing.map(|item| item.pinned).unwrap_or(false);
        let session = store::Session {
            id,
            name: name.trim().to_string(),
            left,
            right,
            updated: store::now_secs(),
            pinned,
            // 保存会话时把这套规则一起存：下次打开就是这套（O12）。
            rules: Some(self.current_rules()),
        };
        let title = session.title();
        self.saved.upsert_session(session);
        self.persist();
        self.naming = false;
        self.name_text.clear();
        self.status = trf(format!("已保存会话「{title}」")).into();
        cx.notify();
    }

    /// 打开某条会话的编辑表单：名字、两侧路径、过滤规则一起带出来。
    fn open_session_form(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(session) = self.saved.sessions.iter().find(|item| item.id == id) else {
            return;
        };
        let filter = session
            .rules
            .as_ref()
            .map(|rules| rules.filter.clone())
            .unwrap_or_else(|| self.filter_text.clone());
        let mut form = SessionForm {
            id: session.id.clone(),
            name: session.name.clone(),
            left: session.left.clone(),
            right: session.right.clone(),
            filter,
            field: 0,
            cursors: [(0, 0); 4],
        };
        form.cursors[0] = rule_line_col(&form.name, form.name.len());
        form.cursors[1] = rule_line_col(&form.left, form.left.len());
        form.cursors[2] = rule_line_col(&form.right, form.right.len());
        form.cursors[3] = rule_line_col(&form.filter, form.filter.len());
        self.session_form = Some(form);
        self.naming = false;
        self.name_text.clear();
        cx.notify();
    }

    /// 会话编辑表单的按键：Tab 换段、Enter 应用（规则段里 Enter 换行）、Esc 取消。
    fn session_form_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        let Some(mut form) = self.session_form.clone() else {
            return;
        };
        let control = keystroke.modifiers.control || keystroke.modifiers.alt;
        match keystroke.key.as_str() {
            "escape" => {
                self.session_form = None;
                cx.notify();
            }
            "tab" => {
                let step = if keystroke.modifiers.shift { 3 } else { 1 };
                form.field = (form.field + step) % 4;
                self.session_form = Some(form);
                cx.notify();
            }
            "enter" => {
                if form.multiline() && !control {
                    form.insert("\n");
                    self.session_form = Some(form);
                    cx.notify();
                } else {
                    self.session_form = Some(form);
                    self.commit_session_form(cx);
                }
            }
            "up" | "down" if !form.multiline() => {
                // 单行段里上下键照旧换段，手不用离开方向键。
                let step = if keystroke.key == "up" { 3 } else { 1 };
                form.field = (form.field + step) % 4;
                self.session_form = Some(form);
                cx.notify();
            }
            "backspace" => {
                form.backspace();
                self.session_form = Some(form);
                cx.notify();
            }
            "delete" => {
                form.delete();
                self.session_form = Some(form);
                cx.notify();
            }
            "left" | "right" | "up" | "down" | "home" | "end" => {
                form.mv(&keystroke.key);
                self.session_form = Some(form);
                cx.notify();
            }
            _ => {
                if control {
                    return;
                }
                if let Some(text) = typed_text(keystroke) {
                    form.insert(&text);
                    self.session_form = Some(form);
                    cx.notify();
                }
            }
        }
    }

    /// 提交会话编辑：名字 / 两侧路径 / 过滤规则写回会话条目；
    /// 如果改的就是当前打开的这一对，路径变了就重开比较，只改过滤就原地重扫。
    fn commit_session_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.session_form.clone() else {
            return;
        };
        let left = form.left.trim().to_string();
        let right = form.right.trim().to_string();
        if left.is_empty() || right.is_empty() {
            self.status = tr("两侧路径都要填：左边和右边").into();
            self.session_form = Some(form);
            cx.notify();
            return;
        }
        // 行尾多余的空行不算规则，顺手去掉；中间空行留着（空行本来就跳过）。
        let filter = form.filter.trim_end().to_string();
        let open_left = self.left_path.trim().to_string();
        let open_right = self.right_path.trim().to_string();
        let fallback = self.current_rules();
        let Some(item) = self
            .saved
            .sessions
            .iter_mut()
            .find(|session| session.id == form.id)
        else {
            self.session_form = None;
            cx.notify();
            return;
        };
        let was_open = item.left == open_left && item.right == open_right;
        item.name = form.name.trim().to_string();
        item.left = left.clone();
        item.right = right.clone();
        let mut rules = item.rules.clone().unwrap_or(fallback);
        rules.filter = filter.clone();
        item.rules = Some(rules);
        let title = item.title();
        self.session_form = None;
        self.persist();
        let mut note = trf(format!("会话「{title}」已更新"));
        if was_open {
            let moved = left != open_left || right != open_right;
            self.left_path = left;
            self.right_path = right;
            // 会话表单里改的名字立刻反映到标签页上（UX-40）。
            self.tab_name = form.name.trim().to_string();
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.name = self.tab_name.clone();
            }
            self.filter_text = filter;
            self.filter_cursor = (0, 0);
            self.filter_anchor = None;
            if moved {
                self.sync_tab();
                self.reset_compare();
                self.start_scan(cx);
                note.push_str(trs("，已按新路径重开比较"));
            } else {
                self.rebuild_rows();
                note.push_str(trs("，已按新规则重扫"));
            }
        }
        self.status = note.into();
        cx.notify();
    }

    /// 打开一条会话：在新标签里比较它的两侧路径。
    fn open_session(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(mut session) = self
            .saved
            .sessions
            .iter()
            .find(|item| item.id == id)
            .cloned()
        else {
            return;
        };
        session.updated = store::now_secs();
        self.saved.upsert_session(session.clone());

        self.show_sessions = false;
        self.naming = false;
        self.home = false;
        self.sync_tab();
        // 打开会话先换上它自己的规则：两对同类文件各用各的忽略选项 / 过滤（O12）。
        // 老会话没有记过规则就沿用当前设置。
        let rules = session
            .rules
            .clone()
            .unwrap_or_else(|| self.current_rules());
        self.tabs.push(Tab {
            left: session.left.clone(),
            right: session.right.clone(),
            // 会话自己有名字就带上：标签页显示的就是会话名（UX-40）。
            name: session.name.trim().to_string(),
            selected: None,
            expanded: Vec::new(),
            blank: false,
            pins: Vec::new(),
            rules: rules.clone(),
            grid_cols: Vec::new(),
            cache: None,
            grid_cols_rel: String::new(),
        });
        self.active = self.tabs.len() - 1;
        self.reset_compare();
        self.left_path = session.left;
        self.right_path = session.right;
        self.tab_name = session.name;
        self.preselect = None;
        self.persist();
        self.start_scan(cx);
    }

    fn delete_session(&mut self, id: &str, cx: &mut Context<Self>) {
        let name = self
            .saved
            .sessions
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.title())
            .unwrap_or_default();
        self.saved.remove_session(id);
        self.persist();
        self.status = trf(format!("已删除会话「{name}」")).into();
        cx.notify();
    }

    /// 键盘选择：上下移动光标，回车展开目录或打开文件。
    fn move_cursor(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() as isize - 1;
        let next = match self.cursor_index() {
            Some(ix) => (ix as isize + step).clamp(0, last) as usize,
            None => 0,
        };
        self.tree_scroll
            .scroll_to_item(next, ScrollStrategy::Center);
        self.selected = Some(self.rows[next].rel.clone());
        if self.rows[next].is_dir {
            self.file = None;
            self.view = View::Dir;
            self.status = trf(format!("{} · 回车展开或收起", self.rows[next].rel)).into();
            cx.notify();
            return;
        }
        // 上下移动只换选中行，不读文件；回车才在新标签里打开对比。
        if self.view != View::Dir || self.file.is_some() {
            self.view = View::Dir;
            self.file = None;
        }
        self.status = trf(format!("{} · 回车在新标签里打开对比", self.rows[next].rel)).into();
        cx.notify();
    }

    fn cursor_index(&self) -> Option<usize> {
        let rel = self.selected.as_ref()?;
        self.rows.iter().position(|row| &row.rel == rel)
    }

    /// 差异段的边界：包含 `diff_ix` 的一段连续改动；相同行 / 折叠提示把段隔开。
    fn hunk_of(&self, diff_ix: usize) -> Option<(usize, usize)> {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return None;
        };
        hunk_at(diff, diff_ix)
    }

    /// 全部差异段，按行顺序。
    fn all_hunks(&self) -> Vec<(usize, usize)> {
        match self.file.as_ref() {
            Some(FileView::Lines { diff, .. }) => hunk_spans(diff),
            _ => Vec::new(),
        }
    }

    /// 差异列表的数据（UX-04）：每段一条，带类型、两侧行号与首行摘要。
    fn diff_entries(&self) -> Vec<DiffEntry> {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return Vec::new();
        };
        hunk_spans(diff)
            .into_iter()
            .map(|(start, end)| {
                let span = &diff.lines[start..end];
                let left = span.iter().find_map(|line| line.left_no);
                let right = span.iter().find_map(|line| line.right_no);
                let kind = match (left.is_some(), right.is_some()) {
                    (true, true) => trs("改"),
                    (false, true) => trs("右增"),
                    (true, false) => trs("左删"),
                    (false, false) => "—",
                };
                let summary = span
                    .iter()
                    .map(|line| line.text.trim())
                    .find(|text| !text.is_empty())
                    .map(|text| {
                        let mut out: String = text.chars().take(48).collect();
                        if text.chars().count() > 48 {
                            out.push('…');
                        }
                        out
                    })
                    .unwrap_or_else(|| tr("（空行）").to_string());
                DiffEntry {
                    start,
                    kind,
                    left,
                    right,
                    summary,
                }
            })
            .collect()
    }

    /// 点差异列表里的某一条：光标落到那一段的段首，面板关掉。
    fn focus_diff_entry(&mut self, start: usize, cx: &mut Context<Self>) {
        let rows = self.visible_rows();
        let found = rows.iter().position(|row| match row {
            SectionRow::Line(ix) => *ix == start,
            SectionRow::Pair(left, right) => *left == start || *right == start,
            SectionRow::Gap { .. } | SectionRow::Fold { .. } | SectionRow::More { .. } => false,
        });
        if let Some(ix) = found {
            self.line_focus = ix;
        } else {
            self.status = tr("这一处被当前筛选挡住了：切回「全部」再来").into();
        }
        self.diff_list_open = false;
        cx.notify();
    }

    /// 差异列表浮层：右侧停靠，不挡正文（对比 BC 的「差异列表」）。
    fn diff_list_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let entries = self.diff_entries();
        let total = entries.len();
        let mut list = div()
            .id("diff-list-scroll")
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (index, entry) in entries.into_iter().enumerate() {
            let start = entry.start;
            let pos = match (entry.left, entry.right) {
                (Some(left), Some(right)) => trf(format!("左 {left} / 右 {right}")),
                (Some(left), None) => trf(format!("左 {left}")),
                (None, Some(right)) => trf(format!("右 {right}")),
                (None, None) => "—".to_string(),
            };
            let row = div()
                .id(("diff-entry", index))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .hover(|style| style.bg(rgb(FIELD)))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.focus_diff_entry(start, cx);
                }))
                .child(
                    div()
                        .w(px(30.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(DIM))
                        .child(SharedString::from(format!("{}", index + 1))),
                )
                .child(
                    div()
                        .w(px(34.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(ACCENT))
                        .child(SharedString::from(entry.kind)),
                )
                .child(
                    div()
                        .w(px(110.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(DIM))
                        .child(SharedString::from(pos)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_xs()
                        .text_color(rgb(FG))
                        .child(SharedString::from(entry.summary)),
                );
            list = list.child(row);
        }

        div()
            .id("diff-list")
            .absolute()
            .top(px(64.0))
            .right(px(16.0))
            .bottom(px(34.0))
            .w(px(460.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(FG))
                            .child(SharedString::from(trf(format!("差异列表 {total} 处")))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(tr("点一行跳过去 · Esc 关闭")),
                    )
                    .child(
                        div()
                            .id("diff-list-close")
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child("✕")
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.diff_list_open = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(list)
            .into_any_element()
    }
    /// 「使两侧相同」的第一下：算清会改动几处，把按钮换成确认态。
    /// 第二下（同一个方向）才真的写；换方向就重算。
    fn sync_step(&mut self, from: Side, cx: &mut Context<Self>) {
        let hunks = self.all_hunks();
        if hunks.is_empty() {
            self.sync_pending = None;
            self.status = tr("两侧已经一样，没有要同步的段").into();
            cx.notify();
            return;
        }
        match self.sync_pending {
            Some(pending) if pending.from == from => self.sync_all(from, hunks.len(), cx),
            _ => {
                // 影响面：目标侧会改多少字节（按要写入的行粗算）、改几个文件。
                let target = if from == Side::Left {
                    Side::Right
                } else {
                    Side::Left
                };
                let bytes = {
                    let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                        self.sync_pending = None;
                        cx.notify();
                        return;
                    };
                    hunks
                        .iter()
                        .map(|(start, end)| {
                            span_for(diff, *start, *end, target)
                                .2
                                .iter()
                                .map(|line| line.len() as u64 + 1)
                                .sum::<u64>()
                        })
                        .sum()
                };
                let target_label = if target == Side::Left {
                    tr("左侧")
                } else {
                    tr("右侧")
                };
                let source_label = if from == Side::Left {
                    tr("左侧")
                } else {
                    tr("右侧")
                };
                let unsaved = self.overrides.len();
                let mut heads_up = String::new();
                if unsaved > 0 {
                    heads_up = trf(format!("；另有 {unsaved} 处未保存的改动会一起叠进去"));
                }
                self.sync_pending = Some(SyncPending {
                    from,
                    hunks: hunks.len(),
                    files: 1,
                    bytes,
                });
                self.status = trf(format!(
                    "再点一次确认：把{target_label}改成与{source_label}一致（{} 处差异 · 1 个文件 · 约 {}{heads_up}；只改内存，可 Ctrl+Z 撤离）",
                    hunks.len(),
                    apply::human_bytes(bytes)
                ))
                .into();
                cx.notify();
            }
        }
    }

    /// 一次把每一处差异按 `from` 侧内容写到另一侧，只落一次盘、只记一步撤销。
    ///
    /// 逐段从后往前套进内存里的字节：后面的段先改，前面段的行号就不会被打乱。
    fn sync_all(&mut self, from: Side, _hunks: usize, cx: &mut Context<Self>) {
        self.sync_pending = None;
        let target = match from {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        // 同 `write_span`：两个文件直接比时目标就是路径框里那一侧的文件。
        let resolved = if self.pair {
            let raw = match target {
                Side::Left => self.left_path.clone(),
                Side::Right => self.right_path.clone(),
            };
            (!raw.trim().is_empty()).then(|| (PathBuf::from(raw), String::new()))
        } else {
            match (self.base(target), self.selected.clone()) {
                (Some(base), Some(rel)) => Some((base, rel)),
                _ => None,
            }
        };
        let Some((base, rel)) = resolved else {
            self.status = tr("找不到要写回的文件").into();
            cx.notify();
            return;
        };
        if !self.pair && archive_ops::is_archive(&base) {
            self.status = tr("归档里的成员暂不支持一次同步：打开成员后逐段写回").into();
            cx.notify();
            return;
        }
        let path = if self.pair { base } else { base.join(&rel) };
        // 先把每一段要写成什么算出来，再动字节——算的过程中要借 diff，不能边借边写。
        let spans: Vec<(usize, usize, Vec<String>)> = {
            let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                return;
            };
            hunk_spans(diff)
                .into_iter()
                .map(|(start, end)| span_for(diff, start, end, target))
                .collect()
        };
        let label = trf(format!(
            "使两侧相同：{} → {}（{} 段）",
            side_label(from),
            side_label(target),
            spans.len()
        ));
        self.splice_into(target, &path, &spans, trs("处差异"), label, cx);
    }

    /// 选区里那几段一次写到对面（UX-07）：和「使两侧相同」共用同一条写盘路径，
    /// 只是段数按选区算，一次落盘、一步撤销。
    fn apply_selection(&mut self, target: Side, cx: &mut Context<Self>) {
        let hunks = self.selected_hunks();
        if hunks.is_empty() {
            self.status = tr("选中的这几行里没有差异 —— 用 Shift+↑↓ 多选几行再按").into();
            cx.notify();
            return;
        }
        let resolved = if self.pair {
            let raw = match target {
                Side::Left => self.left_path.clone(),
                Side::Right => self.right_path.clone(),
            };
            (!raw.trim().is_empty()).then(|| (PathBuf::from(raw), String::new()))
        } else {
            match (self.base(target), self.selected.clone()) {
                (Some(base), Some(rel)) => Some((base, rel)),
                _ => None,
            }
        };
        let Some((base, rel)) = resolved else {
            self.status = tr("找不到要写回的文件").into();
            cx.notify();
            return;
        };
        if !self.pair && archive_ops::is_archive(&base) {
            self.status = tr("归档里的成员暂不支持按选区批量写：打开成员后逐段写回").into();
            cx.notify();
            return;
        }
        let path = if self.pair { base } else { base.join(&rel) };
        let spans: Vec<(usize, usize, Vec<String>)> = {
            let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                return;
            };
            hunks
                .iter()
                .map(|(start, end)| span_for(diff, *start, *end, target))
                .collect()
        };
        let source = match target {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        debug_event(&format!(
            "sel-apply target={} hunks={:?} rows={:?}",
            side_label(target),
            hunks,
            self.sel
        ));
        let label = trf(format!(
            "选区应用：{} → {}（{} 段）",
            side_label(source),
            side_label(target),
            spans.len()
        ));
        if self.splice_into(target, &path, &spans, trs("段"), label, cx) {
            self.sel = None;
        }
    }

    /// 把算好的一组「(起点, 终点, 新行)」从后往前记进内存里的待保存改动：
    /// 不碰磁盘，Ctrl+S 才写回，写回之前 Ctrl+Z 能整步撤回。
    /// `unit` 是文案里的「处差异 / 段」，`label` 只拿来拼提示。
    ///
    /// 逐段从后往前记：记的顺序就是回放的顺序，后面的段先改，前面段的行号就不会被打乱。
    /// 返回是否真的记下了改动。
    fn splice_into(
        &mut self,
        target: Side,
        _path: &std::path::Path,
        spans: &[(usize, usize, Vec<String>)],
        unit: &str,
        label: String,
        cx: &mut Context<Self>,
    ) -> bool {
        // 目标侧现在长什么样（按行号取，视图里的行就是内存里的行）。
        let now: Vec<String> = {
            let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                self.status = tr("只有文本视图能整段写回").into();
                cx.notify();
                return false;
            };
            let mut pairs: Vec<(usize, String)> = diff
                .lines
                .iter()
                .filter_map(|line| {
                    let no = match target {
                        Side::Left => line.left_no,
                        Side::Right => line.right_no,
                    }?;
                    Some((no, line.text.clone()))
                })
                .collect();
            pairs.sort_by_key(|(no, _)| *no);
            pairs.into_iter().map(|(_, text)| text).collect()
        };
        let mut changed = 0usize;
        for (at, until, new_lines) in spans {
            let slice = now
                .get(*at..(*until).min(now.len()))
                .map(<[String]>::to_vec)
                .unwrap_or_default();
            if &slice != new_lines {
                changed += 1;
            }
        }
        if changed == 0 {
            self.status = trf(format!("这一侧这些{unit}已经一样，没有要改的")).into();
            cx.notify();
            return false;
        }
        self.note_edit_undo(target);
        for (at, until, new_lines) in spans.iter().rev() {
            self.splice_edit(target, *at, *until, new_lines.clone());
        }
        self.line_edit = None;
        let skipped = if changed < spans.len() {
            trf(format!(
                "（另有 {} {unit}已经一样，跳过）",
                spans.len() - changed
            ))
        } else {
            String::new()
        };
        let done = trf(format!(
            "已把 {changed} {unit}改成{}{skipped} · 未保存，Ctrl+S 才写盘（Ctrl+Z 可撤回）",
            side_label(target)
        ));
        self.status = done.clone().into();
        // 同步触发的重读同样要留住完成提示（BUG-11）。
        let _ = label;
        if self.pair || matches!(self.file, Some(FileView::Lines { .. })) {
            // 改动只在内存里，按内存内容重算这一对（目录比较里的本地文件 / 归档成员同样如此）。
            // 绝不能走 open_files / open_diff——那会清空 overrides 再按磁盘重读，刚同步的内容当场丢。
            self.pending_note = None;
            self.refresh_edited(cx);
            self.status = done.into();
            cx.notify();
        } else if let Some(ix) = self.cursor_index() {
            self.pending_note = Some(done.into());
            self.open_diff(ix, cx);
        } else {
            self.pending_note = None;
            cx.notify();
        }
        true
    }

    /// 文件视图右键：记下位置与那一行。
    fn open_line_menu(
        &mut self,
        diff_ix: usize,
        side: Side,
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        self.line_menu = Some(LineMenu {
            x,
            y,
            diff_ix,
            side,
        });
        cx.notify();
    }

    /// Ctrl+R / Ctrl+L：把「当前停的这一处」整段写到对面。
    ///
    /// 光标不在差异段里（停在相同行上）时就往后找最近的一段先跳过去再写——连按几次
    /// 就能一路处理到底，不需要先用 `Ctrl+N` 找位置。
    fn adopt_current(&mut self, target: Side, cx: &mut Context<Self>) {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            self.status = tr("只有文本 / 表格视图能整段写回").into();
            cx.notify();
            return;
        };
        let start = match hunk_at(diff, self.line_focus) {
            Some((start, _)) => start,
            None => match hunk_spans(diff)
                .into_iter()
                .find(|(start, _)| *start > self.line_focus)
            {
                Some((start, _)) => start,
                None => {
                    self.status = tr("后面没有别的差异了 · Ctrl+P 往回找").into();
                    cx.notify();
                    return;
                }
            },
        };
        self.line_focus = start;
        self.write_hunk(start, target, cx);
    }

    /// 把 `diff_ix` 所在的一整段差异写到另一侧文件里：先备份，按原换行符重写，
    /// 行数可以不一样（纯新增 / 纯删除也能整段搬过去）。
    fn write_hunk(&mut self, diff_ix: usize, target: Side, cx: &mut Context<Self>) {
        self.line_menu = None;
        let Some((start, end)) = self.hunk_of(diff_ix) else {
            self.status = tr("这一行不是差异，没法整段写回").into();
            cx.notify();
            return;
        };
        let (at, until, new_lines) = {
            let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                return;
            };
            span_for(diff, start, end, target)
        };

        let label = match target {
            Side::Left => tr("左"),
            Side::Right => tr("右"),
        };
        let wrote = self.write_span(
            target,
            at,
            until,
            new_lines,
            trf(format!("把这一段写到{label}侧")),
            true,
            cx,
        );
        // 应用完自动前进到下一处（BP-09）：连续处理差异时不用再点一次「下一处」。
        if wrote {
            self.jump_line(true, cx);
        }
    }

    /// 某一侧的 `[at, until)`（0 基、右开）换成 `new_lines`：目录里直接写盘（先备份），
    /// 归档成员读出整份、换掉这一段、整份写回容器。
    /// `clear` 为真时顺手清掉未保存的行改动（整段写回用），行级增删传 false 保留。
    /// 返回是否真的写了盘。
    #[allow(clippy::too_many_arguments)]
    fn write_span(
        &mut self,
        target: Side,
        at: usize,
        until: usize,
        new_lines: Vec<String>,
        note: String,
        clear: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        // 两个文件直接比（`pair`）时两侧就是路径框里的那两个文件，没有相对路径；
        // 目录比较时才是「这一侧的根 + 选中的相对路径」。
        let resolved = if self.pair {
            let raw = match target {
                Side::Left => self.left_path.clone(),
                Side::Right => self.right_path.clone(),
            };
            (!raw.trim().is_empty()).then(|| (PathBuf::from(raw), String::new()))
        } else {
            match (self.base(target), self.selected.clone()) {
                (Some(base), Some(rel)) => Some((base, rel)),
                _ => None,
            }
        };
        let Some((_base, _rel)) = resolved else {
            self.status = tr("找不到要写回的文件").into();
            cx.notify();
            return false;
        };
        // 归档成员和磁盘上的文件一样：只改内存里的这一份，Ctrl+S 才写回去。
        // （归档成员在 save_edits 里走 read_any_entry → patched_bytes_with → 整份写回。）
        // 所以没 Ctrl+S 之前随时可以 Ctrl+Z 撤回。
        let already = {
            let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                return false;
            };
            // `at..until` 是目标侧的**行号**（0 基），不是对齐后的行下标。
            let target_lines: Vec<String> = diff
                .lines
                .iter()
                .filter_map(|line| {
                    let no = match target {
                        Side::Left => line.left_no,
                        Side::Right => line.right_no,
                    }?;
                    (no > at && no <= until).then(|| line.text.clone())
                })
                .collect();
            target_lines == new_lines
        };
        if already {
            self.status = trf(format!("{note}：这一侧这一段已经一样，没有改")).into();
            cx.notify();
            return false;
        }
        let changed = new_lines.len().max(until.saturating_sub(at)).max(1);
        self.note_edit_undo(target);
        self.splice_edit(target, at, until, new_lines);
        if clear {
            self.line_edit = None;
        }
        let note_line = trf(format!("{note}（{changed} 行）· 未保存，Ctrl+S 才写盘"));
        self.status = note_line.clone().into();
        self.sync_pending = None;
        if self.pair || matches!(self.file, Some(FileView::Lines { .. })) {
            // 按内存内容重算这一对，差异当场消失。两个文件直接比、目录比较里的文本文件
            // （本地或归档成员）都走这里；绝不能走 open_files / open_diff——那会清掉
            // overrides 从磁盘重读，刚同步的内容当场丢。
            self.pending_note = None;
            self.refresh_edited(cx);
            self.status = note_line.into();
            cx.notify();
        } else if let Some(ix) = self.cursor_index() {
            self.pending_note = Some(note_line.into());
            self.open_diff(ix, cx);
        } else {
            self.pending_note = None;
            cx.notify();
        }
        true
    }

    /// 把「只有一侧有内容」的连续差异段从那一侧整段删掉：段首那枚箭头干的就是这件事，
    /// 一次写盘（不是一行一写），写完全部按新内容重读。
    fn delete_run(&mut self, diff_ix: usize, held: Side, cx: &mut Context<Self>) {
        self.line_menu = None;
        let span = {
            let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                return;
            };
            let Some(line) = diff.lines.get(diff_ix) else {
                return;
            };
            let kind = line.kind;
            if !matches!(kind, LineKind::Added | LineKind::Removed) {
                return;
            }
            let mut start = diff_ix;
            while start > 0 && diff.lines[start - 1].kind == kind {
                start -= 1;
            }
            let mut end = diff_ix;
            while end + 1 < diff.lines.len() && diff.lines[end + 1].kind == kind {
                end += 1;
            }
            let no_of = |line: &model::DiffLine| match held {
                Side::Left => line.left_no,
                Side::Right => line.right_no,
            };
            Some((no_of(line), no_of(&diff.lines[end])))
        };
        let Some((Some(first), Some(last))) = span else {
            self.status = tr("这一段在那一侧没有内容").into();
            cx.notify();
            return;
        };
        let label = if held == Side::Left {
            tr("左")
        } else {
            tr("右")
        };
        let note = if first == last {
            trf(format!("删掉了{label}侧第 {first} 行"))
        } else {
            trf(format!("删掉了{label}侧第 {first}–{last} 行"))
        };
        self.write_span(held, first - 1, last, Vec::new(), note, true, cx);
    }

    /// 行级增删：在这一行下方插一空行（`insert`）或删掉这一行。
    /// `text` 是这一行要一起写进去的新文本（编辑态 Ctrl+Enter 用），`None` 表示照原样。
    fn edit_row(
        &mut self,
        diff_ix: usize,
        side: Side,
        insert: bool,
        text: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.line_menu = None;
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            self.status = tr("只有文本视图能插行 / 删行").into();
            cx.notify();
            return;
        };
        let Some(line) = diff.lines.get(diff_ix) else {
            return;
        };
        let no = match side {
            Side::Left => line.left_no,
            Side::Right => line.right_no,
        };
        let original = line.text.clone();
        let Some(no) = no else {
            self.status = tr("这一行在这一侧没有内容：换一侧插行，或先把对面那段写过来").into();
            cx.notify();
            return;
        };
        let current = text
            .or_else(|| self.overrides.of(side).get(&no).cloned())
            .unwrap_or(original);
        let label = if side == Side::Left {
            tr("左")
        } else {
            tr("右")
        };

        // 插行：把这一行换成一「新文本 + 空行」，空行就落在 no + 1。
        // 删行：把这一行整行去掉。
        let (at, until, lines, note) = if insert {
            (
                no - 1,
                no,
                vec![current, String::new()],
                trf(format!("在{label}侧第 {no} 行下方插了一行")),
            )
        } else {
            (
                no - 1,
                no,
                Vec::new(),
                trf(format!("删掉了{label}侧第 {no} 行")),
            )
        };
        // 未保存的其它改动跟着挪位，免得写到错行上。
        // （这一侧已经有整段替换时不挪：那些单行改动记的是磁盘原行号，本来就不该动。）
        if !self.overrides.has_splices(side) {
            let moved: Vec<(usize, String)> = self
                .overrides
                .of(side)
                .range(no + 1..)
                .map(|(key, value)| (*key, value.clone()))
                .collect();
            let map = self.overrides.of_mut(side);
            for (key, _) in &moved {
                map.remove(key);
            }
            map.remove(&no);
            for (key, value) in moved {
                let key = if insert { key + 1 } else { key - 1 };
                map.insert(key, value);
            }
        }

        let wrote = self.write_span(side, at, until, lines, note, false, cx);
        if wrote && insert {
            // 写完重读，光标直接落到新空行上接着打字。
            self.focus_after_load = Some((side, no + 1));
        }
    }

    /// 按行号把编辑光标落在某一侧的那一行上。
    /// 某一侧第 `no` 行（1 基）落在可见列表的第几行；用来在重读之后把光标
    /// 放回「刚写过的地方」，接着往后跳下一处差异。
    fn row_index_of_line_no(&self, no: usize) -> Option<usize> {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return None;
        };
        let rows = self.visible_rows();
        rows.iter().position(|row| {
            let hit = |ix: usize| {
                diff.lines
                    .get(ix)
                    .is_some_and(|line| line.left_no == Some(no) || line.right_no == Some(no))
            };
            match row {
                SectionRow::Line(ix) => hit(*ix),
                SectionRow::Pair(l, r) => hit(*l) || hit(*r),
                SectionRow::Gap { .. } | SectionRow::Fold { .. } | SectionRow::More { .. } => false,
            }
        })
    }
    fn focus_line_no(&mut self, side: Side, no: usize, cx: &mut Context<Self>) {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return;
        };
        let found = diff.lines.iter().position(|line| match side {
            Side::Left => line.left_no == Some(no),
            Side::Right => line.right_no == Some(no),
        });
        if let Some(ix) = found {
            self.start_line_edit(ix, side, cx);
        }
    }

    /// 文件行的右键菜单：整段写回 / 编辑这一行 / 复制文本。
    fn line_menu_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(menu) = self.line_menu.clone() else {
            return div().into_any_element();
        };
        // 归档成员也能整段写回与逐行编辑：写回时整份换成员。
        let can_write = self.hunk_of(menu.diff_ix).is_some();
        let can_edit = true;
        let side_label = if menu.side == Side::Left {
            tr("左侧")
        } else {
            tr("右侧")
        };
        let insert_label = trf(format!("在{side_label}这一行下方插一行"));
        let delete_label = trf(format!("删掉{side_label}这一行"));
        let item = |label: &str, action: &'static str, enabled: bool| -> AnyElement {
            let mut row = div()
                .id(SharedString::from(format!("line-menu-{action}")))
                .px_3()
                .py_1()
                .text_xs()
                .text_color(rgb(if enabled { FG } else { 0x4a505a }))
                .child(SharedString::from(label.to_string()));
            if enabled {
                row = row
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x1f232b)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.line_menu_action(action, cx)
                        }),
                    );
            }
            row.into_any_element()
        };
        let sep = || -> AnyElement {
            div()
                .my_1()
                .h(px(1.0))
                .w_full()
                .bg(rgb(BORDER))
                .into_any_element()
        };

        let header = match self.file.as_ref() {
            Some(FileView::Lines { diff, .. }) => diff
                .lines
                .get(menu.diff_ix)
                .map(|line| {
                    let no = match menu.side {
                        Side::Left => line.left_no,
                        Side::Right => line.right_no,
                    }
                    .or(line.left_no)
                    .or(line.right_no)
                    .unwrap_or(0);
                    let label = match menu.side {
                        Side::Left => tr("左"),
                        Side::Right => tr("右"),
                    };
                    trf(format!("{label} 侧 · 第 {no} 行"))
                })
                .unwrap_or_default(),
            _ => String::new(),
        };

        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.line_menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event, _window, cx| {
                    this.line_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(menu.x))
                    .top(px(menu.y))
                    .w(px(248.0))
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(header)),
                    )
                    .child(sep())
                    .child(item(trs("把这一段写到左侧"), "hunk-left", can_write))
                    .child(item(trs("把这一段写到右侧"), "hunk-right", can_write))
                    .child(sep())
                    .child(item(trs("编辑这一行（左侧）"), "edit-left", can_edit))
                    .child(item(trs("编辑这一行（右侧）"), "edit-right", can_edit))
                    .child(sep())
                    .child(item(&insert_label, "ins-line", can_edit))
                    .child(item(&delete_label, "del-line", can_edit))
                    .child(sep())
                    .child(item(trs("复制这一段文本"), "copy-hunk", can_write)),
            )
            .into_any_element()
    }

    fn line_menu_action(&mut self, action: &str, cx: &mut Context<Self>) {
        let Some(menu) = self.line_menu.clone() else {
            return;
        };
        match action {
            "hunk-left" => self.write_hunk(menu.diff_ix, Side::Left, cx),
            "hunk-right" => self.write_hunk(menu.diff_ix, Side::Right, cx),
            "edit-left" => {
                self.line_menu = None;
                self.start_line_edit(menu.diff_ix, Side::Left, cx);
            }
            "edit-right" => {
                self.line_menu = None;
                self.start_line_edit(menu.diff_ix, Side::Right, cx);
            }
            "ins-line" => self.edit_row(menu.diff_ix, menu.side, true, None, cx),
            "del-line" => self.edit_row(menu.diff_ix, menu.side, false, None, cx),
            "copy-hunk" => {
                self.line_menu = None;
                let text = match (self.hunk_of(menu.diff_ix), self.file.as_ref()) {
                    (Some((start, end)), Some(FileView::Lines { diff, .. })) => diff.lines
                        [start..end]
                        .iter()
                        .map(|line| line.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\r\n"),
                    _ => String::new(),
                };
                if text.is_empty() {
                    self.status = tr("这一行没有可复制的文本").into();
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.status = tr("已复制这一段的文本").into();
                }
                cx.notify();
            }
            _ => {}
        }
    }

    /// 编辑框里的按键：字符插入、退格、左右移动、Enter 确认、Esc 取消、Ctrl+S 保存，
    /// Ctrl+Enter 确认并在下方插一行、Ctrl+Shift+K 删掉这一行。
    fn edit_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        if keystroke.modifiers.control && keystroke.key == "s" {
            return self.save_edits(cx);
        }
        let Some(mut edit) = self.line_edit.take() else {
            return;
        };
        // Ctrl+Enter：先把这一行改成输入框里的文本，再在下方插一空行，光标落到空行上。
        if keystroke.modifiers.control && keystroke.key == "enter" {
            let (index, side) = (edit.index, edit.side);
            let text = edit.text.clone();
            self.line_edit = Some(edit);
            self.commit_line_edit(cx);
            return self.edit_row(index, side, true, Some(text), cx);
        }
        // Ctrl+Shift+K：删掉这一行（输入框里的内容一并丢掉）。
        if keystroke.modifiers.control && keystroke.modifiers.shift && keystroke.key == "k" {
            let (index, side) = (edit.index, edit.side);
            self.line_edit = None;
            return self.edit_row(index, side, false, None, cx);
        }
        let mut close = false;
        // 有文本变化才重算预览：移动光标、Home/End 不用动差异。
        let mut changed = false;
        match keystroke.key.as_str() {
            "escape" => {
                close = true;
                self.status = tr("已取消这一行的编辑").into();
            }
            "enter" => {
                self.line_edit = Some(edit);
                return self.commit_line_edit(cx);
            }
            "backspace" => {
                if edit.caret > 0 {
                    let mut chars: Vec<char> = edit.text.chars().collect();
                    chars.remove(edit.caret - 1);
                    edit.caret -= 1;
                    edit.text = chars.into_iter().collect();
                    changed = true;
                }
            }
            "delete" => {
                let mut chars: Vec<char> = edit.text.chars().collect();
                if edit.caret < chars.len() {
                    chars.remove(edit.caret);
                    edit.text = chars.into_iter().collect();
                    changed = true;
                }
            }
            "left" => edit.caret = edit.caret.saturating_sub(1),
            "right" => {
                let len = edit.text.chars().count();
                edit.caret = (edit.caret + 1).min(len);
            }
            "home" => edit.caret = 0,
            "end" => edit.caret = edit.text.chars().count(),
            _ => {
                if let Some(text) = typed_text(keystroke) {
                    let mut chars: Vec<char> = edit.text.chars().collect();
                    for ch in text.chars() {
                        if ch.is_control() {
                            continue;
                        }
                        let at = edit.caret.min(chars.len());
                        chars.insert(at, ch);
                        edit.caret = at + 1;
                        changed = true;
                    }
                    edit.text = chars.into_iter().collect();
                }
            }
        }
        if close {
            // Esc：把预览里的临时改动丢掉，视图回到真实差异。
            self.line_edit = None;
            self.refresh_edited(cx);
            cx.notify();
            return;
        }
        self.line_edit = Some(edit);
        if changed {
            self.live_preview(cx);
        } else {
            cx.notify();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        debug_event(&format!(
            "key={:?} char={:?} ctrl={} shift={} alt={}",
            keystroke.key,
            keystroke.key_char,
            keystroke.modifiers.control,
            keystroke.modifiers.shift,
            keystroke.modifiers.alt
        ));

        // ================================================================
        // 按键分发有明确的层，先到先得，下层拿不到：改顺序时只改这里的分段，
        // 不要把某层的关键分支挪到别的层里去（BUG-17 / BUG-18 就是顺序错位）。
        //   L0 模态层：速查、各种菜单与下拉、输入弹窗、表格设置、会话改名、预览
        //   L1 文本输入层：行内编辑、过滤框、路径框、查找条
        //   L2 视图层：网格按键、查找 / 书签快捷键、列表上下键
        //   L3 全局层：Ctrl+R/L、F7、F5、Ctrl+U、Ctrl+Z 等
        // ================================================================

        // 首页点了「快捷键」里的某一项之后，下一枚按键就是这个动作的新键位。
        if self.key_pick_input(keystroke, cx) {
            return;
        }

        // ---- L0 模态层 ----
        // 报告还在后台生成：Esc 让它到此为止（写盘前就会放弃）。
        if self.exporting.is_some() && keystroke.key == "escape" {
            if let Some(cancel) = &self.exporting {
                cancel.store(true, Ordering::SeqCst);
            }
            self.status = tr("导出报告已取消").into();
            cx.notify();
            return;
        }
        // F1 速查本质是「看」的界面，开着就吞掉除 F1 / Esc 以外的所有键。
        if self.help_open {
            if matches!(keystroke.key.as_str(), "f1" | "escape") {
                self.help_open = false;
                cx.notify();
            }
            return;
        }
        if keystroke.key == "f1" && !keystroke.modifiers.control && !keystroke.modifiers.alt {
            self.help_open = true;
            cx.notify();
            return;
        }

        // 文件行右键菜单：只在 Esc 时收起，其余键归菜单自己（不往下穿）。
        if self.line_menu.is_some() {
            if keystroke.key == "escape" {
                self.line_menu = None;
                cx.notify();
            }
            return;
        }
        // 标题栏/工具栏菜单、筛选下拉、语言下拉：同上。
        if self.menu.is_some() {
            if keystroke.key == "escape" {
                return self.close_menu(cx);
            }
            return;
        }
        if self.filter_menu.is_some() {
            if keystroke.key == "escape" {
                self.filter_menu = None;
                cx.notify();
            }
            return;
        }
        if self.rule_menu.is_some() {
            if keystroke.key == "escape" {
                self.rule_menu = None;
                cx.notify();
            }
            return;
        }
        if self.file_rule_menu.is_some() {
            if keystroke.key == "escape" {
                self.file_rule_menu = None;
                cx.notify();
            }
            return;
        }
        if self.verify_menu.is_some() {
            if keystroke.key == "escape" {
                self.verify_menu = None;
                cx.notify();
            }
            return;
        }
        if self.lang_menu.is_some() {
            if keystroke.key == "escape" {
                self.lang_menu = None;
                cx.notify();
            }
            return;
        }
        if self.theme_menu.is_some() {
            if keystroke.key == "escape" {
                self.theme_menu = None;
                cx.notify();
            }
            return;
        }

        // 输入弹窗（新建文件夹 / 重命名）：按键全归它。
        if self.prompt.is_some() {
            match keystroke.key.as_str() {
                "enter" => self.commit_prompt(cx),
                "escape" => {
                    self.prompt = None;
                    self.status = tr("已取消").into();
                    cx.notify();
                }
                "backspace" => {
                    if let Some(prompt) = self.prompt.as_mut() {
                        prompt.text.pop();
                    }
                    cx.notify();
                }
                _ => {
                    if let Some(text) = typed_text(keystroke) {
                        if let Some(prompt) = self.prompt.as_mut() {
                            for ch in text.chars().filter(|ch| !ch.is_control()) {
                                prompt.text.push(ch);
                            }
                        }
                        cx.notify();
                    }
                }
            }
            return;
        }

        // 忽略行规则弹层：回车应用（换行用 Ctrl+回车）、Esc 关掉。
        if self.lines_open {
            match keystroke.key.as_str() {
                "escape" => {
                    self.lines_open = false;
                    cx.notify();
                }
                "enter" if keystroke.modifiers.control => {
                    self.ignore_lines_text.push('\n');
                    cx.notify();
                }
                "enter" => self.commit_lines_rules(cx),
                "backspace" => {
                    self.ignore_lines_text.pop();
                    cx.notify();
                }
                _ => {
                    if let Some(text) = typed_text(keystroke) {
                        self.ignore_lines_text.push_str(&text);
                        cx.notify();
                    }
                }
            }
            return;
        }

        // 表格设置弹层：Tab 换一格、回车重比、Esc 关掉。
        if self.table_open {
            match keystroke.key.as_str() {
                "escape" => {
                    self.table_open = false;
                    cx.notify();
                }
                "enter" => self.commit_table_settings(cx),
                "tab" => {
                    self.table_field = (self.table_field + 1) % 5;
                    cx.notify();
                }
                "backspace" => {
                    match self.table_field {
                        0 => self.table_key_text.pop(),
                        1 => self.table_tol_text.pop(),
                        2 => self.table_map_text.pop(),
                        3 => self.table_hidden_text.pop(),
                        _ => self.table_prec_text.pop(),
                    };
                    cx.notify();
                }
                _ => {
                    if let Some(text) = typed_text(keystroke) {
                        // 主键列与显示精度只收数字；容差再多一个小数点；
                        // 列映射与忽略列收数字和 : , 空格。
                        let filtered: String = match self.table_field {
                            0 | 4 => text.chars().filter(|ch| ch.is_ascii_digit()).collect(),
                            1 => text
                                .chars()
                                .filter(|ch| ch.is_ascii_digit() || *ch == '.')
                                .collect(),
                            _ => text
                                .chars()
                                .filter(|ch| ch.is_ascii_digit() || matches!(ch, ':' | ',' | ' '))
                                .collect(),
                        };
                        if !filtered.is_empty() {
                            match self.table_field {
                                0 => self.table_key_text.push_str(&filtered),
                                1 => self.table_tol_text.push_str(&filtered),
                                2 => self.table_map_text.push_str(&filtered),
                                3 => self.table_hidden_text.push_str(&filtered),
                                _ => self.table_prec_text.push_str(&filtered),
                            }
                            cx.notify();
                        }
                    }
                }
            }
            return;
        }

        // 会话编辑表单：名字 / 两侧路径 / 过滤规则，Tab 换段、Enter 应用、Esc 取消。
        if self.session_form.is_some() {
            return self.session_form_key(keystroke, cx);
        }

        // 会话面板：起名字的时候按键归输入框，否则只接 Esc 关闭。
        if self.show_sessions {
            if self.naming {
                match keystroke.key.as_str() {
                    "enter" => {
                        let name = self.name_text.clone();
                        return self.save_current_session(name, cx);
                    }
                    "escape" => {
                        self.naming = false;
                        self.name_text.clear();
                        cx.notify();
                        return;
                    }
                    "backspace" => {
                        self.name_text.pop();
                        cx.notify();
                        return;
                    }
                    _ => {
                        if let Some(text) = typed_text(keystroke) {
                            self.name_text.push_str(&text);
                            cx.notify();
                        }
                        return;
                    }
                }
            }
            if keystroke.key == "escape" {
                self.show_sessions = false;
                cx.notify();
            }
            return;
        }

        // 预览浮层：Esc 关掉，别的键放过去也没意义，一并吞掉。
        if self.preview.is_some() {
            if keystroke.key == "escape" {
                self.preview = None;
                cx.notify();
            }
            return;
        }

        // ---- L1 文本输入层 ----
        // 行内编辑：按键全归编辑框（Ctrl+S 由 edit_key 自己接）。
        if self.line_edit.is_some() {
            return self.edit_key(keystroke, cx);
        }

        // 过滤框输入中：只认自己的键（Ctrl+A 留给文本，不变成目录全选；
        // Ctrl+Z / Ctrl+Y 也不许穿到磁盘撤销上去（BUG-18））。
        // 规则是「一行一条」：Enter 换行、↑↓ 走行、←→ / Home / End 走光标，
        // 每次改动立刻重扫目录，不用关窗口才生效。
        // 既然是个文本框，就得有文本框该有的一切：Shift 拉选区、Ctrl+A 全选、
        // Ctrl+C/X/V 走系统剪贴板、打字 / 退格 / 粘贴先吃掉选区、Shift+点选一段。
        if self.filtering {
            let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
            let shift = keystroke.modifiers.shift;
            if ctrl {
                match keystroke.key.as_str() {
                    "a" => {
                        let (anchor, cursor) = rule_select_all(&self.filter_text);
                        self.filter_anchor = anchor;
                        self.filter_cursor = cursor;
                        cx.notify();
                        return;
                    }
                    "c" => {
                        let text = match rule_sel_span(
                            &self.filter_text,
                            self.filter_anchor,
                            self.filter_cursor,
                        ) {
                            Some((a, b)) => self.filter_text[a..b].to_string(),
                            // 没选区就整份复制：规则表本来就常要贴到别处去。
                            None => self.filter_text.clone(),
                        };
                        if !text.is_empty() {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            self.status = tr("过滤规则已复制到剪贴板").into();
                        }
                        cx.notify();
                        return;
                    }
                    "x" => {
                        if let Some((a, b)) =
                            rule_sel_span(&self.filter_text, self.filter_anchor, self.filter_cursor)
                        {
                            let cut = self.filter_text[a..b].to_string();
                            cx.write_to_clipboard(ClipboardItem::new_string(cut));
                            self.filter_text.replace_range(a..b, "");
                            self.filter_cursor = rule_line_col(&self.filter_text, a);
                            self.filter_anchor = None;
                            self.rebuild_rows();
                            self.status = tr("过滤规则已剪切").into();
                            cx.notify();
                        }
                        return;
                    }
                    "v" => {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            let text = text.replace("\r\n", "\n").replace('\r', "\n");
                            if !text.is_empty() {
                                rule_typed(
                                    &mut self.filter_text,
                                    &mut self.filter_anchor,
                                    &mut self.filter_cursor,
                                    &text,
                                );
                                self.rebuild_rows();
                                cx.notify();
                            }
                        }
                        return;
                    }
                    "enter" => {
                        self.filtering = false;
                        self.persist();
                        cx.notify();
                        return;
                    }
                    _ => return,
                }
            }
            let changed = match keystroke.key.as_str() {
                "escape" => {
                    self.filtering = false;
                    self.persist();
                    cx.notify();
                    return;
                }
                "enter" => {
                    rule_typed(
                        &mut self.filter_text,
                        &mut self.filter_anchor,
                        &mut self.filter_cursor,
                        "\n",
                    );
                    true
                }
                "backspace" => {
                    if !rule_erase_sel(
                        &mut self.filter_text,
                        &mut self.filter_anchor,
                        &mut self.filter_cursor,
                    ) {
                        rule_backspace(&mut self.filter_text, &mut self.filter_cursor);
                    }
                    true
                }
                "delete" => {
                    if !rule_erase_sel(
                        &mut self.filter_text,
                        &mut self.filter_anchor,
                        &mut self.filter_cursor,
                    ) {
                        rule_delete(&mut self.filter_text, &mut self.filter_cursor);
                    }
                    true
                }
                "left" | "right" | "up" | "down" | "home" | "end" => {
                    let old = self.filter_cursor;
                    rule_move(
                        &self.filter_text,
                        &mut self.filter_cursor,
                        &keystroke.key,
                        true,
                    );
                    // Shift + 方向键：从原来那端拉出一块选区；不按 Shift 就散掉选区。
                    if shift {
                        if self.filter_anchor.is_none() {
                            self.filter_anchor = Some(old);
                        }
                    } else {
                        self.filter_anchor = None;
                    }
                    cx.notify();
                    false
                }
                _ => {
                    if keystroke.modifiers.alt {
                        return;
                    }
                    match typed_text(keystroke) {
                        Some(text) => {
                            rule_typed(
                                &mut self.filter_text,
                                &mut self.filter_anchor,
                                &mut self.filter_cursor,
                                &text,
                            );
                            true
                        }
                        None => false,
                    }
                }
            };
            if changed {
                self.rebuild_rows();
                cx.notify();
            }
            return;
        }

        // 路径框输入中（含整条选中）：回车开比、Esc 放弃、Tab 换边、Ctrl+V 粘贴。
        if self.editing.is_some() {
            self.path_key(keystroke, window, cx);
            return;
        }

        // 查找条开着：除它自己的快捷键，按键都归输入框。
        if self.find_open && self.findable() {
            return self.find_key(keystroke, cx);
        }

        // ---- L2 视图层 ----
        // 正文字号（R7）：Ctrl+= / Ctrl+- 调一档，Ctrl+0 回默认；Ctrl+滚轮在列表上。
        if keystroke.modifiers.control && !keystroke.modifiers.alt {
            let step = match keystroke.key.as_str() {
                "=" | "+" => Some(1),
                "-" | "_" => Some(-1),
                "0" => Some(0),
                _ => None,
            };
            if let Some(step) = step {
                return self.zoom_font(step, cx);
            }
        }

        // 文本视图：↑↓ 走行、PageUp/Dn 翻页、Home/End 到头，带 Shift 就是拉选区（UX-07）。
        // 网格视图自己吃方向键，所以这里只在 `Lines` 视图里接。
        if matches!(self.file, Some(FileView::Lines { .. }))
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
        {
            let rows_len = self.visible_rows().len();
            if rows_len > 0 {
                let page = self.page_rows();
                let last = rows_len - 1;
                let cur = self.line_focus.min(last);
                let target = match keystroke.key.as_str() {
                    "up" => Some(cur.saturating_sub(1)),
                    "down" => Some((cur + 1).min(last)),
                    "pageup" => Some(cur.saturating_sub(page)),
                    "pagedown" => Some((cur + page).min(last)),
                    "home" => Some(0),
                    "end" => Some(last),
                    _ => None,
                };
                if let Some(target) = target {
                    return self.move_row(target, keystroke.modifiers.shift, cx);
                }
            }
        }

        // Alt+←/→：换焦点侧（UX-07）。左边 / 右边是两个文件系统，编辑哪一栏得能说清。
        if keystroke.modifiers.alt
            && !keystroke.modifiers.control
            && matches!(keystroke.key.as_str(), "left" | "right")
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            let side = if keystroke.key == "left" {
                Side::Left
            } else {
                Side::Right
            };
            return self.focus_pane(side, cx);
        }

        // 文本视图里 Ctrl+G：表格在「网格 / 文本」两种视图间切（R3）。
        if keystroke.modifiers.control && !keystroke.modifiers.alt && keystroke.key == "g" {
            return self.toggle_grid(cx);
        }

        // 结构视图里 Ctrl+D 只看差异 / Ctrl+E 按层折叠（FMT-06）：大文件先看骨架。
        if keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.shift
            && matches!(keystroke.key.as_str(), "d" | "e")
            && self.structural_kind().is_some()
        {
            return if keystroke.key == "d" {
                self.toggle_struct_only_diff(cx)
            } else {
                self.cycle_struct_depth(cx)
            };
        }

        // 工作簿多张表时 Ctrl+PgUp / Ctrl+PgDn 翻表：不打字也能走，鼠标标签之外的第二条路。
        if keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && matches!(keystroke.key.as_str(), "pageup" | "pagedown")
            && self.sheet_names.len() >= 2
        {
            let delta = if keystroke.key == "pageup" { -1 } else { 1 };
            return self.step_sheet(delta, cx);
        }

        // 网格视图里：方向键移格、Ctrl+C 复制成 TSV、F7 跳差异、F2 / 双击改一格。
        if matches!(self.file, Some(FileView::Grid(_))) && self.line_edit.is_none() {
            let grid_key = match keystroke.key.as_str() {
                // F7 带 Ctrl / Alt 时不归网格（那些组合键在别处有别的意思）。
                "f7" => !keystroke.modifiers.control && !keystroke.modifiers.alt,
                "f2" => !keystroke.modifiers.control && !keystroke.modifiers.alt,
                "left" | "right" | "up" | "down" => true,
                "c" if keystroke.modifiers.control => true,
                _ => false,
            };
            if grid_key {
                // Ctrl+左右＝整块横向滚动（表格列多时比拖条快）。
                if keystroke.modifiers.control && matches!(keystroke.key.as_str(), "left" | "right")
                {
                    let cols = self.grid_cols_now();
                    let step = if keystroke.key == "left" { -80.0 } else { 80.0 };
                    let total: f32 = cols.iter().sum();
                    self.grid_x = (self.grid_x + step).clamp(0.0, total);
                    cx.notify();
                    return;
                }
                match keystroke.key.as_str() {
                    "left" => return self.grid_move(0, -1, cx),
                    "right" => return self.grid_move(0, 1, cx),
                    "up" => return self.grid_move(-1, 0, cx),
                    "down" => return self.grid_move(1, 0, cx),
                    "f7" => return self.grid_next_diff(!keystroke.modifiers.shift, cx),
                    "f2" => {
                        let (row, col) = self.grid_cursor;
                        let side = self.selected_side.unwrap_or(Side::Left);
                        return self.open_cell_edit(row, col, side, cx);
                    }
                    _ => return self.grid_copy(cx),
                }
            }
        }

        // 网格里 Ctrl+H：查找条照开、替换行照展开，只是真正「替换」得在文本视图做
        // （网格按单元格画，替换要改行文本）。别把用户这一步弹回去（BUG-19）。
        if matches!(self.file, Some(FileView::Grid(_)))
            && keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && keystroke.key == "h"
        {
            self.open_find(true, cx);
            self.status =
                tr("替换要改行文本：Ctrl+G 切文本视图后回车替换，这里先按单元格查").into();
            cx.notify();
            return;
        }

        // 网格里 Ctrl+R/L：把对面这一格写进目标侧这一格（UX-08 的逐格采用）；
        // 带 Shift 就是「使两侧相同」——CSV/TSV 按行整份搬，xlsx 只能整份替换（两下确认）。
        // Ctrl+M 手动对齐只认行，网格里给出切文本视图的指引。
        if matches!(self.file, Some(FileView::Grid(_)))
            && keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && self.prompt.is_none()
        {
            match keystroke.key.as_str() {
                "r" => {
                    if keystroke.modifiers.shift {
                        return self.grid_sync_step(Side::Left, cx);
                    }
                    return self.grid_adopt_cell(Side::Right, cx);
                }
                "l" => {
                    if keystroke.modifiers.shift {
                        return self.grid_sync_step(Side::Right, cx);
                    }
                    return self.grid_adopt_cell(Side::Left, cx);
                }
                "m" => {
                    self.status = tr("手动对齐只认行：Ctrl+G 切文本视图再 Ctrl+M").into();
                    return cx.notify();
                }
                _ => {}
            }
        }

        // Ctrl+Shift+L：差异列表（UX-04）。只在文本 / 表格视图里有意义。
        if keystroke.modifiers.control && keystroke.modifiers.shift && keystroke.key == "l" {
            if !matches!(self.file, Some(FileView::Lines { .. })) {
                self.status = tr("差异列表在文件比较视图里：先打开一个文件对比").into();
                return cx.notify();
            }
            self.diff_list_open = !self.diff_list_open;
            cx.notify();
            return;
        }

        // Ctrl+Shift+N：新建文件夹（只在目录列表里有意义）。
        if keystroke.modifiers.control && keystroke.modifiers.shift && keystroke.key == "n" {
            if self.view != View::Dir {
                self.status = tr("新建文件夹在目录视图里：先回到目录列表").into();
                return cx.notify();
            }
            return self.open_new_folder(None, cx);
        }

        // F2：重命名选中行。带 Ctrl 的是 Ctrl+F2 挂书签，不能在这里被截住（BUG-16）。
        // 文件视图里 F2 是「编辑焦点侧当前这一行」（UX-07），和资源管理器的直觉一致。
        if keystroke.key == "f2" && !keystroke.modifiers.control && !keystroke.modifiers.alt {
            if matches!(self.file, Some(FileView::Lines { .. })) {
                return self.edit_focused_line(cx);
            }
            if self.view != View::Dir {
                self.status = tr("重命名在目录视图里：先回到目录列表").into();
                return cx.notify();
            }
            return self.open_rename(None, cx);
        }

        // Ctrl+,：设置窗（独立窗口）。开着就抬到最前，不叠加
        if keystroke.modifiers.control && !keystroke.modifiers.alt && keystroke.key == "," {
            self.open_settings(cx);
            return;
        }

        // Esc：设置窗开着就先收它（主窗拿得到键盘时才有这一步——通常它在设置窗里自己收）
        if keystroke.key == "escape" && self.show_settings {
            self.close_settings(None, cx);
            return;
        }

        // Esc：先撤掉选区（选区只是选择，不动文件）。
        if keystroke.key == "escape" && self.sel.is_some() {
            self.sel = None;
            self.status = tr("已取消选区").into();
            cx.notify();
            return;
        }

        // Esc：先收掉差异列表浮层。
        if keystroke.key == "escape" && self.diff_list_open {
            self.diff_list_open = false;
            cx.notify();
            return;
        }

        // Esc：先收掉文件行的右键菜单。
        if keystroke.key == "escape" && self.line_menu.is_some() {
            self.line_menu = None;
            cx.notify();
            return;
        }

        // Esc：再收掉「使两侧相同」的确认态（不写盘）。
        if keystroke.key == "escape" && self.sync_pending.is_some() {
            self.sync_pending = None;
            self.status = tr("已取消同步（没有写任何文件）").into();
            cx.notify();
            return;
        }

        // 用户自定义键位：先按首页那张表查一遍（默认值就是原来的键位，不改也一样）。
        // 查不到就继续往下走原来的硬编码分支，老按键不会被这次改动弄丢。
        let combo = combo_of(keystroke);
        if let Some(action) = self.key_action(&combo) {
            if self.run_key(action, cx) {
                return;
            }
        }

        // Ctrl+A：目录视图里选上所有文件；文本视图里选上当前可见的全部行（便于整屏应用）。
        if keystroke.modifiers.control && keystroke.key == "a" && self.view == View::Dir {
            let all: Vec<String> = self
                .rows
                .iter()
                .filter(|row| !row.is_dir)
                .map(|row| row.rel.clone())
                .collect();
            self.multi = all.clone();
            self.multi_anchor = all.last().cloned();
            self.selected = all.last().cloned();
            self.status = trf(format!("已选 {} 个文件", all.len())).into();
            cx.notify();
            return;
        }
        if keystroke.modifiers.control
            && keystroke.key == "a"
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            // 筛选后一行不剩（「仅差异」下两边一样）：先把行放出来再全选，
            // 否则这一步什么都不会发生，看着像「Ctrl+A 不管用」。
            if self.visible_rows().is_empty() && self.line_filter != LineFilter::All {
                self.line_filter = LineFilter::All;
                self.line_focus = 0;
                self.persist();
            }
            let len = self.visible_rows().len();
            if len > 0 {
                self.sel = Some((0, len - 1));
                self.line_focus = 0;
                self.line_list
                    .scroll_to_item(self.item_ix(0), ScrollStrategy::Top);
                let note = self.selection_note();
                self.status = note.into();
                cx.notify();
            }
            return;
        }

        // Ctrl+S：保存行内改动。
        if keystroke.modifiers.control && keystroke.key == "s" {
            return self.save_edits(cx);
        }

        // Ctrl+Z：撤销最近一次复制 / 移动 / 删除；Ctrl+Y 或 Ctrl+Shift+Z 重做。
        if keystroke.modifiers.control && keystroke.key == "z" {
            if keystroke.modifiers.shift {
                return self.redo(cx);
            }
            return self.undo(cx);
        }
        if keystroke.modifiers.control && keystroke.key == "y" {
            return self.redo(cx);
        }

        // Ctrl+M：手动对齐一对行（O10）。第一次记左侧 / 右侧的这一行，第二次钉。
        if keystroke.modifiers.control
            && !keystroke.modifiers.shift
            && keystroke.key == "m"
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            return self.pin_current_line(cx);
        }

        // 目录视图：Ctrl+R/L 复制到右 / 左，Ctrl+Shift+R/L 移动到右 / 左。
        if keystroke.modifiers.control && !keystroke.modifiers.alt && self.view == View::Dir {
            match keystroke.key.as_str() {
                "r" => {
                    return self.run_op(
                        if keystroke.modifiers.shift {
                            Action::MoveToRight
                        } else {
                            Action::CopyToRight
                        },
                        cx,
                    );
                }
                "l" => {
                    return self.run_op(
                        if keystroke.modifiers.shift {
                            Action::MoveToLeft
                        } else {
                            Action::CopyToLeft
                        },
                        cx,
                    );
                }
                _ => {}
            }
        }

        // Ctrl+R / Ctrl+L：把当前这一处差异整段写到右 / 左（R2-1，BC 的采用键）。
        // 有选区时只写选区盖住的这几段（UX-07），一次落盘、一步撤销。
        // 带上 Shift 就是「使两侧相同」：第一下只出确认，第二下才写。
        if keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            match keystroke.key.as_str() {
                "r" => {
                    if keystroke.modifiers.shift {
                        return self.sync_step(Side::Left, cx);
                    }
                    if self.sel.is_some() {
                        return self.apply_selection(Side::Right, cx);
                    }
                    return self.adopt_current(Side::Right, cx);
                }
                "l" => {
                    if keystroke.modifiers.shift {
                        return self.sync_step(Side::Right, cx);
                    }
                    if self.sel.is_some() {
                        return self.apply_selection(Side::Left, cx);
                    }
                    return self.adopt_current(Side::Left, cx);
                }
                _ => {}
            }
        }

        // F7 / Shift+F7：上一处 / 下一处差异（和 Ctrl+P / Ctrl+N 等价，BC 的按法）。
        if keystroke.key == "f7"
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            return self.jump_line(!keystroke.modifiers.shift, cx);
        }

        // Ctrl+Alt+R / Ctrl+Alt+L：整侧采用（BC 的「全部复制到右 / 左」）。
        // 和 Ctrl+Shift+R/L 同义——两套按法都留着，从哪边转过来的人都不用改手。
        if keystroke.modifiers.control
            && keystroke.modifiers.alt
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            match keystroke.key.as_str() {
                "r" => return self.sync_step(Side::Left, cx),
                "l" => return self.sync_step(Side::Right, cx),
                _ => {}
            }
        }

        // Ctrl+U：左右对调（路径、会话、滚动位置一起换）。
        if keystroke.modifiers.control && !keystroke.modifiers.shift && keystroke.key == "u" {
            return self.swap_sides(cx);
        }

        // Alt+↓ / Alt+↑：下一对 / 上一对「有差异的文件」（O11 的跨文件跳转，以前只能点按钮，BUG-24）。
        if keystroke.modifiers.alt
            && !keystroke.modifiers.control
            && self.view == View::Dir
            && matches!(keystroke.key.as_str(), "down" | "up")
        {
            return self.jump_next_file(keystroke.key == "down", cx);
        }

        // F5 / Ctrl+F5：重新扫一遍当前这一对（R2-1）。
        if keystroke.key == "f5" && !keystroke.modifiers.alt {
            self.status = tr("重新扫描…").into();
            return self.start_scan(cx);
        }

        // Ctrl+N / Ctrl+P：下一处 / 上一处差异（文件视图里才有效）。
        if keystroke.modifiers.control
            && matches!(keystroke.key.as_str(), "n" | "p")
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            return self.jump_line(keystroke.key == "n", cx);
        }

        // F3 / Shift+F3：不打开查找条也能接着前后跳（r50），BC 里就是这么按的。
        // 命中的表还没算（刚开文件、刚关查找、刚换标签）就按上次的词重算一遍。
        if keystroke.key.as_str() == "f3"
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            if self.find_stale || self.find_hits.is_empty() {
                self.find_apply(cx);
            } else {
                let dir = if keystroke.modifiers.shift { -1 } else { 1 };
                self.find_step(dir, cx);
            }
            return;
        }

        // Ctrl+F：文件视图的查找条（r47）。开着时再按一次就收起。
        // 网格视图也能查：按单元格找，命中给「第几行第几列」（R3）。
        if self.findable() && keystroke.modifiers.control && keystroke.key == "f" {
            if self.find_open {
                return self.close_find(cx);
            }
            return self.open_find(false, cx);
        }

        // Ctrl+H：直接展开替换行（O7），查找条没开就一起打开。
        if matches!(self.file, Some(FileView::Lines { .. }))
            && keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && keystroke.key == "h"
        {
            self.open_find(true, cx);
            self.status =
                tr("替换：输入要找的文字与替换成什么，Enter 替一个，Ctrl+Enter 全部替换").into();
            cx.notify();
            return;
        }

        // Ctrl+F2：给当前行挂 / 摘书签；F8 / Shift+F8：前后跳（O7）。
        if keystroke.modifiers.control && keystroke.key == "f2" {
            return self.toggle_bookmark(cx);
        }
        if matches!(keystroke.key.as_str(), "f8")
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            return self.jump_bookmark(!keystroke.modifiers.shift, cx);
        }
        // 目录列表：↑ / ↓ 选行，空格＝Compare to（和选中的那一行开新比较），回车＝打开 / 展开。
        if self.view == View::Dir
            && !self.rows.is_empty()
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
        {
            match keystroke.key.as_str() {
                "down" => return self.move_cursor(1, cx),
                "up" => return self.move_cursor(-1, cx),
                "space" => {
                    if let Some(ix) = self.cursor_index() {
                        return self.space_compare(ix, cx);
                    }
                }
                "enter" => {
                    if let Some(ix) = self.cursor_index() {
                        let side = self.selected_side.unwrap_or(Side::Left);
                        return self.activate_row(ix, side, gpui::Modifiers::default(), cx);
                    }
                }
                _ => {}
            }
        }

        // Esc：从文件视图退回目录列表（文件对标签页没有目录可回，不动它）。
        if keystroke.key == "escape" {
            if self.view == View::File && !self.pair {
                self.view = View::Dir;
            }
            cx.notify();
        }
    }

    /// 路径框的按键（L1 文本层）：回车开比、Esc 放弃、Tab 换边、Ctrl+V 粘贴。
    fn path_key(
        &mut self,
        keystroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match keystroke.key.as_str() {
            "enter" => {
                // 路径框里回车＝直接开始比较（不再需要「比较」按钮）。
                self.path_anchor = None;
                self.path_backup = None;
                self.editing = None;
                self.start_scan(cx);
            }
            "escape" => {
                self.path_anchor = None;
                self.path_drag = false;
                if let Some((side, saved)) = self.path_backup.take() {
                    *self.path_mut(side) = saved;
                    self.status = tr("已放弃路径修改").into();
                }
                self.editing = None;
                cx.notify();
            }
            // 光标：左右一字符、Home / End 到两头；按住 Shift 就是拉选区。
            "left" | "right" | "home" | "end" => {
                if self.editing.is_none() {
                    return;
                }
                let caret = self.path_caret.min(self.path_chars());
                let to = match keystroke.key.as_str() {
                    "left" => caret.saturating_sub(1),
                    "right" => (caret + 1).min(self.path_chars()),
                    "home" => 0,
                    _ => self.path_chars(),
                };
                self.path_move_caret(to, keystroke.modifiers.shift);
                cx.notify();
            }
            "backspace" => {
                if self.editing.is_some() {
                    self.path_backspace();
                    cx.notify();
                }
            }
            "delete" => {
                if self.editing.is_some() {
                    self.path_delete_forward();
                    cx.notify();
                }
            }
            "tab" => {
                if let Some(side) = self.editing {
                    self.editing = Some(match side {
                        Side::Left => Side::Right,
                        Side::Right => Side::Left,
                    });
                    // 换到另一边就整条选中：直接打字替换，退格清空。
                    self.path_select_all();
                    window.focus(&self.focus, cx);
                    cx.notify();
                }
            }
            _ => {
                let Some(side) = self.editing else {
                    return;
                };
                // Ctrl+V 粘贴：GPUI 没有自带输入框，这里自己接剪贴板。
                if keystroke.modifiers.control || keystroke.modifiers.platform {
                    match keystroke.key.as_str() {
                        "v" => {
                            if let Some(item) = cx.read_from_clipboard()
                                && let Some(text) = item.text()
                            {
                                let one_line = text
                                    .replace("\r\n", "")
                                    .replace(['\r', '\n'], "")
                                    .trim()
                                    .to_string();
                                if !one_line.is_empty() {
                                    self.path_insert(&one_line);
                                    self.status = tr("路径已粘贴 · 回车开始比较").into();
                                    cx.notify();
                                }
                            }
                        }
                        "a" => {
                            self.path_select_all();
                            cx.notify();
                        }
                        "c" | "x" => {
                            // 有选区就只动选区，没选区就整条 —— 跟正常输入框一致。
                            let all = self.path_ref(side).clone();
                            let chars: Vec<char> = all.chars().collect();
                            let picked = match self.path_sel() {
                                Some((start, end)) => chars[start..end].iter().collect::<String>(),
                                None => all.clone(),
                            };
                            if !picked.is_empty() {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(picked));
                                if keystroke.key == "x" {
                                    if self.path_sel().is_some() {
                                        self.path_take_selection();
                                    } else {
                                        self.path_mut(side).clear();
                                        self.path_caret = 0;
                                        self.path_anchor = None;
                                    }
                                }
                                cx.notify();
                            }
                        }
                        _ => {}
                    }
                    return;
                }
                let Some(text) = typed_text(keystroke) else {
                    return;
                };
                self.path_insert(&text);
                cx.notify();
            }
        }
    }

    /// 打开查找条（`with_replace` 时一并展开替换行）。
    fn open_find(&mut self, with_replace: bool, cx: &mut Context<Self>) {
        if !self.find_open {
            self.find_open = true;
            self.find_apply(cx);
        }
        if with_replace {
            self.replace_open = true;
            self.replace_focus = true;
        }
        cx.notify();
    }

    /// 关闭查找条（清掉命中，状态行说一句）。
    fn close_find(&mut self, cx: &mut Context<Self>) {
        self.find_open = false;
        self.replace_open = false;
        self.replace_focus = false;
        self.find_hits.clear();
        self.grid_hits.clear();
        self.status = tr("已关闭查找").into();
        cx.notify();
    }

    /// 查找条的按键（L1 文本层）：它自己的开关、书签键仍然有效，其余归输入框。
    fn find_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        // Ctrl+F 收起、Ctrl+H 展开替换行：都属于查找条自己。
        if keystroke.modifiers.control && keystroke.key == "f" {
            return self.close_find(cx);
        }
        if keystroke.modifiers.control && !keystroke.modifiers.alt && keystroke.key == "h" {
            return self.open_find(true, cx);
        }
        // Ctrl+S 还是保存（在查找条里也不该失灵）。
        if keystroke.modifiers.control && keystroke.key == "s" {
            return self.save_edits(cx);
        }
        // F3 / Shift+F3：不关查找条也能接着跳。
        if keystroke.key.eq_ignore_ascii_case("f3")
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
        {
            let dir = if keystroke.modifiers.shift { -1 } else { 1 };
            return self.find_step(dir, cx);
        }
        // 书签键在查找条开着时也该能用。
        if keystroke.modifiers.control && keystroke.key == "f2" {
            return self.toggle_bookmark(cx);
        }
        if keystroke.key == "f8"
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            return self.jump_bookmark(!keystroke.modifiers.shift, cx);
        }
        match keystroke.key.as_str() {
            "escape" => self.close_find(cx),
            // Tab：在「查找」与「替换」两个框之间换焦点。
            "tab" if self.replace_open => {
                self.replace_focus = !self.replace_focus;
                cx.notify();
            }
            "enter" => {
                if self.replace_focus && self.replace_open {
                    let all = keystroke.modifiers.control;
                    self.replace_hit(all, cx);
                } else {
                    let dir = if keystroke.modifiers.shift { -1 } else { 1 };
                    self.find_step(dir, cx);
                }
            }
            "backspace" => {
                if self.replace_focus && self.replace_open {
                    self.replace_text.pop();
                    cx.notify();
                } else {
                    self.find_text.pop();
                    self.find_apply(cx);
                }
            }
            _ => {
                // Ctrl / Alt 组合键不再往下穿：查找条开着时不许删盘、不许换视图。
                if keystroke.modifiers.control || keystroke.modifiers.alt {
                    return;
                }
                if let Some(text) = typed_text(keystroke) {
                    if self.replace_focus && self.replace_open {
                        for ch in text.chars().filter(|ch| !ch.is_control()) {
                            self.replace_text.push(ch);
                        }
                        cx.notify();
                    } else {
                        for ch in text.chars().filter(|ch| !ch.is_control()) {
                            self.find_text.push(ch);
                        }
                        self.find_apply(cx);
                    }
                }
            }
        }
    }

    /// 预览浮层：直接看某一侧的文件内容，Esc 或点遮罩关闭。
    // ====================================================================
    // ==== 9 路径栏 · 工具栏 · 主页 · 标签栏 · 各类型视图 ====
    // ====================================================================
    fn preview_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(preview) = self.preview.as_ref() else {
            return div().into_any_element();
        };
        let title = SharedString::from(preview.rel.clone());
        let meta = SharedString::from(format!(
            "{}{}{}",
            if preview.binary {
                trs("二进制 · ")
            } else {
                ""
            },
            if preview.encoding.is_empty() {
                String::new()
            } else {
                format!("{} · ", preview.encoding)
            },
            if preview.truncated {
                trf(format!("只显示前 {} 行", preview.shown))
            } else {
                trf(format!("{} 行", preview.shown))
            }
        ));
        let body = SharedString::from(preview.text.clone());

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.55))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(940.0))
                    .max_w_full()
                    .h(px(620.0))
                    .max_h_full()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .border_b_1()
                            .border_color(rgb(BORDER))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_sm()
                                    .text_color(rgb(FG))
                                    .child(title),
                            )
                            .child(div().text_xs().text_color(rgb(DIM)).child(meta))
                            .child(
                                div()
                                    .id("preview-close")
                                    .px_2()
                                    .rounded_md()
                                    .text_xs()
                                    .text_color(rgb(DIM))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                                    .child(tr("关闭"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.preview = None;
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("preview-body")
                            .flex_1()
                            .min_h_0()
                            .p_2()
                            .overflow_scroll()
                            .font_family("Consolas")
                            .text_xs()
                            .text_color(rgb(FG))
                            .child(body),
                    ),
            )
            .into_any_element()
    }

    /// 目录路径的上一层；盘根、UNC 共享根或相对路径没有上一层，返回 None。
    fn go_up(&mut self, side: Side, cx: &mut Context<Self>) {
        let value = match side {
            Side::Left => self.left_path.clone(),
            Side::Right => self.right_path.clone(),
        };
        let Some(parent) = parent_of_dir(&value) else {
            self.status = trf(format!("{} 已经没有上一层", value.trim())).into();
            cx.notify();
            return;
        };
        match side {
            Side::Left => self.left_path = parent.clone(),
            Side::Right => self.right_path = parent.clone(),
        }
        self.status = trf(format!("切到 {parent}")).into();
        self.after_path_change(cx);
    }

    /// 选目录：系统自带的文件夹对话框。
    ///
    /// 对话框一定要丢到**自己起的线程**上去开：
    /// - 不能在界面线程上同步开。`rfd` 会在调用它的线程上跑 `IFileDialog::Show` 的
    ///   模态消息循环，这个时候 gpui 自己的消息泵还在跑；只要有任何排队中的任务
    ///   （比如扫描完成回填）在这个嵌套循环里被派发，就会重入 `App` 撞上
    ///   `RefCell already borrowed`，panic 落在不能 unwind 的地方，进程直接 abort。
    ///   这也正是「点取消 / 打开对话框后应用退出」的真因。
    /// - 也不能用 `cx.background_executor()`。gpui 的工作线程不是 STA 单元，rfd 的
    ///   `init_com` 直接失败，`pick_folder()` 立刻返回 `None`，对话框根本不会出现。
    fn pick_dir(&mut self, side: Side, cx: &mut Context<Self>) {
        let current = match side {
            Side::Left => self.left_path.clone(),
            Side::Right => self.right_path.clone(),
        };
        let trimmed = current.trim();
        let start = if !trimmed.is_empty() && Path::new(trimmed).is_dir() {
            Some(PathBuf::from(trimmed))
        } else {
            None
        };
        self.pick_offscreen(
            cx,
            trs("选择目录"),
            false,
            start,
            move |this, chosen, cx| {
                let picked = chosen.to_string_lossy().to_string();
                match side {
                    Side::Left => this.left_path = picked.clone(),
                    Side::Right => this.right_path = picked.clone(),
                }
                this.status = trf(format!("选到 {picked}")).into();
                this.after_path_change(cx);
                this.chain_next(side, false, cx);
            },
        );
    }

    /// 选一个归档（zip / rar / 7z）当目录一侧来比。
    fn pick_archive(&mut self, side: Side, cx: &mut Context<Self>) {
        let current = match side {
            Side::Left => self.left_path.clone(),
            Side::Right => self.right_path.clone(),
        };
        let trimmed = current.trim();
        let start = Path::new(trimmed);
        let start = if start.is_dir() {
            Some(start.to_path_buf())
        } else {
            start
                .parent()
                .filter(|parent| parent.is_dir())
                .map(|parent| parent.to_path_buf())
        };
        self.pick_offscreen(
            cx,
            trs("选择归档（zip / rar / 7z）"),
            true,
            start,
            move |this, chosen, cx| {
                let picked = chosen.to_string_lossy().to_string();
                match side {
                    Side::Left => this.left_path = picked.clone(),
                    Side::Right => this.right_path = picked.clone(),
                }
                this.status = trf(format!("归档 {picked}")).into();
                this.after_path_change(cx);
                this.chain_next(side, true, cx);
            },
        );
    }

    /// 在独立线程上开一次 rfd 对话框，选完回前台交给 `done`。
    ///
    /// 取消（对话框返回 `None`）时什么都不动，只把状态行恢复成打开之前的内容。
    /// `picking` 挡住连点：对话框开着的时候再点按钮不会再开第二个。
    fn pick_offscreen(
        &mut self,
        cx: &mut Context<Self>,
        title: &'static str,
        archives: bool,
        start: Option<PathBuf>,
        done: impl FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static,
    ) {
        if self.picking {
            return;
        }
        self.picking = true;
        let previous = self.status.clone();
        self.status = if archives {
            tr("正在选择归档…").into()
        } else {
            tr("正在选择目录…").into()
        };
        cx.notify();

        let (tx, rx) = std::sync::mpsc::channel::<Option<PathBuf>>();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title(title);
            if let Some(dir) = start {
                dialog = dialog.set_directory(dir);
            }
            let picked = if archives {
                dialog
                    .add_filter(
                        tr("归档"),
                        &[
                            "zip", "rar", "7z", "tar", "gz", "tgz", "jar", "apk", "war", "docx",
                            "xlsx", "pptx",
                        ],
                    )
                    .pick_file()
            } else {
                dialog.pick_folder()
            };
            tx.send(picked).ok();
        });

        cx.spawn(async move |this, cx| {
            let picked = loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                match rx.try_recv() {
                    Ok(picked) => break Some(picked),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    // 线程没了（不该发生）：当成取消，免得 `picking` 一直卡住。
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break None,
                }
            };
            this.update(cx, |this, cx| {
                this.picking = false;
                match picked {
                    Some(Some(chosen)) => done(this, chosen, cx),
                    // 取消：路径不动，只把状态行恢复。
                    _ => {
                        this.status = previous.clone();
                        this.chain_pick = false;
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// 导出比较报告（M4）：报告格式与命令行同一份，写进用户选的文件里。
    fn export_report(&mut self, cx: &mut Context<Self>) {
        let (left, right) = (
            self.left_path.trim().to_string(),
            self.right_path.trim().to_string(),
        );
        if left.is_empty() || right.is_empty() {
            self.status = tr("两边还没选齐，没有可导出的比较结果").into();
            return cx.notify();
        }
        let source = if self.pair {
            ExportSource::Pair {
                left: PathBuf::from(left),
                right: PathBuf::from(right),
            }
        } else if self.session.is_some() {
            ExportSource::Dir {
                left: PathBuf::from(left),
                right: PathBuf::from(right),
            }
        } else {
            self.status = tr("先比较一对文件或两个目录，再来导出报告").into();
            return cx.notify();
        };
        let opts = self.diff_opts();
        let job = ExportJob {
            source,
            opts,
            context: self.context,
        };
        let start = PathBuf::from(self.left_path.trim());
        let name = tr("比较报告.html");
        self.run_dialog(
            cx,
            "正在选择报告的保存位置…",
            move || {
                let mut dialog = rfd::FileDialog::new()
                    .set_title("导出比较报告")
                    .set_file_name(name)
                    .add_filter("HTML", &["html"])
                    .add_filter("CSV", &["csv"])
                    .add_filter("JSON", &["json"]);
                let dir = if start.is_dir() {
                    Some(start.clone())
                } else {
                    start.parent().map(|parent| parent.to_path_buf())
                };
                if let Some(dir) = dir.filter(|dir| dir.is_dir()) {
                    dialog = dialog.set_directory(dir);
                }
                dialog.save_file()
            },
            move |this, path, cx| this.start_export(job, path, cx),
        );
    }

    /// 报告在后台算、后台写：目录报告要整棵树扫一遍，不能占界面线程。
    fn start_export(&mut self, job: ExportJob, path: PathBuf, cx: &mut Context<Self>) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.exporting = Some(cancel.clone());
        self.status = trf(format!("正在导出报告到 {}", path.display())).into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let cancel_for_job = cancel.clone();
            let path_for_job = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { build_report(&job, &path_for_job, &cancel_for_job) })
                .await;
            this.update(cx, |this, cx| {
                this.exporting = None;
                this.status = match result {
                    Ok(text) => match std::fs::write(&path, text.as_bytes()) {
                        Ok(()) => trf(format!("报告已导出到 {}", path.display())).into(),
                        Err(err) => trf(format!("报告写不进去：{err}")).into(),
                    },
                    Err(ReportError::Canceled) => tr("已取消导出报告").into(),
                    Err(ReportError::Failed(message)) => trf(format!("导出失败：{message}")).into(),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 在独立线程上开一个对话框，选完回前台交给 `done`（Esc / 取消只恢复状态行）。
    ///
    /// 和 [`Self::pick_offscreen`] 同一套原因：`rfd` 必须是 STA 线程、且不能在界面
    /// 线程上跑自己的模态循环。
    fn run_dialog<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        busy: &'static str,
        open: impl FnOnce() -> Option<T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.picking {
            return;
        }
        self.picking = true;
        let previous = self.status.clone();
        self.status = tr(busy).into();
        cx.notify();

        let (tx, rx) = std::sync::mpsc::channel::<Option<T>>();
        std::thread::spawn(move || {
            tx.send(open()).ok();
        });

        cx.spawn(async move |this, cx| {
            let picked = loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                match rx.try_recv() {
                    Ok(picked) => break picked,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break None,
                }
            };
            this.update(cx, |this, cx| {
                this.picking = false;
                match picked {
                    Some(value) => done(this, value, cx),
                    _ => {
                        this.status = previous.clone();
                        this.chain_pick = false;
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// 主页「比较文件夹 / 比较归档」的连选：一侧选完，另一侧还空着就接着开对话框。
    fn chain_next(&mut self, done: Side, archives: bool, cx: &mut Context<Self>) {
        if !self.chain_pick {
            return;
        }
        let other = match done {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let other_empty = match other {
            Side::Left => self.left_path.trim().is_empty(),
            Side::Right => self.right_path.trim().is_empty(),
        };
        if !other_empty {
            self.chain_pick = false;
            return;
        }
        if archives {
            self.pick_archive(other, cx);
        } else {
            self.pick_dir(other, cx);
        }
    }

    /// 改完一侧路径后：另一侧也有路径就直接比较，否则只更新界面。
    fn after_path_change(&mut self, cx: &mut Context<Self>) {
        self.clear_selection();
        self.file = None;
        if !self.left_path.trim().is_empty() && !self.right_path.trim().is_empty() {
            self.start_scan(cx);
        } else {
            cx.notify();
        }
    }

    fn path_field(&self, side: Side, label: &str, cx: &mut Context<Self>) -> AnyElement {
        let value = match side {
            Side::Left => self.left_path.clone(),
            Side::Right => self.right_path.clone(),
        };
        let active = self.editing == Some(side);
        // 焦点侧（UX-07）：没在输入时也给一道淡蓝描边，一眼看出 F2 会落在哪一栏。
        let focused = !active && self.focus_side == Some(side);
        let empty = value.trim().is_empty();
        // 不编辑时按尾部截断，省宽度；编辑时由下面的字符窗口决定显示哪一段。
        let shown = if empty {
            trf(format!("{label}：点击后输入、粘贴路径，回车比较"))
        } else {
            tail_path(&value, PATH_FIELD_CHARS)
        };
        let can_up = parent_of_dir(&value).is_some();
        let color = if empty && !active { DIM } else { FG };

        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .child({
                        // 编辑时按字符窗口显示：光标永远留在框里，长路径自己往左让位。
                        let chars: Vec<char> = value.chars().collect();
                        let len = chars.len();
                        let caret = if active {
                            self.path_caret.min(len)
                        } else {
                            len
                        };
                        let sel = if active { self.path_sel() } else { None };
                        let slot = if side == Side::Left { 0 } else { 1 };
                        let cap = PATH_FIELD_CHARS;
                        let (from, to) = if active {
                            path_window(len, caret, cap)
                        } else {
                            (0, len)
                        };
                        self.path_shift.borrow_mut()[slot] = from;
                        let slice = |a: usize, b: usize| -> String {
                            chars[a.min(len)..b.min(len)].iter().collect()
                        };
                        let text = |s: String| div().child(SharedString::from(s));
                        let caret_bar = || {
                            div()
                                .w(px(1.5))
                                .h(px(13.0))
                                .flex_shrink_0()
                                .bg(rgb(ACCENT))
                                .into_any_element()
                        };
                        let mut line = div().flex().items_center().min_w_0();
                        if active {
                            match sel {
                                Some((a, b)) => {
                                    let (a, b) = (a.clamp(from, to), b.clamp(from, to));
                                    if from < a {
                                        line = line.child(text(slice(from, a)));
                                    }
                                    if a < b {
                                        line = line.child(
                                            div()
                                                .flex_shrink_0()
                                                .bg(rgb(ACCENT))
                                                .child(SharedString::from(slice(a, b))),
                                        );
                                    }
                                    if b < to {
                                        line = line.child(text(slice(b, to)));
                                    }
                                }
                                None => {
                                    if from < caret {
                                        line = line.child(text(slice(from, caret)));
                                    }
                                    line = line.child(caret_bar());
                                    if caret < to {
                                        line = line.child(text(slice(caret, to)));
                                    }
                                }
                            }
                        } else if empty {
                            line = line.child(
                                div()
                                    .text_color(rgb(DIM))
                                    .child(SharedString::from(shown.clone())),
                            );
                        } else {
                            line = line.child(SharedString::from(shown.clone()));
                        }
                        let store = self.path_bounds.clone();
                        div()
                            .id(if side == Side::Left {
                                "left-field"
                            } else {
                                "right-field"
                            })
                            // 自适应宽度：左右两组各占半栏，两框永远一样宽；
                            // 不编辑时按尾部截断，编辑时按字符窗口横向滚动。
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(if active {
                                ACCENT
                            } else if focused {
                                0x3d5f8f
                            } else {
                                BORDER
                            }))
                            .bg(rgb(if active { FIELD_ACTIVE } else { FIELD }))
                            .text_sm()
                            .text_color(rgb(color))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .when(!active, |el| el.text_ellipsis())
                            .cursor_text()
                            .relative()
                            .child(line)
                            // 渲染时记下这个框的位置：点进去才能把光标落到点中的字符上。
                            .child(
                                gpui::canvas(
                                    move |bounds, _window, _cx| {
                                        store.borrow_mut()[slot] = Some(bounds);
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .top_0()
                                .left_0()
                                .w_full()
                                .h_full(),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(
                                    move |this, event: &gpui::MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        let was_active = this.editing == Some(side);
                                        if !was_active {
                                            let current = this.path_ref(side).clone();
                                            this.path_backup = Some((side, current));
                                            this.editing = Some(side);
                                        }
                                        this.filtering = false;
                                        let col = this.path_col_at(window, side, event.position.x);
                                        let len = this.path_ref(side).chars().count();
                                        if event.click_count >= 2 {
                                            // 双击＝整条选中（复制 / 粘贴整段路径）。
                                            this.path_select_all();
                                            this.path_drag = false;
                                        } else if event.modifiers.shift
                                            && was_active
                                            && this.path_anchor.is_some()
                                        {
                                            this.path_caret = col.min(len);
                                            this.path_drag = true;
                                        } else {
                                            // 单击落光标（不再是「整条选中」），按住可以划选。
                                            this.path_caret = col.min(len);
                                            this.path_anchor = Some(this.path_caret);
                                            this.path_drag = true;
                                        }
                                        window.focus(&this.focus, cx);
                                        cx.notify();
                                    },
                                ),
                            )
                            .on_mouse_move(cx.listener(
                                move |this, event: &gpui::MouseMoveEvent, window, cx| {
                                    if !this.path_drag || this.editing != Some(side) {
                                        return;
                                    }
                                    let col = this.path_col_at(window, side, event.position.x);
                                    if this.path_caret == col {
                                        return;
                                    }
                                    this.path_caret = col;
                                    cx.notify();
                                },
                            ))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _event: &gpui::MouseUpEvent, _window, cx| {
                                    if this.path_drag {
                                        this.path_drag = false;
                                        cx.notify();
                                    }
                                }),
                            )
                    })
                    .child(glyph_button(
                        "icons/up.svg",
                        if side == Side::Left {
                            "left-up"
                        } else {
                            "right-up"
                        },
                        trs("上一层"),
                        false,
                        can_up,
                        move |this, cx| this.go_up(side, cx),
                        cx,
                    ))
                    .child(glyph_button(
                        "icons/folder.svg",
                        if side == Side::Left {
                            "left-pick"
                        } else {
                            "right-pick"
                        },
                        trs("选择文件夹"),
                        false,
                        true,
                        move |this, cx| this.pick_dir(side, cx),
                        cx,
                    ))
                    .child(glyph_button(
                        "icons/archive.svg",
                        if side == Side::Left {
                            "left-archive"
                        } else {
                            "right-archive"
                        },
                        trs("比较归档（zip / rar / 7z）"),
                        false,
                        true,
                        move |this, cx| this.pick_archive(side, cx),
                        cx,
                    )),
            )
            .into_any_element()
    }

    /// 第一行：左右两条路径，各占一半；「比较 / 交换」挪到下面那条工具栏的最右端。
    fn toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_1p5()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                // 严格 50/50：两组都 flex_1 + basis 0，中间只隔 gap，没有多余的占位块。
                div()
                    .flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .child(self.path_field(Side::Left, trs("左侧"), cx))
                    .child(self.path_field(Side::Right, trs("右侧"), cx)),
            )
            .into_any_element()
    }

    /// 第二行：唯一的工具栏。按当前比较对象换按钮组（目录 / 文件），
    /// 按钮是图标 + 悬停提示，动作文字不再占宽度。
    fn main_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        // 窗口一窄，按钮组比一行还宽。早先这里是固定 42 px + 不换行，超出的按钮被
        // 直接裁掉（「使两侧相同」整颗看不见）；现在让按钮组自己换行，行高随之长高。
        let mut bar = div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .min_h(px(42.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(0x181b21));
        bar = match self.view {
            View::Dir => bar.child(self.dir_toolbar(cx)),
            View::File => bar.child(self.file_toolbar(window, cx)),
        };
        bar.into_any_element()
    }

    /// 窗口底部状态栏：结果摘要和操作提示都放这，不跟工具栏抢宽度。
    fn status_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        // 审阅进度（R1-3）：还剩几处、已经处理几处，一直挂在状态栏右端。
        let progress = self.review_total.filter(|total| *total > 0).map(|total| {
            let remaining = self.all_hunks().len().min(total);
            trf(format!(
                "已处理 {}/{total} 处 · 剩 {remaining}",
                total - remaining
            ))
        });
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .h(px(24.0))
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(0x181b21))
            .text_xs()
            .text_color(rgb(DIM))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.status.clone()),
            )
            .when_some(progress, |bar, text| {
                // 点一下就是差异列表（UX-04）：审阅进度旁边最自然的入口，不用再占工具栏。
                bar.child(
                    div()
                        .id("review-capsule")
                        .flex_shrink_0()
                        .px_2()
                        .rounded_sm()
                        .bg(rgb(FIELD))
                        .text_color(rgb(ACCENT))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(0x232833)))
                        .child(SharedString::from(text))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.diff_list_open = true;
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    /// 目录视图的按钮组：只出按钮，底色和分隔交给 main_toolbar 排。
    fn dir_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        // 扁平视图里没有可展开的行，展开 / 折叠按钮自然也就不该亮。
        let expandable = !self.flat && self.rows.iter().any(|row| row.is_dir);
        // 复制 / 移动只朝一个方向：点的是左栏就向右送，点的是右栏就向左送。
        let row = self.selected_row();
        let in_left = row
            .as_ref()
            .is_some_and(|row| row.verdict != Verdict::RightOnly);
        let in_right = row
            .as_ref()
            .is_some_and(|row| row.verdict != Verdict::LeftOnly);
        let toward_right = match self.selected_side {
            Some(Side::Right) => false,
            Some(Side::Left) => true,
            None => in_left,
        };

        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .flex_1()
            .min_w_0();
        // 上次没做完的整批搬运（R4）：接着传 / 丢掉，两枚都摆出来。
        if let Some(journal) = &self.resume {
            let verb = match journal.kind {
                transfer_journal::Kind::Copy => tr("复制"),
                transfer_journal::Kind::Move => tr("移动"),
            };
            let resume = trf(format!("继续上次的{verb}（剩 {} 项）", journal.left()));
            let pill = |id: &'static str, text: SharedString, accent: bool| {
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .px_2()
                    .h(px(26.0))
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if accent { ACCENT } else { BORDER }))
                    .bg(rgb(FIELD))
                    .text_xs()
                    .text_color(rgb(if accent { ACCENT } else { FG }))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(text)
            };
            bar = bar
                .child(
                    pill("resume-transfer", resume.into(), true).on_click(
                        cx.listener(|this, _event, _window, cx| this.resume_transfer(cx)),
                    ),
                )
                .child(
                    pill("discard-transfer", trs("丢掉").into(), false).on_click(cx.listener(
                        |this, _event, _window, cx| {
                            this.discard_transfer(cx);
                        },
                    )),
                );
        }
        // 显示范围（全部 / 仅差异 / 仅相同 …）：值型下拉，保留文字。
        bar = bar.child(
            div()
                .id("dir-filter")
                .flex()
                .items_center()
                .gap_1()
                .flex_shrink_0()
                .px_2()
                .h(px(26.0))
                .rounded_md()
                .border_1()
                .border_color(rgb(if self.filter_menu.is_some() {
                    ACCENT
                } else {
                    BORDER
                }))
                .bg(rgb(FIELD))
                .text_xs()
                .text_color(rgb(FG))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                .child(gpui::svg().path("icons/filter.svg").w(px(13.0)).h(px(13.0)))
                .child(SharedString::from(format!("{} ▾", self.filter.label())))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                        this.filter_menu =
                            Some((f32::from(event.position.x), f32::from(event.position.y)));
                        cx.notify();
                    }),
                ),
        );
        bar = bar
            .child(self.filter_box(cx))
            .child(sep())
            // 比较规则：智能（默认）/ 快速 / 校验和 / 强校验。选了就记住，下次开新目录照旧。
            .child(
                div()
                    .id("dir-rule")
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_shrink_0()
                    .px_2()
                    .h(px(26.0))
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if self.rule_menu.is_some() {
                        ACCENT
                    } else {
                        BORDER
                    }))
                    .bg(rgb(FIELD))
                    .text_xs()
                    .text_color(rgb(FG))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(SharedString::from(trf(format!(
                        "规则：{} ▾",
                        self.rule.label()
                    ))))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                            this.rule_menu =
                                Some((f32::from(event.position.x), f32::from(event.position.y)));
                            cx.notify();
                        }),
                    ),
            )
            // 扫描 / 校验在后台跑；按钮会一闪一闪地告诉你「还在跑」，
            // 点它就停掉后续的目录与内容比较，已经扫出来的行全留着（r37）。
            .when(self.busy, |bar| bar.child(self.scan_button(cx)))
            .when(!self.flat, |bar| {
                bar.child(glyph_button(
                    "icons/expand.svg",
                    "dir-expand-all",
                    trs("全部展开"),
                    false,
                    expandable,
                    |this, cx| this.expand_all(cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/collapse.svg",
                    "dir-collapse",
                    trs("全部折叠"),
                    false,
                    !self.expanded.is_empty(),
                    |this, cx| this.collapse_all(cx),
                    cx,
                ))
            })
            .child(glyph_button(
                "icons/refresh.svg",
                "dir-refresh",
                self.tip(trs("重新比较"), "refresh"),
                false,
                self.session.is_some(),
                |this, cx| this.start_scan(cx),
                cx,
            ))
            .child(glyph_button(
                "icons/swap.svg",
                "dir-swap",
                trs("交换左右"),
                false,
                true,
                |this, cx| this.swap_sides(cx),
                cx,
            ))
            // 导出报告（M4）：整棵目录树出一份，格式看保存时的扩展名。
            .child(glyph_button(
                "icons/doc.svg",
                "dir-export",
                trs("导出比较报告"),
                false,
                self.session.is_some() && self.exporting.is_none(),
                |this, cx| this.export_report(cx),
                cx,
            ))
            .child(sep())
            // 扁平视图：不展开树，所有文件按相对路径铺成一列（BC 的 Flat View）。
            .child(seg_text(
                tr("扁平"),
                "dir-flat",
                self.flat,
                |this, cx| {
                    this.flat = !this.flat;
                    this.rebuild_rows();
                    this.remember_rules();
                    cx.notify();
                },
                cx,
            ));
        if in_left && toward_right {
            bar = bar
                .child(glyph_button(
                    "icons/copy-right.svg",
                    "op-copy-right",
                    trs("复制到右侧"),
                    false,
                    true,
                    |this, cx| this.run_op(Action::CopyToRight, cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/move-right.svg",
                    "op-move-right",
                    trs("移动到右侧"),
                    false,
                    true,
                    |this, cx| this.run_op(Action::MoveToRight, cx),
                    cx,
                ));
        } else if in_right && !toward_right {
            bar = bar
                .child(glyph_button(
                    "icons/copy-left.svg",
                    "op-copy-left",
                    trs("复制到左侧"),
                    false,
                    true,
                    |this, cx| this.run_op(Action::CopyToLeft, cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/move-left.svg",
                    "op-move-left",
                    trs("移动到左侧"),
                    false,
                    true,
                    |this, cx| this.run_op(Action::MoveToLeft, cx),
                    cx,
                ));
        }
        bar = bar
            .child(sep())
            .child(glyph_button(
                "icons/plus.svg",
                "op-new-folder",
                trs("新建文件夹"),
                false,
                true,
                |this, cx| this.open_new_folder(None, cx),
                cx,
            ))
            .child(glyph_button(
                "icons/pencil.svg",
                "op-rename",
                trs("重命名"),
                false,
                self.selected.is_some(),
                |this, cx| this.open_rename(None, cx),
                cx,
            ))
            .child(glyph_button(
                "icons/trash.svg",
                "op-delete",
                trs("删除到回收站"),
                false,
                true,
                |this, cx| this.run_op(Action::Delete, cx),
                cx,
            ))
            .child(glyph_button(
                "icons/eye.svg",
                "op-preview",
                trs("预览"),
                false,
                true,
                |this, cx| this.run_op(Action::Preview, cx),
                cx,
            ))
            .child(sep())
            .child(glyph_button(
                "icons/undo.svg",
                "op-undo",
                self.tip(trs("撤销"), "undo"),
                false,
                self.ops.can_undo(),
                |this, cx| this.undo(cx),
                cx,
            ))
            .child(glyph_button(
                "icons/redo.svg",
                "op-redo",
                self.tip(trs("重做"), "redo"),
                false,
                self.ops.can_redo(),
                |this, cx| this.redo(cx),
                cx,
            ));
        if self.archive_mode() {
            bar = bar.child(
                div()
                    .px_2()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .rounded_md()
                    .bg(rgb(FIELD))
                    .text_xs()
                    .text_color(rgb(MINOR))
                    .child(SharedString::from(trf(format!(
                        "归档可写 · {}",
                        self.archive_side_label()
                    )))),
            );
        }
        if self.archive_busy() || self.archive_run.is_some() {
            bar = bar.child(self.archive_progress(cx));
        }
        bar.into_any_element()
    }

    /// 文件视图的按钮组：差异导航 + 显示过滤 + 整份复制，全部图标化。
    fn file_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let lines_view = matches!(self.file, Some(FileView::Lines { .. }));
        let kind = self
            .file
            .as_ref()
            .map(|view| trf(view.kind_label().to_string()))
            .unwrap_or_else(|| trs("文件").to_string());
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .flex_1()
            .min_w_0();
        bar = bar
            .child(
                div()
                    .px_1()
                    .min_w_0()
                    .max_w(px(240.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_sm()
                    .text_color(rgb(FG))
                    .child(SharedString::from(
                        self.selected
                            .clone()
                            .unwrap_or_else(|| tr("文件").to_string()),
                    )),
            )
            .child(
                div()
                    .px_1()
                    .flex_shrink_0()
                    .rounded_md()
                    .bg(rgb(FIELD))
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(kind)),
            )
            // 比较方式（UX-56）：默认「自动」按扩展名挑；用户觉得挑错了（比如想看
            // .json 的原文、或拿十六进制看一遍），在这里换成别的档，改的是这个扩展名
            // 的默认，立刻重读这一对。
            .child({
                let rule = self.pair_rule();
                let ext = self.pair_ext();
                let tip = match &ext {
                    Some(ext) => trf(format!("{} 文件按「{}」比较", ext, rule.label())),
                    None => trs("按扩展名挑比较方式").to_string(),
                };
                div()
                    .id("file-rule")
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_shrink_0()
                    .px_2()
                    .h(px(26.0))
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if self.file_rule_menu.is_some() {
                        ACCENT
                    } else {
                        BORDER
                    }))
                    .bg(rgb(FIELD))
                    .text_xs()
                    .text_color(rgb(FG))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .tooltip(move |_window, cx| {
                        cx.new(|_| Hint {
                            text: SharedString::from(tip.clone()),
                        })
                        .into()
                    })
                    .child(SharedString::from(trf(format!("规则：{} ▾", rule.label()))))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                            this.file_rule_menu =
                                Some((f32::from(event.position.x), f32::from(event.position.y)));
                            cx.notify();
                        }),
                    )
            })
            .child(sep());
        // 键位速查入口放在最左边：工具栏右端早就挤满，塞在末尾会被裁掉看不见。
        // 键位本身走 F1，这个「?」只是给不知道 F1 的人一条路。
        bar = bar.child(
            div()
                .id("help-btn")
                .w(px(22.0))
                .h(px(24.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .text_xs()
                .text_color(rgb(DIM))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(FIELD_ACTIVE)).text_color(rgb(FG)))
                .tooltip(|_window, cx| {
                    cx.new(|_| Hint {
                        text: tr("键位速查（F1）").into(),
                    })
                    .into()
                })
                .child("?")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.help_open = true;
                        cx.notify();
                    }),
                ),
        );

        if lines_view {
            bar = bar
                .child(glyph_button(
                    "icons/prev.svg",
                    "prev-diff",
                    self.tip(trs("上一处差异"), "prev_diff"),
                    false,
                    true,
                    |this, cx| this.jump_line(false, cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/next.svg",
                    "next-diff",
                    self.tip(trs("下一处差异"), "next_diff"),
                    false,
                    true,
                    |this, cx| this.jump_line(true, cx),
                    cx,
                ))
                // 导出报告（M4）：和命令行同一份 HTML / CSV，行级差异也能存档。
                .child(glyph_button(
                    "icons/doc.svg",
                    "file-export",
                    trs("导出比较报告"),
                    false,
                    self.exporting.is_none(),
                    |this, cx| this.export_report(cx),
                    cx,
                ))
                .child(sep());
            // 行比半栏宽时给一组横向移动：整段文字左右平移，行号列和中线都不动。
            if self.max_x_shift() > 0.0 || self.x_shift > 0.0 {
                bar = bar
                    .child(seg_text(
                        "◀",
                        "x-left",
                        false,
                        |this, cx| this.shift_x(-160.0, cx),
                        cx,
                    ))
                    .child(seg_text(
                        "▶",
                        "x-right",
                        false,
                        |this, cx| this.shift_x(160.0, cx),
                        cx,
                    ))
                    .child(
                        // 宽度写死：格数从一位变三位时按钮不能跟着左右漂，否则连点会点到邻居。
                        div()
                            .w(px(58.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_center()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(trf(format!(
                                "第 {} 格",
                                (self.x_shift / 7.9) as usize
                            )))),
                    )
                    .child(seg_text(
                        "⟲",
                        "x-reset",
                        self.x_shift > 0.0,
                        |this, cx| this.shift_x(-1.0e9, cx),
                        cx,
                    ))
                    .child(sep());
            }
            for (filter, id) in [
                (LineFilter::All, "lf-all"),
                (LineFilter::Diff, "lf-diff"),
                (LineFilter::Same, "lf-same"),
            ] {
                bar = bar.child(seg_text(
                    filter.label(),
                    id,
                    self.line_filter == filter,
                    move |this, cx| {
                        this.line_filter = filter;
                        this.line_focus = 0;
                        // 记住这次的选择：下一份文件比较、下次启动都按它来。
                        this.persist();
                        cx.notify();
                    },
                    cx,
                ));
            }
            bar = bar
                .child(sep())
                .child(glyph_button(
                    "icons/sections.svg",
                    "sections-toggle",
                    trs("分段显示差异"),
                    self.sections_on,
                    true,
                    |this, cx| {
                        this.sections_on = !this.sections_on;
                        this.line_focus = 0;
                        cx.notify();
                    },
                    cx,
                ))
                .child(glyph_button(
                    "icons/numbers.svg",
                    "line-numbers",
                    trs("显示行号"),
                    self.show_numbers,
                    true,
                    |this, cx| {
                        this.show_numbers = !this.show_numbers;
                        cx.notify();
                    },
                    cx,
                ))
                .child(glyph_button(
                    "icons/syntax.svg",
                    "syntax-toggle",
                    trs("语法着色"),
                    self.syntax,
                    true,
                    |this, cx| {
                        this.syntax = !this.syntax;
                        this.lang_menu = None;
                        cx.notify();
                    },
                    cx,
                ));
            // 上下文行数：3 → 5 → 10 → 0（不留上下文）→ 3，点一下换一个。
            // 宽度写死 96px：不然「上下文 3」和「上下文 10」不一样宽，连着点点到的地方会跑。
            if self.sections_on {
                bar = bar.child(
                    div()
                        .id("ctx-cycle")
                        .w(px(96.0))
                        .justify_center()
                        .h(px(26.0))
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(if self.context != SECTION_CONTEXT {
                            ACCENT
                        } else {
                            BORDER
                        }))
                        .bg(rgb(FIELD))
                        .text_xs()
                        .text_color(rgb(FG))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                        .child(SharedString::from(trf(format!(
                            "上下文 {} ⟳",
                            self.context
                        ))))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.cycle_context(cx)),
                        ),
                );
            }

            // 语言下拉：值是状态不是动作，保持文字 + 小三角。
            let auto = self.lang_override.is_none();
            let auto_label = match self.selected.as_deref() {
                Some(rel) => trf(format!(
                    "自动（{}）",
                    highlight::lang_of(Path::new(rel)).label()
                )),
                None => tr("自动").to_string(),
            };
            let lang_label = self
                .lang_override
                .map(|lang| lang.label().to_string())
                .unwrap_or(auto_label);
            bar = bar.child(
                div()
                    .id("lang-menu-button")
                    .px_2()
                    .h(px(26.0))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if self.lang_menu.is_some() {
                        ACCENT
                    } else {
                        BORDER
                    }))
                    .bg(rgb(FIELD))
                    .text_xs()
                    .text_color(rgb(if auto && self.syntax { DIM } else { FG }))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(SharedString::from(format!("{lang_label} ▾")))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                            this.lang_menu =
                                Some((f32::from(event.position.x), f32::from(event.position.y)));
                            cx.notify();
                        }),
                    ),
            );
            // 对齐算法：点一下换下一个（标准 → Myers → Patience），当前文件立刻按新算法重算。
            bar = bar.child(
                div()
                    .id("align-cycle")
                    .px_2()
                    .h(px(26.0))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(FIELD))
                    .text_xs()
                    .text_color(rgb(FG))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(SharedString::from(trf(format!(
                        "对齐 {} ⟳",
                        self.align.label()
                    ))))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| this.cycle_align(cx)),
                    ),
            );
            // 比较规则：忽略空白 / 忽略大小写（开着时键名点亮），以及「次要差异
            // 按相同行显示」——BC 那套「重要 / 不重要 + 一键忽略」的界面侧。
            let rule_toggle = |id: &'static str, label: String, on: bool| {
                div()
                    .id(id)
                    .px_2()
                    .h(px(26.0))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if on { ACCENT } else { BORDER }))
                    .bg(rgb(if on { FIELD_ACTIVE } else { FIELD }))
                    .text_xs()
                    .text_color(rgb(if on { FG } else { DIM }))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(SharedString::from(label))
            };
            bar = bar.child(
                rule_toggle("ignore-ws", tr("忽略空白").to_string(), self.ignore_ws).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| this.toggle_ignore_ws(cx)),
                ),
            );
            bar = bar.child(
                rule_toggle(
                    "ignore-case",
                    tr("忽略大小写").to_string(),
                    self.ignore_case,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| this.toggle_ignore_case(cx)),
                ),
            );
            bar = bar.child(
                rule_toggle(
                    "ignore-minor",
                    tr("忽略次要差异").to_string(),
                    self.ignore_minor,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| this.toggle_ignore_minor(cx)),
                ),
            );
            bar = bar.child(
                rule_toggle(
                    "ignore-lines",
                    match &self.ignore_lines {
                        Some(rules) => trf(format!("忽略行 {}", rules.len())),
                        None => tr("忽略行规则").to_string(),
                    },
                    self.ignore_lines.is_some(),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| this.open_lines_rules(cx)),
                ),
            );
            bar = bar.child(
                rule_toggle("wrap", tr("自动换行").to_string(), self.wrap).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| this.toggle_wrap(cx)),
                ),
            );
            if self.current_is_html() {
                bar = bar.child(
                    rule_toggle("html-text", tr("HTML 文本").to_string(), self.html_text)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.toggle_html_text(cx)),
                        ),
                );
            }
            if self.current_is_table() {
                // 表格对齐（O5）：一个开关 + 一个「主键 / 容差」入口，点开才输入。
                bar = bar.child(
                    rule_toggle("table-mode", tr("表格对齐").to_string(), self.table_mode)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.toggle_table_mode(cx)),
                        ),
                );
                // 工具栏这一行的宽度早就用满了（再多一个字就被窗口右边裁掉），
                // 所以「看第几张工作表」不在这儿加控件：切换在弹层里，
                // 当前看的是哪张写在底部状态栏摘要里。
                let summary = trf(format!(
                    "主键 {} · 容差 {}{}{}{}",
                    self.table_key + 1,
                    if self.table_tolerance > 0.0 {
                        format!("{}", self.table_tolerance)
                    } else {
                        "0".to_string()
                    },
                    match parse_table_map(&self.table_map_text).len() {
                        0 => String::new(),
                        n => trf(format!(" · 映射 {n} 对")),
                    },
                    match parse_table_hidden(&self.table_hidden_text).len() {
                        0 => String::new(),
                        n => trf(format!(" · 忽略 {} 列", n)),
                    },
                    match parse_table_precision(&self.table_prec_text) {
                        None => String::new(),
                        Some(places) => trf(format!(" · {} 位小数判等", places)),
                    }
                ));
                bar = bar.child(
                    div()
                        .id("table-settings")
                        .px_2()
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .text_xs()
                        .text_color(rgb(if self.table_mode { FG } else { DIM }))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                        .child(SharedString::from(format!("{summary} ▾")))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, window, cx| {
                                this.open_table_settings(cx);
                                window.focus(&this.focus, cx);
                                cx.notify();
                            }),
                        ),
                );
                // 工作簿不止一张表时，才出这条切换：`‹ 表 2/3 · Orders ›`。
            }
            if !self.open_gaps.is_empty() {
                let gaps = self.open_gaps.len();
                bar = bar.child(
                    div()
                        .id("gaps-reset")
                        .px_2()
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .text_xs()
                        .text_color(rgb(DIM))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                        .child(SharedString::from(trf(format!("收起全部 {gaps} 段"))))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.close_gaps(cx)),
                        ),
                );
            }
        }

        // 网格视图的横向移动：和文本视图那组 ◀ ▶ 同一位置、同一手感。
        // 网格底部那条只当进度指示（那一层的点击会被列表吃掉），按钮才是能按的入口。
        if !lines_view && matches!(self.file, Some(FileView::Grid(_))) {
            let cols = self.grid_cols_now();
            let half = ((f32::from(window.viewport_size().width) - 1.0) / 2.0).max(320.0);
            if self.grid_max_x(&cols, half) > 0.0 {
                // ◀ ▶ 一列一步（按当前左边缘那一列的宽度），比固定 160 px 好对位（BUG-21）。
                let (first, last) = self.grid_visible_range(&cols, half);
                let step = cols.get(first.saturating_sub(1)).copied().unwrap_or(160.0);
                bar = bar
                    .child(sep())
                    .child(seg_text(
                        "◀",
                        "grid-x-left",
                        false,
                        move |this, cx| this.shift_grid_x(-step, cx),
                        cx,
                    ))
                    .child(seg_text(
                        "▶",
                        "grid-x-right",
                        false,
                        move |this, cx| this.shift_grid_x(step, cx),
                        cx,
                    ))
                    .child(
                        div()
                            .w(px(96.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_center()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(if first == last {
                                trf(format!("第 {first} 栏 / 共 {} 栏", cols.len()))
                            } else {
                                trf(format!("第 {first}–{last} 栏 / 共 {} 栏", cols.len()))
                            })),
                    )
                    .child(seg_text(
                        "⟲",
                        "grid-x-reset",
                        self.grid_x > 0.0,
                        |this, cx| this.shift_grid_x(-1.0e9, cx),
                        cx,
                    ));
            }
        }

        bar = bar.child(sep());
        // 整份复制：按选中的那半栏决定方向，只给一个按钮。
        if self.selected.is_some() || self.pair {
            let row = self.selected_row();
            let in_left = self.pair
                || row
                    .as_ref()
                    .is_some_and(|row| row.verdict != Verdict::RightOnly);
            let in_right = self.pair
                || row
                    .as_ref()
                    .is_some_and(|row| row.verdict != Verdict::LeftOnly);
            let toward_right = match self.selected_side {
                Some(Side::Right) => false,
                Some(Side::Left) => true,
                None => in_left,
            };
            let copyable = !matches!(self.file, Some(FileView::Note(_)));
            if copyable && in_left && toward_right {
                bar = bar.child(glyph_button(
                    "icons/copy-right.svg",
                    "copy-whole-right",
                    self.tip(trs("整份复制到右侧"), "adopt_right"),
                    false,
                    true,
                    |this, cx| this.copy_whole(true, cx),
                    cx,
                ));
            }
            if copyable && in_right && !toward_right {
                bar = bar.child(glyph_button(
                    "icons/copy-left.svg",
                    "copy-whole-left",
                    self.tip(trs("整份复制到左侧"), "adopt_left"),
                    false,
                    true,
                    |this, cx| this.copy_whole(false, cx),
                    cx,
                ));
            }
            // 「使两侧相同」：把当前这一侧的内容铺到对面。一次会动很多行，先点一次
            // 只算范围并换成确认态，第二下才写——不给「手一抖整份覆盖」的机会。
            if copyable && lines_view {
                let from = match self.selected_side {
                    Some(Side::Right) => Side::Right,
                    _ => Side::Left,
                };
                let target = if from == Side::Left {
                    tr("右")
                } else {
                    tr("左")
                };
                let pending = matches!(self.sync_pending, Some(pending) if pending.from == from);
                let count = self.all_hunks().len();
                let label = if pending {
                    trf(format!("确认写入 {count} 处 →{target}"))
                } else {
                    trf(format!("使两侧相同 →{target}"))
                };
                bar = bar.child(
                    div()
                        .id("sync-all")
                        .px_2()
                        .h(px(26.0))
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(if pending { ACCENT } else { BORDER }))
                        .bg(rgb(if pending { FIELD_ACTIVE } else { FIELD }))
                        .text_xs()
                        .text_color(rgb(if count == 0 { DIM } else { FG }))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                        .child(SharedString::from(label))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _event, _window, cx| this.sync_step(from, cx)),
                        ),
                );
            }
            bar = bar
                .child(glyph_button(
                    "icons/refresh.svg",
                    "file-refresh",
                    self.tip(trs("重新读取"), "refresh"),
                    false,
                    true,
                    |this, cx| this.refresh_file(cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/swap.svg",
                    "file-swap",
                    trs("交换左右"),
                    false,
                    true,
                    |this, cx| this.swap_sides(cx),
                    cx,
                ));
        }

        // 未保存的改动：行改动按处说，表格改动按侧说；标签页与标题栏上还有同一个 ●。
        if let Some(badge) = self.unsaved_badge() {
            let count = if self.has_grid_edits() {
                tr("表格改动").to_string()
            } else {
                trf(format!("{} 处", self.overrides.len()))
            };
            bar = bar
                .child(sep())
                .child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(rgb(0xe0b050))
                        .child(SharedString::from(trf(format!("{badge} · {count}")))),
                )
                .child(glyph_button(
                    "icons/save.svg",
                    "save-edits",
                    self.tip(trs("保存修改"), "save"),
                    false,
                    true,
                    |this, cx| this.save_edits(cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/close.svg",
                    "discard-edits",
                    trs("放弃修改"),
                    false,
                    true,
                    |this, cx| this.discard_edits(cx),
                    cx,
                ));
        }
        bar.into_any_element()
    }

    /// 当前选中文件的语言，工具栏和行内渲染共用。手动指定优先于扩展名判定。
    fn current_lang(&self) -> Lang {
        if let Some(lang) = self.lang_override {
            return lang;
        }
        match self.selected.as_deref() {
            Some(rel) => highlight::lang_of(Path::new(rel)),
            None => Lang::Plain,
        }
    }

    /// 比较标签页：同时开多个比较，点标题切换，× 关掉，「+」新建。
    /// 主页：左边新建入口（文件夹 / 归档 / 空白比较），右边会话列表。
    /// 首页「快捷键」那一栏：每行一个动作，右边是可点的键位药丸。
    /// 点一下进入改键态（再按一枚键就改过去），Backspace 恢复默认。
    fn key_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        for (id, label, _) in KEY_ACTIONS {
            let now = self.binding(id);
            let custom = self.keys.contains_key(*id);
            let picking = self.key_pick.as_deref() == Some(*id);
            let id_owned = id.to_string();
            let label_owned = label.to_string();
            let shown = if picking {
                tr("按下新键位…").to_string()
            } else {
                now.clone()
            };
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(FG))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(SharedString::from(label_owned.clone())),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("home-key-{id}")))
                            .flex_shrink_0()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(if picking { ACCENT } else { BORDER }))
                            .bg(rgb(if picking { FIELD_ACTIVE } else { FIELD }))
                            .text_xs()
                            .text_color(rgb(if picking { ACCENT } else { FG }))
                            .cursor_pointer()
                            .hover(|style| style.border_color(rgb(ACCENT)))
                            .child(SharedString::from(shown))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.key_pick = Some(id_owned.clone());
                                    this.status = trf(format!("按下「{label_owned}」的新键位；Backspace 恢复默认，Esc 取消"
                                    ))
                                    .into();
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .w(px(10.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(if custom { "*" } else { "" })),
                    )
                    .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .children(rows)
            .into_any_element()
    }

    /// 检查更新（UX-52）：后台读清单，结果回填 `self.update`。
    ///
    /// `manual` 为真（用户点了按钮）时，进度和失败都写进状态行；启动时那次静默检查
    /// 只在主页留个结果，网络不通 / 仓库还没发过 release 都不该在启动时弹红字。
    fn start_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.update.status.is_busy()
            || matches!(self.update.status, update::Status::Installed(_))
        {
            return;
        }
        self.update.status = update::Status::Checking;
        self.update.percent = None;
        self.update.serial = self.update.serial.wrapping_add(1);
        let serial = self.update.serial;
        if manual {
            self.status = tr("正在检查更新…").into();
        }
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async { update::check() })
                .await;
            let _ = this.update(cx, |this, cx| {
                // 期间又点过一次：这次的结果已经过期，扔掉。
                if this.update.serial != serial {
                    return;
                }
                match found {
                    Ok(Some(version)) => {
                        this.update.status = update::Status::Available(version.clone());
                        this.status =
                            trf(format!("有新版本 {}：到主页点「下载并安装」", version)).into();
                        // 更新日志：先按新版本问源上那份，源里还没这一版就退回本版本的
                        let wanted = version.clone();
                        cx.spawn(async move |this, cx| {
                            let notes = cx
                                .background_executor()
                                .spawn(async move { update::notes(&wanted) })
                                .await;
                            let _ = this.update(cx, |this, cx| {
                                this.update.notes = notes;
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                    Ok(None) => {
                        this.update.status = update::Status::UpToDate;
                        this.update.notes = update::local_notes();
                        if manual {
                            this.status =
                                trf(format!("已是最新版本 {}", update::APP_VERSION)).into();
                        }
                    }
                    Err(error) => {
                        this.update.status = if manual {
                            update::Status::Failed(error.clone())
                        } else {
                            update::Status::Idle
                        };
                        if manual {
                            this.status = trf(format!("检查更新失败：{error}")).into();
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 下载并安装新版，装完重启到新版本（UX-52）。
    ///
    /// 安装本身是阻塞的，扔到后台执行器；下载进度用两个原子量从回调里带出来，
    /// 另一个任务每 200 ms 读一次，避免每读一块就重画一帧。
    fn install_update(&mut self, cx: &mut Context<Self>) {
        if self.update.status.is_busy()
            || matches!(self.update.status, update::Status::Installed(_))
        {
            return;
        }
        self.update.status = update::Status::Downloading;
        self.update.percent = None;
        self.status = tr("正在下载新版本…").into();
        cx.notify();

        let done = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let total = Arc::new(std::sync::atomic::AtomicU64::new(0));

        // 进度轮询：状态离开「下载中」就退出。
        let (done_tick, total_tick) = (done.clone(), total.clone());
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let downloaded = done_tick.load(std::sync::atomic::Ordering::Relaxed);
                let size = total_tick.load(std::sync::atomic::Ordering::Relaxed);
                let percent =
                    update::percent_of(downloaded, if size > 0 { Some(size) } else { None });
                let running = this
                    .update(cx, |this, cx| {
                        if this.update.percent != percent
                            || this.update.downloaded != downloaded
                            || this.update.total != size
                        {
                            this.update.percent = percent;
                            this.update.downloaded = downloaded;
                            this.update.total = size;
                            cx.notify();
                        }
                        matches!(this.update.status, update::Status::Downloading)
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        })
        .detach();

        let (done_install, total_install) = (done, total);
        cx.spawn(async move |this, cx| {
            let installed = cx
                .background_executor()
                .spawn(async move {
                    update::install(std::sync::Arc::new(move |downloaded, size| {
                        done_install.store(downloaded, std::sync::atomic::Ordering::Relaxed);
                        if let Some(size) = size {
                            total_install.store(size, std::sync::atomic::Ordering::Relaxed);
                        }
                    }))
                })
                .await;
            match installed {
                Ok(version) => {
                    let _ = this.update(cx, |this, cx| {
                        this.update.status = update::Status::Installed(version.clone());
                        this.update.percent = None;
                        this.status = trf(format!("已更新到 {version}，正在重启…")).into();
                        cx.notify();
                    });
                    // exe 已经被换掉了：交给新进程，自己退出单实例。
                    update::relaunch();
                }
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.update.status = update::Status::Failed(error.clone());
                        this.update.percent = None;
                        this.status = trf(format!("更新失败：{error}")).into();
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// 标题栏的更新入口。空闲 / 已是最新为灰色下载图标（点击手动检查）；有新版本、下载中、
    /// 装好待重启、检查失败时换成对应状态。
    fn titlebar_update_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let (icon, label, color, clickable, tooltip) = match &self.update.status {
            update::Status::Available(ver) => (
                "icons/update.svg",
                Some(format!("v{ver}")),
                ACCENT,
                true,
                trf(format!("有新版本：{}", ver)),
            ),
            update::Status::Checking => (
                "icons/refresh.svg",
                Some(tr("正在检查更新…")),
                DIM,
                false,
                tr("正在检查更新…"),
            ),
            update::Status::Downloading => {
                let label = match self.update.percent {
                    Some(percent) => trf(format!("更新中 {}%", percent)),
                    None => tr("下载中…"),
                };
                (
                    "icons/refresh.svg",
                    Some(label),
                    DIM,
                    false,
                    tr("正在下载新版本…"),
                )
            }
            update::Status::Installed(_) => (
                "icons/check.svg",
                Some(tr("已装好，正在重启…")),
                ACCENT,
                false,
                tr("已装好，正在重启…"),
            ),
            update::Status::Failed(err) => (
                "icons/warning.svg",
                Some(tr("重试")),
                0xe81123,
                true,
                trf(format!("检查更新失败：{}", err)),
            ),
            update::Status::Idle | update::Status::UpToDate => {
                ("icons/update.svg", None, DIM, true, tr("检查更新"))
            }
        };
        let mut button = div()
            .id("titlebar-update")
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap_1()
            .h_full()
            .flex_shrink_0()
            .when(label.is_some(), |style| style.px_2())
            .when(label.is_none(), |style| style.w(px(40.0)))
            .text_xs()
            .text_color(rgb(color))
            .when(clickable, |style| {
                style
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)).text_color(rgb(FG)))
            })
            .on_click(
                cx.listener(|this, _event, _window, cx| match &this.update.status {
                    update::Status::Available(_) => this.install_update(cx),
                    update::Status::Failed(_) | update::Status::Idle | update::Status::UpToDate => {
                        this.start_update_check(true, cx)
                    }
                    _ => {}
                }),
            )
            .child(
                gpui::svg()
                    .path(icon)
                    .w(px(16.0))
                    .h(px(16.0))
                    .flex_none()
                    .text_color(rgb(color)),
            );
        if let Some(label) = label {
            button = button.child(label);
        }
        button
            .tooltip(move |_window, cx| {
                cx.new(|_| Hint {
                    text: SharedString::from(tooltip.clone()),
                })
                .into()
            })
            .into_any_element()
    }

    fn home_view(&self, cx: &mut Context<Self>) -> AnyElement {
        // 会话按「已加星 / 今天 / 昨天 / 具体日期」分组，组头点一下收起或展开。
        let mut sessions: Vec<AnyElement> = Vec::new();
        for (label, items) in self.saved.home_groups(store::now_secs()) {
            let closed = self.home_closed.contains(&label);
            let count = items.len();
            sessions.push(
                div()
                    .id(SharedString::from(format!("home-group-{label}")))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(0x22262e))
                    .bg(rgb(0x181c22))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x1f232b)))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(if closed { "▸" } else { "▾" }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(if label == tr("已加星") {
                                ACCENT
                            } else {
                                DIM
                            }))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(SharedString::from(format!("{label} · {count}"))),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener({
                            let label = label.clone();
                            move |this, _event, _window, cx| {
                                if !this.home_closed.remove(&label) {
                                    this.home_closed.insert(label.clone());
                                }
                                cx.notify();
                            }
                        }),
                    )
                    .into_any_element(),
            );
            if closed {
                continue;
            }
            for session in items {
                let id = session.id.clone();
                let title = SharedString::from(session.title());
                let paths = SharedString::from(format!("{}  →  {}", session.left, session.right));
                let when = SharedString::from(if session.updated > 0 {
                    fc_core::fsutil::fmt_mtime(session.updated * 1000)
                } else {
                    String::new()
                });
                sessions.push(
                    div()
                        .id(SharedString::from(format!("home-session-{id}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(rgb(0x22262e))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(0x1f232b)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener({
                                let id = id.clone();
                                move |this, _event, _window, cx| this.open_session(&id, cx)
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(FG))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(DIM))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(paths),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(DIM))
                                .child(when),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("home-session-pin-{id}")))
                                .flex_shrink_0()
                                .px_1()
                                .rounded_sm()
                                .text_color(rgb(if session.pinned { ACCENT } else { DIM }))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                                .child(if session.pinned { "★" } else { "☆" })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener({
                                        let id = id.clone();
                                        move |this, _event, _window, cx| {
                                            cx.stop_propagation();
                                            this.saved.toggle_pin(&id);
                                            this.persist();
                                            cx.notify();
                                        }
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("home-session-rename-{id}")))
                                .flex_shrink_0()
                                .px_1()
                                .rounded_sm()
                                .text_color(rgb(DIM))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                                .child("✎")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener({
                                        let id = id.clone();
                                        move |this, _event, _window, cx| {
                                            cx.stop_propagation();
                                            this.open_session_form(&id, cx);
                                        }
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("home-session-del-{id}")))
                                .flex_shrink_0()
                                .px_1()
                                .rounded_sm()
                                .text_color(rgb(DIM))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                                .child("×")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener({
                                        let id = id.clone();
                                        move |this, _event, _window, cx| {
                                            cx.stop_propagation();
                                            this.delete_session(&id, cx)
                                        }
                                    }),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }

        let can_save = !self.left_path.trim().is_empty() && !self.right_path.trim().is_empty();
        let mut session_head = div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(rgb(FG))
                    .child(tr("会话")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(trf(format!(
                        "{} 条",
                        self.saved.sessions.len()
                    )))),
            );
        if can_save {
            session_head = session_head.child(
                div()
                    .id("home-session-save")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(ACCENT))
                    .text_xs()
                    .text_color(rgb(FG))
                    .cursor_pointer()
                    .child(tr("保存当前比较"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.show_sessions = true;
                            this.naming = true;
                            this.name_text.clear();
                            cx.notify();
                        }),
                    ),
            );
        }

        div()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .bg(rgb(BG))
            .p_6()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .overflow_hidden()
                    .child(session_head)
                    .child(if sessions.is_empty() {
                        div()
                            .px_3()
                            .py_6()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(tr(
                                "还没有会话。比较完一对路径就会自动出现在这里，下次一键打开。",
                            ))
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .children(sessions)
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .px_2()
            .pt_1p5()
            .bg(rgb(BG))
            .overflow_hidden();

        // 最左边常驻一个「主页」：会话列表在那一页，新建比较走标签栏的加号。
        bar = bar.child(
            div()
                .id("cmp-tab-home")
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .text_xs()
                .px_2()
                .py_1()
                .rounded_t_md()
                .border_1()
                .border_color(if self.home {
                    rgb(BORDER)
                } else {
                    gpui::rgba(0x00000000)
                })
                .bg(if self.home { rgb(PANEL) } else { rgb(0x14171c) })
                .text_color(rgb(if self.home { FG } else { DIM }))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x1f232b)))
                .child(
                    gpui::svg()
                        .path("icons/home.svg")
                        .w(px(13.0))
                        .h(px(13.0))
                        .flex_shrink_0()
                        .text_color(rgb(if self.home { ACCENT } else { DIM })),
                )
                .child(SharedString::from(tr("主页")))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        if !this.home {
                            this.sync_tab();
                            this.home = true;
                            this.show_sessions = false;
                            this.status = tr("主页：选一对路径开始比较，或点开下面的会话").into();
                            this.persist();
                            cx.notify();
                        }
                    }),
                ),
        );

        for (index, tab) in self.tabs.iter().enumerate() {
            let active = index == self.active && !self.home;
            // 活动标签用内存里的名字：刚改完名不用等落盘就显示新名字。
            // 有没落盘的改动时名字前面挂一个 ●：看标签就知道「还没存」。
            let title = if active {
                let mut live = tab.clone();
                live.left = self.left_path.clone();
                live.right = self.right_path.clone();
                live.name = self.tab_name.clone();
                let name = live.title();
                if self.unsaved_len() > 0 {
                    SharedString::from(format!("● {name}"))
                } else {
                    SharedString::from(name)
                }
            } else {
                SharedString::from(tab.title())
            };
            let mut chip = div()
                .id(("cmp-tab", index))
                .flex()
                .items_center()
                .gap_2()
                .max_w(px(260.0))
                .overflow_hidden()
                .text_xs()
                .px_2()
                .py_1()
                .rounded_t_md()
                .border_1()
                .border_color(if active {
                    rgb(BORDER)
                } else {
                    gpui::rgba(0x00000000)
                })
                .bg(if active { rgb(PANEL) } else { rgb(0x14171c) })
                .text_color(rgb(if active { FG } else { DIM }))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x1f232b)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                        this.switch_tab(index, cx);
                        // 双击标签改名（UX-40）：名字就写在标签上，跟浏览器一致。
                        if event.click_count >= 2 {
                            this.prompt = Some(Prompt {
                                kind: PromptKind::TabName,
                                text: this.tab_name.clone(),
                            });
                            this.status = tr("改会话名：回车确定，Esc 取消，留空回默认").into();
                            cx.notify();
                        }
                    }),
                )
                // 和浏览器一致：中键点标签即关闭（只剩一个时不动）。
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _event, _window, cx| this.close_tab(index, cx)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(190.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(title),
                );
            // 除了常驻的「主页」，每个比较标签都能关——只剩一个也照样关，
            // 关完就回主页（r36）。
            chip = chip.child(
                div()
                    .id(("cmp-tab-close", index))
                    .flex_shrink_0()
                    .px_1()
                    .rounded_sm()
                    .text_color(rgb(DIM))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                    .child("×")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.close_tab(index, cx);
                        }),
                    ),
            );
            bar = bar.child(chip);
        }

        bar.child(
            div()
                .id("cmp-tab-new")
                .flex_shrink_0()
                .px_2()
                .py_0p5()
                .rounded_md()
                .text_color(rgb(DIM))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x1f232b)).text_color(rgb(FG)))
                .child("+")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| this.new_tab(cx)),
                ),
        )
        .child(div().flex_1())
        .into_any_element()
    }

    /// 自绘标题栏：窗口用 `appears_transparent` 关掉系统标题栏，标题、拖动区
    /// 和三个窗口按钮都由这里画，颜色跟着明暗主题走。
    ///
    /// 每个按钮先用 `window_control_area` 标成非客户区，最小化 / 最大化 / 关闭
    /// 交给系统（这样双击标题区最大化、任务栏预览都跟原生一致）；同时留一个
    /// 客户端兜底，万一系统没把点击当成非客户区，点按钮也照样生效。
    fn title_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let update = self.titlebar_update_button(cx);
        let button = |id: &'static str,
                      area: WindowControlArea,
                      glyph: &'static str,
                      close: bool,
                      act: fn(&mut Window)| {
            div()
                .id(id)
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .w(px(46.0))
                .h_full()
                .text_xs()
                .text_color(rgb(DIM))
                .cursor_pointer()
                .hover(move |style| {
                    if close {
                        style
                            .bg(gpui::rgb(0xe81123))
                            .text_color(gpui::rgb(0xffffff))
                    } else {
                        style.bg(rgb(0x1f232b)).text_color(rgb(FG))
                    }
                })
                .window_control_area(area)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, window: &mut Window, _cx| {
                        // 关窗之前把标签页状态（列宽、展开的目录等）先落一次盘，
                        // 否则「拖完列宽直接关窗」这次改动就丢了（BUG-20）。
                        if close {
                            this.sync_tab();
                            this.persist();
                        }
                        act(window);
                    }),
                )
                .child(glyph)
        };

        div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .h(px(32.0))
            .bg(rgb(BG))
            .border_b_1()
            .border_color(rgb(BORDER))
            // 左边整块是拖动区；三个按钮单独成块，点它们不会顺手拖动窗口。
            .child(
                div()
                    .id("title-drag")
                    .flex()
                    .flex_1()
                    .items_center()
                    .h_full()
                    .pl_3()
                    .window_control_area(WindowControlArea::Drag)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, _event, window: &mut Window, _cx| {
                            window.start_window_move();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_xs().text_color(rgb(ACCENT)).child("◆"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(DIM))
                                    .child(SharedString::from(tr(trs("快速比较")))),
                            )
                            // 没落盘的改动在标题栏上说一句：Ctrl+S 之后这块自己消失。
                            .when_some(self.unsaved_badge(), |row, badge| {
                                row.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(rgb(FIELD))
                                        .text_xs()
                                        .text_color(rgb(0xe0b050))
                                        .child(SharedString::from(badge)),
                                )
                            }),
                    ),
            )
            // 主题样式：点开是三选（跟随系统 / 明色 / 暗色），图标跟着当前选择走。
            .child(
                div()
                    .id("title-theme")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .w(px(40.0))
                    .h_full()
                    .text_sm()
                    .text_color(rgb(if self.theme_menu.is_some() {
                        ACCENT
                    } else {
                        DIM
                    }))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)).text_color(rgb(FG)))
                    .child(self.theme_glyph())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                            this.theme_menu =
                                Some((f32::from(event.position.x), f32::from(event.position.y)));
                            this.lang_menu = None;
                            this.filter_menu = None;
                            cx.notify();
                        }),
                    ),
            )
            // 更新：常驻标题栏入口，空闲时为一枚灰色图标，点一下手动检查；有新版 / 下载中 /
            // 装好待重启 / 检查失败时换成对应状态。
            .child(update)
            // 设置：在三个窗口按钮左边。属于客户区，套 `window_control_area` 会吞掉点击。
            .child(
                div()
                    .id("title-settings")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .w(px(40.0))
                    .h_full()
                    .text_sm()
                    .text_color(rgb(DIM))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)).text_color(rgb(FG)))
                    .child("⚙")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.open_settings(cx);
                    })),
            )
            .child(button(
                "win-min",
                WindowControlArea::Min,
                "—",
                false,
                |window| window.minimize_window(),
            ))
            .child(button(
                "win-max",
                WindowControlArea::Max,
                "▢",
                false,
                |window| window.zoom_window(),
            ))
            .child(button(
                "win-close",
                WindowControlArea::Close,
                "✕",
                true,
                |window| window.remove_window(),
            ))
            .into_any_element()
    }

    /// 会话面板：保存当前比较、列出已保存的会话、点击重开、× 删除。
    fn sessions_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        for session in self.saved.sessions.iter().take(14) {
            let id = session.id.clone();
            let title = SharedString::from(session.title());
            let paths = SharedString::from(format!("{}  →  {}", session.left, session.right));
            let when = SharedString::from(if session.updated > 0 {
                fc_core::fsutil::fmt_mtime(session.updated * 1000)
            } else {
                String::new()
            });
            rows.push(
                div()
                    .id(SharedString::from(format!("session-{id}")))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(0x22262e))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x1f232b)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener({
                            let id = id.clone();
                            move |this, _event, _window, cx| this.open_session(&id, cx)
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(FG))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(DIM))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(paths),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(when),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("session-pin-{id}")))
                            .flex_shrink_0()
                            .px_1()
                            .rounded_sm()
                            .text_color(rgb(if session.pinned { ACCENT } else { DIM }))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                            .child(if session.pinned { "★" } else { "☆" })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener({
                                    let id = id.clone();
                                    move |this, _event, _window, cx| {
                                        cx.stop_propagation();
                                        this.saved.toggle_pin(&id);
                                        this.persist();
                                        cx.notify();
                                    }
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("session-rename-{id}")))
                            .flex_shrink_0()
                            .px_1()
                            .rounded_sm()
                            .text_color(rgb(DIM))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                            .child("✎")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener({
                                    let id = id.clone();
                                    move |this, _event, _window, cx| {
                                        cx.stop_propagation();
                                        this.open_session_form(&id, cx);
                                    }
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("session-del-{id}")))
                            .flex_shrink_0()
                            .px_1()
                            .rounded_sm()
                            .text_color(rgb(DIM))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                            .child("×")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener({
                                    let id = id.clone();
                                    move |this, _event, _window, cx| {
                                        cx.stop_propagation();
                                        this.delete_session(&id, cx)
                                    }
                                }),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let head = {
            let mut head = div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(rgb(FG))
                        .child(tr("会话")),
                );
            if !self.naming {
                head = head.child(
                    div()
                        .id("session-edit")
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(rgb(ACCENT))
                        .text_xs()
                        .text_color(rgb(FG))
                        .cursor_pointer()
                        .child(tr("编辑会话"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                // 名字、两侧路径、过滤规则一起改；当前这对还没进列表就先补一条。
                                this.touch_session();
                                let left = this.left_path.trim().to_string();
                                let right = this.right_path.trim().to_string();
                                let id = this
                                    .saved
                                    .find_pair(&left, &right)
                                    .map(|item| item.id.clone());
                                if let Some(id) = id {
                                    this.open_session_form(&id, cx);
                                } else {
                                    this.status = tr("先把两侧路径都填上，再编辑会话").into();
                                    cx.notify();
                                }
                            }),
                        ),
                );
            }
            head = head.child(
                div()
                    .id("session-close")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .text_color(rgb(DIM))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                    .child(tr("关闭"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.show_sessions = false;
                            this.naming = false;
                            cx.notify();
                        }),
                    ),
            );
            head
        };

        // 名字那一行：在会话面板里给当前这对路径起名（`naming`）。
        // 改名字 / 改路径 / 改过滤都走「编辑会话」弹层，这里只保留保存的一条快捷路。
        let editing = div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(0x181c22))
            .child(
                div()
                    .flex_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(ACCENT))
                    .bg(rgb(FIELD_ACTIVE))
                    .text_xs()
                    .text_color(if self.name_text.is_empty() {
                        rgb(DIM)
                    } else {
                        rgb(FG)
                    })
                    .child(SharedString::from(if self.name_text.is_empty() {
                        tr("给这次比较起个名字，回车确认").to_string()
                    } else {
                        format!("{}▏", self.name_text)
                    })),
            )
            .child(
                div()
                    .id("session-save-confirm")
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(ACCENT))
                    .text_xs()
                    .text_color(rgb(FG))
                    .cursor_pointer()
                    .child(tr("保存"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            let name = this.name_text.clone();
                            this.save_current_session(name, cx);
                        }),
                    ),
            );

        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.show_sessions = false;
                    this.naming = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(64.0))
                    .right(px(16.0))
                    .w(px(620.0))
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .overflow_hidden()
                    .child(head)
                    .when(self.naming, |panel| panel.child(editing))
                    .child(if rows.is_empty() {
                        div()
                            .px_3()
                            .py_4()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(tr(
                                "比较完一对目录 / 归档就会自动出现在这里，不需要手动保存。",
                            ))
                            .into_any_element()
                    } else {
                        div().flex().flex_col().children(rows).into_any_element()
                    }),
            )
            .into_any_element()
    }

    /// 点规则行首的小标记：排除 → 包含 → 无 → 排除，改完立刻重扫并落盘（UX-61）。
    fn set_rule_kind(&mut self, ix: usize, cx: &mut Context<Self>) {
        let mut lines: Vec<String> = rule_lines(&self.filter_text)
            .iter()
            .map(|line| line.to_string())
            .collect();
        let Some(line) = lines.get(ix) else {
            return;
        };
        let next = rule_kind_of(line).next();
        lines[ix] = rule_with_kind(line, next);
        self.filter_text = lines.join("\n");
        // 光标留在这一行，接着改别的字不会被弹走。
        let end = rule_line_span(&self.filter_text, ix).1;
        self.filter_cursor = rule_line_col(&self.filter_text, end);
        self.filter_anchor = None;
        self.rebuild_rows();
        self.persist();
        self.status = trf(format!(
            "第 {} 条规则改成「{}」",
            ix + 1,
            match next {
                RuleKind::Exclude => tr("排除"),
                RuleKind::Include => tr("包含"),
                RuleKind::Off => tr("不生效"),
            }
        ))
        .into();
        cx.notify();
    }

    /// 打开删除确认框（UX-61）：右键菜单、Del 键都走这里，先问清楚再删。
    fn open_delete_confirm(
        &mut self,
        rels: Vec<String>,
        side: Side,
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        if rels.is_empty() {
            return;
        }
        self.delete_confirm = Some(DeleteConfirm { x, y, rels, side });
        cx.notify();
    }

    /// 按选中口径执行删除：回收站走系统回收站，直接删走备份槽（Ctrl+Z 可恢复）。
    fn perform_delete(&mut self, to_recycle: bool, cx: &mut Context<Self>) {
        let Some(confirm) = self.delete_confirm.take() else {
            return;
        };
        if to_recycle {
            self.recycle_rows(&confirm.rels, confirm.side, cx);
            return;
        }
        self.delete_rels(&confirm.rels, confirm.side, cx);
    }

    /// 直接删除（不进回收站）：排成一批磁盘作业，删之前先备份到临时槽，Ctrl+Z 能恢复。
    fn delete_rels(&mut self, rels: &[String], side: Side, cx: &mut Context<Self>) {
        let Some(base) = self.base(side) else {
            self.status = tr("这一侧还没有目录").into();
            cx.notify();
            return;
        };
        let mut hits = Vec::new();
        let mut errors = Vec::new();
        for rel in rels {
            if self.side_has(&base, rel) {
                hits.push(rel.clone());
            } else {
                errors.push(rel.clone());
            }
        }
        if hits.is_empty() {
            self.status = trf(format!("没有可删的项：{}", errors.join("、"))).into();
            cx.notify();
            return;
        }
        if archive_ops::is_archive(&base) {
            let keep = hits.first().cloned();
            self.start_jobs(
                vec![Job::Remove {
                    target: base,
                    rels: hits,
                }],
                tr("删除归档内的项"),
                keep,
                cx,
            );
            return;
        }
        let preselect = hits.first().cloned();
        let plan = DiskPlan::new(
            DiskKind::Delete,
            base,
            None,
            hits,
            trs("删除"),
            preselect,
            Vec::new(),
        );
        self.multi.clear();
        self.multi_anchor = None;
        self.start_disk_plan(plan, cx);
    }

    /// 删除确认框：两个互斥口径 + （目录才有）含过滤项，删 / 取消。
    fn delete_confirm_overlay(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let Some(confirm) = self.delete_confirm.clone() else {
            return div().into_any_element();
        };
        let where_ = if confirm.side == Side::Left {
            tr("左侧")
        } else {
            tr("右侧")
        };
        let title = if confirm.rels.len() > 1 {
            trf(format!("删除{}这 {} 项？", where_, confirm.rels.len()))
        } else {
            trf(format!("删除{}这一项？", where_))
        };
        let first = confirm.rels.first().cloned().unwrap_or_default();
        let subtitle = if confirm.rels.len() > 1 {
            trf(format!("{} 等 {} 项", first, confirm.rels.len()))
        } else {
            first.clone()
        };
        let action =
            |label: String, note: &'static str, id: &'static str, recycle: bool| -> AnyElement {
                div()
                    .id(id)
                    .flex()
                    .items_start()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(FIELD))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.perform_delete(recycle, cx);
                        }),
                    )
                    .child(
                        div()
                            .mt(px(2.0))
                            .size(px(12.0))
                            .rounded_full()
                            .border_1()
                            .border_color(rgb(BORDER)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(FG))
                                    .child(SharedString::from(label)),
                            )
                            .child(div().text_xs().text_color(rgb(DIM)).child(note)),
                    )
                    .into_any_element()
            };
        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(FG))
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(subtitle)),
            )
            .child(action(
                tr("删到回收站").to_string(),
                trs("从系统回收站还能捞回来；Ctrl+Z 不生效"),
                "del-opt-recycle",
                true,
            ))
            .child(action(
                tr("直接删除").to_string(),
                trs("先备份到临时槽，Ctrl+Z 可以撤回"),
                "del-opt-direct",
                false,
            ));
        let (mx, my) = place_menu(confirm.x, confirm.y, 380.0, 180.0, viewport);
        // 里面那块矩形也传进关闭判断里：点框内不算「点外面」。
        let (bx, by) = (mx, my);
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    let x = f32::from(event.position.x);
                    let y = f32::from(event.position.y);
                    let _ = window;
                    let inside = x >= bx && x <= bx + 380.0 && y >= by && y <= by + 180.0;
                    if !inside {
                        this.delete_confirm = None;
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .id("delete-confirm")
                    .absolute()
                    .left(px(mx))
                    .top(px(my))
                    .w(px(380.0))
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(body)
                    .child(
                        div().flex().justify_end().gap_2().child(
                            div()
                                .id("del-cancel")
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(BORDER))
                                .bg(rgb(FIELD))
                                .text_xs()
                                .cursor_pointer()
                                .child(tr("取消"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _event, _window, cx| {
                                        this.delete_confirm = None;
                                        cx.notify();
                                    }),
                                ),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// 打开「加入过滤…」确认框：形状 / 口径先在框里选，点「加入」才真写规则。
    fn open_filter_pick(
        &mut self,
        rels: Vec<String>,
        is_dir: bool,
        side: Side,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.menu.clone() else {
            return;
        };
        self.menu = None;
        self.filter_pick = Some(FilterPick {
            x: menu.x,
            y: menu.y,
            rels,
            side,
            // 目录没有扩展名，给个能用的默认形状；文件默认整条路径。
            shape: if is_dir {
                FilterShape::Name
            } else {
                FilterShape::Full
            },
            kind: RuleKind::Exclude,
        });
        cx.notify();
    }

    /// 把确认框里的选择变成规则写进过滤框。
    fn apply_filter_pick(&mut self, cx: &mut Context<Self>) {
        let Some(pick) = self.filter_pick.clone() else {
            return;
        };
        let mut rules: Vec<String> = Vec::new();
        for rel in &pick.rels {
            let rule = match pick.shape {
                FilterShape::Full => rel.replace('\\', "/"),
                FilterShape::Name => rel
                    .rsplit(['/', '\\'])
                    .find(|seg| !seg.is_empty())
                    .unwrap_or(rel)
                    .to_string(),
                FilterShape::Ext => {
                    let ext = std::path::Path::new(rel)
                        .extension()
                        .map(|e| e.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if ext.is_empty() {
                        rel.rsplit(['/', '\\'])
                            .find(|seg| !seg.is_empty())
                            .unwrap_or(rel)
                            .to_string()
                    } else {
                        format!("*.{ext}")
                    }
                }
            };
            let rule = rule_with_kind(&rule, pick.kind);
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
        if !self.filter_text.is_empty() && !self.filter_text.ends_with('\n') {
            self.filter_text.push('\n');
        }
        self.filter_text.push_str(&rules.join("\n"));
        self.filter_pick = None;
        self.rebuild_rows();
        self.persist();
        let where_ = if pick.side == Side::Left {
            tr("左侧")
        } else {
            tr("右侧")
        };
        self.status = trf(format!("已给{where_}加入过滤：{}", rules.join("、"))).into();
        cx.notify();
    }

    /// 「加入过滤…」确认框：形状三选一（目录两种）+ 口径两选一，点「加入」写规则。
    fn filter_pick_overlay(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let Some(pick) = self.filter_pick.clone() else {
            return div().into_any_element();
        };
        let is_file = pick.rels.iter().any(|rel| {
            !rel.is_empty()
                && self
                    .rows
                    .iter()
                    .find(|row| &row.rel == rel)
                    .map(|row| !row.is_dir)
                    .unwrap_or(false)
        });
        let sample = pick.rels.first().cloned().unwrap_or_default();
        let preview = |pick: &FilterPick| -> String {
            match pick.shape {
                FilterShape::Full => sample.replace('\\', "/"),
                FilterShape::Name => sample
                    .rsplit(['/', '\\'])
                    .find(|seg| !seg.is_empty())
                    .unwrap_or(&sample)
                    .to_string(),
                FilterShape::Ext => {
                    let ext = std::path::Path::new(&sample)
                        .extension()
                        .map(|e| e.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if ext.is_empty() {
                        sample.clone()
                    } else {
                        format!("*.{ext}")
                    }
                }
            }
        };
        let mut shapes: Vec<AnyElement> = Vec::new();
        for shape in [FilterShape::Full, FilterShape::Name, FilterShape::Ext] {
            if shape == FilterShape::Ext && !is_file {
                continue;
            }
            let active = pick.shape == shape;
            shapes.push(
                div()
                    .id(SharedString::from(format!("pick-shape-{shape:?}")))
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if active { ACCENT } else { BORDER }))
                    .bg(rgb(if active { FIELD_ACTIVE } else { FIELD }))
                    .text_xs()
                    .text_color(rgb(if active { ACCENT } else { FG }))
                    .cursor_pointer()
                    .child(match shape {
                        FilterShape::Full => tr("整条路径"),
                        FilterShape::Name => tr("只要名字"),
                        FilterShape::Ext => tr("按扩展名"),
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            if let Some(pick) = this.filter_pick.as_mut() {
                                pick.shape = shape;
                            }
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            );
        }
        let mut kind_chips: Vec<AnyElement> = Vec::new();
        for kind in [RuleKind::Exclude, RuleKind::Include] {
            let active = pick.kind == kind;
            kind_chips.push(
                div()
                    .id(SharedString::from(format!("pick-kind-{kind:?}")))
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if active { ACCENT } else { BORDER }))
                    .bg(rgb(if active { FIELD_ACTIVE } else { FIELD }))
                    .text_xs()
                    .text_color(rgb(if active { ACCENT } else { FG }))
                    .cursor_pointer()
                    .child(match kind {
                        RuleKind::Exclude => tr("排除"),
                        RuleKind::Include => tr("包含"),
                        RuleKind::Off => tr("不生效"),
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            if let Some(pick) = this.filter_pick.as_mut() {
                                pick.kind = kind;
                            }
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            );
        }
        let (mx, my) = place_menu(pick.x, pick.y, 420.0, 190.0, viewport);
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.filter_pick = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("filter-pick")
                    .absolute()
                    .left(px(mx))
                    .top(px(my))
                    .w(px(420.0))
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .text_color(rgb(FG))
                            .child(SharedString::from(trf(format!(
                                "加入过滤：{}",
                                if pick.rels.len() > 1 {
                                    trf(format!("{} 项", pick.rels.len()))
                                } else {
                                    sample.clone()
                                }
                            )))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(52.0))
                                    .text_xs()
                                    .text_color(rgb(DIM))
                                    .child(tr("形状")),
                            )
                            .child(div().flex().gap_1().children(shapes)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(52.0))
                                    .text_xs()
                                    .text_color(rgb(DIM))
                                    .child(tr("口径")),
                            )
                            .child(div().flex().gap_1().children(kind_chips)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(trf(format!(
                                "将写入：{}",
                                rule_with_kind(&preview(&pick), pick.kind)
                            )))),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("pick-cancel")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .bg(rgb(FIELD))
                                    .text_xs()
                                    .cursor_pointer()
                                    .child(tr("取消"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.filter_pick = None;
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("pick-ok")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(ACCENT))
                                    .text_xs()
                                    .text_color(rgb(0x10151c))
                                    .cursor_pointer()
                                    .child(tr("加入过滤"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.apply_filter_pick(cx);
                                        }),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 目录列表的右键菜单（UX-61 重排）：整屏一个透明接收层负责关掉，菜单本体按坐标弹出。
    ///
    /// 每项都是「图标 + 文案 + 右侧快捷键」；删除只留一条，点进去再问「回收站 / 可撤回 /
    /// 含过滤项」；「选为比较项」和「与…比较」不再写左右，先选的算左边。
    fn menu_overlay(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let Some(menu) = self.menu.clone() else {
            return div().into_any_element();
        };

        // 一项 = 左图标 + 文案 + 右侧灰掉的快捷键（没有快捷键就空着）。
        let item = |icon: &'static str,
                    label: String,
                    key: &'static str,
                    action: MenuAction|
         -> AnyElement {
            if label.is_empty() {
                return div().into_any_element();
            }
            div()
                .id(SharedString::from(format!("menu-{label}")))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .text_sm()
                .text_color(rgb(FG))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                .child(
                    div()
                        .w(px(14.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(DIM))
                        .child(icon),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .child(SharedString::from(label)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(DIM))
                        .child(key),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, _window, cx| this.menu_action(action, cx)),
                )
                .into_any_element()
        };
        let sep = || -> AnyElement {
            div()
                .my_1()
                .mx_2()
                .h(px(1.0))
                .bg(rgb(BORDER))
                .into_any_element()
        };

        let side_name = if menu.side == Side::Left {
            tr("左侧")
        } else {
            tr("右侧")
        };
        let other_name = if menu.side == Side::Left {
            tr("右侧")
        } else {
            tr("左侧")
        };
        // 这一行本来就在多选里 → 菜单写清楚「全部 N 条」一起动。
        let picked = if self.multi.len() > 1 && self.multi.iter().any(|one| one == &menu.rel) {
            self.batch_rels().len()
        } else {
            1
        };
        let mut items: Vec<AnyElement> = Vec::new();
        if menu.blank {
            // 点在列表空白处：只有「在这一侧新建」和「打开这一侧的目录」两件事可做。
            items.push(item(
                "＋",
                tr("新建文件夹…").to_string(),
                "Ctrl+Shift+N",
                MenuAction::NewFolder,
            ));
            items.push(item(
                "▤",
                trf(format!("在资源管理器中打开{side_name}目录")),
                "",
                MenuAction::Reveal,
            ));
        } else if menu.present {
            if !menu.is_dir {
                items.push(item(
                    "▶",
                    tr("打开比较").to_string(),
                    "双击",
                    MenuAction::Open,
                ));
                items.push(item(
                    "◇",
                    tr("预览内容").to_string(),
                    "",
                    MenuAction::Preview,
                ));
                items.push(sep());
            }
            // 只有「从这一侧送到对侧」：点在左边就复制到右侧，点在右边就复制到左侧。
            let to_other = other_name;
            let (copy_act, move_act) = if menu.side == Side::Left {
                (MenuAction::CopyToRight, MenuAction::MoveToRight)
            } else {
                (MenuAction::CopyToLeft, MenuAction::MoveToLeft)
            };
            let count_note = if picked > 1 {
                trf(format!(" {picked} 项"))
            } else {
                String::new()
            };
            items.push(item(
                "▣",
                trf(format!("复制{count_note}到{to_other}")),
                "",
                copy_act,
            ));
            items.push(item(
                "▷",
                trf(format!("移动{count_note}到{to_other}")),
                "",
                move_act,
            ));
            items.push(sep());
            items.push(item(
                "✕",
                if picked > 1 {
                    trf(format!("删除这 {picked} 项…"))
                } else if menu.is_dir {
                    trf(format!("删除{side_name}这个目录…"))
                } else {
                    trf(format!("删除{side_name}这份…"))
                },
                "Del",
                MenuAction::Delete,
            ));
            items.push(item(
                "✎",
                tr("重命名…").to_string(),
                "F2",
                MenuAction::Rename,
            ));
            items.push(item(
                "＋",
                tr("新建文件夹…").to_string(),
                "Ctrl+Shift+N",
                MenuAction::NewFolder,
            ));
            items.push(sep());
            items.push(item(
                "▥",
                if picked > 1 {
                    trf(format!("复制 {picked} 条路径"))
                } else {
                    tr("复制路径").to_string()
                },
                "",
                MenuAction::CopyPath,
            ));
            items.push(item(
                "▤",
                tr("在资源管理器中显示").to_string(),
                "",
                MenuAction::Reveal,
            ));
            // 两侧都有这个文件时才谈得上「复核这一对」；归档里没有可直接重读的路径。
            let both_sides = self
                .rows
                .iter()
                .find(|row| row.rel == menu.rel)
                .map(|row| row.left_size.is_some() && row.right_size.is_some())
                .unwrap_or(false);
            if !self.in_archive() {
                if menu.is_dir {
                    let both_dirs = match (self.base(Side::Left), self.base(Side::Right)) {
                        (Some(left), Some(right)) => {
                            left.join(&menu.rel).is_dir() && right.join(&menu.rel).is_dir()
                        }
                        _ => false,
                    };
                    if both_dirs {
                        items.push(item(
                            "≣",
                            tr("内容比较（这个文件夹，按规则）").to_string(),
                            "",
                            MenuAction::VerifyContentDir,
                        ));
                    }
                } else if both_sides {
                    items.push(item(
                        "≣",
                        tr("内容比较（这一对，按规则）").to_string(),
                        "",
                        MenuAction::VerifyContent,
                    ));
                }
            }
            items.push(sep());
            // 过滤：不改磁盘，只往「文件过滤」里加规则（UX-61 先问形状与口径）。
            items.push(item(
                "⊘",
                if picked > 1 {
                    trf(format!("加入过滤（这 {picked} 项）…"))
                } else {
                    tr("加入过滤…").to_string()
                },
                "",
                MenuAction::Exclude,
            ));
        } else {
            // 点的是空的那一半：只能把对侧的东西搬过来，或者在这边新建。
            let (copy_act, move_act) = if menu.side == Side::Left {
                (MenuAction::CopyToLeft, MenuAction::MoveToLeft)
            } else {
                (MenuAction::CopyToRight, MenuAction::MoveToRight)
            };
            items.push(item(
                "▣",
                trf(format!("把{other_name}这份复制到这里")),
                "",
                copy_act,
            ));
            items.push(item(
                "▷",
                trf(format!("把{other_name}这份移动到这里")),
                "",
                move_act,
            ));
            items.push(sep());
            items.push(item(
                "＋",
                trf(format!("在{side_name}这里新建文件夹…")),
                "Ctrl+Shift+N",
                MenuAction::NewFolder,
            ));
        }
        if !menu.blank {
            items.push(sep());
            let this_abs = self
                .abs_path(&menu.rel)
                .map(|p| p.to_string_lossy().to_string());
            let can_pick = self.pending_left.as_deref() != this_abs.as_deref();
            if can_pick {
                items.push(item(
                    "◐",
                    tr("选为比较项").to_string(),
                    "空格",
                    MenuAction::PickLeft,
                ));
            }
            if let Some(left) = self.pending_left.clone() {
                if can_pick {
                    // 与谁比：把暂存那一条的名字写出来，「与 Fast Compare 比较」。
                    let name = std::path::Path::new(&left)
                        .file_name()
                        .map(|one| one.to_string_lossy().to_string())
                        .unwrap_or_else(|| left.clone());
                    items.push(item(
                        "◑",
                        trf(format!("与「{name}」比较")),
                        "空格",
                        MenuAction::CompareWith,
                    ));
                }
            }
        }

        // 菜单实际高度随条目数变，按「每项约 26 px」估一个；落点统一交给 `place_menu`。
        let est_h = 10.0 + (items.len() as f32) * 26.0;
        let menu_w = 268.0;
        let (mx, my) = place_menu(menu.x, menu.y, menu_w, est_h, viewport);

        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| this.close_menu(cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event, _window, cx| this.close_menu(cx)),
            )
            .child(
                div()
                    .id("row-menu-body")
                    .absolute()
                    .left(px(mx))
                    .top(px(my))
                    .w(px(menu_w))
                    .max_h(px((viewport.1 - 8.0).max(120.0)))
                    .overflow_y_scroll()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    // 菜单区吃掉滚轮：指针在菜单上滚不会穿透去滚下面的列表。
                    .on_scroll(
                        cx.listener(|_this, _event: &gpui::ScrollEvent, _window, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .children(items),
            )
            .into_any_element()
    }

    /// 目录筛选的下拉：整屏透明接收层负责点空白关闭，列表按点击位置展开。
    fn filter_menu_overlay(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let Some((x, y)) = self.filter_menu else {
            return div().into_any_element();
        };
        let items: Vec<AnyElement> = Filter::ALL
            .iter()
            .map(|filter| {
                let target = *filter;
                let active = self.filter == target;
                div()
                    .id(SharedString::from(format!("filter-{}", target.label())))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .text_color(rgb(if active { ACCENT } else { FG }))
                    .when(active, |style| style.bg(rgb(FIELD_ACTIVE)))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(target.label())
                    .child(if active { "✓" } else { "" })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            if this.filter != target {
                                this.filter = target;
                                this.rebuild_rows();
                            }
                            this.filter_menu = None;
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        let est_h = 8.0 + (Filter::ALL.len() as f32) * 28.0;
        let (mx, my) = place_menu(x, y + 4.0, 190.0, est_h, viewport);
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.filter_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(mx))
                    .top(px(my))
                    .w(px(190.0))
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .on_scroll(
                        cx.listener(|_this, _event: &gpui::ScrollEvent, _window, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .children(items),
            )
            .into_any_element()
    }

    /// 比较规则下拉：四档，选完按新规则重扫（展开状态留着）。
    fn rule_menu_overlay(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let Some((x, y)) = self.rule_menu else {
            return div().into_any_element();
        };
        let items: Vec<AnyElement> = CompareRule::ALL
            .iter()
            .map(|rule| {
                let target = *rule;
                let active = self.rule == target;
                div()
                    .id(SharedString::from(format!("rule-{}", target.key())))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .text_color(rgb(if active { ACCENT } else { FG }))
                    .when(active, |style| style.bg(rgb(FIELD_ACTIVE)))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(target.label())
                            .child(if active { "✓" } else { "" }),
                    )
                    .child(div().text_xs().text_color(rgb(DIM)).child(target.hint()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.rule_menu = None;
                            this.rule = target;
                            this.content = target.content();
                            this.persist();
                            this.status = trf(format!(
                                "比较规则：{} —— {}；按新规则重新扫描",
                                target.label(),
                                target.hint()
                            ))
                            .into();
                            this.start_scan(cx);
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        // 每档两行（档名 + 一句说明）：约 56 px 一档。
        let est_h = 8.0 + (CompareRule::ALL.len() as f32) * 56.0;
        let (mx, my) = place_menu(x, y + 4.0, 300.0, est_h, viewport);
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.rule_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(mx))
                    .top(px(my))
                    .w(px(300.0))
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .on_scroll(
                        cx.listener(|_this, _event: &gpui::ScrollEvent, _window, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .children(items),
            )
            .into_any_element()
    }

    /// 文件视图的「比较方式」下拉（UX-56）：自动 / 文本 / 结构 / 表格 / 二进制。
    ///
    /// 选了就改**这个扩展名的默认**（写进 `session.json`），并就地重读这一对；
    /// 想回到按格式自动挑，再点一次「自动」即可。
    fn file_rule_menu_overlay(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let Some((x, y)) = self.file_rule_menu else {
            return div().into_any_element();
        };
        let current = self.pair_rule();
        let ext = self.pair_ext();
        let items: Vec<AnyElement> = fileview::Rule::ALL
            .iter()
            .map(|rule| {
                let target = *rule;
                let active = current == target;
                div()
                    .id(SharedString::from(format!("file-rule-{}", target.key())))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .text_color(rgb(if active { ACCENT } else { FG }))
                    .when(active, |style| style.bg(rgb(FIELD_ACTIVE)))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(target.label())
                            .child(if active { "✓" } else { "" }),
                    )
                    .child(div().text_xs().text_color(rgb(DIM)).child(target.hint()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.set_pair_rule(target, cx);
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        // 档名 + 一句说明：约 56 px 一档，另加一行「这次改的是哪个扩展名」。
        let est_h = 8.0 + (fileview::Rule::ALL.len() as f32) * 56.0 + 22.0;
        let (mx, my) = place_menu(x, y + 4.0, 330.0, est_h, viewport);
        let head = match &ext {
            Some(ext) => trf(format!("改的是 .{} 的默认比较方式", ext)),
            None => trs("这一对没有扩展名，只能按格式自动挑").to_string(),
        };
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.file_rule_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(mx))
                    .top(px(my))
                    .w(px(330.0))
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .on_scroll(
                        cx.listener(|_this, _event: &gpui::ScrollEvent, _window, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(head)),
                    )
                    .children(items),
            )
            .into_any_element()
    }

    /// 右键「内容比较」的规则下拉（UX-57）：先定这一次读盘用哪档，再去读。
    ///
    /// 只列真读盘的四档；选完就按这一档扫（文件夹会**自动递归读完整棵子树**，
    /// 目录本身不比较，只比成对的文件），但**不改**工具栏上的全局档位。
    fn verify_menu_overlay(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let Some(menu) = self.verify_menu.clone() else {
            return div().into_any_element();
        };
        let choices = verify_choices();
        let items: Vec<AnyElement> = choices
            .iter()
            .map(|(mode, label, hint)| {
                let mode = *mode;
                let label = *label;
                let hint = *hint;
                let rel = menu.rel.clone();
                let is_dir = menu.is_dir;
                let active = self.content == mode;
                div()
                    .id(SharedString::from(format!("verify-{:?}", mode)))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .text_color(rgb(if active { ACCENT } else { FG }))
                    .when(active, |style| style.bg(rgb(FIELD_ACTIVE)))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(label)
                            .child(if active { "✓" } else { "" }),
                    )
                    .child(div().text_xs().text_color(rgb(DIM)).child(hint))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.verify_menu = None;
                            if is_dir {
                                this.verify_content_dir(&rel, mode, label, cx);
                            } else {
                                this.verify_content_row(&rel, mode, label, cx);
                            }
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        let head = if menu.is_dir {
            trf(format!(
                "内容比较 {}：按哪一档规则读里面的文件（目录本身不算差异）",
                menu.rel
            ))
        } else {
            trf(format!("内容比较 {}：按哪一档规则读这一对", menu.rel))
        };
        let est_h = 8.0 + (choices.len() as f32) * 56.0 + 22.0;
        let (mx, my) = place_menu(menu.x, menu.y + 4.0, 340.0, est_h, viewport);
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.verify_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(mx))
                    .top(px(my))
                    .w(px(340.0))
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .on_scroll(
                        cx.listener(|_this, _event: &gpui::ScrollEvent, _window, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(head)),
                    )
                    .children(items),
            )
            .into_any_element()
    }

    /// 着色语言下拉：第一项「自动」按扩展名，其余是手动指定。
    fn lang_menu_overlay(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let Some((x, y)) = self.lang_menu else {
            return div().into_any_element();
        };
        let mut items: Vec<AnyElement> = Vec::with_capacity(Lang::ALL.len() + 1);
        let auto_active = self.lang_override.is_none();
        items.push(
            div()
                .id("lang-auto")
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .py_1()
                .text_sm()
                .text_color(rgb(if auto_active { ACCENT } else { FG }))
                .when(auto_active, |style| style.bg(rgb(FIELD_ACTIVE)))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                .child(tr("自动（按扩展名）"))
                .child(if auto_active { "✓" } else { "" })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.lang_override = None;
                        this.lang_menu = None;
                        cx.notify();
                    }),
                )
                .into_any_element(),
        );
        for lang in Lang::ALL {
            if lang == Lang::Plain {
                continue;
            }
            let active = self.lang_override == Some(lang);
            items.push(
                div()
                    .id(SharedString::from(format!("lang-{}", lang.label())))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .text_color(rgb(if active { ACCENT } else { FG }))
                    .when(active, |style| style.bg(rgb(FIELD_ACTIVE)))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(lang.label())
                    .child(if active { "✓" } else { "" })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.lang_override = Some(lang);
                            this.lang_menu = None;
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            );
        }

        // 一般贴着按钮往上弹（按钮在底部状态栏，往下会出窗口）；落点统一交给
        // `place_menu`：下面放不下就翻上去，贴边时留 4 px。
        let est_h = 8.0 + (items.len() as f32) * 28.0;
        let (mx, my) = place_menu(x, y, 190.0, est_h, viewport);
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.lang_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("lang-menu-body")
                    .absolute()
                    .left(px(mx))
                    .top(px(my))
                    .w(px(190.0))
                    .max_h(px((viewport.1 - 8.0).max(120.0)))
                    .overflow_y_scroll()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .children(items),
            )
            .into_any_element()
    }

    /// 标题栏「主题样式」下拉：跟随系统 / 明色 / 暗色，当前项打勾。
    fn theme_menu_overlay(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let Some((x, y)) = self.theme_menu else {
            return div().into_any_element();
        };
        let now = self.theme_setting();
        let mut items: Vec<AnyElement> = Vec::with_capacity(3);
        for (value, label) in [
            ("system", trs("跟随系统")),
            ("light", trs("明色")),
            ("dark", trs("暗色")),
        ] {
            let active = now == value;
            items.push(
                div()
                    .id(SharedString::from(format!("theme-{value}")))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .text_color(rgb(if active { ACCENT } else { FG }))
                    .when(active, |style| style.bg(rgb(FIELD_ACTIVE)))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child(label)
                    .child(if active { "✓" } else { "" })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.theme_menu = None;
                            this.set_theme_setting(value, cx);
                        }),
                    )
                    .into_any_element(),
            );
        }

        // 标题栏在最上面，所以菜单只会往下弹；左边对齐到按钮的左沿。
        const W: f32 = 152.0;
        let (mx, my) = place_menu(x - W + 16.0, y + 14.0, W, 8.0 + 3.0 * 28.0, viewport);
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.theme_menu = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("theme-menu-body")
                    .absolute()
                    .left(px(mx))
                    .top(px(my))
                    .w(px(W))
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .children(items),
            )
            .into_any_element()
    }

    /// 顶部标签栏：目录 / 文件，用标签切换主区域。
    /// 目录视图：左右两栏对齐的表格（名称 / 类型 / 大小 / 修改时间 ×2）。
    fn dir_table(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        // 两个半栏的宽度都由窗口宽度直接算出来（不是靠 flex 分配，也不随内容伸缩）：
        // 中线严格落在窗口正中，左右第 n 列关于中线镜像。
        let half_w = ((f32::from(window.viewport_size().width) - 1.0) / 2.0).max(320.0);
        // 每一列的 x 偏移都算成一个常量，行和表头都用同一组数、并且绝对定位摆放：
        // 不再让 flex 去「协商」宽度，两半栏就是同一套坐标镜像过去的，绝不可能错开。
        // 半栏里「非名字」部分的总宽度：状态列 + 类型图标列 + 类型 + 大小 + 修改时间，
        // 每段之间 8px 间隔，两端各留 2px。名字列拿走剩下的宽度。
        let fixed = 2.0 + COL_STATUS + 8.0 + COL_TYPE + 8.0 + 8.0 + COL_SIZE + 8.0 + COL_TIME + 8.0;
        let fixed = fixed + 8.0 + COL_EXT;
        let name_w = (half_w - fixed).max(90.0);
        let x_status = 2.0;
        let x_slot = x_status + COL_STATUS + 8.0; // 状态 + 间隔
        let slot_w = COL_TYPE + 8.0 + name_w;
        let x_ext = x_slot + slot_w + 8.0;
        let x_size = x_ext + COL_EXT + 8.0;
        let x_time = x_size + COL_SIZE + 8.0;
        let (sort_key, sort_asc) = self.dir_sort;
        // 表头与数据行用同一套列宽：左半栏、右半栏各一份，互相对齐。
        // 表头每一格都能点：换这一列排序，再点同一列翻方向（▲ / ▼ 标出当前列）。
        let header_half = |cx_cell: &mut Context<Self>| -> AnyElement {
            let at = |x: f32,
                      w: f32,
                      key: SortKey,
                      right: bool,
                      this_w: f32,
                      cx: &mut Context<Self>|
             -> AnyElement {
                let active = sort_key == key;
                let arrow = if active {
                    if sort_asc { " ▲" } else { " ▼" }
                } else {
                    ""
                };
                let mut cell = div()
                    .id(SharedString::from(format!(
                        "sort-{}-{}",
                        this_w as i32,
                        key.label()
                    )))
                    .absolute()
                    .left(px(x))
                    .top_0()
                    .bottom_0()
                    .w(px(w))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(active, |style| style.text_color(rgb(FG)))
                    .hover(|style| style.text_color(rgb(FG)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.set_sort(key, cx);
                        }),
                    );
                if right {
                    cell = cell.justify_end();
                }
                cell.child(SharedString::from(format!("{}{arrow}", key.label())))
                    .into_any_element()
            };
            div()
                .relative()
                .w(px(half_w))
                .h(px(26.0))
                .flex_shrink_0()
                .overflow_hidden()
                .text_xs()
                .text_color(rgb(DIM))
                .child(at(x_slot, slot_w, SortKey::Name, false, half_w, cx_cell))
                .child(at(x_ext, COL_EXT, SortKey::Type, true, half_w, cx_cell))
                .child(at(x_size, COL_SIZE, SortKey::Size, true, half_w, cx_cell))
                .child(at(x_time, COL_TIME, SortKey::Time, true, half_w, cx_cell))
                .into_any_element()
        };

        let header = div()
            .flex()
            .items_start()
            .w(px(half_w * 2.0 + 1.0))
            .items_center()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(header_half(cx))
            .child(div().w(px(1.0)).h(px(26.0)).bg(rgb(BORDER)))
            // 右半栏同样留出状态列，两边的列位置才会关于中线镜像。
            .child(header_half(cx))
            .into_any_element();

        let body = if self.rows.is_empty() {
            // 目录视图默认只看差异：一个差异都没有时，别让人误以为「两侧都是空的」。
            let empty_note = match (&self.session, self.filter) {
                (None, _) => tr("还没有比较结果").to_string(),
                (Some(session), filter) if session.left_total + session.right_total > 0 => {
                    trf(format!(
                        "当前筛选（{}）下没有行：两侧共左 {} 项 / 右 {} 项，切到「全部」可以看到它们",
                        filter.label(),
                        session.left_total,
                        session.right_total
                    ))
                }
                _ => tr("两侧都没有内容").to_string(),
            };
            div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child(empty_note)
                .into_any_element()
        } else {
            uniform_list(
                "tree",
                self.rows.len(),
                cx.processor(move |this, range: Range<usize>, _window, cx| {
                    let mut items = Vec::with_capacity(range.len());
                    // UX-62：左右各一套选择，两半各自上底色，互不影响。
                    let hot_l = |rel: &str| this.hot_of(rel, Side::Left);
                    let hot_r = |rel: &str| this.hot_of(rel, Side::Right);
                    for ix in range {
                        let Some(row) = this.rows.get(ix).cloned() else {
                            continue;
                        };
                        let hot = [hot_l(&row.rel), hot_r(&row.rel)];
                        items.push(tree_row(ix, &row, hot, half_w, name_w, cx));
                    }
                    items
                }),
            )
            .track_scroll(&self.tree_scroll)
            .w_full()
            .h_full()
            .into_any_element()
        };

        let list_box = self.dir_list_box.clone();
        let rows_len = self.rows.len();
        div()
            .flex()
            .flex_col()
            .w_full()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .relative()
                    .child(body)
                    .child(
                        gpui::canvas(
                            move |bounds, _window, _cx| {
                                list_box.set(Some(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h_full(),
                    )
                    // 右键落在列表空白处（最后一行下面）也要出菜单（UX-61）：
                    // 行自己已经处理过自己的右键，这里只在「y 超过所有行」时接手。
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            let x = f32::from(event.position.x);
                            let y = f32::from(event.position.y);
                            let half = f32::from(window.viewport_size().width) / 2.0;
                            let side = if x < half { Side::Left } else { Side::Right };
                            let box_ = this.dir_list_box.get();
                            let below = match box_ {
                                Some(box_) => {
                                    let top = f32::from(box_.origin.y);
                                    let content_h = rows_len as f32 * 24.0;
                                    // 内容比视口短时才有空白：点在最后一行下方就算空白处。
                                    // （内容比视口长时列表自己会滚，下面没有真正的空白。）
                                    y >= top + content_h
                                }
                                None => false,
                            };
                            debug_event(&format!(
                                "dir-list right down at {x},{y} side={side:?} below={below}"
                            ));
                            if below {
                                cx.stop_propagation();
                                this.open_blank_menu(side, x, y, cx);
                            }
                        }),
                    ),
            )
            .into_any_element()
    }

    fn scan_button(&self, cx: &mut Context<Self>) -> AnyElement {
        // 扫描中：红底闪烁的「停止」，提示里写清楚停下来会保留已扫结果。
        let hot = self.scan_blink;
        div()
            .id("dir-scan-stop")
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .h(px(26.0))
            .flex_shrink_0()
            .rounded_md()
            .bg(rgb(if hot { 0xb4352c } else { 0x7a2a24 }))
            .text_xs()
            .text_color(rgb(0xffe9e6))
            .cursor_pointer()
            .tooltip(|_window, cx| {
                cx.new(|_| Hint {
                    text: tr("停止后续的目录与内容比较，已经扫出来的行都留着").into(),
                })
                .into()
            })
            .child("■")
            .child(tr("停止"))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| this.stop_scan(cx)),
            )
            .into_any_element()
    }

    /// 文件视图：按文件类型分派（文本 / Word、表格、图片、二进制），带返回目录的按钮。
    fn file_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // 文本比较同样用两个等宽半栏（按窗口宽度算死），中线落在窗口正中。
        let half_w = ((f32::from(window.viewport_size().width) - 1.0) / 2.0).max(320.0);
        let body = match &self.file {
            None => div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child(tr("正在读取…"))
                .into_any_element(),
            Some(FileView::Note(text)) => div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child(SharedString::from(text.clone()))
                .into_any_element(),
            Some(FileView::Lines { diff, .. }) if diff.lines.is_empty() => div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child(tr("空文件"))
                .into_any_element(),
            Some(FileView::Lines { diff, .. }) => {
                {
                    // 列表每项都要拿同一份行表：算一次放进缓存，逐项渲染去取，
                    // 不然一帧里按可见行数把整份行表算上十几遍。
                    let rows: Rc<Vec<SectionRow>> = Rc::new(self.visible_rows());
                    self.rows_cache.replace(Some(rows.clone()));
                    if rows.is_empty() {
                        let mut empty = div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_4()
                            .text_sm()
                            .text_color(rgb(DIM))
                            .child(SharedString::from(trf(format!(
                                "当前筛选（{}）下没有行",
                                self.line_filter.label()
                            ))));
                        if self.line_filter != LineFilter::All {
                            empty = empty.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(ACCENT))
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgb(FG)))
                                    .child(trs("显示全部行"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            cx.stop_propagation();
                                            this.line_filter = LineFilter::All;
                                            this.line_focus = 0;
                                            this.persist();
                                            cx.notify();
                                        }),
                                    ),
                            );
                        }
                        empty.into_any_element()
                    } else {
                        // 可见区间先算出来：概览条那条视口带照它画，页大小也照它算。
                        self.line_view.set(self.line_span(rows.len()));
                        // 概览条贴在列表右边（竖向 minimap）：差异分布 + 点哪跳哪。
                        let strip = self.overview_strip(&rows, diff, cx);
                        // 多行选中时的整段同步条：选中一段文本 = 一个比较块，
                        // 两个按钮把这块整体写到对面（和 Ctrl+L / Ctrl+R 同一条路）。
                        // 旧版「列表上方整宽同步条」已被行内浮动条取代（UX-23），
                        // 这段排版不再挂到画面上，留着只为少动外层结构。
                        let _sel_bar_legacy = if false {
                            let pill = |label: &'static str, side: Side, cx: &mut Context<Self>| {
                                div()
                                    .id(SharedString::from(format!("sel-sync-{label}")))
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .bg(rgb(FIELD))
                                    .text_xs()
                                    .text_color(rgb(FG))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(0x2a2f38)))
                                    .child(label)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _event, _window, cx| {
                                            cx.stop_propagation();
                                            this.apply_selection(side, cx);
                                        }),
                                    )
                                    .into_any_element()
                            };
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .py_1()
                                .bg(rgb(FIELD_ACTIVE))
                                .border_b_1()
                                .border_color(rgb(BORDER))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(DIM))
                                        .child(SharedString::from(self.selection_note())),
                                )
                                .child(div().flex_1())
                                .child(pill(trs("← 同步到左侧"), Side::Left, cx))
                                .child(pill(trs("同步到右侧 →"), Side::Right, cx))
                                .into_any_element()
                        } else {
                            div().into_any_element()
                        };
                        let find_bar = if self.find_open {
                            self.find_bar(cx)
                        } else {
                            div().into_any_element()
                        };
                        // 表格模式：表头钉在顶上，列表里那几行让掉（不再重复画）。
                        let (sticky, list_skip) = self.table_head(&rows, half_w, cx);
                        self.list_skip.set(list_skip);
                        let listed = rows.len().saturating_sub(list_skip);
                        if self.line_list.item_count() != listed {
                            self.line_list.reset(listed);
                        }
                        div()
                        .flex()
                        .flex_col()
                        .h_full()
                        .w_full()
                        .min_w_0()
                        .child(find_bar)
                        .when_some(sticky, |this, header| {
                            this.child(
                                div()
                                    .flex_shrink_0()
                                    .border_b_1()
                                    .border_color(rgb(BORDER))
                                    .child(header),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .min_w_0()
                                .child(
                                    // 行之间的空白、行尾以下都算这一栏：点一下就把侧钉住。
                                    div()
                                        .flex_1()
                                        .min_h_0()
                                        .min_w_0()
                                        // Ctrl+滚轮改字号（R7）：滚轮上放大、下缩小，其余照常滚动。
                                        .on_scroll(cx.listener(
                                            |this, event: &ScrollEvent, _window, cx| {
                                                if !(event.modifiers.control
                                                    || event.modifiers.platform)
                                                {
                                                    return;
                                                }
                                                cx.stop_propagation();
                                                let dy = match event.delta {
                                                    ScrollDelta::Pixels(delta) => {
                                                        f32::from(delta.y)
                                                    }
                                                    ScrollDelta::Lines(delta) => delta.y,
                                                };
                                                if dy == 0.0 {
                                                    return;
                                                }
                                                this.zoom_font(if dy > 0.0 { -1 } else { 1 }, cx);
                                            },
                                        ))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                |this,
                                                 event: &gpui::MouseDownEvent,
                                                 window,
                                                 cx| {
                                                    if let Some(side) = pane_side(
                                                        f32::from(event.position.x),
                                                        f32::from(window.viewport_size().width),
                                                    ) {
                                                        this.pick_pane(side, false, cx);
                                                    }
                                                },
                                            ),
                                        )
                                        .child(
                                            list(
                                                self.line_list.clone(),
                                                cx.processor(
                                                    move |this, pos: usize, _window, cx| {
                                                        let cached = this.rows_cache.borrow().clone();
                                                        let Some(rows) = cached else {
                                                            return div().into_any_element();
                                                        };
                                                        // 滚动只重画列表本身，父级不重跑：在这里顺手把
                                                        // 可见区间刷新出来，概览条的视口带才跟得上。
                                                        let span = this.line_span(rows.len());
                                                        let (seen_from, seen_to) = this.line_view.get();
                                                        // 行高是量出来的，收敛前会小幅抖动：只认起点变化和
                                                        // 明显的终点变化，免得每帧 notify 起来停不下。
                                                        if span.0 != seen_from
                                                            || span.1.abs_diff(seen_to) > 2
                                                        {
                                                            this.line_view.set(span);
                                                            cx.notify();
                                                        }
                                                        if !matches!(
                                                            this.file,
                                                            Some(FileView::Lines { .. })
                                                        ) {
                                                            return div().into_any_element();
                                                        }
                                                        this.row_at(
                                                            &rows,
                                                            pos + list_skip,
                                                            half_w,
                                                            cx,
                                                        )
                                                        .unwrap_or_else(|| {
                                                            div()
                                                                .h(px(this.font_px * 1.7))
                                                                .into_any_element()
                                                        })
                                                    },
                                                ),
                                            )
                                            .flex_1()
                                            .min_h_0()
                                            .min_w_0()
                                            .into_any_element(),
                                        ),
                                )
                                .child(strip),
                        )
                        .into_any_element()
                    }
                }
                .into_any_element()
            }
            Some(FileView::Grid(data)) => self.grid_view(data, half_w, cx),
            Some(FileView::Sheet(sheet)) if sheet.cells.is_empty() => div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child(tr("两张表没有单元格差异"))
                .into_any_element(),
            Some(FileView::Sheet(sheet)) => {
                // 多张工作表时顶上那排标签说了算：列表只铺当前这张表的差异格。
                let only = (self.sheet_names.len() >= 2)
                    .then(|| self.sheet_names.get(self.sheet_index).cloned())
                    .flatten();
                let pick: Vec<usize> = sheet
                    .cells
                    .iter()
                    .enumerate()
                    .filter(|(_, delta)| {
                        only.as_ref()
                            .is_none_or(|name| delta.sheet.trim() == name.trim())
                    })
                    .map(|(ix, _)| ix)
                    .collect();
                let count = pick.len();
                let list = uniform_list(
                    "cells",
                    count,
                    cx.processor(move |this, range: Range<usize>, _window, _cx| {
                        let mut items = Vec::with_capacity(range.len());
                        let Some(FileView::Sheet(sheet)) = this.file.as_ref() else {
                            return items;
                        };
                        for pos in range {
                            let Some(ix) = pick.get(pos).copied() else {
                                continue;
                            };
                            if let Some(delta) = sheet.cells.get(ix) {
                                items.push(sheet_row(ix, delta));
                            }
                        }
                        items
                    }),
                )
                .h_full();
                let mut col = div().flex().flex_col().h_full().w_full().min_w_0();
                if let Some(tabs) = self.sheet_tabs(cx) {
                    col = col.child(tabs);
                }
                col.child(div().flex_1().min_h_0().child(list))
                    .into_any_element()
            }
            Some(FileView::Image { left, right }) => image_view(self, left, right, cx),
            Some(FileView::Hex(hex)) => div()
                .flex()
                .flex_col()
                .size_full()
                .child(hex_header(hex, cx))
                .child(
                    uniform_list(
                        "hex",
                        hex.rows.len(),
                        cx.processor(|this, range: Range<usize>, _window, _cx| {
                            let mut items = Vec::with_capacity(range.len());
                            let Some(FileView::Hex(hex)) = this.file.as_ref() else {
                                return items;
                            };
                            for ix in range {
                                if let Some(row) = hex.rows.get(ix) {
                                    items.push(hex_row(row));
                                }
                            }
                            items
                        }),
                    )
                    .flex_1()
                    .min_h_0(),
                )
                .into_any_element(),
        };

        // 面板上没有行可点（筛选后为空 / 读不了 / 正在读）：点左半或右半照样算选中这一栏。
        let has_rows =
            matches!(self.file, Some(FileView::Lines { .. })) && !self.visible_rows().is_empty();
        let mut shell = div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(div().flex_1().min_h_0().min_w_0().child(body));
        if !has_rows {
            shell = shell.on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    if let Some(side) = pane_side(
                        f32::from(event.position.x),
                        f32::from(window.viewport_size().width),
                    ) {
                        this.pick_pane(side, true, cx);
                    }
                }),
            );
        }
        shell.into_any_element()
    }
}
/// 十六进制视图的头部：差异概览 + 翻页 / 跳转。
fn hex_header(hex: &fileview::HexData, cx: &mut Context<Fcmp>) -> AnyElement {
    let button = |icon: &'static str, id: &'static str| {
        div()
            .id(id)
            .px_2()
            .py_0p5()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .text_xs()
            .text_color(rgb(FG))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
            .child(icon)
    };

    div()
        .flex()
        .items_center()
        .gap_1()
        .px_3()
        .py_1()
        .border_b_1()
        .border_color(rgb(BORDER))
        .bg(rgb(PANEL))
        .child(button(trs("⇤ 首段"), "hex-first").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _event, _window, cx| this.seek_hex(0, cx)),
        ))
        .child(button(trs("⟨ 上段"), "hex-prev").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _event, _window, cx| {
                let back = this.hex_start.saturating_sub(fileview::HEX_PAGE);
                this.seek_hex(back, cx);
            }),
        ))
        .child(button(trs("下段 ⟩"), "hex-next").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _event, _window, cx| {
                let forward = this.hex_start + fileview::HEX_PAGE;
                this.seek_hex(forward, cx);
            }),
        ))
        .child(button(trs("跳到下一处差异"), "hex-jump").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _event, _window, cx| this.jump_next_diff(cx)),
        ))
        .child(div().flex_1())
        .child(
            div()
                .text_xs()
                .text_color(rgb(DIM))
                .child(SharedString::from(trf(format!(
                    "0x{:08X} 起的 {} 行",
                    hex.rows.first().map(|row| row.offset).unwrap_or(0),
                    hex.rows.len()
                )))),
        )
        .into_any_element()
}

/// 图片视图的一侧：标签 + 尺寸 + 原图。
fn image_pane(label: &'static str, side: &fileview::ImageSide) -> AnyElement {
    let info = match (&side.info, side.missing) {
        (Some(info), _) => format!(
            "{}×{} · {} · {}",
            info.width,
            info.height,
            info.format_label,
            human_size(Some(info.bytes))
        ),
        (None, true) => tr("文件缺失").to_string(),
        _ => tr("无法读取").to_string(),
    };

    let canvas = if side.missing {
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(rgb(DIM))
            .child(tr("这一侧没有文件"))
            .into_any_element()
    } else {
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .child(
                img(side.path.clone())
                    .object_fit(gpui::ObjectFit::Contain)
                    .max_w_full()
                    .max_h_full(),
            )
            .into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(rgb(DIM))
                .child(label)
                .child(SharedString::from(info)),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .bg(rgb(PANEL))
                .overflow_hidden()
                .child(canvas),
        )
        .into_any_element()
}

/// 图片视图：并排 / 叠加（左侧半透明压在右侧上）/ 热力图（蓝 → 黄 → 红）。
fn image_view(
    this: &Fcmp,
    left: &fileview::ImageSide,
    right: &fileview::ImageSide,
    cx: &mut Context<Fcmp>,
) -> AnyElement {
    let chip = |mode: ImageMode| -> AnyElement {
        let active = this.image_mode == mode;
        div()
            .id(SharedString::from(format!("img-mode-{}", mode.label())))
            .px_2()
            .py_0p5()
            .rounded_md()
            .border_1()
            .border_color(rgb(if active { ACCENT } else { BORDER }))
            .text_xs()
            .text_color(rgb(if active { ACCENT } else { DIM }))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
            .child(mode.label())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| set_image_mode(this, mode, cx)),
            )
            .into_any_element()
    };

    let note = match this.image_mode {
        ImageMode::Side => tr("两张图并排，各自标尺寸与体积").to_string(),
        ImageMode::Overlay => tr("左侧半透明压在右侧上，对齐看形状").to_string(),
        ImageMode::Heat => match this.heat.as_ref() {
            Some(heat) => heat.summary.clone(),
            None => tr("正在算热力图…").to_string(),
        },
    };

    let body = match this.image_mode {
        ImageMode::Side => div()
            .flex()
            .gap_2()
            .p_2()
            .size_full()
            .child(image_pane(trs("左侧"), left))
            .child(image_pane(trs("右侧"), right))
            .into_any_element(),
        ImageMode::Overlay => {
            if left.missing || right.missing {
                div()
                    .p_4()
                    .text_sm()
                    .text_color(rgb(DIM))
                    .child(tr("两侧都要有图片才能叠加"))
                    .into_any_element()
            } else {
                div()
                    .p_2()
                    .size_full()
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .bg(rgb(PANEL))
                            .overflow_hidden()
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        img(right.path.clone())
                                            .object_fit(gpui::ObjectFit::Contain)
                                            .max_w_full()
                                            .max_h_full(),
                                    ),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        img(left.path.clone())
                                            .object_fit(gpui::ObjectFit::Contain)
                                            .max_w_full()
                                            .max_h_full()
                                            .opacity(0.5),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
        }
        ImageMode::Heat => match this.heat.as_ref() {
            Some(heat) => div()
                .p_2()
                .size_full()
                .child(
                    div()
                        .flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(BORDER))
                        .bg(rgb(PANEL))
                        .overflow_hidden()
                        .child(
                            img(heat.path.clone())
                                .object_fit(gpui::ObjectFit::Contain)
                                .max_w_full()
                                .max_h_full(),
                        ),
                )
                .into_any_element(),
            None => div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child(tr("正在算热力图…"))
                .into_any_element(),
        },
    };

    div()
        .flex()
        .flex_col()
        .size_full()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(chip(ImageMode::Side))
                .child(chip(ImageMode::Overlay))
                .child(chip(ImageMode::Heat))
                .child(div().flex_1())
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(DIM))
                        .child(SharedString::from(note)),
                ),
        )
        .child(div().flex_1().min_h_0().child(body))
        .into_any_element()
}

/// 切图片看法；第一次要看热力图时去后台算。
fn set_image_mode(this: &mut Fcmp, mode: ImageMode, cx: &mut Context<Fcmp>) {
    this.image_mode = mode;
    if mode != ImageMode::Heat || this.heat.is_some() {
        cx.notify();
        return;
    }
    let Some(FileView::Image { left, right }) = this.file.as_ref() else {
        cx.notify();
        return;
    };
    if left.missing || right.missing {
        this.status = tr("两侧都要有图片才能算热力图").into();
        cx.notify();
        return;
    }
    let (left_path, right_path) = (left.path.clone(), right.path.clone());
    let out_dir = std::env::temp_dir().join("fcmp-heat");
    let task = cx
        .background_executor()
        .spawn(async move { fc_core::image_diff::heatmap(&left_path, &right_path, &out_dir) });
    let token = this.token;
    cx.spawn(async move |this, cx| {
        let result = task.await;
        this.update(cx, |this, cx| {
            if this.token != token {
                return;
            }
            match result {
                Ok(map) => {
                    let scaled = map.scaled.map(|(l, r)| {
                        trf(format!("（右图 {}×{} 已缩放到 {}×{}）", r.0, r.1, l.0, l.1))
                    });
                    let tail = scaled.unwrap_or_default();
                    this.status =
                        trf(format!("热力图已生成：{} 个像素不同{tail}", map.differing)).into();
                    this.heat = Some(HeatState {
                        path: map.path.clone(),
                        summary: trf(format!(
                            "{}×{} · {} 个像素不同（蓝少 → 红多）{tail}",
                            map.width, map.height, map.differing
                        )),
                    });
                }
                Err(err) => this.status = trf(format!("热力图失败：{err}")).into(),
            }
            cx.notify();
        })
        .ok();
    })
    .detach();
    cx.notify();
}

/// 路径框里显示用的缩写：太长就只留尾巴（前导 `…`）。
/// 路径有信息量的部分在末尾（目录名 / 文件名），砍头比砍尾更好认。
fn tail_path(value: &str, max_chars: usize) -> String {
    let count = value.chars().count();
    if count <= max_chars {
        return value.to_string();
    }
    let tail: String = value
        .chars()
        .skip(count - (max_chars - 1))
        .collect::<String>();
    format!("…{tail}")
}

/// 编辑路径框时的可见字符窗口 `[起, 止)`：`cap` 是框里大致放得下的字数。
///
/// 光标永远留在窗口里（在末尾就在最后一位），窗口本身尽量靠右 —— 路径最有用的
/// 是末级目录，所以光标不动时看到的就是尾巴；光标左移，窗口跟着往左让。
fn path_window(len: usize, caret: usize, cap: usize) -> (usize, usize) {
    if len <= cap {
        return (0, len);
    }
    let caret = caret.min(len);
    let start = caret.saturating_sub(cap.saturating_sub(1)).min(len - cap);
    (start, start + cap)
}

/// 目录路径的上一层；盘根、UNC 共享根、相对路径都返回 `None`。
fn parent_of_dir(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return None;
    }
    let parent = Path::new(trimmed).parent()?;
    if parent.as_os_str().is_empty() {
        return None;
    }
    Some(parent.to_string_lossy().to_string())
}

/// 临时诊断页（`FCMP_ICONS=1` 启动）：把全部图标按 56px 铺开，确认 gpui 能画出这些 SVG。
fn icon_grid() -> AnyElement {
    const NAMES: [&str; 26] = [
        "folder",
        "file",
        "refresh",
        "swap",
        "expand",
        "collapse",
        "copy-right",
        "copy-left",
        "move-right",
        "move-left",
        "plus",
        "pencil",
        "trash",
        "eye",
        "undo",
        "redo",
        "prev",
        "next",
        "sections",
        "numbers",
        "syntax",
        "filter",
        "save",
        "close",
        "up",
        "archive",
    ];
    let mut grid = div().flex().flex_wrap().gap_3().p_4();
    for name in NAMES {
        let path: &'static str = match name {
            "folder" => "icons/folder.svg",
            "file" => "icons/file.svg",
            "refresh" => "icons/refresh.svg",
            "swap" => "icons/swap.svg",
            "expand" => "icons/expand.svg",
            "collapse" => "icons/collapse.svg",
            "copy-right" => "icons/copy-right.svg",
            "copy-left" => "icons/copy-left.svg",
            "move-right" => "icons/move-right.svg",
            "move-left" => "icons/move-left.svg",
            "plus" => "icons/plus.svg",
            "pencil" => "icons/pencil.svg",
            "trash" => "icons/trash.svg",
            "eye" => "icons/eye.svg",
            "undo" => "icons/undo.svg",
            "redo" => "icons/redo.svg",
            "prev" => "icons/prev.svg",
            "next" => "icons/next.svg",
            "sections" => "icons/sections.svg",
            "numbers" => "icons/numbers.svg",
            "syntax" => "icons/syntax.svg",
            "filter" => "icons/filter.svg",
            "save" => "icons/save.svg",
            "close" => "icons/close.svg",
            "up" => "icons/up.svg",
            _ => "icons/archive.svg",
        };
        grid = grid.child(
            div()
                .w(px(96.0))
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .text_color(rgb(FG))
                .child(
                    gpui::svg()
                        .path(path)
                        .w(px(56.0))
                        .h(px(56.0))
                        .text_color(rgb(FG)),
                )
                .child(div().text_xs().text_color(rgb(DIM)).child(name)),
        );
    }
    div()
        .size_full()
        .bg(rgb(BG))
        .text_color(rgb(FG))
        .child(div().p_3().text_sm().child(tr("图标诊断（FCMP_ICONS=1）")))
        .child(grid)
        .into_any_element()
}

/// 工具栏里的竖分隔线，把按钮按功能分组——和 Beyond Compare 的分组习惯一致。
fn sep() -> AnyElement {
    div()
        .w(px(1.0))
        .h(px(18.0))
        .mx_1()
        .flex_shrink_0()
        .bg(rgb(BORDER))
        .into_any_element()
}

/// 悬停提示的内容：一行小字。gpui 的 tooltip 要一个 View，这里做一个最小的。
// ====================================================================
// ==== 10 通用控件与行构建 ====
// ====================================================================
struct Hint {
    text: SharedString,
}

impl Render for Hint {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x2c313a))
            .border_1()
            .border_color(rgb(BORDER))
            .text_xs()
            .text_color(rgb(FG))
            .whitespace_nowrap()
            .child(self.text.clone())
    }
}

/// 图标按钮：16px 线性图标 + 悬停提示，28×26 的点击区。
/// `active` 用于开关类（当前视图 / 分段 / 行号 / 着色），`enabled` 为 false 时变灰且不响应。
fn glyph_button(
    icon: &'static str,
    id: &'static str,
    tip: impl Into<SharedString>,
    active: bool,
    enabled: bool,
    action: impl Fn(&mut Fcmp, &mut Context<Fcmp>) + 'static,
    cx: &mut Context<Fcmp>,
) -> AnyElement {
    let tip: SharedString = tip.into();
    let color = if !enabled {
        0x4a505a
    } else if active {
        FG
    } else {
        DIM
    };
    let mut item = div()
        .id(id)
        .w(px(28.0))
        .h(px(26.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(if active {
            rgb(FIELD)
        } else {
            gpui::rgba(0x00000000)
        })
        .text_color(rgb(color))
        .tooltip(move |_window, cx| cx.new(|_| Hint { text: tip.clone() }).into())
        .child(
            gpui::svg()
                .path(icon)
                .w(px(16.0))
                .h(px(16.0))
                .text_color(rgb(color)),
        );
    if enabled {
        item = item
            .cursor_pointer()
            .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| action(this, cx)),
            );
    }
    item.into_any_element()
}

/// 文字型分段按钮（全部 / 仅差异 / 仅相同）：这类是模式名，保留文字比图标好认。
fn seg_text(
    label: impl Into<SharedString>,
    id: &'static str,
    active: bool,
    action: impl Fn(&mut Fcmp, &mut Context<Fcmp>) + 'static,
    cx: &mut Context<Fcmp>,
) -> AnyElement {
    div()
        .id(id)
        .px_2()
        .h(px(24.0))
        .flex()
        .items_center()
        .flex_shrink_0()
        .rounded_md()
        .bg(if active {
            rgb(ACCENT)
        } else {
            gpui::rgba(0x00000000)
        })
        .text_xs()
        .text_color(rgb(if active { FG } else { DIM }))
        .cursor_pointer()
        .hover(move |style| {
            if active {
                style.opacity(0.9)
            } else {
                style.bg(rgb(FIELD_ACTIVE))
            }
        })
        .child(label.into())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| action(this, cx)),
        )
        .into_any_element()
}

/// 表格视图的一行：单元格地址 + 左侧值 + 右侧值。
fn sheet_row(index: usize, delta: &fc_core::office::CellDelta) -> AnyElement {
    use fc_core::office::CellKind;
    let (color, label) = match delta.kind {
        CellKind::Different => (DIFF, tr("不同")),
        CellKind::LeftOnly => (LEFT_ONLY, tr("仅左")),
        CellKind::RightOnly => (RIGHT_ONLY, tr("仅右")),
        CellKind::Same => (SAME, tr("相同")),
    };
    let cell = |value: &Option<String>| -> AnyElement {
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_sm()
            .text_color(rgb(FG))
            .child(SharedString::from(value.clone().unwrap_or_default()))
            .into_any_element()
    };

    div()
        .id(("cell", index))
        .flex()
        .w_full()
        .items_center()
        .gap_2()
        .px_3()
        .py_1()
        .border_b_1()
        .border_color(rgb(0x22262e))
        .child(
            div()
                .w(px(150.0))
                .flex_shrink_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(DIM))
                .child(SharedString::from(delta.addr.clone())),
        )
        .child(cell(&delta.left))
        .child(div().w(px(1.0)).h(px(18.0)).bg(rgb(BORDER)))
        .child(cell(&delta.right))
        .child(
            div()
                .w(px(44.0))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(rgb(color))
                .child(label),
        )
        .into_any_element()
}

/// 十六进制视图的一行：偏移 + 左侧字节/ASCII + 右侧字节/ASCII。
fn hex_row(row: &fc_core::HexRow) -> AnyElement {
    let side = |cells: &[fc_core::HexCell]| -> (String, String) {
        let mut hex = String::with_capacity(cells.len() * 3);
        let mut ascii = String::with_capacity(cells.len());
        for cell in cells {
            match cell.byte {
                Some(byte) => {
                    hex.push_str(&format!("{byte:02X} "));
                    ascii.push(if (0x20..0x7f).contains(&byte) {
                        byte as char
                    } else {
                        '.'
                    });
                }
                None => {
                    hex.push_str("   ");
                    ascii.push(' ');
                }
            }
        }
        (hex, ascii)
    };

    let (left_hex, left_ascii) = side(&row.left);
    let (right_hex, right_ascii) = side(&row.right);
    let changed = row
        .left
        .iter()
        .zip(row.right.iter())
        .any(|(l, r)| l.diff || r.diff);

    let half = |hex: String, ascii: String| -> AnyElement {
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .font_family("Consolas")
                    .text_xs()
                    .text_color(rgb(if changed { 0xffb3b3 } else { FG }))
                    .child(SharedString::from(hex)),
            )
            .child(
                div()
                    .w(px(120.0))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .font_family("Consolas")
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(ascii)),
            )
            .into_any_element()
    };

    div()
        .id(("hex", row.index))
        .flex()
        .w_full()
        .items_center()
        .gap_2()
        .px_3()
        .child(
            div()
                .w(px(86.0))
                .flex_shrink_0()
                .font_family("Consolas")
                .text_xs()
                .text_color(rgb(DIM))
                .child(SharedString::from(format!("{:08X}", row.offset))),
        )
        .child(half(left_hex, left_ascii))
        .child(div().w(px(1.0)).h(px(16.0)).bg(rgb(BORDER)))
        .child(half(right_hex, right_ascii))
        .into_any_element()
}

/// 只有设置了环境变量 `FCMP_DEBUG_EVENTS=1` 时才把鼠标/键盘事件追加到
/// `%TEMP%\fcmp-gpui-events.log`，平时不产生任何 IO。
fn debug_enabled() -> bool {
    // 环境变量，或直接放一个哨兵文件（gcu 拉起的实例继承不到环境变量时用）。
    std::env::var_os("FCMP_DEBUG_EVENTS").is_some()
        || std::env::temp_dir().join("fcmp-debug-on").exists()
}

/// 归档 / 包类文件按目录树看待（zip 对 zip 比成员），不当普通文件比字节。
fn is_container(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "zip" | "jar" | "war" | "apk" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz"
    )
}

/// 两侧都是磁盘上的普通文件：直接走文件视图，不用建目录会话。
fn both_plain_files(left: &Path, right: &Path) -> bool {
    left.is_file() && right.is_file() && !is_container(left) && !is_container(right)
}

/// 这一次按键真正「打出来」的文字。
///
/// GPUI 在 Windows 上不少情况下 `key_char` 是空的（输入法开着、某些键位布局、
/// 组合键的第二次投递），这时自绘输入框一个字都收不到，表现就是「点上去能高亮，
/// 但怎么打字都没反应」。所以这里在 `key_char` 为空时退回到单字符的 `key`，
/// 并按 Shift 补大小写；Ctrl / Alt / Win 组合键一律不算输入。
fn typed_text(keystroke: &gpui::Keystroke) -> Option<String> {
    if keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform {
        return None;
    }
    if let Some(text) = keystroke.key_char.as_ref()
        && !text.is_empty()
        && !text.chars().all(char::is_control)
    {
        return Some(text.clone());
    }
    let key = keystroke.key.as_str();
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || ch.is_control() {
        return None;
    }
    Some(if keystroke.modifiers.shift {
        ch.to_uppercase().to_string()
    } else {
        ch.to_string()
    })
}

fn debug_event(line: &str) {
    if !debug_enabled() {
        return;
    }
    use std::io::Write as _;
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    let path = std::env::temp_dir().join("fcmp-gpui-events.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "[{:>6} ms] {line}", start.elapsed().as_millis());
    }
}

/// `FCMP_DEBUG_FILE_RULE` 只认一次：换比较方式会重读同一个文件，
/// 钩子要是每次都生效就成了死循环（UX-56 验收用）。
fn debug_once_file_rule() -> Option<fileview::Rule> {
    use std::sync::Once;
    static TAKEN: Once = Once::new();
    let spec = std::env::var("FCMP_DEBUG_FILE_RULE").ok()?;
    let mut picked = None;
    TAKEN.call_once(|| picked = Some(fileview::Rule::from_key(spec.trim())));
    picked
}

/// 展开集合转成稳定的列表（存盘 / 交接标签页用）。
fn expanded_list(set: &HashSet<String>) -> Vec<String> {
    let mut list: Vec<String> = set.iter().cloned().collect();
    list.sort();
    list
}

fn human_size(size: Option<u64>) -> String {
    match size {
        None => String::new(),
        Some(0) => "0".to_string(),
        Some(bytes) => {
            let units = ["B", "KB", "MB", "GB", "TB"];
            let mut value = bytes as f64;
            let mut unit = 0;
            while value >= 1024.0 && unit + 1 < units.len() {
                value /= 1024.0;
                unit += 1;
            }
            if unit == 0 {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {}", units[unit])
            }
        }
    }
}

fn verdict_color(verdict: Verdict) -> u32 {
    match verdict {
        Verdict::Same => SAME,
        Verdict::Different => DIFF,
        Verdict::LeftOnly => LEFT_ONLY,
        Verdict::RightOnly => RIGHT_ONLY,
        Verdict::Minor => MINOR,
    }
}

/// 按扩展名挑一个文件类型图标：一个文件在目录表里就能看出「它会被哪种视图比」。
fn type_icon(name: &str, is_dir: bool) -> &'static str {
    if is_dir {
        return "icons/folder.svg";
    }
    // 扩展名与图标的对应只在 `fc_core::formats` 里写一份。
    fc_core::formats::icon_of(std::path::Path::new(name))
}

/// 一行的「展开三角 + 类型图标」小块：目录显示 ▸/▾，文件显示按扩展名挑的图标。
/// 展开 / 收起交给整行的点击处理（目录行点一下就展开），这里只负责画。
fn dir_type_block(row: &TreeRow, slot: usize, icon: &'static str, mark_color: u32) -> AnyElement {
    let lead: AnyElement = if row.is_dir {
        div()
            .w(px(10.0))
            .flex_shrink_0()
            .text_xs()
            .text_color(rgb(DIM))
            .child(SharedString::from(if row.open { "▾" } else { "▸" }))
            .into_any_element()
    } else {
        div().w(px(10.0)).flex_shrink_0().into_any_element()
    };
    div()
        .id(("type", slot))
        .w(px(COL_TYPE))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_1()
        .child(lead)
        .child(
            gpui::svg()
                .path(icon)
                .w(px(14.0))
                .h(px(14.0))
                .flex_shrink_0()
                .text_color(rgb(mark_color)),
        )
        .into_any_element()
}

/// 目录视图的一行：左栏一格 + 右栏一格，两侧列宽一致
/// （展开图标 / 类型图标 / 名称 / 类型 / 大小 / 修改时间）。
#[allow(clippy::too_many_arguments)]
fn tree_row(
    index: usize,
    row: &TreeRow,
    hot: [CellHot; 2],
    half_w: f32,
    name_w: f32,
    cx: &mut Context<Fcmp>,
) -> AnyElement {
    let glyph = match row.verdict {
        Verdict::Same => "=",
        Verdict::Different => "≠",
        Verdict::LeftOnly => "−",
        Verdict::RightOnly => "+",
        Verdict::Minor => "~",
    };
    let color = verdict_color(row.verdict);
    let mark_color = if row.verdict == Verdict::Same {
        DIM
    } else {
        color
    };
    let indent = px(row.depth as f32 * ROW_INDENT);
    // 名字就是名字：不再往后面挂「（N 项）」。那个数字要扫完整个子树才有，
    // 又挤掉名字的宽度，对「哪边不一样」这件事没有帮助。
    let name = SharedString::from(row.name.clone());
    let ext = SharedString::from(if row.is_dir {
        String::new()
    } else {
        std::path::Path::new(&row.name)
            .extension()
            .map(|e| e.to_string_lossy().to_uppercase())
            .unwrap_or_default()
    });
    let icon = type_icon(&row.name, row.is_dir);
    // 目录不显示大小（元数据里没有「目录总大小」这一说，写 0 反而误导）。
    let left_size = SharedString::from(if row.is_dir {
        String::new()
    } else {
        human_size(row.left_size)
    });
    let right_size = SharedString::from(if row.is_dir {
        String::new()
    } else {
        human_size(row.right_size)
    });
    let left_time = SharedString::from(
        row.left_mtime
            .map(fc_core::fsutil::fmt_mtime)
            .unwrap_or_default(),
    );
    let right_time = SharedString::from(
        row.right_mtime
            .map(fc_core::fsutil::fmt_mtime)
            .unwrap_or_default(),
    );

    // 「图标 + 名称」这一格的宽度：表头里是「类型列 + 间隔 + 名字列」，行里是同宽一格，
    // 每一列都用固定偏移绝对定位（和表头同一组常量）：层级缩进、某一侧没有文件，
    // 都不会再把后面的列推歪，两半栏就是同一套坐标镜像过去的。
    let x_status = 2.0;
    let x_slot = x_status + COL_STATUS + 8.0;
    let slot_w = COL_TYPE + 8.0 + name_w;
    let x_ext = x_slot + slot_w + 8.0;
    let x_size = x_ext + COL_EXT + 8.0;
    let x_time = x_size + COL_SIZE + 8.0;
    let cell = |present: bool,
                status: &'static str,
                block: AnyElement,
                size: &SharedString,
                mtime: &SharedString,
                hot: CellHot|
     -> AnyElement {
        let mut half = div()
            .relative()
            .w(px(half_w))
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            // 底色按这一半自己的选择状态上（UX-62）：左边选的和右边选的分开亮。
            .when(hot == CellHot::Selected, |style| style.bg(rgb(0x25314a)))
            .when(hot == CellHot::Marked, |style| style.bg(rgb(0x1e2a3d)));
        half = half.child(
            div()
                .absolute()
                .left(px(x_status))
                .top_0()
                .bottom_0()
                .w(px(COL_STATUS))
                .flex()
                .items_center()
                .text_color(rgb(mark_color))
                .child(status),
        );
        if present {
            half = half.child(
                div()
                    .absolute()
                    .left(px(x_slot))
                    .top_0()
                    .bottom_0()
                    .w(px(slot_w))
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl(indent)
                    .overflow_hidden()
                    .child(block)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(rgb(color))
                            .child(name.clone()),
                    ),
            );
        }
        let num = |x: f32, w: f32, text: &SharedString| -> AnyElement {
            div()
                .absolute()
                .left(px(x))
                .top_0()
                .bottom_0()
                .w(px(w))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_right()
                .text_xs()
                .text_color(rgb(DIM))
                .child(text.clone())
                .into_any_element()
        };
        // 类型列一直显示（不再有工具栏开关）：扫目录时一眼能看出哪类文件。
        half = half.child(num(x_ext, COL_EXT, &ext));
        half = half
            .child(num(x_size, COL_SIZE, size))
            .child(num(x_time, COL_TIME, mtime));
        half.into_any_element()
    };

    div()
        .id(("row", index))
        .flex()
        .w(px(half_w * 2.0 + 1.0))
        .h(px(24.0))
        .items_center()
        .text_sm()
        .cursor_pointer()
        .hover(|style| style.bg(rgb(0x1f242d)))
        .child(cell(
            row.verdict != Verdict::RightOnly,
            if row.verdict == Verdict::RightOnly {
                ""
            } else {
                glyph
            },
            dir_type_block(row, index * 2, icon, mark_color),
            &left_size,
            &left_time,
            hot[0],
        ))
        .child(div().w(px(1.0)).h(px(20.0)).bg(rgb(BORDER)))
        .child(cell(
            row.verdict != Verdict::LeftOnly,
            if row.verdict == Verdict::LeftOnly {
                ""
            } else {
                glyph
            },
            dir_type_block(row, index * 2 + 1, icon, mark_color),
            &right_size,
            &right_time,
            hot[1],
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
                // 点的是左半栏还是右半栏，决定复制/移动只朝哪个方向。
                let half = f32::from(window.viewport_size().width) / 2.0;
                let side = if x < half { Side::Left } else { Side::Right };
                debug_event(&format!("row {index} left down at {x},{y} side={side:?}"));
                let modifiers = event.modifiers;
                this.row_pressed(index, x, y, side, modifiers, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
                // 右键点在左半栏还是右半栏，决定菜单作用于哪一侧的文件系统。
                let half = f32::from(window.viewport_size().width) / 2.0;
                let side = if x < half { Side::Left } else { Side::Right };
                debug_event(&format!("row {index} right down at {x},{y} side={side:?}"));
                this.open_menu(index, side, x, y, cx);
            }),
        )
        .into_any_element()
}
// 文件视图的一行：左栏一行、右栏一行，行号各自独立。
// ====================================================================
// ==== 11 差异行渲染 · 顶层渲染 · 入口 ====
// ====================================================================

// ====================================================================
// ==== 差异行几何 · 两栏宽度与中间那道缝（UX-53） ====
// ====================================================================
/// 中缝宽度：要同时容下两枚 24 px 的箭头按钮（写过去 + 删掉多余行）和选中段那两枚小药丸。
const GUT_W: f32 = 52.0;
/// 箭头按钮宽（中缝里那个方块）。
const CHIP_W: f32 = 24.0;
/// 两枚箭头并排时的间隔。
const CHIP_GAP: f32 = 2.0;

/// 一行的横向几何：两栏各多宽、中缝占哪一段。
/// 渲染与鼠标命中必须用同一个解——各写一套式子，迟早会在某个窗口宽度下歪开。
#[derive(Clone, Copy, Debug, PartialEq)]
struct DiffGeom {
    /// 两栏 + 中缝的标称半宽：整行宽 = half_w * 2 + 1。
    half_w: f32,
    /// 挖掉中缝之后一栏的实际宽度（左右同宽）。
    cell_w: f32,
}

impl DiffGeom {
    /// 从窗口宽度算（渲染入口与鼠标命中都用它）。
    fn new(viewport_w: f32) -> Self {
        Self::from_half_w(((viewport_w - 1.0) / 2.0).max(320.0))
    }

    /// 已经算好半宽时用（`diff_row` 是从调用方接过来的）。
    fn from_half_w(half_w: f32) -> Self {
        // 总宽固定为 half_w*2+1，只是从中间挖出 GUT_W 平分给两栏。
        let cell_w = ((half_w * 2.0 + 1.0 - GUT_W) / 2.0).max(240.0);
        Self { half_w, cell_w }
    }

    /// 中缝的横向区间（左栏右侧那条线到右栏左侧那条线）。
    fn gutter(&self) -> std::ops::RangeInclusive<f32> {
        self.cell_w..=self.cell_w + GUT_W
    }

    /// n 枚按钮并排时整组居中，返回最左一枚的起点。
    fn slot_x(&self, n: usize) -> f32 {
        let span = n as f32 * CHIP_W + n.saturating_sub(1) as f32 * CHIP_GAP;
        self.cell_w + (GUT_W - span) / 2.0
    }

    /// 落点：`None` 不在中缝里；`Some(i)` 落在第 i 格。
    /// 前 `chips.len()` 格是写过去，最后一格是删行。
    ///
    /// 缝里的留白按「离哪一枚最近」算（含两枚之间那道 2 px 缝）。以前留白一律
    /// 当空，结果偏半像素点上去什么也不发生，看起来就是「箭头偶尔按不动」。
    fn slot(&self, x: f32, n: usize) -> Option<usize> {
        if n == 0 || !self.gutter().contains(&x) {
            return None;
        }
        let step = CHIP_W + CHIP_GAP;
        let mut best = 0;
        let mut best_gap = f32::MAX;
        for i in 0..n {
            let center = self.slot_x(n) + i as f32 * step + CHIP_W / 2.0;
            let gap = (x - center).abs();
            if gap < best_gap {
                best = i;
                best_gap = gap;
            }
        }
        Some(best)
    }
}

/// 点在文件面板的哪一栏上：左 / 右 / 中缝（`None`）。与渲染共用 `DiffGeom`。
fn pane_side(x: f32, viewport_w: f32) -> Option<Side> {
    let geom = DiffGeom::new(viewport_w);
    if x < geom.cell_w {
        Some(Side::Left)
    } else if x > geom.cell_w + GUT_W {
        Some(Side::Right)
    } else {
        None
    }
}

impl Fcmp {
    /// 画一行：左侧一行 + 右侧一行。两侧各有自己的文本、行号与行内高亮，
    /// 「左边删了一行 + 右边加了一行」这种配对改动就落在同一行里：左红右绿。
    fn diff_row(
        &self,
        pos: usize,
        left: Option<(usize, &model::DiffLine)>,
        right: Option<(usize, &model::DiffLine)>,
        half_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.current_lang();
        let syntax = self.syntax;
        let numbers = self.show_numbers;

        // 提示行（「只对比前 2000 行」「末尾换行不同」「只有一侧有这个文件」）没有行号，
        // 以前两栏都按「no 是 None」画成空白——提示等于被吞了，用户只看到一行空白。
        // 提示行整行横跨两栏平铺出来，才算真说了话。
        let note = left
            .filter(|pair| pair.1.kind == LineKind::Note)
            .or_else(|| right.filter(|pair| pair.1.kind == LineKind::Note));
        if let Some((_, line)) = note {
            return div()
                .w(px(half_w * 2.0 + 1.0))
                .h(px(20.0))
                .flex()
                .items_center()
                .px_2()
                .bg(rgb(0x24292f))
                .text_xs()
                .text_color(rgb(DIM))
                .child(SharedString::from(line.text.clone()))
                .into_any_element();
        }

        // 不画「+ / -」号：相同的行两侧都画、天然对齐；只在一侧的行另一侧留空。
        // 谁多了、谁少了，看哪一栏是空的就够了。
        // 次要差异（只差空白 / 大小写）：底色近乎透明，字色压暗，一眼能看出
        // 「这行有区别但不是实质改动」。
        let minor = self.ignore_minor;
        // 选区（UX-07）：选中的行底色整体往蓝里压一档，红绿性质照旧看得出。
        let in_sel = self
            .sel
            .is_some_and(|(a, b)| pos >= a.min(b) && pos <= a.max(b));
        let side_style = |entry: Option<(usize, &model::DiffLine)>, removed: u32, added: u32| {
            let kind = entry.map(|(_, line)| line.kind);
            let bg = if in_sel {
                match kind {
                    Some(LineKind::Removed) => 0x55313c,
                    Some(LineKind::Added) => 0x2f4f3d,
                    Some(LineKind::Note) => 0x2c3340,
                    _ => 0x2a3a55,
                }
            } else {
                match kind {
                    Some(LineKind::Removed) => removed,
                    Some(LineKind::Added) => added,
                    Some(LineKind::Note) => 0x24292f,
                    Some(LineKind::Minor) if !minor => 0x1b2330,
                    _ => 0,
                }
            };
            let fg = match kind {
                Some(LineKind::Removed) => 0xffb3b3,
                Some(LineKind::Added) => 0xb4e3b4,
                Some(LineKind::Note) => DIM,
                Some(LineKind::Minor) if !minor => 0x8296b4,
                _ => FG,
            };
            let changed = match kind {
                Some(LineKind::Removed) => 0x7a3138,
                Some(LineKind::Added) => 0x2f6b3d,
                Some(LineKind::Note) => 0x4a4a20,
                _ => 0x4a4a20,
            };
            (if bg == 0 { None } else { Some(bg) }, fg, changed)
        };
        let (left_bg, left_fg, left_changed) = side_style(left, 0x3a2024, 0x1f3324);
        let (right_bg, right_fg, right_changed) = side_style(right, 0x3a2024, 0x1f3324);
        // 表格模式下第一行是表头（`aligned_texts` 把表头放在第 1 行）：
        // 底色压一档、字加粗压亮，跟数据行分开——不然满屏数字分不清哪行是列名。
        let header_row = self.table_mode && self.current_is_table();
        let is_header_no = |no: Option<usize>| header_row && no == Some(1);

        let edit_for = |side: Side, diff_ix: usize, no: usize| -> Option<(String, usize)> {
            match self.line_edit.as_ref() {
                Some(edit) if edit.index == diff_ix && edit.side == side => {
                    // 行号也要对上，免得错行。
                    let matches_no = match side {
                        Side::Left => left.map(|(_, line)| line.left_no) == Some(Some(no)),
                        Side::Right => right.map(|(_, line)| line.right_no) == Some(Some(no)),
                    };
                    if matches_no {
                        Some((edit.text.clone(), edit.caret))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };
        let override_for =
            |side: Side, no: usize| -> Option<String> { self.overrides.of(side).get(&no).cloned() };

        let left_ix = left.map(|(ix, _)| ix);
        let right_ix = right.map(|(ix, _)| ix);
        // 只有一侧有内容的行（这一侧多一行 / 那一侧多一行）：空着的那一栏行首挂一枚
        // 指向有内容那侧的箭头，点它就把对面这一行**删掉**，两边立刻一样。
        // 这和段首那枚「把这段写到对面」正好是一对反向操作：一个是把行补过去，
        // 一个是不补、直接把多出来的行去掉。
        // 一个「只有一侧有内容」的连续差异段只挂**一枚**按钮，挂在段首那一行：
        // 点一次把整段从有内容的那一侧抹掉，两边就一样了。早先是一行一枚，
        // 一段 30 行的纯新增就挂 30 个箭头，满屏都是按钮，反倒看不清哪段是哪段。
        let run_head = |ix: usize| -> bool {
            match self.file.as_ref() {
                Some(FileView::Lines { diff, .. }) => match diff.lines.get(ix) {
                    Some(line) => ix == 0 || diff.lines[ix - 1].kind != line.kind,
                    None => false,
                },
                _ => true,
            }
        };
        let one_sided: Option<(usize, Side)> = match (left_ix, right_ix) {
            (Some(ix), None) if run_head(ix) => Some((ix, Side::Left)),
            (None, Some(ix)) if run_head(ix) => Some((ix, Side::Right)),
            _ => None,
        };
        // 段内应用槽（R1-1）：每段差异的第一行挂一枚箭头，指哪边就把这一段写到哪边。
        // UX-51：箭头挪到**两栏中间**那条中缝里（而不是某栏的行首），理由有三条：
        // ① 方向本来就是「从有内容那边到另一边」，画在中间才和语义对得上；
        // ② 行首那 26 px 还给正文，长行少被挤一截；
        // ③ 两侧行号与正文共用同一套左边距，眼睛不用为两侧各适应一次。
        // 段首可能落在左栏（删掉的行）也可能落在右栏（新增的行），两边都要认。
        // 配对行把「左删 + 右增」压成同一视觉行，两侧都在段首时就同时挂 → 与 ←。
        // 选了一段行的时候，段首那几枚箭头先让位：屏幕上只留选区浮动条那一套
        // 「往哪边写」的入口，不用在两处箭头之间挑（UX-50）。清掉选区（Esc）它们就回来。
        let chips: Vec<(usize, Side)> =
            if self.sel.is_some() || matches!(self.file, Some(FileView::Note(_))) {
                Vec::new()
            } else if let Some(FileView::Lines { diff, .. }) = self.file.as_ref() {
                // 第二个字段是「写到哪一侧」：段首在左栏就往右送，在右栏就往左送。
                [
                    left_ix.map(|ix| (ix, Side::Right)),
                    right_ix.map(|ix| (ix, Side::Left)),
                ]
                .into_iter()
                .flatten()
                .filter(|(ix, _)| hunk_head_of_kind(diff, *ix))
                .collect()
            } else {
                Vec::new()
            };
        // 中缝宽度、两栏宽度都由 `DiffGeom` 一个解给出来（渲染和鼠标命中同一份）。
        let geom = DiffGeom::from_half_w(half_w);
        let cell_w = geom.cell_w;
        // 中缝里那枚箭头按钮：`to` 是「写到哪一侧」，箭头就指那边。
        // 删行那枚（指向有内容的一侧）用另一种底色，和「写过去」区分开，不会看混。
        // 普通行的段首箭头与选中行浮动的一对箭头共用这同一套外观。
        let arrow_btn = |delete: bool| -> gpui::Div {
            let (bg, border, fg) = if delete {
                (0x4a3a3a, 0x7a5a5a, 0xffb3b3)
            } else {
                (0x3b4757, 0x55637a, FG)
            };
            div()
                .w(px(CHIP_W))
                .h(px(18.0))
                .flex_shrink_0()
                .flex()
                .justify_center()
                .items_center()
                .rounded_sm()
                .bg(rgb(bg))
                .border_1()
                .border_color(rgb(border))
                .text_xs()
                .text_color(rgb(fg))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x2a2f38)))
        };
        let chip_box = |glyph: &'static str, delete: bool| -> AnyElement {
            arrow_btn(delete)
                .child(SharedString::from(glyph))
                .into_any_element()
        };
        let cell = |side: Side,
                    entry: Option<(usize, &model::DiffLine)>,
                    bg: Option<u32>,
                    fg: u32,
                    changed_bg: u32|
         -> AnyElement {
            let diff_ix = entry.map(|(ix, _)| ix);
            let no = match entry {
                Some((_, line)) => match side {
                    Side::Left => line.left_no,
                    Side::Right => line.right_no,
                },
                None => None,
            };
            let (Some(diff_ix), Some(no)) = (diff_ix, no) else {
                let mut blank = div()
                    .w(px(cell_w))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_1()
                    .pr_2()
                    .py_0p5();
                if let Some(bg) = bg {
                    blank = blank.bg(rgb(bg));
                }
                // 这一侧没有行（对面多出来的行）：这里就是空的一格，删行箭头统一挂在中缝。
                return blank.child(div().flex_1()).into_any_element();
            };
            let line = entry.expect("上面已经确认这一侧有行").1;
            // 表头行：底色压深一档、字色提亮，数据行保持原样。
            let header = is_header_no(Some(no));
            let (bg, fg) = if header {
                (Some(0x232c39u32), 0xffffffu32)
            } else {
                (bg, fg)
            };
            let text = override_for(side, no).unwrap_or_else(|| line.text.clone());
            let editing = edit_for(side, diff_ix, no);
            let is_editing = editing.is_some();
            // 行内改动的掩码只在「没被改过」时有效，改了以后按新内容画。
            let mask = if text == line.text {
                line.segments
                    .as_deref()
                    .map(|segments| changed_mask(&line.text, segments))
            } else {
                None
            };
            let toks = if syntax && lang != Lang::Plain {
                highlight::tokens(lang, &text)
            } else {
                Vec::new()
            };

            let body: AnyElement = if let Some((buffer, caret)) = editing {
                let chars: Vec<char> = buffer.chars().collect();
                let at = caret.min(chars.len());
                let before: String = chars[..at].iter().collect();
                let after: String = chars[at..].iter().collect();
                div()
                    .flex()
                    .items_center()
                    .gap_0()
                    .child(div().whitespace_nowrap().child(SharedString::from(before)))
                    .child(div().w(px(2.0)).h(px(16.0)).bg(rgb(ACCENT)).flex_shrink_0())
                    .child(div().whitespace_nowrap().child(SharedString::from(after)))
                    .into_any_element()
            } else if self.wrap {
                self.wrapped_body(&text, &toks, mask.as_deref(), fg, changed_bg, cell_w)
            } else {
                let spans: Vec<AnyElement> = pieces(&text, &toks, mask.as_deref(), fg)
                    .into_iter()
                    .map(|piece| {
                        let mut span = div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(rgb(piece.color));
                        if piece.changed {
                            span = span.bg(rgb(changed_bg));
                        }
                        span.child(SharedString::from(piece.text))
                            .into_any_element()
                    })
                    .collect();
                // 行太长：整段文字按横向偏移左移，行号列不动，两栏一起移。
                let shift = self.x_shift;
                let mut inner = div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .whitespace_nowrap()
                    .children(spans);
                if shift > 0.0 {
                    inner = inner.ml(px(-shift));
                }
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(inner)
                    .into_any_element()
            };

            let mut cell = div()
                .w(px(cell_w))
                .flex_shrink_0()
                .flex()
                .min_w_0()
                .items_center()
                .gap_2()
                .py_0p5()
                .pl_1()
                .pr_2()
                .font_family("Consolas")
                .text_size(px(self.font_px))
                .when(self.wrap, |style| style.items_start())
                .when(is_editing, |style| style.bg(rgb(0x1c2b3f)))
                .when(header, |style| {
                    style
                        .font_weight(Weight::SEMIBOLD)
                        .border_b_1()
                        .border_color(rgb(BORDER))
                });
            // 顺序固定、两栏一样：书签点 → 行号 → 正文。同步箭头已经在中间那道缝里，
            // 不再占行首，正文因此多出 26 px。
            // 书签标记（O7）：挂在行号左边，宽度固定，有没有都占位，
            // 免得左右两栏因为一行有无书签就错开。
            let booked = self.selected.as_ref().is_some_and(|rel| {
                let file = self.mark_file(side, rel);
                self.bookmarks
                    .iter()
                    .any(|mark| mark.side == side && mark.line == no && mark.in_file(rel, &file))
            });
            cell = cell.child(
                div()
                    .w(px(12.0))
                    .flex_shrink_0()
                    .text_size(px((self.font_px - 2.0).max(8.0)))
                    .text_color(rgb(ACCENT))
                    .child(if booked {
                        SharedString::from("●")
                    } else {
                        SharedString::default()
                    }),
            );
            if numbers {
                cell = cell.child(
                    div()
                        .w(px(48.0))
                        .flex_shrink_0()
                        .text_right()
                        .text_size(px((self.font_px - 2.0).max(8.0)))
                        .text_color(rgb(if override_for(side, no).is_some() {
                            0xe0b050
                        } else {
                            DIM
                        }))
                        .child(SharedString::from(no.to_string())),
                );
            }
            cell = cell.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .overflow_hidden()
                    .child(body),
            );
            if let Some(bg) = bg {
                cell = cell.bg(rgb(bg));
            }
            cell.into_any_element()
        };

        let id = format!("line-{pos}");

        // 中缝（UX-51）：两栏之间这条竖带就是同步箭头的家。段首那一行放「写过去」的箭头
        // （段首在左栏就 `→`，在右栏就 `←`）；只有一侧有内容的行再多放一枚「删掉那行」的
        // 箭头（指向有内容的一侧）。删行那枚用红底，和「写过去」一眼分得开。
        let mut gutter = div()
            .w(px(GUT_W))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .items_center()
            .gap(px(CHIP_GAP))
            .bg(rgb(0x161b23))
            .border_l_1()
            .border_r_1()
            .border_color(rgb(BORDER));
        for (_, to) in &chips {
            gutter = gutter.child(chip_box(
                match to {
                    Side::Right => "→",
                    Side::Left => "←",
                },
                false,
            ));
        }
        // 选了行的时候中缝只服务选区：段首箭头和删行那两枚都先让位，
        // 屏幕上只留选区那一对「往哪边写」（UX-50）。清掉选区（Esc）它们就回来。
        if self.sel.is_none()
            && let Some((_, held)) = one_sided
        {
            gutter = gutter.child(chip_box(
                match held {
                    Side::Left => "←",
                    Side::Right => "→",
                },
                true,
            ));
        }
        let mut row = div()
            .id(SharedString::from(id))
            .relative()
            .flex()
            .w(px(half_w * 2.0 + 1.0))
            .items_center()
            .when(self.wrap, |style| style.items_start())
            .child(cell(Side::Left, left, left_bg, left_fg, left_changed))
            .child(gutter)
            .child(cell(Side::Right, right, right_bg, right_fg, right_changed));
        // 当前定位到的那一行：最左挂一条强调色竖线，跳转到哪儿一眼就看见。
        if pos == self.line_focus {
            row = row.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(2.0))
                    .bg(rgb(ACCENT)),
            );
        }
        // 选区（UX-07）：选中的行在定位线右边再挂一条浅蓝，扫一眼就知道选到哪。
        if in_sel {
            row = row.child(
                div()
                    .absolute()
                    .left(px(2.0))
                    .top_0()
                    .bottom_0()
                    .w(px(3.0))
                    .bg(rgb(0x8ab4ff)),
            );
        }
        // 查找命中的行：紧挨着蓝线再挂一条黄线（r47；r49 起命中按文件行记，
        // 折叠段里展开出来的行也照样亮）。
        let hit = self.find_open
            && [left_ix, right_ix]
                .into_iter()
                .flatten()
                .any(|ix| self.find_hits.binary_search(&ix).is_ok());
        if hit {
            row = row.child(
                div()
                    .absolute()
                    // 选了行时让开那条浅蓝，两条竖线不叠在一起。
                    .left(px(if in_sel { 5.0 } else { 2.0 }))
                    .top_0()
                    .bottom_0()
                    .w(px(2.0))
                    .bg(rgb(0xc9a227)),
            );
        }
        // 选区行动条（UX-23）：贴着选区首行浮着，不占列表一行高度；只画在
        // 头一行，滚动、换选区时它跟着那一行走。
        // UX-50：锚在选区**左边**（行首留白边上），选完眼睛就在行首，不用横跨
        // 整行跑到右边去够；这里同时把段首箭头藏掉，屏幕上只有这一对箭头。
        if self.sel.is_some_and(|(a, b)| pos == a.min(b)) {
            let pill = |label: &'static str, side: Side, cx: &mut Context<Self>| {
                arrow_btn(false)
                    .id(SharedString::from(format!("sel-row-sync-{label}")))
                    .tooltip({
                        let tip = self.tip(
                            match side {
                                Side::Left => trs("把这个选区写到左侧"),
                                Side::Right => trs("把这个选区写到右侧"),
                            },
                            match side {
                                Side::Left => "adopt_left",
                                Side::Right => "adopt_right",
                            },
                        );
                        move |_window, cx| {
                            cx.new(|_| Hint {
                                text: tip.clone().into(),
                            })
                            .into()
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.apply_selection(side, cx);
                        }),
                    )
                    .child(label)
                    .into_any_element()
            };
            // 选区浮动条（UX-23 / UX-51）：也跟着箭头搬到中缝里、贴在中缝正中，
            // 和段首箭头同一个「操作区」，眼睛只在一个地方找「往哪边写」。
            row = row.child(
                div()
                    .absolute()
                    .left(px(cell_w))
                    .w(px(GUT_W))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(CHIP_GAP))
                    .child(pill(trs("→"), Side::Right, cx))
                    .child(pill(trs("←"), Side::Left, cx)),
            );
        }
        row.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                let x = f32::from(event.position.x);
                let viewport_w = f32::from(window.viewport_size().width);
                // 中缝判定：坐标交给和渲染同一个 `DiffGeom`（含 320 / 240 两个下限），
                // 窄窗口下才不算歪。落在缝里就只认箭头，不再「顺便选中这一行」——
                // 中缝是按钮区，不是文本区。
                let geom = DiffGeom::new(viewport_w);
                let n_slots = chips.len() + one_sided.is_some() as usize;
                let slot_hit = geom.slot(x, n_slots);
                if let Some(slot) = slot_hit {
                    debug_event(&format!(
                        "gutter-hit pos={pos} x={x} n={n_slots} slot={slot}"
                    ));
                    // 选了行时中缝归选区那一对药丸管，不再响应段首 / 删行（它们也已经藏起来了）。
                    if this.sel.is_some() {
                        return;
                    }
                    if slot < chips.len() {
                        if let Some((ix, to)) = chips.get(slot).copied() {
                            this.write_hunk(ix, to, cx);
                        }
                    } else if let Some((ix, held)) = one_sided {
                        this.delete_run(ix, held, cx);
                    }
                    return;
                }
                // 左右栏的分界按渲染宽度算（`cell_w` + 中缝），不是窗口对半：
                // 中缝有 52 px，按对半算会把左栏右侧那截当成右栏。
                let Some(side) = pane_side(x, viewport_w) else {
                    return;
                };
                // Shift+点：从当前行（或已有选区的起点）拉到这一行（UX-07）。
                if event.modifiers.shift {
                    let anchor = this.sel.map(|(a, _)| a).unwrap_or(this.line_focus);
                    this.sel = Some((anchor, pos));
                    this.line_focus = pos;
                    this.selected_side = Some(side);
                    this.focus_side = Some(side);
                    let note = this.selection_note();
                    this.status = note.into();
                    cx.notify();
                    return;
                }
                match if side == Side::Left {
                    left_ix
                } else {
                    right_ix
                } {
                    Some(ix) => this.file_click(ix, pos, side, cx),
                    // 对面多出来的行：这一侧没有内容，只记位置，不进去编辑。
                    None => {
                        this.line_focus = pos;
                        this.selected_side = Some(side);
                        this.status = tr("这一侧没有对应的行").into();
                        cx.notify();
                    }
                }
                // 按下时先记锚点（UX-21）：按住往别的行移，下面 `on_mouse_move`
                // 靠它把选区拉过去。放在点击处理之后，单击本身仍按「换当前行」走。
                this.sel_drag = Some(this.sel.map(|(a, _)| a).unwrap_or(this.line_focus));
            }),
        )
        // 拖选（UX-21）：按住左键划过的行整段选上。行自己收不到别的行的
        // `on_mouse_down`，只能靠每行的 `on_mouse_move` 接力，划出列表边界就不再拉。
        .on_mouse_move(
            cx.listener(move |this, event: &gpui::MouseMoveEvent, window, cx| {
                if this.sel_drag.is_none() {
                    return;
                }
                let x = f32::from(event.position.x);
                let Some(side) = pane_side(x, f32::from(window.viewport_size().width)) else {
                    return;
                };
                let ix = if side == Side::Left {
                    left_ix
                } else {
                    right_ix
                };
                match ix {
                    Some(ix) => this.file_click(ix, pos, side, cx),
                    // 划到对面多出来的空行：从锚点拉到这儿，同样算一段选区。
                    None => {
                        let anchor = this.sel_drag.unwrap_or(pos);
                        this.sel = Some((anchor, pos));
                        this.line_focus = pos;
                        this.selected_side = Some(side);
                        this.focus_side = Some(side);
                        let note = this.selection_note();
                        this.status = note.into();
                        cx.notify();
                    }
                }
            }),
        )
        // 松手清锚点，否则下一次单击会被当成「从上次那儿拖过来」。
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _event: &gpui::MouseUpEvent, _window, cx| {
                if this.sel_drag.take().is_some() {
                    let note = this.selection_note();
                    this.status = note.into();
                    cx.notify();
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                let x = f32::from(event.position.x);
                let y = f32::from(event.position.y);
                let Some(side) = pane_side(x, f32::from(window.viewport_size().width)) else {
                    return;
                };
                match if side == Side::Left {
                    left_ix
                } else {
                    right_ix
                } {
                    Some(ix) => this.open_line_menu(ix, side, x, y, cx),
                    None => {
                        this.line_focus = pos;
                        this.status = tr("这一侧没有对应的行，换一侧再右键").into();
                        cx.notify();
                    }
                }
            }),
        )
        .into_any_element()
    }
}

// ====================================================================
// ==== 11.5 表格真网格（R3）====
// ====================================================================
impl Fcmp {
    /// 网格当前列宽：拖过就用拖出来的，没拖过按内容估。
    fn grid_cols_now(&self) -> Vec<f32> {
        match self.file.as_ref() {
            Some(FileView::Grid(data)) => {
                if self.grid_cols.len() == data.grid.columns {
                    self.grid_cols.clone()
                } else {
                    grid_widths(&data.grid)
                }
            }
            _ => Vec::new(),
        }
    }

    /// 行号列宽：关掉行号也留 12 px，免得左右两侧的列错位。
    fn grid_gutter(&self) -> f32 {
        if self.show_numbers { GRID_GUTTER } else { 12.0 }
    }

    /// 网格的横向极限：列总宽超出半栏多少（0 表示不用横滚）。
    fn grid_max_x(&self, cols: &[f32], half_w: f32) -> f32 {
        let total: f32 = cols.iter().sum();
        (total - (half_w - self.grid_gutter()).max(40.0)).max(0.0)
    }

    /// 视口里露出来的列区间（1 基、闭区间）：工具栏写「第 a–b 栏 / 共 N 栏」（BUG-21）。
    fn grid_visible_range(&self, cols: &[f32], half_w: f32) -> (usize, usize) {
        if cols.is_empty() {
            return (1, 1);
        }
        let view_l = self.grid_x;
        let view_r = self.grid_x + (half_w - self.grid_gutter()).max(40.0);
        let mut start = 0.0;
        let mut first = None;
        let mut last = 1;
        for (ix, w) in cols.iter().enumerate() {
            let end = start + *w;
            if end > view_l && start < view_r {
                first.get_or_insert(ix + 1);
                last = ix + 1;
            }
            start = end;
        }
        (first.unwrap_or(1), last.max(first.unwrap_or(1)))
    }

    /// 画一侧的格子（表头也行）：行号列 + 一排定宽格子，整体按 `grid_x` 左移。
    #[allow(clippy::too_many_arguments)]
    fn grid_side(
        &self,
        pos: usize,
        row: Option<&fc_core::table::GridRow>,
        side: Side,
        cols: &[f32],
        half_w: f32,
        grid_x: f32,
        header: Option<&fc_core::table::Grid>,
    ) -> AnyElement {
        let gutter = self.grid_gutter();
        let mut cells = div().h_full().flex().items_center().flex_shrink_0();
        for (col, width) in cols.iter().enumerate() {
            let text = match header {
                Some(grid) => grid.header.get(col).cloned().unwrap_or_default(),
                None => match (side, row) {
                    (Side::Left, Some(row)) => row.left.get(col).cloned().unwrap_or_default(),
                    (Side::Right, Some(row)) => row.right.get(col).cloned().unwrap_or_default(),
                    _ => String::new(),
                },
            };
            let renamed = header.is_some_and(|grid| grid.header_diff.contains(&col));
            let differs = row.is_some_and(|row| row.diff_cols.contains(&col));
            // 这一侧整行都没有内容（对面多出来的行）：压一层淡底，一眼看出「这行只在一侧」。
            let orphan = row.is_some_and(|row| match row.kind {
                fc_core::table::RowKind::LeftOnly => side == Side::Left,
                fc_core::table::RowKind::RightOnly => side == Side::Right,
                _ => false,
            });
            let picked = row.is_some()
                && self.grid_sel.is_some_and(|sel| {
                    let (r0, r1) = (sel.0.0.min(sel.1.0), sel.0.0.max(sel.1.0));
                    let (c0, c1) = (sel.0.1.min(sel.1.1), sel.0.1.max(sel.1.1));
                    pos >= r0 && pos <= r1 && col >= c0 && col <= c1
                });
            let cursor = row.is_some() && self.grid_cursor == (pos, col);
            // 选区与当前格只描边不填底：填了就把「这一格是差异」的红绿盖掉了。
            let (bg, fg) = if renamed {
                (Some(0x5a3a12u32), 0xf0c060u32)
            } else if differs {
                (
                    Some(if side == Side::Left {
                        0x4a2630
                    } else {
                        0x1f3d2a
                    }),
                    if side == Side::Left {
                        0xffb3b3
                    } else {
                        0xb4e3b4
                    },
                )
            } else if orphan {
                (
                    Some(if side == Side::Left {
                        0x2a2026
                    } else {
                        0x1c2a22
                    }),
                    FG,
                )
            } else if header.is_some() {
                (Some(0x232c39), 0xffffff)
            } else {
                (None, FG)
            };
            let mut cell = div()
                .w(px(*width))
                .h_full()
                .flex_shrink_0()
                .px_1()
                .flex()
                .items_center()
                .overflow_hidden()
                .text_sm()
                .font_family("Consolas")
                .text_color(rgb(fg))
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(SharedString::from(text)),
                );
            if cursor {
                cell = cell.border_1().border_color(rgb(ACCENT));
            } else if picked {
                cell = cell.border_1().border_color(rgb(0x4f7fb8));
            } else {
                cell = cell.border_r_1().border_color(rgb(0x262d38));
            }
            if let Some(bg) = bg {
                cell = cell.bg(rgb(bg));
            }
            if header.is_some() {
                cell = cell.font_weight(Weight::SEMIBOLD);
            }
            cells = cells.child(cell);
        }
        let no = if header.is_some() {
            "#".to_string()
        } else {
            (pos + 1).to_string()
        };
        div()
            .w(px(half_w))
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .overflow_hidden()
            .child(
                div()
                    .w(px(gutter))
                    .flex_shrink_0()
                    .pr(px(4.0))
                    .text_right()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(no)),
            )
            .child(
                div().flex_1().min_w_0().h_full().overflow_hidden().child(
                    div()
                        .h_full()
                        .flex()
                        .items_center()
                        .ml(px(-grid_x))
                        .child(cells),
                ),
            )
            .into_any_element()
    }

    /// 表头（吸顶）：两侧列名 + 差异列标橙。列边界可拖宽（按下在边界 ±3 px）。
    fn grid_head(
        &self,
        data: &fileview::GridData,
        cols: &[f32],
        half_w: f32,
        grid_x: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let grid = &data.grid;
        let left = self.grid_side(0, None, Side::Left, cols, half_w, grid_x, Some(grid));
        let right = self.grid_side(0, None, Side::Right, cols, half_w, grid_x, Some(grid));
        let row = div()
            .id("grid-head")
            .w(px(half_w * 2.0 + 1.0))
            .h(px(24.0))
            .flex()
            .items_center()
            .bg(rgb(0x1b2028))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(left)
            .child(div().w(px(1.0)).h_full().bg(rgb(BORDER)))
            .child(right)
            .cursor_pointer();
        let row = row.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                let x = f32::from(event.position.x);
                let vw = f32::from(window.viewport_size().width);
                let half = vw / 2.0;
                let side = if x < half { Side::Left } else { Side::Right };
                let local = if x < half { x } else { x - half - 1.0 };
                let gutter = this.grid_gutter();
                let cols = this.grid_cols_now();
                if local < gutter {
                    return;
                }
                let Some((col, left_edge)) = grid_col_at(&cols, local - gutter + this.grid_x)
                else {
                    return;
                };
                // 落在列右边界 3 px 内（或左边界）= 起拖列宽；否则选整列。
                let width = cols[col];
                let offset = (local - gutter + this.grid_x) - left_edge;
                if offset > width - 3.0 {
                    this.grid_drag = Some((col, x, width));
                    this.status = trf(format!("拖列宽：第 {} 列", col + 1)).into();
                    cx.notify();
                } else if offset < 3.0 && col > 0 {
                    // 左边界就是前一列的右边界，拖它。
                    this.grid_drag = Some((col - 1, x, cols[col - 1]));
                    this.status = trf(format!("拖列宽：第 {} 列", col)).into();
                    cx.notify();
                } else {
                    this.selected_side = Some(side);
                    this.status = trf(format!("第 {} 列", col + 1)).into();
                    cx.notify();
                }
            }),
        );
        // 列宽拖动要跟手：按下后指针离开这 24 px 的表头也继续跟，所以用窗口级监听。
        let dragging = self.grid_drag;
        let holder = cx.entity();
        let tracker = gpui::canvas(
            move |_bounds, _window, _cx| {},
            move |_bounds, _state, window, _cx| {
                let Some((col, x0, w0)) = dragging else {
                    return;
                };
                let mover = holder.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, _phase, _window, cx| {
                    if !event.dragging() {
                        mover.update(cx, |this, cx| {
                            if this.grid_drag.take().is_some() {
                                cx.notify();
                            }
                        });
                        return;
                    }
                    let x = f32::from(event.position.x);
                    mover.update(cx, |this, cx| {
                        if this.grid_drag.is_none() {
                            return;
                        }
                        if this.grid_cols.is_empty() {
                            this.grid_cols = this.grid_cols_now();
                        }
                        if let Some(width) = this.grid_cols.get_mut(col) {
                            *width = (w0 + (x - x0)).clamp(40.0, 600.0);
                        }
                        cx.notify();
                    });
                });
                let upper = holder.clone();
                window.on_mouse_event(move |_event: &gpui::MouseUpEvent, _phase, _window, cx| {
                    upper.update(cx, |this, cx| {
                        if this.grid_drag.take().is_some() {
                            this.status =
                                tr("列宽已改 · 拖表头列边界再调，网格 / 文本视图共用").into();
                            // 拖完就记进标签页并落盘：以前只有状态行改字，切标签/重启列宽就没了（BUG-20）。
                            this.sync_tab();
                            this.persist();
                            cx.notify();
                        }
                    });
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        row.child(tracker).into_any_element()
    }

    /// 一行网格：左半 + 中线 + 右半，两半用同一套列宽。
    fn grid_row(
        &self,
        pos: usize,
        data: &fileview::GridData,
        cols: &[f32],
        half_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = data.grid.rows.get(pos);
        let grid_x = self.grid_x;
        let left = self.grid_side(pos, row, Side::Left, cols, half_w, grid_x, None);
        let right = self.grid_side(pos, row, Side::Right, cols, half_w, grid_x, None);
        let mut line = div()
            .id(SharedString::from(format!("grid-{pos}")))
            .relative()
            .w(px(half_w * 2.0 + 1.0))
            .h(px(GRID_ROW_H))
            .flex()
            .items_center()
            .child(left)
            .child(div().w(px(1.0)).h_full().bg(rgb(BORDER)))
            .child(right);
        if self.grid_cursor.0 == pos {
            line = line.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(2.0))
                    .bg(rgb(ACCENT)),
            );
        }
        line.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                let x = f32::from(event.position.x);
                let half = f32::from(window.viewport_size().width) / 2.0;
                let side = if x < half { Side::Left } else { Side::Right };
                let local = if x < half { x } else { x - half - 1.0 };
                let gutter = this.grid_gutter();
                let cols = this.grid_cols_now();
                let col = if local < gutter {
                    None
                } else {
                    grid_col_at(&cols, local - gutter + this.grid_x).map(|(col, _)| col)
                };
                // 双击一格＝改这一格（CSV / TSV 能写；别的格式在状态行说清原因）。
                if event.click_count >= 2 {
                    if let Some(col) = col {
                        this.open_cell_edit(pos, col, side, cx);
                    }
                    this.grid_cell_drag = false;
                    return;
                }
                this.grid_click(pos, col, side, event.modifiers.shift, cx);
                // 按下就开始框选：指针一动，终点按窗口级监听跟过去（单击不移动就只是一格）。
                this.grid_cell_drag = true;
            }),
        )
        .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _window, cx| {
            // Shift + 滚轮＝横向滚动（中轴不动，两边一起移）。
            if !event.modifiers.shift {
                return;
            }
            let dx = match event.delta {
                gpui::ScrollDelta::Lines(p) => p.x * 30.0,
                gpui::ScrollDelta::Pixels(p) => f32::from(p.x) + f32::from(p.y),
            };
            if dx.abs() < 0.5 {
                return;
            }
            let cols = this.grid_cols_now();
            let total: f32 = cols.iter().sum();
            this.grid_x = (this.grid_x - dx).clamp(0.0, total);
            cx.stop_propagation();
            cx.notify();
        }))
        .into_any_element()
    }

    /// 网格视图：表头钉住，行列表自己滚，底下一条横向滚动条。
    fn grid_view(
        &self,
        data: &fileview::GridData,
        half_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let grid = &data.grid;
        if grid.rows.is_empty() {
            return div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child(tr("两张表没有数据行"))
                .into_any_element();
        }
        let cols = self.grid_cols_now();
        let total: f32 = cols.iter().sum::<f32>().max(1.0);
        let max_x = self.grid_max_x(&cols, half_w);
        self.grid_max.set(max_x);
        let grid_x = self.grid_x.clamp(0.0, max_x);
        let head = self.grid_head(data, &cols, half_w, grid_x, cx);
        let detail = self.grid_detail(data);
        let tabs = self.sheet_tabs(cx);
        let count = grid.rows.len();
        let row_cols = cols.clone();
        let list = uniform_list(
            "grid",
            count,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let mut items = Vec::with_capacity(range.len());
                let Some(FileView::Grid(data)) = this.file.as_ref() else {
                    return items;
                };
                for pos in range {
                    items.push(this.grid_row(pos, data, &row_cols, half_w, cx));
                }
                items
            }),
        )
        .track_scroll(&self.grid_scroll)
        .flex_1()
        .min_h_0();
        // 横向滚动条：列总宽超出半栏才有。点一下按位置跳，Shift+滚轮也能滚。
        let mut body = div()
            .relative()
            .flex()
            .flex_col()
            .h_full()
            .w_full()
            .min_w_0();
        // 拖动框选要跟手：按下后跨行跨列都要收得到，用窗口级监听 + 列表区几何换算行列。
        let geom_pre = self.grid_geom.clone();
        let geom_paint = self.grid_geom.clone();
        let dragging = self.grid_cell_drag;
        let holder = cx.entity();
        let tracker = gpui::canvas(
            move |bounds, window, _cx| {
                let half = f32::from(window.viewport_size().width) / 2.0;
                geom_pre.set(Some((
                    f32::from(bounds.origin.x),
                    f32::from(bounds.origin.y),
                    half,
                )));
            },
            move |_bounds, _state, window, _cx| {
                if !dragging {
                    return;
                }
                let geom = geom_paint.clone();
                let mover = holder.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, _phase, _window, cx| {
                    if !event.dragging() {
                        mover.update(cx, |this, cx| {
                            if this.grid_cell_drag {
                                this.grid_cell_drag = false;
                                cx.notify();
                            }
                        });
                        return;
                    }
                    let Some((left, top, half)) = geom.get() else {
                        return;
                    };
                    let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
                    mover.update(cx, |this, cx| {
                        if this.grid_cell_drag {
                            this.grid_sel_to(x, y, left, top, half);
                            cx.notify();
                        }
                    });
                });
                let upper = holder.clone();
                window.on_mouse_event(move |_event: &gpui::MouseUpEvent, _phase, _window, cx| {
                    upper.update(cx, |this, cx| {
                        if this.grid_cell_drag {
                            this.grid_cell_drag = false;
                            cx.notify();
                        }
                    });
                });
            },
        )
        .absolute()
        .top(px(24.0))
        .left_0()
        .right_0()
        .bottom_0();
        body = body
            .child(tracker)
            .child(div().flex_shrink_0().child(head))
            .child(list)
            .child(detail);
        // 横滚条放在 grid 容器外面的一层：它自己收点击，不被上面那个 absolute
        // 几何监听层叠住（叠住就点不动，只能看见）。
        let find_bar = if self.find_open {
            self.find_bar(cx)
        } else {
            div().into_any_element()
        };
        let mut outer = div()
            .flex()
            .flex_col()
            .h_full()
            .w_full()
            .min_w_0()
            .child(find_bar);
        if let Some(tabs) = tabs {
            outer = outer.child(tabs);
        }
        let mut outer = outer.child(div().flex_1().min_h_0().child(body));
        if max_x > 0.0 {
            let track = half_w * 2.0 + 1.0;
            let visible = (track * (1.0 - max_x / total)).clamp(40.0, track);
            let at = (track - visible) * (grid_x / max_x);
            let bar = div()
                .id("grid-hbar")
                .w_full()
                .h(px(12.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .bg(rgb(0x1b2028))
                .border_t_1()
                .border_color(rgb(BORDER))
                .child(div().w(px(at)).h_full().flex_shrink_0())
                .child(
                    div()
                        .w(px(visible))
                        .h(px(6.0))
                        .flex_shrink_0()
                        .rounded_sm()
                        .bg(rgb(0x6b7f9c)),
                )
                .child(div().flex_1().h_full());
            outer = outer.child(bar);
        }
        outer.into_any_element()
    }

    /// 网格横滚（工具栏 ◀ ▶ ⟲ 与 Ctrl+←/→ 共用）：dx 传 -1e9 等于回最左。
    fn shift_grid_x(&mut self, dx: f32, cx: &mut Context<Self>) {
        let max = self.grid_max.get();
        self.grid_x = if dx <= -1.0e9 {
            0.0
        } else {
            (self.grid_x + dx).clamp(0.0, max)
        };
        self.status = trf(format!(
            "横滚 {:.0} / {:.0} px · 拖表头列边界调列宽",
            self.grid_x, max
        ))
        .into();
        cx.notify();
    }

    /// 网格里点一下：选一格；Shift 点把选区扩成矩形；点行号列＝选整行。
    fn grid_click(
        &mut self,
        pos: usize,
        col: Option<usize>,
        side: Side,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        let columns = self.grid_cols_now().len();
        let rows = match self.file.as_ref() {
            Some(FileView::Grid(data)) => data.grid.rows.len(),
            _ => 0,
        };
        if rows == 0 || columns == 0 {
            return;
        }
        self.selected_side = Some(side);
        let pos = pos.min(rows - 1);
        let Some(col) = col else {
            let col = self.grid_cursor.1.min(columns - 1);
            self.grid_cursor = (pos, col);
            self.grid_sel = Some(((pos, 0), (pos, columns - 1)));
            self.status = trf(format!("第 {} 行整行 · Ctrl+C 复制", pos + 1)).into();
            cx.notify();
            return;
        };
        let col = col.min(columns - 1);
        if extend && let Some(sel) = self.grid_sel {
            self.grid_sel = Some((sel.0, (pos, col)));
        } else {
            self.grid_sel = Some(((pos, col), (pos, col)));
            self.grid_cursor = (pos, col);
        }
        self.status = trf(format!("第 {} 行第 {} 列 · Ctrl+C 复制", pos + 1, col + 1)).into();
        cx.notify();
    }

    /// 网格方向键：移当前格（选区收到一格）。
    fn grid_move(&mut self, dr: isize, dc: isize, cx: &mut Context<Self>) {
        let (rows, columns) = match self.file.as_ref() {
            Some(FileView::Grid(data)) => (data.grid.rows.len(), data.grid.columns),
            _ => return,
        };
        if rows == 0 || columns == 0 {
            return;
        }
        let (r, c) = self.grid_cursor;
        let r = (r as isize + dr).clamp(0, rows as isize - 1) as usize;
        let c = (c as isize + dc).clamp(0, columns as isize - 1) as usize;
        self.grid_cursor = (r, c);
        self.grid_sel = Some(((r, c), (r, c)));
        self.grid_scroll.scroll_to_item(r, ScrollStrategy::Center);
        self.status = trf(format!("第 {} 行第 {} 列", r + 1, c + 1)).into();
        cx.notify();
    }

    /// 网格 F7 / Shift+F7：按「单元格」跳差异（BUG-22）。
    ///
    /// 旧版只看「这一行有没有差异」，同一行里改了 5 列也只当一处，跳过去光标还停在原位。
    /// 现在按阅读顺序走：先把当前行里没走过的差异列走完，再换行；往回走反过来。
    fn grid_next_diff(&mut self, forward: bool, cx: &mut Context<Self>) {
        let (rows, columns, row_diffs) = match self.file.as_ref() {
            Some(FileView::Grid(data)) => (
                data.grid.rows.len(),
                data.grid.columns,
                data.grid
                    .rows
                    .iter()
                    .map(|row| row.diff_cols.clone())
                    .collect::<Vec<_>>(),
            ),
            _ => return,
        };
        if rows == 0 || columns == 0 {
            return;
        }
        let (cursor_row, cursor_col) = self.grid_cursor;
        let (cursor_row, cursor_col) = (cursor_row.min(rows - 1), cursor_col.min(columns - 1));
        // 一行里挑一个差异列：往后取「比当前大的里最小的」，往前取「比当前小的里最大的」。
        let pick = |cols: &Vec<usize>, after: Option<usize>| -> Option<usize> {
            if forward {
                cols.iter()
                    .copied()
                    .filter(|c| after.is_none_or(|a| *c > a))
                    .min()
            } else {
                cols.iter()
                    .copied()
                    .filter(|c| after.is_none_or(|a| *c < a))
                    .max()
            }
        };
        let mut target: Option<(usize, usize)> = None;
        // 先在同一行里挪，再换行；整份表走到头就停（不绕回，和文本视图的 F7 一致）。
        let mut probe = cursor_row as isize;
        let mut first_round = true;
        while probe >= 0 && (probe as usize) < rows {
            let row_ix = probe as usize;
            let cols = &row_diffs[row_ix];
            let after = if first_round { Some(cursor_col) } else { None };
            if let Some(col) = pick(cols, after) {
                target = Some((row_ix, col));
                break;
            }
            // 这一行没有能走的差异列 → 换到下一行 / 上一行继续找。
            probe += if forward { 1 } else { -1 };
            first_round = false;
        }
        let Some((row, col)) = target else {
            self.status = if forward {
                tr("下面没有差异格子了").into()
            } else {
                tr("上面没有差异格子了").into()
            };
            return cx.notify();
        };
        self.grid_cursor = (row, col);
        self.grid_sel = Some(((row, col), (row, col)));
        self.grid_scroll.scroll_to_item(row, ScrollStrategy::Center);
        self.status = trf(format!("跳到第 {} 行第 {} 列差异", row + 1, col + 1)).into();
        cx.notify();
    }

    /// 拖动框选：把指针位置换成行列，选区终点跟着走（起点是按下那一格）。
    fn grid_sel_to(&mut self, x: f32, y: f32, left: f32, top: f32, half: f32) {
        let (rows, columns) = match self.file.as_ref() {
            Some(FileView::Grid(data)) => (data.grid.rows.len(), data.grid.columns),
            _ => return,
        };
        if rows == 0 || columns == 0 {
            return;
        }
        let row = ((y - top) / GRID_ROW_H).floor().max(0.0) as usize;
        let row = row.min(rows - 1);
        let on_left = x < left + half;
        let local = if on_left {
            x - left
        } else {
            x - left - half - 1.0
        };
        let gutter = self.grid_gutter();
        let cols = self.grid_cols_now();
        let col = if local < gutter {
            0
        } else {
            grid_col_at(&cols, local - gutter + self.grid_x)
                .map(|(col, _)| col)
                .unwrap_or(columns - 1)
        };
        self.selected_side = Some(if on_left { Side::Left } else { Side::Right });
        self.grid_cursor = (row, col);
        let start = self.grid_sel.map(|sel| sel.0).unwrap_or((row, col));
        self.grid_sel = Some((start, (row, col)));
        let (r0, r1) = (start.0.min(row), start.0.max(row));
        let (c0, c1) = (start.1.min(col), start.1.max(col));
        self.status = trf(format!(
            "选区 {} 行 × {} 列 · Ctrl+C 复制成 TSV",
            r1 - r0 + 1,
            c1 - c0 + 1
        ))
        .into();
    }

    /// 网格 Ctrl+C：把选区按制表符分隔复制成 TSV（粘进 Excel 就是一张表）。
    fn grid_copy(&mut self, cx: &mut Context<Self>) {
        let side = self.selected_side.unwrap_or(Side::Left);
        let text = {
            let Some(FileView::Grid(data)) = self.file.as_ref() else {
                return;
            };
            let ((r0, c0), (r1, c1)) = self
                .grid_sel
                .unwrap_or((self.grid_cursor, self.grid_cursor));
            let (r0, r1) = (r0.min(r1), r0.max(r1));
            let (c0, c1) = (c0.min(c1), c0.max(c1));
            if r0 > r1 || c0 > c1 {
                return;
            }
            let mut out = String::new();
            for r in r0..=r1 {
                let Some(row) = data.grid.rows.get(r) else {
                    continue;
                };
                let cells = if side == Side::Left {
                    &row.left
                } else {
                    &row.right
                };
                let line: Vec<&str> = (c0..=c1)
                    .map(|c| cells.get(c).map(String::as_str).unwrap_or(""))
                    .collect();
                out.push_str(&line.join("\t"));
                out.push('\n');
            }
            (r0, c0, r1, c1, out)
        };
        let (r0, c0, r1, c1, text) = text;
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.status = trf(format!(
            "已复制 {} 行 × {} 列（{} 侧，制表符分隔）",
            r1 - r0 + 1,
            c1 - c0 + 1,
            if side == Side::Left {
                tr("左")
            } else {
                tr("右")
            }
        ))
        .into();
        cx.notify();
    }

    /// 网格 / 文本表格视图互换（Ctrl+G）：重新建一次视图。
    fn toggle_grid(&mut self, cx: &mut Context<Self>) {
        if !self.table_mode || !self.current_is_table() {
            self.status = tr("这不是表格（CSV / TSV / xlsx），没有网格视图").into();
            return cx.notify();
        }
        self.grid_text = !self.grid_text;
        // 命中是按上一种视图算的（行 vs 单元格），换视图后作废，下次 Enter 重算。
        self.find_hits.clear();
        self.grid_hits.clear();
        self.find_at = 0;
        self.grid_find_at = 0;
        self.find_stale = self.find_open;
        self.status = if self.grid_text {
            tr("表格：文本视图（可编辑、可写回）· Ctrl+G 回网格")
        } else {
            tr("表格：网格视图（列宽可拖、可框选复制）· Ctrl+G 回文本")
        }
        .into();
        self.reload_file_view(cx);
    }

    /// 结构视图「只看差异」（Ctrl+D，`FMT-06`）：筛掉的只是行，差异数仍按全量算。
    fn toggle_struct_only_diff(&mut self, cx: &mut Context<Self>) {
        if self.structural_kind().is_none() {
            self.status =
                tr("只看差异只对 JSON / HTML / Word 结构视图有用（先双击打开这类文件）").into();
            return cx.notify();
        }
        self.struct_filter.only_diff = !self.struct_filter.only_diff;
        let label = self.struct_filter.label();
        self.status = trf(format!(
            "结构视图：{label} · Ctrl+D 切回全部 · Ctrl+E 折叠层"
        ))
        .into();
        self.reload_file_view(cx);
    }

    /// 结构视图按层折叠（Ctrl+E）：全部 → 第 1 层 → 第 2 层 → 第 3 层 → 全部。
    fn cycle_struct_depth(&mut self, cx: &mut Context<Self>) {
        if self.structural_kind().is_none() {
            self.status =
                tr("折叠只对 JSON / HTML / Word 结构视图有用（先双击打开这类文件）").into();
            return cx.notify();
        }
        self.struct_filter.max_depth = match self.struct_filter.max_depth {
            None => Some(1),
            Some(depth) if depth < 3 => Some(depth + 1),
            Some(_) => None,
        };
        let label = self.struct_filter.label();
        self.status = trf(format!(
            "结构视图：{label} · Ctrl+E 继续循环 · Ctrl+D 只看差异"
        ))
        .into();
        self.reload_file_view(cx);
    }

    /// 当前这一对文件的扩展名（小写、不带点）。两侧名字不同时以左侧为准，
    /// 左侧没有扩展名（或这一侧缺文件）时用右侧的（UX-56）。
    fn pair_ext(&self) -> Option<String> {
        let ext_of = |path: &str| {
            Path::new(path)
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.to_ascii_lowercase())
                .filter(|ext| !ext.is_empty())
        };
        let first = if self.pair {
            self.left_path.clone()
        } else {
            self.selected.clone().unwrap_or_default()
        };
        let second = if self.pair {
            self.right_path.clone()
        } else {
            String::new()
        };
        [first, second]
            .iter()
            .filter(|path| !path.is_empty())
            .find_map(|path| ext_of(path))
    }

    /// 这一对文件按哪一档比（UX-56）：用户给这个扩展名改过默认就听用户的，
    /// 没改过就按扩展名自动分派（`Auto`）。
    fn pair_rule(&self) -> fileview::Rule {
        self.pair_ext()
            .and_then(|ext| self.saved.file_rule(&ext).map(fileview::Rule::from_key))
            .unwrap_or(fileview::Rule::Auto)
    }

    /// 表格设置，不看当前这一对是不是表格：用户点名「按表格比」时也要一份。
    fn table_mode_any(&self) -> fileview::TableMode {
        fileview::TableMode {
            key: self.table_key,
            tolerance: self.table_tolerance,
            sheet: self.sheet_index,
            map: parse_table_map(&self.table_map_text),
            hidden: parse_table_hidden(&self.table_hidden_text),
            precision: parse_table_precision(&self.table_prec_text),
        }
    }

    /// 工具栏里换比较方式（UX-56）：改的是**这个扩展名的默认**，写进 `session.json`，
    /// 然后就地重读这一对 —— 不用关掉再打开。
    fn set_pair_rule(&mut self, rule: fileview::Rule, cx: &mut Context<Self>) {
        let Some(ext) = self.pair_ext() else {
            self.file_rule_menu = None;
            self.status = tr("这一对文件没有扩展名，比较方式只能按格式自动挑").into();
            return cx.notify();
        };
        self.saved.set_file_rule(&ext, rule.key());
        self.persist();
        self.file_rule_menu = None;
        self.status = trf(format!(
            "{} 按「{}」比较 —— {}",
            ext,
            rule.label(),
            rule.hint()
        ))
        .into();
        self.reload_file_view(cx);
    }

    /// 按当前路径把文件视图重读一遍（切网格 / 文本时用）。
    fn reload_file_view(&mut self, cx: &mut Context<Self>) {
        if self.pair {
            let (left, right) = (self.left_path.clone(), self.right_path.clone());
            if !left.is_empty() && !right.is_empty() {
                return self.open_files(PathBuf::from(left), PathBuf::from(right), cx);
            }
            return cx.notify();
        }
        let Some(rel) = self.selected.clone() else {
            return cx.notify();
        };
        if let Some(index) = self.rows.iter().position(|row| row.rel == rel) {
            return self.open_diff(index, cx);
        }
        cx.notify();
    }
}

/// 网格的默认列宽：按表头 + 前 300 行的最长文字估（汉字按两个字符宽算），
/// 夹在 56–320 px——30 列的表也能一眼看出哪列是哪列，不用先拖。
fn grid_widths(grid: &fc_core::table::Grid) -> Vec<f32> {
    let measure = |text: &str| -> f32 {
        let units: f32 = text
            .chars()
            .map(|ch| if (ch as u32) > 0x2e80 { 2.0 } else { 1.0 })
            .sum();
        units * 7.2 + 18.0
    };
    let mut widths = Vec::with_capacity(grid.columns);
    for col in 0..grid.columns {
        let mut width = measure(grid.header.get(col).map(String::as_str).unwrap_or(""));
        for row in grid.rows.iter().take(300) {
            let left = row.left.get(col).map(String::as_str).unwrap_or("");
            let right = row.right.get(col).map(String::as_str).unwrap_or("");
            width = width.max(measure(left)).max(measure(right));
        }
        widths.push(width.clamp(56.0, 320.0));
    }
    widths
}

/// 网格列宽要不要沿用：这套宽度属于当前这份文件（列数也对得上）才沿用，
/// 换了文件就按新内容重量。切标签回来、重启恢复、改规则重算都走这里。
fn keep_grid_cols(cols: &[f32], cols_rel: &str, selected: Option<&str>, fresh: &[f32]) -> bool {
    !cols.is_empty()
        && cols.len() == fresh.len()
        && matches!(selected, Some(rel) if rel == cols_rel)
}

/// 网格里的一格：列号 + 该列左边界（px，已含横向偏移）。
fn grid_col_at(cols: &[f32], x: f32) -> Option<(usize, f32)> {
    if x < 0.0 {
        return None;
    }
    let mut left = 0.0;
    for (ix, width) in cols.iter().enumerate() {
        if x < left + width {
            return Some((ix, left));
        }
        left += width;
    }
    None
}

/// 把用户手写的列映射解析成 `(左列, 右列)`（0 起）—— 语法归 `fc-core`，
/// 界面只管把原文传下去（`1:3, 3:1`，1 起，逗号 / 空格分隔）。
fn parse_table_map(text: &str) -> Vec<(usize, usize)> {
    fc_core::table::parse_column_map(text)
}

/// 忽略列原文（`3,5`，网格列号 1 起）→ 网格列号（0 起）。认不出的数字直接跳过。
fn parse_table_hidden(text: &str) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    for part in text.split([',', '，', ' ', '\t']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Ok(col) = part.parse::<usize>()
            && col >= 1
            && !out.contains(&(col - 1))
        {
            out.push(col - 1);
        }
    }
    out.sort_unstable();
    out
}

/// 显示精度原文 → 小数位；空或 0 当作不看精度。
fn parse_table_precision(text: &str) -> Option<u32> {
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|places| (1..=9).contains(places))
}

/// 导出报告的来源：两个目录（含归档）或一对文件。
enum ExportSource {
    Dir { left: PathBuf, right: PathBuf },
    Pair { left: PathBuf, right: PathBuf },
}

/// 一次导出要带进后台线程的全部东西。
struct ExportJob {
    source: ExportSource,
    opts: fc_core::DiffOptions,
    context: usize,
}

enum ReportError {
    Canceled,
    Failed(String),
}

/// 报告格式按保存时的扩展名定，认不出就当 HTML。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReportFormat {
    Html,
    Csv,
    Json,
}

impl ReportFormat {
    fn of_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase())
            .as_deref()
        {
            Some("csv") => ReportFormat::Csv,
            Some("json") => ReportFormat::Json,
            _ => ReportFormat::Html,
        }
    }
}

fn build_report(
    job: &ExportJob,
    path: &Path,
    cancel: &AtomicBool,
) -> std::result::Result<String, ReportError> {
    let format = ReportFormat::of_path(path);
    let canceled = || cancel.load(std::sync::atomic::Ordering::Relaxed);
    match &job.source {
        ExportSource::Dir { left, right } => {
            let report = fc_core::compare_dirs(left, right, &fc_core::DirOptions::smart())
                .map_err(|err| ReportError::Failed(err.to_string()))?;
            if canceled() {
                return Err(ReportError::Canceled);
            }
            match format {
                ReportFormat::Csv => Ok(fc_core::report::dir_csv(&report)),
                ReportFormat::Json => fc_core::report::dir_json(&report)
                    .map_err(|err| ReportError::Failed(err.to_string())),
                ReportFormat::Html => Ok(fc_core::report::dir_html(&report)),
            }
        }
        ExportSource::Pair { left, right } => {
            let (Ok(left_file), Ok(right_file)) = (
                fc_core::TextFile::open(left),
                fc_core::TextFile::open(right),
            ) else {
                return Err(ReportError::Failed(
                    tr("这一对里有一边不是文本文件，报告只能导文本比较与目录比较").to_string(),
                ));
            };
            let diff = fc_core::diff::diff_files(&left_file, &right_file, &job.opts);
            if canceled() {
                return Err(ReportError::Canceled);
            }
            let mut left_lines = left_file;
            let mut right_lines = right_file;
            let (left_label, right_label) =
                (left.display().to_string(), right.display().to_string());
            match format {
                ReportFormat::Csv => {
                    fc_core::report::diff_csv(&mut left_lines, &mut right_lines, &diff)
                        .map_err(report_failed)
                }
                ReportFormat::Html => fc_core::report::diff_html(
                    &left_label,
                    &right_label,
                    &mut left_lines,
                    &mut right_lines,
                    &diff,
                    job.context.max(1),
                )
                .map_err(report_failed),
                // 行级差异没有 JSON 口径：和命令行一样，JSON 只覆盖目录报告。
                ReportFormat::Json => Err(ReportError::Failed(
                    tr("文件比较的报告只有 HTML / CSV，JSON 用于目录报告").to_string(),
                )),
            }
        }
    }
}

fn report_failed(err: fc_core::Error) -> ReportError {
    ReportError::Failed(err.to_string())
}

/// 网格列号 → Excel 式列字母（0 → A，26 → AA）。明细栏和改写弹窗都用它指认格子。
fn table_col_letter(col: usize) -> String {
    let mut n = col + 1;
    let mut out = String::new();
    while n > 0 {
        let rem = (n - 1) % 26;
        out.insert(0, (b'A' + rem as u8) as char);
        n = (n - 1) / 26;
    }
    out
}

/// 网格的行号列 / 书签列宽：左右都留，缺了会让两侧的列错开。
const GRID_GUTTER: f32 = 52.0;
/// 网格行高（px）：拖动框选按它把指针 y 换成行号。
const GRID_ROW_H: f32 = 22.0;

impl Render for Fcmp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::env::temp_dir().join("fcmp-icons.flag").exists() {
            return icon_grid();
        }
        // 浮层菜单要按窗口大小决定往哪边翻（UX-25），先把逻辑尺寸记下来。
        let viewport = {
            let size = window.viewport_size();
            (f32::from(size.width), f32::from(size.height))
        };
        // 「跟随系统」：每帧按窗口外观校准一次。系统在设置里换主题，这边下一次重画就跟上；
        // 选的是明色 / 暗色时不动（那是用户的显式选择）。
        if self.theme_setting() == "system" {
            let light = !matches!(
                window.appearance(),
                gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
            );
            if theme::is_light() != light {
                theme::set_light(light);
            }
        }
        // kit 组件（下拉浮层等）只按它自己的明暗主题上色，跟随当前实际配色切到对应档位。
        let kit_dark = !theme::is_light();
        if gpui_kit::component::Theme::global(cx).is_dark() != kit_dark {
            gpui_kit::component::Theme::change(
                if kit_dark {
                    gpui_kit::component::ThemeMode::Dark
                } else {
                    gpui_kit::component::ThemeMode::Light
                },
                Some(window),
                cx,
            );
        }
        // `FCMP_DEBUG_PICK=dir|archive`：进界面自动开一次选择对话框，用来脚本化验收
        // 「点取消不退出」（往对话框发 IDCANCEL 即可，见 docs/GPUI-界面.md）。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_PICK") {
            static PICKED: AtomicBool = AtomicBool::new(false);
            if !PICKED.swap(true, Ordering::SeqCst) {
                match spec.as_str() {
                    "dir" => {
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(700))
                                .await;
                            this.update(cx, |this, cx| this.pick_dir(Side::Left, cx))
                                .ok();
                        })
                        .detach();
                    }
                    "archive" => {
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(700))
                                .await;
                            this.update(cx, |this, cx| this.pick_archive(Side::Right, cx))
                                .ok();
                        })
                        .detach();
                    }
                    _ => {}
                }
            }
        }
        // `FCMP_DEBUG_SETTINGS=general|shortcuts|about`：进界面就把设置窗拉起来
        // （设置是独立窗口，截图 / 验收脚本按标题「FastCompare · 设置」找它）。
        // 后面可以接 `@毫秒` 延后开：验「检查更新已经有结论」这类要等后台结果的页面。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_SETTINGS") {
            static OPENED: AtomicBool = AtomicBool::new(false);
            if !OPENED.swap(true, Ordering::SeqCst) {
                let (tab, delay) = match spec.split_once('@') {
                    Some((tab, ms)) => (tab.to_string(), ms.parse::<u64>().unwrap_or(0)),
                    None => (spec.clone(), 0),
                };
                self.settings_tab = match tab.as_str() {
                    "shortcuts" => settings::SettingsTab::Shortcuts,
                    "about" => settings::SettingsTab::About,
                    _ => settings::SettingsTab::General,
                };
                if delay == 0 {
                    self.open_settings(cx);
                } else {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(delay))
                            .await;
                        let _ = this.update(cx, |this, cx| this.open_settings(cx));
                    })
                    .detach();
                }
            }
        }
        // `FCMP_DEBUG_UPDATE=available|downloading|uptodate`：把更新状态摆成指定样子，
        // 给「标题栏 ⚙ 有新版本圆点」「关于页下载进度条」这类截图验收用（不联网、不真下载）。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_UPDATE") {
            static DONE: AtomicBool = AtomicBool::new(false);
            if !DONE.swap(true, Ordering::SeqCst) {
                match spec.as_str() {
                    "available" => {
                        self.update.status = update::Status::Available("0.1.14".to_string());
                    }
                    "downloading" => {
                        self.update.status = update::Status::Downloading;
                        self.update.percent = Some(41);
                        self.update.downloaded = 4_194_304;
                        self.update.total = 10_276_864;
                    }
                    _ => {
                        self.update.status = update::Status::UpToDate;
                    }
                }
            }
        }
        // `FCMP_DEBUG_SOURCE_BOX=1`：把「关于」页的更新源下拉摆成展开态（截图验收用）。
        // gpui-kit 的浮层由组件自己管，这里不再需要展开状态。
        if std::env::var("FCMP_DEBUG_SOURCE_BOX").is_ok() {
            static OPENED: AtomicBool = AtomicBool::new(false);
            OPENED.swap(true, Ordering::SeqCst);
        }
        // `FCMP_DEBUG_DIRTY=left|right|both[-undo[-redo]]`：给当前这份文本比较塞一条
        // 「未保存」改动，只为了让「● 未保存」这类标记能被截图验收（不写盘、不改视图）；
        // 带 `-undo` / `-redo` 时再在随后两帧各走一次撤销 / 重做，验证「只动当前侧」。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_DIRTY") {
            static STEP: AtomicUsize = AtomicUsize::new(0);
            if matches!(self.file, Some(FileView::Lines { .. }))
                && STEP.swap(1, Ordering::SeqCst) == 0
            {
                let sides: Vec<Side> = match spec.split('-').next().unwrap_or("left") {
                    "right" => vec![Side::Right],
                    "both" => vec![Side::Left, Side::Right],
                    _ => vec![Side::Left],
                };
                for side in sides {
                    self.note_edit_undo(side);
                    self.set_line_text(side, 1, tr("（未保存的演示改动）").to_string());
                }
                if spec.contains("-undo") {
                    self.undo(cx);
                }
                if spec.contains("-redo") {
                    self.redo(cx);
                }
                cx.notify();
            }
        }
        let mut root = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, event: &gpui::MouseDownEvent, _window, _cx| {
                    debug_event(&format!("window left down at {:?}", event.position));
                }),
            )
            // 系统的文件拖放（Windows 的 OLE / Linux 的 XDND / macOS 的拖放）由 gpui
            // 统一成一次「内部拖拽」：拖动过程中按指针落在窗口哪半边定侧，松开就投。
            .on_drag_move::<gpui::ExternalPaths>(cx.listener(
                |this, event: &gpui::DragMoveEvent<gpui::ExternalPaths>, _window, cx| {
                    let mid = event.bounds.center().x;
                    let side = if event.event.position.x < mid {
                        Side::Left
                    } else {
                        Side::Right
                    };
                    if this.drop_side != Some(side) {
                        this.drop_side = Some(side);
                        cx.notify();
                    }
                },
            ))
            .on_drop::<gpui::ExternalPaths>(cx.listener(
                |this, paths: &gpui::ExternalPaths, window, cx| {
                    // 拖动过程中没收到移动事件时（极快的一拖一放）按指针位置兜底。
                    let side = this.drop_side.take().unwrap_or_else(|| {
                        if window.mouse_position().x < window.viewport_size().width / 2.0 {
                            Side::Left
                        } else {
                            Side::Right
                        }
                    });
                    this.drop_into(paths.paths().to_vec(), side, cx);
                    cx.notify();
                },
            ))
            // 拖到窗口外松手（或按 Esc 取消）时平台只给一个离开事件，高亮自己收。
            .on_mouse_move(
                cx.listener(|this, _event: &gpui::MouseMoveEvent, _window, cx| {
                    if this.drop_side.is_some() && !cx.has_active_drag() {
                        this.drop_side = None;
                        cx.notify();
                    }
                }),
            )
            .child(self.title_bar(cx))
            .child(self.tab_bar(cx));
        if self.home {
            // 主页：只有新建入口和会话列表，不挂路径行和比较工具栏。
            root = root.child(self.home_view(cx));
        } else {
            let mut panes = div()
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .child(match self.view {
                    View::Dir => self.dir_table(window, cx),
                    View::File => self.file_view(window, cx),
                });
            // 有文件拖在窗口上：亮出接到它的那半栏，别让人猜会落到哪边。
            if let Some(side) = self.drop_side {
                let lane = |label: &'static str| -> AnyElement {
                    div()
                        .flex_1()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(rgb(ACCENT))
                        .bg(gpui::rgba(0x2F81F72E))
                        .child(
                            div()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(rgb(FIELD))
                                .border_1()
                                .border_color(rgb(ACCENT))
                                .text_sm()
                                .text_color(rgb(FG))
                                .child(label),
                        )
                        .into_any_element()
                };
                let blank = || -> AnyElement { div().flex_1().h_full().into_any_element() };
                let (first, second) = if side == Side::Left {
                    (lane(trs("放到左侧")), blank())
                } else {
                    (blank(), lane(trs("放到右侧")))
                };
                panes = panes.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .child(first)
                        .child(second),
                );
            }
            root = root
                .child(self.toolbar(cx))
                .child(self.main_toolbar(window, cx))
                .child(panes)
                .child(self.status_bar(cx));
        }

        if self.preview.is_some() {
            root = root.child(self.preview_overlay(cx));
        }
        if self.prompt.is_some() {
            root = root.child(self.prompt_overlay(cx));
        }
        if self.filtering {
            root = root.child(self.filter_overlay(cx));
        }
        if self.session_form.is_some() {
            root = root.child(self.session_form_overlay(cx));
        }
        if self.lines_open {
            root = root.child(self.lines_overlay(cx));
        }
        if self.table_open {
            root = root.child(self.table_overlay(cx));
        }
        if self.line_menu.is_some() {
            root = root.child(self.line_menu_overlay(cx));
        }
        if self.diff_list_open {
            root = root.child(self.diff_list_overlay(cx));
        }
        if self.help_open {
            root = root.child(self.help_overlay(cx));
        }
        if self.menu.is_some() {
            root = root.child(self.menu_overlay(viewport, cx));
        }
        if self.filter_pick.is_some() {
            root = root.child(self.filter_pick_overlay(viewport, cx));
        }
        if self.delete_confirm.is_some() {
            root = root.child(self.delete_confirm_overlay(viewport, cx));
        }
        if self.filter_menu.is_some() {
            root = root.child(self.filter_menu_overlay(viewport, cx));
        }
        if self.rule_menu.is_some() {
            root = root.child(self.rule_menu_overlay(viewport, cx));
        }
        if self.file_rule_menu.is_some() {
            root = root.child(self.file_rule_menu_overlay(viewport, cx));
        }
        if self.verify_menu.is_some() {
            root = root.child(self.verify_menu_overlay(viewport, cx));
        }
        if self.lang_menu.is_some() {
            root = root.child(self.lang_menu_overlay(viewport, cx));
        }
        if self.theme_menu.is_some() {
            root = root.child(self.theme_menu_overlay(viewport, cx));
        }
        if self.show_sessions {
            root = root.child(self.sessions_panel(cx));
        }
        // 设置是**独立窗口**（见 `settings.rs`），不再往主窗上盖一块浮层

        root.into_any_element()
    }
}
fn main() {
    // Must happen before any window exists, or the layout is drawn at monitor
    // scale inside a window that was sized for unaware pixels.
    dpi::enable_per_monitor();
    // 崩了要留痕：「关于」页能打开那个目录，排障不用只靠截图（R9）。
    crashlog::install();
    crashlog::note(&format!(
        "启动 {}（{}）",
        update::APP_VERSION,
        std::env::current_exe()
            .map(|exe| exe.display().to_string())
            .unwrap_or_default()
    ));
    draft::prune(14);
    debug_event(&format!(
        "--- start {:?}",
        std::env::args().skip(1).collect::<Vec<_>>()
    ));

    // 单实例：已经有窗口在跑就把路径交给它，自己不开窗直接退出。
    let args: Vec<String> = std::env::args().skip(1).collect();
    let lines = instance::launch_lines(&args);
    if instance::forward(&lines) {
        debug_event(&format!("--- forwarded {lines:?}"));
        return;
    }

    // 与 MarkDocs / DbGlass 统一到 gpui 0.3.0：应用入口由平台 crate 提供。
    gpui_platform::application()
        .with_assets(icons::Icons)
        .run(|cx: &mut App| {
            // gpui-kit 组件库（Select 下拉等）必须在开窗前初始化，注册它的样式 / 主题资源。
            gpui_kit::init(cx);
            let bounds = Bounds::centered(None, size(px(1180.0), px(760.0)), cx);
            cx.on_window_closed(|cx, _window_id| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some(SharedString::from(tr(trs("快速比较")))),
                        // 系统标题栏关掉，改由 `Fcmp::title_bar` 自己画：明色主题下
                        // 才不会出现一条深色的系统标题栏。
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    let app = cx.new(Fcmp::new);
                    let focus = app.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    // 挂进 gpui-kit 的 Root：Select 下拉浮层、Dialog / Tooltip / 通知层都以它为宿主，
                    // 缺了 Root 下拉找不到宿主会退出，浮层也拿不到 kit 主题背景（与 DbGlass / MarkDocs 同一做法）。
                    cx.new(|cx| gpui_kit::component::Root::new(app, window, cx))
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

// ====================================================================
// ==== 12 测试 ====
// ====================================================================
/// 差异段的切法：`Same` / `Minor` / `Note` 是边界，其余连续行算一段。
/// 「整段写回」「使两侧相同」「概览条刻度」共用这一套，免得三处各切各的。
fn hunk_at(diff: &model::FileDiff, diff_ix: usize) -> Option<(usize, usize)> {
    let edge = |line: &model::DiffLine| {
        matches!(line.kind, LineKind::Same | LineKind::Minor | LineKind::Note)
    };
    let line = diff.lines.get(diff_ix)?;
    if edge(line) {
        return None;
    }
    let mut start = diff_ix;
    while start > 0 && !edge(&diff.lines[start - 1]) {
        start -= 1;
    }
    let mut end = diff_ix + 1;
    while end < diff.lines.len() && !edge(&diff.lines[end]) {
        end += 1;
    }
    Some((start, end))
}

/// 整个文件的差异段，按行顺序。
fn hunk_spans(diff: &model::FileDiff) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < diff.lines.len() {
        match hunk_at(diff, start) {
            Some((from, to)) => {
                out.push((from, to));
                start = to;
            }
            // 边界行：往后找下一个改动的起点。
            None => start += 1,
        }
    }
    out
}

/// 这一行是不是「它这一类」在本段里的第一行。
///
/// 段首箭头用它决定挂不挂：配对行把「左删 + 右增」压成同一视觉行，两侧各自是
/// 本类第一行时都要挂（→ 和 ← 同时出现）；一整个段里同类的第 2、3 行不挂，
/// 免得一段 30 行纯新增就挂 30 枚箭头。
fn hunk_head_of_kind(diff: &model::FileDiff, diff_ix: usize) -> bool {
    let Some((start, _)) = hunk_at(diff, diff_ix) else {
        return false;
    };
    if start == diff_ix {
        return true;
    }
    let Some(line) = diff.lines.get(diff_ix) else {
        return false;
    };
    !diff.lines[start..diff_ix]
        .iter()
        .any(|earlier| earlier.kind == line.kind)
}

/// 「左 / 右」两个字：状态行与撤销栈里到处要用，别每处再写一遍 match。
fn side_label(side: Side) -> &'static str {
    match side {
        Side::Left => trs("左"),
        Side::Right => trs("右"),
    }
}

/// 两侧各一条栈的下标：左 0、右 1（撤销 / 重做 / 网格字节都按这套排）。
fn side_slot(side: Side) -> usize {
    match side {
        Side::Left => 0,
        Side::Right => 1,
    }
}

/// 两个行区间并成一个（选区的行可能来自若干个 `SectionRow`，折叠条代表好几行）。
fn merge_span(acc: Option<(usize, usize)>, next: (usize, usize)) -> Option<(usize, usize)> {
    Some(match acc {
        Some((from, to)) => (from.min(next.0), to.max(next.1)),
        None => next,
    })
}

/// 区间 `[lo, hi]` 盖住了 `hunks` 里的哪几段（段也是闭区间；只要有一行落在里面就算）。
fn hunks_in(lo: usize, hi: usize, hunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    hunks
        .iter()
        .copied()
        .filter(|(start, end)| *start <= hi && *end >= lo)
        .collect()
}

/// 一段差异写到 `target` 侧要动哪几行、写成什么。
///
/// 返回 `(at, until, new_lines)`：把目标侧的 `at..until`（0 基、右开）换成
/// `new_lines`；目标侧这一段一行都没有时 `at == until`，就是插在那一行之后。
fn span_for(
    diff: &model::FileDiff,
    start: usize,
    end: usize,
    target: Side,
) -> (usize, usize, Vec<String>) {
    let source = match target {
        Side::Left => Side::Right,
        Side::Right => Side::Left,
    };
    let number = |line: &model::DiffLine, side: Side| match side {
        Side::Left => line.left_no,
        Side::Right => line.right_no,
    };
    let new_lines: Vec<String> = diff.lines[start..end]
        .iter()
        .filter(|line| number(line, source).is_some())
        .map(|line| line.text.clone())
        .collect();
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    for line in &diff.lines[start..end] {
        if let Some(no) = number(line, target) {
            let ix = no - 1;
            first = Some(first.map_or(ix, |value| value.min(ix)));
            last = Some(last.map_or(ix, |value| value.max(ix)));
        }
    }
    // 目标侧这一段一行都没有（纯新增 / 纯删除）：记住它前面最近的一行，插到那一行后面。
    let mut insert_after = 0usize;
    for line in diff.lines[..start].iter().rev() {
        if let Some(no) = number(line, target) {
            insert_after = no;
            break;
        }
    }
    match (first, last) {
        (Some(first), Some(last)) => (first, last + 1, new_lines),
        _ => (insert_after, insert_after, new_lines),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiffLine, FileDiff, LineKind, SectionRow};

    /// 两栏 + 中缝的几何：总宽守住（两栏等分、中间那道缝正好 52），
    /// 窗口再窄也只压到下限，不会让右栏跑到窗口外面。
    #[test]
    fn diff_geometry_keeps_both_panes_even_and_the_gutter_in_between() {
        let wide = DiffGeom::new(2386.0);
        assert_eq!(wide.half_w, (2386.0 - 1.0) / 2.0);
        assert_eq!(wide.cell_w * 2.0 + GUT_W, wide.half_w * 2.0 + 1.0);
        // 右栏紧接在中缝之后，两栏等宽。
        assert_eq!(wide.gutter(), wide.cell_w..=wide.cell_w + GUT_W);

        // 渲染那一侧拿到的是算好的 half_w，两边必须解出同一个 cell_w。
        assert_eq!(DiffGeom::from_half_w(wide.half_w), wide);

        // 窄窗口：半宽先落到 320 的下限，两栏再各自让出中缝的一半（320*2+1-52 = 589 → 294.5），
        // 行比窗口宽，靠横向滚动看右边——这是原有的行为，别在这里悄悄改成挤压两栏。
        let narrow = DiffGeom::new(400.0);
        assert_eq!(narrow.half_w, 320.0);
        assert_eq!(narrow.cell_w, 294.5);
        assert_eq!(narrow.gutter(), 294.5..=346.5);
        assert_eq!(narrow.cell_w * 2.0 + GUT_W, narrow.half_w * 2.0 + 1.0);
    }

    /// 中缝里的点击：一枚时整条缝都归它，两枚时按「离哪枚最近」分，
    /// 两枚之间那道缝与两侧留白都算按钮——偏一点也得有反应。
    #[test]
    fn gutter_hits_land_on_the_arrow_that_is_drawn_there() {
        let geom = DiffGeom::new(2386.0);
        let mid = |n: usize| geom.slot_x(n) + CHIP_W / 2.0;

        let one = mid(1);
        assert_eq!(geom.slot(one, 1), Some(0));
        assert_eq!(geom.slot(geom.cell_w + 1.0, 1), Some(0));
        assert_eq!(geom.slot(geom.cell_w + GUT_W - 1.0, 1), Some(0));

        let write = mid(2);
        let second = geom.slot_x(2) + CHIP_W + CHIP_GAP + CHIP_W / 2.0;
        assert_eq!(geom.slot(write, 2), Some(0));
        assert_eq!(geom.slot(second, 2), Some(1));
        // 两枚正中间那条缝正好等距，按左边那枚算；两边都不会掉进「什么都不发生」。
        assert_eq!(
            geom.slot(geom.slot_x(2) + CHIP_W + CHIP_GAP / 2.0, 2),
            Some(0)
        );
        assert!(geom.slot(geom.slot_x(2) + CHIP_W + 1.0, 2).is_some());
        // 留白也认最近的箭头。
        assert_eq!(geom.slot(geom.cell_w + 1.0, 2), Some(0));

        // 中缝之外不归中缝管（左右栏照旧按 x 判侧）。
        assert_eq!(geom.slot(geom.cell_w - 1.0, 2), None);
        assert_eq!(geom.slot(geom.cell_w + GUT_W + 1.0, 2), None);
    }

    #[test]
    fn combos_are_written_in_a_fixed_order() {
        assert_eq!(combo_parts(true, false, false, "r"), "ctrl+r");
        assert_eq!(combo_parts(false, false, true, "F7"), "shift+f7");
        assert_eq!(combo_parts(true, true, true, "Left"), "ctrl+alt+shift+left");
        assert_eq!(combo_parts(false, false, false, "F5"), "f5");
        assert_eq!(combo_parts(false, false, false, ""), "");
    }

    /// 路径框的可见字符窗口：短路径整条看，长路径看尾巴，光标左移窗口跟着让，
    /// 光标永远落在窗口内 —— 否则打字看不到自己输入的字。
    #[test]
    fn path_window_keeps_caret_visible() {
        // 装得下就整条给，别提前滚动。
        assert_eq!(path_window(10, 0, 56), (0, 10));
        assert_eq!(path_window(10, 10, 56), (0, 10));
        // 超长且光标在末尾：窗口贴右，末位是光标。
        assert_eq!(path_window(100, 100, 10), (90, 100));
        // 光标在中间：窗口以光标为最后一位，右边内容露不出来。
        assert_eq!(path_window(100, 50, 10), (41, 51));
        // 光标在最前：窗口贴左，不能出现负索引。
        assert_eq!(path_window(100, 0, 10), (0, 10));
        // 边界：空框、单字符窗口。
        assert_eq!(path_window(0, 0, 10), (0, 0));
        assert_eq!(path_window(5, 3, 1), (3, 4));
        // 光标超过长度（例如粘贴后没同步）也不能越界。
        assert_eq!(path_window(5, 99, 3), (2, 5));
    }

    /// 路径框平时截尾巴，编辑时用窗口；两者对短路径都不动。
    #[test]
    fn path_tail_and_window_agree_on_short_paths() {
        let short = r"C:\tmp";
        assert_eq!(tail_path(short, 56), short);
        assert_eq!(path_window(short.chars().count(), 3, 56), (0, 6));
        assert_eq!(
            tail_path(r"D:\dev\Fast Compare\crates\fc-app\src\main.rs", 20),
            r"…\fc-app\src\main.rs"
        );
    }

    #[test]
    fn compare_rules_round_trip_and_map_to_engine_modes() {
        for rule in CompareRule::ALL {
            assert_eq!(
                CompareRule::of(rule.key()),
                Some(rule),
                "{} 认不回来",
                rule.key()
            );
            assert!(!rule.label().is_empty() && !rule.hint().is_empty());
        }
        assert_eq!(CompareRule::of("nope"), None);
        assert_eq!(CompareRule::Smart.content(), ContentMode::Smart);
        assert_eq!(CompareRule::Fast.content(), ContentMode::Quick);
        assert_eq!(CompareRule::Checksum.content(), ContentMode::Crc);
        assert_eq!(CompareRule::Strong.content(), ContentMode::Sha);
    }

    #[test]
    fn every_action_has_a_default_and_no_two_share_one() {
        for (id, label, keys) in KEY_ACTIONS {
            assert!(!keys.is_empty(), "{id}「{label}」没写默认键位");
            assert_eq!(default_key(id), *keys);
        }
        let mut seen: Vec<&str> = Vec::new();
        for (id, ..) in KEY_ACTIONS {
            let keys = default_key(id);
            assert!(!seen.contains(&keys), "默认键位 {keys} 给了两个动作");
            seen.push(keys);
        }
        assert_eq!(default_key("nothing"), "", "表里没有的动作就是没键位");
    }

    fn line(kind: LineKind) -> DiffLine {
        DiffLine {
            left_no: None,
            right_no: None,
            kind,
            text: String::new(),
            segments: None,
        }
    }

    fn diff_of(lines: Vec<DiffLine>) -> FileDiff {
        FileDiff {
            lines,
            summary: String::new(),
            ..Default::default()
        }
    }

    /// 配对行算「改动」，只在一侧的行按那一侧算「删」或「增」，中间隔相同行就断开。
    #[test]
    fn bands_tell_changed_from_one_sided() {
        let diff = diff_of(vec![
            line(LineKind::Same),
            line(LineKind::Removed),
            line(LineKind::Added),
            line(LineKind::Same),
            line(LineKind::Added),
        ]);
        // 「全部」视图的平铺行：配对行把左删 + 右增压成一行。
        let rows = vec![
            SectionRow::Line(0),
            SectionRow::Pair(1, 2),
            SectionRow::Line(3),
            SectionRow::Line(4),
        ];
        let bands = Fcmp::hunk_bands(&rows, &diff);
        assert_eq!(bands.len(), 2, "{bands:?}");
        assert_eq!(
            bands[0],
            HunkBand {
                start: 1,
                len: 1,
                lo: 1,
                hi: 2,
                kind: HunkKind::Changed
            }
        );
        assert_eq!(
            bands[1],
            HunkBand {
                start: 3,
                len: 1,
                lo: 4,
                hi: 4,
                kind: HunkKind::Added
            }
        );
    }

    /// 「仅差异」视图里第 0 行和第 9 行排在一起，中间隔着 8 行相同行 —— 不能并成一段。
    #[test]
    fn bands_do_not_join_rows_that_are_far_apart() {
        let mut lines = vec![line(LineKind::Removed)];
        lines.extend((0..8).map(|_| line(LineKind::Same)));
        lines.push(line(LineKind::Added));
        let diff = diff_of(lines);
        let rows = vec![SectionRow::Line(0), SectionRow::Line(9)];
        let bands = Fcmp::hunk_bands(&rows, &diff);
        assert_eq!(bands.len(), 2, "{bands:?}");
        assert_eq!(bands[0].kind, HunkKind::Removed);
        assert_eq!(bands[1].kind, HunkKind::Added);
    }

    /// 连着几行都只在左侧，是一段删。
    #[test]
    fn a_run_of_removed_lines_is_one_band() {
        let diff = diff_of((0..3).map(|_| line(LineKind::Removed)).collect());
        let rows = vec![
            SectionRow::Line(0),
            SectionRow::Line(1),
            SectionRow::Line(2),
        ];
        let bands = Fcmp::hunk_bands(&rows, &diff);
        assert_eq!(
            bands,
            vec![HunkBand {
                start: 0,
                len: 3,
                lo: 0,
                hi: 2,
                kind: HunkKind::Removed
            }]
        );
    }

    /// 配对行的下标会和紧跟着的那一行叠在一起（`Pair(4,5)` 之后还有 `Line(5)`），
    /// 这种重叠也算同一段，不能拆成两段。
    #[test]
    fn bands_join_rows_that_overlap() {
        let diff = diff_of(vec![
            line(LineKind::Removed),
            line(LineKind::Added),
            line(LineKind::Added),
        ]);
        let rows = vec![
            SectionRow::Pair(0, 1),
            SectionRow::Line(1),
            SectionRow::Line(2),
        ];
        let bands = Fcmp::hunk_bands(&rows, &diff);
        assert_eq!(bands.len(), 1, "{bands:?}");
        assert_eq!((bands[0].lo, bands[0].hi), (0, 2));
        assert_eq!(bands[0].kind, HunkKind::Changed);
    }

    /// 折叠条 / 分批条本身不是差异行，不能算进刻度里。
    #[test]
    fn gaps_and_folds_break_bands() {
        let diff = diff_of(vec![
            line(LineKind::Added),
            line(LineKind::Same),
            line(LineKind::Same),
            line(LineKind::Added),
        ]);
        let rows = vec![
            SectionRow::Line(0),
            SectionRow::Gap { start: 1, len: 2 },
            SectionRow::Fold { start: 1, len: 2 },
            SectionRow::More {
                start: 1,
                shown: 0,
                total: 2,
            },
            SectionRow::Line(3),
        ];
        let bands = Fcmp::hunk_bands(&rows, &diff);
        assert_eq!(bands.len(), 2, "{bands:?}");
        assert_eq!(bands[0].start, 0);
        assert_eq!(bands[1].start, 4);
    }

    /// 「按段跳」和概览条共用一套判段：`hunk_starts` 必须就是 bands 的段首。
    #[test]
    fn hunk_starts_follow_the_same_split_as_bands() {
        let diff = diff_of(vec![
            line(LineKind::Removed),
            line(LineKind::Added),
            line(LineKind::Same),
            line(LineKind::Same),
            line(LineKind::Added),
        ]);
        let rows = vec![
            SectionRow::Pair(0, 1),
            SectionRow::Gap { start: 2, len: 2 },
            SectionRow::Line(4),
        ];
        let bands = Fcmp::hunk_bands(&rows, &diff);
        let from_bands: Vec<usize> = bands.iter().map(|band| band.lo).collect();
        assert_eq!(Fcmp::hunk_starts(&rows, &diff), from_bands);
        assert_eq!(from_bands, vec![0, 4]);
    }

    /// 折叠条 / 分批条代表的行区间要能换算回文件行（视口带靠它定位）。
    #[test]
    fn row_span_treats_summary_rows_as_their_range() {
        assert_eq!(Fcmp::row_file_span(&SectionRow::Pair(4, 5)), Some((4, 5)));
        assert_eq!(
            Fcmp::row_file_span(&SectionRow::Gap { start: 3, len: 5 }),
            Some((3, 7))
        );
        assert_eq!(
            Fcmp::row_file_span(&SectionRow::Fold { start: 0, len: 1 }),
            Some((0, 0))
        );
        // 分批条挂在「已经铺出来的 shown 行之后」。
        assert_eq!(
            Fcmp::row_file_span(&SectionRow::More {
                start: 10,
                shown: 200,
                total: 800
            }),
            Some((210, 210))
        );
    }

    #[test]
    fn band_tip_names_position_line_and_kind() {
        assert_eq!(
            Fcmp::band_tip(0, 3, Some(25), HunkKind::Changed),
            "第 1/3 处差异 · 第 25 行 · 两边都改了"
        );
        // 只在一侧存在的行没有对侧行号，退化成问号而不是乱编。
        assert_eq!(
            Fcmp::band_tip(2, 3, None, HunkKind::Added),
            "第 3/3 处差异 · 第 ? 行 · 只在右边新增"
        );
        assert_eq!(
            Fcmp::band_tip(1, 2, Some(9), HunkKind::Removed),
            "第 2/2 处差异 · 第 9 行 · 只在左边删掉"
        );
    }

    #[test]
    fn nearest_band_picks_the_closest_gap() {
        let bands = vec![
            HunkBand {
                start: 0,
                len: 1,
                lo: 4,
                hi: 5,
                kind: HunkKind::Changed,
            },
            HunkBand {
                start: 4,
                len: 2,
                lo: 25,
                hi: 26,
                kind: HunkKind::Changed,
            },
            HunkBand {
                start: 8,
                len: 1,
                lo: 44,
                hi: 44,
                kind: HunkKind::Added,
            },
        ];
        assert_eq!(Fcmp::nearest_band_of(0, &bands), Some(0));
        assert_eq!(Fcmp::nearest_band_of(6, &bands), Some(0));
        assert_eq!(Fcmp::nearest_band_of(20, &bands), Some(1));
        // 落在段内：算它自己。
        assert_eq!(Fcmp::nearest_band_of(26, &bands), Some(1));
        assert_eq!(Fcmp::nearest_band_of(99, &bands), Some(2));
        // 没有差异段时不给答案，别编一个下标出来。
        assert_eq!(Fcmp::nearest_band_of(0, &[]), None);
    }

    #[test]
    fn band_drag_maps_the_pointer_to_a_row() {
        // 条在 y=100，高 13 px，这份视图 40 行：顶上是第 0 行，底下是第 39 行。
        assert_eq!(Fcmp::band_drag_row(100.0, 100.0, 13.0, 40), Some(0));
        assert_eq!(Fcmp::band_drag_row(106.5, 100.0, 13.0, 40), Some(20));
        assert_eq!(Fcmp::band_drag_row(113.0, 100.0, 13.0, 40), Some(39));
        // 拖出条外贴住两端，不出现负数、也不越界。
        assert_eq!(Fcmp::band_drag_row(40.0, 100.0, 13.0, 40), Some(0));
        assert_eq!(Fcmp::band_drag_row(300.0, 100.0, 13.0, 40), Some(39));
        // 只有一行：只能落在第 0 行。
        assert_eq!(Fcmp::band_drag_row(105.0, 100.0, 13.0, 1), Some(0));
        // 没行 / 高度为零 / 坐标不合法时不给答案。
        assert_eq!(Fcmp::band_drag_row(105.0, 100.0, 13.0, 0), None);
        assert_eq!(Fcmp::band_drag_row(105.0, 100.0, 0.0, 40), None);
        assert_eq!(Fcmp::band_drag_row(f32::NAN, 100.0, 13.0, 40), None);
    }

    #[test]
    fn grid_col_at_finds_the_column_under_the_pointer() {
        // R3：拖列宽 / 选格都靠这个换算，边界要落在「后一列」上。
        let cols = [56.0f32, 120.0, 80.0];
        assert_eq!(grid_col_at(&cols, 0.0), Some((0, 0.0)));
        assert_eq!(grid_col_at(&cols, 55.9), Some((0, 0.0)));
        assert_eq!(grid_col_at(&cols, 56.0), Some((1, 56.0)));
        assert_eq!(grid_col_at(&cols, 175.9), Some((1, 56.0)));
        assert_eq!(grid_col_at(&cols, 176.0), Some((2, 176.0)));
        // 超出列总宽就是空白，不给一个「最后一列」糊过去。
        assert_eq!(grid_col_at(&cols, 300.0), None);
        assert_eq!(grid_col_at(&cols, -1.0), None);
    }

    #[test]
    fn keep_grid_cols_only_for_the_same_file() {
        // R3 补：切标签回来 / 重启恢复要沿用拖过的宽度，换文件必须按新内容重量。
        let fresh = [56.0f32, 120.0, 80.0];
        let dragged = [160.0f32, 90.0, 90.0];
        // 同一份文件、列数对得上：沿用。
        assert!(keep_grid_cols(
            &dragged,
            "left.csv",
            Some("left.csv"),
            &fresh
        ));
        // 换了文件：重量。
        assert!(!keep_grid_cols(
            &dragged,
            "left.csv",
            Some("right.csv"),
            &fresh
        ));
        // 没打开文件：重量。
        assert!(!keep_grid_cols(&dragged, "left.csv", None, &fresh));
        // 还没量过：重量。
        assert!(!keep_grid_cols(&[], "left.csv", Some("left.csv"), &fresh));
        // 列数变了（表结构变了）：重量，免得宽度错位。
        assert!(!keep_grid_cols(
            &dragged,
            "left.csv",
            Some("left.csv"),
            &[56.0, 120.0]
        ));
    }

    fn text_line(text: &str) -> DiffLine {
        DiffLine {
            left_no: Some(1),
            right_no: Some(1),
            kind: LineKind::Same,
            text: text.to_string(),
            segments: None,
        }
    }

    #[test]
    fn nearest_hit_respects_tolerance() {
        let hits = [10usize, 20, 21, 50];
        assert_eq!(Fcmp::nearest_hit(&hits, 20, 0), Some(1));
        assert_eq!(Fcmp::nearest_hit(&hits, 19, 1), Some(1));
        assert_eq!(Fcmp::nearest_hit(&hits, 22, 1), Some(2));
        // 容差不够就当没点中，别乱跳。
        assert_eq!(Fcmp::nearest_hit(&hits, 30, 3), None);
        // 两端往内夹，不越界。
        assert_eq!(Fcmp::nearest_hit(&hits, 0, 10), Some(0));
        assert_eq!(Fcmp::nearest_hit(&hits, 999, 949), Some(3));
        assert_eq!(Fcmp::nearest_hit(&hits, 999, 10), None);
        // 没有命中。
        assert_eq!(Fcmp::nearest_hit(&[], 5, usize::MAX), None);
    }

    #[test]
    fn find_hits_scan_every_line_case_insensitively() {
        let lines = vec![
            text_line("alpha"),
            text_line("BETA one"),
            text_line("gamma beta"),
            text_line("delta"),
        ];
        // 大小写不敏感，按文件行顺序给下标。
        assert_eq!(Fcmp::find_hits_in(&lines, "beta"), vec![1, 2]);
        assert_eq!(Fcmp::find_hits_in(&lines, "ALPHA"), vec![0]);
        // 空条件和搜不到都给空，不编下标。
        assert!(Fcmp::find_hits_in(&lines, "").is_empty());
        assert!(Fcmp::find_hits_in(&lines, "zzz").is_empty());
        assert!(Fcmp::find_hits_in(&[], "a").is_empty());
    }

    #[test]
    fn replace_in_line_follows_find_rules() {
        // 跟查找一样大小写不敏感，且换掉所有出现。
        assert_eq!(
            Fcmp::replace_in_line("Foo foo FOO", "foo", "bar"),
            "bar bar bar"
        );
        // 中文按字符边界换，不会切坏字节。
        assert_eq!(Fcmp::replace_in_line("中文甲中", "中", "-"), "-文甲-");
        // 空查找词、没命中都原样返回。
        assert_eq!(Fcmp::replace_in_line("abc", "", "x"), "abc");
        assert_eq!(Fcmp::replace_in_line("abc", "zzz", "x"), "abc");
        // 替换成空串就是删掉。
        assert_eq!(Fcmp::replace_in_line("a-b-c", "-", ""), "abc");
    }

    #[test]
    fn bookmarks_round_trip() {
        let list = [
            bookmarks::Mark::new(Side::Left, 3, "a.txt", r"C:\l\a.txt"),
            bookmarks::Mark::new(Side::Right, 17, r"sub\b.txt", r"C:\r\sub\b.txt"),
        ];
        // 走一遍 serde 结构：写进去再读回来必须一模一样（load/save 用它落盘）。
        let rows: Vec<bookmarks::Bookmark> = list
            .iter()
            .map(|mark| bookmarks::Bookmark {
                side: if mark.side == Side::Left {
                    "left"
                } else {
                    "right"
                }
                .to_string(),
                line: mark.line,
                rel: mark.rel.clone(),
                file: mark.file.clone(),
            })
            .collect();
        let text = serde_json::to_string(&rows).expect("serialize");
        let back: Vec<bookmarks::Bookmark> = serde_json::from_str(&text).expect("parse");
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].side, "left");
        assert_eq!(back[1].line, 17);
        assert_eq!(back[1].rel, r"sub\b.txt");
        assert_eq!(back[1].file, r"C:\r\sub\b.txt");
    }

    #[test]
    fn old_bookmarks_without_a_file_path_still_load() {
        // 老版本 `bookmarks.json` 只有 side / line / rel：读回来 file 为空，
        // 匹配退化成「只按 rel 认」，不会把用户原有书签全丢掉。
        let text = r#"[{"side":"left","line":4,"rel":"a.txt"}]"#;
        let back: Vec<bookmarks::Bookmark> = serde_json::from_str(text).expect("parse");
        assert_eq!(back[0].file, "");
        let mark = bookmarks::Mark {
            side: Side::Left,
            line: back[0].line,
            rel: back[0].rel.clone(),
            file: back[0].file.clone(),
        };
        assert!(mark.in_file("a.txt", r"C:\anywhere\a.txt"));
    }

    #[test]
    fn a_bookmark_belongs_to_one_file_only() {
        // BUG-06：`a\readme.txt` 与 `b\readme.txt` 同名，书签不能串。
        let mark = bookmarks::Mark::new(Side::Left, 3, "readme.txt", r"C:\a\readme.txt");
        assert!(mark.in_file("readme.txt", r"C:\a\readme.txt"));
        assert!(!mark.in_file("readme.txt", r"C:\b\readme.txt"));
        assert!(!mark.in_file("other.txt", r"C:\a\readme.txt"));
    }

    #[test]
    fn replace_counts_occurrences_not_lines() {
        // BUG-07：一行里三个命中就是三处；大小写不敏感、中文不切字节。
        assert_eq!(Fcmp::count_in_line("Foo foo FOO", "foo"), 3);
        assert_eq!(Fcmp::count_in_line("中文甲中", "中"), 2);
        assert_eq!(Fcmp::count_in_line("abc", ""), 0);
        assert_eq!(Fcmp::count_in_line("abc", "zzz"), 0);
    }

    #[test]
    fn ignoring_minor_folds_it_into_the_same_count() {
        // BUG-03：开关打开后摘要里不再有「次要 N」，行数并入「相同」。
        let mut diff = model::FileDiff {
            lines: vec![
                row(Some(1), Some(1), LineKind::Same, "same"),
                row(Some(2), Some(2), LineKind::Minor, "A"),
                row(Some(3), Some(3), LineKind::Minor, "B"),
                row(Some(4), None, LineKind::Removed, "gone"),
            ],
            summary: String::new(),
            left_total: 4,
            right_total: 3,
            prefix: String::new(),
        };
        diff.summary = diff.summary_with(false);
        assert!(diff.summary_with(false).contains("次要 2"), "{diff:?}");
        let folded = diff.summary_with(true);
        assert!(folded.contains("相同 3"), "{folded}");
        assert!(folded.contains("已忽略 2 行次要差异"), "{folded}");
        assert!(!folded.contains("次要 2"), "{folded}");
        // 没有次要差异时，两种口径必须一字不差（别把普通摘要改花了）。
        let clean = model::FileDiff {
            lines: vec![row(Some(1), Some(1), LineKind::Same, "same")],
            summary: "左 1 行 / 右 1 行 · 相同 1，删除 0，新增 0".to_string(),
            left_total: 1,
            right_total: 1,
            prefix: String::new(),
        };
        assert_eq!(clean.summary_with(true), clean.summary_with(false));
    }

    #[test]
    fn live_recompare_has_a_line_budget() {
        // BUG-15：整份 20k 行以内实时重比，超过就退化成「按 Enter 重比」。
        assert_eq!(LIVE_LIMIT, 20_000);
        assert!(!live_budget_exceeded(2_000, 2_000));
        assert!(!live_budget_exceeded(20_000, 1));
        assert!(live_budget_exceeded(1, 20_001));
    }

    /// 实测：编辑中重算一次要多久（`cargo test --release -p fcmp-gpui -- --ignored live_recompute_cost`）。
    /// 平时不跑：耗时数字跟机器有关，放进门禁只会变成随机红。
    #[test]
    #[ignore]
    fn live_recompute_cost_at_10k_and_20k_lines() {
        let dir = std::env::temp_dir().join("fcmp-live-cost");
        let _ = std::fs::create_dir_all(&dir);
        for lines in [10_000usize, 20_000] {
            let left = dir.join(format!("l{lines}.txt"));
            let right = dir.join(format!("r{lines}.txt"));
            let body: Vec<String> = (0..lines)
                .map(|ix| {
                    if ix % 997 == 0 {
                        format!("line {ix} changed")
                    } else {
                        format!("line {ix}")
                    }
                })
                .collect();
            std::fs::write(&left, body.join("\n")).expect("write left");
            std::fs::write(&right, body.join("\n").replace("changed", "CHANGED"))
                .expect("write right");
            let start = std::time::Instant::now();
            let diff = model::build_diff(
                &left,
                &right,
                Align::Standard,
                &fc_core::DiffOptions::default(),
            );
            let cost = start.elapsed();
            eprintln!(
                "{lines} 行：一次全量重算 {:.1} ms（{} 行结果）",
                cost.as_secs_f64() * 1000.0,
                diff.lines.len()
            );
            let _ = std::fs::remove_file(&left);
            let _ = std::fs::remove_file(&right);
        }
    }

    #[test]
    fn line_filter_honours_ignore_minor() {
        // 「仅差异」在忽略次要差异时不再收次要行；「仅相同」反而能看到它们。
        assert!(LineFilter::Diff.matches(LineKind::Minor, false));
        assert!(!LineFilter::Diff.matches(LineKind::Minor, true));
        assert!(!LineFilter::Same.matches(LineKind::Minor, false));
        assert!(LineFilter::Same.matches(LineKind::Minor, true));
        assert!(LineFilter::Diff.matches(LineKind::Added, true));
    }

    /// 造一行：`Some/Some` 是相同行，只给一侧就是改动行。
    fn row(left: Option<usize>, right: Option<usize>, kind: LineKind, text: &str) -> DiffLine {
        DiffLine {
            left_no: left,
            right_no: right,
            kind,
            text: text.to_string(),
            segments: None,
        }
    }

    /// R2：外部改动重比后按原文找回原来那一行，前面插了行也跟得上。
    #[test]
    fn restore_finds_the_same_line_after_the_file_changed() {
        let before = diff_of(vec![
            row(Some(1), Some(1), LineKind::Same, "a"),
            row(Some(2), Some(2), LineKind::Removed, "marker"),
            row(Some(3), Some(3), LineKind::Same, "c"),
        ]);
        let anchor = Restore {
            key: row_key(&before, SectionRow::Line(1)).expect("有原文"),
            focus: 1,
            top: 0,
            ..Default::default()
        };
        // 上面插了两行：同一处从第 1 行挪到第 2 行。
        let after = diff_of(vec![
            row(Some(1), Some(1), LineKind::Same, "new"),
            row(Some(2), Some(2), LineKind::Same, "new2"),
            row(Some(3), Some(3), LineKind::Removed, "marker"),
            row(Some(4), Some(4), LineKind::Same, "c"),
        ]);
        let rows: Vec<SectionRow> = (0..4).map(SectionRow::Line).collect();
        assert_eq!(restore_row(&after, &rows, &anchor), Some(2));

        // 那一行被删掉了：不硬挪，交回调用方。
        let gone = diff_of(vec![row(Some(1), Some(1), LineKind::Same, "a")]);
        let rows: Vec<SectionRow> = (0..1).map(SectionRow::Line).collect();
        assert_eq!(restore_row(&gone, &rows, &anchor), None);

        // 同一段文字出现两次时取离原下标最近的。
        let twice = diff_of(vec![
            row(Some(1), Some(1), LineKind::Removed, "marker"),
            row(Some(2), Some(2), LineKind::Same, "x"),
            row(Some(3), Some(3), LineKind::Removed, "marker"),
        ]);
        let rows: Vec<SectionRow> = (0..3).map(SectionRow::Line).collect();
        let near_end = Restore {
            focus: 2,
            ..anchor.clone()
        };
        assert_eq!(restore_row(&twice, &rows, &near_end), Some(2));
        assert_eq!(restore_row(&twice, &rows, &anchor), Some(0));
    }

    /// 单侧的行只有一侧有原文，配对行要两边都对上才算同一处；折叠行没有原文。
    #[test]
    fn row_key_tells_one_sided_rows_from_paired_ones() {
        let diff = diff_of(vec![
            row(Some(1), None, LineKind::Removed, "old"),
            row(None, Some(1), LineKind::Added, "new"),
            row(Some(2), Some(2), LineKind::Same, "same"),
        ]);
        assert_eq!(
            row_key(&diff, SectionRow::Line(0)),
            Some(("old".to_string(), String::new()))
        );
        assert_eq!(
            row_key(&diff, SectionRow::Pair(0, 1)),
            Some(("old".to_string(), "new".to_string()))
        );
        assert_eq!(row_key(&diff, SectionRow::Gap { start: 0, len: 2 }), None);
        assert_eq!(row_key(&diff, SectionRow::Line(3)), None, "越界不 panic");
    }

    fn sample_diff() -> model::FileDiff {
        // 左：a / b / c / d      右：a / B / c / D / e
        model::FileDiff {
            lines: vec![
                row(Some(1), Some(1), LineKind::Same, "a"),
                row(Some(2), None, LineKind::Removed, "b"),
                row(None, Some(2), LineKind::Added, "B"),
                row(Some(3), Some(3), LineKind::Same, "c"),
                row(Some(4), None, LineKind::Removed, "d"),
                row(None, Some(4), LineKind::Added, "D"),
                row(None, Some(5), LineKind::Added, "e"),
            ],
            summary: String::new(),
            ..Default::default()
        }
    }

    /// 配对行（左删 + 右增压成同一视觉行）：两侧都落在差异段里时，
    /// 段首箭头应该两个方向都认 —— 左段首发 →，右段首发 ←。
    #[test]
    fn paired_row_offers_both_directions() {
        // 第 1 行 Same；第 2 行 Removed、第 3 行 Added，配对成同一个 Pair 行。
        let diff = model::FileDiff {
            lines: vec![
                row(Some(1), Some(1), LineKind::Same, "a"),
                row(Some(2), None, LineKind::Removed, "b"),
                row(None, Some(2), LineKind::Added, "B"),
            ],
            summary: String::new(),
            ..Default::default()
        };
        let left = Some((1, &diff.lines[1]));
        let right = Some((2, &diff.lines[2]));
        let left_ix = left.map(|(ix, _)| ix);
        let right_ix = right.map(|(ix, _)| ix);
        // 走渲染时同一个判定（`hunk_head_of_kind`），别在测试里再抄一份条件——
        // 抄的那份和实现一起漂移，测的就不是真实行为了。
        let candidates = [
            left_ix.map(|ix| (ix, Side::Right)),
            right_ix.map(|ix| (ix, Side::Left)),
        ]
        .into_iter()
        .flatten()
        .filter(|(ix, _)| hunk_head_of_kind(&diff, *ix))
        .collect::<Vec<_>>();
        // 配对行两侧都是「本类在本段的第一行」：→ 和 ← 两枚都该认出来。
        assert_eq!(candidates, vec![(1, Side::Right), (2, Side::Left)]);
        // 同类的第二行（再来一条 Added）不再挂：一段纯新增只留段首那一枚。
        let mut more = diff.clone();
        more.lines.push(row(None, Some(3), LineKind::Added, "C"));
        assert!(!hunk_head_of_kind(&more, 3));
        assert!(hunk_head_of_kind(&more, 2));
    }

    #[test]
    fn hunk_spans_group_consecutive_changes_only() {
        let diff = sample_diff();
        assert_eq!(hunk_spans(&diff), vec![(1, 3), (4, 7)]);
        // 相同行不是差异段。
        assert_eq!(hunk_at(&diff, 0), None);
        assert_eq!(hunk_at(&diff, 3), None);
        assert_eq!(hunk_at(&diff, 5), Some((4, 7)));
    }

    /// 选区算出来的行区间：几个 `SectionRow` 的行号要能并成一段，折叠条代表的那几行也算。
    #[test]
    fn a_selection_merges_its_rows_into_one_span() {
        assert_eq!(merge_span(None, (4, 6)), Some((4, 6)));
        assert_eq!(merge_span(Some((4, 6)), (9, 9)), Some((4, 9)));
        // 倒着拉选区（从下往上）也不会算出反的区间。
        assert_eq!(merge_span(Some((9, 9)), (4, 4)), Some((4, 9)));
    }

    /// 选区只该带走它盖住的段：边界那一行擦到哪段就算哪段，没擦到的一行都不许动。
    #[test]
    fn a_grid_sync_carries_only_the_rows_that_differ() {
        let left_text = "名称,金额\nA,1\nB,2\nC,3\n";
        let right_text = "名称,金额\nA,1\nB,20\nC,3\n";
        let left = fc_core::table::parse_text(left_text, true);
        let right = fc_core::table::parse_text(right_text, true);
        let diff = fc_core::table::compare(&left, &right, &fc_core::table::TableOptions::default());
        let grid = fc_core::table::grid(&left, &right, &diff);
        let ll: Vec<String> = left_text.lines().map(str::to_string).collect();
        let rl: Vec<String> = right_text.lines().map(str::to_string).collect();
        // 写到右边：只改第 3 行（原文行号 2），换成左侧原文那一行。
        let (changes, orphan) = grid_row_edits(&grid, false, right_text, &rl, left_text, &ll);
        assert_eq!(orphan, 0);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes.get(&3).map(String::as_str), Some("B,2"));
        // 写到左边：同一行换成右侧的写法。
        let (back, _) = grid_row_edits(&grid, true, left_text, &ll, right_text, &rl);
        assert_eq!(back.get(&3).map(String::as_str), Some("B,20"));
    }

    #[test]
    fn a_grid_sync_skips_rows_the_other_side_does_not_have() {
        // 左侧多一行 D、表头也改了名：表头照搬，D 这一行对面没有 → 记「写不了」。
        let left_text = "名称,金额\nA,1\nD,4\n";
        let right_text = "名称,Amount\nA,1\n";
        let left = fc_core::table::parse_text(left_text, true);
        let right = fc_core::table::parse_text(right_text, true);
        let diff = fc_core::table::compare(&left, &right, &fc_core::table::TableOptions::default());
        let grid = fc_core::table::grid(&left, &right, &diff);
        let ll: Vec<String> = left_text.lines().map(str::to_string).collect();
        let rl: Vec<String> = right_text.lines().map(str::to_string).collect();
        let (changes, orphan) = grid_row_edits(&grid, false, right_text, &rl, left_text, &ll);
        assert_eq!(changes.get(&1).map(String::as_str), Some("名称,金额"));
        assert_eq!(orphan, 1);
        assert!(!changes.contains_key(&2), "一样的那行不该碰");
    }

    #[test]
    fn a_selection_only_carries_the_hunks_it_touches() {
        let hunks = vec![(1, 3), (7, 8), (12, 12)];
        assert_eq!(hunks_in(0, 0, &hunks), vec![]);
        assert_eq!(hunks_in(3, 6, &hunks), vec![(1, 3)]);
        assert_eq!(hunks_in(8, 12, &hunks), vec![(7, 8), (12, 12)]);
        assert_eq!(hunks_in(0, 20, &hunks), hunks.clone());
    }

    #[test]
    fn span_for_takes_the_other_sides_lines() {
        let diff = sample_diff();
        // 第一段写到右边：右侧第 2 行换成左侧的 b。
        let (at, until, lines) = span_for(&diff, 1, 3, Side::Right);
        assert_eq!((at, until), (1, 2));
        assert_eq!(lines, vec!["b".to_string()]);
        // 同样的段写到左边：左侧第 2 行换成右侧的 B。
        let (at, until, lines) = span_for(&diff, 1, 3, Side::Left);
        assert_eq!((at, until), (1, 2));
        assert_eq!(lines, vec!["B".to_string()]);
    }

    #[test]
    fn span_for_inserts_when_the_target_side_has_nothing() {
        let diff = model::FileDiff {
            lines: vec![
                row(Some(1), Some(1), LineKind::Same, "a"),
                row(None, Some(2), LineKind::Added, "new"),
            ],
            summary: String::new(),
            ..Default::default()
        };
        // 纯新增：目标左侧没有行，插在左侧第 1 行之后（at == until == 1）。
        let (at, until, lines) = span_for(&diff, 1, 2, Side::Left);
        assert_eq!((at, until), (1, 1));
        assert_eq!(lines, vec!["new".to_string()]);
    }

    #[test]
    fn applying_every_hunk_backwards_makes_both_sides_equal() {
        // 「使两侧相同」的核心：从后往前套，前面的行号不会被后面的段落打乱。
        let diff = sample_diff();
        let mut bytes = b"a\nB\nc\nD\ne\n".to_vec();
        for (start, end) in hunk_spans(&diff).into_iter().rev() {
            let (at, until, lines) = span_for(&diff, start, end, Side::Right);
            let (next, moved) = edit::spliced_bytes(&bytes, at, until, &lines).unwrap();
            assert!(moved > 0, "每一段都该动到字");
            bytes = next;
        }
        assert_eq!(bytes, b"a\nb\nc\nd\n");
    }

    /// 目录视图默认「仅差异」：一上来铺全部，差异就被「一样」淹了。
    #[test]
    fn directory_view_defaults_to_diff_only() {
        assert_eq!(Filter::default(), Filter::Diff);
        let same = row_of_verdict(Verdict::Same);
        let different = row_of_verdict(Verdict::Different);
        assert!(
            !Filter::default().matches(&same, false),
            "一样的行不该默认出现"
        );
        assert!(Filter::default().matches(&different, false));
    }

    /// 「仅差异」= 没一样的都算差异：一侧才有的文件也得摆出来，
    /// 否则「左边少了一份」这种最常见的问题在默认视图里根本看不见。
    #[test]
    fn diff_only_keeps_unique_rows_too() {
        for verdict in [Verdict::Different, Verdict::LeftOnly, Verdict::RightOnly] {
            assert!(
                Filter::Diff.matches(&row_of_verdict(verdict), false),
                "{verdict:?} 该出现在「仅差异」里"
            );
        }
        assert!(!Filter::Diff.matches(&row_of_verdict(Verdict::Same), false));
        // 次要差异仍按「忽略次要差异」这一档走。
        assert!(Filter::Diff.matches(&row_of_verdict(Verdict::Minor), false));
        assert!(!Filter::Diff.matches(&row_of_verdict(Verdict::Minor), true));
        // 「仅独有」收窄到只有独有，各自互不串门。
        assert!(!Filter::Only.matches(&row_of_verdict(Verdict::Different), false));
        assert!(Filter::Only.matches(&row_of_verdict(Verdict::LeftOnly), false));
        assert!(Filter::Only.matches(&row_of_verdict(Verdict::RightOnly), false));
    }

    /// 点表头排序：同层按列排，子树永远跟在自己的目录下面（不会被打散成一片）。
    #[test]
    fn sorting_keeps_children_under_their_folder() {
        let row = |rel: &str, is_dir: bool, size: u64| TreeRow {
            rel: rel.into(),
            name: rel.rsplit('/').next().unwrap().to_string(),
            depth: rel.matches('/').count(),
            is_dir,
            verdict: Verdict::Different,
            left_size: Some(size),
            right_size: Some(size),
            left_mtime: Some(size as i64),
            right_mtime: Some(size as i64),
            open: false,
            children: 0,
        };
        let mut rows = vec![
            row("x.txt", false, 5),
            row("a/q.txt", false, 1),
            row("a", true, 0),
            row("b", true, 0),
            row("a/p.txt", false, 900),
            row("y.txt", false, 50),
        ];
        let order =
            |rows: &[TreeRow]| -> Vec<String> { rows.iter().map(|row| row.rel.clone()).collect() };

        // 名称升序：目录先（a、b），文件按名字；子项紧跟在父目录下面。
        sort_rows(&mut rows, (SortKey::Name, true));
        assert_eq!(
            order(&rows),
            ["a", "a/p.txt", "a/q.txt", "b", "x.txt", "y.txt"]
        );

        // 大小降序：目录仍在前（a、b 按名字），文件从大到小；子项照样跟着父目录。
        sort_rows(&mut rows, (SortKey::Size, false));
        assert_eq!(
            order(&rows),
            ["a", "a/p.txt", "a/q.txt", "b", "y.txt", "x.txt"]
        );
    }

    /// 内容一样、只是修改时间对不上：目录行判「相同」，不该当差异摆出来。
    #[test]
    fn content_equal_rows_are_same_even_when_mtime_differs() {
        assert_eq!(
            model::row_verdict(fc_core::dirdiff::Status::Same, true),
            Verdict::Same
        );
        assert_eq!(
            model::row_verdict(fc_core::dirdiff::Status::Different, false),
            Verdict::Different
        );
    }

    #[test]
    fn rel_under_matches_only_inside_the_dir() {
        // 文件对两侧 = 目录标签两侧 + 同一个相对路径，才算同一个来源。
        assert_eq!(
            rel_under(r"D:\l", r"D:\l\sub\a.txt").as_deref(),
            Some("sub/a.txt")
        );
        assert_eq!(
            rel_under("D:/l/", "D:/l/sub/a.txt").as_deref(),
            Some("sub/a.txt")
        );
        // 前缀撞名的兄弟目录不算。
        assert_eq!(rel_under(r"D:\l", r"D:\l2\a.txt"), None);
        assert_eq!(rel_under(r"D:\l", r"D:\l"), None);
        assert_eq!(rel_under("", r"D:\l\a.txt"), None);
    }

    /// UX-24：子目录里仅一个「大小同、时间不同、内容同」的文件，回填一致后
    /// 「仅差异」下该目录连同文件一起消失；展开它也看不到那一行。
    #[test]
    fn subdir_vanishes_from_diff_only_after_content_backfill() {
        use fc_core::dircmp;
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("l");
        let right = dir.path().join("r");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("sub")).unwrap();
            std::fs::write(root.join("sub/a.txt"), b"hello").unwrap();
        }
        let mut session = dircmp::open(
            &left,
            &right,
            DirOptions {
                ignore_git: true,
                content: ContentMode::Quick,
            },
            100,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
        )
        .unwrap();
        session.set_content("sub/a.txt", false);
        let mut rows = Vec::new();
        let mut diff_rows = |session: &mut fc_core::dircmp::DirSession,
                             expanded: &HashSet<String>| {
            model::build_rows(session, expanded, &mut rows);
            rows.retain(|row| Filter::Diff.matches(row, false));
            rows.clone()
        };
        let shown = diff_rows(&mut session, &HashSet::new());
        assert!(
            shown.iter().any(|row| row.rel == "sub"),
            "差异子目录应还在列表里"
        );
        session.mark_content_same("sub/a.txt");
        let mut expanded = HashSet::new();
        expanded.insert("sub".to_string());
        let shown = diff_rows(&mut session, &expanded);
        assert!(
            !shown.iter().any(|row| row.rel == "sub"),
            "回填一致后子目录不该再出现：{shown:?}"
        );
        assert!(!shown.iter().any(|row| row.rel == "sub/a.txt"));
    }

    /// UX-61：过滤有三档——不写前缀就是排除、`!` 也是排除（明确写法）、`+` 是包含、
    /// `#` 是关掉这条；旧环境变量 `FCMP_FILTER_INCLUDE` 设了也不再影响结果。
    #[test]
    fn bang_excludes_plus_includes_and_hash_turns_off() {
        let mut rows = vec![row_of("README.md"), row_of("main.rs"), row_of("!note.md")];
        apply_text_filter(&mut rows, "!*.md");
        let kept: Vec<&str> = rows.iter().map(|row| row.rel.as_str()).collect();
        assert_eq!(kept, vec!["main.rs"], "! 是明确排除，md 全藏");

        // 包含：只留命中的那一类，其余全藏。
        let mut rows = vec![row_of("README.md"), row_of("main.rs")];
        apply_text_filter(&mut rows, "+*.rs");
        let kept: Vec<&str> = rows.iter().map(|row| row.rel.as_str()).collect();
        assert_eq!(kept, vec!["main.rs"], "包含只留命中的");

        // 关掉：`#` 开头的那条不生效，剩下的照排。
        let mut rows = vec![row_of("README.md"), row_of("main.rs")];
        apply_text_filter(&mut rows, "#*.rs");
        let kept: Vec<&str> = rows.iter().map(|row| row.rel.as_str()).collect();
        assert_eq!(kept, vec!["README.md", "main.rs"], "# 关掉的规则不生效");

        // 无论旧变量设成什么，都没有「只看匹配」这条分支：`*.rs` 只排除 rs，其余照留。
        // SAFETY：单测内部改环境变量，没有别的线程在读它；用完立刻清掉。
        unsafe {
            std::env::set_var("FCMP_FILTER_INCLUDE", "1");
            std::env::set_var("FCMP_DEBUG_FILTER_INCLUDE", "1");
        }
        let mut rows = vec![row_of("README.md"), row_of("main.rs")];
        apply_text_filter(&mut rows, "*.rs");
        let kept: Vec<&str> = rows.iter().map(|row| row.rel.as_str()).collect();
        assert_eq!(kept, vec!["README.md"], "命中即排除，其余全留");
        unsafe {
            std::env::remove_var("FCMP_FILTER_INCLUDE");
            std::env::remove_var("FCMP_DEBUG_FILTER_INCLUDE");
        }
    }

    fn row_of(rel: &str) -> TreeRow {
        TreeRow {
            rel: rel.to_string(),
            name: rel.to_string(),
            depth: 0,
            is_dir: false,
            verdict: Verdict::Different,
            left_size: Some(1),
            right_size: Some(1),
            left_mtime: None,
            right_mtime: None,
            open: false,
            children: 0,
        }
    }

    /// UX-25：菜单的落点算得对——底部放不下翻到上面，右侧放不下翻到左边，
    /// 右下角同时翻，视口比菜单还小时贴边留 4 px。
    #[test]
    fn place_menu_flips_up_at_the_bottom_edge() {
        let vp = (1200.0, 800.0);
        assert_eq!(place_menu(100.0, 100.0, 200.0, 300.0, vp), (100.0, 100.0));
        assert_eq!(place_menu(100.0, 700.0, 200.0, 300.0, vp), (100.0, 400.0));
    }

    #[test]
    fn place_menu_flips_left_at_the_right_edge() {
        let vp = (1200.0, 800.0);
        assert_eq!(place_menu(1100.0, 100.0, 200.0, 300.0, vp), (900.0, 100.0));
    }

    #[test]
    fn place_menu_flips_both_at_the_bottom_right_corner() {
        let vp = (1200.0, 800.0);
        assert_eq!(place_menu(1100.0, 700.0, 200.0, 300.0, vp), (900.0, 400.0));
    }

    #[test]
    fn place_menu_sticks_to_the_edge_when_the_viewport_is_smaller() {
        // 视口 200×300 比菜单 300×400 还小：哪边都翻不开，贴边留 4 px。
        assert_eq!(
            place_menu(50.0, 50.0, 300.0, 400.0, (200.0, 300.0)),
            (4.0, 4.0)
        );
        // 只比高度小：先翻上去，再被夹到 4 px。
        assert_eq!(
            place_menu(100.0, 250.0, 150.0, 400.0, (800.0, 300.0)),
            (100.0, 4.0)
        );
    }

    fn row_of_verdict(verdict: Verdict) -> TreeRow {
        TreeRow {
            rel: "a.txt".into(),
            name: "a.txt".into(),
            depth: 0,
            is_dir: false,
            verdict,
            left_size: Some(1),
            right_size: Some(1),
            left_mtime: Some(0),
            right_mtime: Some(0),
            open: false,
            children: 0,
        }
    }

    /// 文件比完「相同」要回填到目录标签：来源靠 `rel_under` 认，斜杠和大小写
    /// 都不能挡路（Windows 上同一个目录常被写成两种大小写）。
    #[test]
    fn rel_under_handles_slashes_and_case() {
        assert_eq!(
            rel_under("D:/a/b", "D:\\a\\b\\sub\\x.txt").as_deref(),
            Some("sub/x.txt")
        );
        #[cfg(windows)]
        assert_eq!(
            rel_under("D:/A/B", "d:/a/b/Sub/x.txt").as_deref(),
            Some("Sub/x.txt")
        );
        // 目录本身、以及只是前缀相同的邻居目录，都不能算「在它下面」。
        assert_eq!(rel_under("D:/a/b", "D:/a/b"), None);
        assert_eq!(rel_under("D:/a/b", "D:/a/bc/x.txt"), None);
        assert_eq!(rel_under("", "D:/a/b/x.txt"), None);
    }

    /// 过滤框的划选：按下记锚点、光标跟手走，跨行拖要把中间那行整行选上。
    #[test]
    fn rule_drag_selection_spans_lines() {
        let text = "*.bak\n/build\nkeep.txt";
        // 单击（锚点 == 光标）不算选区，所以不会画出蓝底。
        assert_eq!(rule_sel_span(text, Some((1, 2)), (1, 2)), None);
        // 从第 1 行第 2 列划到第 3 行第 3 列：中间那行整行选上。
        let span = rule_sel_span(text, Some((0, 2)), (2, 4)).unwrap();
        assert_eq!(&text[span.0..span.1], "bak\n/build\nkeep");
        assert_eq!(rule_line_sel(text, Some((0, 2)), (2, 4), 0), Some((2, 5)));
        assert_eq!(rule_line_sel(text, Some((0, 2)), (2, 4), 1), Some((0, 6)));
        assert_eq!(rule_line_sel(text, Some((0, 2)), (2, 4), 2), Some((0, 4)));
        // 反向划（从后往前）得到同一段。
        assert_eq!(rule_sel_span(text, Some((2, 4)), (0, 2)), Some(span));
    }

    /// 悬停提示里的键位：存盘写 `ctrl+shift+f7`，给人看的得是 `Ctrl+Shift+F7`（UX-50）。
    #[test]
    fn pretty_key_reads_like_a_keyboard_shortcut() {
        assert_eq!(pretty_key("ctrl+shift+f7"), "Ctrl+Shift+F7");
        assert_eq!(pretty_key("ctrl+s"), "Ctrl+S");
        assert_eq!(pretty_key("f5"), "F5");
        assert_eq!(pretty_key("shift+f7"), "Shift+F7");
        assert_eq!(pretty_key(""), "");
    }

    /// 文件对标签的名字：没改过名就照路径显示「左文件 - 右文件」，不顶着来源目录的
    /// 会话名；改过名的照名字显示（UX-50）。
    #[test]
    fn a_file_pair_tab_is_named_after_its_files() {
        // 分隔符跟平台走：断言的是「取文件名」，不是 Windows 的反斜杠
        let sep = std::path::MAIN_SEPARATOR;
        let pair = Tab {
            left: format!("D:{sep}dev{sep}a{sep}README.md"),
            right: format!("E:{sep}dev{sep}a{sep}README.md"),
            ..Default::default()
        };
        assert_eq!(pair.title(), "README.md - README.md");
        let renamed = Tab {
            name: "dev".to_string(),
            ..pair.clone()
        };
        assert_eq!(renamed.title(), "dev");
        // 只有一侧有文件时就是那一个名字，别拼出「 - 」。
        let half = Tab {
            left: format!("D:{sep}dev{sep}a{sep}doc.txt"),
            ..Default::default()
        };
        assert_eq!(half.title(), "doc.txt");
    }

    /// 右键「内容比较」扫的是整棵磁盘树（UX-57）：同名目录只负责往下走，目录本身
    /// 不进清单；单侧才有的目录整棵不看，被过滤掉的和已经验过相同的也不再读。
    #[test]
    fn the_right_click_scan_walks_the_whole_tree_and_leaves_folders_out() {
        let root = std::env::temp_dir().join(format!("fcmp-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (left, right) = (root.join("L"), root.join("R"));
        for side in [&left, &right] {
            std::fs::create_dir_all(side.join("a/b")).unwrap();
            std::fs::write(side.join("top.txt"), b"1").unwrap();
            std::fs::write(side.join("a/mid.txt"), b"22").unwrap();
            std::fs::write(side.join("a/b/deep.txt"), b"333").unwrap();
        }
        // 单侧才有的目录：目录本身不比，里面也没成对的文件。
        std::fs::create_dir_all(left.join("only-left/inner")).unwrap();
        std::fs::write(left.join("only-left/inner/x.txt"), b"x").unwrap();

        let skip = pattern::Patterns::parse("top.txt");
        let already = vec!["a/mid.txt".to_string()];
        let pairs = collect_pairs(&left, &right, "", &skip, &already);
        let names: Vec<&str> = pairs.iter().map(|(rel, _)| rel.as_str()).collect();
        // 只剩下最深的那个：过滤掉的、验过相同的、单侧独有的都不在，目录一个也没有。
        assert_eq!(names, vec!["a/b/deep.txt"]);
        assert_eq!(pairs[0].1, 3);

        // 子目录那一层起扫：清单里的相对路径要接在这个前缀后面。
        let nested = collect_pairs(&left.join("a"), &right.join("a"), "a", &skip, &[]);
        let nested: Vec<&str> = nested.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(nested, vec!["a/b/deep.txt", "a/mid.txt"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 规则下拉只列真读盘的四档：复核这件事上「快速」（只比时间，不读一个字节）没有意义。
    #[test]
    fn the_verify_menu_never_offers_the_no_read_rule() {
        let modes: Vec<ContentMode> = verify_choices().iter().map(|(mode, _, _)| *mode).collect();
        assert_eq!(
            modes,
            vec![
                ContentMode::Smart,
                ContentMode::Binary,
                ContentMode::Crc,
                ContentMode::Sha
            ]
        );
        assert!(!modes.contains(&ContentMode::Quick));
    }
}
