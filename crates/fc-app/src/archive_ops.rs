//! 归档（zip / rar / 7z）里的读写。
//!
//! 引擎侧的容器重写在 `fc_core::archive`：那里会先建一份新的临时容器，写完才替换
//! 原文件，所以中途取消永远不会留下半个归档。这里负责界面需要的那几件事：
//! 读一个成员的字节、读一棵子树、把子树写回磁盘、以及把改动交给引擎去重写。
//!
//! 相对路径一律用 `/`，和 `fc_core::dirdiff` 的 UI 路径保持一致。

use std::io::Read;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use fc_core::archive::{ArchiveFormat, ArchiveProgress};

use crate::i18n::{trf, trs};

/// 一个容器，或一个真实目录——两者的读写都走同一套 `Source`。
pub fn is_archive(base: &Path) -> bool {
    fc_core::archive::archive_format(base).is_some()
}

/// 格式标签，状态行里用。
pub fn format_label(base: &Path) -> &'static str {
    match fc_core::archive::archive_format(base) {
        Some(ArchiveFormat::Zip) => "zip",
        Some(ArchiveFormat::Rar) => "rar",
        Some(ArchiveFormat::SevenZ) => "7z",
        Some(ArchiveFormat::Tar) => "tar",
        None => trs("目录"),
    }
}

/// 状态行里显示的容器名字（只要文件名，不要整条路径）。
pub fn file_label(base: &Path) -> String {
    base.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| base.display().to_string())
}

pub fn safe_rel(rel: &str) -> Result<(), String> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || rel
            .split(['/', '\\'])
            .any(|part| part == ".." || part.is_empty())
    {
        return Err(trf(format!("不安全的相对路径：{rel}")));
    }
    Ok(())
}

/// 归档内路径拼子名；名字本身不能带分隔符。
pub fn child_rel(parent: &str, name: &str) -> Result<String, String> {
    if !parent.is_empty() {
        safe_rel(parent)?;
    }
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(trf(format!("非法名称：{name}")));
    }
    Ok(if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    })
}

/// 改名只换最后一段。
pub fn renamed_rel(rel: &str, new_name: &str) -> Result<String, String> {
    let name = new_name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(trf(format!("非法名称：{name}")));
    }
    let parent = rel.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
    Ok(if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    })
}

/// 把 `old` 及其子树里的名字改到 `new` 下。
pub fn remap_rel(name: &str, old: &str, new: &str) -> Result<String, String> {
    if name == old {
        return Ok(new.to_string());
    }
    match name.strip_prefix(&format!("{old}/")) {
        Some(rest) => Ok(format!("{new}/{rest}")),
        None => Err(trf(format!("成员 {name} 不在 {old} 下面"))),
    }
}

/// 一条行对应的内容：文件字节 + 目录名。
pub struct TreeContent {
    pub files: Vec<(String, Vec<u8>)>,
    pub dirs: Vec<String>,
    pub bytes: u64,
}

impl TreeContent {
    /// 仅测试用：数一数读出来的成员。
    #[cfg(test)]
    pub fn files(&self) -> usize {
        self.files.len()
    }

    #[cfg(test)]
    pub fn dirs(&self) -> usize {
        self.dirs.len()
    }
}

/// 读一个成员的字节；成员是目录时报错。
pub fn read_entry(base: &Path, rel: &str) -> Result<Vec<u8>, String> {
    let mut source = fc_core::dirdiff::open_source(base).map_err(|err| err.to_string())?;
    let mut reader = source
        .open(rel)
        .map_err(|err| format!("{}::{rel}：{err}", base.display()))?;
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|err| format!("{}::{rel}：{err}", base.display()))?;
    Ok(bytes)
}

/// 读一条行（文件，或整个目录子树）的字节与目录名。
pub fn read_tree(base: &Path, rel: &str) -> Result<TreeContent, String> {
    safe_rel(rel)?;
    let mut source = fc_core::dirdiff::open_source(base).map_err(|err| err.to_string())?;
    let manifest = source.scan().map_err(|err| err.to_string())?;
    let prefix = format!("{}/", rel.trim_end_matches('/'));
    let mut content = TreeContent {
        files: Vec::new(),
        dirs: Vec::new(),
        bytes: 0,
    };
    let mut found = false;
    for entry in manifest {
        if entry.rel != rel && !entry.rel.starts_with(&prefix) {
            continue;
        }
        found = true;
        if entry.is_dir {
            content.dirs.push(entry.rel);
            continue;
        }
        let mut reader = source
            .open(&entry.rel)
            .map_err(|err| format!("{}::{}：{err}", base.display(), entry.rel))?;
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|err| format!("{}::{}：{err}", base.display(), entry.rel))?;
        content.bytes += bytes.len() as u64;
        content.files.push((entry.rel, bytes));
    }
    if !found {
        return Err(trf(format!("{} 中找不到 {rel}", base.display())));
    }
    Ok(content)
}

/// 这条相对路径在容器里存不存在（文件或目录都算）。
pub fn tree_exists(base: &Path, rel: &str) -> Result<bool, String> {
    safe_rel(rel)?;
    let mut source = fc_core::dirdiff::open_source(base).map_err(|err| err.to_string())?;
    let manifest = source.scan().map_err(|err| err.to_string())?;
    let prefix = format!("{}/", rel.trim_end_matches('/'));
    Ok(manifest
        .iter()
        .any(|entry| entry.rel == rel || entry.rel.starts_with(&prefix)))
}

/// 这个名字是不是目录：有目录头，或者下面挂着东西。
pub fn tree_is_dir(base: &Path, rel: &str) -> Result<bool, String> {
    safe_rel(rel)?;
    let mut source = fc_core::dirdiff::open_source(base).map_err(|err| err.to_string())?;
    let manifest = source.scan().map_err(|err| err.to_string())?;
    let prefix = format!("{}/", rel.trim_end_matches('/'));
    Ok(manifest
        .iter()
        .any(|entry| (entry.is_dir && entry.rel == rel) || entry.rel.starts_with(&prefix)))
}

/// 读真实目录里的一棵子树（目录 → 归档的复制 / 移动要先读出来）。
pub fn read_dir_tree(root: &Path, rel: &str) -> Result<TreeContent, String> {
    safe_rel(rel)?;
    let start = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    let meta = std::fs::metadata(&start).map_err(|err| format!("{}：{err}", start.display()))?;
    let mut content = TreeContent {
        files: Vec::new(),
        dirs: Vec::new(),
        bytes: 0,
    };
    // 目标本身就是一个文件：直接读它。
    if meta.is_file() {
        let bytes = std::fs::read(&start).map_err(|err| format!("{}：{err}", start.display()))?;
        content.bytes = bytes.len() as u64;
        content.files.push((rel.to_string(), bytes));
        return Ok(content);
    }
    // 显式栈，深目录不炸栈。
    let mut stack = vec![(rel.to_string(), start, meta.is_dir())];
    while let Some((rel_path, path, is_dir)) = stack.pop() {
        if !is_dir {
            continue;
        }
        content.dirs.push(rel_path.clone());
        if content.dirs.len() > 4000 {
            return Err(trf(
                "目录太大（超过 4000 个子目录），先打包成归档再比".to_string()
            ));
        }
        let entries =
            std::fs::read_dir(&path).map_err(|err| format!("{}：{err}", path.display()))?;
        for entry in entries {
            let entry = entry.map_err(|err| format!("{}：{err}", path.display()))?;
            let name = entry.file_name().to_string_lossy().to_string();
            let child = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|err| format!("{}：{err}", child.display()))?;
            let child_rel = format!("{rel_path}/{name}");
            if file_type.is_dir() {
                stack.push((child_rel, child, true));
            } else if file_type.is_file() {
                let bytes =
                    std::fs::read(&child).map_err(|err| format!("{}：{err}", child.display()))?;
                content.bytes += bytes.len() as u64;
                content.files.push((child_rel, bytes));
            }
        }
    }
    Ok(content)
}

/// 归档或真实目录都读成一棵子树。
pub fn read_any_tree(base: &Path, rel: &str) -> Result<TreeContent, String> {
    if is_archive(base) {
        read_tree(base, rel)
    } else {
        read_dir_tree(base, rel)
    }
}

/// 读一个文件的字节：归档成员或磁盘文件都行。
pub fn read_any_entry(base: &Path, rel: &str) -> Result<Vec<u8>, String> {
    if is_archive(base) {
        read_entry(base, rel)
    } else {
        safe_rel(rel)?;
        let path = base.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        std::fs::read(&path).map_err(|err| format!("{}：{err}", path.display()))
    }
}

/// 把一棵子树的名字从 `old` 挪到 `new` 下（归档内改名用）。
pub fn remap_tree(content: &TreeContent, old: &str, new: &str) -> Result<TreeContent, String> {
    let mut out = TreeContent {
        files: Vec::new(),
        dirs: Vec::new(),
        bytes: 0,
    };
    for dir in &content.dirs {
        out.dirs.push(remap_rel(dir, old, new)?);
    }
    for (name, bytes) in &content.files {
        out.bytes += bytes.len() as u64;
        out.files.push((remap_rel(name, old, new)?, bytes.clone()));
    }
    Ok(out)
}

/// 把容器里的一棵子树写到真实目录下（归档 → 目录的复制 / 移动）。
pub fn write_out(root: &Path, content: &TreeContent) -> Result<(usize, usize), String> {
    for dir_rel in &content.dirs {
        safe_rel(dir_rel)?;
        let dest = root.join(dir_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        std::fs::create_dir_all(&dest).map_err(|err| format!("{}：{err}", dest.display()))?;
    }
    for (file_rel, bytes) in &content.files {
        safe_rel(file_rel)?;
        let dest = root.join(file_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("{}：{err}", parent.display()))?;
        }
        std::fs::write(&dest, bytes).map_err(|err| format!("{}：{err}", dest.display()))?;
    }
    Ok((content.files.len(), content.dirs.len()))
}

/// 重写容器：`writes` 新增 / 覆盖，`dirs` 写目录头，`remove` 删掉（目录含整棵子树）。
/// `progress` 返回 `false` 就取消；引擎保证取消时原归档不动。
pub fn rewrite(
    base: &Path,
    writes: &[(String, Vec<u8>)],
    dirs: &[String],
    remove: &[String],
    progress: &mut dyn FnMut(ArchiveProgress) -> bool,
) -> Result<(), String> {
    fc_core::archive::update_archive_entries_with_dirs(base, writes, dirs, remove, progress)
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::Interrupted {
                trf(format!("{}：已取消，原归档未改动", base.display()))
            } else {
                format!("{}：{err}", base.display())
            }
        })
}

/// 归档写入前的整份备份：重写是不可逆的，先留一份原封不动的容器（目前只有测试在用）。
#[cfg(test)]
pub fn snapshot(base: &Path, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let name = base
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "archive".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let backup = dir.join(format!("{stamp}-{name}.bak"));
    std::fs::copy(base, &backup).map_err(|err| format!("备份 {} 失败：{err}", base.display()))?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn sandbox(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fcmp-archive-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("sandbox");
        dir
    }

    fn sample_zip(dir: &Path) -> PathBuf {
        let path = dir.join("sample.zip");
        let file = std::fs::File::create(&path).expect("zip");
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("keep.txt", opts).unwrap();
        zip.write_all(b"keep").unwrap();
        zip.start_file("src/main.rs", opts).unwrap();
        zip.write_all(b"fn main() {}\n").unwrap();
        zip.add_directory("src/", opts).unwrap();
        zip.add_directory("docs/", opts).unwrap();
        zip.finish().unwrap();
        path
    }

    #[test]
    fn reads_a_member_and_a_subtree() {
        let dir = sandbox("read");
        let zip = sample_zip(&dir);
        assert!(is_archive(&zip));
        assert_eq!(read_entry(&zip, "keep.txt").unwrap(), b"keep");

        let tree = read_tree(&zip, "src").unwrap();
        assert_eq!(tree.files(), 1);
        // 子树包含 "src" 这个目录条目本身。
        assert_eq!(tree.dirs(), 1);
        assert_eq!(tree.files[0].0, "src/main.rs");

        let all = read_tree(&zip, ".").err();
        assert!(all.is_some(), "`.` 不是合法成员");
    }

    #[test]
    fn reads_a_real_directory_tree() {
        let dir = sandbox("dir-tree");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("top.txt"), b"top").unwrap();
        std::fs::write(dir.join("sub").join("in.txt"), b"in").unwrap();

        let tree = read_dir_tree(&dir, "sub").expect("subtree");
        assert_eq!(tree.files(), 1);
        assert_eq!(tree.files[0].0, "sub/in.txt");

        // 单个文件也要能读（目录 → 归档的整份复制）。
        let one = read_dir_tree(&dir, "top.txt").expect("single file");
        assert_eq!(one.files(), 1);
        assert_eq!(one.files[0].0, "top.txt");
        assert_eq!(one.files[0].1, b"top");
    }

    #[test]
    fn rewrites_adds_and_removes_members() {
        let dir = sandbox("rewrite");
        let zip = sample_zip(&dir);
        rewrite(
            &zip,
            &[("src/lib.rs".to_string(), b"pub fn x() {}".to_vec())],
            &["empty/".to_string()],
            &["keep.txt".to_string()],
            &mut |_| true,
        )
        .unwrap();

        assert!(tree_exists(&zip, "src/lib.rs").unwrap());
        assert!(!tree_exists(&zip, "keep.txt").unwrap());
        assert_eq!(
            read_entry(&zip, "src/lib.rs").unwrap(),
            b"pub fn x() {}".to_vec()
        );
    }

    #[test]
    fn a_cancelled_rewrite_leaves_the_archive_alone() {
        let dir = sandbox("cancel");
        let zip = sample_zip(&dir);
        let before = std::fs::read(&zip).unwrap();
        let result = rewrite(
            &zip,
            &[("new.txt".to_string(), b"n".to_vec())],
            &[],
            &["keep.txt".to_string()],
            &mut |_| false,
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read(&zip).unwrap(), before);
        assert!(tree_exists(&zip, "keep.txt").unwrap());
    }

    #[test]
    fn renames_remap_the_subtree() {
        assert_eq!(remap_rel("src/a/b.rs", "src", "lib").unwrap(), "lib/a/b.rs");
        assert_eq!(remap_rel("src", "src", "lib").unwrap(), "lib");
        assert!(remap_rel("other", "src", "lib").is_err());
        assert_eq!(renamed_rel("src/main.rs", "lib.rs").unwrap(), "src/lib.rs");
        assert_eq!(child_rel("src", "new").unwrap(), "src/new");
        assert!(child_rel("src", "a/b").is_err());
    }

    #[test]
    fn writes_a_subtree_out_to_disk() {
        let dir = sandbox("out");
        let zip = sample_zip(&dir);
        let tree = read_tree(&zip, "src").unwrap();
        let target = dir.join("out");
        let (files, _) = write_out(&target, &tree).unwrap();
        assert_eq!(files, 1);
        assert_eq!(
            std::fs::read_to_string(target.join("src").join("main.rs")).unwrap(),
            "fn main() {}\n"
        );
    }

    #[test]
    fn snapshots_the_container() {
        let dir = sandbox("snap");
        let zip = sample_zip(&dir);
        let backup = snapshot(&zip, &dir.join("undo")).unwrap();
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            std::fs::read(&zip).unwrap()
        );
    }
}
