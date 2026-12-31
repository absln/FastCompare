//! `.docx` and `.xlsx` are read as what a person typed, not as packed bytes.

use std::io::{Read, Write};
use std::path::Path;

use fc_core::office::{CellKind, copy_cells, docx_lines, is_docx, is_xlsx, xlsx_diff};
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
        body.push_str(&format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"));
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
            (
                "xl/workbook.xml",
                r#"<workbook><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/sharedStrings.xml", &shared_xml),
            ("xl/worksheets/sheet1.xml", &sheet),
        ],
    );
}

fn xlsx_sheet(path: &Path, sheet: &str) {
    write_zip(
        path,
        &[
            ("[Content_Types].xml", "<Types/>"),
            (
                "xl/workbook.xml",
                r#"<workbook><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            // 样式表只为「样式下标跨工作簿」这条测试存在：下标 0–4 都可引用。
            (
                "xl/styles.xml",
                r#"<styleSheet><cellXfs count="5"><xf numFmtId="0"/><xf numFmtId="2"/><xf numFmtId="14"/><xf numFmtId="4"/><xf numFmtId="9"/></cellXfs></styleSheet>"#,
            ),
            ("xl/worksheets/sheet1.xml", sheet),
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
fn docx_table_rows_keep_cell_text_and_order() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("table.docx");
    let body = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>前</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>名称</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>数量</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:p><w:r><w:t>苹果</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>3</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>后</w:t></w:r></w:p></w:body></w:document>"#;
    write_zip(
        &path,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", body),
        ],
    );
    assert_eq!(
        docx_lines(&path).unwrap(),
        vec!["前", "[表格] 名称 | 数量", "[表格] 苹果 | 3", "后"]
    );
}

#[test]
fn xlsx_formula_change_is_a_difference_even_with_the_same_cached_value() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    let left_sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>B1+C1</f><v>3</v></c></row></sheetData></worksheet>"#;
    let right_sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>B1*C1</f><v>3</v></c></row></sheetData></worksheet>"#;
    xlsx_sheet(&left, left_sheet);
    xlsx_sheet(&right, right_sheet);

    let diff = xlsx_diff(&left, &right).unwrap();
    assert_eq!(diff.different, 1);
    let cell = &diff.cells[0];
    assert_eq!(cell.addr, "Sheet1!A1");
    assert_eq!(cell.left.as_deref(), Some("=B1+C1 ⇒ 3"));
    assert_eq!(cell.right.as_deref(), Some("=B1*C1 ⇒ 3"));
}

#[test]
fn xlsx_merged_regions_are_compared() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    let plain = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#;
    let merged = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData><mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells></worksheet>"#;
    xlsx_sheet(&left, plain);
    xlsx_sheet(&right, merged);

    let diff = xlsx_diff(&left, &right).unwrap();
    assert_eq!(diff.different, 0, "the cell value itself did not change");
    assert_eq!(diff.merge_different, 1);
    assert_eq!(diff.merge_same, 0);
    assert!(diff
        .cells
        .iter()
        .any(|cell| cell.addr == "Sheet1!A1:B1（合并区域）" && cell.kind == CellKind::RightOnly));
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

/// xlsx 也能走「按主键配行 + 数值容差」这条表格通道（界面里点「表格对齐」走的就是它）。
#[test]
fn xlsx_rows_pair_by_key_with_tolerance() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("k-left.xlsx");
    let right = temp.path().join("k-right.xlsx");
    // 第 1 行是表头，第 2、3 行是数据；右侧把行顺序换了，金额差 0.004。
    // 用原始 sheet XML 写，这样金额能带小数（`xlsx()` 辅助函数只收整数）。
    let head = r#"<row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>2</v></c></row>"#;
    xlsx_sheet(
        &left,
        &format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{head}<row r="2"><c r="A2"><v>1</v></c><c r="B2"><v>10</v></c></row><row r="3"><c r="A3"><v>2</v></c><c r="B3"><v>20</v></c></row></sheetData></worksheet>"#
        ),
    );
    xlsx_sheet(
        &right,
        &format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{head}<row r="2"><c r="A2"><v>2</v></c><c r="B2"><v>20</v></c></row><row r="3"><c r="A3"><v>1</v></c><c r="B3"><v>10.004</v></c></row></sheetData></worksheet>"#
        ),
    );

    let mut sheets = fc_core::office::sheet_tables(&left).unwrap();
    assert_eq!(sheets[0].0, "Sheet1");
    let left_table = sheets.remove(0).1;
    let right_table = fc_core::office::sheet_tables(&right).unwrap().remove(0).1;
    assert_eq!(left_table.rows.len(), 3, "表头 + 两行数据");

    let exact = fc_core::table::compare(
        &left_table,
        &right_table,
        &fc_core::table::TableOptions {
            key: Some(0),
            tolerance: 0.0,
            has_header: true,
            ignore_case: false,
            map: Vec::new(),
            exact_text: false,
            hidden: Vec::new(),
            precision: None,
        },
    );
    assert_eq!(exact.same, 1, "键 2 那一行完全一样");
    assert_eq!(exact.different, 1, "10 与 10.004 在容差 0 下算不同");
    assert_eq!(exact.moved, 1, "右侧把第 2 行排到了第 1 行前面");

    let loose = fc_core::table::compare(
        &left_table,
        &right_table,
        &fc_core::table::TableOptions {
            key: Some(0),
            tolerance: 0.01,
            has_header: true,
            ignore_case: false,
            map: Vec::new(),
            exact_text: false,
            hidden: Vec::new(),
            precision: None,
        },
    );
    assert_eq!(loose.same, 2, "容差 0.01 下两行都算相同");
    assert_eq!(loose.different, 0);
    assert_eq!(loose.within_tolerance, 1, "只有金额那一格是靠容差过的");
}

/// 多工作表：名单按工作簿顺序给，`sheet_tables` 一张不漏（界面据此做「表 2/3」切换）。
#[test]
fn every_sheet_is_listed_and_readable() {
    let temp = tempfile::tempdir().unwrap();
    let book = temp.path().join("two-sheets.xlsx");
    let plain = |value: u32| {
        format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>{value}</v></c></row></sheetData></worksheet>"#
        )
    };
    write_zip(
        &book,
        &[
            ("[Content_Types].xml", "<Types/>"),
            (
                "xl/workbook.xml",
                r#"<workbook><sheets><sheet name="Orders" sheetId="1" r:id="rId1"/><sheet name="汇总" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Target="worksheets/sheet2.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/sheet1.xml", &plain(1)),
            ("xl/worksheets/sheet2.xml", &plain(2)),
        ],
    );

    let names = fc_core::office::sheet_names(&book).unwrap();
    assert_eq!(names, vec!["Orders", "汇总"], "按工作簿顺序，含中文表名");

    let sheets = fc_core::office::sheet_tables(&book).unwrap();
    assert_eq!(sheets.len(), 2);
    assert_eq!(sheets[1].0, "汇总");
    assert_eq!(sheets[1].1.rows[0][0], "2", "第二张表读的是自己的单元格");
}

/// `FMT-04`：段落一块、表格一格，路径 `p[N]` / `tbl[T].r[R].c[C]`。
#[test]
fn docx_blocks_split_paragraphs_and_cells() {
    let dir = std::env::temp_dir().join("fcmp-office-blocks");
    std::fs::create_dir_all(&dir).unwrap();
    let book = dir.join("blocks.docx");
    let body = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        "<w:p><w:r><w:t>标题</w:t></w:r></w:p>",
        "<w:tbl>",
        "<w:tr><w:tc><w:p><w:r><w:t>甲</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc></w:tr>",
        "<w:tr><w:tc><w:p><w:r><w:t>乙</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr>",
        "</w:tbl>",
        "<w:p><w:r><w:t>结尾</w:t></w:r></w:p>",
        "</w:body></w:document>"
    );
    write_zip(
        &book,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", body),
        ],
    );

    let blocks = fc_core::office::docx_blocks(&book).unwrap();
    let rows: Vec<(&str, &str, &str)> = blocks
        .iter()
        .map(|block| {
            (
                block.path.as_str(),
                block.kind.as_str(),
                block.text.as_str(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            ("p[1]", "段落", "标题"),
            ("tbl[1].r[1].c[1]", "单元格", "甲"),
            ("tbl[1].r[1].c[2]", "单元格", "1"),
            ("tbl[1].r[2].c[1]", "单元格", "乙"),
            ("tbl[1].r[2].c[2]", "单元格", "2"),
            ("p[2]", "段落", "结尾"),
        ]
    );
    assert_eq!(blocks[1].label, "表 1 行 1 列 1");

    // 结构视图只读：块没有原文区间。
    let sides = fc_core::structview::word_sides(Some(&book), Some(&book)).unwrap();
    assert_eq!(sides.kind, fc_core::structview::Kind::Word);
    let diff = fc_core::table::compare(&sides.left, &sides.right, &sides.opts);
    assert_eq!(diff.different, 0);
    assert!(
        fc_core::structview::patch_values(fc_core::structview::Kind::Word, "", &[], &[]).is_err()
    );
}

const NUMBER_STYLES: &str = r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><cellXfs count="5"><xf numFmtId="0"/><xf numFmtId="2"/><xf numFmtId="10"/><xf numFmtId="14"/><xf numFmtId="4"/></cellXfs></styleSheet>"#;

fn number_workbook(path: &Path, decimals: &str, date: &str, follower: &str) {
    let sheet = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="B1" s="1"><v>{decimals}</v></c><c r="C1" s="3"><v>{date}</v></c><c r="D1" s="4"><v>1234.5</v></c><c r="E1"><v>0.30000000000000004</v></c></row><row r="2"><c r="A2"><f t="shared" ref="A2:A3" si="0">SUM(B2:C2)</f><v>6</v></c></row><row r="3"><c r="A3"><f t="shared" si="0"/><v>{follower}</v></c></row></sheetData></worksheet>"#
    );
    write_zip(
        path,
        &[
            ("[Content_Types].xml", "<Types/>"),
            (
                "xl/workbook.xml",
                r#"<workbook><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/styles.xml", NUMBER_STYLES),
            ("xl/worksheets/sheet1.xml", &sheet),
        ],
    );
}

#[test]
fn xlsx_numbers_follow_their_format_and_shared_formulas_expand() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    // 3.14159 与 3.14158 在 `0.00` 下都显示 3.14；日期序列号 44927 / 44928 差一天。
    number_workbook(&left, "3.14159", "44927", "8");
    number_workbook(&right, "3.14158", "44928", "9");

    let diff = xlsx_diff(&left, &right).unwrap();
    let cell = |addr: &str| {
        diff.cells
            .iter()
            .find(|cell| cell.addr == addr)
            .unwrap_or_else(|| panic!("没有 {addr} 这一行"))
    };
    // 数字格式让两位小数相同的数不再算差异
    assert_eq!(cell("Sheet1!B1").kind, CellKind::Same);
    // 日期按 yyyy-mm-dd 显示，序列号差一天就是真差异
    assert_eq!(cell("Sheet1!C1").left.as_deref(), Some("2023-01-01"));
    assert_eq!(cell("Sheet1!C1").right.as_deref(), Some("2023-01-02"));
    assert_eq!(cell("Sheet1!C1").kind, CellKind::Different);
    // General 按 15 位有效数字抹掉浮点尾差
    assert_eq!(cell("Sheet1!E1").left.as_deref(), Some("0.3"));
    assert_eq!(cell("Sheet1!E1").kind, CellKind::Same);
    // 从格没有公式文本，按主格平移出来显示
    assert_eq!(cell("Sheet1!A3").left.as_deref(), Some("=SUM(B3:C3) ⇒ 8"));
    assert_eq!(cell("Sheet1!A3").right.as_deref(), Some("=SUM(B3:C3) ⇒ 9"));
    assert_eq!(diff.different, 2);
}

#[test]
fn docx_headers_footers_comments_and_tracked_changes_are_compared() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.docx");
    let right = temp.path().join("right.docx");
    let body = |text: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>季度</w:t></w:r></w:p><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>"#
        )
    };
    write_zip(
        &left,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", &body("12%")),
            (
                "word/header1.xml",
                r#"<w:hdr><w:p><w:r><w:t>内部资料</w:t></w:r></w:p></w:hdr>"#,
            ),
            (
                "word/footer1.xml",
                r#"<w:ftr><w:p><w:r><w:t>第 1 页</w:t></w:r></w:p></w:ftr>"#,
            ),
            (
                "word/comments.xml",
                r#"<w:comments><w:comment w:id="0" w:author="李四"><w:p><w:r><w:t>要核</w:t></w:r></w:p></w:comment></w:comments>"#,
            ),
        ],
    );
    let revised = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>季度</w:t></w:r></w:p><w:p><w:r><w:t></w:t></w:r><w:ins w:id="1"><w:r><w:t>15%</w:t></w:r></w:ins><w:del w:id="2"><w:r><w:delText>12%</w:delText></w:r></w:del></w:p></w:body></w:document>"#;
    write_zip(
        &right,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", revised),
            (
                "word/header1.xml",
                r#"<w:hdr><w:p><w:r><w:t>内部资料（勿外传）</w:t></w:r></w:p></w:hdr>"#,
            ),
            (
                "word/footer1.xml",
                r#"<w:ftr><w:p><w:r><w:t>第 1 页</w:t></w:r></w:p></w:ftr>"#,
            ),
            (
                "word/comments.xml",
                r#"<w:comments><w:comment w:id="0" w:author="李四"><w:p><w:r><w:t>要核</w:t></w:r></w:p></w:comment><w:comment w:id="1" w:author="王五"><w:p><w:r><w:t>已改</w:t></w:r></w:p></w:comment></w:comments>"#,
            ),
        ],
    );

    let lines = docx_lines(&left).unwrap();
    // 正文在前，页眉 / 页脚 / 批注按部件顺序跟在后面
    assert_eq!(lines[0], "季度");
    assert!(lines.contains(&"[页眉 1]".to_string()));
    assert!(lines.contains(&"内部资料".to_string()));
    assert!(lines.contains(&"[页脚 1]".to_string()));
    assert!(lines.contains(&"[批注 1] 李四：要核".to_string()));

    let blocks = fc_core::office::docx_blocks(&right).unwrap();
    let path = |want: &str| blocks.iter().find(|block| block.path == want).cloned();
    assert_eq!(path("hdr[1].p[1]").unwrap().kind, "段落");
    assert_eq!(path("p[1]").unwrap().kind, "标题 1");
    assert_eq!(path("p[2]").unwrap().text, "⟦+15%⟧⟦-12%⟧");
    assert_eq!(path("ftr[1].p[1]").unwrap().text, "第 1 页");
    assert_eq!(path("cmt[2]").unwrap().text, "王五：已改");
}

#[test]
fn docx_footnotes_and_endnotes_count_as_content() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.docx");
    let right = temp.path().join("right.docx");
    let book = |path: &Path, note: &str| {
        docx(path, &["正文"]);
        // docx() 会整包重写，这里再补上脚注 / 尾注部件。
        let file = std::fs::File::open(path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut entries: Vec<(String, String)> = Vec::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            entries.push((entry.name().to_string(), text));
        }
        drop(archive);
        entries.push((
            "word/footnotes.xml".to_string(),
            format!(
                r#"<w:footnotes><w:footnote w:id="1"><w:p><w:r><w:t>{note}</w:t></w:r></w:p></w:footnote></w:footnotes>"#
            ),
        ));
        entries.push((
            "word/endnotes.xml".to_string(),
            r#"<w:endnotes><w:endnote w:id="1"><w:p><w:r><w:t>资料来源</w:t></w:r></w:p></w:endnote></w:endnotes>"#
                .to_string(),
        ));
        let borrowed: Vec<(&str, &str)> = entries
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        write_zip(path, &borrowed);
    };
    book(&left, "注：口径含税");
    book(&right, "注：口径不含税");

    let lines = docx_lines(&left).unwrap();
    assert!(lines.contains(&"[脚注 1]".to_string()));
    assert!(lines.contains(&"注：口径含税".to_string()));
    assert!(lines.contains(&"[尾注 1]".to_string()));
    assert!(lines.contains(&"资料来源".to_string()));
    assert_ne!(docx_lines(&left).unwrap(), docx_lines(&right).unwrap());

    let blocks = fc_core::office::docx_blocks(&left).unwrap();
    let path = |want: &str| blocks.iter().find(|block| block.path == want).cloned();
    assert_eq!(path("fn[1].p[1]").unwrap().text, "注：口径含税");
    assert_eq!(path("en[1].p[1]").unwrap().text, "资料来源");
}

#[test]
fn xlsx_cell_comments_are_compared_as_their_own_table() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    let book = |path: &Path, note: &str| {
        xlsx(path, &["合计"], &[("A1", 0)]);
        let file = std::fs::File::open(path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut entries: Vec<(String, String)> = Vec::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            entries.push((entry.name().to_string(), text));
        }
        drop(archive);
        entries.push((
            "xl/worksheets/_rels/sheet1.xml.rels".to_string(),
            r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="../comments1.xml"/></Relationships>"#
                .to_string(),
        ));
        entries.push((
            "xl/comments1.xml".to_string(),
            format!(
                r#"<comments><authors><author>李四</author></authors><commentList><comment ref="A2" authorId="0"><text><r><t>{note}</t></r></text></comment></commentList></comments>"#
            ),
        ));
        let borrowed: Vec<(&str, &str)> = entries
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        write_zip(path, &borrowed);
    };
    book(&left, "核对过");
    book(&right, "待核对");

    let tables = fc_core::office::sheet_tables(&left).unwrap();
    let note_table = tables
        .iter()
        .find(|(name, _)| name == "Sheet1 批注")
        .map(|(_, table)| table)
        .expect("批注表");
    assert_eq!(note_table.rows[0], vec!["单元格", "批注"]);
    assert_eq!(note_table.rows[1], vec!["A2", "李四：核对过"]);

    let right_tables = fc_core::office::sheet_tables(&right).unwrap();
    let right_notes = right_tables
        .iter()
        .find(|(name, _)| name == "Sheet1 批注")
        .map(|(_, table)| table)
        .expect("右侧批注表");
    assert_eq!(right_notes.rows[1], vec!["A2", "李四：待核对"]);
    let diff = fc_core::table::compare(
        note_table,
        right_notes,
        &fc_core::table::TableOptions::default(),
    );
    assert!(diff.different > 0, "批注改字要算差异");
}

/// 读 zip 里某个条目的原文（断言「搬过来的是一整段 `<c>`」用）。
fn zip_entry(path: &Path, name: &str) -> String {
    let file = std::fs::File::open(path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut entry = archive.by_name(name).unwrap();
    let mut text = String::new();
    entry.read_to_string(&mut text).unwrap();
    text
}

fn sheet_xml(rows: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData></worksheet>"#
    )
}

#[test]
fn copy_cells_brings_the_formula_and_its_style_across() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    let book = |path: &Path, cached: &str| {
        xlsx_sheet(
            path,
            &sheet_xml(&format!(
                r#"<row r="1"><c r="A1" t="inlineStr"><is><t>合计</t></is></c></row><row r="2"><c r="B2" s="2"><f>SUM(B9:C9)</f><v>{cached}</v></c><c r="C2"><v>9</v></c></row>"#
            )),
        );
    };
    book(&left, "8");
    book(&right, "3");

    let cells = [("Sheet1".to_string(), "B2".to_string())];
    let bytes = copy_cells(&left, &right, &cells).unwrap().unwrap();
    std::fs::write(&right, &bytes).unwrap();

    // 写回去的是整段 `<c>`：公式、缓存值、样式下标都在，不是「把 8 当文本塞进格子」。
    let raw = zip_entry(&right, "xl/worksheets/sheet1.xml");
    assert!(
        raw.contains(r#"<c r="B2" s="2"><f>SUM(B9:C9)</f><v>8</v></c>"#),
        "{raw}"
    );
    // 同一张表读出来，这一行和左边一样了。
    let right_table = &fc_core::office::sheet_tables(&right).unwrap()[0].1;
    let left_table = &fc_core::office::sheet_tables(&left).unwrap()[0].1;
    assert_eq!(right_table.rows, left_table.rows);
    // 再搬一次：已经一样，返回 None，不产生无意义的写盘。
    assert!(copy_cells(&left, &right, &cells).unwrap().is_none());
}

#[test]
fn copy_cells_inserts_missing_cells_in_column_and_row_order() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    xlsx_sheet(
        &left,
        &sheet_xml(
            r#"<row r="3"><c r="B3"><v>7</v></c></row><row r="5"><c r="A5"><v>42</v></c></row>"#,
        ),
    );
    xlsx_sheet(
        &right,
        &sheet_xml(r#"<row r="3"><c r="C3"><v>99</v></c></row>"#),
    );

    let cells = [
        ("Sheet1".to_string(), "B3".to_string()),
        ("Sheet1".to_string(), "A5".to_string()),
    ];
    let bytes = copy_cells(&left, &right, &cells).unwrap().unwrap();
    std::fs::write(&right, &bytes).unwrap();
    let raw = zip_entry(&right, "xl/worksheets/sheet1.xml");
    // 行内按列序放在 C3 前面
    assert!(
        raw.contains(r#"<row r="3"><c r="B3"><v>7</v></c><c r="C3"><v>99</v></c></row>"#),
        "{raw}"
    );
    // 整行都没有时按行号顺序补一行
    assert!(
        raw.contains(r#"<row r="5"><c r="A5"><v>42</v></c></row>"#),
        "{raw}"
    );
}

#[test]
fn copy_cells_inlines_a_shared_string_so_the_text_survives() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    // 两边共享字符串表的排列故意不同：同一个索引指着不同的字。
    let book = |path: &Path, shared: &[&str]| {
        let sst = format!(
            r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">{}</sst>"#,
            shared
                .iter()
                .map(|text| format!("<si><t>{text}</t></si>"))
                .collect::<String>()
        );
        let sheet = sheet_xml(r#"<row r="2"><c r="A2" t="s"><v>1</v></c></row>"#);
        write_zip(
            path,
            &[
                ("[Content_Types].xml", "<Types/>"),
                (
                    "xl/workbook.xml",
                    r#"<workbook><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
                ),
                ("xl/sharedStrings.xml", &sst),
                ("xl/worksheets/sheet1.xml", &sheet),
            ],
        );
    };
    book(&left, &["合计", "甲"]);
    book(&right, &["乙", "丙", "合计"]);

    let cells = [("Sheet1".to_string(), "A2".to_string())];
    let bytes = copy_cells(&left, &right, &cells).unwrap().unwrap();
    std::fs::write(&right, &bytes).unwrap();
    let raw = zip_entry(&right, "xl/worksheets/sheet1.xml");
    // 不能照抄 `t="s"><v>1</v>`（那在右表里是「丙」），要把文字内联过来。
    assert!(
        raw.contains(r#"<c r="A2" t="inlineStr"><is><t xml:space="preserve">甲</t></is></c>"#),
        "{raw}"
    );
    let table = &fc_core::office::sheet_tables(&right).unwrap()[0].1;
    assert_eq!(table.rows[1][0], "甲");
}

#[test]
fn copy_cells_drops_a_style_index_the_target_does_not_have() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    let book = |path: &Path, styles_xml: &str, cell: &str| {
        let sheet = sheet_xml(&format!("<row r=\"2\">{cell}</row>"));
        write_zip(
            path,
            &[
                ("[Content_Types].xml", "<Types/>"),
                (
                    "xl/workbook.xml",
                    r#"<workbook><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
                ),
                ("xl/styles.xml", styles_xml),
                ("xl/worksheets/sheet1.xml", &sheet),
            ],
        );
    };
    // 左表有 5 个 cellXfs（下标 0–4），右表只有 1 个。
    book(
        &left,
        r#"<styleSheet><cellXfs count="5"><xf numFmtId="0"/><xf numFmtId="2"/><xf numFmtId="14"/><xf numFmtId="4"/><xf numFmtId="9"/></cellXfs></styleSheet>"#,
        r#"<c r="A2" s="4"><v>0.45</v></c>"#,
    );
    book(
        &right,
        r#"<styleSheet><cellXfs count="1"><xf numFmtId="0"/></cellXfs></styleSheet>"#,
        r#"<c r="A2"><v>1</v></c>"#,
    );

    let cells = [("Sheet1".to_string(), "A2".to_string())];
    let bytes = copy_cells(&left, &right, &cells).unwrap().unwrap();
    std::fs::write(&right, &bytes).unwrap();
    let raw = zip_entry(&right, "xl/worksheets/sheet1.xml");
    // 右表没有第 4 号样式：下标留着 Excel 会报文件有问题，所以丢掉。
    assert!(raw.contains(r#"<c r="A2"><v>0.45</v></c>"#), "{raw}");
}

#[test]
fn copy_cells_turns_a_shared_follower_into_an_explicit_formula() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    // 左：E2 是共享公式主格，E3 只有 `<f t="shared" si="0"/>` 这个从格标记。
    xlsx_sheet(
        &left,
        &sheet_xml(
            r#"<row r="2"><c r="B2"><v>1</v></c><c r="D2"><v>3</v></c><c r="E2"><f t="shared" ref="E2:E3" si="0">SUM(B2:D2)</f><v>4</v></c></row><row r="3"><c r="B3"><v>2</v></c><c r="D3"><v>5</v></c><c r="E3"><f t="shared" si="0"/><v>7</v></c></row>"#,
        ),
    );
    xlsx_sheet(
        &right,
        &sheet_xml(r#"<row r="3"><c r="E3"><v>9</v></c></row>"#),
    );

    let cells = [("Sheet1".to_string(), "E3".to_string())];
    let bytes = copy_cells(&left, &right, &cells).unwrap().unwrap();
    std::fs::write(&right, &bytes).unwrap();
    let raw = zip_entry(&right, "xl/worksheets/sheet1.xml");
    // 跨工作簿照抄 `si` 编号会让 Excel 报「文件需修复」：换成按本格地址平移过的显式公式。
    assert!(raw.contains("<f>SUM(B3:D3)</f>"), "{raw}");
    assert!(!raw.contains("t=\"shared\""), "{raw}");
    // 单元格本身也读得出来了（公式 + 缓存值）。
    let table = &fc_core::office::sheet_tables(&right).unwrap()[0].1;
    assert!(
        table
            .rows
            .iter()
            .flatten()
            .any(|cell| cell == "=SUM(B3:D3) ⇒ 7")
    );
}

#[test]
fn copy_cells_clears_a_cell_the_other_side_does_not_have() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left.xlsx");
    let right = temp.path().join("right.xlsx");
    xlsx_sheet(
        &left,
        &sheet_xml(r#"<row r="2"><c r="A2"><v>1</v></c></row>"#),
    );
    xlsx_sheet(
        &right,
        &sheet_xml(r#"<row r="2"><c r="A2"><v>1</v></c><c r="B2"><v>5</v></c></row>"#),
    );

    let cells = [("Sheet1".to_string(), "B2".to_string())];
    let bytes = copy_cells(&left, &right, &cells).unwrap().unwrap();
    std::fs::write(&right, &bytes).unwrap();
    let raw = zip_entry(&right, "xl/worksheets/sheet1.xml");
    assert!(!raw.contains(r#"r="B2""#), "{raw}");
    assert!(raw.contains(r#"<c r="A2"><v>1</v></c>"#), "{raw}");
}

/// 命令行的目录比较也走「智能」这一把尺子：同一个正文、包里多带一份不同的
/// 元数据（相当于两次保存），`compare_dirs` 不该把它报成差异。
#[test]
fn smart_dir_compare_reads_docx_by_text() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    let body =
        r#"<w:document><w:body><w:p><w:r><w:t>正文没动</w:t></w:r></w:p></w:body></w:document>"#;
    for (side, author) in [(&left, "alice"), (&right, "bob")] {
        let core =
            format!("<cp:coreProperties><dc:creator>{author}</dc:creator></cp:coreProperties>");
        write_zip(
            &side.join("memo.docx"),
            &[
                ("[Content_Types].xml", "<Types/>"),
                ("word/document.xml", body),
                ("docProps/core.xml", &core),
            ],
        );
    }

    let smart = fc_core::compare_dirs(&left, &right, &fc_core::DirOptions::smart()).unwrap();
    assert!(
        smart
            .entries
            .iter()
            .filter(|entry| !entry.is_dir)
            .all(|entry| entry.status == fc_core::dirdiff::Status::Same),
        "智能档应把这两份 docx 判成相同：{:?}",
        smart.entries
    );

    let bytes = fc_core::compare_dirs(&left, &right, &fc_core::DirOptions::plain()).unwrap();
    assert!(
        bytes
            .entries
            .iter()
            .filter(|entry| !entry.is_dir)
            .any(|entry| entry.status == fc_core::dirdiff::Status::Different),
        "逐字节档当然还是不同（这正是「疑似差异」）"
    );
}
