//! `.docx` and `.xlsx` are read as what a person typed, not as packed bytes.

use std::io::Write;
use std::path::Path;

use fc_core::office::{CellKind, docx_lines, is_docx, is_xlsx, xlsx_diff};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn write_zip(path: &Path, entries: &[(&str, &str)]) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, body) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(body.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
}

fn docx(path: &Path, paragraphs: &[&str]) {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
    );
    for text in paragraphs {
        body.push_str(&format!(
            "<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"
        ));
    }
    body.push_str("</w:body></w:document>");

    write_zip(
        path,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", &body),
        ],
    );
}

fn xlsx(path: &Path, shared: &[&str], rows: &[(&str, u32)]) {
    let shared_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="{}">{}</sst>"#,
        shared.len(),
        shared
            .iter()
            .map(|text| format!("<si><t>{text}</t></si>"))
            .collect::<String>()
    );

    let mut sheet = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
    );
    for (address, value) in rows {
        let column: String = address.chars().filter(char::is_ascii_alphabetic).collect();
        let row: String = address.chars().filter(char::is_ascii_digit).collect();
        sheet.push_str(&format!(
            r#"<row r="{row}"><c r="{column}{row}"><v>{value}</v></c></row>"#
        ));
    }
    sheet.push_str("</sheetData></worksheet>");

    write_zip(
        path,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("xl/workbook.xml", r#"<workbook><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/sharedStrings.xml", &shared_xml),
            ("xl/worksheets/sheet1.xml", &sheet),
        ],
    );
}

#[test]
fn docx_paragraphs_become_lines() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("notes.docx");
    docx(&path, &["标题", "第一段 &amp; 带转义", "第三段"]);

    assert!(is_docx(&path));
    let lines = docx_lines(&path).unwrap();
    assert_eq!(lines, vec!["标题", "第一段 & 带转义", "第三段"]);
}

#[test]
fn docx_ignores_paragraph_properties() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("styled.docx");
    let body = r#"<w:document><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Only text</w:t></w:r></w:p></w:body></w:document>"#;
    write_zip(
        &path,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", body),
        ],
    );
    assert_eq!(docx_lines(&path).unwrap(), vec!["Only text"]);
}

#[test]
fn xlsx_cells_align_across_workbooks() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");

    // 1 and 0 are identical on both sides; A3 only exists on the left and B2
    // only on the right.
    xlsx(&left, &[], &[("A1", 1), ("A2", 0), ("A3", 99)]);
    xlsx(&right, &[], &[("A1", 1), ("A2", 0), ("B2", 7)]);

    assert!(is_xlsx(&left));
    let diff = xlsx_diff(&left, &right).unwrap();
    assert_eq!(diff.sheets, vec!["Sheet1"]);
    assert_eq!(diff.same, 2, "A1 and A2 are unchanged");
    assert_eq!(diff.different, 0);
    assert_eq!(diff.left_only, 1);
    assert_eq!(diff.right_only, 1);

    let changed: Vec<&str> = diff
        .cells
        .iter()
        .filter(|cell| cell.kind != CellKind::Same)
        .map(|cell| cell.addr.as_str())
        .collect();
    // Row 2 before row 3, the way a sheet is read.
    assert_eq!(changed, vec!["Sheet1!B2", "Sheet1!A3"]);
}

#[test]
fn xlsx_edited_cell_is_reported_as_different() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("a.xlsx");
    let right = temp.path().join("b.xlsx");
    xlsx(&left, &[], &[("B2", 42), ("C3", 7)]);
    xlsx(&right, &[], &[("B2", 43), ("C3", 7)]);

    let diff = xlsx_diff(&left, &right).unwrap();
    assert_eq!(diff.same, 1);
    assert_eq!(diff.different, 1);
    let edited = diff
        .cells
        .iter()
        .find(|cell| cell.kind == CellKind::Different)
        .unwrap();
    assert_eq!(edited.addr, "Sheet1!B2");
    assert_eq!(edited.left.as_deref(), Some("42"));
    assert_eq!(edited.right.as_deref(), Some("43"));
}
