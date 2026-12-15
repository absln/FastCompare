//! 资源管理器右键菜单：只写 `HKCU`，不需要管理员权限，也不改系统其它地方。
//!
//! 两个动词：
//! - 「用 fcmp 设为左侧比较项」→ `--left "<路径>"`
//! - 「与 fcmp 左侧比较项比较」→ `--with "<路径>"`
//!
//! 第二个动词在没有左侧锚点时没意义，用 `LegacyDisable` 隐藏它，
//! 埋下锚点（或在界面里选了「选为左侧比较」）再放出来。

use std::sync::atomic::{AtomicI8, Ordering};

/// 菜单挂在文件、目录、驱动器三类对象上。
const PARENTS: [&str; 3] = [
    r"Software\Classes\*\shell",
    r"Software\Classes\Directory\shell",
    r"Software\Classes\Drive\shell",
];

pub const PICK_LEGEND: &str = "用 fcmp 设为左侧比较项";
pub const WITH_LEGEND: &str = "与 fcmp 左侧比较项比较";

/// 上一次调用 `set_with_visible` 的状态：-1 未知，0 隐藏，1 显示。
static WITH_STATE: AtomicI8 = AtomicI8::new(-1);

fn exe_command() -> String {
    std::env::current_exe()
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|_| "fcmp-gpui.exe".to_string())
}

#[cfg(windows)]
fn reg(args: &[String]) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("reg.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn reg(_args: &[String]) -> bool {
    false
}

fn add(key: &str, name: Option<&str>, value: &str) -> bool {
    let mut args: Vec<String> = vec!["add".into(), key.to_string()];
    match name {
        Some(name) => args.extend(["/v".into(), name.to_string()]),
        None => args.push("/ve".into()),
    }
    args.extend([
        "/t".into(),
        "REG_SZ".into(),
        "/d".into(),
        value.to_string(),
        "/f".into(),
    ]);
    reg(&args)
}

fn delete(key: &str) -> bool {
    reg(&["delete".into(), key.to_string(), "/f".into()])
}

fn exists(key: &str) -> bool {
    reg(&["query".into(), key.to_string()])
}

/// 装好右键菜单；重复调用只会覆盖同样的值。
pub fn install() -> Result<(), String> {
    let exe = exe_command();
    for parent in PARENTS {
        let pick = format!(r"HKCU\{parent}\fcmp");
        let with = format!(r"HKCU\{parent}\fcmp.with");
        let ok = add(&pick, None, PICK_LEGEND)
            && add(
                &format!(r"{pick}\command"),
                None,
                &format!("\"{exe}\" --left \"%1\""),
            )
            && add(&with, None, WITH_LEGEND)
            && add(
                &format!(r"{with}\command"),
                None,
                &format!("\"{exe}\" --with \"%1\""),
            );
        if !ok {
            return Err(format!("写注册表失败：{pick}"));
        }
        // 刚装上时还没有左侧锚点，先把「与左侧比较」藏起来。
        add(&with, Some("LegacyDisable"), "");
    }
    WITH_STATE.store(0, Ordering::Relaxed);
    Ok(())
}

/// 从资源管理器里去掉这两项（本程序写过的键一并删掉）。
pub fn uninstall() -> Result<(), String> {
    for parent in PARENTS {
        let pick = format!(r"HKCU\{parent}\fcmp");
        let with = format!(r"HKCU\{parent}\fcmp.with");
        // 先删动词子键再删父键，免得留下空的 command。
        delete(&format!(r"{pick}\command"));
        delete(&pick);
        delete(&format!(r"{with}\command"));
        delete(&with);
    }
    WITH_STATE.store(-1, Ordering::Relaxed);
    Ok(())
}

/// 菜单是否已经装上（看「设为左侧」那一项在不在）。
pub fn is_installed() -> bool {
    exists(&format!(r"HKCU\{}\fcmp", PARENTS[1]))
}

/// 「与左侧比较」只在真的有左侧锚点时露出来；状态没变就不碰注册表。
pub fn set_with_visible(visible: bool) {
    let want: i8 = if visible { 1 } else { 0 };
    if WITH_STATE.load(Ordering::Relaxed) == want {
        return;
    }
    WITH_STATE.store(want, Ordering::Relaxed);
    for parent in PARENTS {
        let with = format!(r"HKCU\{parent}\fcmp.with");
        // 键不存在（没装菜单）就别往里写值，否则会凭空造出半截菜单项。
        if !exists(&with) {
            continue;
        }
        if visible {
            delete_value(&with, "LegacyDisable");
        } else {
            add(&with, Some("LegacyDisable"), "");
        }
    }
}

fn delete_value(key: &str, name: &str) -> bool {
    reg(&[
        "delete".into(),
        key.to_string(),
        "/v".into(),
        name.to_string(),
        "/f".into(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legends_name_both_verbs() {
        assert!(PICK_LEGEND.contains("左侧"));
        assert!(WITH_LEGEND.contains("左侧"));
    }

    #[test]
    fn the_command_line_has_the_verb_and_the_placeholder() {
        let exe = exe_command();
        let line = format!("\"{exe}\" --left \"%1\"");
        assert!(line.ends_with("--left \"%1\""));
        assert!(line.starts_with('"'));
    }
}
