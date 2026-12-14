//! 目录行上的写操作：复制、移动、删除，每一步都留下可以撤销的记录。
//!
//! 引擎侧的读写逻辑在 `fc_core::ops`，这里负责「撤销」：复制记下目标、移动记下
//! 反向路径、删除先把条目备份到临时目录再动手。

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
enum Undo {
    /// 复制产生的目标：撤销就是把它删掉。
    RemoveCreated { base: PathBuf, rel: String },
    /// 移动：撤销就是移回去。
    MoveBack { from: PathBuf, to: PathBuf, rel: String },
    /// 重命名：撤销就是改回原名。
    RenameBack { base: PathBuf, from: String, to: String },
    /// 删除：撤销就是从备份里搬回来。
    Restore { backup: PathBuf, base: PathBuf, rel: String },
}

struct Step {
    label: String,
    undo: Undo,
}

pub struct Ops {
    steps: Vec<Step>,
    backup_root: PathBuf,
    seq: usize,
}

impl Default for Ops {
    fn default() -> Self {
        Self::new()
    }
}

impl Ops {
    pub fn new() -> Self {
        let backup_root = std::env::temp_dir().join("fcmp-undo");
        let _ = std::fs::create_dir_all(&backup_root);
        Self {
            steps: Vec::new(),
            backup_root,
            seq: 0,
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.steps.is_empty()
    }

    pub fn last_label(&self) -> Option<&str> {
        self.steps.last().map(|step| step.label.as_str())
    }

    pub fn depth(&self) -> usize {
        self.steps.len()
    }

    /// 行改动落盘时的备份目录（和复制 / 删除共用 `%TEMP%\fcmp-undo`）。
    pub fn backup_root(&self) -> PathBuf {
        self.backup_root.clone()
    }

    /// 复制：from 侧目录 + rel → to 侧目录 + rel。
    pub fn copy(&mut self, from: &Path, to: &Path, rel: &str, verb: &str) -> Result<String, String> {
        let result = fc_core::ops::copy(from, to, rel).map_err(|err| err.to_string())?;
        let target = PathBuf::from(to).join(rel);
        self.steps.push(Step {
            label: format!("{verb} {rel}"),
            undo: Undo::RemoveCreated {
                base: PathBuf::from(to),
                rel: rel.to_string(),
            },
        });
        Ok(format!(
            "已{verb} {rel} → {}（{} 个文件，{} 个目录）",
            target.display(),
            result.copied_files,
            result.created_dirs
        ))
    }

    /// 移动：先复制到对侧，确认成功后再删除源。
    pub fn move_entry(&mut self, from: &Path, to: &Path, rel: &str) -> Result<String, String> {
        let result = fc_core::ops::move_entry(from, to, rel).map_err(|err| err.to_string())?;
        self.steps.push(Step {
            label: format!("移动 {rel}"),
            undo: Undo::MoveBack {
                from: PathBuf::from(from).join(rel),
                to: PathBuf::from(to).join(rel),
                rel: rel.to_string(),
            },
        });
        Ok(format!(
            "已移动到对侧 {rel}（{} 个文件）",
            result.copied_files
        ))
    }

    /// 删除：先备份到临时目录，再真正删掉，撤销时搬回来。
    pub fn delete(&mut self, base: &Path, rel: &str) -> Result<String, String> {
        let source = PathBuf::from(base).join(rel);
        if !source.exists() {
            return Err(format!("{rel} 不存在"));
        }
        self.seq += 1;
        let backup = self.backup_root.join(format!("{}-{}", self.seq, rel.replace(['/', '\\'], "_")));
        let _ = std::fs::remove_dir_all(&backup);
        copy_any(&source, &backup).map_err(|err| format!("备份失败：{err}"))?;

        fc_core::ops::delete(base, rel).map_err(|err| err.to_string())?;
        self.steps.push(Step {
            label: format!("删除 {rel}"),
            undo: Undo::Restore {
                backup,
                base: PathBuf::from(base),
                rel: rel.to_string(),
            },
        });
        Ok(format!("已删除 {rel}（可撤销）"))
    }

    /// 新建目录：`parent` 是相对路径（空表示根），撤销就是删掉它。
    pub fn create_dir(&mut self, base: &Path, parent: &str, name: &str) -> Result<String, String> {
        let rel = fc_core::ops::create_dir(base, parent, name).map_err(|err| err.to_string())?;
        self.steps.push(Step {
            label: format!("新建 {rel}"),
            undo: Undo::RemoveCreated {
                base: PathBuf::from(base),
                rel: rel.clone(),
            },
        });
        Ok(format!("已新建目录 {rel}（Ctrl+Z 撤销）"))
    }

    /// 重命名：只改这一侧，名称留在同一目录里。撤销改回原名。
    pub fn rename(&mut self, base: &Path, rel: &str, new_name: &str) -> Result<String, String> {
        let renamed = fc_core::ops::rename(base, rel, new_name).map_err(|err| err.to_string())?;
        self.steps.push(Step {
            label: format!("重命名 {rel}"),
            undo: Undo::RenameBack {
                base: PathBuf::from(base),
                from: renamed.clone(),
                to: rel.to_string(),
            },
        });
        Ok(format!("已重命名为 {renamed}（Ctrl+Z 撤销）"))
    }

    /// 移入回收站：能从资源管理器恢复，因此不进撤销栈。
    pub fn recycle(&mut self, base: &Path, rel: &str) -> Result<String, String> {
        fc_core::ops::recycle(base, rel).map_err(|err| err.to_string())?;
        Ok(format!("已把 {rel} 移入回收站（去资源管理器可恢复）"))
    }

    /// 撤销最近一步；成功时返回一条给状态行的说明。
    pub fn undo(&mut self) -> Result<String, String> {
        let Some(step) = self.steps.pop() else {
            return Err("没有可撤销的操作".to_string());
        };
        match step.undo {
            Undo::RemoveCreated { base, rel } => {
                let target = base.join(&rel);
                if target.exists() {
                    fc_core::ops::delete(&base, &rel).map_err(|err| err.to_string())?;
                }
                Ok(format!("已撤销：{}", step.label))
            }
            Undo::RenameBack { base, from, to } => {
                let name = Path::new(&to)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                fc_core::ops::rename(&base, &from, &name).map_err(|err| err.to_string())?;
                Ok(format!("已撤销：{}", step.label))
            }
            Undo::MoveBack { from, to, rel } => {
                if !to.exists() {
                    return Err(format!("{rel} 已不在对侧，无法撤销"));
                }
                fc_core::ops::move_entry(&to.parent().unwrap_or(Path::new(".")), &from.parent().unwrap_or(Path::new(".")), &rel)
                    .map_err(|err| err.to_string())?;
                Ok(format!("已撤销：{}", step.label))
            }
            Undo::Restore { backup, base, rel } => {
                let target = base.join(&rel);
                if target.exists() {
                    fc_core::ops::delete(&base, &rel).map_err(|err| err.to_string())?;
                }
                copy_any(&backup, &target).map_err(|err| format!("还原失败：{err}"))?;
                let _ = std::fs::remove_dir_all(&backup);
                Ok(format!("已撤销：{}", step.label))
            }
        }
    }
}

/// 文件复制是 `fs::copy`，目录要递归——备份和还原都用它。
fn copy_any(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_any(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(from, to).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fcmp-ops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("sandbox");
        dir
    }

    #[test]
    fn delete_then_undo_puts_the_file_back() {
        let root = sandbox("delete");
        let left = root.join("left");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("a.txt"), b"payload").unwrap();

        let mut ops = Ops::new();
        ops.delete(&left, "a.txt").expect("delete");
        assert!(!left.join("a.txt").exists());
        assert!(ops.can_undo());

        ops.undo().expect("undo");
        assert_eq!(std::fs::read(left.join("a.txt")).unwrap(), b"payload");
    }

    #[test]
    fn copy_then_undo_removes_the_target() {
        let root = sandbox("copy");
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("a.txt"), b"x").unwrap();

        let mut ops = Ops::new();
        ops.copy(&left, &right, "a.txt", "复制").expect("copy");
        assert!(right.join("a.txt").exists());

        ops.undo().expect("undo");
        assert!(!right.join("a.txt").exists());
    }

    #[test]
    fn create_dir_then_undo_removes_it() {
        let root = sandbox("mkdir");
        let mut ops = Ops::new();
        ops.create_dir(&root, "", "新目录").expect("create");
        assert!(root.join("新目录").is_dir());
        ops.undo().expect("undo");
        assert!(!root.join("新目录").exists());
    }

    #[test]
    fn rename_then_undo_restores_the_old_name() {
        let root = sandbox("rename");
        std::fs::write(root.join("a.txt"), b"payload").unwrap();
        let mut ops = Ops::new();
        ops.rename(&root, "a.txt", "b.txt").expect("rename");
        assert!(root.join("b.txt").exists());
        assert!(!root.join("a.txt").exists());

        ops.undo().expect("undo");
        assert!(root.join("a.txt").exists());
        assert!(!root.join("b.txt").exists());
    }
}
