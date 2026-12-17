//! OOXML readers: `.docx` gives us paragraphs and table rows, `.xlsx` gives
//! us cell values, formulas and merged ranges.
//!
//! Both formats are zip containers of XML, so no extra dependency is needed —
//! the `zip` crate we already use for "archives as trees" opens them, and two
//! small scanners pull the text out. The point is to compare *content* (what a
//! person typed) instead of the packed bytes, which change on every save even
//! when nothing visible did.
//!
//! Deliberately shallow: styles, revisions, comments, embedded objects and
//! number formats are ignored. `.doc` / `.xls` never come here, they stay
//! binary comparisons.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use zip::ZipArchive;

/// Safety valve: a pathological workbook must not turn into a huge report.
const MAX_CELLS: usize = 200_000;

fn open_zip(path: &Path) -> std::io::Result<ZipArchive<BufReader<File>>> {
    let file = File::open(path)?;
    ZipArchive::new(BufReader::new(file))
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))
}

fn read_entry(archive: &mut ZipArchive<BufReader<File>>, name: &str) -> std::io::Result<String> {
    let mut entry = archive.by_name(name).map_err(|err| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("缺少 {name}：{err}"),
        )
    })?;
    let mut text = String::new();
    entry.read_to_string(&mut text)?;
    Ok(text)
}

fn read_entry_opt(archive: &mut ZipArchive<BufReader<File>>, name: &str) -> Option<String> {
    let mut entry = archive.by_name(name).ok()?;
    let mut text = String::new();
    entry.read_to_string(&mut text).ok()?;
    Some(text)
}

/// True when the format table says this is a Word document we can read.
pub fn is_docx(path: &Path) -> bool {
    crate::formats::view_of(path) == crate::formats::View::Word
}

/// True when the format table says this is a workbook we can read.
pub fn is_xlsx(path: &Path) -> bool {
    crate::formats::view_of(path) == crate::formats::View::Sheet
}

#[allow(dead_code)]
fn ext_eq(path: &Path, want: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(want))
        .unwrap_or(false)
}

// ---------------------------------------------------------------- docx

/// One line per Word paragraph and one line per table row. Table cells are
/// joined with ` | ` so added rows and cells show up as their own diff lines.
pub fn docx_lines(path: &Path) -> std::io::Result<Vec<String>> {
    let mut archive = open_zip(path)?;
    let xml = read_entry(&mut archive, "word/document.xml")?;
    Ok(document_lines(&xml))
}

/// Walk the body in document order, skipping over a table when one starts
/// before the next paragraph so cell paragraphs are not emitted twice.
fn document_lines(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    loop {
        let table = find_open(xml, cursor, "<w:tbl");
        let paragraph = find_open(xml, cursor, "<w:p");
        let Some(at) = table.into_iter().chain(paragraph).min() else {
            break;
        };
        let is_table = table == Some(at);
        let Some(close) = xml[at..].find('>') else {
            break;
        };
        let body_start = at + close + 1;
        let self_closing = xml[at..body_start].ends_with("/>");
        if is_table {
            let end = if self_closing {
                body_start
            } else {
                block_end(xml, body_start, "<w:tbl", "</w:tbl>")
            };
            out.extend(table_lines(&xml[body_start..end]));
            cursor = if self_closing {
                body_start
            } else {
                (end + 8).min(xml.len())
            };
        } else {
            let end = if self_closing {
                body_start
            } else {
                xml[body_start..]
                    .find("</w:p>")
                    .map(|offset| body_start + offset)
                    .unwrap_or(xml.len())
            };
            if self_closing {
                out.push(String::new());
            } else {
                let mut text = String::new();
                for run in runs(&xml[body_start..end]) {
                    text.push_str(&run);
                }
                out.extend(text.split('\n').map(str::to_string));
            }
            cursor = if self_closing {
                body_start
            } else {
                (end + 6).min(xml.len())
            };
        }
    }
    out
}

fn find_open(xml: &str, from: usize, tag: &str) -> Option<usize> {
    let mut cursor = from;
    while cursor < xml.len() {
        let offset = xml[cursor..].find(tag)?;
        let at = cursor + offset;
        let after = xml.as_bytes().get(at + tag.len()).copied();
        if matches!(after, Some(b'>') | Some(b' ') | Some(b'/')) {
            return Some(at);
        }
        cursor = at + tag.len();
    }
    None
}

/// End offset of a block, respecting nested tables in a cell.
fn block_end(xml: &str, from: usize, open: &str, close: &str) -> usize {
    let mut depth = 1usize;
    let mut cursor = from;
    while depth > 0 {
        let next_open = find_open(xml, cursor, open);
        let next_close = xml[cursor..].find(close).map(|offset| cursor + offset);
        match (next_open, next_close) {
            (Some(at), Some(end)) if at < end => {
                depth += 1;
                cursor = at + open.len();
            }
            (_, Some(end)) => {
                depth -= 1;
                cursor = end + close.len();
                if depth == 0 {
                    return end;
                }
            }
            _ => return xml.len(),
        }
    }
    xml.len()
}

/// Each table row becomes one line; each cell keeps its paragraph text.
fn table_lines(table: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(row) = find_open(table, cursor, "<w:tr") {
        let Some(tag_end) = table[row..].find('>') else {
            break;
        };
        let body_start = row + tag_end + 1;
        let row_end = block_end(table, body_start, "<w:tr", "</w:tr>");
        let row_xml = &table[body_start..row_end];
        let mut cells = Vec::new();
        let mut cell_cursor = 0usize;
        while let Some(cell) = find_open(row_xml, cell_cursor, "<w:tc") {
            let Some(cell_tag_end) = row_xml[cell..].find('>') else {
                break;
            };
            let cell_body = cell + cell_tag_end + 1;
            let cell_end = block_end(row_xml, cell_body, "<w:tc", "</w:tc>");
            let text = paragraphs(&row_xml[cell_body..cell_end])
                .into_iter()
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            cells.push(text);
            cell_cursor = (cell_end + 7).min(row_xml.len());
        }
        if !cells.is_empty() {
            out.push(format!("[表格] {}", cells.join(" | ")));
        }
        cursor = if row_end >= table.len() {
            table.len()
        } else {
            (row_end + 7).min(table.len())
        };
    }
    out
}

/// 结构化块（`FMT-04`）：段落一块、表格单元格各一块，供语义视图按路径配对。
pub fn docx_blocks(path: &Path) -> std::io::Result<Vec<crate::structview::Block>> {
    let mut archive = open_zip(path)?;
    let xml = read_entry(&mut archive, "word/document.xml")?;
    Ok(document_blocks(&xml))
}

/// 正文按文档序遍历：遇到表格整块吐单元格，否则一段一块。
fn document_blocks(xml: &str) -> Vec<crate::structview::Block> {
    use crate::structview::Block;
    let mut out: Vec<Block> = Vec::new();
    let mut cursor = 0usize;
    let mut p_no = 0usize;
    let mut tbl_no = 0usize;
    loop {
        let table = find_open(xml, cursor, "<w:tbl");
        let paragraph = find_open(xml, cursor, "<w:p");
        let Some(at) = table.into_iter().chain(paragraph).min() else {
            break;
        };
        let is_table = table == Some(at);
        let Some(close) = xml[at..].find('>') else {
            break;
        };
        let body_start = at + close + 1;
        let self_closing = xml[at..body_start].ends_with("/>");
        if is_table {
            let end = if self_closing {
                body_start
            } else {
                block_end(xml, body_start, "<w:tbl", "</w:tbl>")
            };
            tbl_no += 1;
            out.extend(table_blocks(&xml[body_start..end], tbl_no));
            cursor = if self_closing {
                body_start
            } else {
                (end + 8).min(xml.len())
            };
        } else {
            let end = if self_closing {
                body_start
            } else {
                xml[body_start..]
                    .find("</w:p>")
                    .map(|offset| body_start + offset)
                    .unwrap_or(xml.len())
            };
            p_no += 1;
            let text = if self_closing {
                String::new()
            } else {
                let mut text = String::new();
                for run in runs(&xml[body_start..end]) {
                    text.push_str(&run);
                }
                text.replace('\n', " ⏎ ")
            };
            out.push(Block {
                label: format!("段落 {p_no}"),
                path: format!("p[{p_no}]"),
                kind: "段落",
                depth: 0,
                text,
            });
            cursor = if self_closing {
                body_start
            } else {
                (end + 6).min(xml.len())
            };
        }
    }
    out
}

/// 表格：每行每列各一块，路径 `tbl[1].r[2].c[3]`，这样加行删列只影响那几格。
fn table_blocks(table: &str, tbl_no: usize) -> Vec<crate::structview::Block> {
    use crate::structview::Block;
    let mut out = Vec::new();
    let mut row_no = 0usize;
    let mut cursor = 0usize;
    while let Some(row) = find_open(table, cursor, "<w:tr") {
        let Some(tag_end) = table[row..].find('>') else {
            break;
        };
        let body_start = row + tag_end + 1;
        let row_end = block_end(table, body_start, "<w:tr", "</w:tr>");
        let row_xml = &table[body_start..row_end];
        row_no += 1;
        let mut cell_no = 0usize;
        let mut cell_cursor = 0usize;
        while let Some(cell) = find_open(row_xml, cell_cursor, "<w:tc") {
            let Some(cell_tag_end) = row_xml[cell..].find('>') else {
                break;
            };
            let cell_body = cell + cell_tag_end + 1;
            let cell_end = block_end(row_xml, cell_body, "<w:tc", "</w:tc>");
            cell_no += 1;
            let text = paragraphs(&row_xml[cell_body..cell_end])
                .into_iter()
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            out.push(Block {
                label: format!("表 {tbl_no} 行 {row_no} 列 {cell_no}"),
                path: format!("tbl[{tbl_no}].r[{row_no}].c[{cell_no}]"),
                kind: "单元格",
                depth: 2,
                text,
            });
            cell_cursor = (cell_end + 7).min(row_xml.len());
        }
        cursor = if row_end >= table.len() {
            table.len()
        } else {
            (row_end + 7).min(table.len())
        };
    }
    out
}

fn paragraphs(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor < xml.len() {
        let Some(offset) = xml[cursor..].find("<w:p") else {
            break;
        };
        let start = cursor + offset;
        // `<w:p>`, `<w:p ...>` and `<w:p/>` are paragraphs; `<w:pPr>` and
        // `<w:pStyle>` are properties and must not be mistaken for one.
        let next = xml.as_bytes().get(start + 4).copied();
        if !matches!(next, Some(b'>') | Some(b' ') | Some(b'/')) {
            cursor = start + 4;
            continue;
        }

        let body_start = match xml[start..].find('>') {
            Some(offset) => start + offset + 1,
            None => break,
        };
        // A self-closing paragraph is an empty line.
        if xml[start..body_start].ends_with("/>") {
            out.push(String::new());
            cursor = body_start;
            continue;
        }

        let end = xml[body_start..]
            .find("</w:p>")
            .map(|offset| body_start + offset)
            .unwrap_or(xml.len());
        let mut text = String::new();
        for run in runs(&xml[body_start..end]) {
            text.push_str(&run);
        }
        for line in text.split('\n') {
            out.push(line.to_string());
        }
        cursor = (end + 6).min(xml.len());
    }
    out
}

/// Text of every `<w:t>` in a fragment, with tabs and breaks expanded.
fn runs(fragment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor < fragment.len() {
        // Nearest of the three markers we care about, skipping lookalikes such
        // as `<w:tbl>` or `<w:tabStop>`.
        let mut next: Option<(usize, &str)> = None;
        for marker in ["<w:t", "<w:tab", "<w:br"] {
            let Some(offset) = fragment[cursor..].find(marker) else {
                continue;
            };
            let at = cursor + offset;
            let after = fragment.as_bytes().get(at + marker.len()).copied();
            if !matches!(after, Some(b'>') | Some(b' ') | Some(b'/')) {
                continue;
            }
            if next.map(|(best, _)| at < best).unwrap_or(true) {
                next = Some((at, marker));
            }
        }
        let Some((at, marker)) = next else {
            break;
        };
        let Some(close) = fragment[at..].find('>') else {
            break;
        };
        let body_start = at + close + 1;

        match marker {
            "<w:t" => match fragment[body_start..].find("</w:t>") {
                Some(offset) => {
                    let body_end = body_start + offset;
                    out.push(unescape(&fragment[body_start..body_end]));
                    cursor = (body_end + 6).min(fragment.len());
                }
                None => {
                    out.push(unescape(&fragment[body_start..]));
                    cursor = fragment.len();
                }
            },
            "<w:tab" => {
                out.push("\t".to_string());
                cursor = skip_close(fragment, body_start, "</w:tab>");
            }
            _ => {
                out.push("\n".to_string());
                cursor = skip_close(fragment, body_start, "</w:br>");
            }
        }
    }
    out
}

/// Text of every bare `<t>` (the shape used by shared strings and inline
/// strings, which carry no `w:` prefix).
fn plain_texts(fragment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor < fragment.len() {
        let Some(offset) = fragment[cursor..].find("<t") else {
            break;
        };
        let at = cursor + offset;
        let after = fragment.as_bytes().get(at + 2).copied();
        if !matches!(after, Some(b'>') | Some(b' ') | Some(b'/')) {
            cursor = at + 2;
            continue;
        }
        let Some(close) = fragment[at..].find('>') else {
            break;
        };
        let body_start = at + close + 1;
        match fragment[body_start..].find("</t>") {
            Some(offset) => {
                let body_end = body_start + offset;
                out.push(unescape(&fragment[body_start..body_end]));
                cursor = (body_end + 4).min(fragment.len());
            }
            // Self-closing `<t/>`: no text.
            None => cursor = body_start,
        }
    }
    out
}

/// Move past the closing tag, or at least past the opening one, so the scan
/// always makes progress even on malformed input.
fn skip_close(fragment: &str, from: usize, closing: &str) -> usize {
    match fragment[from..].find(closing) {
        Some(offset) => (from + offset + closing.len()).min(fragment.len()),
        None => from,
    }
}

// ---------------------------------------------------------------- xlsx

#[derive(Debug, Clone)]
pub struct Sheet {
    pub name: String,
    /// `(address like A1, display value)`, address order preserved. Formula
    /// cells read `=FORMULA ⇒ cached value`.
    pub cells: Vec<(String, String)>,
    /// Merged ranges exactly as the worksheet writes them (`A1:B2`).
    pub merges: Vec<String>,
}

fn sheets(path: &Path) -> std::io::Result<Vec<Sheet>> {
    let mut archive = open_zip(path)?;
    let shared = shared_strings(&mut archive);
    let plan = sheet_plan(&mut archive);

    let mut out = Vec::new();
    for (name, target) in plan {
        let Some(xml) = read_entry_opt(&mut archive, &target) else {
            continue;
        };
        let cells = sheet_cells(&xml, &shared);
        let merges = sheet_merges(&xml);
        out.push(Sheet {
            name,
            cells,
            merges,
        });
    }
    Ok(out)
}

/// 工作簿里的工作表名，按工作簿顺序。只读 `workbook.xml` 与 rels，不碰单元格——
/// 界面在多工作表时用它画「表 2/3」这类切换条，代价只有一次 zip 目录扫描。
pub fn sheet_names(path: &Path) -> std::io::Result<Vec<String>> {
    let mut archive = open_zip(path)?;
    Ok(sheet_plan(&mut archive)
        .into_iter()
        .map(|(name, _)| name)
        .collect())
}

/// 工作簿里每个工作表摊成网格（O5 用）：`(工作表名, 表格)`。
/// 表格按地址铺成行列，空行空列在末尾去掉；第一行当表头。
pub fn sheet_tables(path: &Path) -> std::io::Result<Vec<(String, crate::table::Table)>> {
    let sheets = sheets(path)?;
    Ok(sheets
        .into_iter()
        .map(|sheet| {
            let table = crate::table::from_cells(&sheet.cells, true);
            (sheet.name, table)
        })
        .collect())
}

fn shared_strings(archive: &mut ZipArchive<BufReader<File>>) -> Vec<String> {
    let Some(xml) = read_entry_opt(archive, "xl/sharedStrings.xml") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(offset) = xml[cursor..].find("<si>") {
        let body_start = cursor + offset + 4;
        let body_end = xml[body_start..]
            .find("</si>")
            .map(|offset| body_start + offset)
            .unwrap_or(xml.len());
        // Shared strings use the bare `<t>`, not `<w:t>`.
        let joined: String = plain_texts(&xml[body_start..body_end]).concat();
        out.push(joined);
        cursor = (body_end + 5).min(xml.len());
    }
    out
}

/// Sheet name + the zip entry that holds its XML, in workbook order.
fn sheet_plan(archive: &mut ZipArchive<BufReader<File>>) -> Vec<(String, String)> {
    let mut rels: BTreeMap<String, String> = BTreeMap::new();
    if let Some(xml) = read_entry_opt(archive, "xl/_rels/workbook.xml.rels") {
        let mut cursor = 0usize;
        while let Some(offset) = xml[cursor..].find("<Relationship") {
            let at = cursor + offset;
            let tag_end = match xml[at..].find('>') {
                Some(offset) => at + offset,
                None => break,
            };
            let tag = &xml[at..tag_end];
            if let (Some(id), Some(target)) = (attr(tag, "Id"), attr(tag, "Target")) {
                let target = target.trim_start_matches('/').to_string();
                let full = if target.starts_with("xl/") {
                    target
                } else {
                    format!("xl/{target}")
                };
                rels.insert(id, full);
            }
            cursor = tag_end + 1;
        }
    }

    let mut plan = Vec::new();
    if let Some(xml) = read_entry_opt(archive, "xl/workbook.xml") {
        let mut cursor = 0usize;
        while let Some(offset) = xml[cursor..].find("<sheet") {
            let at = cursor + offset;
            let tag_end = match xml[at..].find('>') {
                Some(offset) => at + offset,
                None => break,
            };
            let tag = &xml[at..tag_end];
            if let (Some(name), Some(id)) = (attr(tag, "name"), attr(tag, "r:id")) {
                if let Some(target) = rels.get(&id) {
                    plan.push((unescape(&name), target.clone()));
                }
            }
            cursor = tag_end + 1;
        }
    }

    if plan.is_empty() {
        // No workbook index: fall back to the worksheet files we can see, in
        // name order, and call them Sheet1, Sheet2 … like Excel would.
        let mut names = Vec::new();
        for index in 0..archive.len() {
            if let Ok(entry) = archive.by_index(index) {
                let name = entry.name().to_string();
                if name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml") {
                    names.push(name);
                }
            }
        }
        names.sort();
        for (index, target) in names.into_iter().enumerate() {
            plan.push((format!("Sheet{}", index + 1), target));
        }
    }

    plan
}

fn sheet_cells(xml: &str, shared: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(offset) = xml[cursor..].find("<c ") {
        let at = cursor + offset;
        let tag_end = match xml[at..].find('>') {
            Some(offset) => at + offset,
            None => break,
        };
        let tag = &xml[at..tag_end];
        let self_closing = tag.ends_with('/');
        let body_start = tag_end + 1;
        let body_end = if self_closing {
            body_start
        } else {
            xml[body_start..]
                .find("</c>")
                .map(|offset| body_start + offset)
                .unwrap_or(xml.len())
        };
        let body = &xml[body_start..body_end];
        cursor = if self_closing {
            body_start
        } else {
            (body_end + 4).min(xml.len())
        };

        let Some(reference) = attr(tag, "r") else {
            continue;
        };
        let kind = attr(tag, "t").unwrap_or_default();
        let value = if kind == "s" {
            raw_value(body)
                .and_then(|index| index.parse::<usize>().ok())
                .and_then(|index| shared.get(index).cloned())
                .unwrap_or_default()
        } else if kind == "inlineStr" {
            plain_texts(body).concat()
        } else {
            raw_value(body).unwrap_or_default()
        };
        let formula = formula_text(body);

        // A cell whose value and formula are both empty carries no
        // information worth a row.
        if value.is_empty() && formula.is_none() {
            continue;
        }
        let display = match formula {
            Some(formula) if value.is_empty() => format!("={formula}"),
            Some(formula) => format!("={formula} ⇒ {}", unescape(&value)),
            None => unescape(&value),
        };
        out.push((reference, display));
    }
    out
}

/// Formula text inside `<f>…</f>`. Shared-formula followers have no text of
/// their own but still carry `<f …/>`; those compare as their cached value.
fn formula_text(body: &str) -> Option<String> {
    let at = find_open(body, 0, "<f")?;
    let tag_end = body[at..].find('>')? + at;
    if body[at..=tag_end].ends_with("/>") {
        return None;
    }
    let start = tag_end + 1;
    let end = body[start..].find("</f>")? + start;
    Some(unescape(&body[start..end]))
}

/// Merged ranges declared under `<mergeCells>`.
fn sheet_merges(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(offset) = xml[cursor..].find("<mergeCell") {
        let at = cursor + offset;
        let Some(tag_end) = xml[at..].find('>') else {
            break;
        };
        let tag = &xml[at..at + tag_end];
        if let Some(range) = attr(tag, "ref") {
            out.push(unescape(&range));
        }
        cursor = at + tag_end + 1;
    }
    out
}

/// Text of `<v>…</v>`, unescaped lazily (callers may re-escape).
fn raw_value(body: &str) -> Option<String> {
    let start = body.find("<v>")? + 3;
    let end = body[start..].find("</v>")? + start;
    Some(body[start..end].to_string())
}

/// Value of `name="…"` inside a raw tag.
fn attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(tag[start..end].to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CellKind {
    Same,
    Different,
    LeftOnly,
    RightOnly,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CellDelta {
    /// `Sheet1!B4`, already assembled for display.
    pub addr: String,
    pub sheet: String,
    pub left: Option<String>,
    pub right: Option<String>,
    pub kind: CellKind,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MergeDelta {
    /// `Sheet1!A1:B2`, already assembled for display.
    pub addr: String,
    pub sheet: String,
    pub left: Option<String>,
    pub right: Option<String>,
    pub kind: CellKind,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SheetDiff {
    pub cells: Vec<CellDelta>,
    /// Changed merged ranges, also mixed into `cells` so the existing row view
    /// shows them without a second table.
    pub merges: Vec<MergeDelta>,
    pub sheets: Vec<String>,
    pub same: usize,
    pub different: usize,
    pub left_only: usize,
    pub right_only: usize,
    pub merge_same: usize,
    pub merge_different: usize,
    pub truncated: bool,
}

/// Cell-by-cell comparison, aligned on `Sheet!Address`.
pub fn xlsx_diff(left: &Path, right: &Path) -> std::io::Result<SheetDiff> {
    let left_sheets = sheets(left)?;
    let right_sheets = sheets(right)?;

    let mut order: Vec<String> = left_sheets.iter().map(|s| s.name.clone()).collect();
    for sheet in &right_sheets {
        if !order.iter().any(|name| name == &sheet.name) {
            order.push(sheet.name.clone());
        }
    }

    let mut report = SheetDiff {
        cells: Vec::new(),
        merges: Vec::new(),
        sheets: order.clone(),
        same: 0,
        different: 0,
        left_only: 0,
        right_only: 0,
        merge_same: 0,
        merge_different: 0,
        truncated: false,
    };

    for name in order {
        let left_cells: BTreeMap<String, String> = left_sheets
            .iter()
            .filter(|sheet| sheet.name == name)
            .flat_map(|sheet| sheet.cells.iter().cloned())
            .collect();
        let right_cells: BTreeMap<String, String> = right_sheets
            .iter()
            .filter(|sheet| sheet.name == name)
            .flat_map(|sheet| sheet.cells.iter().cloned())
            .collect();
        let left_merges: BTreeSet<String> = left_sheets
            .iter()
            .filter(|sheet| sheet.name == name)
            .flat_map(|sheet| sheet.merges.iter().cloned())
            .collect();
        let right_merges: BTreeSet<String> = right_sheets
            .iter()
            .filter(|sheet| sheet.name == name)
            .flat_map(|sheet| sheet.merges.iter().cloned())
            .collect();

        let mut addresses: Vec<String> = left_cells.keys().cloned().collect();
        for address in right_cells.keys() {
            if !left_cells.contains_key(address) {
                addresses.push(address.clone());
            }
        }
        addresses.sort_by_key(|address| cell_order(address));

        for address in addresses {
            if report.cells.len() >= MAX_CELLS {
                report.truncated = true;
                break;
            }
            let left_value = left_cells.get(&address).cloned();
            let right_value = right_cells.get(&address).cloned();
            let kind = match (&left_value, &right_value) {
                (Some(a), Some(b)) if a == b => {
                    report.same += 1;
                    CellKind::Same
                }
                (Some(_), Some(_)) => {
                    report.different += 1;
                    CellKind::Different
                }
                (Some(_), None) => {
                    report.left_only += 1;
                    CellKind::LeftOnly
                }
                (None, Some(_)) => {
                    report.right_only += 1;
                    CellKind::RightOnly
                }
                (None, None) => continue,
            };
            report.cells.push(CellDelta {
                addr: format!("{name}!{address}"),
                sheet: name.clone(),
                left: left_value,
                right: right_value,
                kind,
            });
        }

        let mut ranges: Vec<String> = left_merges.iter().cloned().collect();
        for range in &right_merges {
            if !left_merges.contains(range) {
                ranges.push(range.clone());
            }
        }
        ranges.sort_by_key(|range| range.split(':').next().map(cell_order).unwrap_or((0, 0)));
        for range in ranges {
            let left = left_merges.contains(&range);
            let right = right_merges.contains(&range);
            let kind = match (left, right) {
                (true, true) => {
                    report.merge_same += 1;
                    continue;
                }
                (true, false) => CellKind::LeftOnly,
                (false, true) => CellKind::RightOnly,
                (false, false) => continue,
            };
            if report.cells.len() >= MAX_CELLS {
                report.truncated = true;
                break;
            }
            report.merge_different += 1;
            let side = if left { Some(range.clone()) } else { None };
            let other = if right { Some(range.clone()) } else { None };
            report.merges.push(MergeDelta {
                addr: format!("{name}!{range}（合并区域）"),
                sheet: name.clone(),
                left: side.clone(),
                right: other.clone(),
                kind,
            });
            report.cells.push(CellDelta {
                addr: format!("{name}!{range}（合并区域）"),
                sheet: name.clone(),
                left: side,
                right: other,
                kind,
            });
        }
        if report.truncated {
            break;
        }
    }

    Ok(report)
}

/// Sort key that keeps A1, A2, …, B1 in reading order.
fn cell_order(address: &str) -> (u32, u32) {
    let letters: String = address
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    let digits: String = address
        .chars()
        .skip_while(|c| c.is_ascii_alphabetic())
        .filter(|c| c.is_ascii_digit())
        .collect();
    let mut column = 0u32;
    for byte in letters.bytes() {
        column = column * 26 + u32::from(byte.to_ascii_uppercase() - b'A' + 1);
    }
    (digits.parse().unwrap_or(0), column)
}

/// Hand-rolled `&amp;` style decoding: the five predefined entities plus
/// numeric references. Enough for document text, and it avoids pulling an XML
/// parser in for three attributes.
fn unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        let Some(semi) = tail.find(';').filter(|end| *end <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => out.push_str(&tail[..=semi]),
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Convenience used by the CLI: the document as one text blob.
pub fn docx_text(path: &Path) -> std::io::Result<String> {
    let mut text = docx_lines(path)?.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_ignore_properties_and_expand_breaks() {
        let xml = r#"<w:body><w:p><w:pPr><w:pStyle w:val="x"/></w:pPr><w:r><w:t>hello</w:t></w:r><w:r><w:tab/></w:r><w:r><w:t xml:space="preserve">world</w:t></w:r></w:p><w:p/><w:p><w:r><w:t>a</w:t><w:br/><w:t>b</w:t></w:r></w:p></w:body>"#;
        let lines = paragraphs(xml);
        assert_eq!(lines, vec!["hello\tworld", "", "a", "b"]);
    }

    #[test]
    fn entities_decode() {
        assert_eq!(unescape("a &amp; b &#65; &#x42;"), "a & b A B");
    }

    #[test]
    fn cell_order_reads_like_a_sheet() {
        assert!(cell_order("A2") < cell_order("A10"));
        // Row-major: row 1 always comes before row 9.
        assert!(cell_order("B1") < cell_order("A9"));
        assert!(cell_order("Z1") < cell_order("AA1"));
    }

    #[test]
    fn sheet_cells_read_shared_and_inline_strings() {
        let shared = vec!["alpha".to_string(), "beta".to_string()];
        let xml = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>42</v></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>inline</t></is></c><c r="B2" t="s"><v>1</v></c></row></sheetData></worksheet>"#;
        let cells = sheet_cells(xml, &shared);
        assert_eq!(
            cells,
            vec![
                ("A1".to_string(), "alpha".to_string()),
                ("B1".to_string(), "42".to_string()),
                ("A2".to_string(), "inline".to_string()),
                ("B2".to_string(), "beta".to_string()),
            ]
        );
    }
}
