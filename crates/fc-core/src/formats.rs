//! 格式注册表（O8）：扩展名和「用哪个视图看、按哪种语法着色、在列表里显示什么图标」
//! 只在这张表里写一次，界面和命令行都从这里查，别再各写一份 `match ext`。
//!
//! 分派规则：
//! - `View::Auto` 表示「不看扩展名，按文件内容自己判断」（普通文本 / 二进制十六进制）；
//! - `View::Archive` 是目录比较里的容器（`.zip` 当目录展开），文件比较不走它；
//! - `View::Html` 只有在界面里打开「HTML 文本」开关时才摊平成文本，否则仍是纯文本。
//!
//! 表里查不到的一律按 `View::Auto` + 纯文本处理，和以前的行为一致。

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// 按内容判断：能读成文本就逐行比，否则走十六进制。
    Auto,
    /// 纯文本，直接就按行比。
    Text,
    /// Word：段落摊平成行。
    Word,
    /// 表格：按工作表 + 单元格比。
    Sheet,
    /// 图片：并排 + 叠加 + 热力图。
    Image,
    /// HTML：可选摊平成文本。
    Html,
    /// 归档容器：目录比较里当目录展开。
    Archive,
}

#[derive(Debug, Clone, Copy)]
pub struct Format {
    /// 给人看的名字，也用作文件视图的标题。
    pub label: &'static str,
    pub exts: &'static [&'static str],
    pub view: View,
    /// 语法着色的语言名，`None` 表示不做语法着色。
    pub syntax: Option<&'static str>,
    /// 目录列表里的图标（相对资源目录）。
    pub icon: &'static str,
}

const DOC: &str = "icons/doc.svg";
const SHEET: &str = "icons/sheet.svg";
const IMAGE: &str = "icons/image.svg";
const ARCHIVE: &str = "icons/archive.svg";
const SYNTAX: &str = "icons/syntax.svg";
const BIN: &str = "icons/bin.svg";

/// 全部已知格式。顺序只影响同一扩展名重复出现时谁先命中，正常不会重复。
pub const FORMATS: &[Format] = &[
    // ---- 代码 / 配置：纯文本 + 语法着色
    Format {
        label: "Rust",
        exts: &["rs"],
        view: View::Text,
        syntax: Some("rust"),
        icon: SYNTAX,
    },
    Format {
        label: "C 系",
        exts: &[
            "c", "h", "cc", "cpp", "cxx", "hpp", "m", "mm", "java", "cs", "go", "kt", "swift",
            "scala", "dart",
        ],
        view: View::Text,
        syntax: Some("c"),
        icon: SYNTAX,
    },
    Format {
        label: "JS/TS",
        exts: &["js", "jsx", "mjs", "cjs", "ts", "tsx", "vue"],
        view: View::Text,
        syntax: Some("js"),
        icon: SYNTAX,
    },
    Format {
        label: "Python",
        exts: &["py", "pyi"],
        view: View::Text,
        syntax: Some("python"),
        icon: SYNTAX,
    },
    Format {
        label: "Shell",
        exts: &["sh", "bash", "zsh", "ps1", "psm1", "bat", "cmd"],
        view: View::Text,
        syntax: Some("shell"),
        icon: SYNTAX,
    },
    Format {
        label: "JSON",
        exts: &["json", "jsonc", "json5"],
        view: View::Text,
        syntax: Some("json"),
        icon: SYNTAX,
    },
    Format {
        label: "TOML",
        exts: &["toml"],
        view: View::Text,
        syntax: Some("toml"),
        icon: SYNTAX,
    },
    Format {
        label: "YAML",
        exts: &["yml", "yaml"],
        view: View::Text,
        syntax: Some("yaml"),
        icon: SYNTAX,
    },
    Format {
        label: "CSS",
        exts: &["css", "scss", "less"],
        view: View::Text,
        syntax: Some("css"),
        icon: SYNTAX,
    },
    Format {
        label: "Markdown",
        exts: &["md", "markdown", "mdx"],
        view: View::Text,
        syntax: Some("markdown"),
        icon: SYNTAX,
    },
    Format {
        label: "SQL",
        exts: &["sql"],
        view: View::Text,
        syntax: Some("sql"),
        icon: SYNTAX,
    },
    Format {
        label: "文本",
        exts: &["txt", "log", "ini", "cfg", "lock"],
        view: View::Text,
        syntax: None,
        icon: "icons/file.svg",
    },
    // ---- 标记 / 页面：HTML 可摊平，其余（xml/svg/xhtml）保持纯文本
    Format {
        label: "HTML",
        exts: &["html", "htm"],
        view: View::Html,
        syntax: Some("html"),
        icon: SYNTAX,
    },
    Format {
        label: "XML",
        exts: &["xml", "xhtml", "svg"],
        view: View::Text,
        syntax: Some("html"),
        icon: SYNTAX,
    },
    // ---- Office
    Format {
        label: "Word 文档",
        exts: &["docx"],
        view: View::Word,
        syntax: None,
        icon: DOC,
    },
    Format {
        label: "Word 文档",
        exts: &["doc", "odt", "rtf", "pdf"],
        view: View::Auto,
        syntax: None,
        icon: DOC,
    },
    Format {
        label: "表格",
        exts: &["xlsx"],
        view: View::Sheet,
        syntax: None,
        icon: SHEET,
    },
    Format {
        label: "CSV",
        exts: &["csv"],
        view: View::Text,
        syntax: None,
        icon: SHEET,
    },
    Format {
        label: "表格",
        exts: &["xls", "ods"],
        view: View::Auto,
        syntax: None,
        icon: SHEET,
    },
    // ---- 图片
    Format {
        label: "图片",
        exts: &[
            "png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif", "tiff",
        ],
        view: View::Image,
        syntax: None,
        icon: IMAGE,
    },
    // ---- 归档容器
    Format {
        label: "归档",
        exts: &[
            "zip", "jar", "war", "apk", "rar", "7z", "tar", "tgz", "gz", "bz2", "xz",
        ],
        view: View::Archive,
        syntax: None,
        icon: ARCHIVE,
    },
    // ---- 二进制
    Format {
        label: "二进制",
        exts: &[
            "exe", "dll", "bin", "lib", "o", "obj", "class", "pdb", "dat",
        ],
        view: View::Auto,
        syntax: None,
        icon: BIN,
    },
];

fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// 按扩展名查表；查不到返回 `None`。
pub fn lookup(path: &Path) -> Option<&'static Format> {
    let ext = ext_of(path);
    if ext.is_empty() {
        return None;
    }
    FORMATS
        .iter()
        .find(|format| format.exts.contains(&ext.as_str()))
}

/// 该走哪个视图。查不到就按内容判断。
pub fn view_of(path: &Path) -> View {
    lookup(path).map(|format| format.view).unwrap_or(View::Auto)
}

/// 文件视图的标题（"Word 文档"、"表格"…），查不到用 `fallback`。
pub fn label_of(path: &Path, fallback: &'static str) -> &'static str {
    lookup(path).map(|format| format.label).unwrap_or(fallback)
}

/// 列表里的类型图标；标不明白的就是普通文件图标。
pub fn icon_of(path: &Path) -> &'static str {
    lookup(path)
        .map(|format| format.icon)
        .unwrap_or("icons/file.svg")
}

/// 语法着色的语言名。
pub fn syntax_of(path: &Path) -> Option<&'static str> {
    lookup(path).and_then(|format| format.syntax)
}

/// 是不是目录比较能展开的归档容器。
pub fn is_archive(path: &Path) -> bool {
    view_of(path) == View::Archive
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_are_case_insensitive() {
        assert_eq!(view_of(Path::new("A.DOCX")), View::Word);
        assert_eq!(view_of(Path::new("a.Xlsx")), View::Sheet);
        assert_eq!(view_of(Path::new("pic.JPEG")), View::Image);
        assert!(is_archive(Path::new("bundle.ZIP")));
    }

    #[test]
    fn unknown_and_extensionless_files_fall_back_to_content_sniffing() {
        assert_eq!(view_of(Path::new("Makefile")), View::Auto);
        assert_eq!(view_of(Path::new("x.unknownext")), View::Auto);
        assert_eq!(icon_of(Path::new("x.unknownext")), "icons/file.svg");
        assert_eq!(syntax_of(Path::new("x.unknownext")), None);
    }

    #[test]
    fn html_is_opt_in_but_still_plain_text_without_the_toggle() {
        assert_eq!(view_of(Path::new("page.html")), View::Html);
        assert_eq!(view_of(Path::new("feed.xml")), View::Text);
        assert_eq!(syntax_of(Path::new("page.htm")), Some("html"));
    }

    #[test]
    fn csv_stays_text_but_wears_a_sheet_icon() {
        assert_eq!(view_of(Path::new("data.csv")), View::Text);
        assert_eq!(icon_of(Path::new("data.csv")), "icons/sheet.svg");
    }

    #[test]
    fn every_extension_appears_once() {
        let mut seen = std::collections::BTreeSet::new();
        for format in FORMATS {
            for ext in format.exts {
                assert!(seen.insert(*ext), "扩展名 {ext} 在表里出现了两次");
            }
        }
    }
}
