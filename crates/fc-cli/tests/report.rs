//! `--report csv|html` 的输出形态：只要格式和关键行对得上，就说明渲染层接住了引擎结果。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fcmp-report-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn text_pair(dir: &Path) -> (PathBuf, PathBuf) {
    let left = dir.join("left.txt");
    let right = dir.join("right.txt");
    fs::write(&left, "a\nb\nc\nd\n").unwrap();
    fs::write(&right, "a\nB\nc\nd\n").unwrap();
    (left, right)
}

fn run(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_FastCompareCli"))
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected dirty exit code 1, stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn max_diffs_stops_after_the_first_block_and_says_so() {
    let dir = tmpdir("max-diffs");
    let (left, right) = text_pair(&dir);
    // 三处独立差异（b / d / f 各换一句，中间隔着相同的行），早停到 1 处就收手。
    fs::write(&left, "a\nb\nc\nd\ne\nf\n").unwrap();
    fs::write(&right, "a\nB\nc\nD\ne\nF\n").unwrap();
    let text = run(&[
        "--max-diffs",
        "1",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);

    assert!(text.contains("-b"), "第一处差异照常打出来：{text}");
    assert!(!text.contains("\n-d\n"), "第二处以后不再打印：{text}");
    assert!(
        text.contains("stopped early at --max-diffs"),
        "报告要标注早停过：{text}"
    );
    assert!(
        text.contains("3 changed block"),
        "总数照旧是整份文件的：{text}"
    );
}

#[test]
fn dir_max_diffs_stops_counting_and_flags_the_report() {
    let dir = tmpdir("dir-max-diffs");
    let left = dir.join("left");
    let right = dir.join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        fs::write(left.join(name), "one\n").unwrap();
        fs::write(right.join(name), "two\n").unwrap();
    }
    let text = run(&[
        "--dir",
        "--max-diffs",
        "1",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);
    assert!(
        text.contains("stopped early at --max-diffs"),
        "目录报告要标注早停：{text}"
    );
}

#[test]
fn csv_report_lists_changed_lines_only() {
    let dir = tmpdir("txt-csv");
    let (left, right) = text_pair(&dir);
    let text = run(&[
        "--report",
        "csv",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);

    assert!(text.starts_with("side,line,kind,text\n"));
    assert!(text.contains("left,2,change,\"b\""));
    assert!(text.contains("right,2,change,\"B\""));
    assert!(!text.contains("left,1,"), "unchanged lines must not appear");
}

#[test]
fn csv_report_marks_minor_rows_as_minor() {
    let dir = tmpdir("txt-csv-minor");
    let left = dir.join("left.txt");
    let right = dir.join("right.txt");
    fs::write(&left, "let x = 1;\n").unwrap();
    fs::write(&right, "let x = 1;   \n").unwrap();
    let text = run(&[
        "--whitespace",
        "trailing",
        "--report",
        "csv",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);
    assert!(text.contains("left,1,minor,"), "{text}");
    assert!(
        !text.contains(",change,"),
        "只差行尾空格不该当成实改动：{text}"
    );
}

#[test]
fn html_report_is_standalone_and_marks_diff_rows() {
    let dir = tmpdir("txt-html");
    let (left, right) = text_pair(&dir);
    let text = run(&[
        "--report",
        "html",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);

    assert!(text.starts_with("<!doctype html>"));
    assert!(text.contains("<table>"));
    assert!(text.contains("class=\"diff\""));
    assert!(text.contains("@@ -2,1 +2,1 @@"));
    assert!(text.trim_end().ends_with("</html>"));
}

#[test]
fn html_report_escapes_markup() {
    let dir = tmpdir("escape");
    let left = dir.join("l.html");
    let right = dir.join("r.html");
    fs::write(&left, "<b>&</b>\n").unwrap();
    fs::write(&right, "<i>&</i>\n").unwrap();
    let text = run(&[
        "--report",
        "html",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);

    assert!(text.contains("&lt;b&gt;&amp;&lt;/b&gt;"));
    assert!(!text.contains("<b>&</b>"));
}

fn table_pair(dir: &Path) -> (PathBuf, PathBuf) {
    let left = dir.join("left.csv");
    let right = dir.join("right.csv");
    fs::write(&left, "id,name,amount\n1,A,10.00\n2,B,20.00\n3,C,30.00\n").unwrap();
    // 行顺序不同 + 数值差在容差内 + 一行改名 + 右侧多一行。
    fs::write(
        &right,
        "id,name,amount\n3,C,30.004\n1,A,10.001\n2,BB,25.00\n4,D,40.00\n",
    )
    .unwrap();
    (left, right)
}

#[test]
fn table_report_pairs_rows_by_key() {
    let dir = tmpdir("table-text");
    let (left, right) = table_pair(&dir);
    let text = run(&[
        "--table",
        "--key",
        "1",
        "--tolerance",
        "0.01",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);

    // 三行按主键对上（顺序不同也能对），两格在容差内，一行改名，右侧多一行。
    assert!(
        text.contains("相同 2 / 不同 1 / 只有左侧 0 / 只有右侧 1"),
        "{text}"
    );
    assert!(
        text.contains("其中 1 行顺序不同") || text.contains("顺序不同"),
        "{text}"
    );
    assert!(text.contains("左第 3 行 ↔ 右第 4 行 [2]"), "{text}");
    assert!(text.contains("列「name」: B → BB"), "{text}");
    assert!(text.contains("容差内"), "{text}");
    assert!(text.contains("左侧没有主键「4」这一行"), "{text}");
    // 内容完全一致的两张表：退出码 0，且明确说一致。
    let out = Command::new(env!("CARGO_BIN_EXE_FastCompareCli"))
        .args(["--table", left.to_str().unwrap(), left.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("表格内容一致"));
}

#[test]
fn table_json_report_keeps_keys_and_tolerance() {
    let dir = tmpdir("table-json");
    let (left, right) = table_pair(&dir);
    let text = run(&[
        "--table",
        "--key",
        "1",
        "--tolerance",
        "0.01",
        "--report",
        "json",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["key"], 1, "对外用 1 起的列号，跟 Excel 的列号一致");
    assert_eq!(value["tolerance"], 0.01);
    let sheet = &value["sheets"][0];
    assert_eq!(sheet["different"], 1);
    assert_eq!(sheet["right_only"], 1);
    assert_eq!(sheet["within_tolerance"], 2);
    let rows = sheet["rows"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["key"] == "2"), "{text}");
    assert!(
        rows.iter()
            .any(|row| row["cells"][0]["column"] == "name" && row["cells"][0]["right"] == "BB")
    );
}

#[test]
fn dir_csv_reports_side_and_status() {
    let dir = tmpdir("dir");
    let left = dir.join("left");
    let right = dir.join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("same.txt"), "x").unwrap();
    fs::write(right.join("same.txt"), "x").unwrap();
    fs::write(right.join("only-right.txt"), "y").unwrap();

    let text = run(&[
        "--dir",
        "--report",
        "csv",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);
    assert!(text.starts_with("rel,status,depth,is_dir\n"));
    assert!(text.contains("\"same.txt\",same,"));
    assert!(text.contains("\"only-right.txt\",right_only,"));
}

#[test]
fn dir_html_links_each_diff_file_to_its_snippet() {
    let dir = tmpdir("dir-html");
    let left = dir.join("left");
    let right = dir.join("right");
    for root in [&left, &right] {
        fs::create_dir_all(root.join("sub")).unwrap();
    }
    fs::write(left.join("same.txt"), "x\n").unwrap();
    fs::write(right.join("same.txt"), "x\n").unwrap();
    fs::write(left.join("top.txt"), "one\n").unwrap();
    fs::write(right.join("top.txt"), "two\n").unwrap();
    fs::write(left.join("sub").join("deep.txt"), "alpha\n").unwrap();
    fs::write(right.join("sub").join("deep.txt"), "beta\n").unwrap();

    let text = run(&[
        "--dir",
        "--report",
        "html",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);

    // 目录行链到锚点，锚点在表格后面确实存在，且那一段是这个文件的差异。
    assert!(text.contains("<a href=\"#f2\">"), "{text}");
    assert!(text.contains("<h2 id=\"f3\">top.txt</h2>"), "{text}");
    assert!(text.contains("<h2 id=\"f2\">sub/deep.txt</h2>"), "{text}");
    assert!(text.contains(">one</td>"));
    assert!(text.contains(">beta</td>"));
    // 相同的文件不生成锚点，也不占一节。
    assert!(!text.contains("same.txt</h2>"));
    assert_eq!(text.matches("<h2 id=").count(), 2, "{text}");
}

#[test]
fn a_missing_final_newline_is_reported_and_exits_dirty() {
    let dir = tmpdir("tail");
    let left = dir.join("with.txt");
    let right = dir.join("without.txt");
    fs::write(&left, "a\nb\nc\n").unwrap();
    fs::write(&right, "a\nb\nc").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_FastCompareCli"))
        .args([left.to_str().unwrap(), right.to_str().unwrap()])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    // 行内没有任何改动，但文件不完全相同：两者必须说清楚，退出码也不能是 0。
    assert!(
        stdout.contains("differ only in the final newline"),
        "{stdout}"
    );
    assert!(stdout.contains("末尾换行：左 有 / 右 无"), "{stdout}");
    assert_eq!(out.status.code(), Some(1));
}
#[test]
fn text_summary_mentions_minor_lines() {
    let dir = tmpdir("txt-minor");
    let left = dir.join("left.txt");
    let right = dir.join("right.txt");
    fs::write(&left, "let x = 1;\n").unwrap();
    fs::write(&right, "let x = 1;   \n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_FastCompareCli"))
        .args([
            "--whitespace",
            "trailing",
            left.to_str().unwrap(),
            right.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    // BUG-04：旧文案是「0 insertion(s), 0 deletion(s), 0 changed block(s)」却 exit 1。
    assert!(
        stdout.contains("differ only in whitespace / letter case (1 minor line(s))"),
        "{stdout}"
    );
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn table_csv_and_html_reports_are_not_silently_downgraded() {
    let dir = tmpdir("table-formats");
    let (left, right) = table_pair(&dir);
    let csv = run(&[
        "--table",
        "--key",
        "1",
        "--tolerance",
        "0.01",
        "--report",
        "csv",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);
    assert!(
        csv.starts_with("sheet,kind,key,left_row,right_row,column,left,right,cell_kind\n"),
        "{csv}"
    );
    assert!(csv.contains("\"name\",\"B\",\"BB\",different"), "{csv}");

    let html = run(&[
        "--table",
        "--key",
        "1",
        "--tolerance",
        "0.01",
        "--report",
        "html",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);
    assert!(html.starts_with("<!doctype html>"), "{html}");
    assert!(html.contains("列「name」：B → BB"), "{html}");
    assert!(html.trim_end().ends_with("</html>"), "{html}");
}

/// `UX-10`：`--preview-adopt` 只列会改哪几处、多少行，绝不写盘。
#[test]
fn preview_adopt_lists_places_without_writing() {
    let dir = tmpdir("preview-adopt");
    let left = dir.join("left.csv");
    let right = dir.join("right.csv");
    fs::write(&left, "苹果,10\n橘子,30\n葡萄,50\n").unwrap();
    fs::write(&right, "苹果,11\n橘子,33\n葡萄,50\n香蕉,70\n").unwrap();
    let before = fs::read(&right).unwrap();

    let text = run(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--preview-adopt",
        "left",
    ]);
    assert!(text.contains("只读预览"), "{text}");
    assert!(text.contains("目标第 1–2 行"), "{text}");
    assert!(text.contains("删掉目标第 4 行"), "{text}");
    assert!(text.contains("共 2 处"), "{text}");
    assert!(!text.contains("+++"), "预览不该顺带打一份完整 diff：{text}");
    assert_eq!(fs::read(&right).unwrap(), before, "预览不能改文件");

    let other = run(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--preview-adopt",
        "right",
    ]);
    assert!(other.contains("若全部采用右侧"), "{other}");
    assert!(other.contains("在目标第 4 行前插入"), "{other}");
    assert_eq!(fs::read(&right).unwrap(), before);
}

#[test]
fn struct_json_pairs_array_items_by_id_and_locates_paths() {
    let dir = tmpdir("struct-json");
    let left = dir.join("L.json");
    let right = dir.join("R.json");
    fs::write(
        &left,
        r#"{"items":[{"id":"a","n":1},{"id":"b","n":2}],"tag":"x"}"#,
    )
    .unwrap();
    fs::write(
        &right,
        r#"{"items":[{"id":"x","n":0},{"id":"a","n":1},{"id":"b","n":3}],"tag":"x"}"#,
    )
    .unwrap();
    let text = run(&[
        "--struct",
        "--json",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);
    // 元素按 id 认：b 的 n 变了才红，插进去的 x 只算「仅右」。
    assert!(text.contains("\".items[id=b].n\""), "{text}");
    assert!(text.contains("\"right-only\""), "{text}");
    assert!(
        !text.contains("\".items[2].n\""),
        "不该退回按下标配对：{text}"
    );
}

#[test]
fn struct_html_ignores_class_order_and_style_spacing() {
    let dir = tmpdir("struct-html");
    let left = dir.join("L.html");
    let right = dir.join("R.html");
    fs::write(
        &left,
        r#"<div class="a b" style="color: red; "><p>x</p></div>"#,
    )
    .unwrap();
    fs::write(
        &right,
        r#"<div class="b a" style="color:red"><p>x</p></div>"#,
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_FastCompareCli"))
        .args(["--struct", left.to_str().unwrap(), right.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "class 顺序与样式空格不该算差异：{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn dir_report_treats_bom_and_crlf_pairs_as_the_same_content() {
    let dir = tmpdir("dir-text-equiv");
    let left = dir.join("L");
    let right = dir.join("R");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("crlf.txt"), "a\r\nb\r\n").unwrap();
    fs::write(right.join("crlf.txt"), "a\nb\n").unwrap();
    fs::write(left.join("bom.txt"), "hello\n").unwrap();
    fs::write(right.join("bom.txt"), "\u{feff}hello\n").unwrap();
    // 只差末尾换行：文本视图也不认作相同，这里仍然算差异。
    fs::write(left.join("eof.txt"), "hello").unwrap();
    fs::write(right.join("eof.txt"), "hello\n").unwrap();

    let text = run(&["--dir", left.to_str().unwrap(), right.to_str().unwrap()]);
    assert!(text.contains("= crlf.txt"), "{text}");
    assert!(text.contains("= bom.txt"), "{text}");
    assert!(text.contains("~ eof.txt"), "{text}");
    assert!(text.contains("2 same, 1 different"), "{text}");
}
