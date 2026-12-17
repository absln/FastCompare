//! 行内编辑的缓冲区，以及「整份字节 → 改过的整份字节」这两步纯计算。
//!
//! 编辑只改内存里的「这一行应该是什么」；落到磁盘统一交给 `apply::commit`
//! （备份、撤销、只读与外部改动拦截都在那里），这里不碰文件。

use std::collections::BTreeMap;
use std::path::Path;

use fc_core::TextFile;

/// 两侧待保存的行；键是 1 起算的行号。
#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub left: BTreeMap<usize, String>,
    pub right: BTreeMap<usize, String>,
}

impl Overrides {
    pub fn of(&self, side: crate::Side) -> &BTreeMap<usize, String> {
        match side {
            crate::Side::Left => &self.left,
            crate::Side::Right => &self.right,
        }
    }

    pub fn of_mut(&mut self, side: crate::Side) -> &mut BTreeMap<usize, String> {
        match side {
            crate::Side::Left => &mut self.left,
            crate::Side::Right => &mut self.right,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.left.is_empty() && self.right.is_empty()
    }

    pub fn len(&self) -> usize {
        self.left.len() + self.right.len()
    }

    pub fn clear(&mut self) {
        self.left.clear();
        self.right.clear();
    }
}

/// 把修改应用到读出来的行上，返回合并后的行。
pub fn apply(mut lines: Vec<String>, changes: &BTreeMap<usize, String>) -> Vec<String> {
    for (no, text) in changes {
        if let Some(slot) = no.checked_sub(1).and_then(|ix| lines.get_mut(ix)) {
            *slot = text.clone();
        }
    }
    lines
}

/// 换行风格：有 CRLF 就跟着 CRLF，否则 LF。
fn eol_of(bytes: &[u8]) -> &'static str {
    if bytes.windows(2).any(|pair| pair == b"\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// 内存版保存：不给路径，只把改动套进原始字节，返回整份新字节和改了几行。
/// 直接写磁盘的文件与归档里的成员都走它，再由 `apply::commit` 或归档作业落盘。
pub fn patched_bytes(
    bytes: &[u8],
    changes: &BTreeMap<usize, String>,
) -> Result<(Vec<u8>, usize), String> {
    if changes.is_empty() {
        return Ok((bytes.to_vec(), 0));
    }
    let mut lines = lines_from_bytes(bytes, Path::new("member"))?;
    let mut replaced = 0;
    for (no, text) in changes {
        if let Some(slot) = no.checked_sub(1).and_then(|ix| lines.get_mut(ix)) {
            if slot != text {
                replaced += 1;
            }
            *slot = text.clone();
        }
    }
    if replaced == 0 {
        return Ok((bytes.to_vec(), 0));
    }
    Ok((join_bytes(bytes, &lines), replaced))
}

/// 内存版差异段写回：把 `start..end` 换成 `new_lines`，返回整份新字节。
pub fn spliced_bytes(
    bytes: &[u8],
    start: usize,
    end: usize,
    new_lines: &[String],
) -> Result<(Vec<u8>, usize), String> {
    let mut lines = lines_from_bytes(bytes, Path::new("member"))?;
    let start = start.min(lines.len());
    let end = end.clamp(start, lines.len());
    let removed = end - start;
    let unchanged =
        removed == new_lines.len() && lines[start..end].iter().zip(new_lines).all(|(a, b)| a == b);
    if unchanged {
        return Ok((bytes.to_vec(), 0));
    }
    lines.splice(start..end, new_lines.iter().cloned());
    Ok((join_bytes(bytes, &lines), new_lines.len().max(removed)))
}

/// 一份字节解成文本行（按原编码与换行风格），给「整行搬过去」这类改写取原文用。
pub fn lines_of(bytes: &[u8]) -> Result<Vec<String>, String> {
    lines_from_bytes(bytes, Path::new("member"))
}

/// 文本表格（CSV / TSV）改一格：第 `row` 条文表行（`parse_text` 口径，含表头）
/// 第 `col` 格换成 `value`，返回整份新字节和改了几行。
///
/// 只动那一行的原文，不动别的行：引号只在必要时补，分隔符沿用原文的。
pub fn cell_bytes(
    bytes: &[u8],
    row: usize,
    col: usize,
    value: &str,
) -> Result<(Vec<u8>, usize), String> {
    let lines = lines_from_bytes(bytes, Path::new("member"))?;
    let text = lines.join("\n");
    let Some(raw) = fc_core::table::raw_line_of_row(&text, row) else {
        return Err(format!("原文里找不到第 {} 行", row + 1));
    };
    let delimiter = fc_core::table::delimiter_of(&text);
    let old = lines.get(raw).cloned().unwrap_or_default();
    let new_line = fc_core::table::set_cell_in_line(&old, delimiter, col, value);
    if new_line == old {
        return Ok((bytes.to_vec(), 0));
    }
    let mut changes = BTreeMap::new();
    changes.insert(raw + 1, new_line);
    patched_bytes(bytes, &changes)
}

/// 字节解码成行（按原编码与换行风格）。
fn lines_from_bytes(bytes: &[u8], name: &Path) -> Result<Vec<String>, String> {
    let file = TextFile::from_bytes(name.to_path_buf(), bytes.to_vec())
        .map_err(|err| format!("不是文本文件：{err}"))?;
    Ok((0..file.line_count())
        .map(|ix| file.line(ix).to_string())
        .collect())
}

/// 行按原换行风格拼回字节；末尾原来有换行就保留。
fn join_bytes(bytes: &[u8], lines: &[String]) -> Vec<u8> {
    let eol = eol_of(bytes);
    let trailing = bytes.last() == Some(&b'\n');
    let mut out = lines.join(eol);
    if trailing && !lines.is_empty() {
        out.push_str(eol);
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_final_newline_is_kept_missing() {
        // 末尾没有换行的文件，改一行之后也不能凭空长出一个换行。
        let mut changes = BTreeMap::new();
        changes.insert(2usize, "TWO".to_string());
        let (bytes, count) = patched_bytes(b"one\ntwo\nthree", &changes).unwrap();
        assert_eq!(count, 1);
        assert_eq!(bytes, b"one\nTWO\nthree");
    }

    #[test]
    fn apply_replaces_by_one_based_line_number() {
        let lines = vec!["a".to_string(), "b".to_string()];
        let mut changes = BTreeMap::new();
        changes.insert(2usize, "B".to_string());
        assert_eq!(
            apply(lines, &changes),
            vec!["a".to_string(), "B".to_string()]
        );
    }

    #[test]
    fn patched_bytes_keep_the_lf_style_and_trailing_newline() {
        let mut changes = BTreeMap::new();
        changes.insert(2usize, "TWO".to_string());
        let (bytes, count) = patched_bytes(b"one\ntwo\nthree\n", &changes).unwrap();
        assert_eq!(count, 1);
        assert_eq!(bytes, b"one\nTWO\nthree\n");
    }

    #[test]
    fn crlf_files_stay_crlf() {
        let mut changes = BTreeMap::new();
        changes.insert(1usize, "A".to_string());
        let (bytes, count) = patched_bytes(b"a\r\nb\r\n", &changes).unwrap();
        assert_eq!(count, 1);
        assert_eq!(bytes, b"A\r\nb\r\n");
    }

    #[test]
    fn patched_bytes_report_zero_when_nothing_changed() {
        let mut changes = BTreeMap::new();
        changes.insert(1usize, "one".to_string());
        assert_eq!(patched_bytes(b"one\ntwo\n", &changes).unwrap().1, 0);
    }

    #[test]
    fn spliced_bytes_replace_a_range_and_change_the_line_count() {
        let new_lines = vec!["two".to_string(), "extra".to_string()];
        let (bytes, changed) = spliced_bytes(b"one\ntwo\nthree\n", 1, 2, &new_lines).unwrap();
        assert!(changed > 0);
        assert_eq!(bytes, b"one\ntwo\nextra\nthree\n");
    }

    #[test]
    fn a_csv_cell_is_rewritten_on_its_own_line() {
        // 只动那一行那一格：别的行、别的格子、行尾换行都照旧。
        let text = "名称,金额,备注\r\n苹果,12,ok\r\n梨,3,\r\n";
        let (bytes, changed) = cell_bytes(text.as_bytes(), 1, 1, "13").unwrap();
        assert_eq!(changed, 1);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "名称,金额,备注\r\n苹果,13,ok\r\n梨,3,\r\n"
        );
        // 值里有分隔符就补引号。
        let (bytes, _) = cell_bytes(text.as_bytes(), 2, 2, "a,b").unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "名称,金额,备注\r\n苹果,12,ok\r\n梨,3,\"a,b\"\r\n"
        );
        // 同一个值再写一遍：报告 0 行，字节不动。
        let (_, changed) = cell_bytes(text.as_bytes(), 1, 0, "苹果").unwrap();
        assert_eq!(changed, 0);
    }

    #[test]
    fn spliced_bytes_that_change_nothing_report_zero() {
        let same = vec!["two".to_string()];
        assert_eq!(
            spliced_bytes(b"one\ntwo\nthree\n", 1, 2, &same).unwrap().1,
            0
        );
    }
}
