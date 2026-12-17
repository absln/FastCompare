//! Windows：只写 `HKCU`，不需要管理员权限，也不改系统别的地方。
//!
//! 两个动词挂在文件（`*`）、目录（`Directory`）、驱动器（`Drive`）三类对象上，
//! 「与左侧比较」在还没有锚点时用 `LegacyDisable` 藏起来。

use super::*;
use std::sync::atomic::Ordering;

/// 菜单挂在文件、目录、驱动器三类对象上。
const PARENTS: [&str; 3] = [
    r"Software\Classes\*\shell",
    r"Software\Classes\Directory\shell",
    r"Software\Classes\Drive\shell",
];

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

fn delete_value(key: &str, name: &str) -> bool {
    reg(&[
        "delete".into(),
        key.to_string(),
        "/v".into(),
        name.to_string(),
        "/f".into(),
    ])
}

pub(super) fn install() -> Result<(), String> {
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
    remember_with_state(false);
    Ok(())
}

pub(super) fn uninstall() -> Result<(), String> {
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

pub(super) fn is_installed() -> bool {
    exists(&format!(r"HKCU\{}\fcmp", PARENTS[1]))
}

pub(super) fn set_with_visible(visible: bool) {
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
