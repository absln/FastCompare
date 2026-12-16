//! 统一的写回报盘事务。
//!
//! 在此之前，写文件有四条各自为政的路：差异段写回走 `edit::splice`、`Ctrl+S` 走
//! `edit::save`、整份复制走 `fs::copy`、归档成员走 `archive_ops`。每条都自己备份、
//! 自己决定失败怎么办，撤销语义也不一致。这里把它们收成一条：
//!
//! **取票（检查只读 / 是否存在）→ 读旧字节 → 内容一样就什么都不做 → 复核票（期间被
//! 别的程序改过就拦住）→ 记一步可撤销的账（旧字节留快照）→ 写 → 写坏了把旧字节盖
//! 回去并撤账**。
//!
//! 记的账就是 `ops::Action::Archive`（整份覆盖），撤销与重做直接复用它的快照回退，
//! 因此 `Ctrl+Z` 对段写回、行编辑、替换保存、整份复制是同一套语义，跨重启也还在。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::ops::Ops;

/// 写之前对目标文件取的一张票：记下它当时的大小与修改时间，写之前再核对一次。
///
/// 读文件和写文件之间隔着一次差分重算、一次界面重建，慢盘上可能是几十毫秒——这段
/// 时间里别人改了文件，我们手上的字节就是过期的，写下去会无声覆盖别人的改动。
#[derive(Debug, Clone)]
pub struct Ticket {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

impl Ticket {
    /// 取票：顺带把「根本不该写」的情况挡在这里（不存在 / 是目录 / 只读）。
    pub fn take(path: &Path) -> Result<Self, String> {
        let meta =
            std::fs::metadata(path).map_err(|err| format!("{} 打不开：{err}", path.display()))?;
        if meta.is_dir() {
            return Err(format!("{} 是目录，不能按文件写回", path.display()));
        }
        if meta.permissions().readonly() {
            return Err(format!("{} 是只读文件，去掉只读属性再写", path.display()));
        }
        Ok(Self {
            path: path.to_path_buf(),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    /// 复核：大小或修改时间变了就说明这段时间里别人动过它。
    pub fn recheck(&self) -> Result<(), String> {
        let meta = std::fs::metadata(&self.path)
            .map_err(|err| format!("{} 不在了：{err}", self.path.display()))?;
        if meta.permissions().readonly() {
            return Err(format!(
                "{} 刚被设成只读，去掉只读属性再写",
                self.path.display()
            ));
        }
        if meta.len() != self.len || meta.modified().ok() != self.modified {
            return Err(format!(
                "{} 在比较期间被别的程序改过，重新比较一遍再写",
                self.path.display()
            ));
        }
        Ok(())
    }
}

/// 把一整份新字节写回 `path`，并记一步可撤销的账。
///
/// 返回 `Ok(true)` 表示确实写了，`Ok(false)` 表示内容本来一样、什么都没动。
pub fn commit(
    ops: &mut Ops,
    path: &Path,
    bytes: Vec<u8>,
    label: impl Into<String>,
) -> Result<bool, String> {
    let ticket = Ticket::take(path)?;
    let old = std::fs::read(path).map_err(|err| format!("读不了 {}：{err}", path.display()))?;
    if old == bytes {
        return Ok(false);
    }
    ticket.recheck()?;

    // 先记账再动手：万一写一半断电 / 失败，撤销栈里还有旧字节可以盖回去。
    ops.note_file_write(path, label)?;
    if let Err(err) = std::fs::write(path, &bytes) {
        // 写失败可能是写到一半（文件被截断），把旧字节原样盖回去，账也撤掉。
        let restored = std::fs::write(path, &old).is_ok();
        ops.forget_last();
        return Err(if restored {
            format!("写 {} 失败：{err}（已恢复原内容）", path.display())
        } else {
            format!(
                "写 {} 失败：{err}，而且恢复原内容也没成功——原文件备份在 %TEMP%\\fcmp-undo",
                path.display()
            )
        });
    }
    // 补上「写完的样子」，Ctrl+Y 才有东西可重做。
    ops.complete_file_write(path);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str, body: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "fcmp-apply-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, body).expect("temp file");
        path
    }

    #[test]
    fn commit_writes_and_undo_brings_the_old_bytes_back() {
        let path = temp("undo.txt", b"one\ntwo\nthree\n");
        let mut ops = Ops::new();
        assert!(commit(&mut ops, &path, b"one\nTWO\nthree\n".to_vec(), "写回右侧").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"one\nTWO\nthree\n");
        ops.undo().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one\ntwo\nthree\n");
        ops.redo().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one\nTWO\nthree\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn identical_bytes_are_not_written_and_leave_no_undo_step() {
        let path = temp("same.txt", b"a\nb\n");
        let mut ops = Ops::new();
        assert!(!commit(&mut ops, &path, b"a\nb\n".to_vec(), "写回左侧").unwrap());
        assert!(!ops.can_undo());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_read_only_file_is_refused_before_anything_is_recorded() {
        let path = temp("readonly.txt", b"a\n");
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();
        let mut ops = Ops::new();
        let err = commit(&mut ops, &path, b"b\n".to_vec(), "写回右侧").unwrap_err();
        assert!(err.contains("只读"), "报错要说明是只读：{err}");
        assert!(!ops.can_undo());
        assert_eq!(std::fs::read(&path).unwrap(), b"a\n");
        // 收尾把只读去掉：这是测试自己在改测试文件，不走业务路径。
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_readonly(false);
            std::fs::set_permissions(&path, perms).unwrap();
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_file_changed_after_the_ticket_was_taken_is_refused() {
        let path = temp("moved.txt", b"a\n");
        let ticket = Ticket::take(&path).unwrap();
        // 模拟别人在「读完」和「写之前」之间改了它。
        std::fs::write(&path, b"somebody else\n").unwrap();
        let err = ticket.recheck().unwrap_err();
        assert!(err.contains("被别的程序改过"), "{err}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_missing_file_is_reported_instead_of_created() {
        let path = std::env::temp_dir().join("fcmp-apply-missing.txt");
        let _ = std::fs::remove_file(&path);
        let mut ops = Ops::new();
        let err = commit(&mut ops, &path, b"x".to_vec(), "写").unwrap_err();
        assert!(err.contains("打不开"), "{err}");
        assert!(!path.exists(), "不能顺手创建出一个空文件");
    }
}
