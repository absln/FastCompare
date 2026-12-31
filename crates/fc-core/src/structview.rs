//! 结构化格式的语义视图（`FMT-02` 起）：把 JSON / HTML / Word 摊成「一行一处」的表格，
//! 再交给表格对齐逻辑按**位置**配对，而不是按文本行碰运气。
//!
//! 为什么走表格：结构化比较真正要回答的是「同一个位置，两边不一样」，这正好就是
//! 表格视图的语义（主键列 + 逐格比）。所以这里只负责产出两张 `Table`，配对、着色、
//! 跳转全复用 `table::compare` 与网格视图，不再另造一套渲染。
//!
//! 表格的四列固定是：名称（按层级缩进）/ 路径 / 类型 / 值。
//! 主键列是「路径」——键顺序变了不会当成差异，只会在备注里说「顺序不同」。

use crate::table::{Table, TableOptions};

/// 结构化视图的种类，只影响标题与提示文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Json,
    Html,
    Word,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Json => "JSON 结构",
            Kind::Html => "HTML 结构",
            Kind::Word => "Word 块",
        }
    }

    /// 表格头四项，界面与对齐逻辑共用。
    pub fn header(self) -> Vec<String> {
        match self {
            Kind::Json => ["名称", "路径", "类型", "值"],
            Kind::Html => ["名称", "路径", "类型", "值"],
            Kind::Word => ["名称", "路径", "类型", "值"],
        }
        .iter()
        .map(|cell| (*cell).to_string())
        .collect()
    }
}

/// 两侧摊平后的表格，加上比较设置。
pub struct StructSides {
    pub kind: Kind,
    pub left: Table,
    pub right: Table,
    pub opts: TableOptions,
    /// 解析时的提醒（截断、非法片段、编码可疑……），界面接在摘要后面。
    pub notes: Vec<String>,
}

/// 一行摊平结果。
#[derive(Debug, Clone)]
pub struct FlatRow {
    /// 层级（0 = 根）。
    pub depth: usize,
    /// 这一行在人眼里的名字（对象的键、数组下标、HTML 标签、Word「段落 3」）。
    pub label: String,
    /// 位置标识：JSON 用 `.a.b[0]`，HTML 用 `html>body>div[1]`，Word 用 `p[3]`。
    pub path: String,
    /// 类型 / 形态，例如 `对象 · 3 项`、`字符串`、`数字`、`<p>`、`表格行`。
    pub kind: String,
    /// 值（容器行留空）。
    pub value: String,
    /// 值在原文里的字节区间（写回 `UX-09` 用；容器行是整个容器的区间）。
    pub span: (usize, usize),
}

impl FlatRow {
    /// 名称列的实际文字：按层级缩进，树的形状靠它看出来。
    pub fn indent_label(&self) -> String {
        format!("{}{}", "  ".repeat(self.depth), self.label)
    }
}

/// 把摊平结果装成 `Table`：第一行是表头。
pub fn table_of(kind: Kind, rows: &[FlatRow]) -> Table {
    let mut out = vec![kind.header()];
    out.extend(rows.iter().map(|row| {
        vec![
            row.indent_label(),
            row.path.clone(),
            row.kind.clone(),
            row.value.clone(),
        ]
    }));
    Table {
        rows: out,
        has_header: true,
    }
}

/// 结构化视图的比较设置：主键 = 路径列（下标 1），有表头，不认容差，
/// 一格就是原样文本（`"x "` 与 `"x"` 是两个值）。
pub fn options() -> TableOptions {
    TableOptions {
        key: Some(1),
        tolerance: 0.0,
        has_header: true,
        ignore_case: false,
        map: Vec::new(),
        exact_text: true,
        hidden: Vec::new(),
        precision: None,
    }
}

// ---------------------------------------------------------------- 显示开关

/// 结构视图的两个显示开关（`FMT-06`）：只看差异、按层折叠。
///
/// 只影响「看到哪些行」，不影响差异计数与写回：筛掉的行在摘要里照样算，
/// 真按 `Ctrl+R/L` 写回时也仍按路径找区间。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Filter {
    /// 只留「有差异的行 + 它们的祖先」。
    pub only_diff: bool,
    /// 折叠到这一层（`None` = 全展开；层号与 `FlatRow::depth` 一致，0 起）。
    pub max_depth: Option<usize>,
}

impl Filter {
    pub fn is_plain(&self) -> bool {
        !self.only_diff && self.max_depth.is_none()
    }

    /// 状态行 / 工具条上的一句话。
    pub fn label(&self) -> String {
        match (self.only_diff, self.max_depth) {
            (false, None) => "全部行".to_string(),
            (true, None) => "只看差异".to_string(),
            (false, Some(depth)) => format!("折叠到第 {depth} 层"),
            (true, Some(depth)) => format!("只看差异 · 折叠到第 {depth} 层"),
        }
    }
}

/// 按开关筛掉行（就地改 `Grid`），返回「被折叠掉的有差异行」数量。
///
/// 行里没有表头（表头单独在 `Grid::header`）；被折叠掉的行里若有差异，最近的、还留着的祖先行会补一句
/// 「下方 N 处不同」，免得看起来像「这一层完全一样」。
pub fn apply_filter(grid: &mut crate::table::Grid, filter: Filter) -> usize {
    if filter.is_plain() || grid.rows.is_empty() {
        return 0;
    }
    let cell = |row: &crate::table::GridRow, col: usize| -> String {
        row.left
            .get(col)
            .filter(|text| !text.is_empty())
            .or_else(|| row.right.get(col))
            .cloned()
            .unwrap_or_default()
    };
    let paths: Vec<String> = grid.rows.iter().map(|row| cell(row, 1)).collect();
    let depths: Vec<usize> = grid
        .rows
        .iter()
        .map(|row| {
            let label = cell(row, 0);
            label.len().saturating_sub(label.trim_start().len()) / 2
        })
        .collect();
    let differs: Vec<bool> = grid.rows.iter().map(|row| row.differs()).collect();

    let mut keep = vec![true; grid.rows.len()];
    if let Some(max) = filter.max_depth {
        for index in 0..keep.len() {
            if depths[index] > max {
                keep[index] = false;
            }
        }
    }
    if filter.only_diff {
        // 差异行的所有祖宗 + 自己：路径按分隔符切前缀，`div[1]>p[2]@class` 会带出
        // `div[1]`、`div[1]>p[2]`、还有它自己。
        let mut wanted: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for index in 0..keep.len() {
            if differs[index] {
                wanted.insert(paths[index].as_str());
                for (at, ch) in paths[index].char_indices() {
                    if at > 0 && matches!(ch, '>' | '.' | '/' | '@' | '[') {
                        wanted.insert(&paths[index][..at]);
                    }
                }
            }
        }
        for index in 0..keep.len() {
            // 路径为空的是文档根那一行（JSON 的「根」）：留着当骨架，不然层级会断头。
            if !paths[index].is_empty() && !wanted.contains(paths[index].as_str()) {
                keep[index] = false;
            }
        }
    }

    // 折叠掉的有差异行：给最近的、还留着的祖先行记一笔。
    let mut notes: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut hidden = 0usize;
    for index in 0..keep.len() {
        if keep[index] || !differs[index] {
            continue;
        }
        hidden += 1;
        let mut cursor = index;
        while cursor > 0 {
            cursor -= 1;
            let is_ancestor = depths[cursor] < depths[index] && keep[cursor];
            if is_ancestor {
                *notes.entry(cursor).or_insert(0) += 1;
                break;
            }
        }
    }

    let mut kept_rows = Vec::with_capacity(grid.rows.len());
    for (index, mut row) in std::mem::take(&mut grid.rows).into_iter().enumerate() {
        if keep[index] {
            if let Some(count) = notes.get(&index) {
                let extra = format!("下方 {count} 处不同（Ctrl+E 展开）");
                row.note = if row.note.is_empty() {
                    extra
                } else {
                    format!("{} · {extra}", row.note)
                };
            }
            kept_rows.push(row);
        }
    }
    grid.rows = kept_rows;
    hidden
}

// ---------------------------------------------------------------- JSON

/// 结构化视图「整份同步」要改哪几处（只算不写）。
pub struct SyncPlan {
    /// 要写的 `(路径, 新原文)`。
    pub edits: Vec<(String, String)>,
    /// 对面没有对应位置、写不了的处数。
    pub orphan: usize,
    /// 新文本的字节总数（确认条上给人估个量）。
    pub bytes: u64,
}

/// 从网格的差异行推出「目标侧要改哪几处」（`UX-09` / `FMT-02`）：
/// 只挑两侧都在、源侧有原文区间、目标侧这一格确实和源侧不一样的行。
/// `target_has` 判断目标侧有没有这个路径的区间（对面独有的行写不了）。
pub fn sync_edits(
    rows: &[crate::table::GridRow],
    value_col: usize,
    source_text: &str,
    source_is_left: bool,
    source_spans: &[(String, (usize, usize))],
    target_has: &dyn Fn(&str) -> bool,
) -> SyncPlan {
    let mut plan = SyncPlan {
        edits: Vec::new(),
        orphan: 0,
        bytes: 0,
    };
    for row in rows {
        if !row.differs() {
            continue;
        }
        if row.left_row.is_none() || row.right_row.is_none() {
            plan.orphan += 1;
            continue;
        }
        let cells = if row.left.is_empty() {
            &row.right
        } else {
            &row.left
        };
        let path = cells.get(1).cloned().unwrap_or_default();
        if path.is_empty() {
            continue;
        }
        let Some(span) = source_spans
            .iter()
            .find(|(key, _)| key == &path)
            .map(|(_, span)| *span)
        else {
            plan.orphan += 1;
            continue;
        };
        let Some(raw) = source_text.get(span.0..span.1) else {
            plan.orphan += 1;
            continue;
        };
        let source_cell = if source_is_left {
            row.left.get(value_col)
        } else {
            row.right.get(value_col)
        };
        let target_cell = if source_is_left {
            row.right.get(value_col)
        } else {
            row.left.get(value_col)
        };
        if target_cell.is_some() && target_cell == source_cell {
            continue;
        }
        if !target_has(&path) {
            plan.orphan += 1;
            continue;
        }
        plan.bytes += raw.len() as u64;
        plan.edits.push((path, raw.to_string()));
    }
    plan
}

/// 用户要写进某一格的那段文本是不是**一个** JSON 值（对象 / 数组 / 字符串 / 数字 / 字面量都行）。
///
/// 用 `serde_json` 判，比自己的摊平解析严格：允许 `{"a":1}` 这样的对象值，
/// 但拒绝 `1 2` 这种一段里塞两个值、也拒绝尾随逗号。
pub fn json_value_check(text: &str) -> Result<(), String> {
    serde_json::from_str::<serde_json::Value>(text)
        .map(|_| ())
        .map_err(|err| format!("不是合法的 JSON 值：{err}"))
}

/// 按路径把值换成新原文（`UX-09` 的 JSON 部分）：只替换那几段字节，其余空格、缩进、
/// 键顺序、换行风格全部原样。换完必须仍是合法 JSON，否则整批不写。
pub fn patch_json(
    text: &str,
    spans: &[(String, (usize, usize))],
    edits: &[(String, String)],
) -> Result<String, String> {
    for (_, new_text) in edits {
        json_value_check(new_text)?;
    }
    let patched = splice_values(text, spans, edits)?;
    // 写完还要能按同一套摊平解析回来——否则视图会当场变白，宁可不写。
    json_rows(patched.as_bytes())
        .map_err(|err| format!("写回去 JSON 就不合法了（{err}），没有写"))?;
    Ok(patched)
}

/// 纯拼接：把 `text` 里几段区间换成新文本。区间按起点排序后从前往后接，
/// 重叠或越界一律拒绝（宁可报错，不要悄悄写坏文件）。
pub fn splice_values(
    text: &str,
    spans: &[(String, (usize, usize))],
    edits: &[(String, String)],
) -> Result<String, String> {
    let mut picked: Vec<(usize, usize, &str)> = Vec::with_capacity(edits.len());
    for (path, new_text) in edits {
        let span = spans
            .iter()
            .find(|(key, _)| key == path)
            .map(|(_, span)| *span)
            .ok_or_else(|| format!("「{path}」在原文里找不到位置，没有写"))?;
        picked.push((span.0, span.1, new_text.as_str()));
    }
    picked.sort_by_key(|(start, end, _)| (*start, *end));
    let mut out = String::with_capacity(text.len());
    let mut at = 0usize;
    for (start, end, new_text) in picked {
        if start > end || end > text.len() || start < at {
            return Err("改动区间互相重叠或越界，没有写".to_string());
        }
        out.push_str(&text[at..start]);
        out.push_str(new_text);
        at = end;
    }
    out.push_str(&text[at..]);
    Ok(out)
}

/// JSON 一侧的摊平结果：表格 + 每个路径对应的值区间（写回用）。
#[derive(Debug)]
pub struct JsonSide {
    pub rows: Vec<FlatRow>,
    pub notes: Vec<String>,
}

impl JsonSide {
    pub fn table(&self) -> Table {
        table_of(Kind::Json, &self.rows)
    }

    /// 某个路径（`.a.b[0]`）的值在原文里的字节区间。
    pub fn span(&self, path: &str) -> Option<(usize, usize)> {
        self.rows
            .iter()
            .find(|row| row.path == path)
            .map(|row| row.span)
    }
}

/// 两侧 JSON 的语义视图。任一侧解析失败就把原因放进 `notes`，让界面退回文本视图。
pub fn json_sides(left: Option<&[u8]>, right: Option<&[u8]>) -> Result<StructSides, String> {
    let mut notes = Vec::new();
    let one = |bytes: Option<&[u8]>, side: &str| -> Result<JsonSide, String> {
        let Some(bytes) = bytes else {
            return Ok(JsonSide {
                rows: Vec::new(),
                notes: Vec::new(),
            });
        };
        match json_rows(bytes) {
            Ok(side_rows) => Ok(side_rows),
            Err(err) => Err(format!("{side}：{err}")),
        }
    };
    let left_side = one(left, "左侧")?;
    let right_side = one(right, "右侧")?;
    notes.extend(left_side.notes.iter().cloned());
    notes.extend(right_side.notes.iter().cloned());
    Ok(StructSides {
        kind: Kind::Json,
        left: left_side.table(),
        right: right_side.table(),
        opts: options(),
        notes,
    })
}

// ---------------------------------------------------------------- Word

/// 一块内容：Word 的段落或表格单元格（由 `office::docx_blocks` 产出）。
#[derive(Debug, Clone)]
pub struct Block {
    pub label: String,
    pub path: String,
    pub kind: String,
    pub depth: usize,
    pub text: String,
}

pub fn block_rows(blocks: Vec<Block>) -> Rows {
    Rows {
        rows: blocks
            .into_iter()
            .map(|block| FlatRow {
                depth: block.depth,
                label: block.label,
                path: block.path,
                kind: block.kind,
                value: block.text,
                // 块在 zip 里的 XML 上，没有「原文区间」可写：区间给空，写回一律拒。
                span: (0, 0),
            })
            .collect(),
        notes: Vec::new(),
    }
}

/// Word 语义视图（`FMT-04`）：段落一块、表格一格，按 `p[N]` / `tbl[T].r[R].c[C]` 配对。
///
/// 段落序号是把正文里所有段落（含表格单元格里的）一起数的，所以在前面插一段后面的序号
/// 会整体后移——这时按位置看就行，或者 `Ctrl+G` 回到原文。表格按坐标配，加行删列只动那几格。
pub fn word_sides(
    left: Option<&std::path::Path>,
    right: Option<&std::path::Path>,
) -> Result<StructSides, String> {
    let one = |path: Option<&std::path::Path>, side: &str| -> Result<Rows, String> {
        let Some(path) = path else {
            return Ok(Rows::default());
        };
        crate::office::docx_blocks(path)
            .map(block_rows)
            .map_err(|err| format!("{side}读取失败（{err}）"))
    };
    let left_side = one(left, "左侧 ")?;
    let right_side = one(right, "右侧 ")?;
    let mut notes = left_side.notes.clone();
    notes.extend(right_side.notes.iter().cloned());
    notes.push("Word 只读，改内容用 Ctrl+G 看原文".to_string());
    Ok(StructSides {
        kind: Kind::Word,
        left: left_side.table(Kind::Word),
        right: right_side.table(Kind::Word),
        opts: options(),
        notes,
    })
}

// ---------------------------------------------------------------- HTML

/// 单侧的摊平结果（HTML / Word 共用这个形状）。
#[derive(Debug, Default)]
pub struct Rows {
    pub rows: Vec<FlatRow>,
    pub notes: Vec<String>,
}

impl Rows {
    pub fn table(&self, kind: Kind) -> Table {
        table_of(kind, &self.rows)
    }

    pub fn spans(&self) -> Vec<(String, (usize, usize))> {
        self.rows
            .iter()
            .map(|row| (row.path.clone(), row.span))
            .collect()
    }
}

/// 两侧 HTML 的语义视图（`FMT-05`）：按元素路径配对，属性单独成行，直接文本单独成行。
pub fn html_sides(left: Option<&[u8]>, right: Option<&[u8]>) -> Result<StructSides, String> {
    let one = |bytes: Option<&[u8]>, side: &str| -> Result<Rows, String> {
        let Some(bytes) = bytes else {
            return Ok(Rows::default());
        };
        html_rows(bytes).map_err(|err| format!("{side}：{err}"))
    };
    let left_side = one(left, "左侧")?;
    let right_side = one(right, "右侧")?;
    let mut notes = left_side.notes.clone();
    notes.extend(right_side.notes.iter().cloned());
    Ok(StructSides {
        kind: Kind::Html,
        left: left_side.table(Kind::Html),
        right: right_side.table(Kind::Html),
        opts: options(),
        notes,
    })
}

/// 只认结构的 HTML 扫描：标签、属性、文本、注释。不是浏览器级解析器，
/// 但足够把「哪个元素的哪个属性 / 哪段文字变了」指出来。
///
/// 每处产出：元素行（`<div #main>`）、属性行（`@class`）、文本行（`#text`）。
/// 路径形如 `html>body>div[1]>p[2]`，属性再加 `@class`，文本再加 `/text()`。
pub fn html_rows(bytes: &[u8]) -> Result<Rows, String> {
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ];
    // 带 BOM 的 HTML 一样常见：那条 `\u{feff}` 会变成一个文本节点，白算一处差异。
    let bytes = strip_bom(bytes);
    let text = String::from_utf8_lossy(bytes);
    let mut out = Rows::default();
    if text.contains('\u{fffd}') {
        out.notes
            .push("文件不是 UTF-8，解码时有替换字符".to_string());
    }
    // 归一化成小写再扫描会破坏原文的字节区间，所以这里直接在原文上扫、比较时再折小写。
    let mut pos = 0usize;
    let src: &str = &text;
    // 每层正在打开的元素：`(名字, 路径, 同名序号)`。
    let mut stack: Vec<(String, String, usize)> = Vec::new();
    // 同一个父路径下同名元素出现过几次：兄弟同名元素靠它区分出 `div[1]` / `div[2]`。
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    while pos < src.len() {
        if let Some(offset) = src[pos..].find('<') {
            // 标签前面的文字就是上一层元素的直接文本。
            if offset > 0 {
                let raw = &src[pos..pos + offset];
                push_html_text(&mut out, &stack, raw, pos, pos + offset);
                pos += offset;
            }
        } else {
            let raw = &src[pos..];
            push_html_text(&mut out, &stack, raw, pos, src.len());
            break;
        }
        let rest = &src[pos..];
        if rest.starts_with("<!--") {
            pos = rest.find("-->").map(|at| pos + at + 3).unwrap_or(src.len());
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            pos = rest.find('>').map(|at| pos + at + 1).unwrap_or(src.len());
            continue;
        }
        if rest.starts_with("</") {
            let name = rest[2..rest.find('>').unwrap_or(rest.len())]
                .trim()
                .to_ascii_lowercase();
            // 关到最近一个同名元素（容错：野生的闭合标签直接忽略）。
            if let Some(at) = stack.iter().rposition(|(open, _, _)| *open == name) {
                stack.truncate(at);
            }
            pos = rest.find('>').map(|at| pos + at + 1).unwrap_or(src.len());
            continue;
        }
        // 开标签：读到 `>`，属性里的引号里也可能有 `>`，要跳过引号。
        let Some(tag_end) = scan_tag_end(rest) else {
            break;
        };
        let inner = &rest[1..tag_end];
        let self_closing = inner.trim_end().ends_with('/');
        let inner_clean = inner.trim_end().trim_end_matches('/').trim_end();
        let name_end = inner_clean
            .find(|ch: char| ch.is_whitespace())
            .unwrap_or(inner_clean.len());
        let name = inner_clean[..name_end].to_ascii_lowercase();
        if name.is_empty() {
            pos += tag_end + 1;
            continue;
        }
        let attrs = scan_attrs(&inner_clean[name_end..], pos + 1 + name_end);
        let parent = stack
            .iter()
            .map(|(_, path, _)| path.as_str())
            .collect::<Vec<_>>()
            .join(">");
        let counter = seen.entry(format!("{parent}/{name}")).or_insert(0);
        *counter += 1;
        let nth = *counter;
        let path = if parent.is_empty() {
            format!("{name}[{nth}]")
        } else {
            format!("{parent}>{name}[{nth}]")
        };
        let marks = attrs
            .iter()
            .filter_map(|attr| match attr.name.as_str() {
                // 只标 id：class 变了由 `@class` 那一行报，别在元素行上重复一次。
                "id" => Some(format!(" #{}", attr.value)),
                _ => None,
            })
            .collect::<String>();
        out.rows.push(FlatRow {
            depth: stack.len(),
            label: format!("<{name}{marks}>"),
            path: path.clone(),
            kind: "元素".to_string(),
            // 属性各有各的行，这里不重复列。
            value: String::new(),
            span: (pos, pos + tag_end + 1),
        });
        for attr in &attrs {
            out.rows.push(FlatRow {
                depth: stack.len() + 1,
                label: format!("@{}", attr.name),
                path: format!("{path}@{}", attr.name),
                kind: "属性".to_string(),
                // `class` / `style` 归一（`FMT-08`）：多 class 的顺序、样式里的空格
                // 都不算差异——写回仍替换原文区间，改完是归一后的写法。
                value: normalize_attr(&attr.name, &attr.value),
                span: attr.span,
            });
        }
        let is_void = VOID.contains(&name.as_str()) || self_closing;
        pos += tag_end + 1;
        if name == "script" || name == "style" {
            // 脚本 / 样式的内容不当文本比：字节太多、差异太碎，连标签一起跳过。
            let close = format!("</{name}");
            let end = src[pos..]
                .to_ascii_lowercase()
                .find(&close)
                .map(|at| pos + at)
                .unwrap_or(src.len());
            pos = end;
            continue;
        }
        if !is_void {
            stack.push((name, path, nth));
        }
    }
    if out.rows.len() >= MAX_JSON_ROWS {
        out.notes
            .push(format!("结构太大，只摊开了前 {MAX_JSON_ROWS} 行"));
    }
    Ok(out)
}

struct HtmlAttr {
    name: String,
    value: String,
    span: (usize, usize),
}

/// 读到标签的 `>`（跳过属性值里的引号）。
fn scan_tag_end(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let mut quote: Option<u8> = None;
    for (ix, byte) in bytes.iter().enumerate().skip(1) {
        match (quote, byte) {
            (None, b'"') | (None, b'\'') => quote = Some(*byte),
            (Some(open), byte) if byte == &open => quote = None,
            (None, b'>') => return Some(ix),
            _ => {}
        }
    }
    None
}

/// 扫属性：`name="value"` / `name='value'` / `name=value` / 裸 `name`。
fn scan_attrs(chunk: &str, base: usize) -> Vec<HtmlAttr> {
    let mut out = Vec::new();
    let mut ix = 0usize;
    let bytes = chunk.as_bytes();
    while ix < chunk.len() {
        while ix < chunk.len() && (bytes[ix] as char).is_whitespace() {
            ix += 1;
        }
        let start = ix;
        while ix < chunk.len() && !(bytes[ix] as char).is_whitespace() && bytes[ix] != b'=' {
            ix += 1;
        }
        if start == ix {
            break;
        }
        let name = chunk[start..ix].to_ascii_lowercase();
        while ix < chunk.len() && (bytes[ix] as char).is_whitespace() {
            ix += 1;
        }
        let mut value = String::new();
        let mut span = (base + start, base + ix);
        if ix < chunk.len() && bytes[ix] == b'=' {
            ix += 1;
            while ix < chunk.len() && (bytes[ix] as char).is_whitespace() {
                ix += 1;
            }
            if ix < chunk.len() && (bytes[ix] == b'"' || bytes[ix] == b'\'') {
                let quote = bytes[ix];
                let open = ix;
                ix += 1;
                let value_start = ix;
                while ix < chunk.len() && bytes[ix] != quote {
                    ix += 1;
                }
                value = chunk[value_start..ix].to_string();
                span = (base + value_start, base + ix);
                if ix < chunk.len() {
                    ix += 1;
                }
                let _ = open;
            } else {
                let value_start = ix;
                while ix < chunk.len() && !(bytes[ix] as char).is_whitespace() {
                    ix += 1;
                }
                value = chunk[value_start..ix].to_string();
                span = (base + value_start, base + ix);
            }
        }
        if !name.is_empty() {
            out.push(HtmlAttr { name, value, span });
        }
    }
    out
}

/// 一层元素的直接文本：合并空白（HTML 里连续空格不表意），空的不出.
fn push_html_text(
    out: &mut Rows,
    stack: &[(String, String, usize)],
    raw: &str,
    start: usize,
    end: usize,
) {
    let tidy = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if tidy.is_empty() {
        return;
    }
    // 栈里存的是每层自己的完整路径，最里面那个才是这段文字的父元素。
    let path = match stack.last() {
        Some((_, parent, _)) => format!("{parent}/text()"),
        None => "/text()".to_string(),
    };
    out.rows.push(FlatRow {
        depth: stack.len(),
        label: "#text".to_string(),
        path,
        kind: "文本".to_string(),
        value: tidy,
        span: (start, end),
    });
}

/// 按格式挑写回口径：JSON 写完要仍是合法 JSON；HTML 只拦会把标签写坏的值；
/// Word 的块在 zip 的 XML 里，结构视图只读。
pub fn patch_values(
    kind: Kind,
    text: &str,
    spans: &[(String, (usize, usize))],
    edits: &[(String, String)],
) -> Result<String, String> {
    match kind {
        Kind::Json => patch_json(text, spans, edits),
        Kind::Html => {
            for (path, value) in edits {
                if value.contains('<') || value.contains('>') {
                    return Err(format!(
                        "HTML 的{path}里不能出现 < 或 >（会被当成标签），这次没写"
                    ));
                }
            }
            let out = splice_values(text, spans, edits)?;
            // 写完再扫一遍：容错扫描本来就不会失败，这里只是确认没把结构扫崩。
            let rows = html_rows(out.as_bytes())?;
            if rows.rows.is_empty() && !out.trim().is_empty() {
                return Err("写完之后扫不出任何元素，这次没写".to_string());
            }
            Ok(out)
        }
        Kind::Word => Err("Word 结构视图只读：改内容用 Ctrl+G 看原文".to_string()),
    }
}

/// 去掉开头的 UTF-8 BOM（有人存了两遍，那就去两遍 —— 反正 BOM 不承载内容）。
fn strip_bom(mut bytes: &[u8]) -> &[u8] {
    const BOM: &[u8] = &[0xef, 0xbb, 0xbf];
    while let Some(rest) = bytes.strip_prefix(BOM) {
        bytes = rest;
    }
    bytes
}

/// 单个 JSON 文档摊平成行。语法错就返回人能读懂的位置说明。
pub fn json_rows(bytes: &[u8]) -> Result<JsonSide, String> {
    // 带 UTF-8 BOM 的文件（Windows 上的记事本、PowerShell 默认就这么存）以前在这里
    // 直接解析失败、整份退回文本视图，于是「内容一样、只是多三字节 BOM」也报差异。
    let bytes = strip_bom(bytes);
    let text = String::from_utf8_lossy(bytes);
    let mut parser = Parser {
        src: &text,
        pos: 0,
        rows: Vec::new(),
        notes: Vec::new(),
        cap: MAX_JSON_ROWS,
        truncated: false,
    };
    parser.skip_ws();
    if parser.pos >= parser.src.len() {
        return Err("文件是空的".to_string());
    }
    parser.value(0, "", "根")?;
    parser.skip_ws();
    if parser.pos < parser.src.len() {
        return Err(parser.error("值的后面还有多余内容"));
    }
    // 数组里有 `id` 的元素按 id 认人（`FMT-08`）：中间插一个，后面不会全红。
    rekey_arrays_by_id(&mut parser.rows);
    let mut notes = std::mem::take(&mut parser.notes);
    if parser.truncated {
        notes.push(format!("结构太大，只摊开了前 {MAX_JSON_ROWS} 行"));
    }
    if text.contains('\u{fffd}') {
        notes.push("文件不是 UTF-8，解码时有替换字符".to_string());
    }
    Ok(JsonSide {
        rows: parser.rows,
        notes,
    })
}

/// 结构化视图最多摊多少行：再大就只摊前这么多，剩下用十六进制 / 文本看。
pub const MAX_JSON_ROWS: usize = 20_000;

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    rows: Vec<FlatRow>,
    notes: Vec<String>,
    cap: usize,
    truncated: bool,
}

impl Parser<'_> {
    fn bytes(&self) -> &[u8] {
        self.src.as_bytes()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(byte) = self.peek() {
            if byte == b' ' || byte == b'\t' || byte == b'\n' || byte == b'\r' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// 解析失败时说清「第几行第几列」，别只回一句 error。
    fn error(&self, what: &str) -> String {
        let before = &self.src[..self.pos.min(self.src.len())];
        let line = before.matches('\n').count() + 1;
        let col = before
            .rsplit('\n')
            .next()
            .map(|tail| tail.chars().count() + 1)
            .unwrap_or(1);
        format!("第 {line} 行第 {col} 列：{what}")
    }

    fn push(&mut self, row: FlatRow) {
        if self.rows.len() >= self.cap {
            self.truncated = true;
            return;
        }
        self.rows.push(row);
    }

    fn value(&mut self, depth: usize, path: &str, label: &str) -> Result<(), String> {
        self.skip_ws();
        let start = self.pos;
        match self.peek() {
            Some(b'{') => self.object(depth, path, label, start),
            Some(b'[') => self.array(depth, path, label, start),
            Some(b'"') => {
                let inner = self.string_literal()?;
                let end = self.pos;
                self.push(FlatRow {
                    depth,
                    label: label.to_string(),
                    path: path.to_string(),
                    kind: "字符串".to_string(),
                    value: readable_string(&inner),
                    span: (start, end),
                });
                Ok(())
            }
            Some(_) => {
                let word = self.scalar()?;
                let end = self.pos;
                let kind = if word == "true" || word == "false" {
                    "布尔"
                } else if word == "null" {
                    "空"
                } else if is_number(&word) {
                    "数字"
                } else {
                    return Err(self.error(&format!("认不出的值「{word}」")));
                };
                self.push(FlatRow {
                    depth,
                    label: label.to_string(),
                    path: path.to_string(),
                    kind: kind.to_string(),
                    value: word,
                    span: (start, end),
                });
                Ok(())
            }
            None => Err(self.error("这里应该有一个值，但文件结束了")),
        }
    }

    fn object(
        &mut self,
        depth: usize,
        path: &str,
        label: &str,
        start: usize,
    ) -> Result<(), String> {
        self.pos += 1; // {
        let mut count = 0usize;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                Some(b'"') => {}
                Some(_) => return Err(self.error("对象的键必须是带引号的字符串")),
                None => return Err(self.error("对象没有闭合的 }")),
            }
            let key_start = self.pos;
            // 键也按语义写法归一：`"\u540d\u79f0"` 和 `"名称"` 是同一个键，
            // 否则路径一对不上，整支都被算成「仅左 / 仅右」。
            let key = readable_string(&self.string_literal()?);
            let key_end = self.pos;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.error("键的后面缺冒号"));
            }
            self.pos += 1;
            let child = format!("{path}{}", json_step(&key));
            self.value(depth + 1, &child, &key)?;
            count += 1;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(self.error("对象里缺逗号或 }")),
            }
            let _ = (key_start, key_end);
        }
        // 容器行插在子行前面：树要从父往子读，这里把刚 push 的那几行挪开再插。
        let end = self.pos;
        self.insert_parent(depth, path, label, format!("对象 · {count} 项"), start, end);
        Ok(())
    }

    fn array(&mut self, depth: usize, path: &str, label: &str, start: usize) -> Result<(), String> {
        self.pos += 1; // [
        let mut count = 0usize;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                None => return Err(self.error("数组没有闭合的 ]")),
                _ => {}
            }
            let child = format!("{path}[{count}]");
            self.value(depth + 1, &child, &format!("[{count}]"))?;
            count += 1;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(self.error("数组里缺逗号或 ]")),
            }
        }
        let end = self.pos;
        self.insert_parent(depth, path, label, format!("数组 · {count} 项"), start, end);
        Ok(())
    }

    /// 容器行要在自己的第一个子行前面，所以子行是「先写后插」。
    fn insert_parent(
        &mut self,
        depth: usize,
        path: &str,
        label: &str,
        kind: String,
        start: usize,
        end: usize,
    ) {
        if self.rows.len() >= self.cap {
            self.truncated = true;
            return;
        }
        // 找到属于这个容器的第一行：深度更深、路径以本容器路径开头。
        let at = self
            .rows
            .iter()
            .position(|row| row.path.starts_with(path) && row.depth > depth)
            .unwrap_or(self.rows.len());
        self.rows.insert(
            at,
            FlatRow {
                depth,
                label: label.to_string(),
                path: path.to_string(),
                kind,
                value: String::new(),
                span: (start, end),
            },
        );
    }

    /// 读一个带引号的字符串，返回里面的原文（不再解转义——写回要的是原文）。
    fn string_literal(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(self.error("这里应该是一个字符串"));
        }
        self.pos += 1;
        let start = self.pos;
        loop {
            match self.peek() {
                Some(b'\\') => {
                    self.pos += 2;
                    if self.pos > self.src.len() {
                        return Err(self.error("字符串里的转义被截断"));
                    }
                }
                Some(b'"') => {
                    let inner = self.src[start..self.pos].to_string();
                    self.pos += 1;
                    return Ok(inner);
                }
                Some(_) => self.pos += 1,
                None => return Err(self.error("字符串没有闭合的引号")),
            }
        }
    }

    /// 数字 / true / false / null：读到分隔符为止。
    fn scalar(&mut self) -> Result<String, String> {
        let start = self.pos;
        while let Some(byte) = self.peek() {
            if matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                break;
            }
            self.pos += 1;
        }
        if start == self.pos {
            return Err(self.error("这里应该有一个值"));
        }
        Ok(self.src[start..self.pos].to_string())
    }
}

/// 把字符串字面量里的**不影响含义**的转义写成原字符（`\u4e2d` → `中`、`\/` → `/`）。
///
/// 只解这两种：JSON 允许同一段文本用不同写法表示，用户说「属性值相同就没有差异」，
/// 那么 `"x\/y"` 和 `"x/y"` 必须判成同一格。`\"`、`\\` 和 `\n` 这类留着原文 ——
/// 编辑器改的就是这一段文本，真解出来反而让人不知道该写什么（控制字符还会把网格撑坏）。
fn readable_string(inner: &str) -> String {
    if !inner.contains('\\') {
        return inner.to_string();
    }
    let bytes = inner.as_bytes();
    let mut out = String::with_capacity(inner.len());
    let mut at = 0usize;
    while at < bytes.len() {
        if bytes[at] != b'\\' || at + 1 >= bytes.len() {
            let ch = inner[at..].chars().next().unwrap_or('\\');
            out.push(ch);
            at += ch.len_utf8();
            continue;
        }
        match bytes[at + 1] {
            b'/' => {
                out.push('/');
                at += 2;
            }
            b'u' => match json_unicode_escape(inner, at) {
                Some((ch, next)) => {
                    out.push(ch);
                    at = next;
                }
                None => {
                    out.push('\\');
                    at += 1;
                }
            },
            _ => {
                out.push('\\');
                at += 1;
            }
        }
    }
    out
}

/// `inner[at..]` 以 `\uXXXX`（可能配上一对代理）开头时解出一个字符，返回（字符, 下一个位置）。
fn json_unicode_escape(inner: &str, at: usize) -> Option<(char, usize)> {
    let bytes = inner.as_bytes();
    let hex = |start: usize| -> Option<u32> {
        let part = inner.get(start..start + 4)?;
        if !part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(part, 16).ok()
    };
    let first = hex(at + 2)?;
    // 高代理后面紧跟一个 `\uXXXX` 低代理：两个码元拼成一个字符。
    if (0xd800..0xdc00).contains(&first) {
        if bytes.get(at + 6) == Some(&b'\\') && bytes.get(at + 7) == Some(&b'u') {
            if let Some(second) = hex(at + 8) {
                if (0xdc00..0xe000).contains(&second) {
                    let code = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
                    if let Some(ch) = char::from_u32(code) {
                        return Some((ch, at + 12));
                    }
                }
            }
        }
        return None;
    }
    match char::from_u32(first) {
        // 控制字符（`\u0009` 之类）留着原样，网格一格一行。
        Some(ch) if !ch.is_control() => Some((ch, at + 6)),
        _ => None,
    }
}

/// 属性值归一（`FMT-08`）：`class` 是一组无序的词，`style` 里的空白和末尾分号
/// 不影响含义。比较用归一后的文本，写回仍替换原文那段区间。
fn normalize_attr(name: &str, value: &str) -> String {
    match name {
        "class" => {
            let mut tokens: Vec<&str> = value.split_whitespace().collect();
            tokens.sort_unstable();
            tokens.dedup();
            tokens.join(" ")
        }
        // 带引号 / `url(...)` 的样式可能藏着分号，碰这种原样放着，别猜。
        "style" if !value.contains(['"', '\'']) && !value.to_ascii_lowercase().contains("url(") => {
            value
                .split(';')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(|part| match part.split_once(':') {
                    Some((key, val)) => format!("{}:{}", key.trim(), val.trim()),
                    None => part.to_string(),
                })
                .collect::<Vec<_>>()
                .join(";")
        }
        _ => value.to_string(),
    }
}

/// 数组元素认 `id`（`FMT-08`）：`.items[3].id = "sku-7"` 时把这一支的路径改写成
/// `.items[id=sku-7]`，于是一侧插入 / 删掉中间一个元素，只有那一个元素红，后面的不会
/// 被当成「全改了」。同一数组里重号的（数据本身有问题）保持下标，免得两行抢一条路径。
const ID_KEYS: [&str; 5] = ["id", "_id", "ID", "Id", "key"];

fn rekey_arrays_by_id(rows: &mut [FlatRow]) {
    // 先收集「元素路径 → id 文本」。
    let mut found: Vec<(String, String)> = Vec::new();
    for row in rows.iter() {
        if !matches!(row.kind.as_str(), "字符串" | "数字" | "布尔") {
            continue;
        }
        let Some((base, key)) = row.path.rsplit_once('.') else {
            continue;
        };
        if !ID_KEYS.contains(&key) || !base.ends_with(']') {
            continue;
        }
        // 元素的直接路径是 `.arr[3]`：`[` 前面得有字母或 `]`，别把 `.a["k[0]"]` 认进来。
        let Some(bracket) = base.rfind('[') else {
            continue;
        };
        if bracket == 0
            || !base[bracket + 1..base.len() - 1]
                .bytes()
                .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let id = row.value.trim();
        if id.is_empty() || id.contains('"') {
            continue;
        }
        found.push((base.to_string(), id.to_string()));
    }
    if found.is_empty() {
        return;
    }

    // 同一数组里 id 重号的两条都不要动（分不清谁是谁）。
    let array_of = |base: &str| -> String { base[..base.rfind('[').unwrap_or(0)].to_string() };
    let mut dup: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for (base, id) in &found {
        if !seen.insert((array_of(base), id.clone())) {
            dup.insert((array_of(base), id.clone()));
        }
    }
    let mut rekeys: Vec<(String, String)> = found
        .into_iter()
        .filter(|(base, id)| !dup.contains(&(array_of(base), id.clone())))
        .collect();
    // 由深到浅：里层先改，外层的前缀还是原样，一次就能改全。
    rekeys.sort_by_key(|(base, _)| std::cmp::Reverse(base.len()));
    rekeys.dedup();

    for (base, id) in rekeys {
        let head = &base[..base.rfind('[').unwrap_or(0)];
        let new_base = format!("{head}[id={id}]");
        let new_label = format!("[id={id}]");
        for row in rows.iter_mut() {
            if row.path == base {
                row.path = new_base.clone();
                if row.label.starts_with('[') {
                    row.label = new_label.clone();
                }
                continue;
            }
            let Some(rest) = row.path.strip_prefix(&base) else {
                continue;
            };
            if !matches!(
                rest.as_bytes().first(),
                Some(b'.') | Some(b'[') | Some(b'@')
            ) {
                continue;
            }
            row.path = format!("{new_base}{rest}");
        }
    }
}
fn is_number(word: &str) -> bool {
    word.parse::<f64>().is_ok()
}

/// 子节点的路径片段：普通键用 `.键`，带点 / 空格 / 特殊字符的键用 `["键"]`。
fn json_step(key: &str) -> String {
    let plain = !key.is_empty()
        && key
            .chars()
            .all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '$');
    if plain {
        format!(".{key}")
    } else {
        format!("[\"{key}\"]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_html_page_becomes_elements_attributes_and_text() {
        let page =
            r#"<div id="main" class="row big">你好<span title="a>b">次</span><!-- 注释 --></div>"#;
        let rows = html_rows(page.as_bytes()).unwrap();
        let seen: Vec<(&str, &str)> = rows
            .rows
            .iter()
            .map(|row| (row.kind.as_str(), row.path.as_str()))
            .collect();
        assert_eq!(
            seen,
            vec![
                ("元素", "div[1]"),
                ("属性", "div[1]@id"),
                ("属性", "div[1]@class"),
                ("文本", "div[1]/text()"),
                ("元素", "div[1]>span[1]"),
                ("属性", "div[1]>span[1]@title"),
                ("文本", "div[1]>span[1]/text()"),
            ]
        );
        assert_eq!(rows.rows[0].label, "<div #main>");
        // 属性值里的 `>` 不能把标签提前截断。
        assert_eq!(rows.rows[5].value, "a>b");
        // 文本按空白折叠。
        assert_eq!(rows.rows[3].value, "你好");
    }

    #[test]
    fn sibling_elements_get_their_own_numbers() {
        let rows = html_rows(b"<ul><li>a</li><li>b</li></ul>").unwrap();
        let items: Vec<&str> = rows
            .rows
            .iter()
            .filter(|row| row.kind == "元素")
            .map(|row| row.path.as_str())
            .collect();
        assert_eq!(items, vec!["ul[1]", "ul[1]>li[1]", "ul[1]>li[2]"]);
    }

    #[test]
    fn script_and_style_bodies_are_not_compared() {
        let page = b"<html><style>p{color:red}</style><script>let a=1<2;</script><p>x</p></html>";
        let rows = html_rows(page).unwrap();
        assert!(
            rows.rows.iter().all(|row| !row.value.contains("color:red")),
            "{:?}",
            rows.rows.iter().map(|row| &row.value).collect::<Vec<_>>()
        );
        assert!(rows.rows.iter().any(|row| row.path == "html[1]>p[1]"));
    }

    #[test]
    fn an_html_attribute_change_is_one_row_of_difference() {
        let left = b"<p class=\"a\">hi</p>";
        let right = b"<p class=\"b\">hi</p>";
        let sides = html_sides(Some(left), Some(right)).unwrap();
        let diff = crate::table::compare(&sides.left, &sides.right, &sides.opts);
        assert_eq!(diff.different, 1);
        assert_eq!(diff.same, 2);
        assert_eq!(sides.opts.key, Some(1));
    }

    #[test]
    fn word_blocks_pair_by_coordinate_so_a_cell_change_is_local() {
        let left = block_rows(vec![
            Block {
                label: "段落 1".to_string(),
                path: "p[1]".to_string(),
                kind: "段落".to_string(),
                depth: 0,
                text: "标题".to_string(),
            },
            Block {
                label: "表 1 行 1 列 1".to_string(),
                path: "tbl[1].r[1].c[1]".to_string(),
                kind: "单元格".to_string(),
                depth: 2,
                text: "1".to_string(),
            },
        ])
        .table(Kind::Word);
        let right = block_rows(vec![
            Block {
                label: "段落 1".to_string(),
                path: "p[1]".to_string(),
                kind: "段落".to_string(),
                depth: 0,
                text: "标题".to_string(),
            },
            Block {
                label: "表 1 行 1 列 1".to_string(),
                path: "tbl[1].r[1].c[1]".to_string(),
                kind: "单元格".to_string(),
                depth: 2,
                text: "2".to_string(),
            },
        ])
        .table(Kind::Word);
        let diff = crate::table::compare(&left, &right, &options());
        assert_eq!((diff.same, diff.different), (1, 1));
        // 块没有原文区间，写回一律拒。
        assert!(
            block_rows(vec![Block {
                label: "段落 1".to_string(),
                path: "p[1]".to_string(),
                kind: "段落".to_string(),
                depth: 0,
                text: "x".to_string(),
            }])
            .rows[0]
                .span
                == (0, 0)
        );
    }

    #[test]
    fn each_kind_has_its_own_headers() {
        assert_eq!(Kind::Json.header(), ["名称", "路径", "类型", "值"]);
        assert_ne!(Kind::Html.label(), Kind::Json.label());
        assert_ne!(Kind::Word.label(), Kind::Html.label());
        assert_eq!(options().key, Some(1));
    }

    #[test]
    fn a_json_object_becomes_one_row_per_place() {
        let side = json_rows(br#"{"name":"apple","price":3,"tags":["a","b"],"ok":true}"#).unwrap();
        let paths: Vec<&str> = side.rows.iter().map(|row| row.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "", ".name", ".price", ".tags", ".tags[0]", ".tags[1]", ".ok"
            ]
        );
        // 根是容器行，值列为空，类型列报项数。
        assert_eq!(side.rows[0].kind, "对象 · 4 项");
        assert_eq!(side.rows[0].value, "");
        // 字符串不带引号，数字原样，布尔写 true。
        assert_eq!(side.rows[1].value, "apple");
        assert_eq!(side.rows[1].kind, "字符串");
        assert_eq!(side.rows[2].value, "3");
        assert_eq!(side.rows[6].value, "true");
    }

    #[test]
    fn a_broken_json_says_where_it_broke() {
        let err = json_rows(b"{\n  \"a\": ,\n}").unwrap_err();
        assert!(err.contains("第 2 行"), "{err}");
    }

    #[test]
    fn a_value_keeps_its_byte_span_for_write_back() {
        let text = r#"{"name" : "apple" }"#;
        let side = json_rows(text.as_bytes()).unwrap();
        let (start, end) = side.span(".name").unwrap();
        assert_eq!(&text[start..end], "\"apple\"");
    }

    #[test]
    fn the_two_sides_line_up_by_path_not_by_position() {
        let left = json_rows(br#"{"a":1,"b":2}"#).unwrap().table();
        let right = json_rows(br#"{"b":2,"a":9}"#).unwrap().table();
        let diff = crate::table::compare(&left, &right, &options());
        // 两个键都在两边出现：不出现「单侧独有」，只有 .a 的值不同。
        assert_eq!(diff.left_only, 0);
        assert_eq!(diff.right_only, 0);
        let changed: Vec<String> = diff
            .rows
            .iter()
            .flat_map(|row| row.cells.iter())
            .filter(|cell| cell.kind == crate::table::CellKind::Different)
            .map(|cell| cell.label.clone())
            .collect();
        assert_eq!(changed, vec!["值".to_string()]);
    }

    #[test]
    fn keys_with_dots_are_quoted_in_the_path() {
        let side = json_rows(br#"{"a.b":1}"#).unwrap();
        assert_eq!(side.rows[1].path, "[\"a.b\"]");
    }

    #[test]
    fn patching_one_value_touches_only_that_byte_range() {
        let text = "{\n  \"name\" : \"apple\",\n  \"price\": 3\n}\n";
        let side = json_rows(text.as_bytes()).unwrap();
        let spans = side
            .rows
            .iter()
            .map(|row| (row.path.clone(), row.span))
            .collect::<Vec<_>>();
        let out = patch_json(text, &spans, &[(".price".into(), "5".into())]).unwrap();
        assert_eq!(out, "{\n  \"name\" : \"apple\",\n  \"price\": 5\n}\n");
    }

    #[test]
    fn a_value_that_would_break_the_document_is_refused() {
        let text = r#"{"a":1}"#;
        let side = json_rows(text.as_bytes()).unwrap();
        let spans = vec![(".a".to_string(), side.rows[1].span)];
        // 少一个引号：写完就不是 JSON 了，必须整批拒。
        let err = patch_json(text, &spans, &[(".a".into(), "\"oops".into())]).unwrap_err();
        assert!(err.contains("不是合法的 JSON 值"), "{err}");
    }

    #[test]
    fn sync_edits_picks_only_the_places_that_differ() {
        let left_text = "{\"a\":1,\"b\":2}";
        let right_text = "{\"a\":1,\"b\":9}";
        let left = json_rows(left_text.as_bytes()).unwrap();
        let right = json_rows(right_text.as_bytes()).unwrap();
        let (lt, rt) = (left.table(), right.table());
        let diff = crate::table::compare(&lt, &rt, &options());
        let grid = crate::table::grid(&lt, &rt, &diff);
        let lspans: Vec<(String, (usize, usize))> = left
            .rows
            .iter()
            .map(|row| (row.path.clone(), row.span))
            .collect();
        let rspans: Vec<(String, (usize, usize))> = right
            .rows
            .iter()
            .map(|row| (row.path.clone(), row.span))
            .collect();
        // 源 = 右侧，目标 = 左侧。
        let plan = sync_edits(&grid.rows, 3, right_text, false, &rspans, &|path: &str| {
            lspans.iter().any(|(key, _)| key == path)
        });
        assert_eq!(plan.edits, vec![(".b".to_string(), "9".to_string())]);
        assert_eq!(plan.orphan, 0);
        assert_eq!(plan.bytes, 1);
    }

    #[test]
    fn two_edits_are_applied_from_the_front() {
        let text = r#"{"a":1,"b":2}"#;
        let side = json_rows(text.as_bytes()).unwrap();
        let spans = side
            .rows
            .iter()
            .map(|row| (row.path.clone(), row.span))
            .collect::<Vec<_>>();
        let out = patch_json(
            text,
            &spans,
            &[(".a".into(), "10".into()), (".b".into(), "20".into())],
        )
        .unwrap();
        assert_eq!(out, r#"{"a":10,"b":20}"#);
    }
    #[test]
    fn filter_keeps_ancestors_and_folds_deep_rows() {
        let left = br#"{"user":{"name":"a","tags":["x"]},"n":1,"same":true}"#;
        let right = br#"{"user":{"name":"b","tags":["x","y"]},"n":1,"same":true}"#;
        let sides = json_sides(Some(left), Some(right)).unwrap();
        let diff = crate::table::compare(&sides.left, &sides.right, &sides.opts);
        let base = crate::table::grid(&sides.left, &sides.right, &diff);
        assert!(base.rows.len() > 4, "样本要够深：{}", base.rows.len());

        // 只看差异：留下来的每一行，要么自己有差异，要么是差异行的祖宗（或表头）。
        let mut only = base.clone();
        let hidden = apply_filter(
            &mut only,
            Filter {
                only_diff: true,
                max_depth: None,
            },
        );
        assert_eq!(hidden, 0, "不折叠时不该藏差异");
        assert!(only.rows.len() < base.rows.len());
        let path_of = |row: &crate::table::GridRow| -> String {
            row.left.get(1).cloned().unwrap_or_default()
        };
        let kept: Vec<String> = only.rows.iter().map(path_of).collect();
        let diff_paths: Vec<String> = base
            .rows
            .iter()
            .filter(|row| row.differs())
            .map(path_of)
            .collect();
        for row in &base.rows {
            let path = path_of(row);
            let ancestor = diff_paths.iter().any(|other| {
                other.len() > path.len()
                    && other.starts_with(&path)
                    && matches!(
                        other.as_bytes()[path.len()],
                        b'>' | b'.' | b'/' | b'@' | b'['
                    )
            });
            if row.differs() {
                assert!(kept.contains(&path), "差异行 {path} 被筛掉了");
            } else {
                assert_eq!(
                    kept.contains(&path),
                    ancestor,
                    "没差异的行只在它是差异行祖宗时保留：{path}"
                );
            }
        }

        // 折叠到第 1 层：顶层（user / count / ok）留着，更深的都收起来。
        let mut folded = base.clone();
        let hidden = apply_filter(
            &mut folded,
            Filter {
                only_diff: false,
                max_depth: Some(1),
            },
        );
        assert!(hidden > 0, "user 下面的差异应该被折叠");
        assert!(folded.rows.len() < base.rows.len());
        let top: Vec<&str> = folded
            .rows
            .iter()
            .map(|row| row.left.first().map(String::as_str).unwrap_or_default())
            .collect();
        assert!(
            !top.iter().any(|label| label.starts_with("    ")),
            "{top:?}"
        );
        // 折叠掉的差异不会凭空消失：某一行的备注里要说清有几处。
        assert!(
            folded
                .rows
                .iter()
                .any(|row| row.note.contains("下方") && row.note.contains("处不同")),
            "{:?}",
            folded.rows.iter().map(|row| &row.note).collect::<Vec<_>>()
        );

        // 两个开关一起开：只剩差异行的祖宗链，且不深于第 1 层。
        let mut both = base.clone();
        apply_filter(
            &mut both,
            Filter {
                only_diff: true,
                max_depth: Some(1),
            },
        );
        assert!(both.rows.len() <= folded.rows.len().max(only.rows.len()));
        assert!(both.rows.len() < base.rows.len());
    }
    #[test]
    fn array_items_pair_by_id_so_an_insert_does_not_red_the_rest() {
        let left = br#"{"items":[{"id":"a","n":1},{"id":"b","n":2}]}"#;
        let right = br#"{"items":[{"id":"x","n":0},{"id":"a","n":1},{"id":"b","n":2}]}"#;
        let sides = json_sides(Some(left), Some(right)).unwrap();
        let paths: Vec<String> = sides
            .left
            .rows
            .iter()
            .enumerate()
            .map(|_| String::new())
            .collect();
        let _ = paths;
        let flat = json_rows(left).unwrap();
        let seen: Vec<&str> = flat.rows.iter().map(|row| row.path.as_str()).collect();
        assert!(
            seen.contains(&".items[id=a]"),
            "元素路径要按 id 认：{seen:?}"
        );
        assert!(seen.contains(&".items[id=b].n"), "{seen:?}");
        let diff = crate::table::compare(&sides.left, &sides.right, &sides.opts);
        // 多出来的 x 是元素行 + 它的 id / n 两行：三行「仅右」。\n        assert_eq!(diff.right_only, 3, "只有多出来的 x 那三行是「仅右」");
        assert_eq!(diff.different, 1, "只有 items 这个容器行算不同（多一项）");
        assert!(diff.same >= 4, "a / b 两支的 id 与 n 都要算相同：{diff:?}");
    }

    #[test]
    fn class_order_and_style_spaces_are_not_differences() {
        let left = br#"<div class="a b" style="color: red; ">t</div>"#;
        let right = br#"<div class="b a" style="color:red">t</div>"#;
        let sides = html_sides(Some(left), Some(right)).unwrap();
        let flat = html_rows(left).unwrap();
        let values: Vec<(&str, &str)> = flat
            .rows
            .iter()
            .map(|row| (row.label.as_str(), row.value.as_str()))
            .collect();
        assert!(values.contains(&("@class", "a b")), "{values:?}");
        assert!(values.contains(&("@style", "color:red")), "{values:?}");
        let diff = crate::table::compare(&sides.left, &sides.right, &sides.opts);
        assert_eq!(diff.different, 0, "归一之后不该有差异：{diff:?}");
        assert_eq!(diff.left_only + diff.right_only, 0);
    }
}
