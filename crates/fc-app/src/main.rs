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

mod archive_ops;
mod dpi;
mod edit;
mod fileview;
mod highlight;
mod icons;
mod instance;
mod model;
mod ops;
mod pattern;
mod shellmenu;
mod store;
mod theme;

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Application, Bounds, ClipboardItem, Context, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, ScrollStrategy, SharedString, TitlebarOptions,
    UniformListScrollHandle, Window, WindowBounds, WindowControlArea, WindowOptions, div, img, px,
    size, uniform_list,
};
use highlight::{Lang, changed_mask, pieces};
use model::{LineKind, MAX_ROWS, SectionRow, TreeRow, Verdict, build_rows};
use shellmenu::{PICK_LEGEND, WITH_LEGEND};

/// 界面里所有颜色都从这里出：暗色主题原样，明色主题把亮度翻过来（见 `theme`）。
fn rgb(hex: u32) -> gpui::Rgba {
    gpui::rgb(theme::color(hex))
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

/// Entry limit for one scan. The paged engine keeps the window at one screen of
/// rows, so this only bounds how much of a huge tree is indexed at all.
const SCAN_LIMIT: usize = 200_000;

/// 每次扫描的条目上限。到顶之后只停文件、目录骨架照旧保留（不会再出现
/// 「扫着扫着某些目录就不见了」）；`FCMP_SCAN_LIMIT=500000` 可以调高。
fn scan_limit() -> usize {
    std::env::var("FCMP_SCAN_LIMIT")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|n| *n >= 1_000)
        .unwrap_or(SCAN_LIMIT)
}

/// 分段显示时差异块前后保留的相同行数。
const SECTION_CONTEXT: usize = 3;
/// 目录表格的列宽：两侧半栏共用同一套数字，表头和数据行才对得上。
const COL_STATUS: f32 = 18.0;
const COL_TYPE: f32 = 28.0;
const COL_SIZE: f32 = 80.0;
const COL_TIME: f32 = 128.0;
const COL_EXT: f32 = 66.0;
const COL_CRC: f32 = 88.0;
const ROW_INDENT: f32 = 12.0;
/// 三方合并里「相同块」最多画几行（其余折成一句提示）。
const MERGE_PREVIEW: usize = 8;

/// 路径框不再定死像素宽：左右两组各占一半（r36），长路径按字符数从头部截断。
const PATH_FIELD_CHARS: usize = 56;
/// 三方合并那三个路径框窄一点，三个并排才放得下。
const MERGE_FIELD_W: f32 = 280.0;

/// 图片视图的三种看法：并排、叠加、热力图。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageMode {
    Side,
    Overlay,
    Heat,
}

impl ImageMode {
    fn label(self) -> &'static str {
        match self {
            ImageMode::Side => "并排",
            ImageMode::Overlay => "叠加",
            ImageMode::Heat => "热力图",
        }
    }
}

/// 算好的热力图：落盘的 PNG 与一句摘要。
#[derive(Clone)]
struct HeatState {
    path: PathBuf,
    summary: String,
}

/// 主区域显示目录表、文件差异还是三方合并。
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Dir,
    File,
    Merge,
}

/// 三方合并的结果：每个冲突的选择按序号存（0 用左 / 1 用右 / 2 留标记 / 3 用基准）。
struct MergeOut {
    result: fc_core::merge::MergeResult,
    choices: Vec<u8>,
}

impl MergeOut {
    /// 还有几处冲突没定（仍是「留标记」）。
    fn open_conflicts(&self) -> usize {
        self.choices
            .iter()
            .filter(|choice| **choice == fc_core::merge::CHOICE_MARKERS)
            .count()
    }
}

/// 目录表的筛选：只看差异、只看某一侧等，对应工具栏上的筛选条。
#[derive(Clone, Copy, PartialEq, Eq)]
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

    fn matches(self, row: &TreeRow) -> bool {
        let verdict = row.verdict;
        match self {
            Filter::All => true,
            Filter::Diff => matches!(verdict, Verdict::Different | Verdict::Minor),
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
            Filter::Same => verdict == Verdict::Same,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Filter::All => "全部",
            Filter::Diff => "仅差异",
            Filter::Only => "仅独有",
            Filter::LeftOnly => "仅左边独有",
            Filter::RightOnly => "仅右边独有",
            Filter::LeftNewer => "左边最新",
            Filter::RightNewer => "右边最新",
            Filter::Same => "仅相同",
        }
    }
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
            LineFilter::All => "全部",
            LineFilter::Diff => "仅差异",
            LineFilter::Same => "仅相同",
        }
    }

    fn matches(self, kind: LineKind) -> bool {
        match self {
            LineFilter::All => true,
            LineFilter::Diff => kind != LineKind::Same,
            LineFilter::Same => kind == LineKind::Same,
        }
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

/// 正在就地编辑的那一行：哪一侧、哪个差异行、缓冲区与光标。
#[derive(Clone, Debug)]
struct LineEdit {
    index: usize,
    side: Side,
    text: String,
    /// 光标位置，按字符算（不是字节）。
    caret: usize,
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
    Recycle,
    Rename,
    NewFolder,
    CopyPath,
    /// 把这一行（或整批多选）排除出比较：实质是往「过滤名称」里加一条 `!` 规则。
    Exclude,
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
            Job::CopyIn { target, rels, .. } => {
                format!(
                    "写入 {}（{} 项）",
                    archive_ops::file_label(target),
                    rels.len()
                )
            }
            Job::CopyOut { source, rels, .. } => {
                format!(
                    "从 {} 取出 {} 项",
                    archive_ops::file_label(source),
                    rels.len()
                )
            }
            Job::Remove { target, rels } => {
                format!(
                    "删除 {}（{} 项）",
                    archive_ops::file_label(target),
                    rels.len()
                )
            }
            Job::Rename { target, from, .. } => {
                format!("重命名 {from}（{}）", archive_ops::file_label(target))
            }
            Job::Mkdir { target, rel } => {
                format!("新建 {rel}（{}）", archive_ops::file_label(target))
            }
            Job::WriteMember { target, rel, .. } => {
                format!("保存 {rel} 到 {}", archive_ops::file_label(target))
            }
        }
    }

    fn stage(&self) -> String {
        match self {
            Job::CopyIn { rels, .. } => format!("写入归档（{} 项）", rels.len()),
            Job::CopyOut { rels, .. } => format!("从归档取出（{} 项）", rels.len()),
            Job::Remove { rels, .. } => format!("从归档删除（{} 项）", rels.len()),
            Job::Rename { from, to, .. } => format!("归档内改名 {from} → {to}"),
            Job::Mkdir { rel, .. } => format!("归档内新建 {rel}"),
            Job::WriteMember { rel, .. } => format!("写回成员 {rel}"),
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

/// 新建文件夹 / 重命名共用的输入弹窗。
#[derive(Clone)]
struct Prompt {
    kind: PromptKind,
    text: String,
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
}

/// 一个比较标签页只记住两侧路径和选中的文件，切回来时重新扫描，
/// 可以同时挂多个比较任务。展开过的目录也记着，切回来照样展开。
#[derive(Clone, Default)]
struct Tab {
    left: String,
    right: String,
    selected: Option<String>,
    /// 这个标签页里手动展开过的目录（相对路径）。
    expanded: Vec<String>,
    /// 没有路径的标签页就是「新建比较」的空白页。
    blank: bool,
}

impl Tab {
    fn title(&self) -> String {
        if self.blank || self.left.trim().is_empty() && self.right.trim().is_empty() {
            return "新建比较".to_string();
        }
        let name = |path: &str| -> String {
            std::path::Path::new(path)
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| path.to_string())
        };
        format!("{} ↔ {}", name(&self.left), name(&self.right))
    }
}

struct Fcmp {
    focus: FocusHandle,
    left_path: String,
    right_path: String,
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
    /// 目录表格的附加列：扩展名、CRC（默认只显示 名称 / 大小 / 修改时间）。
    show_ext: bool,
    show_crc: bool,
    /// 后台扫描已经数到多少项（扫描 / 校验进度，状态行用它显示「还活着」）。
    scan_progress: Arc<std::sync::atomic::AtomicUsize>,
    /// 正在跑的那次比较的中止开关；「停止」按钮把它置位，扫描线程在每个目录、
    /// 每个待校验文件上检查它。
    cancel_scan: Option<Arc<AtomicBool>>,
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
    /// 跨文件跳差异时记下方向：文件读完后自动滚到首处（或末处）差异。
    jump_after_load: Option<bool>,
    /// 未保存的行改动（键是原始行号），和正在编辑的那一行。
    overrides: edit::Overrides,
    line_edit: Option<LineEdit>,
    last_file_click: Option<(std::time::Instant, usize, Side)>,
    /// 目录表里上一次点中的行，用来认「双击」：单击只选中，双击才在新标签打开对比。
    last_row_click: Option<(std::time::Instant, usize, Side)>,
    /// 名称过滤框是否处于输入状态。
    filtering: bool,
    /// 名称过滤框的内容（大小写不敏感的子串匹配）。
    filter_text: String,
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
    /// 会话面板里正在给当前比较起名字。
    naming: bool,
    /// 正在改名的那条会话（主页 / 会话面板共用 `name_text` 当输入缓冲）。
    renaming: Option<String>,
    name_text: String,
    /// 主页会话列表里被收起的组（组名：「已加星」「今天」「昨天」「2026-12-13」）。只在内存里，不落盘。
    home_closed: std::collections::HashSet<String>,
    /// 文件视图的行过滤与行号开关。
    line_filter: LineFilter,
    /// 路径框里「刚点进来、整条被选中」：此时输入或粘贴直接替换整条路径。
    path_all: bool,
    show_numbers: bool,
    /// 分段显示：只列差异块及其上下文，中间的相同行折叠。
    sections_on: bool,
    open_gaps: HashSet<usize>,
    /// 差异跳转记住的位置（过滤后列表里的下标）。
    line_focus: usize,
    line_scroll: UniformListScrollHandle,
    /// 扫描完成后要重新展开的目录（切标签页、重启恢复时用）。
    pending_expanded: Vec<String>,
    /// 三方合并：基准 / 左 / 右三份文件、正在输入的框、合并结果与每个冲突的选择。
    merge_base: String,
    merge_left: String,
    merge_right: String,
    merge_focus: Option<usize>,
    merge: Option<MergeOut>,
    /// 新建文件夹 / 重命名的输入弹窗。
    prompt: Option<Prompt>,
    /// 多选：Ctrl 点逐行加选、Shift 点整段选，批量复制 / 移动 / 删除都吃这一份。
    multi: Vec<String>,
    /// 多选属于哪一侧：左右是两个不同的文件系统，换到另一侧点就从头开始选。
    multi_side: Option<Side>,
    /// Shift 整段选的起点。
    multi_anchor: Option<String>,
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
    /// 图片视图当前怎么看，以及算好的热力图。
    image_mode: ImageMode,
    heat: Option<HeatState>,
    /// 正在跑的归档写作业，以及等着跑的（多选批量时一件一件来，各自记一条撤销）。
    archive_run: Option<ArchiveRun>,
    archive_queue: Vec<Job>,
    archive_queue_label: String,
    archive_queue_preselect: Option<String>,
    /// 「移动到归档」成功后要删掉的来源（目录侧，删了进撤销栈）。
    archive_after_delete: Vec<(PathBuf, Vec<String>)>,
    /// 插行 / 删行之后，文件重新读出来时把光标落在这个位置继续编辑。
    focus_after_load: Option<(Side, usize)>,
    /// 单实例：别的进程通过本机端口递过来的路径。
    incoming: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    /// 资源管理器右键菜单当前是否装着（写注册表比较慢，缓存下来）。
    menu_installed: bool,
}

impl Focusable for Fcmp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Fcmp {
    fn new(cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let mut app = Self {
            focus,
            left_path: String::new(),
            right_path: String::new(),
            editing: None,
            session: None,
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            selected_side: None,
            file: None,
            pair: false,
            // 扫描自己按漏斗走，界面上不再给「快速/二进制/CRC/SHA」按钮：
            // 先比名称 / 大小 / 修改时间（一个字节都不读），大小相同才逐块比，
            // 逐块比的同时顺手把 CRC32 算出来（不额外读盘）。环境变量只留给验收。
            content: if std::env::var("FCMP_DIR_SHA").is_ok() {
                ContentMode::Sha
            } else if std::env::var("FCMP_DIR_CRC").is_ok() {
                ContentMode::Crc
            } else if std::env::var("FCMP_DIR_QUICK").is_ok() {
                ContentMode::Quick
            } else {
                ContentMode::Binary
            },
            crc: Arc::new(std::sync::Mutex::new(fc_core::CrcCache::load(
                crc_cache_path(),
            ))),
            scan_cache: fc_core::ScanStore::load(&scan_cache_path()),
            align: Align::Standard,
            show_ext: false,
            show_crc: false,
            scan_progress: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            cancel_scan: None,
            status: "填写左右路径后按回车或点「比较」".into(),
            busy: false,
            picking: false,
            chain_pick: false,
            tree_scroll: UniformListScrollHandle::new(),
            last_press: None,
            token: 0,
            preselect: None,
            view: View::Dir,
            filter: Filter::All,
            filter_menu: None,
            lang_override: None,
            lang_menu: None,
            jump_after_load: None,
            overrides: edit::Overrides::default(),
            line_edit: None,
            last_file_click: None,
            last_row_click: None,
            filtering: false,
            filter_text: String::new(),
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
            naming: false,
            renaming: None,
            name_text: String::new(),
            home_closed: std::collections::HashSet::new(),
            line_filter: LineFilter::All,
            path_all: false,
            show_numbers: true,
            sections_on: true,
            open_gaps: HashSet::new(),
            line_focus: 0,
            line_scroll: UniformListScrollHandle::new(),
            pending_expanded: Vec::new(),
            merge_base: String::new(),
            merge_left: String::new(),
            merge_right: String::new(),
            merge_focus: None,
            merge: None,
            prompt: None,
            multi: Vec::new(),
            multi_side: None,
            multi_anchor: None,
            stamp: Vec::new(),
            stamp_rels: Vec::new(),
            scan_blink: false,
            line_menu: None,
            image_mode: ImageMode::Side,
            heat: None,
            archive_run: None,
            archive_queue: Vec::new(),
            archive_queue_label: String::new(),
            archive_queue_preselect: None,
            archive_after_delete: Vec::new(),
            focus_after_load: None,
            incoming: None,
            menu_installed: false,
        };
        // 会话列表和上次的路径一起读进来。
        app.saved = store::load();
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
            Ok("visible-on") => shellmenu::set_with_visible(true),
            Ok("visible-off") => shellmenu::set_with_visible(false),
            _ => {}
        }
        // 截图 / 验收用：`FCMP_DEBUG_FILTER_TEXT=*.rs` 预填过滤框。
        if let Ok(text) = std::env::var("FCMP_DEBUG_FILTER_TEXT") {
            app.filter_text = text;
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
                    selected: if rec.selected.trim().is_empty() {
                        None
                    } else {
                        Some(rec.selected.clone())
                    },
                    expanded: rec.expanded.clone(),
                    blank: rec.left.trim().is_empty() && rec.right.trim().is_empty(),
                })
                .collect();
            app.active = app.saved.tab.min(app.tabs.len().saturating_sub(1));
            let tab = app.tabs[app.active].clone();
            app.left_path = tab.left;
            app.right_path = tab.right;
            app.preselect = tab.selected;
            app.pending_expanded = tab.expanded.clone();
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
            app.start_scan(cx);
        }
        // 截图 / 验收用：`FCMP_DEBUG_MERGE=基准|左|右` 直接跑一次三方合并。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_MERGE") {
            let parts: Vec<&str> = spec.split('|').collect();
            if parts.len() == 3 {
                app.merge_base = parts[0].to_string();
                app.merge_left = parts[1].to_string();
                app.merge_right = parts[2].to_string();
                app.run_merge(cx);
            }
        }
        // `FCMP_DEBUG_MERGE_CHOICE=0:0`：把第 1 处冲突定为「用左」，截图用。
        if let Ok(spec) = std::env::var("FCMP_DEBUG_MERGE_CHOICE") {
            let parts: Vec<&str> = spec.split(':').collect();
            if parts.len() == 2
                && let (Ok(conflict), Ok(choice)) =
                    (parts[0].parse::<usize>(), parts[1].parse::<u8>())
            {
                app.merge_choice(conflict, choice, cx);
            }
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
            && app.merge.is_none()
            && app.preview.is_none()
            && app
                .saved
                .tabs
                .iter()
                .all(|rec| rec.left.trim().is_empty() && rec.right.trim().is_empty());
        app.sync_tab();
        app.start_watch(cx);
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
                self.status =
                    format!("已把 {path} 记为左侧：去资源管理器里对另一项点「{WITH_LEGEND}」")
                        .into();
            } else if let Some(path) = line.strip_prefix("with\t") {
                match self.pending_left.take() {
                    Some(left) => {
                        self.open_pair(left, path.to_string(), cx);
                        paired = true;
                    }
                    None => {
                        self.status =
                            format!("还没有左侧比较项：先对 {path} 点「{PICK_LEGEND}」").into();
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
                            format!("已把 {line} 记为左侧，再给一个路径就开始比较").into();
                    }
                }
            }
        }
        shellmenu::set_with_visible(self.pending_left.is_some());
        if !paired {
            cx.notify();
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
                ..Default::default()
            });
            self.active = self.tabs.len() - 1;
            self.reset_compare();
        }
        self.left_path = left;
        self.right_path = right;
        self.preselect = None;
        self.pending_expanded.clear();
        self.editing = None;
        self.status = "开始比较…".into();
        self.start_scan(cx);
    }

    /// 顶栏「明色 / 暗色」：整窗颜色跟着换，选择记进会话文件。
    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let light = !theme::is_light();
        theme::set_light(light);
        self.saved.theme = if light {
            "light".to_string()
        } else {
            String::new()
        };
        self.status = if light {
            "已切到明色主题"
        } else {
            "已切回暗色主题"
        }
        .into();
        self.persist();
        cx.notify();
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
                    format!(
                        "已加进右键菜单：先对一项点「{PICK_LEGEND}」，再对另一项点「{WITH_LEGEND}」"
                    )
                    .into()
                } else {
                    "已从资源管理器右键菜单移除".into()
                };
                shellmenu::set_with_visible(self.menu_installed && self.pending_left.is_some());
            }
            Err(err) => self.status = err.into(),
        }
        cx.notify();
    }

    /// 两个路径的指纹：目录看自身 mtime，文件看大小 + mtime，任一项变了就重扫。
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
                    this.status = "检测到外部改动，正在重新比较…".into();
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
        let tabs: Vec<store::TabRec> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| {
                // 活动标签页用内存里的最新状态（展开的目录可能刚变过）。
                let (left, right, selected, expanded) = if ix == self.active {
                    (
                        self.left_path.clone(),
                        self.right_path.clone(),
                        self.selected.clone().unwrap_or_default(),
                        expanded_list(&self.expanded),
                    )
                } else {
                    (
                        tab.left.clone(),
                        tab.right.clone(),
                        tab.selected.clone().unwrap_or_default(),
                        tab.expanded.clone(),
                    )
                };
                store::TabRec {
                    left,
                    right,
                    selected,
                    expanded,
                }
            })
            .collect();
        // 资源管理器里「与左侧比较」只在有左侧锚点时露出来。
        shellmenu::set_with_visible(self.pending_left.is_some());
        store::save(&store::Saved {
            left: self.left_path.clone(),
            right: self.right_path.clone(),
            selected: self.selected.clone().unwrap_or_default(),
            tabs,
            tab: self.active,
            sessions: self.saved.sessions.clone(),
            theme: self.saved.theme.clone(),
        });
    }

    /// 把当前两侧路径、选中项和展开的目录写回活动标签页。
    fn sync_tab(&mut self) {
        let tab = Tab {
            left: self.left_path.clone(),
            right: self.right_path.clone(),
            selected: self.selected.clone(),
            expanded: expanded_list(&self.expanded),
            blank: self.left_path.trim().is_empty() && self.right_path.trim().is_empty(),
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
        self.selected = None;
        self.file = None;
        self.preview = None;
        self.hex_start = 0;
        self.view = View::Dir;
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
        self.left_path = tab.left;
        self.right_path = tab.right;
        self.preselect = tab.selected;
        // 展开状态等扫描完再套回去（扫描开始会先清空）。
        self.pending_expanded = tab.expanded.clone();
        if self.left_path.trim().is_empty() && self.right_path.trim().is_empty() {
            self.status = "填写左右路径后按回车或点「比较」".into();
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
            self.pending_expanded.clear();
            self.left_path.clear();
            self.right_path.clear();
            self.selected = None;
            self.editing = None;
            self.status = "已关闭最后一个比较标签，回到主页".into();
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
            ..Default::default()
        });
        self.active = self.tabs.len() - 1;
        self.reset_compare();
        self.pending_expanded.clear();
        self.left_path.clear();
        self.right_path.clear();
        self.preselect = None;
        self.editing = Some(Side::Left);
        self.status = "填写左右路径后按回车或点「比较」".into();
        self.persist();
        cx.notify();
    }

    fn path_mut(&mut self, side: Side) -> &mut String {
        match side {
            Side::Left => &mut self.left_path,
            Side::Right => &mut self.right_path,
        }
    }

    fn rebuild_rows(&mut self) {
        match self.session.as_mut() {
            Some(session) => {
                build_rows(session, &self.expanded, &mut self.rows);
                let filter = self.filter;
                self.rows.retain(|row| filter.matches(row));
                let patterns = pattern::Patterns::parse(&self.filter_text);
                if !patterns.is_empty() {
                    // 排除语义：命中规则的行藏掉，目录被排除时整棵子树一起藏
                    // （否则会出现「父目录没了、孩子还挂在那儿」）。
                    let mut drop = vec![false; self.rows.len()];
                    let mut cut: Option<usize> = None;
                    for (ix, row) in self.rows.iter().enumerate() {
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
                    self.rows.retain(|_| {
                        let keep_it = !drop[ix];
                        ix += 1;
                        keep_it
                    });
                }
            }
            None => self.rows.clear(),
        }
        // 行数到顶时把话说清楚——不提示的话，看起来就像「有些东西不见了」。
        if self.rows.len() >= MAX_ROWS {
            self.status = format!(
                "列表已到 {MAX_ROWS} 行显示上限，更深的内容没有铺进来（收起一些目录再展开别处即可）"
            )
            .into();
        }
    }

    /// 目录行的操作条：复制 / 移动 / 删除 / 预览 / 撤销。
    /// 名称过滤框：点击后直接输入，Esc 退出输入。
    fn filter_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.filtering;
        let empty = self.filter_text.is_empty();
        let shown = if empty {
            "文件过滤（通配）…".to_string()
        } else {
            self.filter_text.clone()
        };
        div()
            .id("filter-box")
            .flex()
            .items_center()
            .gap_1()
            .w(px(190.0))
            .min_w(px(90.0))
            .flex_shrink()
            .px_2()
            .py_0p5()
            .rounded_md()
            .border_1()
            .border_color(rgb(if active { ACCENT } else { BORDER }))
            .bg(rgb(if active { FIELD_ACTIVE } else { FIELD }))
            .text_xs()
            .text_color(rgb(if empty { DIM } else { FG }))
            .cursor_text()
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
                                this.filtering = true;
                                this.rebuild_rows();
                                window.focus(&this.focus);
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
                    window.focus(&this.focus);
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// 名称过滤的弹出输入框（r36）：工具栏里那个「过滤名称」只是一枚按钮，
    /// 点开这个浮层才真正输入，回车确认、Esc 关闭。
    fn filter_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let empty = self.filter_text.is_empty();
        let shown = if empty {
            "通配片段，写了就排除（*.bak、/build）".to_string()
        } else {
            self.filter_text.clone()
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
                    this.filtering = true;
                    window.focus(&this.focus);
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
                    .child(div().text_sm().text_color(rgb(FG)).child("文件过滤（通配）"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .bg(rgb(FIELD))
                            .text_sm()
                            .text_color(rgb(if empty { DIM } else { FG }))
                            .child(SharedString::from(shown)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child("回车确认 · Esc 关闭 · 空格分隔多条 · 写了就是排除 · ! 开头放回 · 右键「排除」自动加规则"),
                    ),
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
            self.status = "当前列表里没有可展开的目录".into();
            cx.notify();
            return;
        }
        let count = dirs.len();
        self.expanded.extend(dirs);
        self.rebuild_rows();
        self.status = if count >= 400 {
            format!("已展开前 {count} 个目录（超过 400 个的部分不自动展开）").into()
        } else {
            format!("展开 {count} 个目录").into()
        };
        cx.notify();
    }

    /// 折叠所有已展开的目录。
    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        let count = self.expanded.len();
        self.expanded.clear();
        self.rebuild_rows();
        self.status = format!("折叠 {count} 个目录").into();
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
            self.status = "左右两边都要有路径".into();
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
            self.status = "两侧要同为文件，或同为目录 / 归档".into();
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
                self.selected = None;
                self.file = None;
            }
            self.session = Some(session);
            self.apply_pending_expanded();
            self.rebuild_rows();
            self.status =
                format!("先用上次的扫描清单（左 {l} 项 / 右 {r} 项），后台核对中…").into();
            seeded = true;
            debug_event("scan-cache: 命中，先铺旧清单");
        }
        if !same_pair && !seeded {
            self.session = None;
            self.rows.clear();
            self.expanded.clear();
            self.selected = None;
            self.file = None;
            self.status = "正在读取首层…".into();
        } else if !seeded {
            self.status = "路径有变动，正在重新扫描（列表暂时保留旧的）…".into();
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
                // 上一层判过的对直接从结论里搬，不重读文件。
                session.adopt_verdicts(&verdicts);
                if content.reads_content() {
                    session.verify_contents(&cancel_right, &mut sink, Some(&crc));
                    session.reindex();
                }
                verdicts = session.verdicts();
                let total = session.left_total + session.right_total;
                // 这一层没有比上一层多出任何条目 → 已经到底了。
                let bottom = prev_total == Some(total) || depth >= 64;
                prev_total = Some(total);
                if bottom {
                    deepest = Some(session);
                    break;
                }
                if let Ok(mut slot) = stage_pair.lock() {
                    *slot = Some(session);
                }
                depth += 1;
            }
            // 缓存写盘放在后台线程收尾，界面不用等它。
            if !matches!(content, ContentMode::Quick)
                && let Ok(cache) = crc.lock()
            {
                let _ = cache.save();
            }
            match deepest {
                Some(session) => Ok(session),
                None => Err("取消".to_string()),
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
                                format!("已扫到 {} 行，继续往深走…", this.rows.len()).into();
                            cx.notify();
                            return false;
                        }
                        let stopping = this
                            .cancel_scan
                            .as_ref()
                            .is_some_and(|cancel| cancel.load(Ordering::Relaxed));
                        if stopping {
                            this.status = "正在中止比较…".into();
                            cx.notify();
                            return false;
                        }
                        if n > 0 {
                            this.status = match this.content {
                                ContentMode::Quick => format!("后台扫描：{n} 项…").into(),
                                ContentMode::Binary => {
                                    format!("后台扫描 / 二进制校验：{n} 项…").into()
                                }
                                ContentMode::Crc => format!("后台扫描 / CRC 校验：{n} 项…").into(),
                                ContentMode::Sha => {
                                    format!("后台扫描 / SHA-256 校验：{n} 项…").into()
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
                        this.status = format!(
                            "首层已就绪（左 {} 项，右 {} 项），后台继续…",
                            session.left_total, session.right_total
                        )
                        .into();
                        this.session = Some(session);
                        this.apply_pending_expanded();
                        this.rebuild_rows();
                    }
                    Err(err) => {
                        let cancelled = err.contains("取消");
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
                            "已中止比较（已经扫出来的行还留着）".into()
                        } else {
                            format!("无法读取：{err}").into()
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
                                " · 快速档（大小 + 修改时间，没读内容）".to_string()
                            }
                            ContentMode::Binary => {
                                format!(" · 二进制校验 {} 个文件", session.content_read())
                            }
                            ContentMode::Crc => format!(
                                " · CRC 校验 {} 个文件（缓存命中 {}）",
                                session.content_read(),
                                session.content_from_cache()
                            ),
                            ContentMode::Sha => format!(
                                " · SHA-256 校验 {} 个文件（缓存命中 {}）",
                                session.content_read(),
                                session.content_from_cache()
                            ),
                        };
                        this.status = format!(
                            "左 {} 项 / 右 {} 项，{} 毫秒 · 相同 {}，不同 {}，仅左 {}，仅右 {}{}",
                            session.left_total,
                            session.right_total,
                            session.elapsed_ms,
                            stats.same,
                            stats.different,
                            stats.left_only,
                            stats.right_only,
                            mode
                        )
                        .into();
                        // 到扫描上限时明说，别让人以为是目录自己少了（目录骨架是保留的，
                        // 丢的只是超预算的文件）。
                        if session.truncated {
                            this.status = format!(
                                "{} · 已到扫描上限 {} 项，超出预算的文件未列出（目录仍在，可用 FCMP_SCAN_LIMIT 调高）",
                                this.status, limit
                            )
                            .into();
                        }
                        // 扫描清单落盘：下次同一对路径先进来先铺列表，再后台核对。
                        let snap = session.snapshot();
                        this.scan_cache.put(snap);
                        let cache_copy = this.scan_cache.clone();
                        cx.background_executor()
                            .spawn(async move {
                                let _ = cache_copy.save(&scan_cache_path());
                            })
                            .detach();
                        this.session = Some(session);
                        this.apply_pending_expanded();
                        this.rebuild_rows();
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
                                this.status = format!(
                                    "已选 {} 项 · 操作条上的复制 / 移动 / 删除对全部生效",
                                    files.len()
                                )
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
                        let cancelled = err.contains("取消");
                        debug_event(if cancelled {
                            "full-cancelled: 全量扫描被中止"
                        } else {
                            "full-err: 全量扫描失败"
                        });
                        this.status = if cancelled {
                            "已中止比较（已经扫出来的行还留着）".into()
                        } else {
                            format!("扫描失败：{err}").into()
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
        self.status = "正在中止比较…".into();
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
                self.status = format!("{want} 是目录，用鼠标点开即可").into();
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
            self.status = format!("{want} 不在两侧的结果里").into();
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
            self.selected = Some(row.rel.clone());
            self.selected_side = Some(side);
            if !self.expanded.contains(&row.rel) {
                self.expanded.insert(row.rel.clone());
                self.rebuild_rows();
            }
            self.status = format!("{} · 已展开（{} 项）", row.rel, row.children).into();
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
        self.selected_side = Some(side);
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
            self.status = format!("{rel} 在归档里，只能在当前标签里比").into();
            self.open_diff(index, cx);
            return;
        }
        let left = left_root.join(&rel);
        let right = right_root.join(&rel);
        if !(left.is_file() && right.is_file()) {
            // 只在一侧存在：就地打开，缺口那一栏照样看得见，状态行写清楚开的是哪一侧。
            let only = if left.is_file() {
                "左侧"
            } else if right.is_file() {
                "右侧"
            } else {
                "两侧都"
            };
            self.status = format!("{only}有 {rel}，另一侧没有，就地打开").into();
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
            selected: Some(row.name.clone()),
            expanded: Vec::new(),
            blank: false,
        });
        self.active = self.tabs.len() - 1;
        self.reset_compare();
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
        // Ctrl 点加选 / Shift 点整段选：只改多选集合，不展开目录、不打开文件。
        if modifiers.control || modifiers.shift {
            // 左右是两个不同的文件系统：在另一侧点第一下时，多选从头开始。
            if self.multi_side != Some(side) {
                self.multi.clear();
                self.multi_anchor = None;
                self.multi_side = Some(side);
            }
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
            let count = self.multi.len();
            self.status = if count > 1 {
                format!("已选 {count} 项 · 操作条上的复制 / 移动 / 删除对全部生效").into()
            } else {
                format!("已选 {count} 项").into()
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
            self.status = format!(
                "{} · {}（{} 项）",
                row.rel,
                if opened { "已展开" } else { "已收起" },
                row.children
            )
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
        self.status = format!("{} · 双击在新标签里打开对比", row.rel).into();
        cx.notify();
    }

    /// 两个文件直接比：不进目录面板，按扩展名分派到文本 / 表格 / 图片 / 十六进制视图。
    fn open_files(&mut self, left: PathBuf, right: PathBuf, cx: &mut Context<Self>) {
        self.token += 1;
        let token = self.token;
        self.pair = true;
        self.busy = true;
        self.session = None;
        self.rows.clear();
        self.expanded.clear();
        self.editing = None;
        self.overrides.clear();
        self.line_edit = None;
        self.view = View::File;
        self.hex_start = 0;
        self.line_focus = 0;
        self.line_filter = LineFilter::All;
        self.open_gaps.clear();
        self.heat = None;
        self.file = None;
        self.selected = left
            .file_name()
            .map(|name| name.to_string_lossy().to_string());
        self.selected_side = Some(Side::Left);
        self.status = "读取…".into();
        self.persist();
        cx.notify();

        let align = self.align;
        let task = cx.background_executor().spawn(async move {
            fileview::build_sides(
                fileview::SideInput::Local(left),
                fileview::SideInput::Local(right),
                align,
            )
        });
        cx.spawn(async move |this, cx| {
            let view = task.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                this.busy = false;
                this.status = view.summary().into();
                this.file = Some(view);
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
        // 换了文件就把上一份文件的未保存改动丢掉，免得写到别的文件上。
        if self.selected.as_deref() != Some(row.rel.as_str()) {
            self.overrides.clear();
            self.line_edit = None;
        }
        self.selected = Some(row.rel.clone());
        self.view = View::File;
        self.hex_start = 0;
        self.line_focus = 0;
        self.line_filter = LineFilter::All;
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
        let overrides = self.overrides.clone();
        self.status = format!("读取 {rel} …").into();
        self.file = None;
        // 换了文件，上一张热力图作废。
        self.heat = None;
        self.persist();
        cx.notify();

        let token = self.token;
        let align = self.align;
        let task = cx.background_executor().spawn(async move {
            if overrides.is_empty() {
                fileview::build_sides(left, right, align)
            } else {
                fileview::build_edited_sides(left, right, &overrides, align)
            }
        });

        cx.spawn(async move |this, cx| {
            let view = task.await;
            this.update(cx, |this, cx| {
                if this.token != token {
                    return;
                }
                this.status = view.summary().into();
                this.file = Some(view);
                // 跨文件跳过来时，落地就滚到第一处（或最后一处）差异。
                if let Some(forward) = this.jump_after_load.take() {
                    this.line_focus = if forward { usize::MAX } else { 0 };
                    this.jump_line(forward, cx);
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
                // `FCMP_DEBUG_LINE_MENU=1`：直接摆出文件行的右键菜单（截图用）。
                if std::env::var("FCMP_DEBUG_LINE_MENU").is_ok()
                    && let Some(FileView::Lines { diff, .. }) = this.file.as_ref()
                {
                    let first = diff
                        .lines
                        .iter()
                        .position(|line| !matches!(line.kind, LineKind::Same | LineKind::Note));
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
                cx.notify();
            })
            .ok();
        })
        .detach();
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
                    self.status = "没有选中的行".into();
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
                self.status = format!("未知的 FCMP_DEBUG_ARCHIVE：{other}").into();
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
        self.line_focus = pos;
        self.selected_side = Some(side);
        if double {
            self.start_line_edit(diff_ix, side, cx);
        } else {
            cx.notify();
        }
    }

    /// 进入某一行的就地编辑。
    fn start_line_edit(&mut self, diff_ix: usize, side: Side, cx: &mut Context<Self>) {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            self.status = "只有文本视图可以编辑".into();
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
            self.status = "这一行在这一侧没有内容，换一侧编辑，或先在对面添一行".into();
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
        if let Some(pos) = self
            .visible_rows()
            .iter()
            .position(|row| *row == SectionRow::Line(diff_ix))
        {
            self.line_focus = pos;
            self.line_scroll.scroll_to_item(pos, ScrollStrategy::Center);
        }
        self.status = format!(
            "编辑第 {no} 行（{}）· Enter 确认 · Ctrl+Enter 下方插行 · Ctrl+Shift+K 删行 · Ctrl+S 保存",
            if side == Side::Left { "左" } else { "右" }
        )
        .into();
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
        self.overrides
            .of_mut(edit.side)
            .insert(no, edit.text.clone());
        self.refresh_edited(cx);
        self.status = format!(
            "第 {no} 行已改（未保存 {} 行）· Ctrl+S 写回",
            self.overrides.len()
        )
        .into();
        cx.notify();
    }

    /// 换一种对齐算法：标准 → Myers → Patience → 标准，然后把当前文件按新算法重算。
    fn cycle_align(&mut self, cx: &mut Context<Self>) {
        self.align = match self.align {
            Align::Standard => Align::Myers,
            Align::Myers => Align::Patience,
            Align::Patience => Align::Standard,
        };
        self.status = format!("对齐算法：{}", self.align.label()).into();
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

    /// 改动只在内存里：把改动套进去重新对齐一遍，界面立刻反应。
    fn refresh_edited(&mut self, cx: &mut Context<Self>) {
        let Some(rel) = self.selected.clone() else {
            return;
        };
        let overrides = self.overrides.clone();
        let (left, right) = self.side_inputs(&rel);
        let view = match (left, right) {
            (Some(left), Some(right)) => {
                fileview::build_edited_sides(left, right, &overrides, self.align)
            }
            _ => return,
        };
        self.status = view.summary().into();
        self.file = Some(view);
        self.open_gaps.clear();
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

    /// Ctrl+S：把两侧的改动按行号写回各自文件（目录直接写，归档成员整份换）。
    fn save_edits(&mut self, cx: &mut Context<Self>) {
        if self.overrides.is_empty() {
            self.status = "没有要保存的修改".into();
            cx.notify();
            return;
        }
        // 「两个文件直接比」：改动直接按行号写回这两个文件。
        if self.pair {
            let backup = std::env::temp_dir().join("fcmp-undo");
            let mut saved = Vec::new();
            let mut failed = Vec::new();
            for (side, path) in [
                (Side::Left, PathBuf::from(self.left_path.trim())),
                (Side::Right, PathBuf::from(self.right_path.trim())),
            ] {
                let changes = self.overrides.of(side).clone();
                if changes.is_empty() {
                    continue;
                }
                let name = if side == Side::Left { "左" } else { "右" };
                match edit::save(&path, &changes, &backup) {
                    Ok(count) if count > 0 => saved.push(format!("{name} {count} 行")),
                    Ok(_) => {}
                    Err(err) => failed.push(format!("{name}：{err}")),
                }
            }
            self.overrides.clear();
            self.line_edit = None;
            if !failed.is_empty() {
                self.status = format!("保存失败：{}", failed.join("；")).into();
                cx.notify();
                return;
            }
            self.status = format!("已保存（{}）", saved.join("，")).into();
            self.open_files(
                PathBuf::from(self.left_path.trim()),
                PathBuf::from(self.right_path.trim()),
                cx,
            );
            return;
        }
        let (Some(session), Some(rel)) = (self.session.as_ref(), self.selected.clone()) else {
            return;
        };
        let left = PathBuf::from(&session.left_label);
        let right = PathBuf::from(&session.right_label);
        let backup = std::env::temp_dir().join("fcmp-undo");
        let mut saved = Vec::new();
        let mut failed = Vec::new();
        let mut jobs = Vec::new();
        for (side, base) in [(Side::Left, &left), (Side::Right, &right)] {
            let changes = self.overrides.of(side).clone();
            if changes.is_empty() {
                continue;
            }
            let name = if side == Side::Left { "左" } else { "右" };
            if archive_ops::is_archive(base) {
                // 归档成员：读出原字节 → 套改动 → 整份写回成员。
                match archive_ops::read_any_entry(base, &rel)
                    .and_then(|bytes| edit::patched_bytes(&bytes, &changes))
                {
                    Ok((_, 0)) => {}
                    Ok((bytes, count)) => {
                        saved.push(format!("{name} {count} 行"));
                        jobs.push(Job::WriteMember {
                            target: base.clone(),
                            rel: rel.clone(),
                            bytes,
                        });
                    }
                    Err(err) => failed.push(format!("{name}：{err}")),
                }
            } else {
                match edit::save(&base.join(&rel), &changes, &backup) {
                    Ok(count) if count > 0 => saved.push(format!("{name} {count} 行")),
                    Ok(_) => {}
                    Err(err) => failed.push(err),
                }
            }
        }
        self.overrides.clear();
        self.line_edit = None;
        if !failed.is_empty() {
            self.status = format!("保存失败：{}", failed.join("；")).into();
            cx.notify();
            return;
        }
        if !jobs.is_empty() {
            self.start_jobs(
                jobs,
                format!("保存到归档（{}）", saved.join("，")),
                Some(rel),
                cx,
            );
            return;
        }
        if let Some(index) = self.cursor_index() {
            self.open_diff(index, cx);
        }
        self.status = format!(
            "已保存：{} · 原文备份在 %TEMP%\\fcmp-undo",
            saved.join("，")
        )
        .into();
        cx.notify();
    }

    /// 丢掉未保存的改动。
    fn discard_edits(&mut self, cx: &mut Context<Self>) {
        if self.overrides.is_empty() {
            return;
        }
        self.overrides.clear();
        self.line_edit = None;
        if let Some(index) = self.cursor_index() {
            self.open_diff(index, cx);
        }
        self.status = "已放弃未保存的改动".into();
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

    /// 有归档写作业在跑或等着跑。
    fn archive_busy(&self) -> bool {
        self.archive_run.is_some() || !self.archive_queue.is_empty()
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
            self.status = "上一件归档写入还没结束，稍等".into();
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
            self.status = format!("无法备份归档，未写入：{err}").into();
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
        self.status = format!("{label}：准备写入…").into();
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
                slot.stage = if result.is_ok() { "完成" } else { "失败" }.to_string();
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
        let run = self.archive_run.take().expect("run 刚检查过");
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
                self.status = format!("{}失败：{err}", run.label).into();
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
            self.status = format!("{label}：完成（Ctrl+Z 整份退回）").into();
            self.start_scan(cx);
        } else {
            self.next_job(cx);
        }
        true
    }

    /// 「取消」：当前这件立刻停（引擎会把临时容器丢掉，原归档不动），后面排队的一并撤掉。
    fn cancel_archive(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = self.archive_run.as_ref() {
            run.cancel.store(true, Ordering::SeqCst);
        }
        self.archive_queue.clear();
        self.status = "正在取消归档写入…（原归档不会改动）".into();
        cx.notify();
    }

    /// 操作条上的进度条与「取消」。
    fn archive_progress(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(run) = self.archive_run.as_ref() else {
            return div().into_any_element();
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
            .child(
                div()
                    .w(px(120.0))
                    .h(px(6.0))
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
                    .text_xs()
                    .text_color(rgb(FG))
                    .child(SharedString::from(format!(
                        "{stage} {done}/{total} {percent}% · {elapsed:.1}s"
                    ))),
            )
            .child(
                div()
                    .id("archive-cancel")
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(0xe0a55c))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child("取消")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| this.cancel_archive(cx)),
                    ),
            )
            .into_any_element()
    }

    /// 复制 / 移动一批行：归档侧变成作业，磁盘侧当场做。
    /// 返回（要排的作业，失败说明）。
    fn transfer_plan(
        &mut self,
        from: Side,
        to: Side,
        rels: &[String],
        move_it: bool,
    ) -> (Vec<Job>, Vec<String>) {
        let (Some(from_base), Some(to_base)) = (self.base(from), self.base(to)) else {
            return (Vec::new(), vec!["还没有扫描结果".to_string()]);
        };
        let mut jobs = Vec::new();
        let mut errors = Vec::new();
        let from_archive = archive_ops::is_archive(&from_base);
        let to_archive = archive_ops::is_archive(&to_base);
        // 两边都是真实目录：还用原来的复制 / 移动（各记一条撤销）。
        if !from_archive && !to_archive {
            for rel in rels {
                let outcome = if move_it {
                    self.ops.move_entry(&from_base, &to_base, rel)
                } else {
                    self.ops.copy(&from_base, &to_base, rel, "复制")
                };
                if let Err(err) = outcome {
                    errors.push(format!("{rel}：{err}"));
                }
            }
            return (jobs, errors);
        }
        // 只搬真正存在的那几项。
        let real: Vec<String> = rels
            .iter()
            .filter(|rel| self.side_has(&from_base, rel))
            .cloned()
            .collect();
        if real.is_empty() {
            return (jobs, vec!["这些行在来源侧都不存在".to_string()]);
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
        (jobs, errors)
    }

    /// 当前要显示的行：分段视图下是「差异行 + 折叠段」，只看某类时就是纯行下标。
    /// 三方合并：读三份文本，逐行做三方合并，冲突等人定。
    fn run_merge(&mut self, cx: &mut Context<Self>) {
        let base = self.merge_base.trim().to_string();
        let left = self.merge_left.trim().to_string();
        let right = self.merge_right.trim().to_string();
        if base.is_empty() || left.is_empty() || right.is_empty() {
            self.status = "基准、左、右三份文件都要填".into();
            cx.notify();
            return;
        }
        let read = |path: &str| -> Result<fc_core::TextFile, String> {
            fc_core::TextFile::open(std::path::Path::new(path))
                .map_err(|err| format!("{path}：{err}"))
        };
        let (base_file, left_file, right_file) = match (read(&base), read(&left), read(&right)) {
            (Ok(base), Ok(left), Ok(right)) => (base, left, right),
            (Err(err), _, _) | (_, Err(err), _) | (_, _, Err(err)) => {
                self.status = format!("读取失败：{err}").into();
                cx.notify();
                return;
            }
        };

        let result = fc_core::merge::merge(&base_file, &left_file, &right_file);
        self.status = format!(
            "基准 {} 行 / 左 {} 行 / 右 {} 行 · 左 {} 处改动，右 {} 处改动 · {}",
            result.base_lines,
            result.left_lines,
            result.right_lines,
            result.left_changes,
            result.right_changes,
            if result.conflicts == 0 {
                "无冲突".to_string()
            } else {
                format!("{} 处冲突", result.conflicts)
            }
        )
        .into();
        self.merge = Some(MergeOut {
            choices: vec![fc_core::merge::CHOICE_MARKERS; result.conflicts],
            result,
        });
        self.view = View::Merge;
        self.merge_focus = None;
        cx.notify();
    }

    fn merge_path_mut(&mut self, index: usize) -> &mut String {
        match index {
            0 => &mut self.merge_base,
            1 => &mut self.merge_left,
            _ => &mut self.merge_right,
        }
    }

    /// 某个冲突改主意了。
    fn merge_choice(&mut self, conflict: usize, choice: u8, cx: &mut Context<Self>) {
        let Some(merge) = self.merge.as_mut() else {
            return;
        };
        if let Some(slot) = merge.choices.get_mut(conflict) {
            *slot = choice;
        }
        if let Some(merge) = self.merge.as_ref() {
            let open = merge.open_conflicts();
            self.status = if open == 0 {
                "所有冲突都定了，可以保存合并结果".into()
            } else {
                format!("还有 {open} 处冲突没定").into()
            };
        }
        cx.notify();
    }

    /// 把合并结果另存为一个新文件（不覆盖任何一侧，避免手滑）。
    fn save_merge(&mut self, cx: &mut Context<Self>) {
        let Some(merge) = self.merge.as_ref() else {
            self.status = "先点「开始合并」".into();
            cx.notify();
            return;
        };
        let text = fc_core::merge::render(&merge.result, &merge.choices);
        let default_name = std::path::Path::new(self.merge_left.trim())
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "merged.txt".to_string());
        let Some(path) = rfd::FileDialog::new()
            .set_title("保存合并结果")
            .set_file_name(&default_name)
            .save_file()
        else {
            return;
        };
        self.status = match std::fs::write(&path, text) {
            Ok(_) => format!("合并结果已保存到 {}", path.display()).into(),
            Err(err) => format!("保存失败：{err}").into(),
        };
        cx.notify();
    }

    /// 合并页的一个路径框：点一下进入输入状态。
    fn merge_field(&self, index: usize, value: &str, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.merge_focus == Some(index);
        let shown = if value.trim().is_empty() {
            "选择文件…".to_string()
        } else {
            value.to_string()
        };
        let color = if value.trim().is_empty() { DIM } else { FG };
        div()
            .id(SharedString::from(format!("merge-field-{index}")))
            .flex()
            .w(px(MERGE_FIELD_W))
            .flex_shrink_0()
            .min_w_0()
            .items_center()
            .px_2()
            .py_1p5()
            .rounded_md()
            .border_1()
            .border_color(rgb(if focused { ACCENT } else { BORDER }))
            .bg(rgb(if focused { FIELD_ACTIVE } else { FIELD }))
            .text_sm()
            .text_color(rgb(color))
            .overflow_hidden()
            .whitespace_nowrap()
            .child(SharedString::from(shown))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.merge_focus = Some(index);
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// 合并页的「选文件」小按钮。
    fn merge_pick(
        &self,
        index: usize,
        id: &'static str,
        title: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        icon_button(
            "📄",
            id,
            true,
            move |this: &mut Self, cx: &mut Context<Self>| {
                let Some(path) = rfd::FileDialog::new().set_title(title).pick_file() else {
                    return;
                };
                *this.merge_path_mut(index) = path.display().to_string();
                this.merge_focus = None;
                this.status = "三份文件都选好后点「开始合并」".into();
                cx.notify();
            },
            cx,
        )
    }

    /// 合并页顶部的三个路径框：基准 / 左 / 右。
    fn merge_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let base_field = self.merge_field(0, &self.merge_base, cx);
        let base_pick = self.merge_pick(0, "pick-base", "选择基准文件", cx);
        let left_field = self.merge_field(1, &self.merge_left, cx);
        let left_pick = self.merge_pick(1, "pick-merge-left", "选择左侧文件", cx);
        let right_field = self.merge_field(2, &self.merge_right, cx);
        let right_pick = self.merge_pick(2, "pick-merge-right", "选择右侧文件", cx);

        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BG))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(div().w(px(30.0)).child("基准"))
                    .child(base_field)
                    .child(base_pick),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(div().w(px(30.0)).child("左"))
                    .child(left_field)
                    .child(left_pick)
                    .child(right_field)
                    .child(right_pick)
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("merge-run")
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(0xffffff))
                            .cursor_pointer()
                            .child("开始合并")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, _window, cx| this.run_merge(cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 三方合并的主区域：一块一块往下排，冲突块带四个选择按钮。
    fn merge_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let bar = self.merge_bar(cx);
        let Some(merge) = self.merge.as_ref() else {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .min_w_0()
                .overflow_hidden()
                .child(bar)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(rgb(DIM))
                        .child("填好基准、左、右三份文件后点「开始合并」"),
                )
                .into_any_element();
        };

        let line = |text: &str, color: u32, bg: u32| -> AnyElement {
            div()
                .w_full()
                .px_2()
                .bg(rgb(bg))
                .text_xs()
                .text_color(rgb(color))
                .whitespace_nowrap()
                .overflow_hidden()
                .child(SharedString::from(if text.is_empty() {
                    " ".to_string()
                } else {
                    text.to_string()
                }))
                .into_any_element()
        };

        let mut blocks: Vec<AnyElement> = Vec::new();
        for block in merge.result.blocks.iter() {
            match block.kind {
                fc_core::merge::MergeKind::Clean => {
                    let shown = block.base.len().min(MERGE_PREVIEW);
                    let mut items: Vec<AnyElement> = block.base[..shown]
                        .iter()
                        .map(|text| line(text, SAME, PANEL))
                        .collect();
                    if block.base.len() > shown {
                        items.push(line(
                            &format!("⋯ 还有 {} 行相同内容", block.base.len() - shown),
                            0x5c6472,
                            0x181b21,
                        ));
                    }
                    blocks.push(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .py_0p5()
                            .border_b_1()
                            .border_color(rgb(0x1f232a))
                            .children(items)
                            .into_any_element(),
                    );
                }
                fc_core::merge::MergeKind::Left | fc_core::merge::MergeKind::Right => {
                    let (lines, color, bg) = if block.kind == fc_core::merge::MergeKind::Left {
                        (&block.left, FG, 0x17251b)
                    } else {
                        (&block.right, FG, 0x141f30)
                    };
                    let mut items: Vec<AnyElement> = vec![
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py_0p5()
                            .text_xs()
                            .text_color(rgb(if block.kind == fc_core::merge::MergeKind::Left {
                                RIGHT_ONLY
                            } else {
                                MINOR
                            }))
                            .child(SharedString::from(
                                if block.kind == fc_core::merge::MergeKind::Left {
                                    "仅左侧改动"
                                } else {
                                    "仅右侧改动"
                                },
                            ))
                            .into_any_element(),
                    ];
                    items.extend(lines.iter().map(|text| line(text, color, bg)));
                    blocks.push(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .py_0p5()
                            .children(items)
                            .into_any_element(),
                    );
                }
                fc_core::merge::MergeKind::Conflict => {
                    let number = block.conflict.unwrap_or(0);
                    let choice = merge
                        .choices
                        .get(number)
                        .copied()
                        .unwrap_or(fc_core::merge::CHOICE_MARKERS);
                    let chip = |label: &'static str, value: u8| -> AnyElement {
                        let on = choice == value;
                        div()
                            .id(SharedString::from(format!("merge-c{number}-{value}")))
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(if on { ACCENT } else { BORDER }))
                            .bg(rgb(if on { FIELD_ACTIVE } else { 0x00000000 }))
                            .text_color(rgb(if on { FG } else { DIM }))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(FIELD)))
                            .child(label)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _event, _window, cx| {
                                    this.merge_choice(number, value, cx)
                                }),
                            )
                            .into_any_element()
                    };
                    let pane = |title: &'static str,
                                lines: &[String],
                                bg: u32,
                                color: u32|
                     -> AnyElement {
                        let body = if lines.is_empty() {
                            "‹空›".to_string()
                        } else {
                            lines.join("\n")
                        };
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .rounded_sm()
                            .bg(rgb(bg))
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .text_xs()
                                    .text_color(rgb(color))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .pb_1()
                                    .text_xs()
                                    .text_color(rgb(FG))
                                    .child(SharedString::from(body)),
                            )
                            .into_any_element()
                    };

                    blocks.push(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .gap_1()
                            .px_2()
                            .py_1()
                            .border_t_1()
                            .border_b_1()
                            .border_color(rgb(0x3a2a2c))
                            .bg(rgb(0x1a1518))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_xs()
                                    .child(
                                        div().text_color(rgb(LEFT_ONLY)).child(SharedString::from(
                                            format!("冲突 {}", number + 1),
                                        )),
                                    )
                                    .child(chip("用左", fc_core::merge::CHOICE_LEFT))
                                    .child(chip("用右", fc_core::merge::CHOICE_RIGHT))
                                    .child(chip("用基准", fc_core::merge::CHOICE_BASE))
                                    .child(chip("留标记", fc_core::merge::CHOICE_MARKERS)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(pane("左", &block.left, 0x17251b, RIGHT_ONLY))
                                    .child(pane("基准", &block.base, 0x1d1f24, SAME))
                                    .child(pane("右", &block.right, 0x141f30, MINOR)),
                            )
                            .into_any_element(),
                    );
                }
            }
        }

        let open = merge.open_conflicts();
        let summary = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(rgb(BORDER))
            .text_xs()
            .text_color(rgb(DIM))
            .child(SharedString::from(format!(
                "基准 {} 行 · 左 {} 行 · 右 {} 行 · 左 {} 处改动 · 右 {} 处改动",
                merge.result.base_lines,
                merge.result.left_lines,
                merge.result.right_lines,
                merge.result.left_changes,
                merge.result.right_changes
            )))
            .child(if merge.result.conflicts == 0 {
                div()
                    .text_color(rgb(RIGHT_ONLY))
                    .child("无冲突")
                    .into_any_element()
            } else {
                div()
                    .text_color(rgb(LEFT_ONLY))
                    .child(SharedString::from(format!(
                        "{} 处冲突",
                        merge.result.conflicts
                    )))
                    .into_any_element()
            })
            .child(if open > 0 {
                div()
                    .child(SharedString::from(format!("还有 {open} 处未定")))
                    .into_any_element()
            } else {
                div().into_any_element()
            })
            .child(div().flex_1())
            .child(
                div()
                    .id("merge-save")
                    .px_3()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_color(rgb(FG))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                    .child("保存合并结果…")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| this.save_merge(cx)),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(bar)
            .child(summary)
            .child(
                div()
                    .id("merge-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(blocks),
            )
            .into_any_element()
    }

    fn visible_rows(&self) -> Vec<SectionRow> {
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return Vec::new();
        };
        if self.line_filter != LineFilter::All {
            return diff
                .lines
                .iter()
                .enumerate()
                .filter(|(_, line)| self.line_filter.matches(line.kind))
                .map(|(ix, _)| SectionRow::Line(ix))
                .collect();
        }
        if !self.sections_on {
            return (0..diff.lines.len()).map(SectionRow::Line).collect();
        }
        model::sections(&diff.lines, SECTION_CONTEXT, &self.open_gaps)
    }

    /// 跳上一处 / 下一处差异（在当前可见行里找），并把它滚进视野。
    fn jump_line(&mut self, forward: bool, cx: &mut Context<Self>) {
        let rows = self.visible_rows();
        if rows.is_empty() {
            return;
        }
        let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
            return;
        };
        let is_diff = |row: SectionRow| match row {
            SectionRow::Line(ix) => diff.lines.get(ix).is_some_and(|l| l.kind != LineKind::Same),
            SectionRow::Gap { .. } => false,
        };
        let from = self.line_focus.min(rows.len().saturating_sub(1));
        let hit = if forward {
            (from + 1..rows.len())
                .find(|pos| is_diff(rows[*pos]))
                .or_else(|| (0..rows.len()).find(|pos| is_diff(rows[*pos])))
        } else {
            (0..from)
                .rev()
                .find(|pos| is_diff(rows[*pos]))
                .or_else(|| (0..rows.len()).rev().find(|pos| is_diff(rows[*pos])))
        };
        match hit {
            Some(pos) => {
                self.line_focus = pos;
                self.line_scroll.scroll_to_item(pos, ScrollStrategy::Center);
                let label = match rows[pos] {
                    SectionRow::Line(ix) => format!("第 {} 行", ix + 1),
                    SectionRow::Gap { .. } => "差异处".to_string(),
                };
                self.status = label.into();
                cx.notify();
            }
            // 这一份文件看完了：接着跳到下一对 / 上一对「有差异的文件」。
            None => self.jump_next_file(forward, cx),
        }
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
            self.status = "没有其它有差异的文件了".into();
            cx.notify();
            return;
        };
        let rel = self.rows[index].rel.clone();
        self.jump_after_load = Some(forward);
        self.status = format!("跳到 {} · {rel}", if forward { "下一个" } else { "上一个" }).into();
        self.open_diff(index, cx);
    }

    /// 展开一段折叠掉的相同行。
    fn open_gap(&mut self, start: usize, cx: &mut Context<Self>) {
        if self.open_gaps.insert(start) {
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

    /// 折叠掉的一串相同行：一条窄条，点一下原地展开。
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
            .child(SharedString::from(format!("⋯ {len} 行相同，点击展开")))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| this.open_gap(start, cx)),
            )
            .into_any_element()
    }

    /// 整份文件复制到对侧（文件工具栏的「整文件左右复制」）。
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
                "复制到右侧"
            } else {
                "复制到左侧"
            };
            return match std::fs::copy(&from, &to) {
                Ok(_) => {
                    self.status = format!("{label}：{}", to.display()).into();
                    self.overrides.clear();
                    self.open_files(
                        PathBuf::from(self.left_path.trim()),
                        PathBuf::from(self.right_path.trim()),
                        cx,
                    );
                }
                Err(err) => {
                    self.status = format!("复制失败：{err}").into();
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
            self.status = "还没有扫描结果".into();
            cx.notify();
            return;
        };
        let label = if to_right {
            "复制到右侧"
        } else {
            "复制到左侧"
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
                        match std::fs::write(&path, bytes) {
                            Ok(()) => {
                                self.status = format!("{label}：{}", path.display()).into();
                                self.preselect = Some(rel);
                                self.start_scan(cx);
                            }
                            Err(err) => {
                                self.status = format!("复制失败：{err}").into();
                                cx.notify();
                            }
                        }
                    }
                }
                Err(err) => {
                    self.status = format!("复制失败：{err}").into();
                    cx.notify();
                }
            }
            return;
        }
        match self.ops.copy(&from, &to, &rel, label) {
            Ok(message) => {
                self.status = message.into();
                self.preselect = Some(rel);
                self.start_scan(cx);
            }
            Err(err) => {
                self.status = format!("复制失败：{err}").into();
                cx.notify();
            }
        }
    }

    /// 重新读取当前文件（外部改动后手动刷新）。
    fn refresh_file(&mut self, cx: &mut Context<Self>) {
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
                        .map(|view| view.summary())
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
                    this.status = "这一侧后面没有更多差异了".into();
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
            self.selected_side = Some(side);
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
        self.status = "输入新文件夹名称，回车确定，Esc 取消".into();
        cx.notify();
    }

    /// F2 / 操作条「重命名」：给选中行改名，只改它所在的那一侧。
    /// `side` 明确给定时就只改那一侧，不再「这一侧没有就换另一侧」。
    fn open_rename(&mut self, side: Option<Side>, cx: &mut Context<Self>) {
        let Some(rel) = self.selected.clone() else {
            self.status = "先选中一行再重命名".into();
            cx.notify();
            return;
        };
        if let Some(side) = side {
            self.selected_side = Some(side);
        }
        let Some(side) = side.or_else(|| self.write_side(&rel)) else {
            self.status = "还没有比较目录".into();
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
        self.status = "改名后回车确定，Esc 取消".into();
        cx.notify();
    }

    /// 回收站删除：只删 `side` 这一侧（右键点的是哪边就删哪边），不进撤销栈，
    /// 资源管理器里可以还原；归档成员没有回收站，直接删（可撤销）。
    fn recycle_rows(&mut self, rels: &[String], side: Side, cx: &mut Context<Self>) {
        let mut done = 0usize;
        let mut errors = Vec::new();
        let mut jobs = Vec::new();
        let where_ = if side == Side::Left {
            "左侧"
        } else {
            "右侧"
        };
        for rel in rels {
            let Some(base) = self.base(side) else {
                errors.push(format!("{where_}还没有目录"));
                continue;
            };
            if !self.side_has(&base, rel) {
                errors.push(format!("{where_}没有 {rel}"));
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
                Ok(_) => done += 1,
                Err(err) => errors.push(format!("{rel}：{err}")),
            }
        }
        if !jobs.is_empty() {
            // 归档成员删掉后没有回收站，但能 Ctrl+Z。
            let keep = rels.first().cloned();
            self.start_jobs(jobs, format!("删除归档内 {} 项", rels.len()), keep, cx);
            return;
        }
        if errors.is_empty() {
            self.status = format!("已把 {done} 项移入回收站").into();
        } else {
            self.status = format!("回收站：完成 {done} 项；{}", errors.join("；")).into();
        }
        self.multi.clear();
        self.multi_anchor = None;
        self.start_scan(cx);
    }

    /// 输入弹窗回车：真的去建目录或改名；归档侧变成作业。
    fn commit_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let text = prompt.text.trim().to_string();
        if text.is_empty() {
            self.status = "名称不能为空".into();
            self.prompt = Some(prompt);
            cx.notify();
            return;
        }
        let outcome: Result<(String, Option<String>), String> = match prompt.kind {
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
                                return Err(format!("{parent} 不是目录"));
                            }
                            if archive_ops::tree_exists(&base, &new_rel)? {
                                return Err(format!("{new_rel} 已经存在"));
                            }
                            self.start_jobs(
                                vec![Job::Mkdir {
                                    target: base.clone(),
                                    rel: new_rel.clone(),
                                }],
                                "新建文件夹".to_string(),
                                Some(new_rel.clone()),
                                cx,
                            );
                            Ok((format!("正在新建 {new_rel} …"), Some(new_rel)))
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
                    None => Err("还没有比较目录".to_string()),
                }
            }
            PromptKind::Rename { rel, side } => self
                .base(side)
                .ok_or_else(|| "还没有比较目录".to_string())
                .and_then(|base| {
                    if archive_ops::is_archive(&base) {
                        let new_rel = archive_ops::renamed_rel(&rel, &text)?;
                        if archive_ops::tree_exists(&base, &new_rel)? {
                            return Err(format!("{new_rel} 已经存在"));
                        }
                        self.start_jobs(
                            vec![Job::Rename {
                                target: base.clone(),
                                from: rel.clone(),
                                to: new_rel.clone(),
                            }],
                            "重命名".to_string(),
                            Some(new_rel.clone()),
                            cx,
                        );
                        return Ok((format!("正在重命名 {rel} → {new_rel} …"), Some(new_rel)));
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
                self.status = format!("操作失败：{err}").into();
                cx.notify();
            }
        }
    }

    /// 输入弹窗本体：居中一个小面板，一个输入框加两个按钮。
    fn prompt_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(prompt) = self.prompt.as_ref() else {
            return div().into_any_element();
        };
        let title = match &prompt.kind {
            PromptKind::NewFolder { parent } => {
                if parent.is_empty() {
                    SharedString::from("新建文件夹（在根目录）")
                } else {
                    SharedString::from(format!("新建文件夹（在 {parent} 下）"))
                }
            }
            PromptKind::Rename { rel, .. } => SharedString::from(format!("重命名 {rel}")),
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
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(rgb(DIM))
                                    .child("回车确定 · Esc 取消 · 名称不能带 \\ / : * ? \" < > |"),
                            )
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
                                    .child("取消")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.prompt = None;
                                            this.status = "已取消".into();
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
                                    .child("确定")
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
            Action::CopyToRight | Action::CopyToLeft => "复制",
            Action::MoveToRight | Action::MoveToLeft => "移动",
            _ => "删除",
        };
        let mut jobs: Vec<Job> = Vec::new();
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
                let (mut planned, mut plan_errors) = self.transfer_plan(from, to, rels, move_it);
                jobs.append(&mut planned);
                errors.append(&mut plan_errors);
                if jobs.is_empty() && errors.is_empty() {
                    done = rels.len();
                }
            }
            Action::Delete => {
                // 批量删除也只动选中那一侧（r36）。
                let side = self.selected_side.unwrap_or(Side::Left);
                let where_ = if side == Side::Left {
                    "左侧"
                } else {
                    "右侧"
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
                        errors.push(format!("{where_}没有 {rel}"));
                    }
                }
                if !hits.is_empty() {
                    if archive {
                        jobs.push(Job::Remove {
                            target: base,
                            rels: hits,
                        });
                    } else {
                        for rel in hits {
                            match self.ops.delete(&base, &rel) {
                                Ok(_) => done += 1,
                                Err(err) => errors.push(format!("{rel}：{err}")),
                            }
                        }
                    }
                }
            }
            Action::Preview => {}
        }
        self.multi.clear();
        self.multi_anchor = None;
        if !jobs.is_empty() {
            self.start_jobs(jobs, format!("批量{name} {} 项", rels.len()), keep, cx);
            return;
        }
        self.preselect = keep;
        self.status = if errors.is_empty() {
            format!("批量{name}完成 {done} 项（Ctrl+Z 逐条撤销）").into()
        } else {
            format!(
                "批量{name}完成 {done} 项，失败 {} 项：{}",
                errors.len(),
                errors.join("；")
            )
            .into()
        };
        self.start_scan(cx);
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
        let name = if move_it { "移动" } else { "复制" };
        let (mut jobs, errors) = self.transfer_plan(from, to, &rels, move_it);
        if !errors.is_empty() {
            self.status = format!("{name}失败：{}", errors.join("；")).into();
            cx.notify();
            return;
        }
        if jobs.is_empty() {
            self.preselect = keep;
            self.status = format!("{name}完成 {} 项（Ctrl+Z 逐条撤销）", rels.len()).into();
            self.start_scan(cx);
            return;
        }
        self.multi.clear();
        self.multi_anchor = None;
        let label = format!("{name}到归档");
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
            self.status = "先选中一行".into();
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
                    "左侧"
                } else {
                    "右侧"
                };
                if base.as_os_str().is_empty() || !self.side_has(&base, &rel) {
                    Err(format!("{where_}没有 {rel}"))
                } else if archive_ops::is_archive(&base) {
                    self.multi.clear();
                    self.multi_anchor = None;
                    self.start_jobs(
                        vec![Job::Remove {
                            target: base,
                            rels: vec![rel.clone()],
                        }],
                        "删除".to_string(),
                        Some(rel.clone()),
                        cx,
                    );
                    return;
                } else {
                    self.ops
                        .delete(&base, &rel)
                        .map(|_| format!("已删除{where_} {rel}（Ctrl+Z 撤销）"))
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
                                this.status = format!("预览 {rel}").into();
                                this.preview = Some(Box::new(preview));
                            }
                            Err(err) => this.status = format!("预览失败：{err}").into(),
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
                self.status = format!("操作失败：{err}").into();
                cx.notify();
            }
        }
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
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

    /// 重做刚刚撤销的一步：路径回到撤销前的样子。
    fn redo(&mut self, cx: &mut Context<Self>) {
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

    /// 某一行的绝对路径：优先取存在的一侧。
    fn abs_path(&self, rel: &str) -> Option<PathBuf> {
        let left = self.base(Side::Left)?.join(rel);
        if left.exists() {
            return Some(left);
        }
        let right = self.base(Side::Right)?.join(rel);
        right.exists().then_some(right)
    }

    /// 复制路径：一行就一行，多选就一次全给，一行一条（Windows 换行），
    /// 并且严格按「点的是哪一侧」拼：左边点出来的是左边那棵树的路径。
    fn copy_paths(&mut self, rels: &[String], side: Side, cx: &mut Context<Self>) {
        let label = match side {
            Side::Left => "左侧",
            Side::Right => "右侧",
        };
        let Some(base) = self.base(side) else {
            self.status = format!("{label}还没有根目录").into();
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
            self.status = format!("{label}这些行在磁盘上已经不存在，没有可复制的路径").into();
            return cx.notify();
        }
        let text = lines.join("\r\n");
        let count = lines.len();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status = if count > 1 {
            format!("已复制{label} {count} 条路径").into()
        } else if missing > 0 {
            format!("已复制路径 {}（{} 行在{label}已不存在）", lines[0], missing).into()
        } else {
            format!("已复制路径 {}", lines[0]).into()
        };
        cx.notify();
    }

    /// 排除：把这一行（或多选整批）写成过滤框里的一条排除规则，目录 / 文件立刻从
    /// 比较结果里消失；规则原文就在过滤框里，点开删掉就恢复。
    fn exclude_rows(&mut self, rels: &[String], cx: &mut Context<Self>) {
        let mut added = 0usize;
        for rel in rels {
            // 锚定根目录的整条路径；空格在过滤语法里是分隔符，用 `?`（任意单字符）顶掉，语义不变。
            let token = format!("/{}", rel.replace('\\', "/").replace(' ', "?"));
            let exists = self
                .filter_text
                .split([' ', ',', ';', '\t', '\n'])
                .any(|one| one.trim() == token);
            if exists {
                continue;
            }
            if !self.filter_text.is_empty() && !self.filter_text.ends_with(' ') {
                self.filter_text.push(' ');
            }
            self.filter_text.push_str(&token);
            added += 1;
        }
        if added == 0 {
            self.status = "这些项已经被排除了".into();
            return cx.notify();
        }
        // 排除是从比较结果里拿掉，不需要重新扫盘。
        self.rebuild_rows();
        self.status = format!(
            "已排除 {added} 项（过滤框里多了 {} 条排除规则，点开过滤框删掉即恢复）",
            added
        )
        .into();
        cx.notify();
    }

    /// 右键点在行上：选中它并弹出菜单。
    fn open_menu(&mut self, index: usize, side: Side, x: f32, y: f32, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        // 点在哪儿就以哪儿为准：选中行、选中侧、菜单内容全都跟着这一侧走。
        self.selected = Some(row.rel.clone());
        self.selected_side = Some(side);
        // 右键点在多选之外的行上，多选就收回这一行；点在多选之内则保留整批。
        if self.multi_side != Some(side) || !self.multi.iter().any(|one| one == &row.rel) {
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
                if menu.is_dir {
                    self.toggle_dir(&rel, cx);
                } else if let Some(index) = self.rows.iter().position(|row| row.rel == rel) {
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
            MenuAction::Delete => return self.run_op(Action::Delete, cx),
            MenuAction::Recycle => {
                let rels = if self.selected.as_deref() == Some(rel.as_str()) {
                    self.batch_rels()
                } else {
                    vec![rel.clone()]
                };
                return self.recycle_rows(&rels, menu.side, cx);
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
            MenuAction::Exclude => {
                let rels = if self.multi.len() > 1 && self.multi.iter().any(|one| one == &rel) {
                    self.batch_rels()
                } else {
                    vec![rel.clone()]
                };
                return self.exclude_rows(&rels, cx);
            }
            MenuAction::Reveal => match self.abs_path(&rel) {
                Some(path) => {
                    cx.reveal_path(&path);
                    self.status = format!("已在资源管理器中定位 {rel}").into();
                }
                None => self.status = "找不到这一行的路径".into(),
            },
            MenuAction::PickLeft => match self.abs_path(&rel) {
                Some(path) => {
                    let text = path.to_string_lossy().to_string();
                    self.status = format!("已选为左侧：{text}；再右键另一行「与此比较」").into();
                    self.pending_left = Some(text);
                }
                None => self.status = "找不到这一行的路径".into(),
            },
            MenuAction::CompareWith => match (self.pending_left.clone(), self.abs_path(&rel)) {
                (Some(left), Some(right)) => {
                    let right = right.to_string_lossy().to_string();
                    self.sync_tab();
                    self.tabs.push(Tab {
                        left: left.clone(),
                        right: right.clone(),
                        selected: None,
                        expanded: Vec::new(),
                        blank: false,
                    });
                    self.active = self.tabs.len() - 1;
                    self.reset_compare();
                    self.left_path = left;
                    self.right_path = right;
                    self.preselect = None;
                    self.pending_left = None;
                    self.start_scan(cx);
                    return;
                }
                _ => self.status = "先对另一行选「选为左侧比较」".into(),
            },
        }
        cx.notify();
    }

    /// 空格键 = Compare to：第一次按记住这一行，第二次按就和它开一个新比较标签。
    fn space_compare(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let Some(path) = self.abs_path(&row.rel) else {
            self.status = "找不到这一行的路径".into();
            cx.notify();
            return;
        };
        let text = path.to_string_lossy().to_string();
        match self.pending_left.clone() {
            Some(left) if left == text => {
                self.pending_left = None;
                self.status = "已取消左侧选择".into();
            }
            Some(left) => {
                self.sync_tab();
                self.tabs.push(Tab {
                    left: left.clone(),
                    right: text.clone(),
                    selected: None,
                    expanded: Vec::new(),
                    blank: false,
                });
                self.active = self.tabs.len() - 1;
                self.reset_compare();
                self.left_path = left;
                self.right_path = text;
                self.preselect = None;
                self.pending_left = None;
                self.start_scan(cx);
                return;
            }
            None => {
                self.status =
                    format!("已选为左侧：{text} · 再按空格选右侧，或右键「与此比较」").into();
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
        self.saved.touch_pair(&left, &right, store::now_secs());
    }

    /// 当前这对路径在会话列表里的名字（自动保存过就一定有记录），用于「给当前比较命名」时回填。
    fn current_session_name(&self) -> String {
        let left = self.left_path.trim();
        let right = self.right_path.trim();
        self.saved
            .find_pair(left, right)
            .map(|item| item.name.clone())
            .unwrap_or_default()
    }

    fn save_current_session(&mut self, name: String, cx: &mut Context<Self>) {
        let left = self.left_path.trim().to_string();
        let right = self.right_path.trim().to_string();
        if left.is_empty() || right.is_empty() {
            self.status = "两侧路径都填好才能保存会话".into();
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
        };
        let title = session.title();
        self.saved.upsert_session(session);
        self.persist();
        self.naming = false;
        self.name_text.clear();
        self.status = format!("已保存会话「{title}」").into();
        cx.notify();
    }

    /// 提交会话改名：回车和「改名」按钮都走这里，留空回到按路径自动取名。
    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.renaming.take() else {
            return;
        };
        let name = self.name_text.clone();
        self.name_text.clear();
        self.saved.rename_session(&id, &name);
        self.persist();
        let title = self
            .saved
            .sessions
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.title())
            .unwrap_or_default();
        self.status = format!("会话改名为「{title}」").into();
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
        self.tabs.push(Tab {
            left: session.left.clone(),
            right: session.right.clone(),
            selected: None,
            expanded: Vec::new(),
            blank: false,
        });
        self.active = self.tabs.len() - 1;
        self.reset_compare();
        self.left_path = session.left;
        self.right_path = session.right;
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
        self.status = format!("已删除会话「{name}」").into();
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
            self.status = format!("{} · 回车展开或收起", self.rows[next].rel).into();
            cx.notify();
            return;
        }
        // 上下移动只换选中行，不读文件；回车才在新标签里打开对比。
        if self.view != View::Dir || self.file.is_some() {
            self.view = View::Dir;
            self.file = None;
        }
        self.status = format!("{} · 回车在新标签里打开对比", self.rows[next].rel).into();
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
        let edge = |line: &model::DiffLine| matches!(line.kind, LineKind::Same | LineKind::Note);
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

    /// 把 `diff_ix` 所在的一整段差异写到另一侧文件里：先备份，按原换行符重写，
    /// 行数可以不一样（纯新增 / 纯删除也能整段搬过去）。
    fn write_hunk(&mut self, diff_ix: usize, target: Side, cx: &mut Context<Self>) {
        self.line_menu = None;
        let Some((start, end)) = self.hunk_of(diff_ix) else {
            self.status = "这一行不是差异，没法整段写回".into();
            cx.notify();
            return;
        };
        let source = match target {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let (new_lines, first, last, insert_after) = {
            let Some(FileView::Lines { diff, .. }) = self.file.as_ref() else {
                return;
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
            // 目标侧这一段一行都没有（纯新增 / 纯删除）：记住它前面最近的一行，
            // 插到那一行后面。
            let mut insert_after = 0usize;
            for line in diff.lines[..start].iter().rev() {
                if let Some(no) = number(line, target) {
                    insert_after = no;
                    break;
                }
            }
            (new_lines, first, last, insert_after)
        };
        let (at, until) = match (first, last) {
            (Some(first), Some(last)) => (first, last + 1),
            _ => (insert_after, insert_after),
        };

        let label = match target {
            Side::Left => "左",
            Side::Right => "右",
        };
        self.write_span(
            target,
            at,
            until,
            new_lines,
            format!("把这一段写到{label}侧"),
            true,
            cx,
        );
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
        let (Some(base), Some(rel)) = (self.base(target), self.selected.clone()) else {
            self.status = "找不到要写回的文件".into();
            cx.notify();
            return false;
        };
        let path = base.join(&rel);
        let backup = self.ops.backup_root();
        if archive_ops::is_archive(&base) {
            // 归档成员：读出整份 → 换掉这一段 → 整份写回成员。
            let spliced = archive_ops::read_any_entry(&base, &rel)
                .and_then(|bytes| edit::spliced_bytes(&bytes, at, until, &new_lines));
            match spliced {
                Ok((_, 0)) => {
                    self.status = format!("{note}：这一侧这一段已经一样，没有写").into();
                    cx.notify();
                    return false;
                }
                Ok((bytes, changed)) => {
                    if clear {
                        self.overrides.clear();
                        self.line_edit = None;
                    }
                    self.start_jobs(
                        vec![Job::WriteMember {
                            target: base,
                            rel: rel.clone(),
                            bytes,
                        }],
                        format!("{note}（{changed} 行）"),
                        Some(rel),
                        cx,
                    );
                    return false;
                }
                Err(err) => {
                    self.status = format!("{note}失败：{err}").into();
                    cx.notify();
                    return false;
                }
            }
        }
        match edit::splice(&path, at, until, &new_lines, &backup) {
            Ok(0) => {
                self.status = format!("{note}：这一侧这一段已经一样，没有写").into();
                cx.notify();
                false
            }
            Ok(changed) => {
                self.status = format!(
                    "{note}（{changed} 行）· {}（备份在 %TEMP%\\fcmp-undo）",
                    path.display()
                )
                .into();
                if clear {
                    self.overrides.clear();
                    self.line_edit = None;
                }
                if let Some(ix) = self.cursor_index() {
                    self.open_diff(ix, cx);
                } else {
                    cx.notify();
                }
                true
            }
            Err(err) => {
                self.status = format!("{note}失败：{err}").into();
                cx.notify();
                false
            }
        }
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
            self.status = "只有文本视图能插行 / 删行".into();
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
            self.status = "这一行在这一侧没有内容：换一侧插行，或先把对面那段写过来".into();
            cx.notify();
            return;
        };
        let current = text
            .or_else(|| self.overrides.of(side).get(&no).cloned())
            .unwrap_or(original);
        let label = if side == Side::Left { "左" } else { "右" };

        // 插行：把这一行换成一「新文本 + 空行」，空行就落在 no + 1。
        // 删行：把这一行整行去掉。
        let (at, until, lines, note) = if insert {
            (
                no - 1,
                no,
                vec![current, String::new()],
                format!("在{label}侧第 {no} 行下方插了一行"),
            )
        } else {
            (no - 1, no, Vec::new(), format!("删掉了{label}侧第 {no} 行"))
        };
        // 未保存的其它改动跟着挪位，免得写到错行上。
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

        let wrote = self.write_span(side, at, until, lines, note, false, cx);
        if wrote && insert {
            // 写完重读，光标直接落到新空行上接着打字。
            self.focus_after_load = Some((side, no + 1));
        }
    }

    /// 按行号把编辑光标落在某一侧的那一行上。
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
            "左侧"
        } else {
            "右侧"
        };
        let insert_label = format!("在{side_label}这一行下方插一行");
        let delete_label = format!("删掉{side_label}这一行");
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
                        Side::Left => "左",
                        Side::Right => "右",
                    };
                    format!("{label} 侧 · 第 {no} 行")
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
                    .child(item("把这一段写到左侧", "hunk-left", can_write))
                    .child(item("把这一段写到右侧", "hunk-right", can_write))
                    .child(sep())
                    .child(item("编辑这一行（左侧）", "edit-left", can_edit))
                    .child(item("编辑这一行（右侧）", "edit-right", can_edit))
                    .child(sep())
                    .child(item(&insert_label, "ins-line", can_edit))
                    .child(item(&delete_label, "del-line", can_edit))
                    .child(sep())
                    .child(item("复制这一段文本", "copy-hunk", can_write)),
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
                    self.status = "这一行没有可复制的文本".into();
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.status = "已复制这一段的文本".into();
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
        match keystroke.key.as_str() {
            "escape" => {
                close = true;
                self.status = "已取消这一行的编辑".into();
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
                }
            }
            "delete" => {
                let mut chars: Vec<char> = edit.text.chars().collect();
                if edit.caret < chars.len() {
                    chars.remove(edit.caret);
                    edit.text = chars.into_iter().collect();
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
                    }
                    edit.text = chars.into_iter().collect();
                }
            }
        }
        if !close {
            self.line_edit = Some(edit);
        }
        cx.notify();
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

        // 输入弹窗（新建文件夹 / 重命名）开着时，按键都归它。
        if self.prompt.is_some() {
            match keystroke.key.as_str() {
                "enter" => self.commit_prompt(cx),
                "escape" => {
                    self.prompt = None;
                    self.status = "已取消".into();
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

        // Ctrl+Shift+N：新建文件夹。
        if keystroke.modifiers.control && keystroke.modifiers.shift && keystroke.key == "n" {
            return self.open_new_folder(None, cx);
        }

        // F2：重命名选中行。
        if keystroke.key == "f2" {
            return self.open_rename(None, cx);
        }

        // Esc：先收掉文件行的右键菜单。
        if keystroke.key == "escape" && self.line_menu.is_some() {
            self.line_menu = None;
            cx.notify();
            return;
        }

        // Ctrl+A：把目录视图里所有文件选上，便于批量复制 / 移动 / 删除。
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
            self.status = format!("已选 {} 个文件", all.len()).into();
            cx.notify();
            return;
        }

        // 行内编辑时，按键都归编辑框（Ctrl+S 仍然能保存）。
        if self.line_edit.is_some() {
            return self.edit_key(keystroke, cx);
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

        // Ctrl+N / Ctrl+P：下一处 / 上一处差异（文件视图里才有效）。
        if keystroke.modifiers.control
            && matches!(keystroke.key.as_str(), "n" | "p")
            && matches!(self.file, Some(FileView::Lines { .. }))
        {
            return self.jump_line(keystroke.key == "n", cx);
        }

        // 合并页的三个路径框：输入状态时按键都归它。
        if let Some(index) = self.merge_focus {
            match keystroke.key.as_str() {
                "enter" => {
                    self.merge_focus = None;
                    return self.run_merge(cx);
                }
                "escape" => {
                    self.merge_focus = None;
                    cx.notify();
                    return;
                }
                "tab" => {
                    self.merge_focus = Some((index + 1) % 3);
                    cx.notify();
                    return;
                }
                "backspace" => {
                    self.merge_path_mut(index).pop();
                    cx.notify();
                    return;
                }
                _ => {
                    if let Some(text) = typed_text(keystroke) {
                        self.merge_path_mut(index).push_str(&text);
                        cx.notify();
                    }
                    return;
                }
            }
        }

        // 菜单开着时 Esc 先关菜单，其它键不往下走。
        if self.menu.is_some() {
            if keystroke.key == "escape" {
                return self.close_menu(cx);
            }
            return;
        }

        // 筛选下拉开着时同理：Esc 收起，其它键交给它。
        if self.filter_menu.is_some() {
            if keystroke.key == "escape" {
                self.filter_menu = None;
                cx.notify();
            }
            return;
        }

        // 语言下拉开着时同上。
        if self.lang_menu.is_some() {
            if keystroke.key == "escape" {
                self.lang_menu = None;
                cx.notify();
            }
            return;
        }

        // 会话改名：和「保存当前比较」共用 `name_text` 当输入框。
        if self.renaming.is_some() {
            match keystroke.key.as_str() {
                "enter" => {
                    return self.commit_rename(cx);
                }
                "escape" => {
                    self.renaming = None;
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

        // 过滤框处于输入状态时，按键都归它。
        if self.filtering {
            match keystroke.key.as_str() {
                "escape" | "enter" => {
                    self.filtering = false;
                    cx.notify();
                }
                "backspace" => {
                    self.filter_text.pop();
                    self.rebuild_rows();
                    cx.notify();
                }
                _ => {
                    if let Some(text) = typed_text(keystroke) {
                        self.filter_text.push_str(&text);
                        self.rebuild_rows();
                        cx.notify();
                    }
                }
            }
            return;
        }

        if self.editing.is_none() && !self.rows.is_empty() {
            match keystroke.key.as_str() {
                "down" => return self.move_cursor(1, cx),
                "up" => return self.move_cursor(-1, cx),
                // 空格 = Compare to：第一次记住当前行，第二次和它开一个新比较标签。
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
        match keystroke.key.as_str() {
            "enter" => {
                // 路径框里回车＝直接开始比较（不再需要「比较」按钮）。
                self.path_all = false;
                self.editing = None;
                self.start_scan(cx);
            }
            "escape" => {
                self.path_all = false;
                if self.preview.is_some() {
                    self.preview = None;
                } else if self.editing.is_some() {
                    self.editing = None;
                } else if self.view == View::File && !self.pair {
                    // 文件对标签页没有目录列表可回，Esc 不动它。
                    self.view = View::Dir;
                }
                cx.notify();
            }
            "backspace" => {
                if let Some(side) = self.editing {
                    if self.path_all {
                        // 整条被选中时退格＝清空，和普通输入框一致。
                        self.path_mut(side).clear();
                        self.path_all = false;
                    } else {
                        self.path_mut(side).pop();
                    }
                    cx.notify();
                }
            }
            "delete" => {
                if let Some(side) = self.editing
                    && self.path_all
                {
                    self.path_mut(side).clear();
                    self.path_all = false;
                    cx.notify();
                }
            }
            "tab" => {
                if let Some(side) = self.editing {
                    self.editing = Some(match side {
                        Side::Left => Side::Right,
                        Side::Right => Side::Left,
                    });
                    self.path_all = true;
                    window.focus(&self.focus);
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
                                    if self.path_all {
                                        self.path_mut(side).clear();
                                        self.path_all = false;
                                    }
                                    self.path_mut(side).push_str(&one_line);
                                    self.status = "路径已粘贴 · 回车开始比较".into();
                                    cx.notify();
                                }
                            }
                        }
                        "a" => {
                            self.path_all = true;
                            cx.notify();
                        }
                        "c" | "x" => {
                            let text = self.path_mut(side).clone();
                            if !text.is_empty() {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                                if keystroke.key == "x" {
                                    self.path_mut(side).clear();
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
                if self.path_all {
                    self.path_mut(side).clear();
                    self.path_all = false;
                }
                self.path_mut(side).push_str(&text);
                cx.notify();
            }
        }
    }

    /// 预览浮层：直接看某一侧的文件内容，Esc 或点遮罩关闭。
    fn preview_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(preview) = self.preview.as_ref() else {
            return div().into_any_element();
        };
        let title = SharedString::from(preview.rel.clone());
        let meta = SharedString::from(format!(
            "{}{}{}",
            if preview.binary { "二进制 · " } else { "" },
            if preview.encoding.is_empty() {
                String::new()
            } else {
                format!("{} · ", preview.encoding)
            },
            if preview.truncated {
                format!("只显示前 {} 行", preview.shown)
            } else {
                format!("{} 行", preview.shown)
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
                                    .child("关闭")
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
            self.status = format!("{} 已经没有上一层", value.trim()).into();
            cx.notify();
            return;
        };
        match side {
            Side::Left => self.left_path = parent.clone(),
            Side::Right => self.right_path = parent.clone(),
        }
        self.status = format!("切到 {parent}").into();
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
        self.pick_offscreen(cx, "选择目录", false, start, move |this, chosen, cx| {
            let picked = chosen.to_string_lossy().to_string();
            match side {
                Side::Left => this.left_path = picked.clone(),
                Side::Right => this.right_path = picked.clone(),
            }
            this.status = format!("选到 {picked}").into();
            this.after_path_change(cx);
            this.chain_next(side, false, cx);
        });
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
            "选择归档（zip / rar / 7z）",
            true,
            start,
            move |this, chosen, cx| {
                let picked = chosen.to_string_lossy().to_string();
                match side {
                    Side::Left => this.left_path = picked.clone(),
                    Side::Right => this.right_path = picked.clone(),
                }
                this.status = format!("归档 {picked}").into();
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
            "正在选择归档…".into()
        } else {
            "正在选择目录…".into()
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
                        "归档",
                        &[
                            "zip", "rar", "7z", "jar", "apk", "war", "docx", "xlsx", "pptx",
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
        self.selected = None;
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
        let empty = value.trim().is_empty();
        let selected = active && self.path_all;
        // 编辑时显示完整路径（不再截尾巴），平时才截断成尾巴，省宽度。
        let shown = if selected {
            value.clone()
        } else if empty {
            format!("{label}：点击后输入、粘贴路径，回车比较")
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
                    .child(
                        div()
                            .id(if side == Side::Left {
                                "left-field"
                            } else {
                                "right-field"
                            })
                            // 自适应宽度：左右两组各占半栏，两框永远一样宽，
                            // 长路径靠字符截断，不靠省略号吃掉末级目录。
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(if active { ACCENT } else { BORDER }))
                            // 点进来就是「整条选中」：直接 Ctrl+V 粘贴新路径，
                            // 或者打字替换，然后回车开始比较。
                            .bg(rgb(if selected {
                                0x2b4a7a
                            } else if active {
                                FIELD_ACTIVE
                            } else {
                                FIELD
                            }))
                            .text_sm()
                            .text_color(rgb(color))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(SharedString::from(shown))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _event, window, cx| {
                                    this.editing = Some(side);
                                    this.path_all = true;
                                    this.filtering = false;
                                    window.focus(&this.focus);
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(glyph_button(
                        "icons/up.svg",
                        if side == Side::Left {
                            "left-up"
                        } else {
                            "right-up"
                        },
                        "上一层",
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
                        "选择文件夹",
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
                        "比较归档（zip / rar / 7z）",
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
                    .child(self.path_field(Side::Left, "左侧", cx))
                    .child(self.path_field(Side::Right, "右侧", cx)),
            )
            .into_any_element()
    }

    /// 第二行：唯一的工具栏。按当前比较对象换按钮组（目录 / 文件 / 三方合并），
    /// 按钮是图标 + 悬停提示，动作文字不再占宽度。
    fn main_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut bar = div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .h(px(42.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(0x181b21));
        bar = match self.view {
            View::Dir => bar.child(self.dir_toolbar(cx)),
            View::File => bar.child(self.file_toolbar(cx)),
            View::Merge => bar.child(self.merge_toolbar(cx)),
        };
        bar.child(div().flex_1().min_w_0())
            .child(
                div()
                    .px_2()
                    .flex_shrink()
                    .min_w_0()
                    .max_w(px(300.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(self.status.clone()),
            )
            .into_any_element()
    }

    /// 目录视图的按钮组：只出按钮，底色和分隔交给 main_toolbar 排。
    fn dir_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let expandable = self.rows.iter().any(|row| row.is_dir);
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

        let mut bar = div().flex().items_center().gap_1().flex_shrink_0();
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
            // 「快速 / 二进制 / CRC / SHA」四个按钮撤掉了：扫描按漏斗顺序自己走，
            // 不用人来选档位（r36）。
            // 扫描 / 校验在后台跑；按钮会一闪一闪地告诉你「还在跑」，
            // 点它就停掉后续的目录与内容比较，已经扫出来的行全留着（r37）。
            .when(self.busy, |bar| bar.child(self.scan_button(cx)))
            .child(glyph_button(
                "icons/expand.svg",
                "dir-expand-all",
                "全部展开",
                false,
                expandable,
                |this, cx| this.expand_all(cx),
                cx,
            ))
            .child(glyph_button(
                "icons/collapse.svg",
                "dir-collapse",
                "全部折叠",
                false,
                !self.expanded.is_empty(),
                |this, cx| this.collapse_all(cx),
                cx,
            ))
            .child(glyph_button(
                "icons/refresh.svg",
                "dir-refresh",
                "重新比较",
                false,
                self.session.is_some(),
                |this, cx| this.start_scan(cx),
                cx,
            ))
            .child(glyph_button(
                "icons/swap.svg",
                "dir-swap",
                "交换左右",
                false,
                true,
                |this, cx| this.swap_sides(cx),
                cx,
            ))
            .child(sep())
            // 附加列开关：默认只显示 名称 / 大小 / 修改时间。
            .child(seg_text(
                "扩展名",
                "col-ext",
                self.show_ext,
                |this, cx| {
                    this.show_ext = !this.show_ext;
                    cx.notify();
                },
                cx,
            ))
            .child(seg_text(
                "CRC",
                "col-crc",
                self.show_crc,
                |this, cx| {
                    // 校验值在扫描时顺手算好了（逐块比的同时喂 CRC32），
                    // 这里只负责显示/隐藏这一列，不再触发重扫。
                    this.show_crc = !this.show_crc;
                    cx.notify();
                },
                cx,
            ));
        if in_left && toward_right {
            bar = bar
                .child(glyph_button(
                    "icons/copy-right.svg",
                    "op-copy-right",
                    "复制到右侧",
                    false,
                    true,
                    |this, cx| this.run_op(Action::CopyToRight, cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/move-right.svg",
                    "op-move-right",
                    "移动到右侧",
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
                    "复制到左侧",
                    false,
                    true,
                    |this, cx| this.run_op(Action::CopyToLeft, cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/move-left.svg",
                    "op-move-left",
                    "移动到左侧",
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
                "新建文件夹",
                false,
                true,
                |this, cx| this.open_new_folder(None, cx),
                cx,
            ))
            .child(glyph_button(
                "icons/pencil.svg",
                "op-rename",
                "重命名",
                false,
                self.selected.is_some(),
                |this, cx| this.open_rename(None, cx),
                cx,
            ))
            .child(glyph_button(
                "icons/trash.svg",
                "op-delete",
                "删除到回收站",
                false,
                true,
                |this, cx| this.run_op(Action::Delete, cx),
                cx,
            ))
            .child(glyph_button(
                "icons/eye.svg",
                "op-preview",
                "预览",
                false,
                true,
                |this, cx| this.run_op(Action::Preview, cx),
                cx,
            ))
            .child(sep())
            .child(glyph_button(
                "icons/undo.svg",
                "op-undo",
                "撤销",
                false,
                self.ops.can_undo(),
                |this, cx| this.undo(cx),
                cx,
            ))
            .child(glyph_button(
                "icons/redo.svg",
                "op-redo",
                "重做",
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
                    .child(SharedString::from(format!(
                        "归档可写 · {}",
                        self.archive_side_label()
                    ))),
            );
        }
        if self.archive_busy() || self.archive_run.is_some() {
            bar = bar.child(self.archive_progress(cx));
        }
        bar.into_any_element()
    }

    /// 文件视图的按钮组：差异导航 + 显示过滤 + 整份复制，全部图标化。
    fn file_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let lines_view = matches!(self.file, Some(FileView::Lines { .. }));
        let kind = self
            .file
            .as_ref()
            .map(|view| view.kind_label())
            .unwrap_or("文件");
        let mut bar = div()
            .flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .flex_shrink_0();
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
                        self.selected.clone().unwrap_or_else(|| "文件".to_string()),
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
            .child(sep());

        if lines_view {
            bar = bar
                .child(glyph_button(
                    "icons/prev.svg",
                    "prev-diff",
                    "上一处差异",
                    false,
                    true,
                    |this, cx| this.jump_line(false, cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/next.svg",
                    "next-diff",
                    "下一处差异",
                    false,
                    true,
                    |this, cx| this.jump_line(true, cx),
                    cx,
                ))
                .child(sep());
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
                    "分段显示差异",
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
                    "显示行号",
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
                    "语法着色",
                    self.syntax,
                    true,
                    |this, cx| {
                        this.syntax = !this.syntax;
                        this.lang_menu = None;
                        cx.notify();
                    },
                    cx,
                ));

            // 语言下拉：值是状态不是动作，保持文字 + 小三角。
            let auto = self.lang_override.is_none();
            let auto_label = match self.selected.as_deref() {
                Some(rel) => format!("自动（{}）", highlight::lang_of(Path::new(rel)).label()),
                None => "自动".to_string(),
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
                    .child(SharedString::from(format!("对齐 {} ⟳", self.align.label())))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| this.cycle_align(cx)),
                    ),
            );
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
                        .child(SharedString::from(format!("收起 {gaps} 段")))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.close_gaps(cx)),
                        ),
                );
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
                    "整份复制到右侧",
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
                    "整份复制到左侧",
                    false,
                    true,
                    |this, cx| this.copy_whole(false, cx),
                    cx,
                ));
            }
            bar = bar
                .child(glyph_button(
                    "icons/refresh.svg",
                    "file-refresh",
                    "重新读取",
                    false,
                    true,
                    |this, cx| this.refresh_file(cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/swap.svg",
                    "file-swap",
                    "交换左右",
                    false,
                    true,
                    |this, cx| this.swap_sides(cx),
                    cx,
                ));
        }

        // 未保存的行改动：保存 / 放弃。
        if !self.overrides.is_empty() {
            let count = self.overrides.len();
            bar = bar
                .child(sep())
                .child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(rgb(0xe0b050))
                        .child(SharedString::from(format!("未保存 {count} 行"))),
                )
                .child(glyph_button(
                    "icons/save.svg",
                    "save-edits",
                    "保存修改（Ctrl+S）",
                    false,
                    true,
                    |this, cx| this.save_edits(cx),
                    cx,
                ))
                .child(glyph_button(
                    "icons/close.svg",
                    "discard-edits",
                    "放弃修改",
                    false,
                    true,
                    |this, cx| this.discard_edits(cx),
                    cx,
                ));
        }
        bar.into_any_element()
    }

    /// 三方合并视图的按钮组。
    fn merge_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child("基准 / 左 / 右三个文件，逐块选择后写回结果"),
            )
            .child(sep())
            .child(glyph_button(
                "icons/merge.svg",
                "merge-run",
                "开始合并",
                false,
                true,
                |this, cx| this.run_merge(cx),
                cx,
            ))
            .into_any_element()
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
    /// 主页：左边新建入口（文件夹 / 归档 / 三方合并 / 空白比较），右边会话列表。
    fn home_view(&self, cx: &mut Context<Self>) -> AnyElement {
        // 一张「新建比较」卡片：点一下就走对应动作。
        let card = |id: &'static str,
                    icon: &'static str,
                    title: &'static str,
                    hint: &'static str,
                    act: fn(&mut Self, &mut Context<Self>),
                    cx: &mut Context<Self>|
         -> AnyElement {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .bg(rgb(PANEL))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x1f232b)).border_color(rgb(ACCENT)))
                .child(
                    gpui::svg()
                        .path(icon)
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex_shrink_0()
                        .text_color(rgb(ACCENT)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(div().text_sm().text_color(rgb(FG)).child(title))
                        .child(div().text_xs().text_color(rgb(DIM)).child(hint)),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, _window, cx| act(this, cx)),
                )
                .into_any_element()
        };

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
                            .text_color(rgb(if label == "已加星" { ACCENT } else { DIM }))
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
                                        let name = session.name.clone();
                                        move |this, _event, _window, cx| {
                                            cx.stop_propagation();
                                            this.renaming = Some(id.clone());
                                            this.naming = false;
                                            this.name_text = name.clone();
                                            cx.notify();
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
            .child(div().flex_1().text_sm().text_color(rgb(FG)).child("会话"))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(format!(
                        "{} 条",
                        self.saved.sessions.len()
                    ))),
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
                    .child("保存当前比较")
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
                    .w(px(340.0))
                    .flex_shrink_0()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_lg().text_color(rgb(FG)).child("新建比较"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(DIM))
                                    .child("开一个空白比较，自己填左右路径；文件和目录都行。"),
                            ),
                    )
                    .child(card(
                        "home-new-blank",
                        "icons/plus.svg",
                        "新建比较",
                        "填左、右两个路径，按回车就开始；文件、目录、归档都可以",
                        |this, cx| {
                            this.home = false;
                            this.new_tab(cx);
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .mt_2()
                            .p_3()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .bg(rgb(PANEL))
                            .child(div().text_xs().text_color(rgb(DIM)).child("外观与系统集成"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(64.0))
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(rgb(DIM))
                                            .child("主题"),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        div()
                                            .id("home-theme-toggle")
                                            .flex_shrink_0()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(rgb(BORDER))
                                            .text_xs()
                                            .text_color(rgb(FG))
                                            .cursor_pointer()
                                            .hover(|style| {
                                                style.bg(rgb(0x1f232b)).border_color(rgb(ACCENT))
                                            })
                                            .child(SharedString::from(if theme::is_light() {
                                                "明色"
                                            } else {
                                                "暗色"
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.toggle_theme(cx)
                                                }),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(64.0))
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(rgb(DIM))
                                            .child("右键菜单"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(rgb(DIM))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .child(if self.menu_installed {
                                                "资源管理器右键已可用"
                                            } else {
                                                "资源管理器右键比较"
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("home-shell-menu")
                                            .flex_shrink_0()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(rgb(if self.menu_installed {
                                                ACCENT
                                            } else {
                                                BORDER
                                            }))
                                            .text_xs()
                                            .text_color(rgb(if self.menu_installed {
                                                FG
                                            } else {
                                                DIM
                                            }))
                                            .cursor_pointer()
                                            .hover(|style| {
                                                style.bg(rgb(0x1f232b)).text_color(rgb(FG))
                                            })
                                            .child(SharedString::from(if self.menu_installed {
                                                "移除 ✓"
                                            } else {
                                                "安装"
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.toggle_menu(cx)
                                                }),
                                            ),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .ml_6()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .overflow_hidden()
                    .child(session_head)
                    .when(self.renaming.is_some(), |panel| {
                        panel.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .py_2()
                                .bg(rgb(0x181c22))
                                .border_b_1()
                                .border_color(rgb(BORDER))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(ACCENT))
                                        .bg(rgb(FIELD_ACTIVE))
                                        .text_xs()
                                        .text_color(rgb(if self.name_text.is_empty() {
                                            DIM
                                        } else {
                                            FG
                                        }))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(SharedString::from(if self.name_text.is_empty() {
                                            "输入会话名，回车确认；留空回到自动命名".to_string()
                                        } else {
                                            format!("{}▏", self.name_text)
                                        })),
                                )
                                .child(
                                    div()
                                        .id("home-rename-ok")
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_md()
                                        .bg(rgb(ACCENT))
                                        .text_xs()
                                        .text_color(rgb(FG))
                                        .cursor_pointer()
                                        .child("改名")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _event, _window, cx| {
                                                this.commit_rename(cx)
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("home-rename-cancel")
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_md()
                                        .text_xs()
                                        .text_color(rgb(DIM))
                                        .cursor_pointer()
                                        .hover(|style| style.bg(rgb(0x2a2f38)).text_color(rgb(FG)))
                                        .child("取消")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _event, _window, cx| {
                                                this.renaming = None;
                                                this.name_text.clear();
                                                cx.notify();
                                            }),
                                        ),
                                ),
                        )
                    })
                    .child(if sessions.is_empty() {
                        div()
                            .px_3()
                            .py_6()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child("还没有会话。比较完一对路径就会自动出现在这里，下次一键打开。")
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .children(sessions)
                            .into_any_element()
                    })
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child("数据在 %APPDATA%\\fcmp\\session.json"),
                    ),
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

        // 最左边常驻一个「主页」：会话列表和新建入口都在那一页，不会找不到。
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
                .child(SharedString::from("主页"))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        if !this.home {
                            this.sync_tab();
                            this.home = true;
                            this.show_sessions = false;
                            this.status = "主页：选一对路径开始比较，或点开下面的会话".into();
                            this.persist();
                            cx.notify();
                        }
                    }),
                ),
        );

        for (index, tab) in self.tabs.iter().enumerate() {
            let active = index == self.active && !self.home;
            let title = SharedString::from(tab.title());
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
                    cx.listener(move |this, _event, _window, cx| this.switch_tab(index, cx)),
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
                    cx.listener(move |_this, _event, window: &mut Window, _cx| act(window)),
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
                                    .child(SharedString::from("fcmp · 文件与目录比较")),
                            ),
                    ),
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
                                    let name = session.name.clone();
                                    move |this, _event, _window, cx| {
                                        cx.stop_propagation();
                                        this.renaming = Some(id.clone());
                                        this.naming = false;
                                        this.name_text = name.clone();
                                        cx.notify();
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
                .child(div().flex_1().text_sm().text_color(rgb(FG)).child("会话"));
            if !self.naming && self.renaming.is_none() {
                head = head.child(
                    div()
                        .id("session-save")
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(rgb(ACCENT))
                        .text_xs()
                        .text_color(rgb(FG))
                        .cursor_pointer()
                        .child("给当前比较命名")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                // 自动保存后这条只用来改名：先带出已有名字，方便直接改。
                                this.naming = true;
                                this.name_text = this.current_session_name();
                                cx.notify();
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
                    .child("关闭")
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

        // 名字那一行：`naming` 是「给当前这对路径起名」，`renaming` 是「改某一条的名字」，
        // 两种都在这条输入框里输入，确认时走不同分支。
        let renaming = self.renaming.is_some();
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
                        if renaming {
                            "输入新名字，回车确认；留空回到自动命名".to_string()
                        } else {
                            "给这次比较起个名字，回车确认".to_string()
                        }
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
                    .child(if renaming { "改名" } else { "保存" })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            if this.renaming.is_some() {
                                this.commit_rename(cx);
                            } else {
                                let name = this.name_text.clone();
                                this.save_current_session(name, cx);
                            }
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
                    this.renaming = None;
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
                    .when(self.naming || renaming, |panel| panel.child(editing))
                    .child(if rows.is_empty() {
                        div()
                            .px_3()
                            .py_4()
                            .text_xs()
                            .text_color(rgb(DIM))
                            .child("比较完一对目录 / 归档就会自动出现在这里，不需要手动保存。")
                            .into_any_element()
                    } else {
                        div().flex().flex_col().children(rows).into_any_element()
                    })
                    .child(div().px_3().py_1p5().text_xs().text_color(rgb(DIM)).child(
                        "点任意会话在新标签里重开；☆ 置顶、✎ 改名、× 删除。数据在 %APPDATA%\\fcmp\\session.json",
                    )),
            )
            .into_any_element()
    }

    /// 目录行的右键菜单：整屏一个透明接收层负责关掉，菜单本体按坐标弹出。
    fn menu_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(menu) = self.menu.clone() else {
            return div().into_any_element();
        };

        let item = |label: &str, action: MenuAction| -> AnyElement {
            div()
                .id(SharedString::from(format!("menu-{label}")))
                .px_3()
                .py_1()
                .text_sm()
                .text_color(rgb(FG))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(FIELD_ACTIVE)))
                .child(SharedString::from(label.to_string()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, _window, cx| this.menu_action(action, cx)),
                )
                .into_any_element()
        };
        let sep = || -> AnyElement {
            div()
                .my_1()
                .h(px(1.0))
                .w_full()
                .bg(rgb(BORDER))
                .into_any_element()
        };

        let open_label = if menu.is_dir {
            "展开 / 收起"
        } else {
            "打开比较"
        };
        let side_name = if menu.side == Side::Left {
            "左侧"
        } else {
            "右侧"
        };
        let other_name = if menu.side == Side::Left {
            "右侧"
        } else {
            "左侧"
        };
        let mut items: Vec<AnyElement> = Vec::new();
        if menu.present {
            items.push(item(open_label, MenuAction::Open));
            if !menu.is_dir {
                items.push(item("预览内容", MenuAction::Preview));
            }
            items.push(sep());
            // 只有「从这一侧送到对侧」：点在左边就复制到右侧，点在右边就复制到左侧，
            // 不会再出现「复制到左侧」而左侧其实什么都没有这种鬼话。
            if menu.side == Side::Left {
                items.push(item("复制到右侧", MenuAction::CopyToRight));
                items.push(item("移动到右侧", MenuAction::MoveToRight));
            } else {
                items.push(item("复制到左侧", MenuAction::CopyToLeft));
                items.push(item("移动到左侧", MenuAction::MoveToLeft));
            }
            items.push(sep());
            items.push(item(
                &format!("删除{side_name}这份（可撤销）"),
                MenuAction::Delete,
            ));
            items.push(item(
                &format!("把{side_name}这份删到回收站"),
                MenuAction::Recycle,
            ));
            items.push(item(&format!("重命名{side_name}这份…"), MenuAction::Rename));
            if menu.is_dir {
                items.push(item(
                    &format!("在{side_name}这里新建文件夹…"),
                    MenuAction::NewFolder,
                ));
            }
            items.push(sep());
            // 这一行本来就在多选里 → 菜单写清楚「全部 N 条」都会被复制。
            let picked = if self.multi.len() > 1 && self.multi.iter().any(|one| one == &menu.rel) {
                self.batch_rels().len()
            } else {
                1
            };
            items.push(item(
                &if picked > 1 {
                    format!("复制 {picked} 条路径")
                } else {
                    "复制路径".to_string()
                },
                MenuAction::CopyPath,
            ));
            items.push(item("在资源管理器中显示", MenuAction::Reveal));
            items.push(sep());
            // 排除：不改磁盘，只往「文件过滤」里加一条 ! 规则，立刻从比较结果里消失。
            items.push(item(
                &if picked > 1 {
                    format!("排除这 {picked} 项（加入过滤）")
                } else if menu.is_dir {
                    "排除这个目录（加入过滤）".to_string()
                } else {
                    "排除这个文件（加入过滤）".to_string()
                },
                MenuAction::Exclude,
            ));
        } else {
            // 点的是空的那一半：只能把对侧的东西搬过来，或者在这边新建。
            if menu.side == Side::Left {
                items.push(item(
                    &format!("把{other_name}这份复制到这里"),
                    MenuAction::CopyToLeft,
                ));
                items.push(item(
                    &format!("把{other_name}这份移动到这里"),
                    MenuAction::MoveToLeft,
                ));
            } else {
                items.push(item(
                    &format!("把{other_name}这份复制到这里"),
                    MenuAction::CopyToRight,
                ));
                items.push(item(
                    &format!("把{other_name}这份移动到这里"),
                    MenuAction::MoveToRight,
                ));
            }
            items.push(sep());
            items.push(item(
                &format!("在{side_name}这里新建文件夹…"),
                MenuAction::NewFolder,
            ));
        }
        items.push(sep());
        let this_abs = self
            .abs_path(&menu.rel)
            .map(|p| p.to_string_lossy().to_string());
        let can_pick = self.pending_left.as_deref() != this_abs.as_deref();
        if can_pick {
            items.push(item("选为左侧比较", MenuAction::PickLeft));
        }
        if self.pending_left.is_some() && can_pick {
            items.push(item("与此比较（新标签）", MenuAction::CompareWith));
        }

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
                    .absolute()
                    .left(px(menu.x))
                    .top(px(menu.y))
                    .w(px(236.0))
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

    /// 目录筛选的下拉：整屏透明接收层负责点空白关闭，列表按点击位置展开。
    fn filter_menu_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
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
                    .left(px(x))
                    .top(px(y + 4.0))
                    .w(px(190.0))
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

    /// 着色语言下拉：第一项「自动」按扩展名，其余是手动指定。
    fn lang_menu_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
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
                .child("自动（按扩展名）")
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

        // 贴着按钮往上弹：按钮在底部状态栏，往下会出窗口。13 项 ≈ 360px。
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
                    .absolute()
                    .left(px((x - 190.0).max(8.0)))
                    .top(px((y - 372.0).max(8.0)))
                    .w(px(190.0))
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
    /// 目录视图：左右两栏对齐的表格（名称 / 大小 / 修改时间 ×2）。
    fn dir_table(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let show_ext = self.show_ext;
        let show_crc = self.show_crc;
        // 两个半栏的宽度都由窗口宽度直接算出来（不是靠 flex 分配，也不随内容伸缩）：
        // 中线严格落在窗口正中，左右第 n 列关于中线镜像。
        let half_w = ((f32::from(window.viewport_size().width) - 1.0) / 2.0).max(320.0);
        // 每一列的 x 偏移都算成一个常量，行和表头都用同一组数、并且绝对定位摆放：
        // 不再让 flex 去「协商」宽度，两半栏就是同一套坐标镜像过去的，绝不可能错开。
        // 半栏里「非名字」部分的总宽度：状态列 + 类型图标列 + 大小 + 修改时间（+ 可选扩展名/CRC），
        // 每段之间 8px 间隔，两端各留 2px。名字列拿走剩下的宽度。
        let mut fixed =
            2.0 + COL_STATUS + 8.0 + COL_TYPE + 8.0 + 8.0 + COL_SIZE + 8.0 + COL_TIME + 8.0;
        if show_ext {
            fixed += 8.0 + COL_EXT;
        }
        if show_crc {
            fixed += 8.0 + COL_CRC;
        }
        let name_w = (half_w - fixed).max(90.0);
        let x_status = 2.0;
        let x_slot = x_status + COL_STATUS + 8.0; // 状态 + 间隔
        let slot_w = COL_TYPE + 8.0 + name_w;
        let mut x_size = x_slot + slot_w + 8.0;
        let x_ext = if show_ext {
            let x = x_size;
            x_size += COL_EXT + 8.0;
            Some(x)
        } else {
            None
        };
        let x_time = x_size + COL_SIZE + 8.0;
        let x_crc = if show_crc {
            Some(x_time + COL_TIME + 8.0)
        } else {
            None
        };
        // 表头与数据行用同一套列宽：左半栏、右半栏各一份，互相对齐。
        let header_half = |title: &str| -> AnyElement {
            let mut half = div()
                .relative()
                .w(px(half_w))
                .h(px(26.0))
                .flex_shrink_0()
                .overflow_hidden()
                .text_xs()
                .text_color(rgb(DIM));
            let at = |x: f32, w: f32, text: &str, right: bool| -> AnyElement {
                let mut cell = div()
                    .absolute()
                    .left(px(x))
                    .top_0()
                    .bottom_0()
                    .w(px(w))
                    .overflow_hidden()
                    .whitespace_nowrap();
                if right {
                    cell = cell.text_right();
                }
                cell.child(SharedString::from(text.to_string()))
                    .into_any_element()
            };
            half = half
                .child(at(x_slot, slot_w, &format!("{title} · 名称"), false))
                .child(at(x_size, COL_SIZE, "大小", true))
                .child(at(x_time, COL_TIME, "修改时间", true));
            if let Some(x) = x_ext {
                half = half.child(at(x, COL_EXT, "扩展名", true));
            }
            if let Some(x) = x_crc {
                let sig = if self.content == ContentMode::Sha {
                    "SHA-8"
                } else {
                    "CRC"
                };
                half = half.child(at(x, COL_CRC, sig, true));
            }
            half.into_any_element()
        };

        let header = div()
            .flex()
            .items_start()
            .w(px(half_w * 2.0 + 1.0))
            .items_center()
            .border_b_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(header_half("左侧"))
            .child(div().w(px(1.0)).h(px(26.0)).bg(rgb(BORDER)))
            // 右半栏同样留出状态列，两边的列位置才会关于中线镜像。
            .child(header_half("右侧"))
            .into_any_element();

        let body = if self.rows.is_empty() {
            div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child(if self.session.is_some() {
                    "两侧都没有内容"
                } else {
                    "还没有比较结果"
                })
                .into_any_element()
        } else {
            uniform_list(
                "tree",
                self.rows.len(),
                cx.processor(move |this, range: Range<usize>, _window, cx| {
                    let mut items = Vec::with_capacity(range.len());
                    for ix in range {
                        let Some(row) = this.rows.get(ix).cloned() else {
                            continue;
                        };
                        let selected = this.selected.as_deref() == Some(row.rel.as_str());
                        let marked =
                            this.multi.len() > 1 && this.multi.iter().any(|one| one == &row.rel);
                        items.push(tree_row(
                            ix, &row, selected, marked, show_ext, show_crc, half_w, name_w, cx,
                        ));
                    }
                    items
                }),
            )
            .track_scroll(self.tree_scroll.clone())
            .w_full()
            .h_full()
            .into_any_element()
        };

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
                    .child(body),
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
                    text: "停止后续的目录与内容比较，已经扫出来的行都留着".into(),
                })
                .into()
            })
            .child("■")
            .child("停止")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| this.stop_scan(cx)),
            )
            .into_any_element()
    }

    /// 文件视图：按文件类型分派（文本 / Word、表格、图片、二进制），带返回目录的按钮。
    fn file_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        // 文本比较同样用两个等宽半栏（按窗口宽度算死），中线落在窗口正中。
        let half_w = ((f32::from(window.viewport_size().width) - 1.0) / 2.0).max(320.0);
        let body = match &self.file {
            None => div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child("正在读取…")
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
                .child("空文件")
                .into_any_element(),
            Some(FileView::Lines { .. }) => {
                let rows = self.visible_rows();
                if rows.is_empty() {
                    div()
                        .p_4()
                        .text_sm()
                        .text_color(rgb(DIM))
                        .child(SharedString::from(format!(
                            "当前筛选（{}）下没有行",
                            self.line_filter.label()
                        )))
                        .into_any_element()
                } else {
                    uniform_list(
                        "lines",
                        rows.len(),
                        cx.processor(move |this, range: Range<usize>, _window, cx| {
                            let mut items = Vec::with_capacity(range.len());
                            let rows = this.visible_rows();
                            let Some(FileView::Lines { .. }) = this.file.as_ref() else {
                                return items;
                            };
                            for pos in range {
                                match rows.get(pos).copied() {
                                    Some(SectionRow::Line(ix)) => {
                                        if let Some(line) =
                                            this.file.as_ref().and_then(|view| match view {
                                                FileView::Lines { diff, .. } => diff.lines.get(ix),
                                                _ => None,
                                            })
                                        {
                                            let row = this.diff_row(ix, pos, line, half_w, cx);
                                            items.push(row);
                                        }
                                    }
                                    Some(SectionRow::Gap { start, len }) => {
                                        items.push(this.gap_row(start, len, cx));
                                    }
                                    None => {}
                                }
                            }
                            items
                        }),
                    )
                    .track_scroll(self.line_scroll.clone())
                    .h_full()
                    .into_any_element()
                }
            }
            .into_any_element(),
            Some(FileView::Sheet(sheet)) if sheet.cells.is_empty() => div()
                .p_4()
                .text_sm()
                .text_color(rgb(DIM))
                .child("两张表没有单元格差异")
                .into_any_element(),
            Some(FileView::Sheet(sheet)) => uniform_list(
                "cells",
                sheet.cells.len(),
                cx.processor(|this, range: Range<usize>, _window, _cx| {
                    let mut items = Vec::with_capacity(range.len());
                    let Some(FileView::Sheet(sheet)) = this.file.as_ref() else {
                        return items;
                    };
                    for ix in range {
                        if let Some(delta) = sheet.cells.get(ix) {
                            items.push(sheet_row(ix, delta));
                        }
                    }
                    items
                }),
            )
            .h_full()
            .into_any_element(),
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

        div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(div().flex_1().min_h_0().min_w_0().child(body))
            .into_any_element()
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
        .child(button("⇤ 首段", "hex-first").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _event, _window, cx| this.seek_hex(0, cx)),
        ))
        .child(button("⟨ 上段", "hex-prev").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _event, _window, cx| {
                let back = this.hex_start.saturating_sub(fileview::HEX_PAGE);
                this.seek_hex(back, cx);
            }),
        ))
        .child(button("下段 ⟩", "hex-next").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _event, _window, cx| {
                let forward = this.hex_start + fileview::HEX_PAGE;
                this.seek_hex(forward, cx);
            }),
        ))
        .child(button("跳到下一处差异", "hex-jump").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _event, _window, cx| this.jump_next_diff(cx)),
        ))
        .child(div().flex_1())
        .child(
            div()
                .text_xs()
                .text_color(rgb(DIM))
                .child(SharedString::from(format!(
                    "0x{:08X} 起的 {} 行",
                    hex.rows.first().map(|row| row.offset).unwrap_or(0),
                    hex.rows.len()
                ))),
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
        (None, true) => "文件缺失".to_string(),
        _ => "无法读取".to_string(),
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
            .child("这一侧没有文件")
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
        ImageMode::Side => "两张图并排，各自标尺寸与体积".to_string(),
        ImageMode::Overlay => "左侧半透明压在右侧上，对齐看形状".to_string(),
        ImageMode::Heat => match this.heat.as_ref() {
            Some(heat) => heat.summary.clone(),
            None => "正在算热力图…".to_string(),
        },
    };

    let body = match this.image_mode {
        ImageMode::Side => div()
            .flex()
            .gap_2()
            .p_2()
            .size_full()
            .child(image_pane("左侧", left))
            .child(image_pane("右侧", right))
            .into_any_element(),
        ImageMode::Overlay => {
            if left.missing || right.missing {
                div()
                    .p_4()
                    .text_sm()
                    .text_color(rgb(DIM))
                    .child("两侧都要有图片才能叠加")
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
                .child("正在算热力图…")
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
        this.status = "两侧都要有图片才能算热力图".into();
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
                Ok(fc_core::image_diff::HeatResult::Ok(map)) => {
                    this.status = format!("热力图已生成：{} 个像素不同", map.differing).into();
                    this.heat = Some(HeatState {
                        path: map.path.clone(),
                        summary: format!(
                            "{}×{} · {} 个像素不同（蓝少 → 红多）",
                            map.width, map.height, map.differing
                        ),
                    });
                }
                Ok(fc_core::image_diff::HeatResult::SizeMismatch { left, right }) => {
                    this.status = format!(
                        "两张图尺寸不同（{}×{} vs {}×{}），没法逐像素比",
                        left.0, left.1, right.0, right.1
                    )
                    .into();
                }
                Err(err) => this.status = format!("热力图失败：{err}").into(),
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
    const NAMES: [&str; 27] = [
        "folder",
        "file",
        "merge",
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
            "merge" => "icons/merge.svg",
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
        .child(div().p_3().text_sm().child("图标诊断（FCMP_ICONS=1）"))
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
    tip: &'static str,
    active: bool,
    enabled: bool,
    action: impl Fn(&mut Fcmp, &mut Context<Fcmp>) + 'static,
    cx: &mut Context<Fcmp>,
) -> AnyElement {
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
        .tooltip(move |_window, cx| cx.new(|_| Hint { text: tip.into() }).into())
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
    label: &'static str,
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
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| action(this, cx)),
        )
        .into_any_element()
}

/// 路径框旁边的小方按钮（↑ 上一层、📁 选目录、🗜 选归档）。
fn icon_button(
    label: &'static str,
    id: &'static str,
    enabled: bool,
    action: impl Fn(&mut Fcmp, &mut Context<Fcmp>) + 'static,
    cx: &mut Context<Fcmp>,
) -> AnyElement {
    let mut item = div()
        .id(id)
        .w(px(28.0))
        .h(px(28.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(FIELD))
        .text_sm()
        .text_color(rgb(if enabled { FG } else { 0x4a505a }))
        .child(label);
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

/// 表格视图的一行：单元格地址 + 左侧值 + 右侧值。
fn sheet_row(index: usize, delta: &fc_core::office::CellDelta) -> AnyElement {
    use fc_core::office::CellKind;
    let (color, label) = match delta.kind {
        CellKind::Different => (DIFF, "不同"),
        CellKind::LeftOnly => (LEFT_ONLY, "仅左"),
        CellKind::RightOnly => (RIGHT_ONLY, "仅右"),
        CellKind::Same => (SAME, "相同"),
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
    let ext = std::path::Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "tgz" => "icons/archive.svg",
        "docx" | "doc" | "odt" | "rtf" | "pdf" => "icons/doc.svg",
        "xlsx" | "xls" | "csv" | "ods" => "icons/sheet.svg",
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "tif" | "tiff" | "svg" => {
            "icons/image.svg"
        }
        "txt" | "md" | "rs" | "toml" | "json" | "yaml" | "yml" | "js" | "ts" | "py" | "java"
        | "c" | "cpp" | "h" | "hpp" | "cs" | "go" | "html" | "css" | "sh" | "ps1" | "bat"
        | "xml" | "log" | "ini" | "cfg" | "sql" | "lock" => "icons/syntax.svg",
        "exe" | "dll" | "bin" | "lib" | "o" | "obj" | "class" | "jar" | "pdb" | "dat" => {
            "icons/bin.svg"
        }
        _ => "icons/file.svg",
    }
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
/// （展开图标 / 类型图标 / 名称 / 扩展名 / 大小 / 修改时间 / CRC）。
#[allow(clippy::too_many_arguments)]
fn tree_row(
    index: usize,
    row: &TreeRow,
    selected: bool,
    marked: bool,
    show_ext: bool,
    show_crc: bool,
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
    let name = SharedString::from(if row.is_dir && !row.open && row.children > 0 {
        format!("{} （{} 项）", row.name, row.children)
    } else {
        row.name.clone()
    });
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
    // 「摘要」列：CRC 档显示 CRC32，SHA 档显示 SHA-256 的前 8 位；没算出来的
    // 行（快速 / 二进制档、只在一侧、目录）统一写一个「—」，不留空白。
    let left_sig = SharedString::from(match (&row.left_sha, row.left_crc) {
        (Some(sha), _) => sha.clone(),
        (None, Some(crc)) => format!("{crc:08X}"),
        (None, None) => {
            if row.is_dir {
                String::new()
            } else {
                "—".to_string()
            }
        }
    });
    let right_sig = SharedString::from(match (&row.right_sha, row.right_crc) {
        (Some(sha), _) => sha.clone(),
        (None, Some(crc)) => format!("{crc:08X}"),
        (None, None) => {
            if row.is_dir {
                String::new()
            } else {
                "—".to_string()
            }
        }
    });

    // 「图标 + 名称」这一格的宽度：表头里是「类型列 + 间隔 + 名字列」，行里是同宽一格，
    // 每一列都用固定偏移绝对定位（和表头同一组常量）：层级缩进、某一侧没有文件，
    // 都不会再把后面的列推歪，两半栏就是同一套坐标镜像过去的。
    let x_status = 2.0;
    let x_slot = x_status + COL_STATUS + 8.0;
    let slot_w = COL_TYPE + 8.0 + name_w;
    let mut x_size = x_slot + slot_w + 8.0;
    let x_ext = if show_ext {
        let x = x_size;
        x_size += COL_EXT + 8.0;
        Some(x)
    } else {
        None
    };
    let x_time = x_size + COL_SIZE + 8.0;
    let x_crc = if show_crc {
        Some(x_time + COL_TIME + 8.0)
    } else {
        None
    };
    let cell = |present: bool,
                status: &'static str,
                block: AnyElement,
                size: &SharedString,
                mtime: &SharedString,
                crc: &SharedString|
     -> AnyElement {
        let mut half = div()
            .relative()
            .w(px(half_w))
            .h_full()
            .flex_shrink_0()
            .overflow_hidden();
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
        if let Some(x) = x_ext {
            half = half.child(num(x, COL_EXT, &ext));
        }
        half = half
            .child(num(x_size, COL_SIZE, size))
            .child(num(x_time, COL_TIME, mtime));
        if let Some(x) = x_crc {
            half = half.child(num(x, COL_CRC, crc));
        }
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
        .when(selected, |style| style.bg(rgb(0x25314a)))
        .when(marked && !selected, |style| style.bg(rgb(0x1e2a3d)))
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
            &left_sig,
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
            &right_sig,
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
/// 文件视图的一行：左栏一行、右栏一行，行号各自独立。
impl Fcmp {
    /// 画一行，并接上「单击定位 / 双击就地编辑」。
    fn diff_row(
        &self,
        diff_ix: usize,
        pos: usize,
        line: &model::DiffLine,
        half_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.current_lang();
        let syntax = self.syntax;
        let numbers = self.show_numbers;

        // 不再画「+ / -」号：相同的行两侧都画、天然对齐；只在一侧的行另一侧留空。
        // 谁多了、谁少了，看哪一栏是空的就够了。
        let (left_bg, right_bg, fg) = match line.kind {
            LineKind::Same => (None, None, FG),
            LineKind::Removed => (Some(0x3a2024), None, 0xffb3b3),
            LineKind::Added => (None, Some(0x1f3324), 0xb4e3b4),
            LineKind::Note => (Some(0x24292f), Some(0x24292f), DIM),
        };
        let changed_bg = match line.kind {
            LineKind::Removed => 0x7a3138,
            LineKind::Added => 0x2f6b3d,
            _ => 0x4a4a20,
        };

        let edit_for = |side: Side, no: usize| -> Option<(String, usize)> {
            match self.line_edit.as_ref() {
                Some(edit) if edit.index == diff_ix && edit.side == side => {
                    // 行号也要对上，免得错行。
                    let matches_no = match side {
                        Side::Left => line.left_no == Some(no),
                        Side::Right => line.right_no == Some(no),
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

        let cell = |side: Side, no: Option<usize>, bg: Option<u32>, fallback: &str| -> AnyElement {
            let Some(no) = no else {
                let mut blank = div()
                    .w(px(half_w))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .py_0p5();
                if let Some(bg) = bg {
                    blank = blank.bg(rgb(bg));
                }
                return blank.into_any_element();
            };
            let text = override_for(side, no).unwrap_or_else(|| fallback.to_string());
            let editing = edit_for(side, no);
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
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .children(spans)
                    .into_any_element()
            };

            let mut cell = div()
                .w(px(half_w))
                .flex_shrink_0()
                .flex()
                .min_w_0()
                .items_center()
                .gap_2()
                .py_0p5()
                .pl_1()
                .pr_2()
                .font_family("Consolas")
                .text_sm()
                .when(is_editing, |style| style.bg(rgb(0x1c2b3f)));
            if numbers {
                cell = cell.child(
                    div()
                        .w(px(48.0))
                        .flex_shrink_0()
                        .text_right()
                        .text_xs()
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

        let left_text = if matches!(line.kind, LineKind::Added) {
            ""
        } else {
            line.text.as_str()
        };
        let right_text = if matches!(line.kind, LineKind::Removed) {
            ""
        } else {
            line.text.as_str()
        };
        let id = format!(
            "line-{}-{}-{}",
            pos,
            line.left_no.unwrap_or(0),
            line.right_no.unwrap_or(0)
        );

        div()
            .id(SharedString::from(id))
            .flex()
            .w(px(half_w * 2.0 + 1.0))
            .items_center()
            .child(cell(Side::Left, line.left_no, left_bg, left_text))
            .child(div().w(px(1.0)).h(px(20.0)).bg(rgb(BORDER)))
            .child(cell(Side::Right, line.right_no, right_bg, right_text))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    let x = f32::from(event.position.x);
                    let half = f32::from(window.viewport_size().width) / 2.0;
                    let side = if x < half { Side::Left } else { Side::Right };
                    this.file_click(diff_ix, pos, side, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    let x = f32::from(event.position.x);
                    let y = f32::from(event.position.y);
                    let half = f32::from(window.viewport_size().width) / 2.0;
                    let side = if x < half { Side::Left } else { Side::Right };
                    this.open_line_menu(diff_ix, side, x, y, cx);
                }),
            )
            .into_any_element()
    }
}

impl Render for Fcmp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::env::temp_dir().join("fcmp-icons.flag").exists() {
            return icon_grid();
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
            .child(self.title_bar(cx))
            .child(self.tab_bar(cx));
        if self.home {
            // 主页：只有新建入口和会话列表，不挂路径行和比较工具栏。
            root = root.child(self.home_view(cx));
        } else {
            root = root
                .child(self.toolbar(cx))
                .child(self.main_toolbar(cx))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_hidden()
                        .child(match self.view {
                            View::Dir => self.dir_table(window, cx),
                            View::File => self.file_view(window, cx),
                            View::Merge => self.merge_view(cx),
                        }),
                );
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
        if self.line_menu.is_some() {
            root = root.child(self.line_menu_overlay(cx));
        }
        if self.menu.is_some() {
            root = root.child(self.menu_overlay(cx));
        }
        if self.filter_menu.is_some() {
            root = root.child(self.filter_menu_overlay(cx));
        }
        if self.lang_menu.is_some() {
            root = root.child(self.lang_menu_overlay(cx));
        }
        if self.show_sessions {
            root = root.child(self.sessions_panel(cx));
        }

        root.into_any_element()
    }
}
fn main() {
    // Must happen before any window exists, or the layout is drawn at monitor
    // scale inside a window that was sized for unaware pixels.
    dpi::enable_per_monitor();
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

    Application::new()
        .with_assets(icons::Icons)
        .run(|cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1180.0), px(760.0)), cx);
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some(SharedString::from("fcmp · 文件与目录比较")),
                        // 系统标题栏关掉，改由 `Fcmp::title_bar` 自己画：明色主题下
                        // 才不会出现一条深色的系统标题栏。
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    let app = cx.new(Fcmp::new);
                    window.focus(&app.read(cx).focus);
                    app
                },
            )
            .expect("open the fcmp window");
            cx.activate(true);
        });
}
