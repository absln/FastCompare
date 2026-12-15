//! 行内编辑的缓冲区与落盘。
//!
//! 编辑只改内存里的「这一行应该是什么」，真正写文件发生在 `Ctrl+S`：把对应侧的
//! 行号替换掉，其余字节（换行风格、末尾有没有换行）原样保留。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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

/// 把一侧的文本行读出来（读不了就 `None`）。
pub fn lines_of(path: &Path) -> Option<Vec<String>> {
    let file = TextFile::open(path).ok()?;
    Some(
        (0..file.line_count())
            .map(|ix| file.line(ix).to_string())
            .collect(),
    )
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

/// 把 `changes` 写回 `path`，返回替换了多少行；写之前先把原文件备份到 `backup_dir`。
pub fn save(
    path: &Path,
    changes: &BTreeMap<usize, String>,
    backup_dir: &Path,
) -> Result<usize, String> {
    if changes.is_empty() {
        return Ok(0);
    }
    let bytes = std::fs::read(path).map_err(|err| format!("读不了 {}：{err}", path.display()))?;
    let mut lines = lines_of(path).ok_or_else(|| format!("{} 不是文本文件", path.display()))?;
    let total = lines.len();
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
        return Ok(0);
    }
    write_lines(path, &bytes, &lines, backup_dir).map_err(|err| err.to_string())?;
    let _ = total;
    Ok(replaced)
}

/// 内存版保存：不给路径，只把改动套进原始字节，返回整份新字节和改了几行。
/// 归档里的成员没法直接写文件，只能整份换成员，用它。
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

/// 把 `start..end`（0 基、右开）这段行整段换掉，行数可以不一样：
/// 差异段写回对侧就是「删掉目标侧这一段、插入源侧那几行」。
pub fn splice(
    path: &Path,
    start: usize,
    end: usize,
    new_lines: &[String],
    backup_dir: &Path,
) -> Result<usize, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("读不了 {}：{err}", path.display()))?;
    let mut lines = lines_of(path).ok_or_else(|| format!("{} 不是文本文件", path.display()))?;
    let start = start.min(lines.len());
    let end = end.clamp(start, lines.len());
    let removed = end - start;
    let unchanged =
        removed == new_lines.len() && lines[start..end].iter().zip(new_lines).all(|(a, b)| a == b);
    if unchanged {
        return Ok(0);
    }
    lines.splice(start..end, new_lines.iter().cloned());
    write_lines(path, &bytes, &lines, backup_dir).map_err(|err| err.to_string())?;
    Ok(new_lines.len().max(removed))
}

/// 按原文件的换行风格与末尾换行写回整份行；先备份原文。
fn write_lines(
    path: &Path,
    bytes: &[u8],
    lines: &[String],
    backup_dir: &Path,
) -> std::io::Result<()> {
    let out = join_bytes(bytes, lines);

    // 备份：只留第一次的原文，免得同一次会话里备份被自己的修改覆盖。
    std::fs::create_dir_all(backup_dir)?;
    let stem = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let backup: PathBuf = backup_dir.join(format!("{stamp}-{stem}"));
    std::fs::write(&backup, bytes)?;

    std::fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "fcmp-edit-{name}-{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        let mut file = std::fs::File::create(&path).expect("temp file");
        file.write_all(b"one\ntwo\nthree\n").expect("write");
        path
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
    fn save_keeps_the_lf_style_and_trailing_newline() {
        let path = temp("lf");
        let mut changes = BTreeMap::new();
        changes.insert(2usize, "TWO".to_string());
        let dir = std::env::temp_dir().join("fcmp-edit-backup");
        assert_eq!(save(&path, &changes, &dir).unwrap(), 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\nTWO\nthree\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn save_reports_zero_when_nothing_changed() {
        let path = temp("same");
        let mut changes = BTreeMap::new();
        changes.insert(1usize, "one".to_string());
        let dir = std::env::temp_dir().join("fcmp-edit-backup");
        assert_eq!(save(&path, &changes, &dir).unwrap(), 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn splice_replaces_a_range_and_changes_the_line_count() {
        let path = temp("splice");
        let dir = std::env::temp_dir().join("fcmp-edit-backup");
        let new_lines = vec!["two".to_string(), "extra".to_string()];
        assert!(splice(&path, 1, 2, &new_lines, &dir).unwrap() > 0);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "one\ntwo\nextra\nthree\n"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn splice_that_changes_nothing_reports_zero() {
        let path = temp("splice-same");
        let dir = std::env::temp_dir().join("fcmp-edit-backup");
        let same = vec!["two".to_string()];
        assert_eq!(splice(&path, 1, 2, &same, &dir).unwrap(), 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn crlf_files_stay_crlf() {
        let path = std::env::temp_dir().join(format!(
            "fcmp-edit-crlf-{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, b"a\r\nb\r\n").unwrap();
        let mut changes = BTreeMap::new();
        changes.insert(1usize, "A".to_string());
        let dir = std::env::temp_dir().join("fcmp-edit-backup");
        save(&path, &changes, &dir).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"A\r\nb\r\n");
        let _ = std::fs::remove_file(&path);
    }
}
