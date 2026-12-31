//! OOXML readers: `.docx` gives us paragraphs and table rows, `.xlsx` gives
//! us cell values, formulas and merged ranges.
//!
//! Both formats are zip containers of XML, so no extra dependency is needed —
//! the `zip` crate we already use for "archives as trees" opens them, and two
//! small scanners pull the text out. The point is to compare *content* (what a
//! person typed) instead of the packed bytes, which change on every save even
//! when nothing visible did.
//!
//! Word reads the body plus headers, footers and comments, marks tracked
//! insertions / deletions and knows heading levels; Excel applies the cell's
//! number format to the displayed value and expands shared formulas. Embedded
//! objects and footnotes are still ignored. `.doc` / `.xls` never come here,
//! they stay binary comparisons.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, Write};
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

fn read_entry_opt<R: Read + Seek>(archive: &mut ZipArchive<R>, name: &str) -> Option<String> {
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
    let mut out = document_lines(&xml);
    // 页眉 / 页脚 / 批注和正文同属一个文档，缺了就当没有（多数文档本来也没有页眉）。
    for (index, part) in part_entries(&mut archive, "word/header")
        .into_iter()
        .enumerate()
    {
        out.push(format!("[页眉 {}]", index + 1));
        out.extend(document_lines(&part));
    }
    for (index, part) in part_entries(&mut archive, "word/footer")
        .into_iter()
        .enumerate()
    {
        out.push(format!("[页脚 {}]", index + 1));
        out.extend(document_lines(&part));
    }
    out.extend(comment_lines(&mut archive));
    // 脚注 / 尾注也是正文的一部分：一个都没有就当空，有就排在批注前面。
    for (index, part) in part_entries(&mut archive, "word/footnotes")
        .into_iter()
        .enumerate()
    {
        out.push(format!("[脚注 {}]", index + 1));
        out.extend(document_lines(&part));
    }
    for (index, part) in part_entries(&mut archive, "word/endnotes")
        .into_iter()
        .enumerate()
    {
        out.push(format!("[尾注 {}]", index + 1));
        out.extend(document_lines(&part));
    }
    Ok(out)
}

/// 某前缀下的一组 XML 部件（`word/header1.xml`、`word/footer2.xml` …），按名字排序。
fn part_entries(archive: &mut ZipArchive<BufReader<File>>, prefix: &str) -> Vec<String> {
    let mut names = Vec::new();
    for index in 0..archive.len() {
        if let Ok(entry) = archive.by_index(index) {
            let name = entry.name().to_string();
            if name.starts_with(prefix) && name.ends_with(".xml") {
                names.push(name);
            }
        }
    }
    names.sort();
    names
        .into_iter()
        .filter_map(|name| read_entry_opt(archive, &name))
        .collect()
}

/// 批注一行一条：`[批注 1] 作者：文字`，段内换段用 `⏎` 连。
fn comment_lines(archive: &mut ZipArchive<BufReader<File>>) -> Vec<String> {
    let Some(xml) = read_entry_opt(archive, "word/comments.xml") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut no = 0usize;
    while let Some(offset) = xml[cursor..].find("<w:comment ") {
        let at = cursor + offset;
        let Some(tag_end) = xml[at..].find('>') else {
            break;
        };
        let tag = &xml[at..at + tag_end];
        let body_start = at + tag_end + 1;
        let body_end = xml[body_start..]
            .find("</w:comment>")
            .map(|offset| body_start + offset)
            .unwrap_or(xml.len());
        no += 1;
        let text = paragraphs(&xml[body_start..body_end])
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ⏎ ");
        let author = attr(tag, "w:author").unwrap_or_default();
        out.push(if author.is_empty() {
            format!("[批注 {no}] {text}")
        } else {
            format!("[批注 {no}] {}：{text}", unescape(&author))
        });
        cursor = (body_end + 12).min(xml.len());
    }
    out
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
                out.extend(
                    paragraph_text(&xml[body_start..end])
                        .split('\n')
                        .map(str::to_string),
                );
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
    let mut out = Vec::new();
    // 页眉页脚按部件分组，路径带 `hdr[1].` / `ftr[1].` 前缀，不与正文的 `p[N]` 撞号。
    for (index, part) in part_entries(&mut archive, "word/header")
        .into_iter()
        .enumerate()
    {
        out.extend(part_blocks(
            &part,
            &format!("hdr[{}].", index + 1),
            &format!("页眉 {} ", index + 1),
        ));
    }
    out.extend(document_blocks(&xml));
    for (index, part) in part_entries(&mut archive, "word/footer")
        .into_iter()
        .enumerate()
    {
        out.extend(part_blocks(
            &part,
            &format!("ftr[{}].", index + 1),
            &format!("页脚 {} ", index + 1),
        ));
    }
    if let Some(xml) = read_entry_opt(&mut archive, "word/comments.xml") {
        out.extend(comment_blocks(&xml));
    }
    // 脚注 / 尾注：路径前缀 `fn[...]` / `en[...]`，结构视图里跟页眉页脚一样分组。
    for (index, part) in part_entries(&mut archive, "word/footnotes")
        .into_iter()
        .enumerate()
    {
        out.extend(part_blocks(
            &part,
            &format!("fn[{}].", index + 1),
            &format!("脚注 {} ", index + 1),
        ));
    }
    for (index, part) in part_entries(&mut archive, "word/endnotes")
        .into_iter()
        .enumerate()
    {
        out.extend(part_blocks(
            &part,
            &format!("en[{}].", index + 1),
            &format!("尾注 {} ", index + 1),
        ));
    }
    Ok(out)
}

/// 批注一块一条，路径 `cmt[N]`，值里带作者。
fn comment_blocks(xml: &str) -> Vec<crate::structview::Block> {
    use crate::structview::Block;
    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut no = 0usize;
    while let Some(offset) = xml[cursor..].find("<w:comment ") {
        let at = cursor + offset;
        let Some(tag_end) = xml[at..].find('>') else {
            break;
        };
        let tag = &xml[at..at + tag_end];
        let body_start = at + tag_end + 1;
        let body_end = xml[body_start..]
            .find("</w:comment>")
            .map(|offset| body_start + offset)
            .unwrap_or(xml.len());
        no += 1;
        let author = attr(tag, "w:author").map(|name| unescape(&name));
        let text = paragraphs(&xml[body_start..body_end])
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ⏎ ");
        out.push(Block {
            label: format!("批注 {no}"),
            path: format!("cmt[{no}]"),
            kind: "批注".to_string(),
            depth: 0,
            text: match author {
                Some(author) if !author.is_empty() => format!("{author}：{text}"),
                _ => text,
            },
        });
        cursor = (body_end + 12).min(xml.len());
    }
    out
}

/// 正文按文档序遍历：遇到表格整块吐单元格，否则一段一块。
fn document_blocks(xml: &str) -> Vec<crate::structview::Block> {
    part_blocks(xml, "", "")
}

/// 一个部件的块。页眉页脚用前缀把路径与标签隔开，免得和正文的 `p[N]` 抢号。
fn part_blocks(xml: &str, path_prefix: &str, label_prefix: &str) -> Vec<crate::structview::Block> {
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
            out.extend(table_blocks(
                &xml[body_start..end],
                tbl_no,
                path_prefix,
                label_prefix,
            ));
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
            let body = if self_closing {
                ""
            } else {
                &xml[body_start..end]
            };
            let text = if self_closing {
                String::new()
            } else {
                paragraph_text(body).replace('\n', " ⏎ ")
            };
            // 标题按层级成块：深度直接用标题级别，结构视图里能按章折起来。
            let level = if self_closing {
                None
            } else {
                heading_level(body)
            };
            let (kind, depth) = match level {
                Some(level) => (format!("标题 {level}"), level),
                None => ("段落".to_string(), 0),
            };
            let label = match level {
                Some(level) => format!("{label_prefix}标题 {level} #{p_no}"),
                None => format!("{label_prefix}段落 {p_no}"),
            };
            out.push(Block {
                label,
                path: format!("{path_prefix}p[{p_no}]"),
                kind,
                depth,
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

/// 标题层级：`<w:pStyle w:val="Heading2"/>`（中文模板写 `标题 2`）或
/// `<w:outlineLvl w:val="1"/>`（0 起）。都没有就当正文段落。
fn heading_level(body: &str) -> Option<usize> {
    if let Some(style) = val_attr(body, "<w:pStyle") {
        let lower = style.to_ascii_lowercase();
        let rest = lower
            .strip_prefix("heading")
            .or_else(|| style.strip_prefix("标题"));
        if let Some(rest) = rest {
            let digits: String = rest.chars().filter(|c| c.is_ascii_digit()).collect();
            if let Ok(level) = digits.parse::<usize>() {
                if (1..=9).contains(&level) {
                    return Some(level);
                }
            }
        }
    }
    let level = val_attr(body, "<w:outlineLvl")?.parse::<usize>().ok()?;
    (level < 9).then_some(level + 1)
}

/// 片段里第一个 `<tag …>` 的 `w:val`。
fn val_attr(fragment: &str, tag: &str) -> Option<String> {
    let at = find_open(fragment, 0, tag)?;
    let end = fragment[at..].find('>')? + at;
    attr(&fragment[at..end], "w:val")
}

/// 表格：每行每列各一块，路径 `tbl[1].r[2].c[3]`，这样加行删列只影响那几格。
fn table_blocks(
    table: &str,
    tbl_no: usize,
    path_prefix: &str,
    label_prefix: &str,
) -> Vec<crate::structview::Block> {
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
                label: format!("{label_prefix}表 {tbl_no} 行 {row_no} 列 {cell_no}"),
                path: format!("{path_prefix}tbl[{tbl_no}].r[{row_no}].c[{cell_no}]"),
                kind: "单元格".to_string(),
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
        let text = paragraph_text(&xml[body_start..end]);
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

/// 段落正文。带修订痕迹时把插入 / 删除标出来（`⟦+…⟧` / `⟦-…⟧`），
/// 否则就是普通文字——两条路对没开修订的文档输出完全一样。
fn paragraph_text(body: &str) -> String {
    if !body.contains("<w:ins") && !body.contains("<w:del") {
        return runs(body).concat();
    }
    revision_runs(body).concat()
}

/// 修订版 `runs`：认 `<w:ins>` / `<w:del>` 的深浅，插入的文字加 `+`、删除的加 `-`。
/// 删除的文字在 `<w:delText>` 里，普通 `runs` 会当它不存在——那等于把「有人删了」显示成
/// 「什么都没发生」，比标出来更误导。
fn revision_runs(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut inserted = 0usize;
    let mut deleted = 0usize;
    while cursor < body.len() {
        let Some(offset) = body[cursor..].find('<') else {
            break;
        };
        let at = cursor + offset;
        let Some(close) = body[at..].find('>') else {
            break;
        };
        let tag_end = at + close;
        let tag = &body[at + 1..tag_end];
        let self_closing = tag.ends_with('/');
        let name = tag
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        let body_start = tag_end + 1;
        match name {
            "w:ins" => {
                if !self_closing {
                    inserted += 1;
                }
            }
            "/w:ins" => inserted = inserted.saturating_sub(1),
            "w:del" => {
                if !self_closing {
                    deleted += 1;
                }
            }
            "/w:del" => deleted = deleted.saturating_sub(1),
            "w:t" | "w:delText" => {
                if self_closing {
                    cursor = body_start;
                    continue;
                }
                let closing = format!("</{name}>");
                let (text, next) = match body[body_start..].find(&closing) {
                    Some(end) => (
                        &body[body_start..body_start + end],
                        body_start + end + closing.len(),
                    ),
                    None => (&body[body_start..], body.len()),
                };
                let mark = if name == "w:delText" || deleted > 0 {
                    "-"
                } else if inserted > 0 {
                    "+"
                } else {
                    ""
                };
                let text = unescape(text);
                out.push(if mark.is_empty() {
                    text
                } else {
                    format!("⟦{mark}{text}⟧")
                });
                cursor = next.min(body.len());
                continue;
            }
            "w:tab" => out.push("\t".to_string()),
            "w:br" => out.push("\n".to_string()),
            _ => {}
        }
        cursor = body_start;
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
    /// cells read `=FORMULA ⇒ cached value`; numbers are shown the way the
    /// cell's number format shows them.
    pub cells: Vec<(String, String)>,
    /// Merged ranges exactly as the worksheet writes them (`A1:B2`).
    pub merges: Vec<String>,
    /// Raw number behind each numeric cell, for the float-noise case
    /// (`0.30000000000000004` vs `0.3`): display may differ, the number is equal.
    pub numbers: BTreeMap<String, f64>,
    /// 单元格批注 `(地址, 文字)`，地址升序：批注是截图里能看见的东西，也算内容。
    pub comments: Vec<(String, String)>,
}

fn sheets(path: &Path) -> std::io::Result<Vec<Sheet>> {
    sheets_of(open_zip(path)?, false)
}

/// 比内容用的严格版：计划里的工作表只要有一张读不出来就报错，而不是跳过。
///
/// 跳过会把「一格都没读到」变成「两边没差异」—— 那是把「看不懂」谎报成
/// 「相同」，用户口径里最不能接受的一种错。界面侧的 `sheets` / `sheet_names`
/// 仍然宽容（少一张表也要能看别的），只有下结论的这条走严格版。
fn sheets_strict(path: &Path) -> std::io::Result<Vec<Sheet>> {
    sheets_of(open_zip(path)?, true)
}

fn open_zip_bytes(bytes: &[u8]) -> std::io::Result<ZipArchive<std::io::Cursor<Vec<u8>>>> {
    ZipArchive::new(std::io::Cursor::new(bytes.to_vec()))
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))
}

fn sheets_of<R: Read + Seek>(
    mut archive: ZipArchive<R>,
    strict: bool,
) -> std::io::Result<Vec<Sheet>> {
    let shared = shared_strings(&mut archive);
    let plan = sheet_plan(&mut archive);
    let styles = styles(&mut archive);
    if plan.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "工作簿里找不到工作表（workbook.xml / rels 读不动）",
        ));
    }

    let mut out = Vec::new();
    for (name, target) in plan {
        let Some(xml) = read_entry_opt(&mut archive, &target) else {
            if strict {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("工作表 {name} 读不出来：{target}"),
                ));
            }
            continue;
        };
        let (cells, numbers) = sheet_cells(&xml, &shared, &styles);
        let merges = sheet_merges(&xml);
        let comments = sheet_comments(&mut archive, &target);
        out.push(Sheet {
            name,
            cells,
            merges,
            numbers,
            comments,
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
    Ok(tables_of(sheets(path)?))
}

/// 同一套摊平，只是工作簿来自内存字节（未保存的逐格改动要能就地重新比较）。
pub fn sheet_tables_bytes(bytes: &[u8]) -> std::io::Result<Vec<(String, crate::table::Table)>> {
    Ok(tables_of(sheets_of(open_zip_bytes(bytes)?, false)?))
}

fn tables_of(sheets: Vec<Sheet>) -> Vec<(String, crate::table::Table)> {
    let mut out = Vec::new();
    for sheet in sheets {
        out.push((
            sheet.name.clone(),
            crate::table::from_cells(&sheet.cells, true),
        ));
        // 批注单独成一张表：网格里按「单元格 / 批注」两列看，差异和单元格一样报。
        if !sheet.comments.is_empty() {
            let mut rows = vec![vec!["单元格".to_string(), "批注".to_string()]];
            rows.extend(
                sheet
                    .comments
                    .iter()
                    .map(|(address, text)| vec![address.clone(), text.clone()]),
            );
            out.push((
                format!("{} 批注", sheet.name),
                crate::table::Table {
                    rows,
                    has_header: true,
                },
            ));
        }
    }
    out
}

/// 某张表的单元格批注：走 `worksheets/_rels/sheetN.xml.rels` 找 comments 部件，
/// 找不到（多数工作簿没有批注）就是空。
fn sheet_comments<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    sheet_target: &str,
) -> Vec<(String, String)> {
    let (dir, file) = match sheet_target.rsplit_once('/') {
        Some(pair) => pair,
        None => return Vec::new(),
    };
    let rels_name = format!("{dir}/_rels/{file}.rels");
    let Some(rels) = read_entry_opt(archive, &rels_name) else {
        return Vec::new();
    };
    let mut comments_part = None;
    let mut cursor = 0usize;
    while let Some(offset) = rels[cursor..].find("<Relationship") {
        let at = cursor + offset;
        let Some(tag_end) = rels[at..].find('>').map(|offset| at + offset) else {
            break;
        };
        let tag = &rels[at..tag_end];
        if attr(tag, "Type").is_some_and(|kind| kind.ends_with("/comments")) {
            if let Some(target) = attr(tag, "Target") {
                comments_part = Some(join_part(dir, &target));
            }
        }
        cursor = tag_end + 1;
    }
    let Some(part) = comments_part else {
        return Vec::new();
    };
    let Some(xml) = read_entry_opt(archive, &part) else {
        return Vec::new();
    };
    let authors: Vec<String> = {
        let mut names = Vec::new();
        let mut from = 0usize;
        while let Some(offset) = xml[from..].find("<author>") {
            let start = from + offset + 8;
            let Some(end) = xml[start..].find("</author>").map(|offset| start + offset) else {
                break;
            };
            names.push(unescape(&xml[start..end]));
            from = end + 9;
        }
        names
    };
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(offset) = xml[cursor..].find("<comment ") {
        let at = cursor + offset;
        let Some(tag_end) = xml[at..].find('>').map(|offset| at + offset) else {
            break;
        };
        let tag = &xml[at..tag_end];
        let body_start = tag_end + 1;
        let body_end = xml[body_start..]
            .find("</comment>")
            .map(|offset| body_start + offset)
            .unwrap_or(xml.len());
        let text = plain_texts(&xml[body_start..body_end]).concat();
        let author = attr(tag, "authorId")
            .and_then(|id| id.parse::<usize>().ok())
            .and_then(|id| authors.get(id).cloned())
            .unwrap_or_default();
        if let Some(address) = attr(tag, "ref") {
            out.push((
                address.trim().to_string(),
                if author.is_empty() || text.is_empty() {
                    text
                } else {
                    format!("{author}：{text}")
                },
            ));
        }
        cursor = (body_end + 10).min(xml.len());
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// 关系目标里的相对路径（`../comments1.xml`）按部件所在目录解析。
fn join_part(dir: &str, target: &str) -> String {
    let target = target.trim_start_matches('/');
    if !target.starts_with("..") {
        return format!("{dir}/{target}");
    }
    let mut parts: Vec<&str> = dir.split('/').collect();
    let mut rest = target;
    while let Some(tail) = rest.strip_prefix("../") {
        parts.pop();
        rest = tail;
    }
    parts.push(rest);
    parts.join("/")
}

fn shared_strings<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Vec<String> {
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
fn sheet_plan<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Vec<(String, String)> {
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

/// 单元格样式的数字格式：`cellXfs` 里每个 xf 的 `numFmtId`，加自定义 `numFmt` 表。
/// 只读 `xl/styles.xml`，不存在就当全 General。
#[derive(Debug, Default)]
struct Styles {
    xfs: Vec<u32>,
    codes: BTreeMap<u32, String>,
}

impl Styles {
    /// 某单元格（`s="索引"`）的格式代码；General 与内置号交给 `builtin_format`。
    fn code_of(&self, style_index: Option<usize>) -> Option<String> {
        let id = self.xfs.get(style_index?)?;
        if let Some(code) = self.codes.get(id) {
            return Some(code.clone());
        }
        builtin_format(*id).map(str::to_string)
    }
}

/// Excel 内置格式号里我们认的那些（其余当 General）。
fn builtin_format(id: u32) -> Option<&'static str> {
    match id {
        1 => Some("0"),
        2 => Some("0.00"),
        3 => Some("#,##0"),
        4 => Some("#,##0.00"),
        9 => Some("0%"),
        10 => Some("0.00%"),
        11 => Some("0.00E+00"),
        14 => Some("yyyy-mm-dd"),
        15 => Some("d-mmm-yy"),
        16 => Some("d-mmm"),
        17 => Some("mmm-yy"),
        18 => Some("h:mm AM/PM"),
        19 => Some("h:mm:ss AM/PM"),
        20 => Some("h:mm"),
        21 => Some("h:mm:ss"),
        22 => Some("yyyy-mm-dd h:mm"),
        45 => Some("mm:ss"),
        46 => Some("[h]:mm:ss"),
        47 => Some("mm:ss"),
        _ => None,
    }
}

fn styles<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Styles {
    let Some(xml) = read_entry_opt(archive, "xl/styles.xml") else {
        return Styles::default();
    };
    let mut codes = BTreeMap::new();
    let mut cursor = 0usize;
    while let Some(offset) = xml[cursor..].find("<numFmt") {
        let at = cursor + offset;
        let Some(tag_end) = xml[at..].find('>') else {
            break;
        };
        let tag = &xml[at..at + tag_end];
        if let (Some(id), Some(code)) = (attr(tag, "numFmtId"), attr(tag, "formatCode")) {
            if let Ok(id) = id.parse::<u32>() {
                codes.insert(id, unescape(&code));
            }
        }
        cursor = at + tag_end + 1;
    }
    let mut xfs = Vec::new();
    if let Some(start) = xml.find("<cellXfs") {
        if let Some(end) = xml[start..].find("</cellXfs>") {
            let region = &xml[start..start + end];
            let mut cursor = 0usize;
            while let Some(offset) = region[cursor..].find("<xf") {
                let at = cursor + offset;
                let after = region.as_bytes().get(at + 3).copied();
                if !matches!(after, Some(b' ') | Some(b'/') | Some(b'>')) {
                    cursor = at + 3;
                    continue;
                }
                let Some(tag_end) = region[at..].find('>') else {
                    break;
                };
                let tag = &region[at..at + tag_end];
                let id = attr(tag, "numFmtId")
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(0);
                xfs.push(id);
                cursor = at + tag_end + 1;
            }
        }
    }
    Styles { xfs, codes }
}

/// 逐个走 `<c …>`，把标签、内部 XML 和地址交给回调。
fn each_cell<'a>(xml: &'a str, mut visit: impl FnMut(&'a str, &'a str, &str)) {
    let mut cursor = 0usize;
    while let Some(offset) = xml[cursor..].find("<c ") {
        let at = cursor + offset;
        let Some(tag_end) = xml[at..].find('>') else {
            break;
        };
        let tag = &xml[at..at + tag_end];
        let self_closing = tag.ends_with('/');
        let body_start = at + tag_end + 1;
        let body_end = if self_closing {
            body_start
        } else {
            xml[body_start..]
                .find("</c>")
                .map(|offset| body_start + offset)
                .unwrap_or(xml.len())
        };
        cursor = if self_closing {
            body_start
        } else {
            (body_end + 4).min(xml.len())
        };
        let Some(address) = attr(tag, "r") else {
            continue;
        };
        visit(tag, &xml[body_start..body_end], &address);
    }
}

/// 共享公式的「主格」：`si` → (公式文本, 主格地址)。从格只有空的 `<f t="shared" si="N"/>`，
/// 公式本体在主格上，靠这里取回来再按本格地址平移。
fn shared_masters(xml: &str) -> BTreeMap<String, (String, String)> {
    let mut out = BTreeMap::new();
    each_cell(xml, |tag, body, address| {
        if attr(tag, "t").as_deref() == Some("shared") {
            return;
        }
        let Some(at) = find_open(body, 0, "<f") else {
            return;
        };
        let Some(end) = body[at..].find('>') else {
            return;
        };
        let ftag = &body[at..at + end];
        if attr(ftag, "t").as_deref() != Some("shared") || ftag.ends_with('/') {
            return;
        }
        let Some(si) = attr(ftag, "si") else {
            return;
        };
        if let Some(text) = formula_text(body) {
            out.insert(si, (text, address.to_string()));
        }
    });
    out
}

fn sheet_cells(
    xml: &str,
    shared: &[String],
    styles: &Styles,
) -> (Vec<(String, String)>, BTreeMap<String, f64>) {
    let masters = shared_masters(xml);
    let mut out: Vec<(String, String)> = Vec::new();
    let mut numbers: BTreeMap<String, f64> = BTreeMap::new();
    each_cell(xml, |tag, body, address| {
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
        // 数字格：先按样式里的数字格式显示，再记下原始数值供容差比较。
        let mut shown = None;
        if kind.is_empty() || kind == "n" {
            if let Ok(number) = value.trim().parse::<f64>() {
                numbers.insert(address.to_string(), number);
                shown = match styles
                    .code_of(attr(tag, "s").and_then(|index| index.parse::<usize>().ok()))
                {
                    Some(code) => format_number(&value, &code),
                    None => Some(general_display(&value)),
                };
            }
        }
        let shown = shown.unwrap_or_else(|| unescape(&value));

        // 从格没有自己的公式文本，用主格的公式按地址平移出来，显示「它其实是什么公式」。
        let formula = formula_text(body).or_else(|| {
            let at = find_open(body, 0, "<f")?;
            let end = body[at..].find('>')? + at;
            let ftag = &body[at..at + end];
            if attr(ftag, "t").as_deref() != Some("shared") || !ftag.ends_with('/') {
                return None;
            }
            let (master, master_address) = masters.get(&attr(ftag, "si")?)?;
            Some(shift_formula(master, master_address, address))
        });

        // A cell whose value and formula are both empty carries no
        // information worth a row.
        if value.is_empty() && formula.is_none() {
            return;
        }
        let display = match formula {
            Some(formula) if value.is_empty() => format!("={formula}"),
            Some(formula) => format!("={formula} ⇒ {shown}"),
            None => shown,
        };
        out.push((address.to_string(), display));
    });
    (out, numbers)
}

/// General 格式：按 15 位有效数字抹掉浮点尾差——Excel 就是这么显示的，
/// `0.1+0.2` 存下来的 `0.30000000000000004` 人眼看到的是 `0.3`。
/// 整数原样，超出 15 位整数或极小的数原样返回。
fn general_display(raw: &str) -> String {
    let Ok(value) = raw.trim().parse::<f64>() else {
        return unescape(raw);
    };
    if !value.is_finite() {
        return raw.to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let magnitude = value.abs().log10().floor() as i64 + 1;
    if !(-15..=15).contains(&magnitude) {
        return raw.to_string();
    }
    let decimals = (15 - magnitude).max(0) as usize;
    let text = format!("{value:.decimals$}");
    let text = match text.split_once('.') {
        Some((whole, fraction)) => {
            let fraction = fraction.trim_end_matches('0');
            if fraction.is_empty() {
                whole.to_string()
            } else {
                format!("{whole}.{fraction}")
            }
        }
        None => text,
    };
    if text == "-0" { "0".to_string() } else { text }
}

/// 按数字格式把原始值写成「人看到的样子」。
///
/// 认常见的几种：固定小数位、千分位、百分比、日期时间。认不出（科学计数、
/// 条件段、会计专用那些）返回 `None`，宁可显示原始数也不猜错。
fn format_number(raw: &str, code: &str) -> Option<String> {
    let code = code.trim();
    if code.is_empty() || code.eq_ignore_ascii_case("general") || code.eq_ignore_ascii_case("@") {
        return None;
    }
    let value = raw.trim().parse::<f64>().ok()?;
    let section = code.split(';').next().unwrap_or(code);
    let cleaned = strip_format_literals(section);
    if cleaned.contains("E+") || cleaned.contains("e+") {
        return None;
    }
    let percent = cleaned.contains('%');
    let has_date = cleaned.chars().any(|c| matches!(c, 'y' | 'Y' | 'd' | 'D'));
    let has_time = cleaned.chars().any(|c| matches!(c, 'h' | 'H' | 's' | 'S'));
    if has_date || (has_time && !cleaned.contains('#')) {
        return Some(format_serial(value, &cleaned));
    }
    let decimals = cleaned
        .split('.')
        .nth(1)
        .map(|frac| frac.chars().filter(|c| *c == '0' || *c == '#').count())
        .unwrap_or(0);
    let thousands = cleaned.split('.').next().unwrap_or("").contains(',');
    let scaled = if percent { value * 100.0 } else { value };
    let text = format!("{scaled:.decimals$}");
    let text = if thousands {
        group_thousands(&text)
    } else {
        text
    };
    Some(if percent { format!("{text}%") } else { text })
}

/// 去掉格式代码里的字面量（`"年"`）、方括号段（`[$-409]`、`[红]`）和下划线 / 星号对齐符。
fn strip_format_literals(code: &str) -> String {
    let mut out = String::new();
    let mut chars = code.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                for inner in chars.by_ref() {
                    if inner == '"' {
                        break;
                    }
                }
            }
            '[' => {
                for inner in chars.by_ref() {
                    if inner == ']' {
                        break;
                    }
                }
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '_' | '*' => {
                chars.next();
            }
            other => out.push(other),
        }
    }
    out
}

/// 为整数部分加千分位逗号（只处理 `-1234.56` 这种形状）。
fn group_thousands(text: &str) -> String {
    let (sign, rest) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text),
    };
    let (whole, fraction) = match rest.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (rest, None),
    };
    let mut grouped = String::new();
    for (index, ch) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    match fraction {
        Some(fraction) => format!("{sign}{grouped}.{fraction}"),
        None => format!("{sign}{grouped}"),
    }
}

/// 日期序列号（1900 制）按格式代码写成 `YYYY-MM-DD` / `HH:MM:SS` 这类文本。
fn format_serial(serial: f64, code: &str) -> String {
    let mut day = serial.floor() as i64;
    let mut second = ((serial - serial.floor()) * 86_400.0).round() as i64;
    if second >= 86_400 {
        second -= 86_400;
        day += 1;
    }
    if second < 0 {
        second += 86_400;
        day -= 1;
    }
    // 1900 制序列号换到 1970 制：25569 是 1970-01-01 的 Excel 序号。
    let (year, month, dom) = civil_from_days(day - 25_569);
    let (hour, minute, sec) = (second / 3600, (second % 3600) / 60, second % 60);
    let lower = code.to_ascii_lowercase();
    let has_date = lower.contains('y') || lower.contains('d');
    let has_time = lower.contains('h') || lower.contains('s');
    let date = format!("{year:04}-{month:02}-{dom:02}");
    let time = if lower.contains('s') {
        format!("{hour:02}:{minute:02}:{sec:02}")
    } else {
        format!("{hour:02}:{minute:02}")
    };
    match (has_date, has_time) {
        (true, true) => format!("{date} {time}"),
        (true, false) => date,
        _ => time,
    }
}

/// 自 1970-01-01 起的天数 → (年, 月, 日)，Howard Hinnant 的 civil_from_days。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dom = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, dom)
}

/// `A1` / `AB12` → (行, 列)，行列都从 1 起。
fn cell_ref(address: &str) -> Option<(i64, i64)> {
    let letters: String = address
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    let digits: String = address
        .chars()
        .skip_while(|c| c.is_ascii_alphabetic())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if letters.is_empty() || digits.is_empty() {
        return None;
    }
    Some((digits.parse().ok()?, column_of(&letters)))
}

fn column_of(letters: &str) -> i64 {
    let mut column = 0i64;
    for byte in letters.bytes() {
        column = column * 26 + i64::from(byte.to_ascii_uppercase() - b'A' + 1);
    }
    column
}

fn column_name(mut column: i64) -> String {
    let mut out = String::new();
    while column > 0 {
        let rest = (column - 1) % 26;
        out.insert(0, char::from(b'A' + rest as u8));
        column = (column - 1) / 26;
    }
    out
}

/// 共享公式平移：把 `from` 主格上的相对引用按 (行差, 列差) 挪到 `to`。
/// `$` 钉住的行列不动，字符串字面量与函数名（后面跟 `(`）不动。
fn shift_formula(formula: &str, from: &str, to: &str) -> String {
    let (Some((from_row, from_column)), Some((to_row, to_column))) = (cell_ref(from), cell_ref(to))
    else {
        return formula.to_string();
    };
    let (row_delta, column_delta) = (to_row - from_row, to_column - from_column);
    if row_delta == 0 && column_delta == 0 {
        return formula.to_string();
    }
    let bytes = formula.as_bytes();
    let mut out = String::new();
    let mut emitted = 0usize;
    let mut in_string = false;
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'"' {
            in_string = !in_string;
            index += 1;
            continue;
        }
        if in_string || (byte != b'$' && !byte.is_ascii_alphabetic()) {
            index += 1;
            continue;
        }
        let start = index;
        let mut cursor = index;
        let column_absolute = bytes[cursor] == b'$';
        if column_absolute {
            cursor += 1;
        }
        let letters_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_alphabetic() {
            cursor += 1;
        }
        let letters = cursor - letters_start;
        let mut row_absolute = false;
        let mut digits_start = cursor;
        let mut digits = 0usize;
        let mut candidate = (1..=3).contains(&letters);
        if candidate {
            row_absolute = cursor < bytes.len() && bytes[cursor] == b'$';
            if row_absolute {
                cursor += 1;
            }
            digits_start = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            digits = cursor - digits_start;
            candidate = (1..=7).contains(&digits);
        }
        if candidate {
            let previous = if start == 0 { 0u8 } else { bytes[start - 1] };
            let next = bytes.get(cursor).copied().unwrap_or(0);
            candidate = !(previous.is_ascii_alphanumeric()
                || previous == b'_'
                || previous == b'$'
                || previous == b'.')
                && !(next.is_ascii_alphanumeric() || next == b'_' || next == b'(' || next == b'$');
        }
        if candidate {
            let column = column_of(&formula[letters_start..letters_start + letters]);
            let row: i64 = formula[digits_start..digits_start + digits]
                .parse()
                .unwrap_or(0);
            let new_column = if column_absolute {
                column
            } else {
                column + column_delta
            };
            let new_row = if row_absolute { row } else { row + row_delta };
            if new_column >= 1 && new_row >= 1 {
                out.push_str(&formula[emitted..start]);
                if column_absolute {
                    out.push('$');
                }
                out.push_str(&column_name(new_column));
                if row_absolute {
                    out.push('$');
                }
                out.push_str(&new_row.to_string());
                emitted = cursor;
            }
            index = cursor;
            continue;
        }
        index = start + 1;
    }
    out.push_str(&formula[emitted..]);
    out
}

/// 两个数算不算同一个数：浮点尾差（`0.30000000000000004` vs `0.3`）不算差异。
fn close_enough(left: f64, right: f64) -> bool {
    if left == right {
        return true;
    }
    let scale = left.abs().max(right.abs()).max(1.0);
    (left - right).abs() <= 1e-9 * scale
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

// ---------------------------------------------------------------- xlsx 写回

/// 把 `source` 里那几格（`(工作表, "B4")`）的 XML 原样搬进 `target` 的同一位置，
/// 返回整份新的 target 字节。一处都不用改（或对面本来没有这一格）时返回 `None`。
///
/// 「使两侧相同」在 xlsx 上就是这个动作：`<c>` 整段照抄，公式、类型 `t`、样式下标 `s`
/// 跟着一起过来。按显示值反推单元格结构做不到这件事——把 `=SUM(B3:D3)` 写成它的缓存值
/// 就等于把公式删了，而 `0.00` 格式的 `3.14159` 也没法从 `3.14` 还原回去。
pub fn copy_cells(
    source: &Path,
    target: &Path,
    cells: &[(String, String)],
) -> std::io::Result<Option<Vec<u8>>> {
    let src = std::fs::read(source)?;
    let tgt = std::fs::read(target)?;
    copy_cells_bytes(&src, &tgt, cells)
}

/// `copy_cells` 的字节版：归档里的 xlsx 也能写回来（写盘与撤销交给上层事务）。
pub fn copy_cells_bytes(
    source: &[u8],
    target: &[u8],
    cells: &[(String, String)],
) -> std::io::Result<Option<Vec<u8>>> {
    if cells.is_empty() {
        return Ok(None);
    }
    let mut src = zip_of(source)?;
    let mut tgt = zip_of(target)?;
    let shared = shared_strings(&mut src);
    let style_count = styles(&mut tgt).xfs.len();
    let mut wanted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (sheet, address) in cells {
        wanted
            .entry(sheet.clone())
            .or_default()
            .push(address.clone());
    }
    let mut patches: BTreeMap<String, String> = BTreeMap::new();
    for (sheet, addresses) in &wanted {
        let (Some(src_entry), Some(tgt_entry)) =
            (sheet_entry(&mut src, sheet), sheet_entry(&mut tgt, sheet))
        else {
            continue;
        };
        let (Some(src_xml), Some(tgt_xml)) = (
            read_entry_opt(&mut src, &src_entry),
            read_entry_opt(&mut tgt, &tgt_entry),
        ) else {
            continue;
        };
        let mut xml = tgt_xml;
        let mut changed = false;
        for address in addresses {
            match cell_span(&src_xml, address) {
                Some((start, end)) => {
                    let cell = explicit_formula(&src_xml[start..end], &src_xml, address);
                    let cell = inline_shared_string(&cell, &shared);
                    let cell = fit_style(&cell, style_count);
                    if let Some(next) = put_cell(&xml, address, &cell) {
                        xml = next;
                        changed = true;
                    }
                }
                // 对面干脆没有这一格：把目标这一格删掉，才算「两侧相同」。
                None => {
                    if let Some(next) = drop_cell(&xml, address) {
                        xml = next;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            patches.insert(tgt_entry, xml);
        }
    }
    if patches.is_empty() {
        return Ok(None);
    }
    rebuild_zip(target, &patches).map(Some)
}

/// 共享公式的写法（`<f t="shared" ref="E2:E3" si="0">`、从格只有 `<f t="shared" si="0"/>`）
/// 只在同一个工作簿里成立：`si` 是全局编号，从格靠它找主格。照抄到另一个工作簿时那边的
/// 编号对不上，Excel 会说「文件已损坏，需要修复」。所以搬过去之前先换成显式公式：
/// 主格取它自己的 `<f>` 文本，从格按主格公式平移到本格地址。
fn explicit_formula(cell: &str, sheet_xml: &str, address: &str) -> String {
    let Some(at) = find_open(cell, 0, "<f") else {
        return cell.to_string();
    };
    let Some(tag_end) = cell[at..].find('>') else {
        return cell.to_string();
    };
    let ftag = &cell[at..at + tag_end];
    if attr(ftag, "t").as_deref() != Some("shared") {
        return cell.to_string();
    }
    let self_closing = ftag.ends_with('/');
    let body_end = if self_closing {
        at + tag_end + 1
    } else {
        match cell[at..].find("</f>") {
            Some(offset) => at + offset + 4,
            None => return cell.to_string(),
        }
    };
    let text = if self_closing {
        let Some(si) = attr(ftag, "si") else {
            return cell.to_string();
        };
        let Some((formula, master)) = shared_masters(sheet_xml).get(&si).cloned() else {
            return cell.to_string();
        };
        shift_formula(&formula, &master, address)
    } else {
        unescape(&cell[tag_end + 1..body_end - 4])
    };
    let mut out = String::with_capacity(cell.len() + text.len());
    out.push_str(&cell[..at]);
    out.push_str("<f>");
    out.push_str(&escape_xml(&text));
    out.push_str("</f>");
    out.push_str(&cell[body_end..]);
    out
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// 样式下标 `s` 指本工作簿 `styles.xml` 里 `cellXfs` 的第 N 项；对侧的下标在目标里
/// 可能根本不存在（Excel 打开会说文件有问题）。越界就丢掉 `s`：宁可显示成常规格式，
/// 也不让一个格式差异把整份工作簿弄坏。
fn fit_style(cell: &str, count: usize) -> String {
    let Some(tag_end) = cell.find('>') else {
        return cell.to_string();
    };
    let tag = &cell[..tag_end];
    let Some(index) = attr(tag, "s").and_then(|value| value.trim().parse::<usize>().ok()) else {
        return cell.to_string();
    };
    if index < count {
        return cell.to_string();
    }
    let stripped = tag.replacen(&format!(" s=\"{index}\""), "", 1);
    format!("{stripped}{}", &cell[tag_end..])
}

/// 共享字符串（`t="s"` 指 `sharedStrings.xml` 的第 N 条）只在同一个工作簿里成立：
/// 两边的字符串表排列不同，照抄索引会显示成别的字。搬过去时按原文内联（`t="inlineStr"`），
/// 内容一定对，代价只是不再复用共享表——一处差异换一次落盘，这点体积无所谓。
fn inline_shared_string(cell: &str, shared: &[String]) -> String {
    let Some(tag_end) = cell.find('>') else {
        return cell.to_string();
    };
    let tag = &cell[..tag_end];
    if attr(tag, "t").as_deref() != Some("s") {
        return cell.to_string();
    }
    let self_closing = tag.ends_with('/');
    let body_start = tag_end + 1;
    let body_end = if self_closing {
        body_start
    } else {
        cell[body_start..]
            .find("</c>")
            .map(|offset| body_start + offset)
            .unwrap_or(cell.len())
    };
    let Some(index) =
        raw_value(&cell[body_start..body_end]).and_then(|value| value.trim().parse::<usize>().ok())
    else {
        return cell.to_string();
    };
    let Some(text) = shared.get(index) else {
        return cell.to_string();
    };
    let head = tag.replacen(r#"t="s""#, r#"t="inlineStr""#, 1);
    let head = head.trim_end_matches('/').trim_end();
    let inline = format!(
        "<is><t xml:space=\"preserve\">{}</t></is>",
        escape_xml(text)
    );
    if self_closing {
        return format!("{head}>{inline}</c>");
    }
    let body = &cell[body_start..body_end];
    let rest = match (body.find("<v>"), body.find("</v>")) {
        (Some(open), Some(close)) if close > open => &body[close + 4..],
        _ => body,
    };
    format!("{head}>{inline}{rest}</c>")
}

fn zip_of(bytes: &[u8]) -> std::io::Result<ZipArchive<Cursor<&[u8]>>> {
    ZipArchive::new(Cursor::new(bytes))
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))
}

/// 工作表名 → 装它 XML 的 zip 条目；名字对不上（对面把表改名了）就退回第一张。
fn sheet_entry<R: Read + Seek>(archive: &mut ZipArchive<R>, sheet: &str) -> Option<String> {
    let plan = sheet_plan(archive);
    plan.iter()
        .find(|(name, _)| name.trim() == sheet.trim())
        .or_else(|| plan.first())
        .map(|(_, target)| target.clone())
}

/// `<c r="B4" …/>` 或 `<c r="B4" …>…</c>` 在 XML 里的字节区间。
fn cell_span(xml: &str, address: &str) -> Option<(usize, usize)> {
    let mut cursor = 0usize;
    while let Some(offset) = xml[cursor..].find("<c ") {
        let at = cursor + offset;
        let tag_end = xml[at..].find('>')? + at;
        let tag = &xml[at..tag_end];
        let self_closing = tag.ends_with('/');
        let end = if self_closing {
            tag_end + 1
        } else {
            xml[tag_end..]
                .find("</c>")
                .map(|offset| tag_end + offset + 4)
                .unwrap_or(xml.len())
        };
        if attr(tag, "r").as_deref() == Some(address) {
            return Some((at, end));
        }
        cursor = end;
    }
    None
}

/// 把 `cell` 放到 XML 的 `address` 处：有这一格就整段替换，没有就按列序插进那一行，
/// 行也没有就按行序新建一行。返回 `None` 表示原文里已经一模一样，不用动。
fn put_cell(xml: &str, address: &str, cell: &str) -> Option<String> {
    if let Some((start, end)) = cell_span(xml, address) {
        if xml[start..end] == *cell {
            return None;
        }
        let mut out = String::with_capacity(xml.len() + cell.len());
        out.push_str(&xml[..start]);
        out.push_str(cell);
        out.push_str(&xml[end..]);
        return Some(out);
    }
    let (row, column) = cell_ref(address)?;
    insert_into_row(xml, row, column, cell)
}

/// 删掉 `address` 那一格（对面本来就没有这一格时用）。返回 `None` 表示本来就没有。
fn drop_cell(xml: &str, address: &str) -> Option<String> {
    let (start, end) = cell_span(xml, address)?;
    let mut out = String::with_capacity(xml.len());
    out.push_str(&xml[..start]);
    out.push_str(&xml[end..]);
    Some(out)
}

fn insert_into_row(xml: &str, row: i64, column: i64, cell: &str) -> Option<String> {
    let want = row.to_string();
    let mut cursor = 0usize;
    while let Some(offset) = xml[cursor..].find("<row ") {
        let at = cursor + offset;
        let tag_end = xml[at..].find('>')? + at;
        let tag = &xml[at..tag_end];
        if attr(tag, "r").as_deref() != Some(want.as_str()) {
            cursor = tag_end + 1;
            continue;
        }
        if tag.ends_with('/') {
            // `<row r="3"/>`：展开成一个带格子的行。
            let open = xml[at..tag_end].trim_end_matches('/').trim_end();
            let expanded = format!("{open}>{cell}</row>");
            let mut out = String::with_capacity(xml.len() + expanded.len());
            out.push_str(&xml[..at]);
            out.push_str(&expanded);
            out.push_str(&xml[tag_end + 1..]);
            return Some(out);
        }
        let body_start = tag_end + 1;
        let body_end = xml[body_start..]
            .find("</row>")
            .map(|offset| body_start + offset)
            .unwrap_or(xml.len());
        let at_body = cell_position(&xml[body_start..body_end], column);
        let mut out = String::with_capacity(xml.len() + cell.len());
        out.push_str(&xml[..body_start + at_body]);
        out.push_str(cell);
        out.push_str(&xml[body_start + at_body..]);
        return Some(out);
    }
    // 整行都没有：按行号顺序建一行。
    let expanded = format!("<row r=\"{row}\">{cell}</row>");
    let at = row_position(xml, row);
    let mut out = String::with_capacity(xml.len() + expanded.len());
    out.push_str(&xml[..at]);
    out.push_str(&expanded);
    out.push_str(&xml[at..]);
    Some(out)
}

/// 行内插入点：第一格列号更大的就插在它前面，都不大就插到行尾（`</row>` 之前）。
fn cell_position(body: &str, column: i64) -> usize {
    let mut cursor = 0usize;
    while let Some(offset) = body[cursor..].find("<c ") {
        let at = cursor + offset;
        let Some(tag_end) = body[at..].find('>') else {
            return body.len();
        };
        let tag = &body[at..at + tag_end];
        if let Some((_, other)) = attr(tag, "r").as_deref().and_then(cell_ref) {
            if other > column {
                return at;
            }
        }
        let self_closing = tag.ends_with('/');
        let end = if self_closing {
            tag_end + 1
        } else {
            body[tag_end..]
                .find("</c>")
                .map(|offset| tag_end + offset + 4)
                .unwrap_or(body.len())
        };
        cursor = end;
    }
    body.len()
}

/// 新行的位置：按 `r` 升序找第一个更大的行，都没有就放到 `</sheetData>` 前。
fn row_position(xml: &str, row: i64) -> usize {
    let mut cursor = 0usize;
    while let Some(offset) = xml[cursor..].find("<row ") {
        let at = cursor + offset;
        let Some(tag_end) = xml[at..].find('>') else {
            break;
        };
        let tag = &xml[at..at + tag_end];
        let number = attr(tag, "r").and_then(|value| value.parse::<i64>().ok());
        if number.is_some_and(|value| value > row) {
            return at;
        }
        let self_closing = tag.ends_with('/');
        let end = if self_closing {
            tag_end + 1
        } else {
            xml[tag_end..]
                .find("</row>")
                .map(|offset| tag_end + offset + 6)
                .unwrap_or(xml.len())
        };
        cursor = end;
    }
    xml.find("</sheetData>").unwrap_or(xml.len())
}

/// 重打 zip：只换补丁里的条目，其余逐条原样搬（压缩方式与时间戳照旧，
/// 这样 Excel 不会因为「另一个工具重写过」而重置什么）。
fn rebuild_zip(target: &[u8], patches: &BTreeMap<String, String>) -> std::io::Result<Vec<u8>> {
    let mut archive = zip_of(target)?;
    let mut out = Cursor::new(Vec::with_capacity(target.len() + 4096));
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).map_err(zip_problem)?;
            let name = entry.name().to_string();
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(entry.compression())
                .last_modified_time(entry.last_modified().unwrap_or_default());
            if entry.is_dir() || name.ends_with('/') {
                writer
                    .add_directory(name.trim_end_matches('/'), options)
                    .map_err(zip_problem)?;
                continue;
            }
            writer
                .start_file(name.clone(), options)
                .map_err(zip_problem)?;
            match patches.get(&name) {
                Some(xml) => writer.write_all(xml.as_bytes())?,
                None => {
                    std::io::copy(&mut entry, &mut writer)?;
                }
            }
        }
        writer.finish().map_err(zip_problem)?;
    }
    Ok(out.into_inner())
}

fn zip_problem(err: zip::result::ZipError) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string())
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
    let left_sheets = sheets_strict(left)?;
    let right_sheets = sheets_strict(right)?;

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

        let left_numbers: BTreeMap<String, f64> = left_sheets
            .iter()
            .filter(|sheet| sheet.name == name)
            .flat_map(|sheet| {
                sheet
                    .numbers
                    .iter()
                    .map(|(address, value)| (address.clone(), *value))
            })
            .collect();
        let right_numbers: BTreeMap<String, f64> = right_sheets
            .iter()
            .filter(|sheet| sheet.name == name)
            .flat_map(|sheet| {
                sheet
                    .numbers
                    .iter()
                    .map(|(address, value)| (address.clone(), *value))
            })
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
            // 显示相同算同；显示不同但原始数值只差浮点尾数，也算同。
            // 带公式的格子不走数值容差——公式换了但缓存值恰好一样，那是真差异。
            let equal = match (&left_value, &right_value) {
                (Some(left), Some(right)) => {
                    left == right
                        || (!left.contains('⇒')
                            && !right.contains('⇒')
                            && match (left_numbers.get(&address), right_numbers.get(&address)) {
                                (Some(left), Some(right)) => close_enough(*left, *right),
                                _ => false,
                            })
                }
                _ => false,
            };
            let kind = match (&left_value, &right_value) {
                (Some(_), Some(_)) if equal => {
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
    fn xlsx_diff_errors_instead_of_claiming_no_difference() {
        // 一个连 workbook.xml 都没有的 zip：判不了就必须报错。
        // 早先这里是「读不出来的表就跳过」，结果两张都读不出来时
        // 「一格差异都没有」被当成「内容相同」——看不懂被谎报成相同。
        let dir = tempfile::TempDir::new().unwrap();
        let (a, b) = (dir.path().join("a.xlsx"), dir.path().join("b.xlsx"));
        for path in [&a, &b] {
            let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
            writer
                .start_file("xl/styles.xml", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"<styleSheet/>").unwrap();
            writer.finish().unwrap();
        }
        assert!(xlsx_diff(&a, &b).is_err());
    }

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

    /// 内存字节不是工作簿时只报错，不许 panic（网格重画会直接喂字节进来）。
    #[test]
    fn sheet_tables_bytes_rejects_garbage() {
        assert!(sheet_tables_bytes(b"not a zip at all").is_err());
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
        let (cells, numbers) = sheet_cells(xml, &shared, &Styles::default());
        assert_eq!(
            cells,
            vec![
                ("A1".to_string(), "alpha".to_string()),
                ("B1".to_string(), "42".to_string()),
                ("A2".to_string(), "inline".to_string()),
                ("B2".to_string(), "beta".to_string()),
            ]
        );
        assert_eq!(numbers.get("B1").copied(), Some(42.0));
        assert!(!numbers.contains_key("A1"));
    }

    #[test]
    fn number_formats_change_how_a_value_reads() {
        let styles = Styles {
            xfs: vec![0, 2, 10, 14, 4],
            codes: BTreeMap::from([(164, "0.0\"万\"".to_string())]),
        };
        let xml = r#"<worksheet><sheetData><row r="1"><c r="A1" s="1"><v>3.14159</v></c><c r="B1" s="2"><v>0.125</v></c><c r="C1" s="3"><v>44927</v></c><c r="D1" s="4"><v>1234.5</v></c><c r="E1" s="5"><v>2.34</v></c></row></sheetData></worksheet>"#;
        let mut styles = styles;
        styles.xfs.push(164);
        let (cells, numbers) = sheet_cells(xml, &[], &styles);
        let shown: Vec<&str> = cells.iter().map(|(_, value)| value.as_str()).collect();
        // 3.14；12.50%；2023-01-01；1,234.50；自定义代码里的字面量不进比较
        assert_eq!(
            shown,
            vec!["3.14", "12.50%", "2023-01-01", "1,234.50", "2.3"]
        );
        // 数字本身还在，浮点尾差靠它兜着。
        assert_eq!(numbers.get("C1").copied(), Some(44927.0));
    }

    #[test]
    fn shared_formula_followers_show_the_shifted_formula() {
        let xml = r#"<worksheet><sheetData><row r="1"><c r="A1"><f t="shared" ref="A1:A2" si="0">SUM(B1:C1)+$D$1</f><v>6</v></c></row><row r="2"><c r="A2"><f t="shared" si="0"/><v>8</v></c></row></sheetData></worksheet>"#;
        let (cells, _) = sheet_cells(xml, &[], &Styles::default());
        assert_eq!(cells[0].1, "=SUM(B1:C1)+$D$1 ⇒ 6");
        // 从格按本格地址平移：行 +1，钉住的行列不动
        assert_eq!(cells[1].1, "=SUM(B2:C2)+$D$1 ⇒ 8");
    }

    #[test]
    fn tracked_changes_show_what_was_inserted_and_deleted() {
        let xml = r#"<w:body><w:p><w:r><w:t>保留 </w:t></w:r><w:ins w:id="1"><w:r><w:t>新增</w:t></w:r></w:ins><w:del w:id="2"><w:r><w:delText>旧字</w:delText></w:r></w:del></w:p></w:body>"#;
        assert_eq!(paragraphs(xml), vec!["保留 ⟦+新增⟧⟦-旧字⟧"]);
    }

    #[test]
    fn headings_carry_their_level_and_footnotes_stay_separate() {
        let xml = r#"<w:body><w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>第一章</w:t></w:r></w:p><w:p><w:r><w:t>正文</w:t></w:r></w:p></w:body>"#;
        let blocks = part_blocks(xml, "", "");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].kind, "标题 2");
        assert_eq!(blocks[0].depth, 2);
        assert_eq!(blocks[0].path, "p[1]");
        assert_eq!(blocks[1].kind, "段落");
        assert_eq!(blocks[1].depth, 0);

        // 页眉走前缀，不会和正文的 p[1] 撞
        let header = part_blocks(xml, "hdr[1].", "页眉 1 ");
        assert_eq!(header[0].path, "hdr[1].p[1]");
        assert_eq!(header[0].label, "页眉 1 标题 2 #1");
    }
}
