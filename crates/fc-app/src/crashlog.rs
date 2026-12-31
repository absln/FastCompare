//! 出错留痕（R9）：启动记一行、崩了记一条，落到 `<数据目录>/logs/app.log`；
//! 「关于」页有一行直接把那个目录打开，用户报障不用再靠截图猜。

use std::io::Write;
use std::path::PathBuf;

/// 日志目录：跟会话、书签同一处数据目录下的 `logs`。
pub fn dir() -> PathBuf {
    crate::store::app_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("logs")
}

/// 装 panic 钩子：先把这一条落盘，再交给原来的钩子（控制台输出、退出码都不变）。
pub fn install() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        note(&format!("panic: {info}"));
        prev(info);
    }));
}

/// 追加一行（自带时间）。写不进去就算了 —— 留痕不该反过来把程序带下去。
pub fn note(line: &str) {
    let _ = append(line);
}

fn append(line: &str) -> std::io::Result<()> {
    let dir = dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("app.log");
    // 超过 1 MB 换一份旧的：日志是排障用的，不该无限长。
    if std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0) > 1 << 20 {
        let _ = std::fs::rename(&path, dir.join("app.old.log"));
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(
        file,
        "{} {}",
        fc_core::fsutil::clock(fc_core::fsutil::now_secs()),
        line
    )
}
