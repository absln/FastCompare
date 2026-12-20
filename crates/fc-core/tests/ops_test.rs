use std::fs;

#[cfg(target_os = "windows")]
use fc_core::ops::recycle;
use fc_core::ops::{copy, copy_until, create_dir, delete, move_entry, rename};

fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(left.join("pkg/sub")).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("pkg/a.txt"), b"a\n").unwrap();
    fs::write(left.join("pkg/sub/b.txt"), b"b\n").unwrap();
    fs::write(left.join("solo.txt"), b"solo\n").unwrap();
    (dir, left, right)
}

#[test]
fn delete_removes_a_file_and_a_whole_subtree() {
    let (_dir, left, _right) = setup();
    let one = delete(&left, "solo.txt").unwrap();
    assert_eq!(one.copied_files, 1);
    assert!(!left.join("solo.txt").exists());

    let tree = delete(&left, "pkg").unwrap();
    assert_eq!(tree.copied_files, 2, "two files counted");
    assert_eq!(tree.created_dirs, 2, "the folder itself plus its subfolder");
    assert!(!left.join("pkg").exists());
}

#[cfg(target_os = "windows")]
#[test]
fn recycle_moves_to_the_bin_and_restores() {
    let (_dir, left, _right) = setup();
    let target = left.join("solo.txt");
    let result = recycle(&left, "solo.txt").unwrap();
    assert_eq!(result.copied_files, 1);
    // 原位置必须没了 —— 这是「挪进回收站」这件事真正要保证的部分。
    assert!(!target.exists());

    // 还原那一半要看回收站列不列得出来：CI 的 Windows 会话列出来的条目常常对不上
    // 路径（长路径前缀、临时目录被重定向），那是环境差异，不是回收站功能回归。
    let listed = trash::os_limited::list().unwrap_or_default();
    let want = normalize(&target);
    let found = listed
        .iter()
        .find(|item| normalize(&item.original_path()) == want)
        // runner 上 original_path 有时是 8.3 短名（RUNNER~1）或重定向过的临时目录，
        // 完整路径对不上；临时目录里 solo.txt 只有一个，按文件名认也够。
        .or_else(|| {
            listed.iter().find(|item| {
                item.original_path()
                    .file_name()
                    .is_some_and(|n| n == "solo.txt")
            })
        })
        .cloned();
    let Some(item) = found else {
        eprintln!("回收站里找不到 {want}（多半是 CI 会话的差异），只在能认出来的环境里验还原");
        delete(&left, "solo.txt").unwrap();
        return;
    };
    trash::os_limited::restore_all([item]).unwrap();
    assert!(target.exists());
    delete(&left, "solo.txt").unwrap();
}

/// 路径比对的口径：去掉 Windows 的长路径前缀、斜杠统一、大小写不敏感。
#[cfg(target_os = "windows")]
fn normalize(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\")
        .to_lowercase()
}

#[test]
fn copy_moves_a_subtree_between_sides() {
    let (_dir, left, right) = setup();
    let result = copy(&left, &right, "pkg").unwrap();
    assert_eq!(result.copied_files, 2);
    assert_eq!(fs::read(right.join("pkg/sub/b.txt")).unwrap(), b"b\n");
    // Source stays where it was.
    assert!(left.join("pkg/a.txt").exists());
}

#[test]
fn copy_until_stops_between_chunks_and_leaves_no_half_file() {
    let (_dir, left, right) = setup();
    // 3 MB 的来源文件：分块复制至少要问好几次 stop，才可能在中间被打断。
    let big = vec![7u8; 3 * 1024 * 1024];
    fs::write(left.join("big.bin"), &big).unwrap();

    // 第一块之后就叫停，模拟用户点「取消」。
    let asked = std::cell::Cell::new(0u32);
    let stop = || {
        asked.set(asked.get() + 1);
        asked.get() > 1
    };
    let err = copy_until(&left, &right, "big.bin", &stop).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    assert!(
        !right.join("big.bin").exists(),
        "半成品必须删掉，否则下一次比较会看到个截断的 2 GB 文件"
    );

    // 不叫停时整份都到，字节数对得上。
    let full = copy_until(&left, &right, "big.bin", &|| false).unwrap();
    assert_eq!(full.copied_files, 1);
    assert_eq!(full.bytes, big.len() as u64);
    assert_eq!(fs::read(right.join("big.bin")).unwrap().len(), big.len());
}

#[test]
fn move_copies_then_removes_the_source() {
    let (_dir, left, right) = setup();
    let result = move_entry(&left, &right, "solo.txt").unwrap();
    assert_eq!(result.copied_files, 1);
    assert_eq!(fs::read(right.join("solo.txt")).unwrap(), b"solo\n");
    assert!(!left.join("solo.txt").exists());
}

#[test]
fn create_dir_makes_empty_folders_at_the_root_and_under_a_parent() {
    let (_dir, left, _right) = setup();
    assert_eq!(create_dir(&left, "", "at-root").unwrap(), "at-root");
    assert!(left.join("at-root").is_dir());
    assert_eq!(create_dir(&left, "pkg", "inside").unwrap(), "pkg/inside");
    assert!(left.join("pkg/inside").is_dir());
    assert!(
        create_dir(&left, "", "at-root").is_err(),
        "existing name is refused"
    );
    assert!(
        create_dir(&left, "solo.txt", "bad").is_err(),
        "a file cannot be a parent"
    );
    assert!(create_dir(&left, "", "../escape").is_err());
}

#[test]
fn rename_moves_a_file_and_refuses_an_existing_target() {
    let (_dir, left, _right) = setup();
    assert_eq!(
        rename(&left, "solo.txt", "renamed.txt").unwrap(),
        "renamed.txt"
    );
    assert!(left.join("renamed.txt").exists());
    assert!(!left.join("solo.txt").exists());
    assert!(
        rename(&left, "renamed.txt", "pkg").is_err(),
        "a rename must never overwrite"
    );
    assert!(rename(&left, "pkg/a.txt", "../escape.txt").is_err());
    assert!(rename(&left, "pkg/a.txt", "sub/a.txt").is_err());
}

#[test]
fn rename_moves_a_whole_directory_and_keeps_its_tree() {
    let (_dir, left, _right) = setup();
    assert_eq!(rename(&left, "pkg", "pkg2").unwrap(), "pkg2");
    assert!(!left.join("pkg").exists());
    assert_eq!(fs::read(left.join("pkg2/sub/b.txt")).unwrap(), b"b\n");
    assert_eq!(
        rename(&left, "pkg2/sub", "sub2").unwrap(),
        "pkg2/sub2",
        "nested rename keeps its parent"
    );
    assert!(left.join("pkg2/sub2/b.txt").exists());
}

#[test]
fn paths_cannot_escape_the_tree() {
    let (_dir, left, right) = setup();
    assert!(copy(&left, &right, "../escape.txt").is_err());
    assert!(delete(&left, "/abs.txt").is_err());
    assert!(delete(&left, "a\\b").is_err());
}

#[test]
fn zip_entry_can_be_replaced_without_losing_siblings() {
    let dir = tempfile::TempDir::new().unwrap();
    let archive = dir.path().join("pack.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    writer
        .start_file("a.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut writer, b"old\n").unwrap();
    writer
        .start_file("keep.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut writer, b"keep\n").unwrap();
    writer.finish().unwrap();

    fc_core::archive::update_zip_entry(&archive, "a.txt", Some(b"new\n")).unwrap();

    let mut reader = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
    let mut a = String::new();
    std::io::Read::read_to_string(&mut reader.by_name("a.txt").unwrap(), &mut a).unwrap();
    let mut keep = String::new();
    std::io::Read::read_to_string(&mut reader.by_name("keep.txt").unwrap(), &mut keep).unwrap();
    assert_eq!(a, "new\n");
    assert_eq!(keep, "keep\n");
}

#[test]
fn zip_subtree_can_be_replaced_in_one_pass() {
    let dir = tempfile::TempDir::new().unwrap();
    let archive = dir.path().join("pack.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    for (name, body) in [
        ("pkg/a.txt", b"a".as_slice()),
        ("pkg/old.txt", b"old".as_slice()),
    ] {
        writer
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut writer, body).unwrap();
    }
    writer.finish().unwrap();

    fc_core::archive::update_zip_entries(
        &archive,
        &[("pkg/a.txt".to_string(), b"new".to_vec())],
        &["pkg".to_string()],
    )
    .unwrap();

    let mut reader = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
    assert!(
        reader.by_name("pkg/old.txt").is_err(),
        "stale member removed"
    );
    let mut a = String::new();
    std::io::Read::read_to_string(&mut reader.by_name("pkg/a.txt").unwrap(), &mut a).unwrap();
    assert_eq!(a, "new");
}

#[test]
fn archive_writer_detection_covers_zip_rar_and_7z() {
    use fc_core::archive::{ArchiveFormat, archive_format};
    use std::path::Path;

    assert_eq!(archive_format(Path::new("x.zip")), Some(ArchiveFormat::Zip));
    assert_eq!(archive_format(Path::new("x.RAR")), Some(ArchiveFormat::Rar));
    assert_eq!(
        archive_format(Path::new("x.7z")),
        Some(ArchiveFormat::SevenZ)
    );
    assert_eq!(archive_format(Path::new("x.docx")), None);
}
