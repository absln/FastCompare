//! 工具栏图标：25 个内嵌 SVG，运行时由 gpui 的 SvgRenderer 光栅化成 alpha 遮罩，
//! 颜色取所在元素的文字色——所以一套图标在明 / 暗两套主题下都直接可用，
//! 不用为每种状态另存图片，也不用引入图标字体。
//!
//! 图标统一画在 16×16 的 viewBox 里，路径只有描边或纯黑填充（遮罩只看 alpha）。

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// 图标资源表，`Application::new().with_assets(Icons)` 交给 gpui。
pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "icons/folder.svg" => include_bytes!("../assets/icons/folder.svg"),
            "icons/file.svg" => include_bytes!("../assets/icons/file.svg"),
            "icons/doc.svg" => include_bytes!("../assets/icons/doc.svg"),
            "icons/sheet.svg" => include_bytes!("../assets/icons/sheet.svg"),
            "icons/image.svg" => include_bytes!("../assets/icons/image.svg"),
            "icons/bin.svg" => include_bytes!("../assets/icons/bin.svg"),
            "icons/refresh.svg" => include_bytes!("../assets/icons/refresh.svg"),
            "icons/swap.svg" => include_bytes!("../assets/icons/swap.svg"),
            "icons/expand.svg" => include_bytes!("../assets/icons/expand.svg"),
            "icons/collapse.svg" => include_bytes!("../assets/icons/collapse.svg"),
            "icons/copy-right.svg" => include_bytes!("../assets/icons/copy-right.svg"),
            "icons/copy-left.svg" => include_bytes!("../assets/icons/copy-left.svg"),
            "icons/move-right.svg" => include_bytes!("../assets/icons/move-right.svg"),
            "icons/move-left.svg" => include_bytes!("../assets/icons/move-left.svg"),
            "icons/plus.svg" => include_bytes!("../assets/icons/plus.svg"),
            "icons/pencil.svg" => include_bytes!("../assets/icons/pencil.svg"),
            "icons/trash.svg" => include_bytes!("../assets/icons/trash.svg"),
            "icons/eye.svg" => include_bytes!("../assets/icons/eye.svg"),
            "icons/undo.svg" => include_bytes!("../assets/icons/undo.svg"),
            "icons/redo.svg" => include_bytes!("../assets/icons/redo.svg"),
            "icons/prev.svg" => include_bytes!("../assets/icons/prev.svg"),
            "icons/next.svg" => include_bytes!("../assets/icons/next.svg"),
            "icons/sections.svg" => include_bytes!("../assets/icons/sections.svg"),
            "icons/numbers.svg" => include_bytes!("../assets/icons/numbers.svg"),
            "icons/syntax.svg" => include_bytes!("../assets/icons/syntax.svg"),
            "icons/filter.svg" => include_bytes!("../assets/icons/filter.svg"),
            "icons/deep.svg" => include_bytes!("../assets/icons/deep.svg"),
            "icons/save.svg" => include_bytes!("../assets/icons/save.svg"),
            "icons/close.svg" => include_bytes!("../assets/icons/close.svg"),
            "icons/up.svg" => include_bytes!("../assets/icons/up.svg"),
            "icons/archive.svg" => include_bytes!("../assets/icons/archive.svg"),
            "icons/home.svg" => include_bytes!("../assets/icons/home.svg"),
            "icons/update.svg" => include_bytes!("../assets/icons/update.svg"),
            "icons/check.svg" => include_bytes!("../assets/icons/check.svg"),
            "icons/warning.svg" => include_bytes!("../assets/icons/warning.svg"),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}
