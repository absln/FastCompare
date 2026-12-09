//! One-way, additive synchronisation between two folders.
//!
//! Deliberately conservative: nothing is ever deleted. A plan only contains
//! "copy this file", "create this folder" and "update this file". Anything that
//! exists only on the target side, or differs in a way that cannot be resolved
//! automatically (a folder on one side, a file on the other), is reported as a
//! skip so the user sees it instead of silently losing data.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::dirdiff::{DirReport, Status};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    LeftToRight,
    RightToLeft,
}

impl Direction {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "l2r" => Some(Self::LeftToRight),
            "r2l" => Some(Self::RightToLeft),
            _ => None,
        }
    }

    pub fn reversed(self) -> Self {
        match self {
            Self::LeftToRight => Self::RightToLeft,
            Self::RightToLeft => Self::LeftToRight,
        }
    }

    pub fn label(self, left: &Path, right: &Path) -> String {
        let (from, to) = match self {
            Self::LeftToRight => (left, right),
            Self::RightToLeft => (right, left),
        };
        format!("{} → {}", from.display(), to.display())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    /// Target lacks it entirely.
    Create,
    /// Both exist, contents differ: the source version wins.
    Overwrite,
    /// Nothing to do, but worth showing (target-only, type clash, time only).
    Skip,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncAction {
    pub rel: String,
    pub is_dir: bool,
    pub state: SyncState,
    /// Bytes transferred, or of the source file when it is a single file.
    pub bytes: u64,
    /// Rows folded into a subtree copy.
    pub subtree: usize,
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncPlan {
    pub actions: Vec<SyncAction>,
    pub creates: usize,
    pub overwrites: usize,
    pub skipped: usize,
    pub dirs: usize,
    pub bytes: u64,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncResult {
    pub copied_files: usize,
    pub created_dirs: usize,
    pub bytes: u64,
    pub errors: Vec<String>,
}

/// Work out what would move, without touching the disk.
pub fn plan(report: &DirReport, direction: Direction) -> SyncPlan {
    let mut plan = SyncPlan {
        from: match direction {
            Direction::LeftToRight => report.left_label.clone(),
            Direction::RightToLeft => report.right_label.clone(),
        },
        to: match direction {
            Direction::LeftToRight => report.right_label.clone(),
            Direction::RightToLeft => report.left_label.clone(),
        },
        ..Default::default()
    };

    for entry in &report.entries {
        let (status, source_size) = match direction {
            Direction::LeftToRight => (entry.status, entry.left_size),
            Direction::RightToLeft => (entry.status, entry.right_size),
        };

        match status {
            Status::Same => {
                if entry.minor {
                    plan.push(SyncAction {
                        rel: entry.rel.clone(),
                        is_dir: entry.is_dir,
                        state: SyncState::Skip,
                        bytes: source_size.unwrap_or(0),
                        subtree: 0,
                        note: "内容一致，仅时间不同".to_string(),
                    });
                }
            }
            Status::LeftOnly | Status::RightOnly => {
                // The side "only" refers to is always the source when it matches
                // the requested direction; otherwise the item lives on the
                // target and is kept as it is.
                let is_source = matches!(
                    (direction, status),
                    (Direction::LeftToRight, Status::LeftOnly)
                        | (Direction::RightToLeft, Status::RightOnly)
                );
                if is_source {
                    plan.push(SyncAction {
                        rel: entry.rel.clone(),
                        is_dir: entry.is_dir,
                        state: SyncState::Create,
                        bytes: source_size.unwrap_or(0),
                        subtree: entry.collapsed,
                        note: if entry.is_dir && entry.collapsed > 0 {
                            format!("整棵子树，{} 项", entry.collapsed)
                        } else {
                            "目标侧缺失".to_string()
                        },
                    });
                } else {
                    plan.push(SyncAction {
                        rel: entry.rel.clone(),
                        is_dir: entry.is_dir,
                        state: SyncState::Skip,
                        bytes: source_size.unwrap_or(0),
                        subtree: entry.collapsed,
                        note: "仅目标侧存在，保留".to_string(),
                    });
                }
            }
            Status::Different => {
                if entry.kind_mismatch {
                    plan.push(SyncAction {
                        rel: entry.rel.clone(),
                        is_dir: entry.is_dir,
                        state: SyncState::Skip,
                        bytes: source_size.unwrap_or(0),
                        subtree: 0,
                        note: "一侧是目录、另一侧是文件，需人工处理".to_string(),
                    });
                } else if entry.is_dir {
                    // A differing folder is just a container; its children are
                    // listed individually.
                } else {
                    plan.push(SyncAction {
                        rel: entry.rel.clone(),
                        is_dir: false,
                        state: SyncState::Overwrite,
                        bytes: source_size.unwrap_or(0),
                        subtree: 0,
                        note: "内容不同，以源侧覆盖".to_string(),
                    });
                }
            }
        }
    }

    for action in &plan.actions {
        match action.state {
            SyncState::Create => {
                plan.creates += 1;
                if action.is_dir {
                    plan.dirs += 1;
                } else {
                    plan.bytes += action.bytes;
                }
            }
            SyncState::Overwrite => {
                plan.overwrites += 1;
                plan.bytes += action.bytes;
            }
            SyncState::Skip => plan.skipped += 1,
        }
    }
    // Shallow paths first, so parents exist before their children are copied.
    plan.actions
        .sort_by_key(|a| a.rel.matches('/').count());
    plan
}

impl SyncPlan {
    fn push(&mut self, action: SyncAction) {
        self.actions.push(action);
    }

    pub fn actionable(&self) -> usize {
        self.creates + self.overwrites
    }
}

/// Carry out the plan. `from` / `to` must be real folders: archives are read
/// only, and pretending otherwise would fail halfway through.
pub fn apply(from: &Path, to: &Path, plan: &SyncPlan) -> std::io::Result<SyncResult> {
    if !from.is_dir() || !to.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "同步只在两个真实目录之间进行；归档是只读的".to_string(),
        ));
    }
    fs::create_dir_all(to)?;

    let mut result = SyncResult::default();
    for action in &plan.actions {
        if action.state == SyncState::Skip {
            continue;
        }
        let source = from.join(&action.rel);
        let target = to.join(&action.rel);
        if action.is_dir {
            if let Err(err) = copy_tree(&source, &target, &mut result) {
                result.errors.push(format!("{}: {err}", action.rel));
            }
        } else if let Err(err) = copy_file(&source, &target, &mut result) {
            result.errors.push(format!("{}: {err}", action.rel));
        }
    }
    Ok(result)
}

pub(crate) fn copy_tree(source: &Path, target: &Path, result: &mut SyncResult) -> std::io::Result<()> {
    if !target.exists() {
        fs::create_dir_all(target)?;
        result.created_dirs += 1;
    }
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let child_target = target.join(&name);
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &child_target, result)?;
        } else {
            copy_file(&entry.path(), &child_target, result)?;
        }
    }
    Ok(())
}

pub(crate) fn copy_file(source: &Path, target: &Path, result: &mut SyncResult) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    let bytes = fs::copy(source, target)?;
    result.copied_files += 1;
    result.bytes += bytes;

    // Timestamps travel with the bytes: otherwise every copied file would
    // immediately show up as a "minor difference" on the next comparison.
    if let Ok(meta) = fs::metadata(source) {
        if let Ok(mtime) = meta.modified() {
            let _ = filetime::set_file_mtime(target, filetime::FileTime::from_system_time(mtime));
        }
    }
    Ok(())
}

/// Convenience wrapper used by both the GUI and future CLI flags.
pub fn sync_paths(
    left: &Path,
    right: &Path,
    direction: Direction,
    dry_run: bool,
) -> std::io::Result<(SyncPlan, Option<SyncResult>)> {
    let report = crate::dirdiff::compare_dirs(left, right, &crate::dirdiff::DirOptions::plain())?;
    let plan = plan(&report, direction);
    if dry_run {
        return Ok((plan, None));
    }
    let (from, to): (PathBuf, PathBuf) = match direction {
        Direction::LeftToRight => (left.to_path_buf(), right.to_path_buf()),
        Direction::RightToLeft => (right.to_path_buf(), left.to_path_buf()),
    };
    let result = apply(&from, &to, &plan)?;
    Ok((plan, Some(result)))
}
