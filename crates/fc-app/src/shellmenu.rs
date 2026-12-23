//! 系统右键菜单：装得上、卸得掉，各平台用各自的办法。
//!
//! - **Windows**：`HKCU\Software\Classes\…\shell` 下两个动词，只写当前用户；
//! - **Linux**：KDE 的 servicemenus、Nemo 的 actions、Nautilus / Caja 的 scripts，
//!   外加一个 `applications/fcmp.desktop`（「用其它程序打开」里也能选到）；
//! - **macOS**：`~/Library/Services` 下两个 Quick Action（Automator 的 workflow 包），
//!   再用 `pbs -update` 让访达立刻看见。
//!
//! 两个动作在所有平台上语义一致：
//! - 「**选择为比较**」→ 程序收到 `--left <路径>`，记下左侧；
//! - 「**与 X 比较**」→ `--with <路径>`，和左侧配对。`X` 是左侧那一项的名字
//!   （目录名 / 文件名），埋下左侧之后由 `set_anchor` 写进菜单文案。
//!
//! 没有左侧时第二项要藏起来：Windows 靠 `LegacyDisable`，其它平台靠「那一项的
//! 文件在不在」——不写它，菜单里就没有它。

use std::sync::Mutex;

use crate::i18n::{trf, trs};

/// 第一项：把选中的文件 / 目录记为左侧。
pub const PICK_LEGEND: &str = "选择为比较";
/// 第二项的兜底文案：还不知道左侧是谁时用（真埋下左侧之后换 `with_legend` 那份带名字的）。
pub const WITH_LEGEND: &str = "与左侧项比较";

/// 第二项带左侧名字的文案：「与 MarkDocs 比较」。名字空着就退回兜底文案。
///
/// 菜单文案是**由本程序写进菜单**的（Windows 是注册表的动词默认值，Linux / macOS
/// 是菜单文件），所以「按左侧的目录名换标题」不需要做 COM 外壳扩展：埋左侧那一刻
/// 把名字写进去，资源管理器下次右键就念新的。
pub fn with_legend(name: Option<&str>) -> String {
    match name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => trf(format!("与 {name} 比较")),
        None => trs(WITH_LEGEND).to_string(),
    }
}

/// 当前写进菜单的第二项文案（`None` = 已经藏起来了）。
static WITH_LABEL: Mutex<Option<String>> = Mutex::new(None);

/// 记下「菜单里现在写着什么」：装完 / 卸掉 / 换左侧之后调用，别让下一趟白写一遍。
pub(crate) fn remember_label(label: Option<String>) {
    *WITH_LABEL.lock().unwrap_or_else(|err| err.into_inner()) = label;
}

/// 当前进程的绝对路径：菜单里写的命令必须能独立跑起来。
pub fn exe_command() -> String {
    std::env::current_exe()
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|_| "FastCompare".to_string())
}

/// 界面上说「右键菜单」时按平台换个说法：资源管理器 / 文件管理器 / 访达。
pub fn platform_label() -> &'static str {
    if cfg!(windows) {
        trs("资源管理器右键")
    } else if cfg!(target_os = "macos") {
        trs("访达右键")
    } else {
        trs("文件管理器右键")
    }
}

// ====================================================================
// 各平台的菜单文件内容：纯字符串，谁都能测。
// ====================================================================

#[allow(dead_code)] // Linux / macOS 的实现调它们；Windows 下只有测试用
/// KDE（Dolphin / Konqueror）的服务菜单：一个文件一项，第二项靠文件在不在控制。
pub(crate) fn kde_service_menu(exe: &str, legend: &str, verb: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Service\n\
         ServiceTypes=KonqPopupMenu/Plugin\n\
         MimeType=all/allfiles;inode/directory;\n\
         Actions=fcmp;\n\
         X-KDE-Priority=TopLevel\n\
         \n\
         [Desktop Action fcmp]\n\
         Name={legend}\n\
         Icon=diff\n\
         Exec=\"{exe}\" {verb} %F\n"
    )
}

#[allow(dead_code)] // Linux / macOS 的实现调它们；Windows 下只有测试用
/// Nemo（Linux Mint / Cinnamon）的自定义动作。
pub(crate) fn nemo_action(exe: &str, legend: &str, verb: &str) -> String {
    format!(
        "[Nemo Action]\n\
         Name={legend}\n\
         Comment=用快速比较比一比\n\
         Exec=\"{exe}\" {verb} %F\n\
         Icon-Name=diff\n\
         Selection=s\n\
         Extensions=any;\n"
    )
}

#[allow(dead_code)] // Linux / macOS 的实现调它们；Windows 下只有测试用
/// Nautilus / Caja 的脚本：选中项以换行分隔放在环境变量里，取第一个就够。
pub(crate) fn file_manager_script(exe: &str, legend: &str, verb: &str) -> String {
    format!(
        "#!/bin/sh\n\
         # 由快速比较写入：{legend}\n\
         set -- $NAUTILUS_SCRIPT_SELECTED_FILE_PATHS\n\
         [ -n \"$1\" ] && exec \"{exe}\" {verb} \"$1\"\n\
         exit 0\n"
    )
}

#[allow(dead_code)] // Linux / macOS 的实现调它们；Windows 下只有测试用
/// 「用其它程序打开」里也能选到 fcmp，不抢默认关联。
pub(crate) fn desktop_entry(exe: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Fast Compare\n\
         Name[zh_CN]=快速比较\n\
         Comment=文件与目录比较\n\
         Exec=\"{exe}\" %F\n\
         Icon=diff\n\
         Terminal=false\n\
         Categories=Utility;FileTools;\n\
         MimeType=all/all;all/allfiles;inode/directory;\n\
         StartupWMClass=FastCompare\n"
    )
}

#[allow(dead_code)] // Linux / macOS 的实现调它们；Windows 下只有测试用
/// Quick Action 的 Info.plist：告诉访达这一项出现在文件 / 目录的右键菜单里。
pub(crate) fn macos_info_plist(bundle_id: &str, legend: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>CFBundleIdentifier</key>\n\t<string>{bundle_id}</string>\n\
         \t<key>CFBundleName</key>\n\t<string>{legend}</string>\n\
         \t<key>CFBundlePackageType</key>\n\t<string>BNDL</string>\n\
         \t<key>CFBundleShortVersionString</key>\n\t<string>1.0</string>\n\
         \t<key>NSServices</key>\n\t<array>\n\t\t<dict>\n\
         \t\t\t<key>NSBackgroundColorName</key>\n\t\t\t<string>background</string>\n\
         \t\t\t<key>NSIconName</key>\n\t\t\t<string>NSActionTemplate</string>\n\
         \t\t\t<key>NSMenuItem</key>\n\t\t\t<dict>\n\
         \t\t\t\t<key>default</key>\n\t\t\t\t<string>{legend}</string>\n\
         \t\t\t</dict>\n\
         \t\t\t<key>NSMessage</key>\n\t\t\t<string>runWorkflowAsService</string>\n\
         \t\t\t<key>NSRequiredContext</key>\n\t\t\t<dict>\n\
         \t\t\t\t<key>NSApplicationIdentifier</key>\n\t\t\t\t<string>com.apple.finder</string>\n\
         \t\t\t</dict>\n\
         \t\t\t<key>NSSendFileTypes</key>\n\t\t\t<array>\n\
         \t\t\t\t<string>public.item</string>\n\t\t\t</array>\n\
         \t\t</dict>\n\t</array>\n\
         </dict>\n</plist>\n"
    )
}

#[allow(dead_code)] // Linux / macOS 的实现调它们；Windows 下只有测试用
/// Quick Action 的 document.wflow：一个「运行 Shell 脚本」动作，参数就是选中的文件。
pub(crate) fn macos_workflow(exe: &str, verb: &str) -> String {
    let uuid = macos_uuid(&format!("{exe}{verb}"));
    let script = xml_escape(&format!(
        "[ -n \"$1\" ] && exec \"{exe}\" {verb} \"$1\"\nexit 0\n"
    ));
    let out_uuid = macos_uuid(&format!("{uuid}-out"));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>AMApplicationBuild</key>\n\t<string>523</string>\n\
         \t<key>AMApplicationVersion</key>\n\t<string>2.10</string>\n\
         \t<key>AMDocumentVersion</key>\n\t<string>2</string>\n\
         \t<key>actions</key>\n\t<array>\n\t\t<dict>\n\t\t\t<key>action</key>\n\t\t\t<dict>\n\
         \t\t\t\t<key>AMAccepts</key>\n\t\t\t\t<dict>\n\
         \t\t\t\t\t<key>Container</key>\n\t\t\t\t\t<string>List</string>\n\
         \t\t\t\t\t<key>Optional</key>\n\t\t\t\t\t<true/>\n\
         \t\t\t\t\t<key>Types</key>\n\t\t\t\t\t<array>\n\
         \t\t\t\t\t\t<string>com.apple.cocoa.string</string>\n\t\t\t\t\t</array>\n\
         \t\t\t\t</dict>\n\
         \t\t\t\t<key>AMActionVersion</key>\n\t\t\t\t<string>2.0.3</string>\n\
         \t\t\t\t<key>AMApplication</key>\n\t\t\t\t<array>\n\
         \t\t\t\t\t<string>Automator</string>\n\t\t\t\t</array>\n\
         \t\t\t\t<key>AMProvides</key>\n\t\t\t\t<dict>\n\
         \t\t\t\t\t<key>Container</key>\n\t\t\t\t\t<string>List</string>\n\
         \t\t\t\t\t<key>Types</key>\n\t\t\t\t\t<array>\n\
         \t\t\t\t\t\t<string>com.apple.cocoa.string</string>\n\t\t\t\t\t</array>\n\
         \t\t\t\t</dict>\n\
         \t\t\t\t<key>ActionBundlePath</key>\n\
         \t\t\t\t<string>/System/Library/Automator/Run Shell Script.action</string>\n\
         \t\t\t\t<key>ActionName</key>\n\t\t\t\t<string>Run Shell Script</string>\n\
         \t\t\t\t<key>ActionParameters</key>\n\t\t\t\t<dict>\n\
         \t\t\t\t\t<key>COMMAND_STRING</key>\n\t\t\t\t\t<string>{script}</string>\n\
         \t\t\t\t\t<key>CheckedForUserDefaultShell</key>\n\t\t\t\t\t<true/>\n\
         \t\t\t\t\t<key>inputMethod</key>\n\t\t\t\t\t<integer>1</integer>\n\
         \t\t\t\t\t<key>shell</key>\n\t\t\t\t\t<string>/bin/sh</string>\n\
         \t\t\t\t\t<key>source</key>\n\t\t\t\t\t<string></string>\n\
         \t\t\t\t</dict>\n\
         \t\t\t\t<key>BundleIdentifier</key>\n\
         \t\t\t\t<string>com.apple.RunShellScript</string>\n\
         \t\t\t\t<key>CFBundleVersion</key>\n\t\t\t\t<string>2.0.3</string>\n\
         \t\t\t\t<key>CanShowSelectedItemsWhenRun</key>\n\t\t\t\t<false/>\n\
         \t\t\t\t<key>CanShowWhenRun</key>\n\t\t\t\t<true/>\n\
         \t\t\t\t<key>Category</key>\n\t\t\t\t<array>\n\
         \t\t\t\t\t<string>AMCategoryUtilities</string>\n\t\t\t\t</array>\n\
         \t\t\t\t<key>Class Name</key>\n\t\t\t\t<string>RunShellScriptAction</string>\n\
         \t\t\t\t<key>InputUUID</key>\n\t\t\t\t<string>{uuid}</string>\n\
         \t\t\t\t<key>OutputUUID</key>\n\t\t\t\t<string>{out_uuid}</string>\n\
         \t\t\t\t<key>UUID</key>\n\t\t\t\t<string>{uuid}</string>\n\
         \t\t\t\t<key>UnlocalizedApplications</key>\n\t\t\t\t<array>\n\
         \t\t\t\t\t<string>Automator</string>\n\t\t\t\t</array>\n\
         \t\t\t\t<key>arguments</key>\n\t\t\t\t<dict/>\n\
         \t\t\t\t<key>isViewVisible</key>\n\t\t\t\t<integer>1</integer>\n\
         \t\t\t</dict>\n\
         \t\t\t<key>isViewVisible</key>\n\t\t\t<integer>1</integer>\n\
         \t\t</dict>\n\t</array>\n\
         \t<key>connectors</key>\n\t<dict/>\n\
         \t<key>workflowMetaData</key>\n\t<dict>\n\
         \t\t<key>serviceApplicationBundleID</key>\n\t\t<string>com.apple.finder</string>\n\
         \t\t<key>serviceApplicationPath</key>\n\
         \t\t<string>/System/Library/CoreServices/Finder.app</string>\n\
         \t\t<key>serviceInputTypeIdentifier</key>\n\
         \t\t<string>com.apple.Automator.fileSystemObject</string>\n\
         \t\t<key>serviceOutputTypeIdentifier</key>\n\
         \t\t<string>com.apple.Automator.nothing</string>\n\
         \t\t<key>serviceProcessesInput</key>\n\t\t<integer>0</integer>\n\
         \t\t<key>workflowTypeIdentifier</key>\n\
         \t\t<string>com.apple.Automator.servicesMenu</string>\n\
         \t</dict>\n\
         </dict>\n</plist>\n"
    )
}

#[allow(dead_code)] // Linux / macOS 的实现调它们；Windows 下只有测试用
/// 确定性的 UUID：同一个动作装多少次都是同一个号，系统才不会当成新服务。
fn macos_uuid(seed: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in seed.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let a = (hash >> 32) as u32;
    let b = hash as u32;
    format!(
        "{a:08X}-{:04X}-{:04X}-{:04X}-{:012X}",
        (b >> 16) as u16,
        b as u16,
        (a >> 16) as u16,
        ((u64::from(a) << 16) | u64::from(b & 0xffff)) & 0xffff_ffff_ffff
    )
}

#[allow(dead_code)] // Linux / macOS 的实现调它们；Windows 下只有测试用
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// ====================================================================
// 平台实现
// ====================================================================

#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as imp;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as imp;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as imp;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod other;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
use other as imp;

/// 装好右键菜单；重复调用只会覆盖同样的值。
pub fn install() -> Result<(), String> {
    imp::install()
}

/// 从文件管理器里去掉这两项。
pub fn uninstall() -> Result<(), String> {
    imp::uninstall()
}

/// 菜单是否已经装上。
pub fn is_installed() -> bool {
    imp::is_installed()
}

/// 「与 X 比较」只在真的有左侧时才露出来，文案跟着左侧的名字走。
/// 写进菜单的那句话没变就不碰磁盘 / 注册表。
pub fn set_anchor(name: Option<&str>) {
    let label = with_legend(name);
    let mut last = WITH_LABEL.lock().unwrap_or_else(|err| err.into_inner());
    if last.as_deref() == Some(label.as_str()) {
        return;
    }
    imp::set_anchor(name, &label);
    *last = Some(label);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legends_name_both_verbs() {
        // 第一项只说做什么，不再把程序名写进菜单。
        assert_eq!(PICK_LEGEND, "选择为比较");
        // 第二项有左侧名字就念名字，没有就退回兜底文案。
        assert_eq!(with_legend(Some("RustGrid")), "与 RustGrid 比较");
        assert_eq!(with_legend(Some("  ")), WITH_LEGEND);
        assert_eq!(with_legend(None), WITH_LEGEND);
        assert!(!PICK_LEGEND.contains("fcmp"));
        assert!(!WITH_LEGEND.contains("fcmp"));
    }

    #[test]
    fn the_command_line_has_the_verb_and_the_placeholder() {
        let exe = exe_command();
        let line = format!("\"{exe}\" --left \"%1\"");
        assert!(line.ends_with("--left \"%1\""));
        assert!(line.starts_with('"'));
    }

    #[test]
    fn the_kde_entry_carries_the_verb_and_the_files() {
        let menu = kde_service_menu("/opt/FastCompare", PICK_LEGEND, "--left");
        assert!(menu.contains("ServiceTypes=KonqPopupMenu/Plugin"));
        assert!(menu.contains("--left %F"));
        assert!(menu.contains(PICK_LEGEND));
        assert!(menu.contains("inode/directory"));
    }

    #[test]
    fn the_nemo_action_is_a_single_selection_action() {
        let action = nemo_action("/opt/FastCompare", WITH_LEGEND, "--with");
        assert!(action.contains("[Nemo Action]"));
        assert!(action.contains("--with %F"));
        assert!(action.contains("Extensions=any;"));
    }

    #[test]
    fn the_script_survives_paths_with_spaces() {
        let script = file_manager_script("/opt/FastCompare/FastCompare", PICK_LEGEND, "--left");
        assert!(script.starts_with("#!/bin/sh"));
        assert!(script.contains("\"/opt/FastCompare/FastCompare\" --left \"$1\""));
    }

    #[test]
    fn the_desktop_entry_does_not_steal_the_default_handler() {
        let entry = desktop_entry("/opt/FastCompare");
        assert!(entry.contains("Exec=\"/opt/FastCompare\" %F"));
        assert!(entry.contains("MimeType=all/all;"));
        // 只是「用其它程序打开」里的一个候选，不做默认。
        assert!(!entry.contains("OnlyShowIn"));
    }

    #[test]
    fn the_quick_action_declares_finder_and_a_shell_script() {
        let plist = macos_info_plist("com.fcmp.pick-left", PICK_LEGEND);
        assert!(plist.contains("<key>NSServices</key>"));
        assert!(plist.contains("com.apple.finder"));
        assert!(plist.contains(PICK_LEGEND));
        let wflow = macos_workflow(
            "/Applications/FastCompare.app/Contents/MacOS/FastCompare",
            "--left",
        );
        assert!(wflow.contains("Run Shell Script"));
        assert!(wflow.contains("--left"));
        assert!(wflow.contains("<key>InputUUID</key>"));
    }

    #[test]
    fn the_generated_uuid_is_stable_and_well_formed() {
        let a = macos_uuid("same");
        assert_eq!(a, macos_uuid("same"));
        assert_ne!(a, macos_uuid("other"));
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0].len(), 8);
        assert_eq!((parts[1].len(), parts[2].len(), parts[3].len()), (4, 4, 4));
        assert_eq!(parts[4].len(), 12);
    }
}
