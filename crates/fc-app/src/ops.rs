//! 目录行上的写操作：复制、移动、删除、新建、重命名，每一步都留下可以撤销、也可以
//! 重做的记录。
//!
//! 引擎侧的读写逻辑在 `fc_core::ops`，这里负责「记账」：复制记下目标、移动记下反向
//! 路径、删除先把条目备份到临时目录再动手，删除和复制都靠反向动作实现重做。
//!
//! 账本落在 `%APPDATA%\fcmp\ops-journal.json`，重启以后还能撤销上一轮的改动——这点
//! 语义与早期的 `undo.rs` 一致。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::i18n::{tr, trf};

/// 两个栈各自保留的步数；再多也只是占内存，不占磁盘。
const LIMIT: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Action {
    /// 复制：撤销是删掉副本，重做是从源再复制一次。
    /// 目标原本就存在时先把它备份到 `backup`，撤销才能把被覆盖的原件搬回来
    /// （旧实现撤销只是 delete 目标，原件就永久丢了）。
    Copy {
        from: PathBuf,
        to: PathBuf,
        rel: String,
        #[serde(default)]
        backup: Option<PathBuf>,
    },
    /// 移动：撤销是移回去。
    Move {
        from: PathBuf,
        to: PathBuf,
        rel: String,
    },
    MkDir {
        base: PathBuf,
        rel: String,
    },
    RmDir {
        base: PathBuf,
        rel: String,
    },
    Rename {
        base: PathBuf,
        from: String,
        to: String,
    },
    /// 物理删除；`backup` 里的副本留着，重做后还能再撤销。
    Delete {
        backup: PathBuf,
        base: PathBuf,
        rel: String,
    },
    /// 从备份搬回来；反向就是再删一次，备份不清。
    Restore {
        backup: PathBuf,
        base: PathBuf,
        rel: String,
    },
    /// 整份覆盖一个文件：归档重写用它——容器没法按行回退，只能整份换回旧容器。
    /// `old` / `new` 是重写前后的两份快照，撤销用 `old`，重做用 `new`。
    Archive {
        old: PathBuf,
        new: PathBuf,
        to: PathBuf,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Step {
    label: String,
    action: Action,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    steps: Vec<Step>,
    redo: Vec<Step>,
}

pub struct Ops {
    steps: Vec<Step>,
    redo: Vec<Step>,
    backup_root: PathBuf,
    seq: usize,
    /// 本进程内的一个标记：备份槽位带上它，两个窗口 / 两个测试线程不会撞车。
    tag: u128,
    /// 磁盘上的账本；`None` 表示只活在内存里（单元测试用）。
    journal: Option<PathBuf>,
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
        let tag = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Self {
            steps: Vec::new(),
            redo: Vec::new(),
            backup_root,
            seq: 0,
            tag,
            journal: None,
        }
    }

    /// 界面用：带磁盘账本，重启后还能撤销上一轮的操作。
    pub fn persistent() -> Self {
        let mut ops = Self::new();
        if let Some(path) = journal_file() {
            ops.journal = Some(path);
            ops.load();
        }
        ops
    }

    pub fn can_undo(&self) -> bool {
        !self.steps.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// 复制：from 侧目录 + rel → to 侧目录 + rel。
    pub fn copy(
        &mut self,
        from: &Path,
        to: &Path,
        rel: &str,
        verb: &str,
    ) -> Result<String, String> {
        let target = PathBuf::from(to).join(rel);
        // 覆盖前先把原件备份下来：撤销时才有东西搬回去。备份失败就不动手。
        let backup = self.backup_target(&target, rel)?;
        let result = fc_core::ops::copy(from, to, rel).map_err(|err| err.to_string())?;
        self.record(Step {
            label: format!("{verb} {rel}"),
            action: Action::Copy {
                from: PathBuf::from(from),
                to: PathBuf::from(to),
                rel: rel.to_string(),
                backup,
            },
        });
        Ok(trf(format!(
            "已{verb} {rel} → {}（{} 个文件，{} 个目录）",
            target.display(),
            result.copied_files,
            result.created_dirs
        )))
    }

    /// 移动：先复制到对侧，确认成功后再删除源。
    /// 批量搬运现在走后台线程（`fc_core::ops` 直调 + 回来 [`Ops::record_move`] 记账），
    /// 这个同步版留着给单元测试和「一次只搬一项」的路径。
    #[allow(dead_code)]
    pub fn move_entry(&mut self, from: &Path, to: &Path, rel: &str) -> Result<String, String> {
        let result = fc_core::ops::move_entry(from, to, rel).map_err(|err| err.to_string())?;
        self.record(Step {
            label: trf(format!("移动 {rel}")),
            action: Action::Move {
                from: PathBuf::from(from),
                to: PathBuf::from(to),
                rel: rel.to_string(),
            },
        });
        Ok(trf(format!(
            "已移动到对侧 {rel}（{} 个文件）",
            result.copied_files
        )))
    }

    /// 删除：先备份到临时目录，再真正删掉，撤销时搬回来。
    pub fn delete(&mut self, base: &Path, rel: &str) -> Result<String, String> {
        let source = PathBuf::from(base).join(rel);
        if !source.exists() {
            return Err(trf(format!("{rel} 不存在")));
        }
        let backup = self.slot(rel);
        let _ = std::fs::remove_dir_all(&backup);
        let _ = std::fs::remove_file(&backup);
        copy_any(&source, &backup).map_err(|err| trf(format!("备份失败：{err}")))?;

        fc_core::ops::delete(base, rel).map_err(|err| err.to_string())?;
        self.record(Step {
            label: trf(format!("删除 {rel}")),
            action: Action::Delete {
                backup,
                base: PathBuf::from(base),
                rel: rel.to_string(),
            },
        });
        Ok(trf(format!("已删除 {rel}（可撤销）")))
    }

    /// 后台线程动手之前先预占一个备份槽（删除的撤销靠它把旧内容搬回来）。
    pub fn reserve_slot(&mut self, rel: &str) -> PathBuf {
        self.slot(rel)
    }

    /// 文件已经在外面搬好了：只把它记进账本，撤销 / 重做照常。
    /// 批量搬运在后台线程里跑（R2-4），回来这里补记，账本顺序仍是用户点下去的顺序。
    /// `backup` 是搬之前对覆盖目标做的备份，撤销靠它把原件搬回来。
    pub fn record_copy(
        &mut self,
        from: &Path,
        to: &Path,
        rel: &str,
        verb: &str,
        backup: Option<PathBuf>,
    ) {
        self.record(Step {
            label: format!("{verb} {rel}"),
            action: Action::Copy {
                from: PathBuf::from(from),
                to: PathBuf::from(to),
                rel: rel.to_string(),
                backup,
            },
        });
    }

    /// 覆盖目标前的一份备份：目标不存在就返回 `None`（没有东西要救）。
    /// 批量复制由后台线程在动手前调 `backup_any`，这里给单条路径用。
    pub fn backup_target(&mut self, target: &Path, rel: &str) -> Result<Option<PathBuf>, String> {
        if !target.exists() {
            return Ok(None);
        }
        let slot = self.slot(rel);
        let _ = std::fs::remove_dir_all(&slot);
        let _ = std::fs::remove_file(&slot);
        backup_any(target, &slot).map_err(|err| trf(format!("备份被覆盖的原件失败：{err}")))?;
        Ok(Some(slot))
    }

    /// 同上，移动。
    pub fn record_move(&mut self, from: &Path, to: &Path, rel: &str) {
        self.record(Step {
            label: trf(format!("移动 {rel}")),
            action: Action::Move {
                from: PathBuf::from(from),
                to: PathBuf::from(to),
                rel: rel.to_string(),
            },
        });
    }

    /// 同上，删除（`backup` 是动手前预占的槽，里面已经放好旧内容）。
    pub fn record_delete(&mut self, backup: PathBuf, base: &Path, rel: &str) {
        self.record(Step {
            label: trf(format!("删除 {rel}")),
            action: Action::Delete {
                backup,
                base: PathBuf::from(base),
                rel: rel.to_string(),
            },
        });
    }

    /// 新建目录：`parent` 是相对路径（空表示根），撤销就是删掉它。
    pub fn create_dir(&mut self, base: &Path, parent: &str, name: &str) -> Result<String, String> {
        let rel = fc_core::ops::create_dir(base, parent, name).map_err(|err| err.to_string())?;
        self.record(Step {
            label: trf(format!("新建 {rel}")),
            action: Action::MkDir {
                base: PathBuf::from(base),
                rel: rel.clone(),
            },
        });
        Ok(trf(format!("已新建目录 {rel}（Ctrl+Z 撤销）")))
    }

    /// 重命名：只改这一侧，名称留在同一目录里。撤销改回原名。
    pub fn rename(&mut self, base: &Path, rel: &str, new_name: &str) -> Result<String, String> {
        let renamed = fc_core::ops::rename(base, rel, new_name).map_err(|err| err.to_string())?;
        self.record(Step {
            label: trf(format!("重命名 {rel} → {renamed}")),
            action: Action::Rename {
                base: PathBuf::from(base),
                from: rel.to_string(),
                to: renamed.clone(),
            },
        });
        Ok(trf(format!("已重命名为 {renamed}（Ctrl+Z 撤销）")))
    }

    /// 移入回收站：能从资源管理器恢复，因此不进撤销栈。
    pub fn recycle(&mut self, base: &Path, rel: &str) -> Result<String, String> {
        fc_core::ops::recycle(base, rel).map_err(|err| err.to_string())?;
        Ok(trf(format!("已把 {rel} 移入回收站（去资源管理器可恢复）")))
    }

    /// 归档写入前的整份备份：容器重写没法按行回退，只能留一份原封不动的旧容器。
    /// 写成功调用 [`Ops::complete_archive_write`] 补上「写完的样子」当重做点；
    /// 写失败 / 取消调用 [`Ops::forget_last`] 丢掉这一步。
    pub fn note_archive_write(
        &mut self,
        base: &Path,
        label: impl Into<String>,
    ) -> Result<(), String> {
        let old = self.snapshot_file(base)?;
        self.record(Step {
            label: label.into(),
            action: Action::Archive {
                old,
                new: PathBuf::new(),
                to: PathBuf::from(base),
            },
        });
        Ok(())
    }

    /// 单个文件整份写回前的记账：与归档重写同一种动作（整份快照覆盖），
    /// 撤销时把旧字节盖回去，重做时再写一遍新字节。`fc-app/src/apply.rs` 用它。
    pub fn note_file_write(&mut self, path: &Path, label: impl Into<String>) -> Result<(), String> {
        let old = self.snapshot_file(path)?;
        self.record(Step {
            label: label.into(),
            action: Action::Archive {
                old,
                // 写完成后由 `complete_file_write` 补上「写完的样子」。
                new: PathBuf::new(),
                to: path.to_path_buf(),
            },
        });
        Ok(())
    }

    /// 单个文件写完之后补重做点。找不到对应步骤时静默返回（撤销照样能用）。
    pub fn complete_file_write(&mut self, path: &Path) {
        let Some(snapshot) = self.snapshot_file(path).ok() else {
            return;
        };
        if let Some(step) = self.steps.last_mut()
            && let Action::Archive { new, to, .. } = &mut step.action
            && to.as_path() == path
        {
            *new = snapshot;
        }
        self.save();
    }

    /// 归档写完了：把新容器也留一份，`Ctrl+Y` 才有东西可重做。
    pub fn complete_archive_write(&mut self, base: &Path) {
        let Some(snapshot) = self.snapshot_file(base).ok() else {
            return;
        };
        if let Some(step) = self.steps.last_mut()
            && let Action::Archive { new, to, .. } = &mut step.action
            && to.as_path() == base
        {
            *new = snapshot;
        }
        self.save();
    }

    /// 归档写失败 / 取消：把刚记下的那一步撤掉，免得撤销栈里留一条没发生的事。
    pub fn forget_last(&mut self) {
        self.steps.pop();
        self.save();
    }

    /// 撤销最近一步；成功时返回一条给状态行的说明。
    pub fn undo(&mut self) -> Result<String, String> {
        let Some(step) = self.steps.pop() else {
            return Err(tr("没有可撤销的操作"));
        };
        // 归档重写按整份快照回退，其它动作走「反向动作」。
        let outcome = match &step.action {
            Action::Archive { .. } => self.restore(&step.action, false),
            other => match self.inverse(other) {
                Ok(inverse) => self.apply(&inverse),
                Err(err) => Err(err),
            },
        };
        match outcome {
            Ok(()) => {
                let label = step.label.clone();
                // 重做栈里放原动作：再执行一次就是「重做」。
                self.redo.push(step);
                self.save();
                Ok(trf(format!("已撤销：{label}（Ctrl+Y 可重做）")))
            }
            Err(err) => {
                self.steps.push(step);
                Err(err)
            }
        }
    }

    /// 重做刚刚撤销的那一步。
    pub fn redo(&mut self) -> Result<String, String> {
        let Some(step) = self.redo.pop() else {
            return Err(tr("没有可重做的操作"));
        };
        let outcome = match &step.action {
            Action::Archive { .. } => self.restore(&step.action, true),
            other => self.apply(other),
        };
        match outcome {
            Ok(()) => {
                let label = step.label.clone();
                // 刚才执行的就是这个动作，撤销栈里记同一份。
                self.steps.push(step);
                self.save();
                Ok(trf(format!("已重做：{label}")))
            }
            Err(err) => {
                self.redo.push(step);
                Err(err)
            }
        }
    }

    /// 归档快照回退：`forward = false` 换回旧容器，`true` 盖回新容器。
    fn restore(&self, action: &Action, forward: bool) -> Result<(), String> {
        let Action::Archive { old, new, to } = action else {
            return Err(tr("不是归档步骤"));
        };
        let source = if forward { new } else { old };
        if source.as_os_str().is_empty() || !source.exists() {
            return Err(if forward {
                tr("这一笔没有重做备份（写入时归档已不在）")
            } else {
                tr("这一笔的旧容器备份不在了")
            });
        }
        std::fs::copy(source, to)
            .map(|_| ())
            .map_err(|err| format!("{}：{err}", to.display()))
    }

    /// 执行一个动作；撤销与重做都从这里走。
    fn apply(&self, action: &Action) -> Result<(), String> {
        match action {
            Action::Copy {
                from,
                to,
                rel,
                backup,
            } => {
                let target = to.join(rel);
                if target.exists() {
                    // 重做时如果目标又冒出来了（用户自己改过），先把旧目标挪进备份，
                    // 不能直接 delete 掉——那会把用户新放的文件扔掉。
                    if let Some(backup) = backup {
                        let _ = std::fs::remove_dir_all(backup);
                        let _ = std::fs::remove_file(backup);
                        backup_any(&target, backup)
                            .map_err(|err| trf(format!("备份失败：{err}")))?;
                    } else {
                        fc_core::ops::delete(to, rel).map_err(|err| err.to_string())?;
                    }
                }
                fc_core::ops::copy(from, to, rel)
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            }
            Action::Move { from, to, rel } => fc_core::ops::move_entry(from, to, rel)
                .map(|_| ())
                .map_err(|err| err.to_string()),
            Action::MkDir { base, rel } => std::fs::create_dir_all(base.join(rel))
                .map_err(|err| trf(format!("新建失败：{err}"))),
            Action::RmDir { base, rel } => {
                let target = base.join(rel);
                if !target.exists() {
                    return Ok(());
                }
                fc_core::ops::delete(base, rel)
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            }
            Action::Rename { base, from, to } => {
                let name = Path::new(to)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                fc_core::ops::rename(base, from, &name).map_err(|err| err.to_string())?;
                Ok(())
            }
            Action::Delete { backup, base, rel } => {
                let target = base.join(rel);
                if !backup.exists() {
                    if !target.exists() {
                        return Err(trf(format!("{rel} 和它的备份都不在了")));
                    }
                    copy_any(&target, backup).map_err(|err| trf(format!("备份失败：{err}")))?;
                }
                if target.exists() {
                    fc_core::ops::delete(base, rel).map_err(|err| err.to_string())?;
                }
                Ok(())
            }
            Action::Restore { backup, base, rel } => {
                if !backup.exists() {
                    return Err(trf(format!("{rel} 的备份已经不在了")));
                }
                let target = base.join(rel);
                if target.exists() {
                    fc_core::ops::delete(base, rel).map_err(|err| err.to_string())?;
                }
                copy_any(backup, &target).map_err(|err| trf(format!("还原失败：{err}")))
            }
            // 归档重写不走这里：`undo` / `redo` 按整份快照处理。
            Action::Archive { .. } => Err(tr("归档步骤按快照回退")),
        }
    }

    /// 反向动作：撤销用它，重做时也用它算新的撤销条目。
    fn inverse(&mut self, action: &Action) -> Result<Action, String> {
        Ok(match action {
            Action::Copy {
                to, rel, backup, ..
            } => match backup {
                // 复制时覆盖过原件：撤销把备份搬回去，而不是把目标删掉了事。
                Some(backup) => Action::Restore {
                    backup: backup.clone(),
                    base: to.clone(),
                    rel: rel.clone(),
                },
                // 目标原本不存在：撤销就是删掉新复制出来的这一项。
                None => Action::Delete {
                    backup: self.slot(rel),
                    base: to.clone(),
                    rel: rel.clone(),
                },
            },
            Action::Move { from, to, rel } => Action::Move {
                from: to.clone(),
                to: from.clone(),
                rel: rel.clone(),
            },
            Action::MkDir { base, rel } => Action::RmDir {
                base: base.clone(),
                rel: rel.clone(),
            },
            Action::RmDir { base, rel } => Action::MkDir {
                base: base.clone(),
                rel: rel.clone(),
            },
            Action::Rename { base, from, to } => Action::Rename {
                base: base.clone(),
                from: to.clone(),
                to: from.clone(),
            },
            Action::Delete { backup, base, rel } => Action::Restore {
                backup: backup.clone(),
                base: base.clone(),
                rel: rel.clone(),
            },
            Action::Restore { backup, base, rel } => Action::Delete {
                backup: backup.clone(),
                base: base.clone(),
                rel: rel.clone(),
            },
            // 归档步骤不参与「反向动作」：它自带旧 / 新两份快照。
            Action::Archive { .. } => return Err(tr("归档步骤按快照回退")),
        })
    }

    /// 把整个文件按序号备份进临时目录；归档重写与整份覆盖都用它。
    fn snapshot_file(&mut self, path: &Path) -> Result<PathBuf, String> {
        if !path.exists() {
            return Err(trf(format!("{} 不在了", path.display())));
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());
        let target = self.slot(&format!("{name}.bak"));
        std::fs::copy(path, &target)
            .map_err(|err| trf(format!("备份 {} 失败：{err}", path.display())))?;
        Ok(target)
    }

    /// 入栈：新动作会清掉重做分支（和编辑器一致）。
    fn record(&mut self, step: Step) {
        self.steps.push(step);
        self.redo.clear();
        if self.steps.len() > LIMIT {
            self.steps.remove(0);
        }
        self.save();
    }

    /// 备份槽位：进程标记 + 序号 + 打平后的相对路径，重名也不会互相覆盖。
    fn slot(&mut self, rel: &str) -> PathBuf {
        self.seq += 1;
        self.backup_root.join(format!(
            "{}-{}-{}",
            self.tag,
            self.seq,
            rel.replace(['/', '\\'], "_")
        ))
    }

    fn load(&mut self) {
        let Some(path) = self.journal.clone() else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(journal) = serde_json::from_str::<Journal>(&text) else {
            return;
        };
        // 只保留从头开始仍然成立的连续段：中间断一环，后面的路径都不可信。
        self.steps = journal.steps.into_iter().take_while(valid).collect();
        self.redo = journal.redo.into_iter().take_while(valid).collect();
        let seq = self.steps.len() + self.redo.len() + 1;
        self.seq = seq;
    }

    fn save(&self) {
        let Some(path) = self.journal.clone() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let journal = Journal {
            steps: self.steps.clone(),
            redo: self.redo.clone(),
        };
        let Ok(text) = serde_json::to_string(&journal) else {
            return;
        };
        let tmp = path.with_file_name("ops-journal.json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// 账本的位置：和 `session.json` 同一个目录（根目录由 `store::data_base` 按平台给）。
fn journal_file() -> Option<PathBuf> {
    let base = crate::store::data_base()?;
    Some(base.join("fcmp").join("ops-journal.json"))
}

/// 重启后读到的一步还能不能用：两个根目录都还在、备份还在。
fn valid(step: &Step) -> bool {
    match &step.action {
        Action::Copy { from, to, .. } | Action::Move { from, to, .. } => {
            from.exists() && to.exists()
        }
        Action::MkDir { base, .. } | Action::RmDir { base, .. } => base.exists(),
        Action::Rename { base, .. } => base.exists(),
        Action::Delete { backup, base, .. } | Action::Restore { backup, base, .. } => {
            base.exists() && backup.exists()
        }
        Action::Archive { old, to, .. } => old.exists() && to.exists(),
    }
}

/// 文件复制是 `fs::copy`，目录要递归——备份和还原都用它。
/// 后台线程也能用的备份：把 `source` 整份搬进 `slot`（删除的撤销点）。
/// 备份失败就别删 —— 撤销不回来的删除比不删更糟。
pub fn backup_any(source: &Path, slot: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(slot);
    let _ = std::fs::remove_file(slot);
    copy_any(source, slot).map_err(|err| trf(format!("备份失败：{err}")))
}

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

    #[test]
    fn undoing_a_copy_that_overwrote_a_file_brings_the_original_back() {
        let root = sandbox("copy-overwrite");
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("a.txt"), b"new").unwrap();
        std::fs::write(right.join("a.txt"), b"old").unwrap();

        let mut ops = Ops::new();
        ops.copy(&left, &right, "a.txt", "复制").expect("copy");
        assert_eq!(std::fs::read(right.join("a.txt")).unwrap(), b"new");

        // BUG-10：旧实现撤销只是删掉目标，右侧原来的内容永久丢了。
        ops.undo().expect("undo");
        assert_eq!(
            std::fs::read(right.join("a.txt")).unwrap(),
            b"old",
            "撤销要还原被覆盖的原件"
        );
    }

    #[test]
    fn redo_of_an_overwriting_copy_writes_the_source_again() {
        let root = sandbox("copy-overwrite-redo");
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("a.txt"), b"new").unwrap();
        std::fs::write(right.join("a.txt"), b"old").unwrap();

        let mut ops = Ops::new();
        ops.copy(&left, &right, "a.txt", "复制").expect("copy");
        ops.undo().expect("undo");
        ops.redo().expect("redo");
        assert_eq!(std::fs::read(right.join("a.txt")).unwrap(), b"new");
    }
    #[test]
    fn undo_then_redo_puts_the_copy_back() {
        let root = sandbox("redo-copy");
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("a.txt"), b"payload").unwrap();

        let mut ops = Ops::new();
        ops.copy(&left, &right, "a.txt", "复制").expect("copy");
        ops.undo().expect("undo");
        assert!(!right.join("a.txt").exists());
        assert!(ops.can_redo());

        ops.redo().expect("redo");
        assert_eq!(std::fs::read(right.join("a.txt")).unwrap(), b"payload");
    }

    #[test]
    fn redo_of_a_delete_removes_the_file_again() {
        let root = sandbox("redo-delete");
        std::fs::write(root.join("a.txt"), b"payload").unwrap();

        let mut ops = Ops::new();
        ops.delete(&root, "a.txt").expect("delete");
        ops.undo().expect("undo");
        assert!(root.join("a.txt").exists());

        ops.redo().expect("redo");
        assert!(!root.join("a.txt").exists());

        // 备份还在，所以还能再撤销一次。
        ops.undo().expect("undo again");
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"payload");
    }

    #[test]
    fn a_new_action_clears_the_redo_branch() {
        let root = sandbox("redo-clear");
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        let mut ops = Ops::new();
        ops.rename(&root, "a.txt", "b.txt").expect("rename");
        ops.undo().expect("undo");
        assert!(ops.can_redo());

        ops.rename(&root, "a.txt", "c.txt").expect("rename again");
        assert!(!ops.can_redo());
    }

    #[test]
    fn journal_survives_a_restart() {
        let root = sandbox("journal");
        let base = root.join("base");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("a.txt"), b"payload").unwrap();
        let journal = root.join("ops-journal.json");

        let mut ops = Ops::new();
        ops.journal = Some(journal.clone());
        ops.delete(&base, "a.txt").expect("delete");
        assert!(!base.join("a.txt").exists());

        // 模拟重启：同一份账本重新加载。
        let mut again = Ops::new();
        again.journal = Some(journal);
        again.load();
        assert!(again.can_undo());
        again.undo().expect("undo after reload");
        assert_eq!(std::fs::read(base.join("a.txt")).unwrap(), b"payload");
    }

    #[test]
    fn archive_rewrite_undoes_and_redoes_as_a_whole_file() {
        let root = sandbox("archive-undo");
        let archive = root.join("bundle.zip");
        std::fs::write(&archive, b"v1-old-container").unwrap();

        let mut ops = Ops::new();
        ops.note_archive_write(&archive, "保存到 bundle.zip")
            .expect("note");
        // 模拟容器重写完成。
        std::fs::write(&archive, b"v2-new-container").unwrap();
        ops.complete_archive_write(&archive);

        ops.undo().expect("undo");
        assert_eq!(std::fs::read(&archive).unwrap(), b"v1-old-container");
        assert!(ops.can_redo());

        ops.redo().expect("redo");
        assert_eq!(std::fs::read(&archive).unwrap(), b"v2-new-container");
    }

    #[test]
    fn a_failed_archive_write_leaves_no_step_behind() {
        let root = sandbox("archive-fail");
        let archive = root.join("bundle.zip");
        std::fs::write(&archive, b"v1").unwrap();

        let mut ops = Ops::new();
        ops.note_archive_write(&archive, "保存到 bundle.zip")
            .expect("note");
        assert!(ops.can_undo());
        ops.forget_last();
        assert!(!ops.can_undo());
    }
}
