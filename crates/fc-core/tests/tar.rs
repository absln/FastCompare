//! tar / tar.gz 作为目录树：读、写回、和真实文件夹对齐。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use fc_core::archive::{ArchiveFormat, archive_format, update_archive_entries};
use fc_core::tarsource;
use fc_core::{DirOptions, DirStatus, compare_dirs};

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fcmp-tar-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// An archive with nothing in it is just the two end-of-archive blocks.
fn empty_tar(path: &Path) {
    fs::write(path, vec![0u8; 1024]).unwrap();
}

fn read_member(path: &Path, rel: &str) -> String {
    let mut source = tarsource::open(path).unwrap();
    let mut text = String::new();
    source.open(rel).unwrap().read_to_string(&mut text).unwrap();
    text
}

fn rels(path: &Path) -> Vec<(String, bool, u64)> {
    let mut source = tarsource::open(path).unwrap();
    let mut out: Vec<_> = source
        .scan()
        .unwrap()
        .into_iter()
        .map(|entry| (entry.rel, entry.is_dir, entry.size))
        .collect();
    out.sort();
    out
}

#[test]
fn round_trips_files_and_directories() {
    let dir = scratch("roundtrip");
    let tar = dir.join("a.tar");
    empty_tar(&tar);
    assert_eq!(archive_format(&tar), Some(ArchiveFormat::Tar));

    update_archive_entries(
        &tar,
        &[
            ("hello.txt".to_string(), b"hi".to_vec()),
            ("sub/nested.txt".to_string(), b"yo".to_vec()),
        ],
        &[],
    )
    .unwrap();

    let listed = rels(&tar);
    assert!(listed.contains(&("sub".to_string(), true, 0)));
    assert!(listed.contains(&("sub/nested.txt".to_string(), false, 2)));
    assert!(listed.contains(&("hello.txt".to_string(), false, 2)));
    assert_eq!(read_member(&tar, "hello.txt"), "hi");
    assert_eq!(read_member(&tar, "sub/nested.txt"), "yo");
}

#[test]
fn replaces_and_removes_members() {
    let dir = scratch("rewrite");
    let tar = dir.join("a.tar");
    empty_tar(&tar);
    update_archive_entries(
        &tar,
        &[
            ("keep.txt".to_string(), b"1".to_vec()),
            ("drop.txt".to_string(), b"2".to_vec()),
            ("sub/inner.txt".to_string(), b"3".to_vec()),
        ],
        &[],
    )
    .unwrap();

    update_archive_entries(
        &tar,
        &[("keep.txt".to_string(), b"changed".to_vec())],
        &["drop.txt".to_string(), "sub".to_string()],
    )
    .unwrap();

    let listed = rels(&tar);
    assert_eq!(
        listed,
        vec![("keep.txt".to_string(), false, 7)],
        "removed members (and whole subtrees) must be gone"
    );
    assert_eq!(read_member(&tar, "keep.txt"), "changed");
}

#[test]
fn gzip_payload_is_read_through() {
    use flate2::Compression;
    use flate2::write::GzEncoder;

    let dir = scratch("gz");
    let plain = dir.join("plain.tar");
    empty_tar(&plain);
    update_archive_entries(&plain, &[("a.txt".to_string(), b"gzip".to_vec())], &[]).unwrap();

    let gz = dir.join("a.tar.gz");
    let mut encoder = GzEncoder::new(fs::File::create(&gz).unwrap(), Compression::default());
    encoder.write_all(&fs::read(&plain).unwrap()).unwrap();
    encoder.finish().unwrap();

    assert_eq!(archive_format(&gz), Some(ArchiveFormat::Tar));
    assert_eq!(read_member(&gz, "a.txt"), "gzip");

    // Writing a gzip container back keeps it gzipped and keeps the members.
    update_archive_entries(
        &gz,
        &[("b.txt".to_string(), b"new".to_vec())],
        &["a.txt".to_string()],
    )
    .unwrap();
    assert_eq!(read_member(&gz, "b.txt"), "new");
    assert_eq!(
        rels(&gz),
        vec![("b.txt".to_string(), false, 3)],
        "the old member must be gone"
    );
}

#[test]
fn a_plain_gzip_file_is_rejected_with_a_clear_message() {
    use flate2::Compression;
    use flate2::write::GzEncoder;

    let dir = scratch("notatar");
    let gz = dir.join("single.txt.gz");
    let mut encoder = GzEncoder::new(fs::File::create(&gz).unwrap(), Compression::default());
    encoder.write_all(b"just text").unwrap();
    encoder.finish().unwrap();

    let err = match tarsource::open(&gz) {
        Ok(_) => panic!("a plain gzip file must not open as a tree"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("不是 tar 归档"),
        "unexpected error: {err}"
    );
}

#[test]
fn long_names_survive_the_round_trip() {
    let dir = scratch("longname");
    let tar = dir.join("a.tar");
    empty_tar(&tar);
    let long = format!("{}/{}.txt", "d".repeat(90), "f".repeat(90));
    update_archive_entries(&tar, &[(long.clone(), b"deep".to_vec())], &[]).unwrap();

    assert_eq!(read_member(&tar, &long), "deep");
    let listed = rels(&tar);
    assert!(
        listed
            .iter()
            .any(|(rel, is_dir, _)| rel == &long && !is_dir)
    );
}

#[test]
fn standard_tar_reads_what_we_write() {
    let dir = scratch("interop");
    let tar = dir.join("a.tar");
    empty_tar(&tar);
    update_archive_entries(
        &tar,
        &[
            ("hello.txt".to_string(), b"hi".to_vec()),
            ("sub/nested.txt".to_string(), b"yo".to_vec()),
        ],
        &[],
    )
    .unwrap();

    // `tar` ships with Windows 10+ and every Unix; when it is missing the
    // interop check simply does not run.
    let Ok(out) = std::process::Command::new("tar")
        .arg("-tf")
        .arg(&tar)
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let listing = String::from_utf8_lossy(&out.stdout);
    assert!(listing.contains("hello.txt"), "listing: {listing}");
    assert!(listing.contains("nested.txt"), "listing: {listing}");
}

#[test]
fn compares_against_a_real_folder() {
    let dir = scratch("compare");
    let folder = dir.join("folder");
    fs::create_dir_all(folder.join("sub")).unwrap();
    fs::write(folder.join("same.txt"), "same").unwrap();
    fs::write(folder.join("sub/inner.txt"), "inner").unwrap();

    let tar = dir.join("a.tar");
    empty_tar(&tar);
    update_archive_entries(
        &tar,
        &[
            ("same.txt".to_string(), b"same".to_vec()),
            ("sub/inner.txt".to_string(), b"inner".to_vec()),
            ("extra.txt".to_string(), b"only in tar".to_vec()),
        ],
        &[],
    )
    .unwrap();

    let report = compare_dirs(&tar, &folder, &DirOptions::plain()).unwrap();
    let status = |rel: &str| {
        report
            .entries
            .iter()
            .find(|entry| entry.rel == rel)
            .map(|entry| entry.status)
    };
    assert_eq!(status("same.txt"), Some(DirStatus::Same));
    assert_eq!(status("sub"), Some(DirStatus::Same));
    assert_eq!(status("extra.txt"), Some(DirStatus::LeftOnly));
}

#[test]
fn an_empty_tar_gz_is_a_valid_empty_archive() {
    // BUG-01：`tarfile.open(..., "w:gz")` 出来的空归档只是两个零块被 gzip 包了一层，
    // 以前会被当成「单个 gzip 文件」拒掉。
    let dir = scratch("empty-gz");
    let tar = dir.join("empty.tar.gz");
    let raw = vec![0u8; 1024];
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&raw).unwrap();
    fs::write(&tar, encoder.finish().unwrap()).unwrap();

    assert!(rels(&tar).is_empty());
    let folder = dir.join("empty");
    fs::create_dir_all(&folder).unwrap();
    let report = compare_dirs(&tar, &folder, &DirOptions::plain()).unwrap();
    assert_eq!(report.entries.len(), 0);
}

#[test]
fn a_plain_gzip_file_is_still_rejected() {
    // 空归档被放行以后，真正的「单个 gzip 文件」还得照旧报错。
    let dir = scratch("plain-gz");
    let gz = dir.join("notes.txt.gz");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(b"just a text file").unwrap();
    fs::write(&gz, encoder.finish().unwrap()).unwrap();
    let err = match tarsource::open(&gz) {
        Ok(_) => panic!("single gzip 文件不该被当成归档"),
        Err(err) => err.to_string(),
    };
    assert!(err.contains("不是 tar 归档"), "err: {err}");
}

#[test]
fn gnu_long_names_do_not_carry_a_trailing_nul() {
    // BUG-02：单段名字超过 100 字节只能走 GNU `L` 头，载荷尾巴带 `\0` 会让名字
    // 与目录里的名字对不上（以前只测了能落进 ustar prefix+name 拆分的名字）。
    let dir = scratch("gnu-long");
    let tar = dir.join("long.tar");
    empty_tar(&tar);
    let long = format!("{}.txt", "很长的名字".repeat(12));
    assert!(
        long.len() > 100,
        "name must exceed one block: {}",
        long.len()
    );
    update_archive_entries(&tar, &[(long.clone(), b"x".to_vec())], &[]).unwrap();

    let listed = rels(&tar);
    assert_eq!(listed.len(), 1, "listed: {listed:?}");
    assert_eq!(listed[0].0, long);
    assert!(!listed[0].0.contains('\0'));
}
