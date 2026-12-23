//! Linux：往用户自己的 `~/.local/share`、`~/.config` 里写菜单文件，不碰系统目录。
//!
//! 各文件管理器各有各的「右键菜单」扩展点，这里一次把主流三套都写上：
//!
//! | 文件管理器 | 位置 | 形态 |
//! | --- | --- | --- |
//! | KDE Dolphin / Konqueror | `~/.local/share/kio/servicemenus/` | `*.desktop`（Service） |
//! | Nemo（Cinnamon / Mint） | `~/.local/share/nemo/actions/` | `*.nss` |
//! | Nautilus（GNOME）/ Caja（MATE） | `.../nautilus/scripts/`、`~/.config/caja/scripts/` | 可执行脚本，子目录成子菜单 |
//!
//! 另外写一个 `applications/fcmp.desktop`，让「用其它程序打开」里也能选到 fcmp。
//! 每样都只写当前用户，`uninstall` 逐个删掉，不动别人的条目。

use super::*;
use std::fs;
use std::path::{Path, PathBuf};

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| home().map(|home| home.join(".local").join("share")))
}

fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| home().map(|home| home.join(".config")))
}

/// 一个要落盘的菜单文件。
struct Entry {
    path: PathBuf,
    body: String,
    /// 脚本要可执行，`.desktop` / `.nss` 不用。
    executable: bool,
    /// 是不是「与左侧比较」那一项：只有它能被 `set_with_visible` 收放。
    hideable: bool,
}

/// 全部条目；`with_visible` 决定「与左侧比较」那一项写不写。
fn entries(exe: &str, with_visible: bool) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let data = match data_home() {
        Some(data) => data,
        None => return out,
    };
    let config = config_home().unwrap_or_else(|| data.clone());

    // KDE：两项各一个文件。
    let kio = data.join("kio").join("servicemenus");
    out.push(Entry {
        path: kio.join("fcmp-pick.desktop"),
        body: kde_service_menu(exe, PICK_LEGEND, "--left"),
        executable: false,
        hideable: false,
    });
    if with_visible {
        out.push(Entry {
            path: kio.join("fcmp-with.desktop"),
            body: kde_service_menu(exe, WITH_LEGEND, "--with"),
            executable: false,
            hideable: true,
        });
    }

    // Nemo：同样的两项。
    let nemo = data.join("nemo").join("actions");
    out.push(Entry {
        path: nemo.join("fcmp-pick.nss"),
        body: nemo_action(exe, PICK_LEGEND, "--left"),
        executable: false,
        hideable: false,
    });
    if with_visible {
        out.push(Entry {
            path: nemo.join("fcmp-with.nss"),
            body: nemo_action(exe, WITH_LEGEND, "--with"),
            executable: false,
            hideable: true,
        });
    }

    // Nautilus / Caja：脚本，`fcmp` 目录在菜单里就是一个子菜单。
    for root in [
        data.join("nautilus").join("scripts"),
        config.join("caja").join("scripts"),
    ] {
        let menu = root.join("fcmp");
        out.push(Entry {
            path: menu.join(PICK_LEGEND),
            body: file_manager_script(exe, PICK_LEGEND, "--left"),
            executable: true,
            hideable: false,
        });
        if with_visible {
            out.push(Entry {
                path: menu.join(WITH_LEGEND),
                body: file_manager_script(exe, WITH_LEGEND, "--with"),
                executable: true,
                hideable: true,
            });
        }
    }

    // 「用其它程序打开」里的候选。
    out.push(Entry {
        path: data.join("applications").join("fcmp.desktop"),
        body: desktop_entry(exe),
        executable: false,
        hideable: false,
    });
    out
}

fn write_entry(entry: &Entry) -> Result<(), String> {
    if let Some(parent) = entry.path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("建目录失败 {}：{err}", parent.display()))?;
    }
    fs::write(&entry.path, entry.body.as_bytes())
        .map_err(|err| format!("写菜单项失败 {}：{err}", entry.path.display()))?;
    if entry.executable {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::Permissions::from_mode(0o755);
            fs::set_permissions(&entry.path, mode)
                .map_err(|err| format!("设可执行位失败 {}：{err}", entry.path.display()))?;
        }
    }
    Ok(())
}

/// 删掉本程序写过的一个文件，顺手清掉空目录。
fn remove_file(path: &Path) {
    let _ = fs::remove_file(path);
    if let Some(parent) = path.parent() {
        // 只删空目录：`scripts/` 里还有别人的脚本时 `remove_dir` 会失败，正好不动。
        let _ = fs::remove_dir(parent);
    }
}

/// 所有可能写过的文件，`uninstall` 用；不看 `with_visible`，两种都删。
fn all_paths() -> Vec<PathBuf> {
    entries(&exe_command(), true)
        .into_iter()
        .map(|entry| entry.path)
        .collect()
}

pub(super) fn install() -> Result<(), String> {
    let exe = exe_command();
    // 装的时候还没有锚点：只写「设为左侧」，第二项等真有锚点再露出来。
    for entry in entries(&exe, false) {
        write_entry(&entry)?;
    }
    remember_label(None);
    Ok(())
}

pub(super) fn uninstall() -> Result<(), String> {
    for path in all_paths() {
        remove_file(&path);
    }
    remember_label(None);
    Ok(())
}

pub(super) fn is_installed() -> bool {
    let Some(data) = data_home() else {
        return false;
    };
    let kde = data.join("kio/servicemenus/fcmp-pick.desktop");
    let nemo = data.join("nemo/actions/fcmp-pick.nss");
    let nautilus = data.join("nautilus/scripts/fcmp").join(PICK_LEGEND);
    kde.exists() || nemo.exists() || nautilus.exists()
}

/// 第二项收放。Linux 这几套菜单都是**文件**，名字就是菜单标题（Nautilus 的脚本更是
/// 直接拿文件名当标题），换标题要连带改名、清旧文件；这一版先维持固定文案，
/// 等确定要在 Linux 上也跟着左侧名字走再补。
pub(super) fn set_anchor(name: Option<&str>, _label: &str) {
    let visible = name.is_some();
    let exe = exe_command();
    for entry in entries(&exe, true)
        .into_iter()
        .filter(|entry| entry.hideable)
    {
        if entry.path.exists() == visible {
            continue;
        }
        if visible {
            let _ = write_entry(&entry);
        } else {
            remove_file(&entry.path);
        }
    }
}
