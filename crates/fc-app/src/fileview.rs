//! 文件视图的分派：按文件类型挑一种比较方式，并把结果整理成界面能直接画的结构。
//!
//! 早期的 Tauri 版把这件事放在前端做（文本 / Word / 表格 / 图片 / 十六进制各一套组件，已随 r24 移除），
//! 这里做同样的事，但决定权在 Rust 侧，界面只负责画。

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::i18n::{trf, trs};

use fc_core::Error;
use fc_core::align::Align;
use fc_core::hexdiff::{self, HexRow, HexSummary};
use fc_core::image_info::{self, ImageInfo};
use fc_core::office::{self, SheetDiff};

use crate::model::{BIG_FILE_BYTES, FileDiff, build_diff, diff_from_lines, diff_head};

/// 十六进制视图一次取多少行（后面的靠「下一处差异」或翻页补）。
pub const HEX_PAGE: usize = 512;

/// 一对文件按哪种方式比（UX-56）。
///
/// 默认是按扩展名自动分派（`Auto`）；用户觉得分派错了（比如想看 .json 的原文而不是
/// 按对象属性对齐），可以在文件工具栏把**这个扩展名**改成别的档，改完记进
/// `session.json`，以后同类文件都照这一档走。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// 按扩展名自动分派（原来的行为）。
    Auto,
    /// 强制逐行文本比较：不看图片 / Word / Excel / 二进制探测。
    Text,
    /// 强制结构化视图：JSON / HTML / Word 按对象属性（路径）对齐。
    Struct,
    /// 强制表格视图：CSV / TSV / xlsx 按行列格子比。
    Table,
    /// 强制十六进制并排：逐字节看。
    Bin,
}

impl Rule {
    /// 菜单里从上到下的顺序：越常用越靠前。
    pub const ALL: [Rule; 5] = [Rule::Auto, Rule::Text, Rule::Struct, Rule::Table, Rule::Bin];

    /// 存进 `session.json` 的键。
    pub fn key(self) -> &'static str {
        match self {
            Rule::Auto => "auto",
            Rule::Text => "text",
            Rule::Struct => "struct",
            Rule::Table => "table",
            Rule::Bin => "bin",
        }
    }

    /// 存档里的键还原成档位；认不出来的一律当自动。
    pub fn from_key(key: &str) -> Rule {
        match key {
            "text" => Rule::Text,
            "struct" => Rule::Struct,
            "table" => Rule::Table,
            "bin" => Rule::Bin,
            _ => Rule::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Rule::Auto => trs("自动"),
            Rule::Text => trs("文本"),
            Rule::Struct => trs("结构"),
            Rule::Table => trs("表格"),
            Rule::Bin => trs("二进制"),
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Rule::Auto => trs(
                "按扩展名挑：JSON/HTML/Word 按对象属性，CSV/xlsx 按格子，图片看图，其它按行或字节",
            ),
            Rule::Text => trs("一律按行读：跳过结构、表格、图片，行尾与 BOM 不参与差异"),
            Rule::Struct => trs("按对象属性（路径）对齐：JSON / HTML / Word 的字段级差异"),
            Rule::Table => trs("按行列格子比：CSV / TSV / xlsx 的单元格级差异"),
            Rule::Bin => trs("十六进制并排：逐字节看，任何格式都能用"),
        }
    }
}

pub struct ImageSide {
    pub path: PathBuf,
    pub info: Option<ImageInfo>,
    pub missing: bool,
}

pub struct HexData {
    /// 数据从哪来：磁盘上的一对文件，还是已经从归档里读出来的一对字节。
    pub source: HexSource,
    pub summary: HexSummary,
    pub rows: Vec<HexRow>,
    pub start: usize,
}

/// 十六进制视图的数据源。归档里的成员没有磁盘路径，只能拿着字节算。
#[derive(Clone)]
pub enum HexSource {
    Files(PathBuf, PathBuf),
    Bytes(Vec<u8>, Vec<u8>),
}

impl HexSource {
    pub fn summary(&self) -> HexSummary {
        match self {
            HexSource::Files(left, right) => {
                hexdiff::summary(left, right).unwrap_or_else(|_| hexdiff::summary_bytes(&[], &[]))
            }
            HexSource::Bytes(left, right) => hexdiff::summary_bytes(left, right),
        }
    }

    pub fn rows(&self, start: usize, count: usize) -> Vec<HexRow> {
        match self {
            HexSource::Files(left, right) => {
                hexdiff::rows(left, right, start, count).unwrap_or_default()
            }
            HexSource::Bytes(left, right) => hexdiff::rows_bytes(left, right, start, count),
        }
    }

    pub fn next_diff(&self, from: usize) -> Option<usize> {
        match self {
            HexSource::Files(left, right) => hexdiff::jump(left, right, from, true).ok().flatten(),
            HexSource::Bytes(left, right) => hexdiff::jump_bytes(left, right, from, true),
        }
    }
}

pub enum FileView {
    /// 逐行对齐：纯文本、Word 正文都走这一条。
    /// `cols` 是最长一行的显示宽度（汉字算两格），文件视图据此决定要不要横向移动。
    Lines {
        kind: &'static str,
        diff: FileDiff,
        cols: usize,
    },
    /// 表格：单元格级差异。
    Sheet(SheetDiff),
    /// 表格真网格（R3）：按列画格子，列宽可拖、单元格可选可复制、横向滚动独立。
    Grid(GridData),
    /// 图片：左右各自显示原图，附尺寸与体积。
    Image { left: ImageSide, right: ImageSide },
    /// 二进制：十六进制并排。
    Hex(Box<HexData>),
    /// 只有一句说明（缺文件、读不了等）。
    Note(String),
}

/// 把「手动对齐」的结论应用到已建好的视图上（O10）。只有逐行视图才有行可对齐，
/// 表格 / 图片 / 十六进制原样返回。返回实际生效的对数。
pub fn apply_pins(view: &mut FileView, pins: &[(usize, usize)]) -> usize {
    match view {
        FileView::Lines { diff, cols, .. } => {
            let moved = crate::model::apply_pins(diff, pins);
            if moved > 0 {
                *cols = longest_cols(diff);
            }
            moved
        }
        _ => 0,
    }
}

/// 最长一行的显示宽度：中文 / 全角算两格，其余算一格。
pub fn longest_cols(diff: &FileDiff) -> usize {
    diff.lines
        .iter()
        .map(|line| {
            line.text
                .chars()
                .map(|ch| if (ch as u32) >= 0x1100 { 2 } else { 1 })
                .sum::<usize>()
        })
        .max()
        .unwrap_or(0)
}

fn lines_view(kind: &'static str, diff: FileDiff) -> FileView {
    let cols = longest_cols(&diff);
    FileView::Lines { kind, diff, cols }
}

/// 真网格视图的数据（R3）：结构化单元格 + 摘要。列宽 / 选中 / 滚动归界面管。
pub struct GridData {
    pub grid: fc_core::table::Grid,
    pub summary: String,
    /// 这份网格是哪种「结构化视图」（`FMT-02` 起）：JSON / HTML / Word。
    /// `None` 表示真表格（CSV / TSV / xlsx），改一格的写回路径不一样。
    pub structural: Option<fc_core::structview::Kind>,
    /// 结构化视图两侧每个「路径」的值在原文里的字节区间（写回 `UX-09` 用）。
    pub spans: Option<StructSpans>,
    /// 真表格是 xlsx 时两侧各自的工作表名（写回要落到 `工作表!B4` 上）；CSV 为 `None`。
    pub sheets: Option<(String, String)>,
}

/// 两侧的路径 → 原文区间表。写回时按路径找区间，只替换那一段字节。
#[derive(Debug, Clone, Default)]
pub struct StructSpans {
    pub left: Vec<(String, (usize, usize))>,
    pub right: Vec<(String, (usize, usize))>,
}

impl StructSpans {
    /// 追一侧：`left` 为真时写左表。
    pub fn set(&mut self, left: bool, rows: &[fc_core::structview::FlatRow]) {
        let pairs: Vec<(String, (usize, usize))> = rows
            .iter()
            .map(|row| (row.path.clone(), row.span))
            .collect();
        if left {
            self.left = pairs;
        } else {
            self.right = pairs;
        }
    }
}

/// 表格对齐设置（O5）：主键列（0 起）、数值容差、看第几张工作表（0 起），
/// 以及用户手工指定的列映射（`(左列, 右列)`，0 起；空 = 按表头名 / 位置自动）。
#[derive(Debug, Clone, PartialEq)]
pub struct TableMode {
    pub key: usize,
    pub tolerance: f64,
    pub sheet: usize,
    pub map: Vec<(usize, usize)>,
    /// 不参与比较的列（网格列号 0 起，M1）。
    pub hidden: Vec<usize>,
    /// 数值按显示精度判等的小数位（M1）。
    pub precision: Option<u32>,
}

/// 读一张表：xlsx / xlsm 走 office 解出的网格，其余按分隔符文本解析。
///
/// 返回 `(表, 工作表名, 是否按名字找的)`。多工作表时先按 `prefer` 里的表名配对
/// （R2-3：左 `Orders` 对右 `订单` 这种改名场景，按位置会串行），找不到才退回
/// 第 `index` 张；CSV 没有工作表名，名字留空。
fn pick_sheet(
    sheets: Vec<(String, fc_core::table::Table)>,
    index: usize,
    prefer: Option<&str>,
) -> Option<(fc_core::table::Table, String, bool)> {
    if sheets.is_empty() {
        return None;
    }
    let by_name = prefer.and_then(|want| {
        sheets
            .iter()
            .position(|(name, _)| name.trim() == want.trim())
    });
    let (at, matched) = match by_name {
        Some(at) => (at, true),
        None => (index.min(sheets.len() - 1), prefer.is_none()),
    };
    let (name, mut table) = sheets.into_iter().nth(at)?;
    table.has_header = true;
    Some((table, name, matched))
}

fn load_table(
    path: &Path,
    index: usize,
    prefer: Option<&str>,
) -> Option<(fc_core::table::Table, String, bool)> {
    let is_excel = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "xlsx" | "xlsm"));
    if is_excel {
        return pick_sheet(fc_core::office::sheet_tables(path).ok()?, index, prefer);
    }
    let text = std::fs::read_to_string(path).ok()?;
    Some((fc_core::table::parse_text(&text, true), String::new(), true))
}

/// 同一套读法，但内容来自给定的字节（网格里有未保存的格子改动时用）。
fn load_table_bytes(
    input: &SideInput,
    bytes: &[u8],
    index: usize,
    prefer: Option<&str>,
) -> Option<(fc_core::table::Table, String, bool)> {
    let name: &Path = match input {
        SideInput::Local(path) => path.as_path(),
        SideInput::Member { rel, .. } => Path::new(rel),
    };
    let is_excel = name
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "xlsx" | "xlsm"));
    if is_excel {
        return pick_sheet(
            fc_core::office::sheet_tables_bytes(bytes).ok()?,
            index,
            prefer,
        );
    }
    let text = std::str::from_utf8(bytes).ok()?;
    Some((fc_core::table::parse_text(text, true), String::new(), true))
}

/// 「怎么对的」这一段摘要：工作表名、主键、容差、顺序不同的行数。
fn table_summary(
    left_sheet: &str,
    right_sheet: &str,
    right_matched: bool,
    mode: &TableMode,
    diff: &fc_core::table::TableDiff,
) -> String {
    let where_ = if left_sheet.is_empty() && right_sheet.is_empty() {
        String::new()
    } else if right_matched {
        // 配对成功：写清「左边第几张、两边各叫什么」，改过名也能对上就对得上。
        // 两边同名时不再「汇总 ↔ 汇总」重一遍，只报一次表名。
        if left_sheet == right_sheet {
            trf(format!("工作表「{}」 · ", left_sheet))
        } else {
            trf(format!(
                "工作表第 {} 张 {} ↔ {} · ",
                mode.sheet + 1,
                left_sheet,
                right_sheet
            ))
        }
    } else {
        // 按名字没配上，退回同位置——得说清楚，否则用户以为自己在看同一张表。
        trf(format!(
            "右表没有「{}」，按第 {} 张 {} 比 · ",
            left_sheet,
            mode.sheet + 1,
            right_sheet
        ))
    };
    // 分片翻译再拼：整句做成一条模板的话，已经翻成英文的分片就对不上了。
    let mut out = format!(
        "{where_}{}",
        trf(format!(
            "按主键第 {} 列对齐 · 相同 {} / 不同 {} / 仅左 {} / 仅右 {}",
            mode.key + 1,
            diff.same,
            diff.different,
            diff.left_only,
            diff.right_only
        ))
    );
    if diff.moved > 0 {
        out.push_str(&trf(format!("（{} 行顺序不同）", diff.moved)));
    }
    out.push_str(" · ");
    out.push_str(&if mode.tolerance > 0.0 {
        trf(format!("数值容差 {}", mode.tolerance))
    } else {
        trs("数值必须完全相等").to_string()
    });
    out
}

/// 两张表（CSV / TSV / xlsx）先按主键把行配对，再换成两条等长文本走逐行比较：
// 同一个键的行落在同一行，顺序不同也对得上；行里哪几列不一样由行内高亮指出。
/// 主键对不上的行只出现在一侧，和普通文本比较的「只左 / 只右」一样显示。
pub fn table_view(
    left: &Path,
    right: &Path,
    mode: &TableMode,
    align: Align,
    opts: &fc_core::DiffOptions,
) -> FileView {
    let Some((left_table, left_sheet, _)) = load_table(left, mode.sheet, None) else {
        return FileView::Note(
            trs("表格读取失败（不是 UTF-8 文本，或工作簿读不出来）").to_string(),
        );
    };
    // 右表按表名配左表（R2-3）：两边工作表改过名也能对上；找不到同名表才退回同位置。
    let prefer = (!left_sheet.is_empty()).then_some(left_sheet.as_str());
    let Some((right_table, right_sheet, right_matched)) = load_table(right, mode.sheet, prefer)
    else {
        return FileView::Note(
            trs("表格读取失败（不是 UTF-8 文本，或工作簿读不出来）").to_string(),
        );
    };
    let table_opts = fc_core::table::TableOptions {
        key: Some(mode.key),
        tolerance: mode.tolerance,
        has_header: true,
        ignore_case: opts.ignore_case,
        map: mode.map.clone(),
        exact_text: false,
        hidden: mode.hidden.clone(),
        precision: mode.precision,
    };
    let table_diff = fc_core::table::compare(&left_table, &right_table, &table_opts);
    let (left_aligned, right_aligned) =
        fc_core::table::aligned_texts(&left_table, &right_table, &table_diff);
    let split = |text: &str| -> Vec<String> {
        text.strip_suffix('\n')
            .unwrap_or(text)
            .split('\n')
            .map(|line| line.to_string())
            .collect()
    };
    let left_lines = split(&left_aligned);
    let right_lines = split(&right_aligned);
    let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
        || right_lines.len() > crate::model::ALIGN_LIMIT;
    let mut view = lines_view(
        "表格",
        diff_from_lines(left_lines, right_lines, truncated, align, opts),
    );
    if let FileView::Lines { diff, .. } = &mut view {
        diff.summary = table_summary(&left_sheet, &right_sheet, right_matched, mode, &table_diff);
    }
    view
}

/// 真网格（R3）：同一套配对与容差语义，但把单元格原样交给界面按列画，
/// 不再拼成「补空格的文本行」——30 列以上列宽可拖、格子可选可复制。
pub fn table_grid(
    left: &Path,
    right: &Path,
    mode: &TableMode,
    opts: &fc_core::DiffOptions,
) -> FileView {
    table_grid_sides(
        &SideInput::Local(left.to_path_buf()),
        &SideInput::Local(right.to_path_buf()),
        None,
        None,
        mode,
        opts,
    )
}

/// 同一套网格，但某一侧可以给一份字节（有未保存的格子改动时按内存内容重画）。
pub fn table_grid_sides(
    left: &SideInput,
    right: &SideInput,
    left_bytes: Option<&[u8]>,
    right_bytes: Option<&[u8]>,
    mode: &TableMode,
    opts: &fc_core::DiffOptions,
) -> FileView {
    let load =
        |input: &SideInput, bytes: Option<&[u8]>, index: usize, prefer: Option<&str>| match bytes {
            Some(bytes) => load_table_bytes(input, bytes, index, prefer),
            None => match input {
                SideInput::Local(path) => load_table(path, index, prefer),
                SideInput::Member { .. } => input
                    .bytes()
                    .and_then(|bytes| load_table_bytes(input, &bytes, index, prefer)),
            },
        };
    let Some((left_table, left_sheet, _)) = load(left, left_bytes, mode.sheet, None) else {
        return FileView::Note(
            trs("表格读取失败（不是 UTF-8 文本，或工作簿读不出来）").to_string(),
        );
    };
    let prefer = (!left_sheet.is_empty()).then_some(left_sheet.as_str());
    let Some((right_table, right_sheet, right_matched)) =
        load(right, right_bytes, mode.sheet, prefer)
    else {
        return FileView::Note(
            trs("表格读取失败（不是 UTF-8 文本，或工作簿读不出来）").to_string(),
        );
    };
    let table_opts = fc_core::table::TableOptions {
        key: Some(mode.key),
        tolerance: mode.tolerance,
        has_header: true,
        ignore_case: opts.ignore_case,
        map: mode.map.clone(),
        exact_text: false,
        hidden: mode.hidden.clone(),
        precision: mode.precision,
    };
    let table_diff = fc_core::table::compare(&left_table, &right_table, &table_opts);
    let summary = table_summary(&left_sheet, &right_sheet, right_matched, mode, &table_diff);
    let sheets = (!left_sheet.is_empty() || !right_sheet.is_empty())
        .then(|| (left_sheet.clone(), right_sheet.clone()));
    FileView::Grid(GridData {
        grid: fc_core::table::grid(&left_table, &right_table, &table_diff),
        summary,
        structural: None,
        spans: None,
        sheets,
    })
}

/// 按扩展名判结构化视图该用哪套摊平（JSON / HTML / Word）。
pub fn kind_of_path(path: &Path) -> Option<fc_core::structview::Kind> {
    let ext = path.extension().and_then(|ext| ext.to_str())?;
    match ext.to_ascii_lowercase().as_str() {
        "json" | "jsonc" | "json5" => Some(fc_core::structview::Kind::Json),
        "html" | "htm" | "xhtml" => Some(fc_core::structview::Kind::Html),
        "docx" => Some(fc_core::structview::Kind::Word),
        _ => None,
    }
}

pub fn side_struct_kind(input: &SideInput) -> Option<fc_core::structview::Kind> {
    match input {
        SideInput::Local(path) => kind_of_path(path),
        SideInput::Member { rel, .. } => kind_of_path(Path::new(rel)),
    }
}

fn side_path(input: &SideInput) -> Option<&Path> {
    match input {
        SideInput::Local(path) => Some(path),
        SideInput::Member { .. } => None,
    }
}

/// 结构化摘要：键顺序不同的行、解析告警都写进来，让人知道「怎么对的」。
fn struct_summary(
    kind: fc_core::structview::Kind,
    diff: &fc_core::table::TableDiff,
    notes: &[String],
) -> String {
    let mut out = format!(
        "{} · {}",
        kind.label(),
        trf(format!(
            "相同 {} / 不同 {} / 仅左 {} / 仅右 {}",
            diff.same, diff.different, diff.left_only, diff.right_only
        ))
    );
    if diff.moved > 0 {
        out.push_str(&trf(format!("（{} 个键顺序不同）", diff.moved)));
    }
    for note in notes {
        out.push_str(" · ");
        out.push_str(note);
    }
    out.push_str(trs("（Ctrl+G 看原文）"));
    out
}

/// 结构化视图（`FMT-02` JSON / `FMT-05` HTML / `FMT-04` Word）：把两边的文档摊成
/// 「名称 / 路径 / 类型 / 值」四列，按路径配对。
///
/// 键顺序不同不算差异（只记在摘要里），值的类型变了单独标出来；同一处的值不同就是
/// 网格里那两格不同——着色、跳转、复制全复用真网格，不再另造渲染。
/// 解析失败时返回原因，调用方退回文本视图并把这句提示挂在摘要上。
pub fn struct_grid(
    kind: fc_core::structview::Kind,
    left: &SideInput,
    right: &SideInput,
    filter: fc_core::structview::Filter,
) -> Result<FileView, String> {
    use fc_core::structview::Kind;
    let left_bytes = left.bytes();
    let right_bytes = right.bytes();
    if left_bytes.is_none() && right_bytes.is_none() {
        return Err(trs("两侧都读不到这个文件").to_string());
    }
    let sides = match kind {
        Kind::Json => {
            fc_core::structview::json_sides(left_bytes.as_deref(), right_bytes.as_deref())?
        }
        Kind::Html => {
            fc_core::structview::html_sides(left_bytes.as_deref(), right_bytes.as_deref())?
        }
        Kind::Word => {
            let (Some(left_path), Some(right_path)) = (side_path(left), side_path(right)) else {
                return Err(trs("归档里的 Word 暂不支持结构视图").to_string());
            };
            fc_core::structview::word_sides(Some(left_path), Some(right_path))?
        }
    };
    let diff = fc_core::table::compare(&sides.left, &sides.right, &sides.opts);
    let summary = struct_summary(sides.kind, &diff, &sides.notes);
    // 写回要按路径找原文区间：再摊一次拿 span（摊平很便宜，读字节才是大头）。
    // Word 的块在 zip 里，没有可写区间，这里直接不给。
    let mut spans = StructSpans::default();
    if matches!(kind, Kind::Json | Kind::Html) {
        let flat = |bytes: Option<&Vec<u8>>| -> Option<fc_core::structview::Rows> {
            let bytes = bytes?;
            match kind {
                Kind::Html => fc_core::structview::html_rows(bytes).ok(),
                _ => fc_core::structview::json_rows(bytes).ok().map(|side| {
                    fc_core::structview::Rows {
                        rows: side.rows,
                        notes: side.notes,
                    }
                }),
            }
        };
        if let Some(rows) = flat(left_bytes.as_ref()) {
            spans.set(true, &rows.rows);
        }
        if let Some(rows) = flat(right_bytes.as_ref()) {
            spans.set(false, &rows.rows);
        }
    }
    // 「只看差异 / 折叠」（`FMT-06`）：只筛要画的行，摘要里的差异数仍按全量算，
    // 折叠掉多少处另外标一句——不然用户会以为筛完就没差异了。
    let mut grid = fc_core::table::grid(&sides.left, &sides.right, &diff);
    let hidden = fc_core::structview::apply_filter(&mut grid, filter);
    let summary = if filter.is_plain() {
        summary
    } else if hidden > 0 {
        format!("{summary} · {}（折叠掉 {hidden} 处）", filter.label())
    } else {
        format!("{summary} · {}", filter.label())
    };
    Ok(FileView::Grid(GridData {
        grid,
        summary,
        structural: Some(sides.kind),
        spans: Some(spans),
        sheets: None,
    }))
}

/// 多工作表时每张表各有几行差异（`(表名, 行数)`），给网格上的工作表标签标数字。
///
/// 口径和 `table_grid` 一致：按主键 / 容差 / 忽略大小写比，右表按表名配、
/// 配不上退回同位置。只在磁盘上的工作簿上跑（归档里的不数）。
pub fn sheet_counts(
    left: &Path,
    right: &Path,
    mode: &TableMode,
    ignore_case: bool,
) -> Vec<(String, usize)> {
    let Ok(left_sheets) = fc_core::office::sheet_tables(left) else {
        return Vec::new();
    };
    let Ok(right_sheets) = fc_core::office::sheet_tables(right) else {
        return Vec::new();
    };
    let opts = fc_core::table::TableOptions {
        key: Some(mode.key),
        tolerance: mode.tolerance,
        has_header: true,
        ignore_case,
        map: mode.map.clone(),
        exact_text: false,
        hidden: mode.hidden.clone(),
        precision: mode.precision,
    };
    let mut out = Vec::new();
    for (ix, (name, mut left_table)) in left_sheets.into_iter().enumerate() {
        left_table.has_header = true;
        let at = right_sheets
            .iter()
            .position(|(right_name, _)| right_name.trim() == name.trim())
            .unwrap_or_else(|| ix.min(right_sheets.len().saturating_sub(1)));
        let Some((_, right_table)) = right_sheets.get(at) else {
            continue;
        };
        let mut right_table = right_table.clone();
        right_table.has_header = true;
        let diff = fc_core::table::compare(&left_table, &right_table, &opts);
        out.push((name, diff.different + diff.left_only + diff.right_only));
    }
    out
}

impl FileView {
    pub fn kind_label(&self) -> &'static str {
        match self {
            FileView::Lines { kind, .. } => kind,
            FileView::Sheet(_) => trs("表格"),
            FileView::Grid(_) => trs("表格"),
            FileView::Image { .. } => trs("图片"),
            FileView::Hex(_) => trs("二进制"),
            FileView::Note(_) => trs("提示"),
        }
    }

    /// 摘要按「忽略次要差异」口径给：开启时次要行算相同，关掉时与原来一致。
    pub fn summary_with(&self, ignore_minor: bool) -> String {
        match self {
            FileView::Lines { diff, .. } if ignore_minor => diff.summary_with(true),
            _ => self.summary(),
        }
    }

    pub fn summary(&self) -> String {
        match self {
            FileView::Lines { diff, .. } => diff.summary.clone(),
            FileView::Grid(data) => data.summary.clone(),
            FileView::Sheet(sheet) => format!(
                "{} 个工作表 · 不同 {}，仅左 {}，仅右 {}，相同 {}{}",
                sheet.sheets.len(),
                sheet.different,
                sheet.left_only,
                sheet.right_only,
                sheet.same,
                if sheet.truncated {
                    "（已截断）"
                } else {
                    ""
                }
            ),
            FileView::Image { left, right } => {
                let side = |label: &str, side: &ImageSide| match (&side.info, side.missing) {
                    (Some(info), _) => format!(
                        "{label} {}×{} {}",
                        info.width, info.height, info.format_label
                    ),
                    (None, true) => trf(format!("{} 缺失", label)),
                    _ => trf(format!("{} 无法读取", label)),
                };
                format!("{} · {}", side(trs("左"), left), side(trs("右"), right))
            }
            FileView::Hex(hex) => {
                let mut out = trf(format!(
                    "左 {} 字节 / 右 {} 字节 · {} · 差异 {} 字节 / {} 行",
                    hex.summary.left_size,
                    hex.summary.right_size,
                    if hex.summary.identical {
                        trs("完全相同")
                    } else {
                        trs("存在差异")
                    },
                    hex.summary.diff_bytes,
                    hex.summary.diff_rows
                ));
                if let Some(off) = hex.summary.first_diff_offset {
                    out.push_str(&trf(format!(" · 首处差异 0x{:08X}", off)));
                }
                out
            }
            FileView::Note(text) => text.clone(),
        }
    }
}

/// 判断一个已有文件是不是「文本」：打不开或被判定为二进制都不算。
fn is_text(path: &Path) -> bool {
    match fc_core::TextFile::open(path) {
        Ok(_) => true,
        Err(Error::Binary(_)) => false,
        Err(_) => false,
    }
}

/// 同上，但只嗅开头 1 MB：几 GB 的文件整份读一遍只为判类型太亏。
fn head_is_text(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = Vec::new();
    if file.take(1024 * 1024).read_to_end(&mut buf).is_err() {
        return false;
    }
    fc_core::TextFile::from_bytes(path.to_path_buf(), buf).is_ok()
}

fn image_side(path: &Path) -> ImageSide {
    let exists = path.is_file();
    ImageSide {
        path: path.to_path_buf(),
        info: if exists {
            image_info::info(path).ok()
        } else {
            None
        },
        missing: !exists,
    }
}

/// 一侧文件从哪来：磁盘上的文件，或归档里的一个成员。
#[derive(Clone, Debug)]
pub enum SideInput {
    Local(PathBuf),
    Member { archive: PathBuf, rel: String },
}

impl SideInput {
    /// 用来当标签 / 报错里显示的名字。
    pub fn label(&self) -> String {
        match self {
            SideInput::Local(path) => path.display().to_string(),
            SideInput::Member { archive, rel } => {
                format!(
                    "{} :: {rel}",
                    archive.file_name().unwrap_or_default().to_string_lossy()
                )
            }
        }
    }

    pub fn bytes(&self) -> Option<Vec<u8>> {
        match self {
            SideInput::Local(path) => std::fs::read(path).ok(),
            SideInput::Member { archive, rel } => {
                let mut source = fc_core::dirdiff::open_source(archive).ok()?;
                let mut reader = source.open(rel).ok()?;
                let mut out = Vec::new();
                reader.read_to_end(&mut out).ok()?;
                Some(out)
            }
        }
    }
}

pub fn build_edited_sides(
    left: SideInput,
    right: SideInput,
    overrides: &crate::edit::Overrides,
    align: Align,
    opts: &fc_core::DiffOptions,
    html_text: bool,
) -> FileView {
    if overrides.is_empty() {
        return build_sides(left, right, align, opts, html_text);
    }
    let lines = |input: &SideInput| -> Option<Vec<String>> {
        let bytes = input.bytes()?;
        let file = fc_core::TextFile::from_bytes(PathBuf::from(input.label()), bytes).ok()?;
        Some(
            (0..file.line_count())
                .map(|ix| file.line(ix).to_string())
                .collect(),
        )
    };
    let (Some(left_lines), Some(right_lines)) = (lines(&left), lines(&right)) else {
        // 有一侧不是文本：改动没法套，退回原样比较。
        return build_sides(left, right, align, opts, html_text);
    };
    let left_lines = overrides.apply_to(crate::Side::Left, left_lines);
    let right_lines = overrides.apply_to(crate::Side::Right, right_lines);
    let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
        || right_lines.len() > crate::model::ALIGN_LIMIT;
    lines_view(
        "文本",
        diff_from_lines(left_lines, right_lines, truncated, align, opts),
    )
}

/// 两侧都从磁盘来就直接走 `build`；只要有一侧在归档里，就按字节取出来再比较。
pub fn build_sides(
    left: SideInput,
    right: SideInput,
    align: Align,
    opts: &fc_core::DiffOptions,
    html_text: bool,
) -> FileView {
    if let (SideInput::Local(left), SideInput::Local(right)) = (&left, &right) {
        return build(left, right, align, opts, html_text);
    }

    let left_bytes = left.bytes();
    let right_bytes = right.bytes();
    if left_bytes.is_none() && right_bytes.is_none() {
        return FileView::Note(trs("两侧都读不到这个文件").to_string());
    }

    let lines_of = |input: &SideInput, bytes: &Option<Vec<u8>>| -> Option<Vec<String>> {
        let bytes = bytes.clone()?;
        let file = fc_core::TextFile::from_bytes(PathBuf::from(input.label()), bytes).ok()?;
        Some(
            (0..file.line_count())
                .map(|ix| file.line(ix).to_string())
                .collect(),
        )
    };
    let left_lines = lines_of(&left, &left_bytes);
    let right_lines = lines_of(&right, &right_bytes);

    if left_lines.is_none() && right_lines.is_none() {
        // 两边都不是文本：按字节做十六进制并排，和磁盘上的二进制一样。
        let bytes = || {
            (
                left_bytes.clone().unwrap_or_default(),
                right_bytes.clone().unwrap_or_default(),
            )
        };
        let (lb, rb) = bytes();
        return hex_view(HexSource::Bytes(lb, rb));
    }

    let left_lines = left_lines.unwrap_or_default();
    let right_lines = right_lines.unwrap_or_default();
    let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
        || right_lines.len() > crate::model::ALIGN_LIMIT;
    lines_view(
        "归档内文本",
        diff_from_lines(left_lines, right_lines, truncated, align, opts),
    )
}

/// 组合出要显示的文件视图。所有重活都在 `fc-core`，这里只做分派。
pub fn build(
    left: &Path,
    right: &Path,
    align: Align,
    opts: &fc_core::DiffOptions,
    html_text: bool,
) -> FileView {
    let left_ok = left.is_file();
    let right_ok = right.is_file();

    if !left_ok && !right_ok {
        return FileView::Note(trs("两侧都没有这个文件").to_string());
    }

    // 图片：任意一侧是图片就走图片视图，另一侧缺失也能看出对比。
    let looks_image =
        (left_ok && image_info::is_image(left)) || (right_ok && image_info::is_image(right));
    if looks_image {
        return FileView::Image {
            left: image_side(left),
            right: image_side(right),
        };
    }

    // Word：段落按行对齐，和文本用同一套渲染。
    let looks_docx = (left_ok && office::is_docx(left)) || (right_ok && office::is_docx(right));
    if looks_docx {
        let read = |path: &Path, ok: bool| -> Vec<String> {
            if !ok {
                return Vec::new();
            }
            office::docx_lines(path).unwrap_or_else(|err| vec![trf(format!("读取失败：{err}"))])
        };
        let left_lines = read(left, left_ok);
        let right_lines = read(right, right_ok);
        let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
            || right_lines.len() > crate::model::ALIGN_LIMIT;
        return lines_view(
            fc_core::formats::label_of(left, trs("Word 文档")),
            diff_from_lines(left_lines, right_lines, truncated, align, opts),
        );
    }

    // HTML 转文本（O6）：开了这个开关就把页面内容摊平成一行一行再比。
    // 不涉及 PDF —— 没有能离线用的解析依赖，PDF 仍旧当二进制看（文档里写明了）。
    let looks_html = |path: &Path, ok: bool| {
        ok && fc_core::formats::view_of(path) == fc_core::formats::View::Html
    };
    if html_text && (looks_html(left, left_ok) || looks_html(right, right_ok)) {
        let read = |path: &Path, ok: bool| -> Vec<String> {
            if !ok {
                return Vec::new();
            }
            let as_text = |text: String| -> Vec<String> {
                fc_core::htmltext::to_text(&text)
                    .lines()
                    .map(str::to_string)
                    .collect()
            };
            match fc_core::TextFile::open(path) {
                Ok(file) => {
                    let joined: Vec<String> = (0..file.line_count())
                        .map(|ix| file.line(ix).to_string())
                        .collect();
                    as_text(joined.join("\n"))
                }
                Err(err) => vec![trf(format!("读取失败：{err}"))],
            }
        };
        let left_lines = read(left, left_ok);
        let right_lines = read(right, right_ok);
        let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
            || right_lines.len() > crate::model::ALIGN_LIMIT;
        return lines_view(
            "HTML 文本",
            diff_from_lines(left_lines, right_lines, truncated, align, opts),
        );
    }

    // 表格：单元格 + 合并区域两级差异。
    let looks_xlsx = (left_ok && office::is_xlsx(left)) || (right_ok && office::is_xlsx(right));
    if looks_xlsx {
        return match office::xlsx_diff(left, right) {
            Ok(sheet) => FileView::Sheet(sheet),
            Err(err) => FileView::Note(trf(format!("表格读取失败：{err}"))),
        };
    }
    // 上 GB 的文件：只看开头一段，先按开头判断是不是文本，别整份读进内存。
    let big = |path: &Path, ok: bool| {
        ok && std::fs::metadata(path)
            .map(|meta| meta.len() > BIG_FILE_BYTES)
            .unwrap_or(false)
    };
    if big(left, left_ok) || big(right, right_ok) {
        let text = (!left_ok || head_is_text(left)) && (!right_ok || head_is_text(right));
        if text {
            return lines_view(trs("文本（大文件）"), diff_head(left, right, align, opts));
        }
        return hex_view(HexSource::Files(left.to_path_buf(), right.to_path_buf()));
    }

    // 两边都是文本（或一侧缺失）：逐行对齐。
    let both_text = (!left_ok || is_text(left)) && (!right_ok || is_text(right));
    if both_text {
        return lines_view(trs("文本"), build_diff(left, right, align, opts));
    }

    // 剩下的是二进制：十六进制并排。
    hex_view(HexSource::Files(left.to_path_buf(), right.to_path_buf()))
}

/// 用户点名要的档位（UX-56）：绕开扩展名分派，直接按这一档出视图。
///
/// 档位挑得不合适时不换死路：结构 / 表格读不出来就退回文本，并把原因写在摘要前后
/// ——用户随时能在工具栏里再换回来。
#[allow(clippy::too_many_arguments)]
pub fn forced(
    rule: Rule,
    left: &Path,
    right: &Path,
    align: Align,
    opts: &fc_core::DiffOptions,
    html_text: bool,
    table: &TableMode,
    filter: fc_core::structview::Filter,
) -> FileView {
    match rule {
        Rule::Auto => build(left, right, align, opts, html_text),
        Rule::Bin => hex_of(left, right),
        Rule::Text => text_of(left, right, align, opts),
        Rule::Struct => {
            let Some(kind) = kind_of_path(left).or_else(|| kind_of_path(right)) else {
                return with_note(
                    text_of(left, right, align, opts),
                    trs("这类文件没有结构视图，按文本比较").to_string(),
                );
            };
            let sides = (
                SideInput::Local(left.to_path_buf()),
                SideInput::Local(right.to_path_buf()),
            );
            match struct_grid(kind, &sides.0, &sides.1, filter) {
                Ok(view) => view,
                Err(err) => with_note(
                    text_of(left, right, align, opts),
                    trf(format!("{} 结构视图没开（{err}）", kind.label())),
                ),
            }
        }
        Rule::Table => match table_grid(left, right, table, opts) {
            FileView::Note(note) => with_note(text_of(left, right, align, opts), note),
            view => view,
        },
    }
}

/// 给逐行视图的摘要前面加一句「为什么不是你以为的那种视图」。
fn with_note(view: FileView, note: String) -> FileView {
    match view {
        FileView::Lines {
            kind,
            mut diff,
            cols,
        } => {
            diff.summary = format!("{note} · {}", diff.summary);
            FileView::Lines { kind, diff, cols }
        }
        FileView::Note(text) => FileView::Note(format!("{note} · {text}")),
        other => other,
    }
}

/// 强制当文本逐行比：不看图片 / Word / Excel，也不做二进制探测。
pub fn text_of(left: &Path, right: &Path, align: Align, opts: &fc_core::DiffOptions) -> FileView {
    let read = |path: &Path| -> Option<Vec<String>> {
        let file = fc_core::TextFile::open(path).ok()?;
        Some(
            (0..file.line_count())
                .map(|ix| file.line(ix).to_string())
                .collect(),
        )
    };
    let left_lines = read(left);
    let right_lines = read(right);
    if left_lines.is_none() && right_lines.is_none() {
        return FileView::Note(trs("两侧都读不出文本（不是 UTF-8，或文件读不了）").to_string());
    }
    let left_lines = left_lines.unwrap_or_default();
    let right_lines = right_lines.unwrap_or_default();
    let truncated = left_lines.len() > crate::model::ALIGN_LIMIT
        || right_lines.len() > crate::model::ALIGN_LIMIT;
    lines_view(
        trs("文本（指定）"),
        diff_from_lines(left_lines, right_lines, truncated, align, opts),
    )
}

/// 强制十六进制并排（逐字节）。
pub fn hex_of(left: &Path, right: &Path) -> FileView {
    hex_view(HexSource::Files(left.to_path_buf(), right.to_path_buf()))
}

/// 二进制视图的公共构造：先取摘要，再取第一屏行。
fn hex_view(source: HexSource) -> FileView {
    let summary = source.summary();
    let rows = source.rows(0, HEX_PAGE);
    FileView::Hex(Box::new(HexData {
        source,
        summary,
        rows,
        start: 0,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp(name: &str, bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "fcmp-view-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let mut file = std::fs::File::create(&path).expect("temp file");
        file.write_all(bytes).expect("write");
        path
    }

    /// UX-56：同一对 .json，用户选哪一档就出哪种视图 —— 结构、文本、二进制都能切，
    /// 而不是被扩展名锁死。
    #[test]
    fn the_chosen_rule_beats_the_extension() {
        // 键顺序不同、内容等价：JSON 结构视图认它们是同一份；按字节比就不一样了。
        // 文件名必须真带 .json —— `temp()` 会把线程号拼在扩展名后面，认不出格式。
        let dir = std::env::temp_dir();
        let left = dir.join(format!("fcmp-rule-l-{}.json", std::process::id()));
        let right = dir.join(format!("fcmp-rule-r-{}.json", std::process::id()));
        std::fs::write(&left, br#"{"a": 1, "b": 2}"#).expect("write");
        std::fs::write(&right, br#"{"b": 2, "a": 1}"#).expect("write");
        let opts = fc_core::DiffOptions::default();
        let table = TableMode {
            key: 1,
            tolerance: 0.0,
            sheet: 0,
            map: Vec::new(),
            hidden: Vec::new(),
            precision: None,
        };
        let filter = fc_core::structview::Filter::default();
        let view = |rule| {
            forced(
                rule,
                &left,
                &right,
                Align::Standard,
                &opts,
                false,
                &table,
                filter,
            )
        };

        // 自动：这一层只做扩展名分派（JSON 的结构网格在上层 `open_files` 里选），
        // 所以这里出的是行视图；点名「结构」才走对象属性。
        assert!(matches!(view(Rule::Auto), FileView::Lines { .. }));
        assert!(
            matches!(view(Rule::Struct), FileView::Grid(_)),
            "结构档该按对象属性对齐"
        );
        // 文本：按行读，能看到两行的差别（键顺序不是结构视图能抹掉的）。
        match view(Rule::Text) {
            FileView::Lines { kind, .. } => assert_eq!(kind, "文本（指定）"),
            other => panic!("文本档该按行读，得到 {}", other.kind_label()),
        }
        // 二进制：十六进制并排，字节不同就是不同。
        match view(Rule::Bin) {
            FileView::Hex(hex) => assert!(!hex.summary.identical),
            other => panic!("二进制档该是十六进制，得到 {}", other.kind_label()),
        }
        // 对 .json 点「表格」：按格子摆出来（单列也算表），不是一页空白。
        assert!(matches!(view(Rule::Table), FileView::Grid(_)));
        // 二进制文件点「表格」：读不出表就退回文本；连文本也读不出时留一句说明。
        let blob_l = dir.join(format!("fcmp-rule-l-{}.bin", std::process::id()));
        let blob_r = dir.join(format!("fcmp-rule-r-{}.bin", std::process::id()));
        std::fs::write(&blob_l, [0u8, 159, 146, 150, 0, 1]).expect("write");
        std::fs::write(&blob_r, [0u8, 159, 146, 150, 0, 2]).expect("write");
        match forced(
            Rule::Table,
            &blob_l,
            &blob_r,
            Align::Standard,
            &opts,
            false,
            &table,
            filter,
        ) {
            FileView::Note(note) => assert!(note.contains("表格读取失败"), "got {note}"),
            other => panic!("读不出表该留一句说明，得到 {}", other.kind_label()),
        }
    }

    /// UX-56：档位键名要能原样存进 `session.json` 再读回来。
    #[test]
    fn rule_keys_round_trip() {
        for rule in Rule::ALL {
            assert_eq!(Rule::from_key(rule.key()), rule);
        }
        assert_eq!(Rule::from_key("nonsense"), Rule::Auto);
    }

    #[test]
    fn text_files_take_the_line_view() {
        let left = temp("a.txt", b"one\ntwo\n");
        let right = temp("b.txt", b"one\nTWO\n");
        match build(
            &left,
            &right,
            Align::Standard,
            &fc_core::DiffOptions::default(),
            false,
        ) {
            FileView::Lines { kind, diff, .. } => {
                assert_eq!(kind, "文本");
                // 改动的行按「删旧 + 增新」对齐，行数不一定等于文件行数。
                assert!(diff.lines.len() >= 2, "got {}", diff.lines.len());
            }
            other => panic!("expected lines, got {}", other.kind_label()),
        }
    }

    #[test]
    fn table_view_pairs_rows_by_key_and_honours_tolerance() {
        // 行顺序不同、数值差在容差内：按主键对齐后应当一行不差（O5）。
        let left = temp(
            "t1.csv",
            b"id,name,amount\n1,A,10.00\n2,B,20.00\n3,C,30.00\n",
        );
        let right = temp(
            "t2.csv",
            b"id,name,amount\n3,C,30.004\n1,A,10.001\n2,B,20.00\n",
        );
        let view = table_view(
            &left,
            &right,
            &TableMode {
                key: 0,
                tolerance: 0.01,
                sheet: 0,
                map: Vec::new(),
                hidden: Vec::new(),
                precision: None,
            },
            Align::Standard,
            &fc_core::DiffOptions::default(),
        );
        match view {
            FileView::Lines { kind, diff, .. } => {
                assert_eq!(kind, "表格");
                assert!(
                    diff.summary.contains("按主键第 1 列对齐"),
                    "摘要要说清怎么对的：{}",
                    diff.summary
                );
                assert!(
                    diff.summary.contains("不同 0"),
                    "顺序不同 + 容差内不该算差异：{}",
                    diff.summary
                );
                // 对齐后三行左右完全一样，没有任何改动行。
                assert!(
                    diff.lines
                        .iter()
                        .all(|line| line.kind == crate::model::LineKind::Same),
                    "{:?}",
                    diff.lines
                        .iter()
                        .map(|line| (line.kind, line.text.clone()))
                        .collect::<Vec<_>>()
                );
            }
            other => panic!("expected lines, got {}", other.kind_label()),
        }
    }

    #[test]
    fn table_view_keeps_a_real_cell_change_visible() {
        let left = temp("u1.csv", b"id,v\n1,A\n");
        let right = temp("u2.csv", b"id,v\n1,B\n");
        let view = table_view(
            &left,
            &right,
            &TableMode {
                key: 0,
                tolerance: 0.0,
                sheet: 0,
                map: Vec::new(),
                hidden: Vec::new(),
                precision: None,
            },
            Align::Standard,
            &fc_core::DiffOptions::default(),
        );
        match view {
            FileView::Lines { diff, .. } => {
                assert!(
                    diff.lines
                        .iter()
                        .any(|line| line.kind != crate::model::LineKind::Same),
                    "改了一格必须看得见"
                );
            }
            other => panic!("expected lines, got {}", other.kind_label()),
        }
    }

    #[test]
    fn table_view_reads_the_sheet_you_pick() {
        // 两张工作表：第 1 张两边一样，第 2 张不同。选第 2 张才该看到差异（表 2/3 切换）。
        let sheet = |value: u32| {
            format!(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>{value}</v></c></row></sheetData></worksheet>"#
            )
        };
        let write = |path: &Path, second: u32| {
            let file = std::fs::File::create(path).expect("xlsx");
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            let entries: Vec<(&str, String)> = vec![
                ("[Content_Types].xml", "<Types/>".to_string()),
                (
                    "xl/workbook.xml",
                    r#"<workbook><sheets><sheet name="One" sheetId="1" r:id="rId1"/><sheet name="Two" sheetId="2" r:id="rId2"/></sheets></workbook>"#.to_string(),
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Target="worksheets/sheet2.xml"/></Relationships>"#.to_string(),
                ),
                ("xl/worksheets/sheet1.xml", sheet(7)),
                ("xl/worksheets/sheet2.xml", sheet(second)),
            ];
            for (name, body) in entries {
                zip.start_file(name, options).expect("entry");
                zip.write_all(body.as_bytes()).expect("write entry");
            }
            zip.finish().expect("finish");
        };
        let left =
            std::env::temp_dir().join(format!("fcmp-view-sheet-a-{}.xlsx", std::process::id()));
        let right =
            std::env::temp_dir().join(format!("fcmp-view-sheet-b-{}.xlsx", std::process::id()));
        write(&left, 1);
        write(&right, 2);

        let mode = |sheet: usize| TableMode {
            key: 0,
            tolerance: 0.0,
            sheet,
            map: Vec::new(),
            hidden: Vec::new(),
            precision: None,
        };
        let first = table_view(
            &left,
            &right,
            &mode(0),
            Align::Standard,
            &fc_core::DiffOptions::default(),
        );
        let second = table_view(
            &left,
            &right,
            &mode(1),
            Align::Standard,
            &fc_core::DiffOptions::default(),
        );
        match (first, second) {
            (FileView::Lines { diff: one, .. }, FileView::Lines { diff: two, .. }) => {
                assert!(
                    one.lines
                        .iter()
                        .all(|line| line.kind == crate::model::LineKind::Same),
                    "第 1 张两边一样：{:?}",
                    one.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>()
                );
                assert!(
                    two.lines
                        .iter()
                        .any(|line| line.kind != crate::model::LineKind::Same),
                    "第 2 张必须看得见差异"
                );
                assert!(
                    two.summary.contains("工作表「Two」"),
                    "摘要要说清看的是第几张：{}",
                    two.summary
                );
            }
            _ => panic!("expected table line views"),
        }
    }

    /// 两张工作簿的工作表**顺序不一样**：必须按表名配对（R2-3），而不是按位置硬套，
    /// 否则左右看到的根本不是同一张表；右表缺同名表时要在摘要里说明。
    #[test]
    fn sheets_pair_by_name_not_by_position() {
        let sheet_xml = |value: u32| {
            format!(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>{value}</v></c></row></sheetData></worksheet>"#
            )
        };
        let write = |path: &Path, names: &[(&str, u32)]| {
            let file = std::fs::File::create(path).expect("xlsx");
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            let mut book = String::from("<workbook><sheets>");
            let mut rels = String::from("<Relationships>");
            for (ix, (name, _)) in names.iter().enumerate() {
                let id = ix + 1;
                book.push_str(&format!(
                    r#"<sheet name="{name}" sheetId="{id}" r:id="rId{id}"/>"#
                ));
                rels.push_str(&format!(
                    r#"<Relationship Id="rId{id}" Target="worksheets/sheet{id}.xml"/>"#
                ));
            }
            book.push_str("</sheets></workbook>");
            rels.push_str("</Relationships>");
            for (name, body) in [
                ("[Content_Types].xml", "<Types/>".to_string()),
                ("xl/workbook.xml", book),
                ("xl/_rels/workbook.xml.rels", rels),
            ] {
                zip.start_file(name, options).expect("entry");
                zip.write_all(body.as_bytes()).expect("write entry");
            }
            for (ix, (_, value)) in names.iter().enumerate() {
                zip.start_file(format!("xl/worksheets/sheet{}.xml", ix + 1), options)
                    .expect("entry");
                zip.write_all(sheet_xml(*value).as_bytes()).expect("write");
            }
            zip.finish().expect("finish");
        };
        let pid = std::process::id();
        let left = std::env::temp_dir().join(format!("fcmp-pair-l-{pid}.xlsx"));
        let right = std::env::temp_dir().join(format!("fcmp-pair-r-{pid}.xlsx"));
        let renamed = std::env::temp_dir().join(format!("fcmp-pair-x-{pid}.xlsx"));
        write(&left, &[("One", 7), ("Two", 9)]);
        // 右表顺序反了，但「One」这一张内容也和左边不同（8 ≠ 7）。
        write(&right, &[("Two", 9), ("One", 8)]);
        // 第三本干脆没有「One」：只能退回按位置，并在摘要里说清楚。
        write(&renamed, &[("Beta", 7), ("Gamma", 9)]);
        let mode = TableMode {
            key: 0,
            tolerance: 0.0,
            sheet: 0,
            map: Vec::new(),
            hidden: Vec::new(),
            precision: None,
        };
        let opts = fc_core::DiffOptions::default();
        let FileView::Lines { diff, .. } = table_view(&left, &right, &mode, Align::Standard, &opts)
        else {
            panic!("expected lines");
        };
        assert!(diff.summary.contains("工作表「One」"), "{}", diff.summary);
        assert!(
            diff.lines
                .iter()
                .any(|line| line.kind != crate::model::LineKind::Same),
            "One 里 7 对 8 必须看得见差异"
        );
        let FileView::Lines { diff, .. } =
            table_view(&left, &renamed, &mode, Align::Standard, &opts)
        else {
            panic!("expected lines");
        };
        assert!(
            diff.summary.contains("右表没有「One」"),
            "缺表要说明白：{}",
            diff.summary
        );
    }

    #[test]
    fn binary_files_take_the_hex_view() {
        let left = temp("a.bin", &[0u8, 1, 2, 3, 0, 255, 0, 7]);
        let right = temp("b.bin", &[0u8, 1, 2, 3, 0, 254, 0, 7]);
        match build(
            &left,
            &right,
            Align::Standard,
            &fc_core::DiffOptions::default(),
            false,
        ) {
            FileView::Hex(hex) => {
                assert!(!hex.summary.identical);
                assert!(!hex.rows.is_empty());
            }
            other => panic!("expected hex, got {}", other.kind_label()),
        }
    }

    #[test]
    fn table_grid_keeps_cells_apart_and_marks_the_changed_column() {
        // R3：网格不补空格，一格就是一格；改过的列在 diff_cols 里。
        let left = temp("g1.csv", b"id,name,amount\n1,A,10\n");
        let right = temp("g2.csv", b"id,name,amount\n1,A,12\n");
        match table_grid(
            &left,
            &right,
            &TableMode {
                key: 0,
                tolerance: 0.0,
                sheet: 0,
                map: Vec::new(),
                hidden: Vec::new(),
                precision: None,
            },
            &fc_core::DiffOptions::default(),
        ) {
            FileView::Grid(data) => {
                assert_eq!(data.grid.columns, 3);
                assert_eq!(data.grid.header, vec!["id", "name", "amount"]);
                // 表头折成一行，不再占一行数据。
                assert_eq!(data.grid.rows.len(), 1);
                assert_eq!(data.grid.cell(0, 1, true), "A");
                assert_eq!(data.grid.cell(0, 2, false), "12");
                assert_eq!(data.grid.rows[0].diff_cols, vec![2]);
                assert!(data.grid.rows[0].differs());
                assert!(data.summary.contains("按主键第 1 列对齐"));
            }
            other => panic!("expected grid, got {}", other.kind_label()),
        }
    }

    #[test]
    fn grid_can_be_drawn_from_unsaved_bytes() {
        // 网格里有没有保存的格子改动时，按给进来的字节重画，磁盘上的原文不参与。
        let left = temp("m1.csv", b"id,name\n1,A\n");
        let right = temp("m2.csv", b"id,name\n1,B\n");
        let opts = fc_core::DiffOptions::default();
        let mode = TableMode {
            key: 0,
            tolerance: 0.0,
            sheet: 0,
            map: Vec::new(),
            hidden: Vec::new(),
            precision: None,
        };
        let right_now = b"id,name\n1,A\n";
        match table_grid_sides(
            &SideInput::Local(left),
            &SideInput::Local(right),
            None,
            Some(right_now),
            &mode,
            &opts,
        ) {
            FileView::Grid(data) => {
                assert_eq!(data.grid.rows.len(), 1);
                assert!(
                    !data.grid.rows[0].differs(),
                    "右侧内存里已经是 A，不该再报差异"
                );
            }
            other => panic!("expected grid, got {}", other.kind_label()),
        }
    }

    #[test]
    fn a_missing_side_still_shows_something() {
        let left = temp("only.txt", b"hello\n");
        let right = std::env::temp_dir().join("fcmp-view-does-not-exist.txt");
        let _ = std::fs::remove_file(&right);
        let view = build(
            &left,
            &right,
            Align::Standard,
            &fc_core::DiffOptions::default(),
            false,
        );
        assert_eq!(view.kind_label(), "文本");
        assert!(view.summary().contains("仅左侧"));
    }
}
