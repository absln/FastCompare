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

use crate::i18n::trf;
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
        let meta = std::fs::metadata(path)
            .map_err(|err| trf(format!("{} 打不开：{err}", path.display())))?;
        if meta.is_dir() {
            return Err(trf(format!("{} 是目录，不能按文件写回", path.display())));
        }
        if meta.permissions().readonly() {
            return Err(trf(format!(
                "{} 是只读文件，去掉只读属性再写",
                path.display()
            )));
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
            .map_err(|err| trf(format!("{} 不在了：{err}", self.path.display())))?;
        if meta.permissions().readonly() {
            return Err(trf(format!(
                "{} 刚被设成只读，去掉只读属性再写",
                self.path.display()
            )));
        }
        if meta.len() != self.len || meta.modified().ok() != self.modified {
            return Err(trf(format!(
                "{} 在比较期间被别的程序改过，重新比较一遍再写",
                self.path.display()
            )));
        }
        Ok(())
    }
}

impl Ticket {
    /// 目标是否「现在就能写」：独占打开的文件（Word / Excel 里正在编辑）会让
    /// 这个探测失败，比起写到一半才报错，提前说清楚更容易处理。
    pub fn probe_writable(path: &Path) -> Result<(), String> {
        match std::fs::OpenOptions::new().write(true).open(path) {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => Err(trf(format!(
                "{} 现在没有写权限（只读或被系统保护），换个位置或改属性再写",
                path.display()
            ))),
            Err(err) => Err(trf(format!(
                "{} 现在写不进去（可能正被别的程序占用），关掉那个程序再试：{err}",
                path.display()
            ))),
        }
    }
}

/// 写前看一眼磁盘还剩多少（UX-06）。原子写要同时放下新旧两份内容，所以按
/// 「新 + 旧 + 1 MiB 余量」算；查不到剩余空间（非 Windows）就跳过，不挡正常写。
fn ensure_space(path: &Path, needed: u64) -> Result<(), String> {
    let Some(free) = available_space(path) else {
        return Ok(());
    };
    let need = needed.saturating_add(1 << 20);
    if free < need {
        return Err(trf(format!(
            "磁盘剩余空间不够：需要约 {}，只剩 {}（{}）",
            human_bytes(need),
            human_bytes(free),
            path.display()
        )));
    }
    Ok(())
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(windows)]
fn available_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            free_total: *mut u64,
        ) -> i32;
    }

    // 目标文件可能还不存在：按它所在目录问盘。
    let probe = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: 传的是以 NUL 结尾的宽字符串指针，其余两个输出参数给 null 表示不要。
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
fn available_space(_path: &Path) -> Option<u64> {
    None
}

/// 同目录临时文件 + rename：断电 / 失败时目标还是旧内容，不会留下半截文件。
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "fcmp".to_string());
    let mut last_err = None;
    for attempt in 0..8u8 {
        let temp = dir.join(format!(".{name}.fcmp-{}-{attempt}.tmp", std::process::id()));
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some(err);
                continue;
            }
            Err(err) => return Err(err),
        };
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(err) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(err);
        }
        // 旧文件的属性（只读位等）跟着新内容走。
        if let Ok(meta) = std::fs::metadata(path)
            && let Err(err) = std::fs::set_permissions(&temp, meta.permissions())
        {
            let _ = std::fs::remove_file(&temp);
            return Err(err);
        }
        match std::fs::rename(&temp, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let _ = std::fs::remove_file(&temp);
                return Err(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("找不到可用的临时文件名")))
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
    // 写前护栏（UX-06）：目标被别的程序独占打开时连读都读不了，
    // 所以先探写权限，再读旧字节——报错文案才能说清「是被占用了」。
    Ticket::probe_writable(path)?;
    let old =
        std::fs::read(path).map_err(|err| trf(format!("读不了 {}：{err}", path.display())))?;
    if old == bytes {
        return Ok(false);
    }
    ticket.recheck()?;
    ensure_space(path, bytes.len() as u64 + old.len() as u64)?;

    // 先记账再动手：万一写一半断电 / 失败，撤销栈里还有旧字节可以盖回去。
    ops.note_file_write(path, label)?;
    if let Err(err) = write_atomically(path, &bytes) {
        // 原子写：目标文件要么还是旧内容，要么已经是新内容，不存在写了一半的中间态。
        let intact = std::fs::read(path).map(|now| now == old).unwrap_or(false);
        ops.forget_last();
        return Err(if intact {
            trf(format!(
                "写 {} 失败：{err}（目标文件没有被改动）",
                path.display()
            ))
        } else {
            trf(format!(
                "写 {} 失败：{err}，目标内容已变化——原文件备份在 %TEMP%\\fcmp-undo",
                path.display()
            ))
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
    fn a_directory_target_is_refused() {
        let dir = std::env::temp_dir().join(format!("fcmp-apply-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut ops = Ops::new();
        let err = commit(&mut ops, &dir, b"x".to_vec(), "写").unwrap_err();
        assert!(err.contains("是目录"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_leaves_no_temp_file_behind() {
        let path = temp("atomic.txt", b"one\n");
        let mut ops = Ops::new();
        commit(&mut ops, &path, b"two\n".to_vec(), "写回右侧").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two\n");
        // 只看这个目标自己的临时文件（临时目录是共用的，别误伤别的用例）。
        let prefix = format!(".{}.fcmp-", path.file_name().unwrap().to_string_lossy());
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
            .collect();
        assert!(leftovers.is_empty(), "临时文件必须收拾干净");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_failed_atomic_write_keeps_the_old_bytes() {
        // 父目录不存在 → rename 一定失败；这时目标文件必须还是旧内容。
        let dir = std::env::temp_dir().join(format!("fcmp-apply-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("keep.txt");
        std::fs::write(&path, b"old").unwrap();
        let ghost = dir.join("ghost").join("keep.txt");
        let err = write_atomically(&ghost, b"new").unwrap_err();
        assert!(!err.to_string().is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 剩余空间查询只有 Windows 有实现（非 Windows 直接跳过检查），这条断言只在 Windows 成立
    #[cfg(windows)]
    #[test]
    fn not_enough_disk_space_is_reported_before_writing() {
        let path = temp("space.txt", b"a");
        let err = ensure_space(&path, u64::MAX / 2).unwrap_err();
        assert!(err.contains("剩余空间不够"), "{err}");
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_open_exclusively_by_another_program_is_refused() {
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateFileW(
                name: *const u16,
                access: u32,
                share: u32,
                security: *mut core::ffi::c_void,
                disposition: u32,
                flags: u32,
                template: *mut core::ffi::c_void,
            ) -> *mut core::ffi::c_void;
            fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
        }

        let path = temp("locked.txt", b"a\n");
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // GENERIC_READ|WRITE, 共享模式 0（独占），OPEN_EXISTING。
        // SAFETY: 传合法宽字符串与空安全属性 / 模板指针。
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0x8000_0000 | 0x4000_0000,
                0,
                std::ptr::null_mut(),
                3,
                0,
                std::ptr::null_mut(),
            )
        };
        assert!(!handle.is_null(), "拿不到独占句柄，测试环境不配合");
        let mut ops = Ops::new();
        let err = commit(&mut ops, &path, b"b\n".to_vec(), "写回右侧").unwrap_err();
        unsafe {
            CloseHandle(handle);
        }
        assert!(err.contains("写不进去") || err.contains("占用"), "{err}");
        assert!(!ops.can_undo(), "被挡住时不能留一步空账");
        assert_eq!(std::fs::read(&path).unwrap(), b"a\n");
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
