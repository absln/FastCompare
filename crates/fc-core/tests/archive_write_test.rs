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
