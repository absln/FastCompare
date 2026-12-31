//! Small path helpers shared by the tree walkers.
//!
//! Two Windows realities shape this module:
//!
//! * `CreateFile`/`FindFirstFile` reject paths longer than `MAX_PATH` unless the
//!   path is handed over as `\\?\C:\...`. A generated folder can easily be
//!   deeper than that, and the walker has to keep working instead of failing
//!   with "path not found".
//! * A tree can be arbitrarily deep. Recursion depth therefore needs a hard
//!   ceiling: a runaway 3000-level folder used to overflow the stack and kill
//!   the process. `MAX_DEPTH` turns that into "stop here, mark it".

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// How many levels below the root a walk descends. Real projects stay well
/// under 40; 128 leaves room for generated trees while keeping every recursive
/// helper far away from the stack limit.
pub const MAX_DEPTH: usize = 128;

/// The path as the OS wants it: `\\?\`-prefixed when it is long enough that the
/// Win32 layer would otherwise refuse it.
pub fn for_fs(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if path.is_absolute() && text.len() > 240 && !text.starts_with(r"\\?\") {
            let normalized = text.replace('/', r"\");
            return PathBuf::from(format!(r"\\?\{normalized}"));
        }
    }
    path.to_path_buf()
}

/// One directory listing, sorted by name, opened through [`for_fs`] so long
/// paths work. Entries that cannot be read are skipped rather than fatal.
pub fn read_sorted(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    let mut listing: Vec<_> = fs::read_dir(for_fs(dir))?.flatten().collect();
    listing.sort_by_key(|e| e.file_name());
    Ok(listing)
}

/// Strip the `\\?\` prefix again so paths shown in the UI stay readable.
pub fn for_display(path: &Path) -> String {
    let text = path.to_string_lossy().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) => rest.to_string(),
        None => text,
    }
}

/// 毫秒时间戳 → `2026-12-09 18:40`，目录视图的「修改时间」列用。
pub fn fmt_mtime(ms: i64) -> String {
    match chrono::DateTime::from_timestamp_millis(ms) {
        Some(at) => at
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
        None => String::new(),
    }
}

/// 秒级时间戳 → `2026-12-09 18:40:05`，日志这类要精确到秒的地方用。
pub fn clock(secs: i64) -> String {
    match chrono::DateTime::from_timestamp(secs, 0) {
        Some(at) => at
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        None => String::new(),
    }
}

/// 当前 epoch 秒。
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|dur| dur.as_secs() as i64)
        .unwrap_or(0)
}

/// 本机日期分组名：今天 / 昨天 / `2026-12-13`。`secs` 与 `now` 都是 epoch 秒。
///
/// 会话列表按天分桶用这个，跨时区/夏令时交给 chrono 的本地时区算，不做手工 ±86400。
pub fn day_label(secs: i64, now: i64) -> String {
    let Some(at) = chrono::DateTime::from_timestamp(secs, 0) else {
        return String::new();
    };
    let Some(current) = chrono::DateTime::from_timestamp(now, 0) else {
        return String::new();
    };
    let at = at.with_timezone(&chrono::Local);
    let today = current.with_timezone(&chrono::Local).date_naive();
    let day = at.date_naive();
    if day == today {
        "今天".to_string()
    } else if Some(day) == today.pred_opt() {
        "昨天".to_string()
    } else {
        day.format("%Y-%m-%d").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_paths_are_left_alone() {
        let path = Path::new(r"C:\windows\system32");
        assert_eq!(for_fs(path), path);
        assert_eq!(for_display(path), r"C:\windows\system32");
    }

    #[cfg(windows)]
    #[test]
    fn long_paths_get_the_verbatim_prefix_once() {
        let deep = format!(r"C:\{}{}", "d".repeat(300), r"\x.txt");
        let prefixed = for_fs(Path::new(&deep));
        assert_eq!(prefixed.to_string_lossy(), format!(r"\\?\{deep}"));
        assert_eq!(for_fs(&prefixed), prefixed);
        assert_eq!(for_display(&prefixed), deep);
    }
}
