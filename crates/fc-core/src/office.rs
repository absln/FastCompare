//! OOXML readers: `.docx` gives us paragraphs, `.xlsx` gives us cells.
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

use std::collections::BTreeMap;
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

/// True when the extension says this is a Word document we can read.
pub fn is_docx(path: &Path) -> bool {
    ext_eq(path, "docx")
}

/// True when the extension says this is a workbook we can read.
pub fn is_xlsx(path: &Path) -> bool {
    ext_eq(path, "xlsx")
}

fn ext_eq(path: &Path, want: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(want))
        .unwrap_or(false)
}

// ---------------------------------------------------------------- docx

/// One line per Word paragraph; a soft line break (`<w:br/>`) starts a new line
/// too, because that is how it reads on screen.
pub fn docx_lines(path: &Path) -> std::io::Result<Vec<String>> {
    let mut archive = open_zip(path)?;
    let xml = read_entry(&mut archive, "word/document.xml")?;
    Ok(paragraphs(&xml))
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
    /// `(address like A1, display value)`, address order preserved.
    pub cells: Vec<(String, String)>,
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
        out.push(Sheet { name, cells });
    }
    Ok(out)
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

        // A cell whose value is empty carries no information worth a row.
        if value.is_empty() {
            continue;
        }
        out.push((reference, unescape(&value)));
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
pub struct SheetDiff {
    pub cells: Vec<CellDelta>,
    pub sheets: Vec<String>,
    pub same: usize,
    pub different: usize,
    pub left_only: usize,
    pub right_only: usize,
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
        sheets: order.clone(),
        same: 0,
        different: 0,
        left_only: 0,
        right_only: 0,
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
        if report.truncated {
            break;
        }
    }

    Ok(report)
}

/// Sort key that keeps A1, A2, …, B1 in reading order.
fn cell_order(address: &str) -> (u32, u32) {
    let letters: String = address.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let digits: String = address.chars().skip_while(|c| c.is_ascii_alphabetic()).filter(|c| c.is_ascii_digit()).collect();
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
                u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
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
