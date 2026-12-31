//! 表格比较（O5）：CSV / TSV / xlsx 按**主键列**对齐再逐格比，数值列按容差判等。
//!
//! 文本比较是「按行位置」对：两张表只要多插一行，后面全错位。表格比较改成
//! 「先按主键把行配对、再逐格比」，顺序变了也能对上；列按表头名做映射，
//! 左右列顺序不同也能对上；数值差在容差内判为相同并单独说明差了多少。
//!
//! 这里只管算法与解析，界面和 CLI 都从 `compare` 拿结果。

use std::collections::HashMap;

/// 一列都没对上的行怎么算。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowKind {
    #[default]
    Same,
    Different,
    LeftOnly,
    RightOnly,
}

/// 一格的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellKind {
    Same,
    /// 数值差在容差内：算相同，但把差值记下来给用户看。
    WithinTolerance,
    Different,
    LeftOnly,
    RightOnly,
}

#[derive(Debug, Clone)]
pub struct CellDiff {
    /// 两侧的列下标（按原表列号，0 起）。
    pub left_col: Option<usize>,
    pub right_col: Option<usize>,
    /// 列名（有表头时是表头，否则是 `A` / `B` / `C`）。
    pub label: String,
    pub left: String,
    pub right: String,
    pub kind: CellKind,
}

#[derive(Debug, Clone)]
pub struct RowDiff {
    /// 原表行号（0 起，含表头行；界面上再 +1 显示）。
    pub left_row: Option<usize>,
    pub right_row: Option<usize>,
    pub kind: RowKind,
    /// 只在有差的行上填：有差的格子（相同格不列）。
    pub cells: Vec<CellDiff>,
    /// 主键值，用来对照「这是哪一行」。
    pub key: String,
    /// 这一行的补充说明：「顺序不同：右侧第 7 行」「主键 `A12` 右侧没有」。
    pub note: String,
}

#[derive(Debug, Clone, Default)]
pub struct TableDiff {
    /// 两侧表头（有表头时才填）。
    pub left_header: Vec<String>,
    pub right_header: Vec<String>,
    /// 列映射：左列下标 ↔ 右列下标（`None` = 另一侧没有这一列）。
    pub columns: Vec<(Option<usize>, Option<usize>)>,
    pub rows: Vec<RowDiff>,
    pub same: usize,
    pub different: usize,
    pub left_only: usize,
    pub right_only: usize,
    /// 对上了但顺序不同的行数（右侧行号不是递增的）。
    pub moved: usize,
    /// 只差在容差内的格子数。
    pub within_tolerance: usize,
    pub left_rows: usize,
    pub right_rows: usize,
}

/// 一张表：`rows[0]` 是表头（`has_header` 时），其余是数据行。
#[derive(Debug, Clone, Default)]
pub struct Table {
    pub rows: Vec<Vec<String>>,
    pub has_header: bool,
}

impl Table {
    pub fn header(&self) -> Vec<String> {
        if self.has_header {
            self.rows.first().cloned().unwrap_or_default()
        } else {
            Vec::new()
        }
    }

    /// 数据行（跳过表头）连同它在原表里的行号。
    pub fn body(&self) -> impl Iterator<Item = (usize, &Vec<String>)> {
        let skip = usize::from(self.has_header);
        self.rows.iter().enumerate().skip(skip)
    }

    pub fn column_count(&self) -> usize {
        self.rows.iter().map(|row| row.len()).max().unwrap_or(0)
    }

    fn cell(&self, row: &[String], col: usize) -> String {
        row.get(col).cloned().unwrap_or_default()
    }
}

/// 真网格视图（R3）的一行：两侧的单元格数组，按列映射排好，外加哪几格有差异。
///
/// 和 `aligned_texts` 的区别是它不把单元格拼成补空格的文本——列宽、选中、
/// 横向滚动都交给界面按格子做，30 列以上也不会因为字符宽度估算而错位。
#[derive(Debug, Clone, Default)]
pub struct GridRow {
    /// 原表行号（0 起，含表头行；界面上再 +1 显示）。
    pub left_row: Option<usize>,
    pub right_row: Option<usize>,
    pub kind: RowKind,
    /// 按 `diff.columns` 的顺序排好的单元格（缺的一侧是空串）。
    pub left: Vec<String>,
    pub right: Vec<String>,
    /// 有差异的列号（`diff.columns` 的下标），左右共用一套列号。
    pub diff_cols: Vec<usize>,
    pub note: String,
}

impl GridRow {
    /// 这一行有没有实质差异（跳转「下一处」按它判）。
    pub fn differs(&self) -> bool {
        self.kind != RowKind::Same || !self.diff_cols.is_empty()
    }
}

/// 真网格视图的整份数据：列名 + 数据行。列宽 / 选中 / 滚动由界面自己管。
#[derive(Debug, Clone, Default)]
pub struct Grid {
    /// 每列的显示名：左表头优先，其次右表头，都没有就给 Excel 式列字母。
    pub header: Vec<String>,
    /// 表头里有差异的列号（列名改过也要看得出来）。
    pub header_diff: Vec<usize>,
    pub rows: Vec<GridRow>,
    pub columns: usize,
    /// 每个网格列在左右原表里的列号（`diff.columns` 原样带过来）。写单元格时靠它
    /// 把「界面第几列」换回「原表第几列」——列映射过之后两者不一定相等。
    pub map: Vec<(Option<usize>, Option<usize>)>,
}

impl Grid {
    /// 第 `row` 行第 `col` 列的原始文本。
    pub fn cell(&self, row: usize, col: usize, left: bool) -> &str {
        let Some(row) = self.rows.get(row) else {
            return "";
        };
        let cells = if left { &row.left } else { &row.right };
        cells.get(col).map(String::as_str).unwrap_or("")
    }
}

/// 把一张表差整理成真网格：每行两侧的单元格按列映射排好（R3）。
///
/// 表头单独成 `header`，`diff.rows` 里那条「表头行」不再重复出现在 `rows` 里——
/// 这正是文本视图里表头会出现两次的来源。
pub fn grid(left: &Table, right: &Table, diff: &TableDiff) -> Grid {
    let columns = diff.columns.len();
    let mut out = Grid {
        columns,
        map: diff.columns.clone(),
        ..Grid::default()
    };
    if columns == 0 {
        return out;
    }
    let render = |table: &Table, row: Option<usize>, side_left: bool| -> Option<Vec<String>> {
        let row = row?;
        let cells = table.rows.get(row)?;
        let mut parts: Vec<String> = Vec::with_capacity(columns);
        for (left_col, right_col) in &diff.columns {
            let col = if side_left { *left_col } else { *right_col };
            parts.push(col.map(|col| table.cell(cells, col)).unwrap_or_default());
        }
        Some(parts)
    };
    let letter = |col: usize| -> String {
        // A…Z、AA…：和 Excel 的列名一致，没表头时也能指认「第几列」。
        let mut n = col + 1;
        let mut out = String::new();
        while n > 0 {
            let rem = (n - 1) % 26;
            out.insert(0, (b'A' + rem as u8) as char);
            n = (n - 1) / 26;
        }
        out
    };
    // 表头：左表头优先（右表头改名时用左名字，差异记在 header_diff 里）。
    let left_head = left
        .has_header
        .then(|| render(left, Some(0), true))
        .flatten();
    let right_head = right
        .has_header
        .then(|| render(right, Some(0), false))
        .flatten();
    for col in 0..columns {
        // 按「非空」挑：左表这一列缺（空串）时要落到右表的名字上，
        // 不能因为左表给了个空串就认了。
        let pick = |cells: &Option<Vec<String>>, col: usize| -> Option<String> {
            cells
                .as_ref()
                .and_then(|cells| cells.get(col))
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
        };
        let name = pick(&left_head, col)
            .or_else(|| pick(&right_head, col))
            .unwrap_or_else(|| letter(col));
        out.header.push(name);
    }
    if let (Some(l), Some(r)) = (&left_head, &right_head) {
        for col in 0..columns {
            if l.get(col).map(|s| s.trim()) != r.get(col).map(|s| s.trim()) {
                out.header_diff.push(col);
            }
        }
    }
    for row in &diff.rows {
        // 表头行已经单独成 `header` 了，别再当成一条数据行铺一遍。
        let is_head = left.has_header && row.left_row == Some(0)
            || right.has_header && row.right_row == Some(0);
        if is_head {
            for cell in &row.cells {
                let col = cell
                    .left_col
                    .and_then(|want| diff.columns.iter().position(|(l, _)| *l == Some(want)))
                    .or_else(|| {
                        cell.right_col.and_then(|want| {
                            diff.columns.iter().position(|(_, r)| *r == Some(want))
                        })
                    });
                if let Some(col) = col {
                    if !out.header_diff.contains(&col) {
                        out.header_diff.push(col);
                    }
                }
            }
            continue;
        }
        let mut diff_cols = Vec::new();
        for cell in &row.cells {
            // 差异格来自左列号或右列号（只一侧有的格子也一样），都换回映射后的列号。
            let col = cell
                .left_col
                .and_then(|want| diff.columns.iter().position(|(l, _)| *l == Some(want)))
                .or_else(|| {
                    cell.right_col
                        .and_then(|want| diff.columns.iter().position(|(_, r)| *r == Some(want)))
                });
            if let Some(col) = col {
                if !diff_cols.contains(&col) {
                    diff_cols.push(col);
                }
            }
        }
        out.rows.push(GridRow {
            left_row: row.left_row,
            right_row: row.right_row,
            kind: row.kind,
            left: render(left, row.left_row, true).unwrap_or_else(|| vec![String::new(); columns]),
            right: render(right, row.right_row, false)
                .unwrap_or_else(|| vec![String::new(); columns]),
            diff_cols,
            note: row.note.clone(),
        });
    }
    out
}

/// 比较设置。
#[derive(Debug, Clone)]
pub struct TableOptions {
    /// 主键列（0 起）。`None` = 按行位置对。
    pub key: Option<usize>,
    /// 数值容差：`|左 - 右| <= tolerance` 判为相同。0 = 必须完全相等。
    pub tolerance: f64,
    /// 第一行是表头：用它做列映射（列顺序不同也能对上）。
    pub has_header: bool,
    /// 主键比较忽略大小写。
    pub ignore_case: bool,
    /// 用户指定的列映射（左列, 右列，0 起）。空 = 自动：有表头按表头名配，否则按位置。
    /// 表头被改过名（`金额` ↔ `Amount`）时自动配不上，就靠这一条手工指。
    pub map: Vec<(usize, usize)>,
    /// 单元格按**原样**比，不去首尾空白（`UX-58`）。
    ///
    /// 表格 / CSV 里首尾空格多半是排版噪音，去掉再比（默认）；但结构化视图的一格就是
    /// 一个 JSON / HTML 属性值，`"x "` 和 `"x"` 本来就是两个值，不能糊在一起。
    pub exact_text: bool,
    /// 不参与比较的列，按**网格列号**（`diff.columns` 的下标，0 起）算。
    ///
    /// 网格列号左右共用一套，界面里的「第几列」和这里一致；被忽略的列整个从结果里
    /// 消失，网格、对齐文本、报告都不会再出现它（M1）。
    pub hidden: Vec<usize>,
    /// 数值按**显示精度**判等：都按这么多位小数四舍五入后相等就算相等（M1）。
    /// `None` = 不看精度，尾差照报。
    pub precision: Option<u32>,
}

impl Default for TableOptions {
    fn default() -> Self {
        TableOptions {
            key: None,
            tolerance: 0.0,
            has_header: true,
            ignore_case: false,
            map: Vec::new(),
            exact_text: false,
            hidden: Vec::new(),
            precision: None,
        }
    }
}

/// 按扩展名判断是不是分隔符文本表（CSV / TSV / PSV）。
pub fn is_table_text(path: &std::path::Path) -> bool {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("csv" | "tsv" | "tab" | "psv"))
}

/// 解析分隔符文本。分隔符自动认：看第一行里 `\t` / `;` / `,` 谁多。
pub fn parse_text(text: &str, has_header: bool) -> Table {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let delimiter = detect_delimiter(lines.first().copied().unwrap_or_default());
    let rows: Vec<Vec<String>> = lines
        .iter()
        .map(|line| split_line(line, delimiter))
        .filter(|row| !(row.len() == 1 && row[0].trim().is_empty()))
        .collect();
    Table { rows, has_header }
}

fn detect_delimiter(line: &str) -> char {
    let count = |ch: char| line.matches(ch).count();
    let (tabs, semis, commas) = (count('\t'), count(';'), count(','));
    if tabs > 0 && tabs >= semis && tabs >= commas {
        '\t'
    } else if semis > commas {
        ';'
    } else {
        ','
    }
}

/// 按分隔符切一行，认双引号：`"a,b"` 是一格，`""` 是一个引号。
fn split_line(line: &str, delimiter: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    quoted = false;
                }
            }
            '"' if cell.trim().is_empty() => {
                cell.clear();
                quoted = true;
            }
            ch if ch == delimiter && !quoted => {
                out.push(cell.clone());
                cell.clear();
            }
            ch => cell.push(ch),
        }
    }
    out.push(cell);
    out
}

/// 文本表格（csv/tsv）用的分隔符：和 `parse_text` 同一套判定。
pub fn delimiter_of(text: &str) -> char {
    let first = text.split('\n').next().unwrap_or("");
    detect_delimiter(first.strip_suffix('\r').unwrap_or(first))
}

/// `parse_text` 会跳过全空行，所以「第 row 条文表行」在原文里不一定就是第 row 行。
/// 这里按同一口径数回去，拿到原文的行下标（0 起，`\n` 分隔）。
pub fn raw_line_of_row(text: &str, row: usize) -> Option<usize> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let delimiter = delimiter_of(text);
    let mut seen = 0usize;
    for (ix, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let cells = split_line(line, delimiter);
        if cells.len() == 1 && cells[0].trim().is_empty() {
            continue;
        }
        if seen == row {
            return Some(ix);
        }
        seen += 1;
    }
    None
}

/// 把一行里第 `col` 格换成 `value`（quote-aware），列数不够就补齐空格子。
pub fn set_cell_in_line(line: &str, delimiter: char, col: usize, value: &str) -> String {
    let mut cells = split_line(line, delimiter);
    if cells.len() <= col {
        cells.resize(col + 1, String::new());
    }
    cells[col] = value.to_string();
    let out: Vec<String> = cells
        .iter()
        .map(|cell| quote_cell(cell, delimiter))
        .collect();
    out.join(&delimiter.to_string())
}

/// 写回一格：只有非引不行的情况才加引号（含分隔符 / 引号 / 换行 / 首尾空白）。
fn quote_cell(cell: &str, delimiter: char) -> String {
    let need = cell.contains(delimiter)
        || cell.contains('"')
        || cell.contains('\n')
        || cell.contains('\r')
        || cell.trim() != cell;
    if need {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.to_string()
    }
}

/// 从 xlsx 的一批工作表建表（工作表名 + 表）。
/// `rows` 由 `office::sheet_rows` 给出：每个元素是 `(行号, 列号, 值)`。
pub fn from_cells(cells: &[(String, String)], has_header: bool) -> Table {
    let mut grid: Vec<Vec<String>> = Vec::new();
    let mut parsed: Vec<(u32, u32, String)> = Vec::new();
    for (address, value) in cells {
        let (row, col) = split_address(address);
        parsed.push((row, col, value.clone()));
    }
    let max_row = parsed.iter().map(|(row, _, _)| *row).max().unwrap_or(0);
    let max_col = parsed.iter().map(|(_, col, _)| *col).max().unwrap_or(0);
    if parsed.is_empty() {
        return Table {
            rows: Vec::new(),
            has_header,
        };
    }
    grid.resize(
        max_row as usize + 1,
        vec![String::new(); max_col as usize + 1],
    );
    for (row, col, value) in parsed {
        grid[row as usize][col as usize] = value;
    }
    // 末尾整行 / 整列为空的一律去掉：xlsx 里空格式样不少见，别把空行当数据。
    while grid
        .last()
        .is_some_and(|row| row.iter().all(|cell| cell.trim().is_empty()))
    {
        grid.pop();
    }
    Table {
        rows: grid,
        has_header,
    }
}

/// `B12` → (11, 1)（行列都从 0 起）。
fn split_address(address: &str) -> (u32, u32) {
    let mut col = 0u32;
    let mut row = 0u32;
    for ch in address.chars() {
        if ch.is_ascii_alphabetic() {
            col = col * 26 + (ch.to_ascii_uppercase() as u32 - 'A' as u32 + 1);
        } else if ch.is_ascii_digit() {
            row = row * 10 + (ch as u32 - '0' as u32);
        }
    }
    (row.saturating_sub(1), col.saturating_sub(1))
}

/// 一格的判等：先看数值，数值都在容差内算相同；否则按文本比。
///
/// `exact_text` 为真时连首尾空白一起比（结构化视图的值就是原样文本）。
fn cell_kind(
    left: &str,
    right: &str,
    tolerance: f64,
    precision: Option<u32>,
    exact_text: bool,
) -> (CellKind, Option<f64>) {
    let (l, r) = if exact_text {
        (left, right)
    } else {
        (left.trim(), right.trim())
    };
    if let (Some(a), Some(b)) = (number_of(l), number_of(r)) {
        let delta = (a - b).abs();
        if delta == 0.0 {
            return (CellKind::Same, None);
        }
        if tolerance > 0.0 && delta <= tolerance {
            return (CellKind::WithinTolerance, Some(delta));
        }
        if precision.is_some_and(|places| rounded_equal(a, b, places)) {
            return (CellKind::WithinTolerance, Some(delta));
        }
        return (CellKind::Different, None);
    }
    if l == r {
        (CellKind::Same, None)
    } else {
        (CellKind::Different, None)
    }
}

/// 按显示精度判等：四舍五入到 `places` 位后相等就算相等（`10.001` 与 `10.00` 在两位下相同）。
fn rounded_equal(a: f64, b: f64, places: u32) -> bool {
    let scale = 10f64.powi(places.min(9) as i32);
    (a * scale).round() == (b * scale).round()
}

/// 数值识别：允许正负号、小数点、指数、千分位逗号、结尾的 `%`。
fn number_of(text: &str) -> Option<f64> {
    if text.is_empty() {
        return None;
    }
    let mut body = text;
    let mut scale = 1.0;
    if let Some(stripped) = body.strip_suffix('%') {
        body = stripped.trim_end();
        scale = 0.01;
    }
    let body = body.replace(',', "");
    if body.is_empty() {
        return None;
    }
    // 只认「看起来就是数字」的：必须有数字，且只含数字 / 符号 / 点 / e。
    if !body.chars().any(|ch| ch.is_ascii_digit()) {
        return None;
    }
    if !body
        .chars()
        .all(|ch| ch.is_ascii_digit() || matches!(ch, '+' | '-' | '.' | 'e' | 'E'))
    {
        return None;
    }
    body.parse::<f64>().ok().map(|value| value * scale)
}

/// 解析手写的列映射（`1:3, 3:1`，1 起，逗号 / 分号 / 空格分隔）成 `(左列, 右列)`（0 起）。
/// 只认成对的正整数：写错的、单侧的、0 起的一律丢掉（返回空 = 按自动对齐）。
pub fn parse_column_map(text: &str) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for piece in text.split([';', ',', ' ', '\t']) {
        let piece = piece.trim();
        if piece.is_empty() {
            continue;
        }
        let Some((left, right)) = piece.split_once(':') else {
            continue;
        };
        let (Ok(left), Ok(right)) = (left.trim().parse::<usize>(), right.trim().parse::<usize>())
        else {
            continue;
        };
        if left == 0 || right == 0 {
            continue;
        }
        let pair = (left - 1, right - 1);
        if !out.contains(&pair) {
            out.push(pair);
        }
    }
    out
}

/// 列映射：用户指定了就用指定的（左列 ↔ 右列，越界或重复的丢掉），
/// 没指定才按表头名配（列顺序不同也对得上），否则按位置。
fn map_columns(
    left: &Table,
    right: &Table,
    explicit: &[(usize, usize)],
) -> Vec<(Option<usize>, Option<usize>)> {
    if !explicit.is_empty() {
        let (lc, rc) = (left.column_count(), right.column_count());
        let mut used_l = vec![false; lc];
        let mut used_r = vec![false; rc];
        let mut pairs: Vec<(Option<usize>, Option<usize>)> = Vec::new();
        for &(l, r) in explicit {
            if l >= lc || r >= rc || used_l[l] || used_r[r] {
                continue;
            }
            used_l[l] = true;
            used_r[r] = true;
            pairs.push((Some(l), Some(r)));
        }
        // 一条都没留下（全越界 / 全重复）就当没指定，别把整张表比成空的。
        if !pairs.is_empty() {
            for (l, used) in used_l.iter().enumerate() {
                if !used {
                    pairs.push((Some(l), None));
                }
            }
            for (r, used) in used_r.iter().enumerate() {
                if !used {
                    pairs.push((None, Some(r)));
                }
            }
            return pairs;
        }
    }
    let (lh, rh) = (left.header(), right.header());
    if left.has_header && right.has_header && !lh.is_empty() && !rh.is_empty() {
        let mut used = vec![false; rh.len()];
        let mut pairs: Vec<(Option<usize>, Option<usize>)> = Vec::new();
        for (ix, name) in lh.iter().enumerate() {
            let hit = rh
                .iter()
                .enumerate()
                .position(|(iy, other)| !used[iy] && other.trim() == name.trim());
            match hit {
                Some(iy) => {
                    used[iy] = true;
                    pairs.push((Some(ix), Some(iy)));
                }
                None => pairs.push((Some(ix), None)),
            }
        }
        for (iy, _) in rh.iter().enumerate() {
            if !used[iy] {
                pairs.push((None, Some(iy)));
            }
        }
        return pairs;
    }
    let count = left.column_count().max(right.column_count());
    (0..count)
        .map(|ix| {
            (
                (ix < left.column_count()).then_some(ix),
                (ix < right.column_count()).then_some(ix),
            )
        })
        .collect()
}

/// 列的显示名：有表头用表头，否则用 Excel 的列字母（A、B、C…）。
fn column_label(table: &Table, col: Option<usize>) -> String {
    let Some(col) = col else {
        return String::new();
    };
    let header = table.header();
    if let Some(name) = header.get(col) {
        if !name.trim().is_empty() {
            return name.trim().to_string();
        }
    }
    let mut letters = String::new();
    let mut n = col + 1;
    while n > 0 {
        let rem = (n - 1) % 26;
        letters.insert(0, (b'A' + rem as u8) as char);
        n = (n - 1) / 26;
    }
    letters
}

/// 主键值：取主键列，去首尾空白；忽略大小写时统一成小写。
fn key_value(row: &[String], key: Option<usize>, ignore_case: bool) -> String {
    let Some(key) = key else {
        return String::new();
    };
    let text = row.get(key).map(|cell| cell.trim()).unwrap_or("");
    if ignore_case {
        text.to_lowercase()
    } else {
        text.to_string()
    }
}

/// 按主键（或行位置）把两侧的行配对，再逐格比。
pub fn compare(left: &Table, right: &Table, opts: &TableOptions) -> TableDiff {
    // 忽略列：先把映射定下来，再按网格列号剔掉——这样网格、对齐文本、报告都只剩剩下的列。
    let columns: Vec<(Option<usize>, Option<usize>)> = map_columns(left, right, &opts.map)
        .into_iter()
        .enumerate()
        .filter(|(ix, _)| !opts.hidden.contains(ix))
        .map(|(_, pair)| pair)
        .collect();
    let mut diff = TableDiff {
        left_header: left.header(),
        right_header: right.header(),
        columns: columns.clone(),
        left_rows: left.body().count(),
        right_rows: right.body().count(),
        ..TableDiff::default()
    };

    // 右侧的每一行按主键建索引；主键重复时保留第一次出现的那一行（后面的按「多出来的行」处理）。
    let mut right_by_key: HashMap<String, usize> = HashMap::new();
    for (row, cells) in right.body() {
        let key = key_value(cells, opts.key, opts.ignore_case);
        right_by_key.entry(key).or_insert(row);
    }
    let mut right_used = vec![false; right.rows.len()];
    let mut last_right_row: Option<usize> = None;

    let compare_pair = |left_row: usize,
                        left_cells: &Vec<String>,
                        right_row: usize,
                        right_cells: &Vec<String>,
                        diff: &mut TableDiff| {
        let mut cells_out: Vec<CellDiff> = Vec::new();
        for (left_col, right_col) in &columns {
            let (l, r) = (
                left_col
                    .map(|col| left.cell(left_cells, col))
                    .unwrap_or_default(),
                right_col
                    .map(|col| right.cell(right_cells, col))
                    .unwrap_or_default(),
            );
            let kind = match (left_col, right_col) {
                (Some(_), Some(_)) => {
                    let (kind, _) =
                        cell_kind(&l, &r, opts.tolerance, opts.precision, opts.exact_text);
                    if kind == CellKind::WithinTolerance {
                        diff.within_tolerance += 1;
                    }
                    kind
                }
                (Some(_), None) => CellKind::LeftOnly,
                (None, Some(_)) => CellKind::RightOnly,
                (None, None) => continue,
            };
            if kind == CellKind::Same {
                continue;
            }
            let label = if left_col.is_some() {
                column_label(left, *left_col)
            } else {
                column_label(right, *right_col)
            };
            cells_out.push(CellDiff {
                left_col: *left_col,
                right_col: *right_col,
                label,
                left: l,
                right: r,
                kind,
            });
        }
        let soft = cells_out
            .iter()
            .all(|cell| cell.kind == CellKind::WithinTolerance);
        let kind = if cells_out.is_empty() || soft {
            RowKind::Same
        } else {
            RowKind::Different
        };
        match kind {
            RowKind::Same => diff.same += 1,
            _ => diff.different += 1,
        }
        diff.rows.push(RowDiff {
            left_row: Some(left_row),
            right_row: Some(right_row),
            kind,
            cells: cells_out,
            key: key_value(left_cells, opts.key, opts.ignore_case),
            note: String::new(),
        });
    };

    for (nth, (left_row, left_cells)) in left.body().enumerate() {
        let key = key_value(left_cells, opts.key, opts.ignore_case);
        let hit = match opts.key {
            Some(_) => right_by_key.get(&key).copied(),
            // 没有主键：按行位置对（第 n 行对第 n 行），对不上的算单侧。
            None => right.body().nth(nth).map(|(row, _)| row),
        };
        match hit.filter(|row| !right_used[*row]) {
            Some(right_row) => {
                right_used[right_row] = true;
                let right_cells = &right.rows[right_row];
                let before = diff.rows.len();
                compare_pair(left_row, left_cells, right_row, right_cells, &mut diff);
                let moved = last_right_row.is_some_and(|last| right_row < last);
                if moved {
                    diff.moved += 1;
                    if let Some(row) = diff.rows.get_mut(before) {
                        row.note = format!("顺序不同：右侧第 {} 行", right_row + 1);
                    }
                }
                last_right_row = Some(right_row);
            }
            None => {
                diff.left_only += 1;
                diff.rows.push(RowDiff {
                    left_row: Some(left_row),
                    right_row: None,
                    kind: RowKind::LeftOnly,
                    cells: Vec::new(),
                    key: key.clone(),
                    note: if opts.key.is_some() {
                        format!("右侧没有主键「{key}」这一行")
                    } else {
                        "右侧没有这一行".to_string()
                    },
                });
            }
        }
    }

    for (right_row, right_cells) in right.body() {
        if right_used[right_row] {
            continue;
        }
        diff.right_only += 1;
        let key = key_value(right_cells, opts.key, opts.ignore_case);
        diff.rows.push(RowDiff {
            left_row: None,
            right_row: Some(right_row),
            kind: RowKind::RightOnly,
            cells: Vec::new(),
            key: key.clone(),
            note: if opts.key.is_some() {
                format!("左侧没有主键「{key}」这一行")
            } else {
                "左侧没有这一行".to_string()
            },
        });
    }

    diff
}

/// 一格里可能混着中英文：CJK 按两列宽算，才能跟等宽字体对齐。
fn display_width(text: &str) -> usize {
    text.chars()
        .map(|ch| if ch.is_ascii() { 1 } else { 2 })
        .sum()
}

/// 把对齐结果摊成两段等长文本：第 n 行左右一一对应，缺的一侧留空白。
/// 判为「相同」的行（含只在容差内相等的行）两侧写**同一份**文字，这样在逐行比较里
/// 就是干净的一行，不会因为 10.00 / 10.001 又多出一处差异。
///
/// 输出是给人看的表格：第一行是表头（有表头时），每列按全表最宽的那一格补空格，
/// 数值列右对齐，列间留两个空格——所以左右两栏同一列起始位置一样，扫一眼就能上下对。
pub fn aligned_texts(left: &Table, right: &Table, diff: &TableDiff) -> (String, String) {
    if diff.columns.is_empty() {
        return (String::new(), String::new());
    }
    let render = |table: &Table, row: Option<usize>, side_left: bool| -> Option<Vec<String>> {
        let row = row?;
        let cells = table.rows.get(row)?;
        let mut parts: Vec<String> = Vec::with_capacity(diff.columns.len());
        for (left_col, right_col) in &diff.columns {
            let col = if side_left { *left_col } else { *right_col };
            parts.push(col.map(|col| table.cell(cells, col)).unwrap_or_default());
        }
        Some(parts)
    };

    let header = (
        if left.has_header {
            render(left, Some(0), true)
        } else {
            None
        },
        if right.has_header {
            render(right, Some(0), false)
        } else {
            None
        },
    );
    let has_header = header.0.is_some() || header.1.is_some();

    /// 一行在左右两栏里各长什么样（`None` = 这一侧没有这一行）。
    type RowCells = Option<Vec<String>>;
    let mut lines: Vec<(RowCells, RowCells)> = Vec::new();
    if has_header {
        lines.push((header.0, header.1));
    }
    for row in &diff.rows {
        lines.push((
            render(left, row.left_row, true),
            render(right, row.right_row, false),
        ));
    }

    // 列宽与「这一列是不是纯数值」都按全表（含表头、含两侧）统计。
    let mut widths = vec![0usize; diff.columns.len()];
    let mut numeric = vec![true; diff.columns.len()];
    let mut filled = vec![false; diff.columns.len()];
    for (line_no, (l, r)) in lines.iter().enumerate() {
        // 表头里的 "amount"、"金额" 这类字不是数值，不该把整列变成左对齐。
        let is_header = has_header && line_no == 0;
        for cells in [l, r].into_iter().flatten() {
            for (index, text) in cells.iter().enumerate() {
                if text.is_empty() {
                    continue;
                }
                filled[index] = true;
                widths[index] = widths[index].max(display_width(text));
                if !is_header && text.trim().parse::<f64>().is_err() {
                    numeric[index] = false;
                }
            }
        }
    }

    let line = |cells: Option<&Vec<String>>| -> String {
        let Some(cells) = cells else {
            return String::new();
        };
        let mut out = String::new();
        for (index, text) in cells.iter().enumerate() {
            if index > 0 {
                out.push_str("  ");
            }
            let pad = " ".repeat(widths[index].saturating_sub(display_width(text)));
            if numeric[index] && filled[index] {
                out.push_str(&pad);
                out.push_str(text);
            } else {
                out.push_str(text);
                out.push_str(&pad);
            }
        }
        out.trim_end().to_string()
    };

    let mut left_text = String::new();
    let mut right_text = String::new();
    if has_header {
        // 表头跟着一起出：否则视图里只剩一堆数字，看不出哪列是什么。
        left_text.push_str(&line(lines[0].0.as_ref()));
        left_text.push('\n');
        right_text.push_str(&line(lines[0].1.as_ref()));
        right_text.push('\n');
    }
    for (index, row) in diff.rows.iter().enumerate() {
        let (l, r) = &lines[index + usize::from(has_header)];
        if row.kind == RowKind::Same {
            // 容差内的一格也按「左侧的值」写两边：差多少只在报告里提，视图里不制造差异。
            let text = if l.is_some() {
                line(l.as_ref())
            } else {
                line(r.as_ref())
            };
            left_text.push_str(&text);
            left_text.push('\n');
            right_text.push_str(&text);
            right_text.push('\n');
            continue;
        }
        left_text.push_str(&line(l.as_ref()));
        left_text.push('\n');
        right_text.push_str(&line(r.as_ref()));
        right_text.push('\n');
    }
    (left_text, right_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Table {
        parse_text(text, true)
    }

    #[test]
    fn a_cell_can_be_rewritten_in_place() {
        // 带引号的格子改回去仍要按需加引号，分隔符是逗号。
        let text = "名称,金额\r\n\"张,三\",12.5\r\nb,3\r\n";
        let row = raw_line_of_row(text, 2).unwrap();
        let line = text.split('\n').nth(row).unwrap().trim_end_matches('\r');
        let new = set_cell_in_line(line, delimiter_of(text), 1, "9,5");
        assert_eq!(new, "b,\"9,5\"");
        let cell = set_cell_in_line(line, delimiter_of(text), 1, "8");
        assert_eq!(cell, "b,8");
        // 表头行不动，第 0 行就是表头。
        assert_eq!(raw_line_of_row(text, 0), Some(0));
        assert_eq!(delimiter_of("a\tb"), '\t');
        assert_eq!(delimiter_of("a;b"), ';');
    }

    #[test]
    fn blank_lines_are_not_counted_as_rows() {
        // parse_text 跳过全空行，写回时行号得按同一口径数。
        let text = "a,b\n\n  \nc,d\n";
        assert_eq!(raw_line_of_row(text, 1), Some(3));
        assert_eq!(raw_line_of_row(text, 2), None);
    }

    #[test]
    fn quoted_cells_and_delimiters() {
        let parsed = table("名称,金额\r\n\"张,三\",12.5\r\n\"引号\"\"内\",3\r\n");
        assert_eq!(parsed.rows.len(), 3);
        assert_eq!(parsed.rows[1][0], "张,三");
        assert_eq!(parsed.rows[1][1], "12.5");
        assert_eq!(parsed.rows[2][0], "引号\"内");

        let tabs = table("a\tb\n1\t2\n");
        assert_eq!(tabs.rows[1], vec!["1", "2"]);
    }

    #[test]
    fn numbers_are_recognised() {
        assert_eq!(number_of("12.5"), Some(12.5));
        assert_eq!(number_of("-3"), Some(-3.0));
        assert_eq!(number_of("1,234.50"), Some(1234.5));
        assert_eq!(number_of("12%"), Some(0.12));
        assert_eq!(number_of("1e3"), Some(1000.0));
        assert_eq!(number_of("A12"), None);
        assert_eq!(number_of(""), None);
        assert_eq!(number_of("--"), None);
    }

    #[test]
    fn rows_pair_by_key_even_when_the_order_differs() {
        // 两张表行顺序不同，主键在；按位置比对会全错，按主键才能对上（O5 验收）。
        let left = table("id,name,amount\n1,A,10\n2,B,20\n3,C,30\n");
        let right = table("id,name,amount\n3,C,30\n1,A,10\n2,B,20\n");
        let opts = TableOptions {
            key: Some(0),
            ..TableOptions::default()
        };
        let diff = compare(&left, &right, &opts);
        assert_eq!(diff.left_only, 0, "按主键全对上：{:?}", diff.rows);
        assert_eq!(diff.right_only, 0);
        assert_eq!(diff.different, 0, "内容一样，只有顺序变了");
        assert_eq!(diff.same, 3);
        assert_eq!(diff.moved, 1, "右侧行号 0,2,1：最后一行是往回跳的");

        // 按位置比：三行全算不同（说明主键对齐确实起作用）。
        let plain = compare(&left, &right, &TableOptions::default());
        assert_eq!(plain.different, 3);
    }

    #[test]
    fn numbers_within_tolerance_are_the_same() {
        let left = table("id,amount\n1,10.00\n2,20.00\n");
        let right = table("id,amount\n1,10.004\n2,20.05\n");
        let opts = TableOptions {
            key: Some(0),
            tolerance: 0.01,
            ..TableOptions::default()
        };
        let diff = compare(&left, &right, &opts);
        assert_eq!(
            diff.different, 1,
            "第 1 行差 0.004 在容差内，第 2 行差 0.05 不在"
        );
        assert_eq!(diff.within_tolerance, 1);
        let row = &diff.rows[0];
        assert_eq!(row.kind, RowKind::Same, "容差内算相同");
        assert_eq!(row.cells[0].kind, CellKind::WithinTolerance);
        assert_eq!(row.cells[0].label, "amount");
        let bad = &diff.rows[1];
        assert_eq!(bad.kind, RowKind::Different);
        assert_eq!(bad.cells[0].kind, CellKind::Different);
    }

    #[test]
    fn columns_map_by_header_name() {
        // 列顺序不同：按表头名映射，值一样就是相同。
        let left = table("id,name\n1,A\n");
        let right = table("name,id\nA,1\n");
        let opts = TableOptions {
            key: Some(0),
            ..TableOptions::default()
        };
        let diff = compare(&left, &right, &opts);
        assert_eq!(diff.different, 0, "{:?}", diff.rows);
        assert_eq!(diff.columns, vec![(Some(0), Some(1)), (Some(1), Some(0))]);
    }

    #[test]
    fn a_column_map_is_read_from_what_people_type() {
        // 用户会写成 `1:3, 3:1` / `1:3 3:1` / `1:1;2:2`——只认成对的正整数，1 起。
        assert_eq!(
            parse_column_map("1:3, 3:1"),
            vec![(0, 2), (2, 0)],
            "逗号分隔、1 起"
        );
        assert_eq!(parse_column_map(" 1:2  2:1 "), vec![(0, 1), (1, 0)]);
        assert_eq!(parse_column_map("1:1;2:2"), vec![(0, 0), (1, 1)]);
        assert_eq!(parse_column_map("1:1, 1:1"), vec![(0, 0)], "重复的只留一条");
        assert!(
            parse_column_map("0:1 1:0").is_empty(),
            "0 不是合法列号（1 起）"
        );
        assert!(parse_column_map("abc : x").is_empty());
        assert!(parse_column_map("1").is_empty(), "只有一侧不算一对");
        assert!(parse_column_map("").is_empty(), "留空 = 自动");
    }

    #[test]
    fn an_explicit_map_beats_the_header_names() {
        // 表头被改过名（中文 ↔ 英文）：自动按名字配不上，手工指定 1↔1、2↔2 之后
        // 只有真正不同的那一格算差异，列顺序也能反着指。
        let left = table("id,金额,备注\n1,10,ok\n2,20,no\n");
        let right = table("id,Amount,Note\n1,10,ok\n2,21,no\n");
        let auto = compare(
            &left,
            &right,
            &TableOptions {
                key: Some(0),
                ..TableOptions::default()
            },
        );
        assert!(
            auto.different > 1,
            "名字配不上时应该一片红：{:?}",
            auto.columns
        );
        let mapped = compare(
            &left,
            &right,
            &TableOptions {
                key: Some(0),
                map: vec![(0, 0), (1, 1), (2, 2)],
                ..TableOptions::default()
            },
        );
        assert_eq!(
            mapped.columns,
            vec![(Some(0), Some(0)), (Some(1), Some(1)), (Some(2), Some(2))]
        );
        assert_eq!(mapped.different, 1, "{:?}", mapped.rows);
        // 反着指也能对上（左 1 列是金额，右 2 列才是 Amount）。
        let flipped = compare(
            &left,
            &right,
            &TableOptions {
                key: Some(0),
                map: vec![(0, 0), (1, 2), (2, 1)],
                ..TableOptions::default()
            },
        );
        assert_eq!(
            flipped.columns,
            vec![(Some(0), Some(0)), (Some(1), Some(2)), (Some(2), Some(1))]
        );
    }

    #[test]
    fn a_useless_map_falls_back_to_auto() {
        // 全越界的映射不能把整张表比成空的：当成没指定，回到自动（按表头名 / 位置）。
        let left = table("id,v\n1,a\n");
        let right = table("id,v\n1,a\n");
        let diff = compare(
            &left,
            &right,
            &TableOptions {
                key: Some(0),
                map: vec![(9, 9), (8, 8)],
                ..TableOptions::default()
            },
        );
        assert_eq!(diff.columns, vec![(Some(0), Some(0)), (Some(1), Some(1))]);
        assert_eq!(diff.different, 0);
    }

    #[test]
    fn a_partly_useful_map_leaves_the_rest_unpaired() {
        // 只指了一对：指上的按用户，剩下的当成「对面没有这一列」，不再猜。
        let left = table("id,金额,备注\n1,10,ok\n");
        let right = table("id,Amount,Note\n1,10,ok\n");
        let diff = compare(
            &left,
            &right,
            &TableOptions {
                key: Some(0),
                map: vec![(0, 0)],
                ..TableOptions::default()
            },
        );
        assert_eq!(
            diff.columns,
            vec![
                (Some(0), Some(0)),
                (Some(1), None),
                (Some(2), None),
                (None, Some(1)),
                (None, Some(2)),
            ]
        );
    }

    #[test]
    fn missing_rows_are_reported_with_their_key() {
        let left = table("id,v\n1,a\n2,b\n");
        let right = table("id,v\n1,a\n3,c\n");
        let opts = TableOptions {
            key: Some(0),
            ..TableOptions::default()
        };
        let diff = compare(&left, &right, &opts);
        assert_eq!(diff.left_only, 1);
        assert_eq!(diff.right_only, 1);
        let only_left = diff
            .rows
            .iter()
            .find(|row| row.kind == RowKind::LeftOnly)
            .unwrap();
        assert_eq!(only_left.key, "2");
        assert!(only_left.note.contains("主键「2」"), "{}", only_left.note);
    }

    #[test]
    fn xlsx_cells_become_a_grid() {
        let cells = vec![
            ("A1".to_string(), "id".to_string()),
            ("B1".to_string(), "v".to_string()),
            ("A2".to_string(), "1".to_string()),
            ("B2".to_string(), "9".to_string()),
        ];
        let grid = from_cells(&cells, true);
        assert_eq!(grid.rows.len(), 2);
        assert_eq!(grid.rows[0], vec!["id", "v"]);
        assert_eq!(grid.rows[1], vec!["1", "9"]);
        assert_eq!(split_address("B12"), (11, 1));
        assert_eq!(column_label(&grid, Some(1)), "v");
        let bare = Table {
            rows: vec![vec!["a".into(), "b".into()]],
            has_header: false,
        };
        assert_eq!(column_label(&bare, Some(1)), "B");
    }

    #[test]
    fn aligned_texts_put_paired_rows_on_the_same_line() {
        let left = table("id,v\n1,a\n2,b\n");
        let right = table("id,v\n2,b\n1,a\n");
        let opts = TableOptions {
            key: Some(0),
            ..TableOptions::default()
        };
        let diff = compare(&left, &right, &opts);
        let (l, r) = aligned_texts(&left, &right, &diff);
        let left_lines: Vec<&str> = l.lines().collect();
        let right_lines: Vec<&str> = r.lines().collect();
        assert_eq!(left_lines.len(), right_lines.len());
        for (a, b) in left_lines.iter().zip(&right_lines) {
            assert_eq!(a, b, "对上的行左右完全一样");
        }
    }

    #[test]
    fn aligned_texts_keep_the_header_and_line_up_columns() {
        let left = table("id,name,amount\r\n1,Alice,10.00\r\n2,Bob,20.00\r\n3,Carol,5\r\n");
        let right = table("id,name,amount\r\n1,Alice,10.001\r\n2,Bobby,25.00\r\n");
        let opts = TableOptions {
            key: Some(0),
            tolerance: 0.01,
            ..TableOptions::default()
        };
        let diff = compare(&left, &right, &opts);
        let (l, r) = aligned_texts(&left, &right, &diff);
        let left_lines: Vec<&str> = l.lines().collect();
        let right_lines: Vec<&str> = r.lines().collect();

        // 表头留在第一行，两侧一样。
        assert!(left_lines[0].contains("id"), "{:?}", left_lines);
        assert_eq!(left_lines[0], right_lines[0], "表头两侧应完全一致");
        assert_eq!(left_lines.len(), 1 + 3, "表头 + 三行数据");
        assert_eq!(left_lines.len(), right_lines.len());

        // 每行等宽：列宽固定，所以上下左右都能对齐（缺行的一侧本来就是空行，跳过）。
        let width = left_lines[0].chars().count();
        for line in left_lines.iter().chain(right_lines.iter()) {
            if line.is_empty() {
                continue;
            }
            assert_eq!(line.chars().count(), width, "这一行没对齐：{line:?}");
        }

        // 容差内的行两侧写同一份文字，不在视图里制造假差异。
        assert!(left_lines[1].contains("10.00"), "{:?}", left_lines[1]);
        assert_eq!(left_lines[1], right_lines[1], "容差内的行应完全一样");

        // 真的改了的行各写各的。
        assert!(right_lines[2].contains("Bobby"), "{:?}", right_lines[2]);
        assert_ne!(left_lines[2], right_lines[2]);

        // 只有左侧有的行：右侧留空行（逐行比较里才能认成缺一行）。
        assert_eq!(right_lines[3], "");
        assert_eq!(display_width("金额"), 4);
    }

    #[test]
    fn grid_keeps_cells_apart_and_folds_the_header_into_one_row() {
        // 真网格（R3）：表头只算一行（不像文本视图那样被当数据行再铺一遍），
        // 单元格原样给出，不补空格；差异列号按映射后的列算。
        let left = table("id,name,amount\n1,Alice,10.00\n2,Bob,20.00\n3,Carol,5\n");
        let right = table("id,name,amount\n1,Alice,10.00\n2,Bobby,25.00\n");
        let opts = TableOptions {
            key: Some(0),
            tolerance: 0.01,
            ..TableOptions::default()
        };
        let diff = compare(&left, &right, &opts);
        let grid = grid(&left, &right, &diff);

        assert_eq!(grid.columns, 3);
        assert_eq!(grid.header, vec!["id", "name", "amount"]);
        assert!(grid.header_diff.is_empty(), "表头没改过");
        assert_eq!(grid.rows.len(), 3, "三行数据，表头不重复占一行");

        // 单元格是原值时左右分开给，没被拼成一整条字符串。
        assert_eq!(grid.rows[0].left, vec!["1", "Alice", "10.00"]);
        assert_eq!(grid.rows[0].right, vec!["1", "Alice", "10.00"]);
        assert!(!grid.rows[0].differs());

        // 第 2 行 name / amount 两格都不一样：差异列是 1 和 2。
        assert_eq!(grid.rows[1].left[1], "Bob");
        assert_eq!(grid.rows[1].right[1], "Bobby");
        assert_eq!(grid.rows[1].diff_cols, vec![1, 2]);
        assert!(grid.rows[1].differs());

        // 只有左侧有的行：右侧整排空串，列数仍然对齐。
        assert_eq!(grid.rows[2].left[1], "Carol");
        assert_eq!(grid.rows[2].right, vec![""; 3]);
        assert_eq!(grid.cell(2, 1, false), "");
        assert_eq!(grid.cell(2, 1, true), "Carol");
    }

    #[test]
    fn grid_marks_renamed_headers_and_missing_columns() {
        // 列顺序换过 + 有一列只在右边：列映射照旧生效，缺列留空。
        let left = table("id,name\n1,A\n");
        let right = table("id,title,extra\n1,A,x\n");
        let opts = TableOptions {
            key: Some(0),
            ..TableOptions::default()
        };
        let diff = compare(&left, &right, &opts);
        let grid = grid(&left, &right, &diff);
        assert_eq!(grid.columns, diff.columns.len());
        assert_eq!(
            grid.header,
            vec!["id", "name", "title", "extra"],
            "列映射：{:?}",
            diff.columns
        );
        // 多出来的列在左侧是空串。
        let extra = diff.columns.len() - 1;
        assert_eq!(grid.header[extra], "extra");
        assert_eq!(grid.rows[0].left[extra], "", "左表没有这一列");
        assert_eq!(grid.rows[0].right[extra], "x");
    }

    #[test]
    fn hidden_columns_drop_out_of_the_grid_and_the_verdict() {
        // 多一列整列都不一样，但用户不看它：忽略之后这行要算相同，网格里也没这列。
        let left = table("id,name,tag\n1,A,x\n");
        let right = table("id,name,tag\n1,A,y\n");
        let loud = compare(
            &left,
            &right,
            &TableOptions {
                key: Some(0),
                ..Default::default()
            },
        );
        assert_eq!(loud.different, 1);

        let quiet = compare(
            &left,
            &right,
            &TableOptions {
                key: Some(0),
                hidden: vec![2],
                ..Default::default()
            },
        );
        assert_eq!(quiet.same, 1, "忽略第三列后这一行没有差异");
        assert_eq!(quiet.different, 0);
        assert_eq!(quiet.columns.len(), 2);
        let grid = grid(&left, &right, &quiet);
        assert_eq!(grid.header, vec!["id", "name"]);
    }

    #[test]
    fn display_precision_swallows_trailing_decimals() {
        let left = table("id,amount\n1,10.004\n2,9.5\n");
        let right = table("id,amount\n1,10.001\n2,9.6\n");
        let exact = compare(
            &left,
            &right,
            &TableOptions {
                key: Some(0),
                ..Default::default()
            },
        );
        assert_eq!(exact.different, 2);

        let loose = compare(
            &left,
            &right,
            &TableOptions {
                key: Some(0),
                precision: Some(2),
                ..Default::default()
            },
        );
        assert_eq!(loose.same, 1, "10.004 与 10.001 在两位小数下相同");
        assert_eq!(loose.different, 1, "9.5 与 9.6 在两位小数下仍然不同");
        assert_eq!(
            loose.within_tolerance, 1,
            "按精度算相等也算「容差内」那一档"
        );
    }
}
