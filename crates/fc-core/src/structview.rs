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

/// 结构化视图的比较设置：主键 = 路径列（下标 1），有表头，不认容差。
pub fn options() -> TableOptions {
    TableOptions {
        key: Some(1),
        tolerance: 0.0,
        has_header: true,
        ignore_case: false,
        map: Vec::new(),
    }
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

/// 单个 JSON 文档摊平成行。语法错就返回人能读懂的位置说明。
pub fn json_rows(bytes: &[u8]) -> Result<JsonSide, String> {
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
                    value: inner,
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
            let key = self.string_literal()?;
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
    fn a_json_object_becomes_one_row_per_place() {
        let side = json_rows(br#"{"name":"apple","price":3,"tags":["a","b"],"ok":true}"#).unwrap();
        let paths: Vec<&str> = side.rows.iter().map(|row| row.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["", ".name", ".price", ".tags", ".tags[0]", ".tags[1]", ".ok"]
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
}
