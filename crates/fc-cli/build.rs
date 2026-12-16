//! 固定 PE 头里的时间戳与校验和，让 CLI 也能用哈希自证「没被改过」。
//!
//! 这一段原先只有 `fc-app` 有（它还要编图标资源）；CLI 没有 `build.rs`，
//! 于是同一个 `fcmp.exe` 每次链接的哈希都不一样，发布包里两个 exe 一个可复现、
//! 一个不可复现。这里只补 `/Brepro` 这一个链接参数。

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-arg=/Brepro");
    }
}
