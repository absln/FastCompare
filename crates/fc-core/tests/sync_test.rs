use std::fs;
use std::io::Write;

use fc_core::dirdiff::{compare_dirs, DirOptions, Status};
use fc_core::sync::{apply, plan, Direction, SyncState};
use fc_core::DirReport;

fn report(left: &std::path::Path, right: &std::path::Path) -> DirReport {
    compare_dirs(left, right, &DirOptions::plain()).unwrap()
}

fn make_dirs() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(left.join("sub")).unwrap();
    fs::create_dir_all(&right).unwrap();

    fs::write(left.join("same.txt"), b"same\n").unwrap();
    fs::write(right.join("same.txt"), b"same\n").unwrap();

    fs::write(left.join("diff.txt"), b"left version\n").unwrap();
    fs::write(right.join("diff.txt"), b"right version\n").unwrap();

    fs::write(left.join("only_left.txt"), b"left only\n").unwrap();
    fs::write(right.join("only_right.txt"), b"right only\n").unwrap();

    fs::write(left.join("sub/deep.txt"), b"deep\n").unwrap();
    (dir, left, right)
}

#[test]
fn plan_never_deletes_and_reports_skips() {
    let (_dir, left, right) = make_dirs();
    let plan = plan(&report(&left, &right), Direction::LeftToRight);

    let state = |rel: &str| {
        plan.actions
            .iter()
            .find(|a| a.rel == rel)
            .map(|a| a.state)
    };
    assert_eq!(state("only_left.txt"), Some(SyncState::Create));
    assert_eq!(state("diff.txt"), Some(SyncState::Overwrite));
    assert_eq!(state("sub"), Some(SyncState::Create));
    // Only on the target: kept, and visible as a skip rather than a deletion.
    assert_eq!(state("only_right.txt"), Some(SyncState::Skip));
    assert_eq!(state("same.txt"), None, "identical rows are not listed");
    assert_eq!(plan.overwrites, 1);
}

#[test]
fn apply_copies_subtrees_and_leaves_target_only_items() {
    let (_dir, left, right) = make_dirs();
    let plan = plan(&report(&left, &right), Direction::LeftToRight);
    let result = apply(&left, &right, &plan).unwrap();

    assert_eq!(result.errors.len(), 0);
    assert!(result.copied_files >= 3, "only_left, deep, overwrite");

    assert_eq!(fs::read(right.join("only_left.txt")).unwrap(), b"left only\n");
    assert_eq!(fs::read(right.join("diff.txt")).unwrap(), b"left version\n");
    assert_eq!(fs::read(right.join("sub/deep.txt")).unwrap(), b"deep\n");
    assert_eq!(
        fs::read(right.join("only_right.txt")).unwrap(),
        b"right only\n",
        "nothing is deleted"
    );

    let after = report(&left, &right);
    assert_eq!(
        after
            .entries
            .iter()
            .find(|e| e.rel == "only_right.txt")
            .unwrap()
            .status,
        Status::RightOnly
    );
    // The copy carries the source timestamp, so nothing turns into "minor".
    assert!(!after.entries.iter().any(|e| e.minor));
}

#[test]
fn reverse_direction_treats_the_right_side_as_source() {
    let (_dir, left, right) = make_dirs();
    let plan = plan(&report(&left, &right), Direction::RightToLeft);
    let result = apply(&right, &left, &plan).unwrap();
    assert_eq!(result.errors.len(), 0);
    assert_eq!(fs::read(left.join("only_right.txt")).unwrap(), b"right only\n");
    assert_eq!(fs::read(left.join("diff.txt")).unwrap(), b"right version\n");
    assert!(left.join("only_left.txt").exists(), "kept on target side");
}

#[test]
fn type_clashes_are_skipped_instead_of_forced() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("l");
    let right = dir.path().join("r");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(right.join("thing")).unwrap();
    fs::write(left.join("thing"), b"i am a file\n").unwrap();

    let plan = plan(&report(&left, &right), Direction::LeftToRight);
    let clash = plan
        .actions
        .iter()
        .find(|a| a.rel == "thing")
        .expect("clash is reported");
    assert_eq!(clash.state, SyncState::Skip);
    assert!(clash.note.contains("人工"));

    let result = apply(&left, &right, &plan).unwrap();
    assert_eq!(result.errors.len(), 0);
    assert!(right.join("thing").is_dir(), "target left untouched");
}

#[test]
fn archives_cannot_be_a_target() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("l");
    fs::create_dir_all(&left).unwrap();
    fs::write(left.join("a.txt"), b"a\n").unwrap();

    let archive = dir.path().join("packed.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    writer
        .start_file("a.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"a\n").unwrap();
    writer.finish().unwrap();

    let plan = plan(&report(&left, &archive), Direction::LeftToRight);
    let err = apply(&left, &archive, &plan).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("只读"));
}
