//! 外部拖放：把资源管理器 / 访达 / 文件管理器里拖进来的路径放到左右哪一侧。
//!
//! 平台层的拖放（Windows 的 OLE、Linux 的 XDND、macOS 的拖放）由 gpui 统一成
//! 「内部拖拽 + `ExternalPaths`」，指针抬起时按命中的元素派发一次 `on_drop`，
//! 派发带不了位置，所以「放在左半边还是右半边」由拖动过程中记下的侧别决定。
//!
//! 这里只管规则，不碰界面：
//! - 一个路径 → 换掉指针所在那一侧，另一侧按需要配成「能比的东西」；
//! - 两个路径 → 左一个右一个，不看指针在哪半边；
//! - 三个以上 → 只认前两个，剩下的在状态行说明。

use std::path::{Path, PathBuf};

use crate::i18n::trf;

/// 一次投放落成的比较，加一句要告诉用户的话。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DropPlan {
    pub left: String,
    pub right: String,
    /// 自动调整的说明（另一侧被换成目录、配了同名文件、多出来的路径被忽略）。
    pub note: Option<String>,
}

impl DropPlan {
    /// 只有一侧有路径：还没法开始比较。
    pub fn one_sided(&self) -> bool {
        self.left.trim().is_empty() || self.right.trim().is_empty()
    }
}

/// 投放的规则入口。`on_left` 是指针落在左半边还是右半边，`other` 是另一侧
/// 现在的路径（只有一侧空着、另一侧已有东西时才会用到）。
///
/// 返回 `None` 表示这批路径里没有本机存在的东西（拖来的可能是网页链接、
/// 虚拟文件），调用方只需给一句提示。
pub fn plan(paths: &[PathBuf], on_left: bool, other: &str) -> Option<DropPlan> {
    let existing: Vec<&PathBuf> = paths.iter().filter(|path| path.exists()).collect();
    let first = *existing.first()?;
    if existing.len() == 1 {
        return Some(plan_single(on_left, first, other));
    }
    // 两个（或更多）：左一个右一个，顺序就是拖进来的顺序。
    let left = existing[0].to_string_lossy().to_string();
    let right = existing[1].to_string_lossy().to_string();
    let note = (existing.len() > 2).then(|| {
        trf(format!(
            "一次只比两个：用了前两个，另外 {} 个没放进来",
            existing.len() - 2
        ))
    });
    Some(DropPlan { left, right, note })
}

/// 只有一侧要换：保住另一侧，并把它调整成能跟落下来的东西比较的东西。
///
/// - 落下目录、另一侧是文件 → 另一侧换成那个文件所在的目录（目录比目录）；
/// - 落下文件、另一侧是目录 → 那一侧有同名文件就配上（文件比文件），
///   没有就把另一侧换成落下文件所在的目录（目录比目录，总比报错强）；
/// - 落下归档（zip/rar/7z/tar）→ 当成容器，另一侧是目录就照旧（归档比目录）。
fn plan_single(on_left: bool, dropped: &Path, other: &str) -> DropPlan {
    let dropped_text = dropped.to_string_lossy().to_string();
    let other_path = Path::new(other.trim());
    let mut plan = DropPlan::default();
    let mut note = None;
    // 落下来那一侧的值：平时就是落下的路径，配不上对时改成它所在的目录。
    let mut dropped_value = dropped_text.clone();

    let mut keep_other = other.trim().to_string();
    if !other.trim().is_empty() {
        if dropped.is_dir() {
            // 换成那边文件所在的目录：刚才在比两个文件，现在改比两个目录。
            if !other_path.is_dir()
                && other_path.is_file()
                && let Some(parent) = other_path.parent()
            {
                let parent_dir = parent.to_string_lossy().to_string();
                note = Some(trf(format!("另一侧从 {} 换成它所在的目录", short(other))));
                keep_other = parent_dir;
            }
        } else if other_path.is_dir()
            && !is_container(dropped)
            && let Some(name) = dropped.file_name()
        {
            let paired = other_path.join(name);
            if paired.is_file() {
                note = Some(trf(format!("另一侧在 {} 里配上同名文件", short(other))));
                keep_other = paired.to_string_lossy().to_string();
            } else if let Some(parent_dir) = dropped.parent() {
                // 对面目录里没有同名文件：改成两边目录对目录，别留一个比不了的组合。
                note = Some(trf(format!(
                    "{} 里没有同名文件：改成比较两边的目录",
                    short(other)
                )));
                dropped_value = parent_dir.to_string_lossy().to_string();
            }
        }
    }

    if on_left {
        plan.left = dropped_value;
        plan.right = keep_other;
    } else {
        plan.left = keep_other;
        plan.right = dropped_value;
    }
    plan.note = note;
    plan
}

/// 归档按容器算：它自己就是一层「目录」，不该被当普通文件去配同名。
fn is_container(path: &Path) -> bool {
    fc_core::archive::archive_format(path).is_some()
}

/// 状态行里用的短名字：路径太长时只留最后两段。
fn short(path: &str) -> String {
    let path = path.trim();
    let name = Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string());
    match Path::new(path)
        .parent()
        .and_then(|parent| parent.file_name())
    {
        Some(parent) => format!("…/{}/{}", parent.to_string_lossy(), name),
        None => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// 一个独立的临时目录，退出时不管（系统会清）。
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fcmp-drop-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    #[test]
    fn one_folder_keeps_the_other_folder() {
        let dir = scratch("keep");
        let a = dir.join("a");
        let b = dir.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let plan = plan_single(true, &a, &b.to_string_lossy());
        assert_eq!(plan.left, a.to_string_lossy());
        assert_eq!(plan.right, b.to_string_lossy());
        assert!(plan.note.is_none());
    }

    #[test]
    fn a_folder_dropped_next_to_a_file_switches_the_file_side_to_its_folder() {
        let dir = scratch("file-other");
        let folder = dir.join("pack");
        fs::create_dir_all(&folder).unwrap();
        let file = dir.join("x.txt");
        fs::write(&file, b"x").unwrap();
        let plan = plan_single(false, &folder, &file.to_string_lossy());
        assert_eq!(plan.left, dir.to_string_lossy());
        assert_eq!(plan.right, folder.to_string_lossy());
        assert!(plan.note.as_deref().unwrap_or("").contains("x.txt"));
    }

    #[test]
    fn a_file_dropped_next_to_a_folder_pairs_the_same_name() {
        let dir = scratch("pair");
        let folder = dir.join("right");
        fs::create_dir_all(&folder).unwrap();
        let file = dir.join("notes.md");
        fs::write(&file, b"n").unwrap();
        fs::write(folder.join("notes.md"), b"n2").unwrap();
        let plan = plan_single(true, &file, &folder.to_string_lossy());
        assert_eq!(plan.left, file.to_string_lossy());
        assert_eq!(plan.right, folder.join("notes.md").to_string_lossy());
        assert!(plan.note.is_some());
    }

    #[test]
    fn a_file_without_a_namesake_falls_back_to_two_folders() {
        let dir = scratch("no-pair");
        let folder = dir.join("right");
        fs::create_dir_all(&folder).unwrap();
        let file = dir.join("only-here.txt");
        fs::write(&file, b"n").unwrap();
        let plan = plan_single(true, &file, &folder.to_string_lossy());
        // 对面没有同名文件：改成「文件所在目录」对「对面目录」，至少能比。
        assert_eq!(plan.left, dir.to_string_lossy());
        assert_eq!(plan.right, folder.to_string_lossy());
        assert!(plan.note.as_deref().unwrap_or("").contains("目录"));
    }

    #[test]
    fn an_archive_is_a_container_not_a_plain_file() {
        let dir = scratch("archive");
        let folder = dir.join("right");
        fs::create_dir_all(&folder).unwrap();
        let zip = dir.join("pack.zip");
        fs::write(&zip, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        let plan = plan_single(true, &zip, &folder.to_string_lossy());
        // 归档比目录：另一侧不动，不去配 pack.zip。
        assert_eq!(plan.right, folder.to_string_lossy());
        assert!(plan.note.is_none());
    }

    #[test]
    fn two_paths_take_left_and_right_regardless_of_the_pointer() {
        let dir = scratch("two");
        let a = dir.join("a");
        let b = dir.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let plan = plan(&[a.clone(), b.clone()], false, "").expect("两个都在本机");
        assert_eq!(plan.left, a.to_string_lossy());
        assert_eq!(plan.right, b.to_string_lossy());
        assert!(plan.note.is_none());
    }

    #[test]
    fn a_third_path_is_reported_not_dropped_silently() {
        let dir = scratch("three");
        let a = dir.join("a");
        let b = dir.join("b");
        let c = dir.join("c");
        for path in [&a, &b, &c] {
            fs::create_dir_all(path).unwrap();
        }
        let plan = plan(&[a, b, c], true, "").expect("三个都在本机");
        assert!(plan.note.as_deref().unwrap_or("").contains('1'));
    }

    #[test]
    fn vanished_paths_are_ignored() {
        let dir = scratch("gone");
        let gone = dir.join("gone");
        assert!(plan(&[gone], true, "").is_none());
    }

    #[test]
    fn a_lone_path_leaves_the_other_side_empty() {
        let dir = scratch("lone");
        let a = dir.join("a");
        fs::create_dir_all(&a).unwrap();
        let plan = plan(&[a], true, "").expect("在");
        assert!(plan.one_sided());
    }

    #[test]
    fn a_single_drop_pairs_with_the_side_already_there() {
        let dir = scratch("pair-through-plan");
        let folder = dir.join("right");
        fs::create_dir_all(&folder).unwrap();
        let file = dir.join("notes.md");
        fs::write(&file, b"n").unwrap();
        fs::write(folder.join("notes.md"), b"n2").unwrap();
        let other = folder.to_string_lossy().to_string();
        let file_text = file.to_string_lossy().to_string();
        let plan = plan(&[file], false, &other).expect("在");
        assert_eq!(plan.left, folder.join("notes.md").to_string_lossy());
        assert_eq!(plan.right, file_text);
    }
}
