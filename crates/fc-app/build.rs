//! 把 `assets/fcmp.ico` 编进 exe 的图标资源。
//!
//! 为什么放在资源里而不是运行时设置窗口图标：gpui 的 Windows 后端建窗口类时
//! 用 `LoadImageW(GetModuleHandleW(None), 1, ...)` 取模块里的第一个图标组
//! （`platform/windows/platform.rs` 的 `load_icon`），任务栏、Alt-Tab、资源管理器
//! 也都是读 exe 资源。所以只要资源在，窗口和任务栏就一起有图标。
//!
//! 整个实现只对 Windows 编译：`winresource` 在 `Cargo.toml` 里挂在
//! `[target.'cfg(windows)'.build-dependencies]` 下，构建脚本在 Linux / macOS 上
//! 引用它就是「找不到 crate」——所以函数体也要跟着 `#[cfg(windows)]`，不能只靠运行时判断。

fn main() {
    println!("cargo:rerun-if-changed=assets/fcmp.ico");

    #[cfg(windows)]
    icon();
}

/// 图标与 PE 头里那几项固定信息。macOS / Linux 上没有这些概念，直接不编。
#[cfg(windows)]
fn icon() {
    // 固定 PE 头里的时间戳与校验和：同一份源码反复构建得到同一个 SHA-256，
    // 发布包才能用哈希自证"没被改过"。默认链接会写入构建时刻，哈希每次都变。
    println!("cargo:rustc-link-arg=/Brepro");

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/fcmp.ico");
    res.set("ProductName", "fcmp");
    res.set("FileDescription", "快速比较");
    res.set("OriginalFilename", "fcmp-gpui.exe");
    res.set("LegalCopyright", "MIT");
    if let Err(err) = res.compile() {
        // 没有 rc.exe / Windows SDK 时不至于让整个构建失败：先出无图标的 exe，
        // 让调用方自己决定要不要补工具链。
        println!("cargo:warning=图标资源编译失败（{err}），本次产物将没有图标");
    }
}
