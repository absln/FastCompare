//! RAR and 7z are rebuilt from their decoded members; these tests make sure a
//! rewrite keeps untouched files and applies removals and replacements.

use std::io::Cursor;
use std::path::Path;

use fc_core::archive::update_archive_entries;

fn rar_members(path: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    let mut reader = rar_rs::ArchiveReader::open(path).unwrap();
    let refs: Vec<_> = reader
        .entries()
        .map(|entry| {
            (
                entry.id(),
                entry.metadata().name().to_string(),
                entry.metadata().is_dir(),
            )
        })
        .collect();
    let mut out = Vec::new();
    for (id, name, is_dir) in refs {
        out.push((
            name,
            if is_dir {
                None
            } else {
                Some(reader.read_entry(id).unwrap())
            },
        ));
    }
    out
}

fn sevenz_members(path: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    let mut reader = sevenz_rust::SevenZReader::open(path, sevenz_rust::Password::empty()).unwrap();
    let mut out = Vec::new();
    reader
        .for_each_entries(|entry, data| {
            let mut bytes = Vec::new();
            if entry.is_directory {
                out.push((entry.name().to_string(), None));
            } else {
                data.read_to_end(&mut bytes)?;
                out.push((entry.name().to_string(), Some(bytes)));
            }
            Ok(true)
        })
        .unwrap();
    out
}

#[test]
fn rar_keeps_untouched_file_and_directory_times() {
    use rar_rs::{ArchiveWriter, EntryWriteOptions};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("times.rar");
    let file = temp.path().join("keep.txt");
    std::fs::write(&file, b"keep").unwrap();
    let dir = temp.path().join("tree");
    std::fs::create_dir(&dir).unwrap();
    let stamp = |secs: u64| {
        std::fs::FileTimes::new()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs))
    };
    std::fs::set_times(&file, stamp(1_700_000_100)).unwrap();
    std::fs::set_times(&dir, stamp(1_700_000_200)).unwrap();

    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer
        .add_path_as(&file, "keep.txt", EntryWriteOptions::default())
        .unwrap();
    writer.add_directory(&dir, "tree").unwrap();
    writer
        .add_bytes("drop.txt", b"drop", EntryWriteOptions::default())
        .unwrap();
    writer.finish().unwrap();

    update_archive_entries(
        &path,
        &[("added.txt".to_string(), b"added".to_vec())],
        &["drop.txt".to_string()],
    )
    .unwrap();

    let reader = rar_rs::ArchiveReader::open(&path).unwrap();
    let stamps: Vec<(String, bool, u32)> = reader
        .entries()
        .map(|entry| {
            let meta = entry.metadata();
            (meta.name().to_string(), meta.is_dir(), meta.mtime())
        })
        .collect();
    let keep = stamps
        .iter()
        .find(|(name, _, _)| name == "keep.txt")
        .unwrap();
    assert!(!keep.1);
    assert_eq!(keep.2, 1_700_000_100);
    let tree = stamps.iter().find(|(name, _, _)| name == "tree").unwrap();
    assert!(tree.1);
    assert_eq!(tree.2, 1_700_000_200);
}

#[test]
fn sevenz_keeps_untouched_file_time() {
    use sevenz_rust::{SevenZArchiveEntry, SevenZWriter};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("times.7z");
    let file_stamp = 116_444_736_000_000_000u64 + 1_700_000_100 * 10_000_000;
    let mut writer = SevenZWriter::create(&path).unwrap();
    let mut file_entry = SevenZArchiveEntry::new();
    file_entry.name = "keep.txt".to_string();
    file_entry.has_stream = true;
    file_entry.has_last_modified_date = true;
    file_entry.last_modified_date = file_stamp.into();
    writer
        .push_archive_entry(file_entry, Some(Cursor::new(b"keep".to_vec())))
        .unwrap();
    writer
        .push_archive_entry(
            {
                let mut entry = SevenZArchiveEntry::new();
                entry.name = "drop.txt".to_string();
                entry.has_stream = true;
                entry
            },
            Some(Cursor::new(b"drop".to_vec())),
        )
        .unwrap();
    writer.finish().unwrap();

    update_archive_entries(
        &path,
        &[("added.txt".to_string(), b"added".to_vec())],
        &["drop.txt".to_string()],
    )
    .unwrap();

    let reader = sevenz_rust::SevenZReader::open(&path, sevenz_rust::Password::empty()).unwrap();
    let stamps: Vec<_> = reader
        .archive()
        .files
        .iter()
        .map(|entry| {
            (
                entry.name().to_string(),
                entry.is_directory,
                entry.has_last_modified_date,
                entry.last_modified_date,
            )
        })
        .collect();
    let keep = stamps
        .iter()
        .find(|(name, _, _, _)| name == "keep.txt")
        .unwrap();
    assert!(!keep.1);
    assert!(keep.2);
    assert_eq!(keep.3.to_raw(), file_stamp);
}

#[test]
fn an_unreadable_archive_fails_and_leaves_the_file_alone() {
    use fc_core::archive::{rebuild_loss, update_archive_entries_with_progress};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("locked.7z");
    // 加密 / 分卷的 7z 用空口令读不开：写回必须直接报错，原文件一个字节都不动。
    let original = b"7z\xbc\xaf\x27\x1cnot-really-a-header".to_vec();
    std::fs::write(&path, &original).unwrap();

    let err = update_archive_entries_with_progress(
        &path,
        &[("added.txt".to_string(), b"added".to_vec())],
        &[],
        &mut |_| true,
    )
    .unwrap_err();
    assert!(err.to_string().contains("原文件未改动"), "{err}");
    assert_eq!(std::fs::read(&path).unwrap(), original);

    assert!(rebuild_loss(&path).is_some(), "7z 写回要提示丢哪些元数据");
    assert!(rebuild_loss(&temp.path().join("plain.zip")).is_none());
}

#[test]
fn rar_progress_can_be_cancelled_without_touching_the_original() {
    use fc_core::archive::update_archive_entries_with_progress;
    use rar_rs::{ArchiveWriter, EntryWriteOptions};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("cancel.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    for (name, body) in [
        ("one.txt", b"one".as_slice()),
        ("two.txt", b"two".as_slice()),
        ("three.txt", b"three".as_slice()),
        ("four.txt", b"four".as_slice()),
    ] {
        writer
            .add_bytes(name, body, EntryWriteOptions::default())
            .unwrap();
    }
    writer.finish().unwrap();

    let mut seen = Vec::new();
    let result = update_archive_entries_with_progress(
        &path,
        &[("added.txt".to_string(), b"added".to_vec())],
        &[],
        &mut |step| {
            seen.push((step.done, step.total, step.name));
            step.done < 2
        },
    );
    let err = result.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    assert_eq!(seen.first().map(|step| step.1), Some(5));
    assert_eq!(seen.last().map(|step| step.0), Some(2));

    let members = rar_members(&path);
    let names: Vec<_> = members.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, vec!["one.txt", "two.txt", "three.txt", "four.txt"]);
}

#[test]
fn rar_is_rebuilt_with_replacements_and_subtree_removal() {
    use rar_rs::{ArchiveWriter, EntryWriteOptions};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("x.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer
        .add_bytes("keep.txt", b"old", EntryWriteOptions::default())
        .unwrap();
    writer
        .add_bytes("drop.txt", b"drop", EntryWriteOptions::default())
        .unwrap();
    writer
        .add_bytes("tree/a.txt", b"tree", EntryWriteOptions::default())
        .unwrap();
    writer.finish().unwrap();

    update_archive_entries(
        &path,
        &[
            ("keep.txt".to_string(), b"new".to_vec()),
            ("added.txt".to_string(), b"added".to_vec()),
        ],
        &["drop.txt".to_string(), "tree".to_string()],
    )
    .unwrap();

    let members = rar_members(&path);
    let text = |name: &str| {
        members
            .iter()
            .find(|(member, _)| member == name)
            .and_then(|(_, bytes)| bytes.as_deref())
            .map(|bytes| String::from_utf8_lossy(bytes).to_string())
    };
    assert_eq!(text("keep.txt").as_deref(), Some("new"));
    assert_eq!(text("added.txt").as_deref(), Some("added"));
    assert_eq!(text("drop.txt"), None);
    assert_eq!(text("tree/a.txt"), None);
}

#[test]
fn sevenz_is_rebuilt_with_replacements_and_subtree_removal() {
    use sevenz_rust::{SevenZArchiveEntry, SevenZWriter};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("x.7z");
    let mut writer = SevenZWriter::create(&path).unwrap();
    for (name, body) in [
        ("keep.txt", b"old".as_slice()),
        ("drop.txt", b"drop".as_slice()),
        ("tree/a.txt", b"tree".as_slice()),
    ] {
        let mut entry = SevenZArchiveEntry::new();
        entry.name = name.to_string();
        entry.has_stream = true;
        writer
            .push_archive_entry(entry, Some(Cursor::new(body.to_vec())))
            .unwrap();
    }
    writer.finish().unwrap();

    update_archive_entries(
        &path,
        &[
            ("keep.txt".to_string(), b"new".to_vec()),
            ("added.txt".to_string(), b"added".to_vec()),
        ],
        &["drop.txt".to_string(), "tree".to_string()],
    )
    .unwrap();

    let members = sevenz_members(&path);
    let text = |name: &str| {
        members
            .iter()
            .find(|(member, _)| member == name)
            .and_then(|(_, bytes)| bytes.as_deref())
            .map(|bytes| String::from_utf8_lossy(bytes).to_string())
    };
    assert_eq!(text("keep.txt").as_deref(), Some("new"));
    assert_eq!(text("added.txt").as_deref(), Some("added"));
    assert_eq!(text("drop.txt"), None);
    assert_eq!(text("tree/a.txt"), None);
}

#[test]
fn empty_directories_survive_a_zip_rewrite() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("dirs.zip");
    let file = std::fs::File::create(&path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    writer
        .add_directory("seed", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.finish().unwrap();

    fc_core::archive::update_archive_entries_with_dirs(
        &path,
        &[],
        &["empty".to_string(), "empty/nested".to_string()],
        &["empty".to_string()],
        &mut |_| true,
    )
    .unwrap();

    let file = std::fs::File::open(&path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let names: Vec<(String, bool)> = (0..archive.len())
        .map(|index| {
            let entry = archive.by_index(index).unwrap();
            (entry.name().to_string(), entry.is_dir())
        })
        .collect();
    assert!(
        names
            .iter()
            .any(|(name, dir)| name.trim_end_matches('/') == "empty" && *dir)
    );
    assert!(
        names
            .iter()
            .any(|(name, dir)| name.trim_end_matches('/') == "empty/nested" && *dir)
    );
}

#[test]
fn empty_directories_survive_a_rar_rewrite() {
    use rar_rs::ArchiveWriter;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("dirs.rar");
    ArchiveWriter::create(&path).unwrap().finish().unwrap();

    fc_core::archive::update_archive_entries_with_dirs(
        &path,
        &[],
        &["empty".to_string(), "empty/nested".to_string()],
        &["empty".to_string()],
        &mut |_| true,
    )
    .unwrap();

    let members = rar_members(&path);
    assert!(
        members
            .iter()
            .any(|(name, body)| name == "empty" && body.is_none())
    );
    assert!(
        members
            .iter()
            .any(|(name, body)| name == "empty/nested" && body.is_none())
    );
}

/// A directory member holds no bytes, so reading a `.rar` back as a tree used
/// to drop it: a freshly created folder looked like the write had failed.
#[test]
fn rar_tree_source_lists_empty_directories() {
    use fc_core::archive::open_rar;
    use rar_rs::ArchiveWriter;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("tree.rar");
    let scratch = temp.path().join("scratch");
    std::fs::create_dir_all(scratch.join("nested")).unwrap();
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer
        .add_bytes("keep.txt", b"keep", rar_rs::EntryWriteOptions::default())
        .unwrap();
    writer.add_directory(&scratch, "empty").unwrap();
    writer.add_directory(&scratch, "outer").unwrap();
    writer.finish().unwrap();

    let mut source = open_rar(&path).unwrap();
    let manifest = source.scan().unwrap();
    let dir = |rel: &str| {
        manifest
            .iter()
            .find(|entry| entry.rel == rel)
            .map(|entry| entry.is_dir)
    };
    assert_eq!(dir("keep.txt"), Some(false));
    assert_eq!(dir("empty"), Some(true), "空的目录成员应该出现在结果里");
    assert_eq!(dir("outer"), Some(true));
}

#[test]
fn empty_directories_survive_a_sevenz_rewrite() {
    use sevenz_rust::SevenZWriter;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("dirs.7z");
    SevenZWriter::create(&path).unwrap().finish().unwrap();

    fc_core::archive::update_archive_entries_with_dirs(
        &path,
        &[],
        &["empty".to_string(), "empty/nested".to_string()],
        &["empty".to_string()],
        &mut |_| true,
    )
    .unwrap();

    let members = sevenz_members(&path);
    assert!(
        members
            .iter()
            .any(|(name, body)| name == "empty" && body.is_none())
    );
    assert!(
        members
            .iter()
            .any(|(name, body)| name == "empty/nested" && body.is_none())
    );
}

/// Rewriting a container must carry forward the directory members it already
/// had, not only the ones the caller asks for.
#[test]
fn sevenz_rewrite_keeps_an_existing_empty_directory() {
    use sevenz_rust::{SevenZArchiveEntry, SevenZWriter};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("keep-dirs.7z");
    let mut writer = SevenZWriter::create(&path).unwrap();
    let mut dir = SevenZArchiveEntry::new();
    dir.name = "empty".to_string();
    dir.is_directory = true;
    dir.has_stream = false;
    writer
        .push_archive_entry::<Cursor<Vec<u8>>>(dir, None)
        .unwrap();
    let mut file = SevenZArchiveEntry::new();
    file.name = "keep.txt".to_string();
    file.has_stream = true;
    writer
        .push_archive_entry(file, Some(Cursor::new(b"keep".to_vec())))
        .unwrap();
    writer.finish().unwrap();

    fc_core::archive::update_archive_entries_with_dirs(
        &path,
        &[("added.txt".to_string(), b"added".to_vec())],
        &[],
        &[],
        &mut |_| true,
    )
    .unwrap();

    let members = sevenz_members(&path);
    let body = |name: &str| {
        members
            .iter()
            .find(|(member, _)| member == name)
            .map(|(_, body)| body.clone())
    };
    assert_eq!(body("keep.txt"), Some(Some(b"keep".to_vec())));
    assert_eq!(body("added.txt"), Some(Some(b"added".to_vec())));
    assert_eq!(body("empty"), Some(None), "原有的空目录不应该在重写时丢掉");
}
