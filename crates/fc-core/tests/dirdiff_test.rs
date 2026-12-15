use std::fs;
use std::io::Write;

use fc_core::dirdiff::{
    compare_dirs, compare_sources, open_source, DirOptions, ManifestEntry, Source, Status,
};
use fc_core::DirReport;

fn report(left: &std::path::Path, right: &std::path::Path) -> DirReport {
    compare_dirs(left, right, &DirOptions::plain()).expect("compare should succeed")
}

fn status_of(report: &DirReport, rel: &str) -> Option<Status> {
    report
        .entries
        .iter()
        .find(|e| e.rel == rel)
        .map(|e| e.status)
}

fn entry<'a>(report: &'a DirReport, rel: &str) -> &'a fc_core::DirEntry {
    report
        .entries
        .iter()
        .find(|e| e.rel == rel)
        .unwrap_or_else(|| panic!("missing entry {rel}"))
}

fn make_pair() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(left.join("sub")).unwrap();
    fs::create_dir_all(right.join("sub")).unwrap();
    fs::create_dir_all(left.join("only_left")).unwrap();
    fs::create_dir_all(right.join("only_right")).unwrap();

    fs::write(left.join("same.txt"), b"same\n").unwrap();
    fs::write(right.join("same.txt"), b"same\n").unwrap();

    fs::write(left.join("diff.txt"), b"alpha\n").unwrap();
    fs::write(right.join("diff.txt"), b"beta\n").unwrap();

    fs::write(left.join("only_left.txt"), b"left\n").unwrap();
    fs::write(right.join("only_right.txt"), b"right\n").unwrap();

    fs::write(left.join("sub/a.txt"), b"nested\n").unwrap();
    fs::write(right.join("sub/a.txt"), b"nested\n").unwrap();

    fs::write(left.join("only_left/deep.txt"), b"deep\n").unwrap();
    fs::write(right.join("only_right/deep.txt"), b"deep\n").unwrap();

    (dir, left, right)
}

#[test]
fn folder_to_folder_states() {
    let (_guard, left, right) = make_pair();
    let rep = report(&left, &right);

    assert_eq!(status_of(&rep, "same.txt"), Some(Status::Same));
    assert_eq!(status_of(&rep, "diff.txt"), Some(Status::Different));
    assert_eq!(status_of(&rep, "only_left.txt"), Some(Status::LeftOnly));
    assert_eq!(status_of(&rep, "only_right.txt"), Some(Status::RightOnly));
    assert_eq!(status_of(&rep, "only_left"), Some(Status::LeftOnly));

    // The identical subtree collapses: `sub` becomes one row with one hidden child.
    let sub = entry(&rep, "sub");
    assert_eq!(sub.status, Status::Same);
    assert_eq!(sub.collapsed, 1);
    assert!(!rep.entries.iter().any(|e| e.rel == "sub/a.txt"));

    // A left-only directory hides its contents behind a count.
    let only_left = entry(&rep, "only_left");
    assert_eq!(only_left.collapsed, 1);

    assert_eq!(rep.stats.same, 2); // same.txt + sub/a.txt
    assert_eq!(rep.stats.left_only, 2);
    assert_eq!(rep.stats.right_only, 2);
    assert_eq!(rep.stats.different, 1);
}

#[test]
fn identical_folders_have_no_differences() {
    let dir = tempfile::TempDir::new().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    for root in [&a, &b] {
        fs::create_dir_all(root.join("x/y")).unwrap();
        fs::write(root.join("x/y/z.txt"), b"payload").unwrap();
        fs::write(root.join("top.txt"), b"top").unwrap();
    }
    let rep = report(&a, &b);
    assert!(rep.entries.iter().all(|e| e.status == Status::Same));
    // The whole folder collapses into `x` plus `top.txt`; `x` hides `y/z.txt`.
    assert_eq!(rep.stats.different, 0);
    assert_eq!(entry(&rep, "x").collapsed, 2);
}

#[test]
fn git_directories_are_skipped() {
    let dir = tempfile::TempDir::new().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    fs::create_dir_all(a.join(".git/objects")).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join(".git/objects/pack"), b"binary-ish").unwrap();
    fs::write(a.join("code.txt"), b"code").unwrap();
    fs::write(b.join("code.txt"), b"code").unwrap();

    let rep = report(&a, &b);
    assert!(!rep.entries.iter().any(|e| e.rel.contains(".git")));
    assert_eq!(rep.stats.left_only, 0);
}

#[test]
fn zip_compares_like_a_folder() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    fs::create_dir_all(left.join("sub")).unwrap();
    fs::write(left.join("same.txt"), b"same\n").unwrap();
    fs::write(left.join("diff.txt"), b"alpha\n").unwrap();
    fs::write(left.join("sub/a.txt"), b"nested\n").unwrap();

    // Same tree, packed as a zip with no explicit directory entries.
    let zip_path = dir.path().join("right.zip");
    let file = fs::File::create(&zip_path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    for (name, body) in [
        ("same.txt", "same\n"),
        ("diff.txt", "beta\n"),
        ("sub/a.txt", "nested\n"),
    ] {
        writer.start_file(name, options).unwrap();
        writer.write_all(body.as_bytes()).unwrap();
    }
    writer.finish().unwrap();

    let rep = report(&left, &zip_path);
    assert_eq!(status_of(&rep, "same.txt"), Some(Status::Same));
    assert_eq!(status_of(&rep, "diff.txt"), Some(Status::Different));
    assert_eq!(entry(&rep, "sub").status, Status::Same);
    assert!(rep.left_label.ends_with("left"));
    assert!(rep.right_label.ends_with("right.zip"));
}

#[test]
fn zip_entry_content_is_compared_bytewise() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("payload.zip");
    let file = fs::File::create(&path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    writer.start_file("blob.bin", options).unwrap();
    writer.write_all(&vec![7u8; 4096]).unwrap();
    writer.finish().unwrap();

    let mut source = open_source(&path).unwrap();
    let mut reader = source.open("blob.bin").unwrap();
    let mut body = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut body).unwrap();
    assert_eq!(body, vec![7u8; 4096]);
}

#[test]
fn sevenz_compares_like_a_folder() {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("same.txt"), b"same\n").unwrap();
    fs::write(src.join("diff.txt"), b"alpha\n").unwrap();
    fs::write(src.join("sub/a.txt"), b"nested\n").unwrap();

    let archive = dir.path().join("packed.7z");
    let mut writer = sevenz_rust::SevenZWriter::create(&archive).unwrap();
    writer.push_source_path(&src, |_| true).unwrap();
    writer.finish().unwrap();

    // Change one file after packing, so the folder and the archive differ.
    fs::write(src.join("diff.txt"), b"beta\n").unwrap();

    let rep = report(&src, &archive);
    assert_eq!(status_of(&rep, "same.txt"), Some(Status::Same));
    assert_eq!(status_of(&rep, "diff.txt"), Some(Status::Different));
    assert_eq!(entry(&rep, "sub").status, Status::Same);
    assert!(rep.right_label.ends_with("packed.7z"));
}

#[test]
fn rar_compares_like_a_folder() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    fs::create_dir_all(&left).unwrap();
    fs::write(left.join("same.txt"), b"same\n").unwrap();
    fs::write(left.join("first.txt"), b"alpha\n").unwrap();

    // Build a real RAR so the reader path is exercised, not just the dispatch.
    let archive = dir.path().join("packed.rar");
    let mut writer = rar_rs::ArchiveWriter::create(&archive).unwrap();
    writer
        .add_bytes("same.txt", b"same\n", Default::default())
        .unwrap();
    writer
        .add_bytes("first.txt", b"beta\n", Default::default())
        .unwrap();
    writer.finish().unwrap();

    let rep = report(&left, &archive);
    assert_eq!(status_of(&rep, "same.txt"), Some(Status::Same));
    assert_eq!(status_of(&rep, "first.txt"), Some(Status::Different));
    assert!(rep.right_label.ends_with("packed.rar"));
}

#[test]
fn local_files_report_their_modification_time() {
    let (dir, left, _right) = make_pair();
    let rep = report(&left, &left);
    let file = entry(&rep, "same.txt");
    let stamp = file.left_mtime.expect("local files carry an mtime");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert!(
        (now - stamp).abs() < 3_600_000,
        "mtime {stamp} should be close to now {now}"
    );
    drop(dir);
}

/// Same bytes, different timestamp: reported as identical but flagged minor,
/// which is what the "Minor" view filters on.
#[test]
fn same_bytes_with_newer_time_is_minor() {
    let mut left = MemSource {
        mtime: 1_600_000_000_000,
        files: vec![("a.txt", b"hello\n".to_vec())],
    };
    let mut right = MemSource {
        mtime: 1_700_000_000_000,
        files: vec![("a.txt", b"hello\n".to_vec())],
    };
    let rep = compare_sources(&mut left, &mut right, &DirOptions::plain()).unwrap();
    let file = entry(&rep, "a.txt");
    assert_eq!(file.status, Status::Same);
    assert!(file.minor, "newer timestamp should be flagged");
    assert_eq!(rep.stats.minor, 1);
    assert_eq!(rep.stats.same, 1);
}

/// Two sources that never touch the disk, so timestamps can be chosen freely.
struct MemSource {
    mtime: i64,
    files: Vec<(&'static str, Vec<u8>)>,
}

impl Source for MemSource {
    fn scan(&mut self) -> std::io::Result<Vec<ManifestEntry>> {
        Ok(self
            .files
            .iter()
            .map(|(rel, data)| ManifestEntry {
                rel: (*rel).to_string(),
                is_dir: false,
                size: data.len() as u64,
                mtime: Some(self.mtime),
            })
            .collect())
    }

    fn open(&mut self, rel: &str) -> std::io::Result<Box<dyn std::io::Read + '_>> {
        let data = self
            .files
            .iter()
            .find(|(name, _)| *name == rel)
            .map(|(_, data)| data.clone())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, rel))?;
        Ok(Box::new(std::io::Cursor::new(data)))
    }

    fn label(&self) -> String {
        "memory".to_string()
    }
}

/// A zip written from a folder keeps the same wall-clock times, so nothing
/// should show up as "minor" – this is the guard against reading DOS timestamps
/// as UTC (which shifted every entry by the machine's offset).
#[test]
fn zip_entries_keep_local_timestamps() {
    use chrono::{Datelike, Timelike};
    use std::io::Write as _;

    let dir = tempfile::TempDir::new().unwrap();
    let folder = dir.path().join("src");
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("same.txt");
    fs::write(&file, b"same\n").unwrap();

    let modified = fs::metadata(&file).unwrap().modified().unwrap();
    let local: chrono::DateTime<chrono::Local> = modified.into();
    let stamp = zip::DateTime::from_date_and_time(
        local.year() as u16,
        local.month() as u8,
        local.day() as u8,
        local.hour() as u8,
        local.minute() as u8,
        local.second() as u8,
    )
    .expect("valid DOS timestamp");

    let archive = dir.path().join("packed.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    let options = zip::write::SimpleFileOptions::default().last_modified_time(stamp);
    writer.start_file("same.txt", options).unwrap();
    writer.write_all(b"same\n").unwrap();
    writer.finish().unwrap();

    let rep = report(&folder, &archive);
    let entry = entry(&rep, "same.txt");
    assert_eq!(entry.status, Status::Same);
    assert!(!entry.minor, "zip timestamp should match the folder's");
    assert_eq!(rep.stats.minor, 0);
}

#[test]
fn broken_archive_format_is_reported() {
    let dir = tempfile::TempDir::new().unwrap();
    let fake = dir.path().join("x.rar");
    fs::write(&fake, b"not really rar").unwrap();
    let err = compare_dirs(&fake, &fake, &DirOptions::plain()).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("RAR"));
}

#[test]
fn tar_is_still_refused_with_a_clear_message() {
    let dir = tempfile::TempDir::new().unwrap();
    let fake = dir.path().join("x.tar");
    fs::write(&fake, b"not really tar").unwrap();
    let err = compare_dirs(&fake, &fake, &DirOptions::plain()).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
    assert!(err.to_string().contains("zip / rar / 7z"));
}
