//! 其它平台（FreeBSD 等）：还没有对应的文件管理器集成，明确报出来，
//! 不要假装装上了。

use super::*;

pub(super) fn install() -> Result<(), String> {
    Err("这个平台的右键菜单还没有接：现在支持 Windows / Linux / macOS".into())
}

pub(super) fn uninstall() -> Result<(), String> {
    Ok(())
}

pub(super) fn is_installed() -> bool {
    false
}

pub(super) fn set_with_visible(_visible: bool) {}
