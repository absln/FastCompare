//! 按行对齐：同一份「左 / 右行数组」，可以选不同的对齐算法。
//!
//! Beyond Compare 把算法选择摆到了界面上，因为不同文本的「像人的对齐」并不一样：
//!
//! - [`Align::Standard`]：经典 LCS 动态规划表。对小文件又准又稳，是我们一直用的
//!   默认档；代价是 O(n·m) 的内存，所以调用方要把行数截在几千行以内。
//! - [`Align::Myers`]：GNU diff 同款，O(ND)，差异少时极快，大段插入 / 重复文本多
//!   时对齐质量通常比 LCS 更贴近 diff 的习惯。
//! - [`Align::Patience`]：先找两侧都只出现一次的「独特行」当锚点，再在锚点之间递归
//!   ——代码这种带函数签名、import 行的文本，对齐结果最像人眼看到的。
//!
//! 三档输出同一种形状：`(左行号, 右行号, 标签)`，行号从 0 开始，界面自己 +1。

use serde::Serialize;
use similar::algorithms::Algorithm;
use similar::{capture_diff_slices, DiffOp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    Standard,
    Myers,
    Patience,
}

impl Align {
    pub fn label(self) -> &'static str {
        match self {
            Align::Standard => "标准",
            Align::Myers => "Myers",
            Align::Patience => "Patience",
        }
    }

    /// 界面上按这个顺序排（默认档在最前）。
    pub const ALL: [Align; 3] = [Align::Standard, Align::Myers, Align::Patience];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineTag {
    Same,
    Removed,
    Added,
}

/// 一行对齐结果：`left` / `right` 是 0 起的行号，只在一侧出现的行另一个为 `None`。
pub type Aligned = (Option<usize>, Option<usize>, LineTag);

pub fn align_lines(left: &[String], right: &[String], align: Align) -> Vec<Aligned> {
    match align {
        Align::Standard => align_lcs(left, right),
        Align::Myers => align_similar(left, right, Algorithm::Myers),
        Align::Patience => align_similar(left, right, Algorithm::Patience),
    }
}

/// 经典 LCS 表回溯（与 r31 之前界面里的实现一致）。
fn align_lcs(left: &[String], right: &[String]) -> Vec<Aligned> {
    let (n, m) = (left.len(), right.len());
    let at = |i: usize, j: usize| i * (m + 1) + j;
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[at(i, j)] = if left[i] == right[j] {
                table[at(i + 1, j + 1)] + 1
            } else {
                table[at(i + 1, j)].max(table[at(i, j + 1)])
            };
        }
    }

    let mut out = Vec::with_capacity(n.max(m));
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if left[i] == right[j] {
            out.push((Some(i), Some(j), LineTag::Same));
            i += 1;
            j += 1;
        } else if table[at(i + 1, j)] >= table[at(i, j + 1)] {
            out.push((Some(i), None, LineTag::Removed));
            i += 1;
        } else {
            out.push((None, Some(j), LineTag::Added));
            j += 1;
        }
    }
    while i < n {
        out.push((Some(i), None, LineTag::Removed));
        i += 1;
    }
    while j < m {
        out.push((None, Some(j), LineTag::Added));
        j += 1;
    }
    out
}

fn align_similar(left: &[String], right: &[String], algorithm: Algorithm) -> Vec<Aligned> {
    let ops = capture_diff_slices(algorithm, left, right);
    let mut out = Vec::with_capacity(left.len().max(right.len()));
    for op in ops {
        match op {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                for k in 0..len {
                    out.push((Some(old_index + k), Some(new_index + k), LineTag::Same));
                }
            }
            DiffOp::Delete {
                old_index, old_len, ..
            } => {
                for k in 0..old_len {
                    out.push((Some(old_index + k), None, LineTag::Removed));
                }
            }
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                for k in 0..new_len {
                    out.push((None, Some(new_index + k), LineTag::Added));
                }
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                // 替换段：先列删掉的行，再列新增的行——和 LCS 档、和界面一直以来的
                // 画法一致（左删右增成对出现，行内高亮才有得配）。
                for k in 0..old_len {
                    out.push((Some(old_index + k), None, LineTag::Removed));
                }
                for k in 0..new_len {
                    out.push((None, Some(new_index + k), LineTag::Added));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|line| line.to_string()).collect()
    }

    fn kinds(rows: &[Aligned]) -> Vec<LineTag> {
        rows.iter().map(|(_, _, tag)| *tag).collect()
    }

    #[test]
    fn identical_inputs_align_one_to_one() {
        let left = lines(&["a", "b", "c"]);
        let right = lines(&["a", "b", "c"]);
        for align in Align::ALL {
            let rows = align_lines(&left, &right, align);
            assert_eq!(rows.len(), 3, "{align:?}");
            assert!(kinds(&rows).iter().all(|tag| *tag == LineTag::Same));
            assert_eq!(rows[2], (Some(2), Some(2), LineTag::Same));
        }
    }

    #[test]
    fn one_changed_line_shows_a_removed_and_an_added_row() {
        let left = lines(&["a", "old", "c"]);
        let right = lines(&["a", "new", "c"]);
        for align in Align::ALL {
            let rows = align_lines(&left, &right, align);
            assert_eq!(
                kinds(&rows),
                vec![
                    LineTag::Same,
                    LineTag::Removed,
                    LineTag::Added,
                    LineTag::Same
                ],
                "{align:?}"
            );
            assert_eq!(rows[1].0, Some(1));
            assert_eq!(rows[2].1, Some(1));
        }
    }

    #[test]
    fn patience_anchors_on_unique_lines_and_keeps_null_moves_together() {
        // 中间插了一段重复的「}」；标准 LCS 会把这段铺开，Patience 靠 a / b 这两个
        // 独特行当锚点，插进去的三行仍是连着的一段。
        let left = lines(&["fn a() {", "}", "fn b() {", "}"]);
        let right = lines(&["fn a() {", "}", "}", "}", "fn b() {", "}"]);
        let rows = align_lines(&left, &right, Align::Patience);
        let added: Vec<usize> = rows
            .iter()
            .filter(|(_, _, tag)| *tag == LineTag::Added)
            .filter_map(|(_, right, _)| *right)
            .collect();
        assert_eq!(added, vec![2, 3], "只该多出两根右花括号");
        assert_eq!(rows.last(), Some(&(Some(3), Some(5), LineTag::Same)));
    }

    #[test]
    fn myers_and_standard_agree_on_a_simple_insert() {
        let left = lines(&["one", "three"]);
        let right = lines(&["one", "two", "three"]);
        for align in [Align::Standard, Align::Myers] {
            let rows = align_lines(&left, &right, align);
            assert_eq!(
                kinds(&rows),
                vec![LineTag::Same, LineTag::Added, LineTag::Same],
                "{align:?}"
            );
        }
    }
}
