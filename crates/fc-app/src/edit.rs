//! 行内编辑的缓冲区，以及「整份字节 → 改过的整份字节」这两步纯计算。
//!
//! 编辑只改内存里的「这一行应该是什么」；落到磁盘统一交给 `apply::commit`
//! （备份、撤销、只读与外部改动拦截都在那里），这里不碰文件。

use std::collections::BTreeMap;
use std::path::Path;

use fc_core::TextFile;

use crate::i18n::trf;

/// 一整段的整段替换（同步差异、插行、删行）：把 `at..until` 换成 `lines`。
///
/// 行号是**当时的视图行号**（0 基、右开）。同一侧的若干次替换按记录顺序回放就能
/// 复现当时看到的内容，所以「同步 → 再同步」可以一层层叠在内存里。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Splice {
    pub at: usize,
    pub until: usize,
    pub lines: Vec<String>,
}

/// 两侧待保存的改动；键是 1 起算的行号。
///
/// 两种改法可以并存：先按行号换单行（`left` / `right`，行号对着磁盘原文件），
/// 再按顺序回放整段替换（`*_splices`）。一旦某一侧有了整段替换，之后这一侧的
/// 单行改动都记成一行的整段替换，行号才不会错位。
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Overrides {
    pub left: BTreeMap<usize, String>,
    pub right: BTreeMap<usize, String>,
    pub left_splices: Vec<Splice>,
    pub right_splices: Vec<Splice>,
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

    pub fn splices(&self, side: crate::Side) -> &[Splice] {
        match side {
            crate::Side::Left => &self.left_splices,
            crate::Side::Right => &self.right_splices,
        }
    }

    pub fn splices_mut(&mut self, side: crate::Side) -> &mut Vec<Splice> {
        match side {
            crate::Side::Left => &mut self.left_splices,
            crate::Side::Right => &mut self.right_splices,
        }
    }

    /// 这一侧有没有「整段替换」——有的话单行改动得记成替换，行号才对得上。
    pub fn has_splices(&self, side: crate::Side) -> bool {
        !self.splices(side).is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.left.is_empty()
            && self.right.is_empty()
            && self.left_splices.is_empty()
            && self.right_splices.is_empty()
    }

    /// 待保存的「处」数：单行改动按行算，整段替换按段算。
    pub fn len(&self) -> usize {
        self.left.len() + self.right.len() + self.left_splices.len() + self.right_splices.len()
    }

    pub fn clear(&mut self) {
        self.left.clear();
        self.right.clear();
        self.left_splices.clear();
        self.right_splices.clear();
    }

    /// 这一侧的全部改动，拍成一份快照（按侧撤销 / 重做只认自己那一侧）。
    pub fn side(&self, side: crate::Side) -> SideEdits {
        SideEdits {
            lines: self.of(side).clone(),
            splices: self.splices(side).to_vec(),
        }
    }

    /// 用快照换掉这一侧的改动，另一侧原样不动。
    pub fn put_side(&mut self, side: crate::Side, edits: SideEdits) {
        *self.of_mut(side) = edits.lines;
        *self.splices_mut(side) = edits.splices;
    }

    /// 这一侧有没有还没保存的改动。
    pub fn has_side(&self, side: crate::Side) -> bool {
        !self.of(side).is_empty() || self.has_splices(side)
    }

    /// 这一侧有几处改动（单行按行算，整段替换按段算）。
    pub fn side_len(&self, side: crate::Side) -> usize {
        self.of(side).len() + self.splices(side).len()
    }

    /// 把这一侧的改动套到磁盘原行上：先按行号换单行，再按顺序回放整段替换。
    pub fn apply_to(&self, side: crate::Side, mut lines: Vec<String>) -> Vec<String> {
        for (no, text) in self.of(side) {
            if let Some(slot) = no.checked_sub(1).and_then(|ix| lines.get_mut(ix)) {
                *slot = text.clone();
            }
        }
        for splice in self.splices(side) {
            let at = splice.at.min(lines.len());
            let until = splice.until.clamp(at, lines.len());
            lines.splice(at..until, splice.lines.iter().cloned());
        }
        lines
    }
}

/// 一侧的改动快照：`Ctrl+Z` / `Ctrl+Y` 只换这一侧，另一侧已改的内容不跟着动。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SideEdits {
    pub lines: BTreeMap<usize, String>,
    pub splices: Vec<Splice>,
}

/// 把修改应用到读出来的行上，返回合并后的行。
#[allow(dead_code)] // 单测还在用；界面侧改成经过 Overrides 回放了。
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

/// 内存版保存：把「单行改动 + 整段替换」一起套进原始字节，返回整份新字节和改了几处。
pub fn patched_bytes_with(
    bytes: &[u8],
    changes: &BTreeMap<usize, String>,
    splices: &[Splice],
) -> Result<(Vec<u8>, usize), String> {
    if changes.is_empty() && splices.is_empty() {
        return Ok((bytes.to_vec(), 0));
    }
    let lines = lines_from_bytes(bytes, Path::new("member"))?;
    let patched = {
        let over = Overrides {
            left: changes.clone(),
            left_splices: splices.to_vec(),
            ..Overrides::default()
        };
        over.apply_to(crate::Side::Left, lines.clone())
    };
    if patched == lines {
        return Ok((bytes.to_vec(), 0));
    }
    let count = changes.len().max(splices.len()).max(1);
    Ok((join_bytes(bytes, &patched), count))
}

/// 内存版差异段写回：把 `start..end` 换成 `new_lines`，返回整份新字节。
#[allow(dead_code)] // 单测与字节级整段替换还用它；界面侧的整段同步已改走 Overrides。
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
        return Err(trf(format!("原文里找不到第 {} 行", row + 1)));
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
        .map_err(|err| trf(format!("不是文本文件：{err}")))?;
    Ok((0..file.line_count())
        .map(|ix| file.line(ix).to_string())
        .collect())
}

/// 行按原换行风格拼回字节；末尾原来有换行就保留，开头有 UTF-8 BOM 也保留。
fn join_bytes(bytes: &[u8], lines: &[String]) -> Vec<u8> {
    let eol = eol_of(bytes);
    let trailing = bytes.last() == Some(&b'\n');
    let bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    let mut out = lines.join(eol);
    if trailing && !lines.is_empty() {
        out.push_str(eol);
    }
    let mut out = out.into_bytes();
    if bom {
        out.splice(0..0, [0xEF, 0xBB, 0xBF]);
    }
    out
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

    /// 按侧快照只换自己那一侧：左边的撤销不该把右边刚改的行一起收回去。
    #[test]
    fn a_side_snapshot_only_touches_its_own_side() {
        let mut over = Overrides::default();
        over.left.insert(2, "L-new".to_string());
        over.right.insert(3, "R-new".to_string());
        over.left_splices.push(Splice {
            at: 0,
            until: 1,
            lines: vec!["L-spliced".to_string()],
        });
        let before = over.side(crate::Side::Left);
        assert_eq!(before.lines.len(), 1);
        assert_eq!(before.splices.len(), 1);

        // 撤回左侧：左侧回到改之前（空），右侧一个字都不动。
        over.put_side(crate::Side::Left, SideEdits::default());
        assert!(!over.has_side(crate::Side::Left));
        assert_eq!(over.side_len(crate::Side::Left), 0);
        assert_eq!(
            over.of(crate::Side::Right).get(&3),
            Some(&"R-new".to_string())
        );

        // 重做左侧：整份快照（单行 + 整段替换）都回来了。
        over.put_side(crate::Side::Left, before);
        assert_eq!(
            over.of(crate::Side::Left).get(&2),
            Some(&"L-new".to_string())
        );
        assert_eq!(over.splices(crate::Side::Left).len(), 1);
        assert_eq!(
            over.of(crate::Side::Right).get(&3),
            Some(&"R-new".to_string())
        );
    }

    /// 整段替换按记录顺序回放：先记靠后的段、再记靠前的段，行号都不会错位；
    /// 单行改动（对着磁盘行号）在替换之前先套上。
    #[test]
    fn splices_replay_in_recorded_order_after_line_changes() {
        let mut over = Overrides::default();
        over.left.insert(4, "FOUR".to_string());
        // 视图 = one two three FOUR five；先把第 4 行整段删掉，再把第 1 行换掉。
        over.left_splices.push(Splice {
            at: 3,
            until: 4,
            lines: Vec::new(),
        });
        over.left_splices.push(Splice {
            at: 0,
            until: 1,
            lines: vec!["ONE".to_string()],
        });
        let lines = vec!["one", "two", "three", "four", "five"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(
            over.apply_to(crate::Side::Left, lines),
            vec!["ONE", "two", "three", "five"]
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn patched_bytes_with_applies_splices_and_keeps_bom_and_crlf() {
        let bytes = b"\xEF\xBB\xBFa\r\nb\r\nc\r\n";
        let splices = vec![Splice {
            at: 0,
            until: 2,
            lines: vec!["A".to_string(), "B".to_string()],
        }];
        let (out, count) = patched_bytes_with(bytes, &BTreeMap::new(), &splices).unwrap();
        assert_eq!(count, 1);
        assert_eq!(out, b"\xEF\xBB\xBFA\r\nB\r\nc\r\n");
        // 换回原样就报 0 处，字节不动。
        let same = vec![Splice {
            at: 0,
            until: 2,
            lines: vec!["a".to_string(), "b".to_string()],
        }];
        let (out, count) = patched_bytes_with(bytes, &BTreeMap::new(), &same).unwrap();
        assert_eq!(count, 0);
        assert_eq!(out, bytes);
    }
}
