//! Single-row operations between two folders: delete, copy, move.
//!
//! These act on one path at a time (a file or a whole subtree). Archive
//! members are handled by the GUI layer, which rebuilds the container.

use std::fs;
use std::path::Path;

use serde::Serialize;

/// Counts shared by every row operation, whether it touched a folder or an
/// archive member.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OpResult {
    pub copied_files: usize,
    pub created_dirs: usize,
    pub bytes: u64,
    pub errors: Vec<String>,
}

fn require_dir(base: &Path, what: &str) -> std::io::Result<()> {
    if base.is_dir() {
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("{what} 不是真实目录，无法修改"),
    ))
}

/// Relative paths come from the comparison, but never trust them.
fn safe_rel(rel: &str) -> std::io::Result<()> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains('\\')
        || rel.split('/').any(|part| part == ".." || part.is_empty())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("非法路径：{rel}"),
        ));
    }
    Ok(())
}

/// Delete a file, or a whole directory subtree. Returns how many entries went.
pub fn delete(base: &Path, rel: &str) -> std::io::Result<OpResult> {
    safe_rel(rel)?;
    require_dir(base, "目标")?;
    let path = base.join(rel);

    let mut result = OpResult::default();
    let meta = fs::symlink_metadata(&path)?;
    if meta.is_dir() {
        result.created_dirs += 1;
        count_tree(&path, &mut result)?;
        fs::remove_dir_all(&path)?;
    } else {
        result.copied_files += 1;
        result.bytes += meta.len();
        fs::remove_file(&path)?;
    }
    Ok(result)
}

/// One path component, never a path: renames and new folders stay in the
/// parent the user pointed at.
fn checked_name(new_name: &str) -> std::io::Result<&str> {
    let name = new_name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("非法名称：{new_name}"),
        ));
    }
    Ok(name)
}

/// Create one empty directory under `parent` (empty means the root). The
/// caller supplies only a name, and an existing target is refused.
pub fn create_dir(base: &Path, parent: &str, new_name: &str) -> std::io::Result<String> {
    require_dir(base, "目标")?;
    if !parent.is_empty() {
        safe_rel(parent)?;
        if !base.join(parent).is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("父目录不存在：{parent}"),
            ));
        }
    }
    let name = checked_name(new_name)?;
    let new_rel = if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    };
    let target = base.join(&new_rel);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("目标已存在：{new_rel}"),
        ));
    }
    fs::create_dir(&target)?;
    Ok(new_rel)
}

/// Rename one file or directory within the same parent. The target must not
/// already exist, so a rename can never overwrite another entry by accident.
pub fn rename(base: &Path, rel: &str, new_name: &str) -> std::io::Result<String> {
    safe_rel(rel)?;
    require_dir(base, "目标")?;
    let name = checked_name(new_name)?;
    let parent = rel.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
    let new_rel = if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    };
    if new_rel == rel {
        return Ok(new_rel);
    }
    let source = base.join(rel);
    let target = base.join(&new_rel);
    if fs::symlink_metadata(&source).is_err() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("源不存在：{rel}"),
        ));
    }
    if fs::symlink_metadata(&target).is_ok() {
        // A case-only rename on Windows sees its own target as existing; both
        // names canonicalize to the same file, which is safe to rename.
        let same_file = match (fs::canonicalize(&source), fs::canonicalize(&target)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if !same_file {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("目标已存在：{new_rel}"),
            ));
        }
    }
    fs::rename(&source, &target)?;
    Ok(new_rel)
}

/// Move a file or directory subtree to the operating system's recycle bin.
///
/// The GUI defaults to this; permanent deletion stays available behind an
/// unchecked box. Nothing is counted until the trash call succeeds.
pub fn recycle(base: &Path, rel: &str) -> std::io::Result<OpResult> {
    safe_rel(rel)?;
    require_dir(base, "目标")?;
    let path = base.join(rel);
    let mut result = OpResult::default();
    let meta = fs::symlink_metadata(&path)?;
    if meta.is_dir() {
        result.created_dirs += 1;
        count_tree(&path, &mut result)?;
        trash::delete(&path)
            .map_err(|err| std::io::Error::other(format!("移入回收站失败：{err}")))?;
    } else {
        result.copied_files = 1;
        result.bytes = meta.len();
        trash::delete(&path)
            .map_err(|err| std::io::Error::other(format!("移入回收站失败：{err}")))?;
    }
    Ok(result)
}

/// Copy one entry (and its subtree) onto the other side, overwriting it.
pub fn copy(from: &Path, to: &Path, rel: &str) -> std::io::Result<OpResult> {
    copy_until(from, to, rel, &|| false)
}

/// Same as [`copy`], but `stop` is asked between chunks: once it answers
/// `true` the copy gives up, deletes the half-written file and reports
/// [`std::io::ErrorKind::Interrupted`] – no truncated file is left behind.
///
/// A 2 GB file copied in one `fs::copy` call is uninterruptible, which is why
/// the GUI's "cancel" looked dead until this existed.
pub fn copy_until(
    from: &Path,
    to: &Path,
    rel: &str,
    stop: &dyn Fn() -> bool,
) -> std::io::Result<OpResult> {
    safe_rel(rel)?;
    require_dir(from, "源")?;
    require_dir(to, "目标")?;
    fs::create_dir_all(to)?;

    let source = from.join(rel);
    let target = to.join(rel);
    let mut result = OpResult::default();
    if fs::symlink_metadata(&source)?.is_dir() {
        copy_tree(&source, &target, &mut result, stop)?;
    } else {
        copy_file(&source, &target, &mut result, stop)?;
    }
    Ok(result)
}

/// Copy first, delete second – a failed copy leaves the source untouched.
pub fn move_entry(from: &Path, to: &Path, rel: &str) -> std::io::Result<OpResult> {
    let moved = copy(from, to, rel)?;
    let removed = delete(from, rel)?;
    Ok(OpResult {
        copied_files: moved.copied_files,
        created_dirs: moved.created_dirs,
        bytes: moved.bytes,
        errors: removed.errors.into_iter().chain(moved.errors).collect(),
    })
}

pub(crate) fn copy_tree(
    source: &Path,
    target: &Path,
    result: &mut OpResult,
    stop: &dyn Fn() -> bool,
) -> std::io::Result<()> {
    if !target.exists() {
        fs::create_dir_all(target)?;
        result.created_dirs += 1;
    }
    for entry in fs::read_dir(source)? {
        if stop() {
            return Err(canceled());
        }
        let entry = entry?;
        let name = entry.file_name();
        let child_target = target.join(&name);
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &child_target, result, stop)?;
        } else {
            copy_file(&entry.path(), &child_target, result, stop)?;
        }
    }
    Ok(())
}

fn canceled() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Interrupted, "已取消")
}

pub(crate) fn copy_file(
    source: &Path,
    target: &Path,
    result: &mut OpResult,
    stop: &dyn Fn() -> bool,
) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    // 1 MB 一块：既不至于把大文件复制变成大量小 syscall，也能让「取消」
    // 在两三毫秒内被听见。
    let mut input = fs::File::open(source)?;
    let mut output = fs::File::create(target)?;
    let mut buffer = vec![0u8; 1 << 20];
    let mut bytes = 0u64;
    loop {
        if stop() {
            drop(output);
            let _ = fs::remove_file(target);
            return Err(canceled());
        }
        let read = std::io::Read::read(&mut input, &mut buffer)?;
        if read == 0 {
            break;
        }
        std::io::Write::write_all(&mut output, &buffer[..read])?;
        bytes += read as u64;
    }
    drop(output);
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

fn count_tree(path: &Path, result: &mut OpResult) -> std::io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            result.created_dirs += 1;
            count_tree(&entry.path(), result)?;
        } else {
            result.copied_files += 1;
            result.bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    Ok(())
}
