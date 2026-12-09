use std::fs;
use std::io::Write;

use fc_core::preview::preview;

fn base_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().join("tree");
    fs::create_dir_all(&root).unwrap();
    (dir, root)
}

#[test]
fn text_preview_decodes_and_reports_encoding() {
    let (_dir, root) = base_dir();
    fs::write(root.join("a.txt"), "第一行\nsecond line\n").unwrap();

    let p = preview(&root, "a.txt", 4096).unwrap();
    assert!(!p.binary);
    assert!(p.text.contains("第一行"));
    assert!(p.text.contains("second line"));
    assert!(!p.truncated);
    assert_eq!(p.encoding, "UTF-8");
}

#[test]
fn binary_preview_does_not_decode() {
    let (_dir, root) = base_dir();
    fs::write(root.join("a.bin"), [0u8, 1, 2, 3, 255]).unwrap();
    let p = preview(&root, "a.bin", 4096).unwrap();
    assert!(p.binary);
    assert!(p.text.is_empty());
}

#[test]
fn long_files_are_cut_and_flagged() {
    let (_dir, root) = base_dir();
    let body = "x".repeat(2048);
    fs::write(root.join("big.txt"), &body).unwrap();
    let p = preview(&root, "big.txt", 1024).unwrap();
    assert!(p.truncated);
    assert_eq!(p.shown, 1024);
    assert_eq!(p.text.len(), 1024);
}

#[test]
fn previews_reach_inside_archives() {
    let (_dir, root) = base_dir();
    let archive = root.join("packed.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    writer
        .start_file("inside.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all("打包里的中文\n".as_bytes()).unwrap();
    writer.finish().unwrap();

    let p = preview(&archive, "inside.txt", 4096).unwrap();
    assert!(!p.binary);
    assert!(p.text.contains("打包里的中文"));
}
