//! macOS：在 `~/Library/Services` 里放两个 Quick Action（Automator 的 workflow 包），
//! 再用 `pbs -update` 让访达立刻刷新「服务」菜单。
//!
//! workflow 包是「目录 + 两份 plist」：
//! - `Contents/Info.plist` 声明这是一个服务，作用于访达里的文件 / 目录；
//! - `Contents/document.wflow` 是那个「运行 Shell 脚本」动作，`$1` 就是选中的路径。
//!
//! 两项都靠文件在不在控制：「与左侧比较」没锚点时先把那个包删掉。

use super::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PICK_BUNDLE: &str = "fcmp 设为左侧比较项.workflow";
const WITH_BUNDLE: &str = "fcmp 与左侧比较项比较.workflow";

fn services_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library").join("Services"))
}

fn bundle_path(name: &str) -> Option<PathBuf> {
    services_dir().map(|dir| dir.join(name))
}

/// 写一个 workflow 包：先删旧的再整份写，避免半新半旧。
fn write_bundle(
    dir: &Path,
    bundle_id: &str,
    legend: &str,
    exe: &str,
    verb: &str,
) -> Result<(), String> {
    let contents = dir.join("Contents");
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(&contents)
        .map_err(|err| format!("建目录失败 {}：{err}", contents.display()))?;
    fs::write(
        contents.join("Info.plist"),
        macos_info_plist(bundle_id, legend).as_bytes(),
    )
    .map_err(|err| format!("写 Info.plist 失败：{err}"))?;
    fs::write(
        contents.join("document.wflow"),
        macos_workflow(exe, verb).as_bytes(),
    )
    .map_err(|err| format!("写 document.wflow 失败：{err}"))?;
    Ok(())
}

/// 让 LaunchServices 重新扫一遍服务目录；扫不到也不影响已经写好的包。
fn refresh_services() {
    for tool in [
        "/System/Library/CoreServices/pbs",
        "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
    ] {
        if !Path::new(tool).exists() {
            continue;
        }
        let args: &[&str] = if tool.ends_with("pbs") {
            &["-update"]
        } else {
            &["-f"]
        };
        let _ = Command::new(tool)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        break;
    }
}

pub(super) fn install() -> Result<(), String> {
    let dir = services_dir().ok_or("找不到 HOME，装不了服务菜单")?;
    let exe = exe_command();
    let pick = dir.join(PICK_BUNDLE);
    write_bundle(&pick, "com.fcmp.pick-left", PICK_LEGEND, &exe, "--left")?;
    // 还没锚点：第二项不写，菜单里就不会出现。
    let _ = fs::remove_dir_all(dir.join(WITH_BUNDLE));
    remember_label(None);
    refresh_services();
    Ok(())
}

pub(super) fn uninstall() -> Result<(), String> {
    let dir = services_dir().ok_or("找不到 HOME，卸不了服务菜单")?;
    let _ = fs::remove_dir_all(dir.join(PICK_BUNDLE));
    let _ = fs::remove_dir_all(dir.join(WITH_BUNDLE));
    remember_label(None);
    refresh_services();
    Ok(())
}

pub(super) fn is_installed() -> bool {
    bundle_path(PICK_BUNDLE)
        .map(|dir| dir.join("Contents").join("document.wflow").exists())
        .unwrap_or(false)
}

/// 第二项收放。访达的 Quick Action 是一整个 bundle，标题写在 `Info.plist` 里、
/// 换标题要重写包 + `pbs -update`；这一版先维持固定文案，等确定要在 macOS 上也
/// 跟着左侧名字走再补。
pub(super) fn set_anchor(name: Option<&str>, _label: &str) {
    let Some(dir) = services_dir() else {
        return;
    };
    let with = dir.join(WITH_BUNDLE);
    if name.is_some() {
        let _ = write_bundle(
            &with,
            "com.fcmp.compare-with-left",
            WITH_LEGEND,
            &exe_command(),
            "--with",
        );
    } else {
        let _ = fs::remove_dir_all(&with);
    }
    refresh_services();
}
