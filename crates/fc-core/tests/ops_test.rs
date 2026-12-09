use std::fs;

use fc_core::ops::{copy, delete, move_entry};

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
    assert!(!left.join("pkg").exists());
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
fn move_copies_then_removes_the_source() {
    let (_dir, left, right) = setup();
    let result = move_entry(&left, &right, "solo.txt").unwrap();
    assert_eq!(result.copied_files, 1);
    assert_eq!(fs::read(right.join("solo.txt")).unwrap(), b"solo\n");
    assert!(!left.join("solo.txt").exists());
}

#[test]
fn paths_cannot_escape_the_tree() {
    let (_dir, left, right) = setup();
    assert!(copy(&left, &right, "../escape.txt").is_err());
    assert!(delete(&left, "/abs.txt").is_err());
    assert!(delete(&left, "a\\b").is_err());
}

#[test]
fn archives_refuse_writes() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    fs::create_dir_all(&left).unwrap();
    fs::write(left.join("a.txt"), b"a\n").unwrap();
    let archive = dir.path().join("x.zip");
    fs::copy(&archive, &archive).ok();
    let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    writer
        .start_file("a.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut writer, b"a\n").unwrap();
    writer.finish().unwrap();

    let err = copy(&left, &archive, "a.txt").unwrap_err();
    assert!(err.to_string().contains("归档"));
}
