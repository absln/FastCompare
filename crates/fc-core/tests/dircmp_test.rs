use std::fs;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fc_core::dircmp::{self, DEFAULT_LIMIT, DirPage};
use fc_core::dirdiff::{ContentMode, DirOptions, Status};

fn open(left: &std::path::Path, right: &std::path::Path, opts: DirOptions) -> fc_core::DirSession {
    let cancel = Arc::new(AtomicBool::new(false));
    dircmp::open(left, right, opts, DEFAULT_LIMIT, cancel, &mut |_| {}).expect("open should work")
}

fn root(session: &mut fc_core::DirSession) -> DirPage {
    session.children("", 0, 1000).expect("root should list")
}

fn by_name<'a>(page: &'a DirPage, name: &str) -> &'a fc_core::DirNode {
    page.entries
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}

fn pair() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(left.join("sub")).unwrap();
    fs::create_dir_all(right.join("sub")).unwrap();
    fs::create_dir_all(left.join("same_dir")).unwrap();
    fs::create_dir_all(right.join("same_dir")).unwrap();
    fs::create_dir_all(left.join("empty")).unwrap();
    fs::create_dir_all(right.join("empty")).unwrap();
    fs::create_dir_all(left.join("gone/deep")).unwrap();

    fs::write(left.join("same.txt"), b"same\n").unwrap();
    fs::write(right.join("same.txt"), b"same\n").unwrap();
    fs::write(left.join("size.txt"), b"longer\n").unwrap();
    fs::write(right.join("size.txt"), b"x\n").unwrap();
    fs::write(left.join("only_left.txt"), b"left\n").unwrap();
    fs::write(right.join("only_right.txt"), b"right\n").unwrap();
    fs::write(left.join("same_dir/a.txt"), b"a\n").unwrap();
    fs::write(right.join("same_dir/a.txt"), b"a\n").unwrap();
    fs::write(left.join("sub/one.txt"), b"one\n").unwrap();
    fs::write(right.join("sub/one.txt"), b"one\n").unwrap();
    fs::write(left.join("sub/only.txt"), b"only\n").unwrap();
    fs::write(left.join("gone/deep/a.txt"), b"a\n").unwrap();
    fs::write(left.join("gone/deep/b.txt"), b"b\n").unwrap();

    (dir, left, right)
}

#[test]
fn root_states_come_from_size_and_kind() {
    let (_guard, left, right) = pair();
    let mut s = open(&left, &right, DirOptions::plain());
    let page = root(&mut s);

    assert_eq!(by_name(&page, "same.txt").status, Status::Same);
    assert_eq!(by_name(&page, "size.txt").status, Status::Different);
    assert_eq!(by_name(&page, "only_left.txt").status, Status::LeftOnly);
    assert_eq!(by_name(&page, "only_right.txt").status, Status::RightOnly);
    assert_eq!(by_name(&page, "same_dir").status, Status::Same);
    assert_eq!(by_name(&page, "empty").status, Status::Same);
    assert_eq!(by_name(&page, "gone").status, Status::LeftOnly);
    assert_eq!(by_name(&page, "gone").children, 1);
    assert_eq!(by_name(&page, "gone").collapsed, 3);
    assert!(page.total >= 8);
}

#[test]
fn nested_rows_only_appear_when_asked_for() {
    let (_guard, left, right) = pair();
    let mut s = open(&left, &right, DirOptions::plain());
    let page = root(&mut s);
    assert!(!page.entries.iter().any(|e| e.rel == "sub/one.txt"));

    let sub = s.children("sub", 0, 100).expect("sub should list");
    assert_eq!(sub.total, 2);
    assert_eq!(by_name(&sub, "one.txt").status, Status::Same);
    assert_eq!(by_name(&sub, "only.txt").status, Status::LeftOnly);
    assert_eq!(by_name(&sub, "one.txt").depth, 2);
}

#[test]
fn crc_mode_reads_once_then_answers_from_cache() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("l");
    let right = temp.path().join("r");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("same.bin"), b"1234567890").unwrap();
    fs::write(right.join("same.bin"), b"1234567890").unwrap();
    fs::write(left.join("diff.bin"), b"abcdefghij").unwrap();
    fs::write(right.join("diff.bin"), b"abcdefghix").unwrap();

    let store = temp.path().join("crc-cache.json");
    let cache = Arc::new(std::sync::Mutex::new(fc_core::CrcCache::load(&store)));
    let opts = DirOptions {
        ignore_git: true,
        content: ContentMode::Crc,
    };
    let scan = |cache: Arc<std::sync::Mutex<fc_core::CrcCache>>| {
        dircmp::open_cached(
            &left,
            &right,
            opts,
            DEFAULT_LIMIT,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
            cache,
        )
        .expect("open should work")
    };

    let mut first = scan(cache.clone());
    // 第一遍：两个文件都要读出来算 CRC，缓存里一个都没命中。
    assert_eq!(first.content_read(), 2);
    assert_eq!(first.content_from_cache(), 0);
    let page = root(&mut first);
    assert_eq!(by_name(&page, "same.bin").status, Status::Same);
    assert_eq!(by_name(&page, "diff.bin").status, Status::Different);
    cache.lock().unwrap().save().expect("cache should save");
    assert_eq!(cache.lock().unwrap().len(), 4, "两个文件两侧各一条");

    // 第二遍：大小和时间都没变，结论直接从缓存拿，一个字节都不读。
    let mut second = scan(Arc::new(std::sync::Mutex::new(fc_core::CrcCache::load(
        &store,
    ))));
    assert_eq!(second.content_read(), 2);
    assert_eq!(second.content_from_cache(), 2);
    let page = root(&mut second);
    assert_eq!(by_name(&page, "same.bin").status, Status::Same);
    assert_eq!(by_name(&page, "diff.bin").status, Status::Different);
}

#[test]
fn same_size_but_different_bytes_is_only_caught_with_content_check() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("l");
    let right = temp.path().join("r");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("a.bin"), b"abcd").unwrap();
    fs::write(right.join("a.bin"), b"abce").unwrap();

    let with = open(&left, &right, DirOptions::plain());
    let mut with = with;
    let page = root(&mut with);
    assert_eq!(by_name(&page, "a.bin").status, Status::Different);

    let mut none = open(&left, &right, DirOptions::quick());
    let page = root(&mut none);
    assert_eq!(by_name(&page, "a.bin").status, Status::Same);
}

#[test]
fn manual_verdict_clears_a_timestamp_only_difference() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("l");
    let right = temp.path().join("r");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    // 同大小、内容不同：二进制档会把它判成差异。
    fs::write(left.join("copy.bin"), b"abcd").unwrap();
    fs::write(right.join("copy.bin"), b"abce").unwrap();

    let mut s = open(&left, &right, DirOptions::plain());
    let page = root(&mut s);
    assert_eq!(by_name(&page, "copy.bin").status, Status::Different);
    assert_eq!(s.content_of("copy.bin"), Some(false));

    // 手工复核给出相反结论（比如外面已经确认过这两份等价）→ 这一行立刻变同，统计同步。
    s.set_content("copy.bin", true);
    let page = root(&mut s);
    assert_eq!(by_name(&page, "copy.bin").status, Status::Same);
    assert_eq!(s.content_of("copy.bin"), Some(true));
    assert_eq!(s.stats().different, 0);
    assert_eq!(s.stats().same, 1);
}

#[test]
fn deep_check_reads_each_file_once_and_caches_the_verdict() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("l");
    let right = temp.path().join("r");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("a.bin"), b"abcd").unwrap();
    fs::write(right.join("a.bin"), b"abce").unwrap(); // 同大小、内容不同
    fs::write(left.join("b.bin"), b"same").unwrap();
    fs::write(right.join("b.bin"), b"same").unwrap(); // 同大小、内容相同
    fs::write(left.join("c.bin"), b"long").unwrap();
    fs::write(right.join("c.bin"), b"x").unwrap(); // 大小不同，不该被读

    let mut s = open(&left, &right, DirOptions::plain());
    assert!(s.content_check());
    // 三对都进了判定集：a / b 要逐个块读，c 只凭大小就判掉了（不读盘）。
    assert_eq!(s.content_read(), 3);

    let page = root(&mut s);
    assert_eq!(by_name(&page, "a.bin").status, Status::Different);
    assert_eq!(by_name(&page, "b.bin").status, Status::Same);
    assert_eq!(by_name(&page, "c.bin").status, Status::Different);

    // 再读几遍同一层：结论不变，也不会重新判定 / 重新读盘（计数停在 3）。
    for _ in 0..3 {
        let page = root(&mut s);
        assert_eq!(by_name(&page, "a.bin").status, Status::Different);
        assert_eq!(s.content_read(), 3);
    }

    let stats = s.stats();
    assert_eq!(stats.same, 1, "b.bin");
    assert_eq!(stats.different, 2, "a.bin + c.bin");

    let mut quick = open(&left, &right, DirOptions::quick());
    assert!(!quick.content_check());
    assert_eq!(quick.content_read(), 0);
    let page = root(&mut quick);
    assert_eq!(by_name(&page, "a.bin").status, Status::Same);
}

#[test]
fn picking_offset_and_limit_pages_the_directory() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("l");
    let right = temp.path().join("r");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    for (i, name) in ["a", "b", "c", "d", "e"].iter().enumerate() {
        fs::write(left.join(format!("{name}.txt")), format!("{i}")).unwrap();
        fs::write(right.join(format!("{name}.txt")), format!("{i}")).unwrap();
    }
    let mut s = open(&left, &right, DirOptions::plain());
    let page = s.children("", 2, 2).unwrap();
    assert_eq!(page.total, 5);
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.entries[0].name, "c.txt");
    assert_eq!(page.entries[1].name, "d.txt");
    assert_eq!(page.offset, 2);
}

#[test]
fn empty_folder_lists_as_an_empty_page() {
    let (_guard, left, right) = pair();
    let mut s = open(&left, &right, DirOptions::plain());
    let page = s.children("empty", 0, 10).unwrap();
    assert_eq!(page.total, 0);
    assert!(page.entries.is_empty());
}

#[test]
fn minor_marks_same_bytes_with_a_different_timestamp() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("l");
    let right = temp.path().join("r");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("a.txt"), b"hello").unwrap();
    fs::write(right.join("a.txt"), b"hello").unwrap();
    let stamp = |path: &std::path::Path, secs: u64| {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        let times = fs::FileTimes::new()
            .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .set_accessed(SystemTime::now());
        file.set_times(times).unwrap();
    };
    stamp(&left.join("a.txt"), 1_700_000_000);
    stamp(&right.join("a.txt"), 1_700_000_010);

    let mut s = open(&left, &right, DirOptions::plain());
    let page = root(&mut s);
    let entry = by_name(&page, "a.txt");
    assert_eq!(entry.status, Status::Same);
    assert!(entry.minor);
    assert_eq!(s.stats().minor, 1);
}

#[test]
fn git_folder_is_skipped_by_default() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("l");
    let right = temp.path().join("r");
    fs::create_dir_all(left.join(".git")).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join(".git/config"), b"x").unwrap();

    let mut s = open(&left, &right, DirOptions::plain());
    let page = root(&mut s);
    assert!(!page.entries.iter().any(|e| e.name == ".git"));
}

#[test]
fn a_cancelled_scan_stops_before_listing() {
    let (_guard, left, right) = pair();
    let cancel = Arc::new(AtomicBool::new(true));
    let err = dircmp::open(
        &left,
        &right,
        DirOptions::plain(),
        DEFAULT_LIMIT,
        cancel,
        &mut |_| {},
    )
    .err()
    .expect("cancelled scan must fail");
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
}

/// UX-56：右键「内容比较」走的是**按规则**判定，不是无脑逐字节 ——
/// 同一份文本只差 CRLF/LF：智能 / 二进制档说相同（本仓口径：折掉 BOM 与行尾再算
/// 「内容一样」），CRC / SHA 这种「按原始字节出校验值」的档说不同。
#[test]
fn the_right_click_check_judges_by_the_rule_not_byte_by_byte() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("lf.txt");
    let right = temp.path().join("crlf.txt");
    fs::write(&left, b"a\nb\nc\n").unwrap();
    fs::write(&right, b"a\r\nb\r\nc\r\n").unwrap();

    let cancel = AtomicBool::new(false);
    // 智能 / 二进制：折掉行尾再比，两边是同一份文本。
    for mode in [ContentMode::Smart, ContentMode::Binary] {
        assert_eq!(
            dircmp::DirSession::judge_by_rule(&left, &right, mode, &cancel),
            Some(true),
            "{mode:?} 该把只差行尾的两份文本判成相同"
        );
    }
    // CRC / SHA：校验值按原始字节算，行尾不同就是不同。
    for mode in [ContentMode::Crc, ContentMode::Sha] {
        assert_eq!(
            dircmp::DirSession::judge_by_rule(&left, &right, mode, &cancel),
            Some(false),
            "{mode:?} 按原始字节算校验值，该判成不同"
        );
    }
    // 真的改了一个字：哪一档都说不同。
    let changed = temp.path().join("changed.txt");
    fs::write(&changed, b"a\nX\nc\n").unwrap();
    for mode in [
        ContentMode::Smart,
        ContentMode::Binary,
        ContentMode::Crc,
        ContentMode::Sha,
    ] {
        assert_eq!(
            dircmp::DirSession::judge_by_rule(&left, &changed, mode, &cancel),
            Some(false),
            "{mode:?} 该判成不同"
        );
    }
    // 逐字节一样的对，哪一档都说相同。
    let twin = temp.path().join("twin.txt");
    fs::write(&twin, b"a\nb\nc\n").unwrap();
    for mode in [
        ContentMode::Smart,
        ContentMode::Binary,
        ContentMode::Crc,
        ContentMode::Sha,
    ] {
        assert_eq!(
            dircmp::DirSession::judge_by_rule(&left, &twin, mode, &cancel),
            Some(true),
            "{mode:?} 该判定相同"
        );
    }
    // 读不出来的那一侧：判不了就返回 None，调用方保留原结论。
    let missing = temp.path().join("nope.txt");
    assert_eq!(
        dircmp::DirSession::judge_by_rule(&left, &missing, ContentMode::Binary, &cancel),
        None
    );
}

#[test]
fn folders_with_a_different_child_are_different() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("l");
    let right = temp.path().join("r");
    fs::create_dir_all(left.join("d")).unwrap();
    fs::create_dir_all(right.join("d")).unwrap();
    fs::write(left.join("d/a.txt"), b"one").unwrap();
    fs::write(right.join("d/a.txt"), b"two-longer").unwrap();

    let mut s = open(&left, &right, DirOptions::plain());
    assert_eq!(by_name(&root(&mut s), "d").status, Status::Different);
}

/// Not part of the normal run: point `FCMP_BIG_TREE` at a folder holding
/// `left/` and `right/` and ask for it explicitly.
#[test]
#[ignore]
fn perf_scan_and_pages() {
    use std::time::Instant;
    let root = std::env::var("FCMP_BIG_TREE")
        .expect("set FCMP_BIG_TREE to a folder with left/ and right/");
    let left = std::path::Path::new(&root).join("left");
    let right = std::path::Path::new(&root).join("right");
    let cancel = Arc::new(AtomicBool::new(false));
    let shallow_started = Instant::now();
    let mut shallow = fc_core::dircmp::open_shallow(
        &left,
        &right,
        DirOptions::plain(),
        DEFAULT_LIMIT,
        cancel,
        &mut |_| {},
    )
    .expect("shallow open");
    println!(
        "shallow root {} ms, {} rows",
        shallow_started.elapsed().as_millis(),
        shallow.children("", 0, 500).expect("root").entries.len()
    );

    let cancel = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let mut s = fc_core::dircmp::open(
        &left,
        &right,
        DirOptions::plain(),
        DEFAULT_LIMIT,
        cancel,
        &mut |_| {},
    )
    .expect("open");
    println!(
        "scan {} ms, {} / {} entries, truncated {}",
        started.elapsed().as_millis(),
        s.left_total,
        s.right_total,
        s.truncated
    );
    let page = s.children("", 0, 200).expect("root page");
    println!(
        "root page {} entries, total {}",
        page.entries.len(),
        page.total
    );
    let first_dir = page
        .entries
        .iter()
        .find(|e| e.is_dir)
        .expect("a folder")
        .name
        .clone();
    let sub_started = Instant::now();
    let sub = s.children(&first_dir, 0, 1000).expect("sub page");
    println!(
        "one folder {} entries in {} ms (content read {} files)",
        sub.total,
        sub_started.elapsed().as_millis(),
        s.content_read()
    );
    assert_eq!(sub.total, 1000);

    // The window defaults to size + mtime; content is a separate action.
    let cancel = Arc::new(AtomicBool::new(false));
    let mut quick = fc_core::dircmp::open(
        &left,
        &right,
        DirOptions::quick(),
        DEFAULT_LIMIT,
        cancel,
        &mut |_| {},
    )
    .expect("open quick");
    let quick_started = Instant::now();
    let sub = quick.children(&first_dir, 0, 1000).expect("sub page quick");
    println!(
        "one folder without content {} entries in {} ms",
        sub.total,
        quick_started.elapsed().as_millis()
    );
}
#[test]
fn shallow_open_lists_folders_first_and_deep_open_fills_them() {
    let (_tmp, left, right) = pair();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut shallow = dircmp::open_shallow(
        &left,
        &right,
        DirOptions::plain(),
        DEFAULT_LIMIT,
        cancel,
        &mut |_| {},
    )
    .expect("shallow open");
    assert!(shallow.shallow, "shallow flag should be set");

    let page = root(&mut shallow);
    assert!(page.entries.len() >= 4);
    let first_file = page
        .entries
        .iter()
        .position(|e| !e.is_dir)
        .expect("file rows");
    assert!(
        page.entries[..first_file].iter().all(|e| e.is_dir),
        "folders should sort before files"
    );
    let sub = by_name(&page, "sub");
    assert_eq!(sub.status, Status::Same, "unknown subtree reads as same");
    assert_eq!(sub.collapsed, 0, "shallow scan cannot know the size");
    let inside = shallow.children("sub", 0, 1000).expect("known folder");
    assert_eq!(inside.total, 0, "no children until the deep scan");

    let deep = open(&left, &right, DirOptions::plain());
    assert!(!deep.shallow);
}

#[test]
fn files_under_lists_only_the_shared_files_of_that_subtree() {
    let (_guard, left, right) = pair();
    let s = open(&left, &right, DirOptions::plain());
    // 根下的清单：只算两侧都有的文件，单侧独有和目录都不进来。
    let all: Vec<String> = s.files_under("").into_iter().map(|(rel, _)| rel).collect();
    assert!(all.contains(&"same.txt".to_string()));
    assert!(all.contains(&"sub/one.txt".to_string()));
    assert!(!all.contains(&"only_left.txt".to_string()));
    assert!(!all.contains(&"gone/deep/a.txt".to_string()));

    // 只看 sub 这一棵。
    let sub: Vec<String> = s
        .files_under("sub")
        .into_iter()
        .map(|(rel, _)| rel)
        .collect();
    assert_eq!(sub, vec!["sub/one.txt".to_string()]);
}

#[test]
fn rechecking_a_whole_folder_writes_every_pair_in_one_pass() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("l");
    let right = temp.path().join("r");
    fs::create_dir_all(left.join("proj")).unwrap();
    fs::create_dir_all(right.join("proj")).unwrap();
    // 同一份文本，一侧 CRLF、一侧 LF：字节数不同，快速档会判不同。
    fs::write(left.join("proj/a.md"), b"one\r\ntwo\r\n").unwrap();
    fs::write(right.join("proj/a.md"), b"one\ntwo\n").unwrap();
    // 真差异，复核之后还得是差异。
    fs::write(left.join("proj/b.md"), b"left\n").unwrap();
    fs::write(right.join("proj/b.md"), b"right\n").unwrap();

    let mut s = open(&left, &right, DirOptions::plain());
    assert_eq!(s.dir_status_of("proj"), Status::Different);

    let todo = s.files_under("proj");
    assert_eq!(todo.len(), 2);
    // 界面就是这么落地的：一次拿到整棵子树的文件，逐个给结论，再一次重算目录。
    let verdicts: Vec<(String, bool)> = todo
        .into_iter()
        .map(|(rel, _)| {
            let same = fs::read(left.join(&rel)).unwrap() == fs::read(right.join(&rel)).unwrap();
            (rel, same)
        })
        .collect();
    s.set_contents(&verdicts);

    assert_eq!(
        s.content_of("proj/a.md"),
        Some(false),
        "CRLF 与 LF 是按字节不同"
    );
    assert_eq!(s.content_of("proj/b.md"), Some(false));
    assert_eq!(
        s.dir_status_of("proj"),
        Status::Different,
        "还有 b.md 不一样"
    );

    // 把 a.md 记成「内容一样」之后，目录结论只看 b.md，依旧是差异；b 也记成一样才整棵变同。
    s.set_contents(&[("proj/a.md".to_string(), true)]);
    assert_eq!(s.dir_status_of("proj"), Status::Different);
    s.set_contents(&[("proj/b.md".to_string(), true)]);
    assert_eq!(s.dir_status_of("proj"), Status::Same);
}

fn zip_tree(path: &std::path::Path, files: &[(&str, &[u8])]) {
    use std::io::Write;
    let file = fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    for (name, body) in files {
        writer.start_file(*name, opts).unwrap();
        writer.write_all(body).unwrap();
    }
    writer.finish().unwrap();
}

#[test]
fn an_archive_lists_like_a_folder() {
    let dir = tempfile::TempDir::new().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir_all(folder.join("sub")).unwrap();
    fs::write(folder.join("a.txt"), b"a\n").unwrap();
    fs::write(folder.join("sub/b.txt"), b"bb\n").unwrap();

    let archive = dir.path().join("pack.zip");
    zip_tree(&archive, &[("a.txt", b"a\n"), ("sub/b.txt", b"bb\n")]);

    let mut s = open(&archive, &folder, DirOptions::plain());
    let page = root(&mut s);
    assert_eq!(by_name(&page, "a.txt").status, Status::Same);
    assert_eq!(by_name(&page, "sub").status, Status::Same);
    assert_eq!(by_name(&page, "sub").children, 1);

    let sub = s.children("sub", 0, 100).expect("sub should list");
    assert_eq!(sub.entries.len(), 1);
    assert_eq!(sub.entries[0].name, "b.txt");
    assert_eq!(sub.entries[0].status, Status::Same);
}

#[test]
fn an_archive_and_a_folder_report_a_size_change() {
    let dir = tempfile::TempDir::new().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("a.txt"), b"longer\n").unwrap();

    let archive = dir.path().join("pack.zip");
    zip_tree(&archive, &[("a.txt", b"x\n")]);

    let mut s = open(&archive, &folder, DirOptions::plain());
    let page = root(&mut s);
    assert_eq!(by_name(&page, "a.txt").status, Status::Different);
}

#[test]
fn a_cancelled_scan_stops_before_it_finishes() {
    let (_tmp, left, right) = pair();
    // 中止开关一开始就是置位的：扫描应该在第一个目录帧上就退出，
    // 返回 Interrupted，而不是把整棵树读完。
    let cancel = Arc::new(AtomicBool::new(true));
    let started = std::time::Instant::now();
    let err = match dircmp::open(
        &left,
        &right,
        DirOptions::plain(),
        DEFAULT_LIMIT,
        cancel,
        &mut |_| {},
    ) {
        Ok(_) => panic!("a cancelled scan must not return a session"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    assert_eq!(err.to_string(), "扫描已取消");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancelling should return at once, took {:?}",
        started.elapsed()
    );
}

#[test]
fn a_cancelled_deep_check_stops_before_it_verifies_everything() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    for ix in 0..8 {
        let body = vec![b'a'; 1024];
        fs::write(left.join(format!("f{ix}.bin")), &body).unwrap();
        fs::write(right.join(format!("f{ix}.bin")), &body).unwrap();
    }
    // 逐字节校验那一步也要看中止开关：置位后 open 直接返回，不读任何内容。
    let cancel = Arc::new(AtomicBool::new(true));
    let err = match dircmp::open(
        &left,
        &right,
        DirOptions {
            ignore_git: true,
            content: ContentMode::Binary,
        },
        DEFAULT_LIMIT,
        cancel,
        &mut |_| {},
    ) {
        Ok(_) => panic!("a cancelled deep check must not return a session"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
}

// ---- 智能档：Word / Excel 比「内容」，不比 zip 里那些字节 ---------------------
//
// 用户口径：目录扫描只负责把「可能存在差异」挑出来，「有差异」这件事得由内容比较
// 规则来定 —— 一份 word 重新存过、zip 里的压缩方式和时间戳变了，正文没动，就不该
// 算差异，它所在的文件夹也不该出现在「仅差异」里。

fn write_office(path: &std::path::Path, stored: bool, entries: &[(&str, &str)]) {
    use std::io::Write as _;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let file = fs::File::create(path).unwrap();
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(if stored {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    });
    for (name, body) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(body.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
}

fn docx(path: &std::path::Path, paragraphs: &[&str], stored: bool) {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
    );
    for text in paragraphs {
        body.push_str(&format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"));
    }
    body.push_str("</w:body></w:document>");
    write_office(
        path,
        stored,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", &body),
        ],
    );
}

fn xlsx(path: &std::path::Path, value: &str, stored: bool) {
    let sheet = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>{value}</v></c></row></sheetData></worksheet>"#
    );
    write_office(
        path,
        stored,
        &[
            ("[Content_Types].xml", "<Types/>"),
            (
                "xl/workbook.xml",
                r#"<workbook><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/styles.xml",
                r#"<styleSheet><cellXfs count="1"><xf numFmtId="0"/></cellXfs></styleSheet>"#,
            ),
            ("xl/worksheets/sheet1.xml", &sheet),
        ],
    );
}

#[test]
fn smart_mode_reads_word_and_excel_by_content_not_by_zip_bytes() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    for side in [&left, &right] {
        fs::create_dir_all(side.join("docs")).unwrap();
    }
    // 同一份正文 / 同一张表，只是一侧用 Stored、一侧用 Deflated 打包：字节完全不同。
    docx(&left.join("docs/memo.docx"), &["第一段", "第二段"], true);
    docx(&right.join("docs/memo.docx"), &["第一段", "第二段"], false);
    xlsx(&left.join("docs/plan.xlsx"), "42", true);
    xlsx(&right.join("docs/plan.xlsx"), "42", false);

    let scan = |content| {
        let mut s = open(
            &left,
            &right,
            DirOptions {
                ignore_git: true,
                content,
            },
        );
        let page = root(&mut s);
        let docs = by_name(&page, "docs").status;
        let inner = s.children("docs", 0, 100).unwrap();
        let memo = by_name(&inner, "memo.docx").status;
        let plan = by_name(&inner, "plan.xlsx").status;
        (docs, memo, plan)
    };

    // 二进制档：打包方式不同就是不同 —— 这正是「疑似差异」。
    let (docs, memo, plan) = scan(ContentMode::Binary);
    assert_eq!(memo, Status::Different);
    assert_eq!(plan, Status::Different);
    assert_eq!(docs, Status::Different);

    // 智能档：比正文、比单元格，文件夹跟着变成相同，整条从「仅差异」里消失。
    let (docs, memo, plan) = scan(ContentMode::Smart);
    assert_eq!(memo, Status::Same, "Word 正文没动就不该算差异");
    assert_eq!(plan, Status::Same, "Excel 单元格没动就不该算差异");
    assert_eq!(docs, Status::Same);
}

#[test]
fn smart_mode_still_reports_real_word_and_excel_edits() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    docx(&left.join("memo.docx"), &["第一段", "第二段"], false);
    docx(
        &right.join("memo.docx"),
        &["第一段", "第二段（改过）"],
        false,
    );
    xlsx(&left.join("plan.xlsx"), "42", false);
    xlsx(&right.join("plan.xlsx"), "43", false);
    // 两侧的修改时间要显式拉开。智能档有一条「大小 + 时间都对得上就一个字节都不读」的
    // 捷径（dircmp.rs 的 stamp gate），而同一毫秒内写出来的两个文件在 Linux / macOS 的
    // 粗粒度时间戳下会完全相等 —— 这一对就会被当成「看都不用看就相同」，测不到内容比较。
    // 这份用例要考的是「单元格 42 vs 43 读得出来」，所以先让元数据不再像同一份文件。
    let stamp = |secs: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    for (path, secs) in [
        (left.join("memo.docx"), 1_600_000_000),
        (left.join("plan.xlsx"), 1_600_000_000),
        (right.join("memo.docx"), 1_600_000_100),
        (right.join("plan.xlsx"), 1_600_000_100),
    ] {
        fs::set_times(&path, std::fs::FileTimes::new().set_modified(stamp(secs))).unwrap();
    }

    let mut s = open(
        &left,
        &right,
        DirOptions {
            ignore_git: true,
            content: ContentMode::Smart,
        },
    );
    let page = root(&mut s);
    assert_eq!(by_name(&page, "memo.docx").status, Status::Different);
    // plan.xlsx 一侧是 42、一侧是 43：判成「相同」说明单元格压根没读到。断言消息里把
    // xlsx_diff 的账目一起带上 —— 非 Windows 的 CI 日志读不到，只能靠注解里的这行。
    let xlsx = by_name(&page, "plan.xlsx").status;
    if xlsx != Status::Different {
        let detail = fc_core::xlsx_diff(&left.join("plan.xlsx"), &right.join("plan.xlsx"))
            .map(|diff| {
                format!(
                    "sheets={:?} cells={} different={} left_only={} right_only={} truncated={}",
                    diff.sheets,
                    diff.cells.len(),
                    diff.different,
                    diff.left_only,
                    diff.right_only,
                    diff.truncated
                )
            })
            .unwrap_or_else(|err| format!("xlsx_diff 报错：{err}"));
        panic!("plan.xlsx 判成 {xlsx:?}；{detail}");
    }
}

/// pptx 不在「按格式比内容」的范围里：只按字节比。同一个包换个压缩方式就得算差异
/// （用户口径：pptx 不做内容比较）。字节完全一样当然还是相同。
#[test]
fn smart_mode_leaves_pptx_to_a_plain_byte_compare() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    let deck = "<p:presentation xmlns:p=\"ns\"><p:sldIdLst/></p:presentation>";
    write_office(
        &left.join("deck.pptx"),
        true,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("ppt/presentation.xml", deck),
        ],
    );
    write_office(
        &right.join("deck.pptx"),
        false,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("ppt/presentation.xml", deck),
        ],
    );

    let scan = |content| {
        let mut s = open(
            &left,
            &right,
            DirOptions {
                ignore_git: true,
                content,
            },
        );
        root(&mut s).entries[0].status
    };
    assert_eq!(
        scan(ContentMode::Smart),
        Status::Different,
        "pptx 只比字节：打包方式不同就是差异"
    );
    assert_eq!(scan(ContentMode::Binary), Status::Different);

    // 字节一致时仍然是相同（不是「pptx 一律算差异」）。
    fs::copy(left.join("deck.pptx"), right.join("deck.pptx")).unwrap();
    assert_eq!(scan(ContentMode::Smart), Status::Same);
}

/// UX-48：同一份文本、只是换行符一侧是 CRLF 一侧是 LF，字节数和修改时间都对不上。
/// 扫描阶段只能把这对挂成疑似（不同）；确认阶段按规则读一遍就判相同，它所在的目录
/// 也跟着相同 —— 用户口径是「内容相同就不该还挂在仅差异里，大小和日期只是快速线索」。
#[test]
fn a_text_pair_that_only_differs_in_line_endings_settles_as_same() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(left.join("docs")).unwrap();
    fs::create_dir_all(right.join("docs")).unwrap();
    fs::write(
        left.join("docs").join("README.md"),
        "# 标题\r\n第一段\r\n第二段\r\n",
    )
    .unwrap();
    fs::write(
        right.join("docs").join("README.md"),
        "# 标题\n第一段\n第二段\n",
    )
    .unwrap();
    // 修改时间也拉开：元数据上处处不像，只有内容是一样的。
    let old = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let new = UNIX_EPOCH + Duration::from_secs(1_700_090_000);
    fs::File::options()
        .write(true)
        .open(left.join("docs").join("README.md"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    fs::File::options()
        .write(true)
        .open(right.join("docs").join("README.md"))
        .unwrap()
        .set_modified(new)
        .unwrap();

    // 界面的真实走法：先按层扫出清单（`open_depth` 不读内容），再跑门控确认。
    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = dircmp::open_depth(
        &left,
        &right,
        DirOptions::smart(),
        DEFAULT_LIMIT,
        2,
        cancel.clone(),
        &mut |_| {},
    )
    .unwrap();
    let page = s.children("docs", 0, 10).unwrap();
    assert_eq!(
        by_name(&page, "README.md").status,
        Status::Different,
        "扫描只按大小 + 时间筛疑似：字节数不同，先挂差异"
    );

    s.verify_contents(&cancel, &mut |_| {}, None);
    s.reindex();
    let page = s.children("docs", 0, 10).unwrap();
    assert_eq!(
        by_name(&page, "README.md").status,
        Status::Same,
        "按规则读一遍：只差 CRLF / LF，内容相同"
    );
    assert_eq!(s.content_of("docs/README.md"), Some(true));
    assert_eq!(
        by_name(&root(&mut s), "docs").status,
        Status::Same,
        "子项内容全同，目录也跟着相同"
    );
}

/// 扫描只筛疑似、内容比较再确认不同：元数据（大小 + 修改时间）一模一样的一对，
/// 扫描阶段一个字节都不读、先当相同；确认阶段（`verify_contents_forced`）按规则
/// 读一遍，才把「其实不一样」这件事实说出口。
#[test]
fn the_scan_trusts_metadata_and_the_confirm_pass_settles_it() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("a.txt"), b"aaaa\n").unwrap();
    fs::write(right.join("a.txt"), b"bbbb\n").unwrap();
    // 时间也对齐：只靠元数据分不出这两份不同的内容。
    let stamp = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for side in [&left, &right] {
        let file = fs::File::options()
            .write(true)
            .open(side.join("a.txt"))
            .unwrap();
        file.set_modified(stamp).unwrap();
    }

    let mut s = open(&left, &right, DirOptions::smart());
    assert_eq!(
        by_name(&root(&mut s), "a.txt").status,
        Status::Same,
        "扫描阶段只看元数据：大小 + 时间一致就先当相同，不读盘"
    );

    let cancel = Arc::new(AtomicBool::new(false));
    s.verify_contents_forced(&cancel, &mut |_| {}, None);
    s.reindex();
    assert_eq!(
        by_name(&root(&mut s), "a.txt").status,
        Status::Different,
        "确认阶段按规则读内容：字节不同就是不同"
    );
}

/// 同名文件夹里的文件按规则都一样，这个文件夹就是相同 —— 文件夹自己的大小、
/// 创建时间、修改时间一概不参与。还没按规则读过的那一对只能算「疑似」：扫描阶段
/// 它不许把父目录拖进「仅差异」，只记一笔待确认（`DirStats::pending`）。
#[test]
fn a_folder_waits_for_the_rule_verdict_instead_of_guessing_from_timestamps() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    for side in [&left, &right] {
        fs::create_dir_all(side.join("docs")).unwrap();
    }
    // 同一份文本，一侧 CRLF：字节数差几个，时间也拉开。
    fs::write(left.join("docs/README.md"), b"# t\r\nbody\r\n").unwrap();
    fs::write(right.join("docs/README.md"), b"# t\nbody\n").unwrap();
    let old = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let new = UNIX_EPOCH + Duration::from_secs(1_700_090_000);
    for (path, stamp) in [
        (left.join("docs/README.md"), old),
        (right.join("docs/README.md"), new),
    ] {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
    }
    // 文件夹自身的时间也对不上：结论不该受它影响。
    let _ = std::fs::File::options()
        .write(true)
        .open(left.join("docs"))
        .map(|f| f.set_modified(old));

    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = dircmp::open_depth(
        &left,
        &right,
        DirOptions::smart(),
        DEFAULT_LIMIT,
        2,
        cancel.clone(),
        &mut |_| {},
    )
    .unwrap();

    // 扫描阶段：文件行照旧挂「疑似不同」，但 docs 这个文件夹不下结论。
    let docs = s.children("docs", 0, 10).unwrap();
    assert_eq!(
        by_name(&docs, "README.md").status,
        Status::Different,
        "还没读内容：文件行只挂疑似"
    );
    assert_eq!(
        by_name(&root(&mut s), "docs").status,
        Status::Same,
        "疑似不算差异：文件夹得按规则读过内容再定"
    );
    assert_eq!(s.stats().pending, 1, "这一对记成待确认，不记成不同");
    assert_eq!(s.stats().different, 0, "父目录没被疑似拖成不同");

    // 确认阶段：按规则读一遍，文件夹依然是相同；待确认归零。
    s.verify_contents(&cancel, &mut |_| {}, None);
    s.reindex();
    assert_eq!(
        by_name(&root(&mut s), "docs").status,
        Status::Same,
        "内容按规则相同，文件夹就是相同"
    );
    assert_eq!(s.stats().pending, 0, "定稿后不再有待确认");
    assert_eq!(s.stats().different, 0);
    assert_eq!(s.content_of("docs/README.md"), Some(true));
}

/// 快速档不读内容，它的口径本来就是「只看大小 + 时间」：那一档里大小不同的对
/// 直接算不同，父目录也跟着不同 —— 这里不能把别的档的新口径套上去。
#[test]
fn the_quick_mode_still_calls_a_size_mismatch_different() {
    let dir = tempfile::TempDir::new().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    for side in [&left, &right] {
        fs::create_dir_all(side.join("docs")).unwrap();
    }
    fs::write(left.join("docs/a.txt"), b"one\ntwo\nthree\n").unwrap();
    fs::write(right.join("docs/a.txt"), b"one two\n").unwrap();

    let mut s = open(&left, &right, DirOptions::quick());
    assert_eq!(
        by_name(&root(&mut s), "docs").status,
        Status::Different,
        "快速档按大小下结论"
    );
    assert!(s.stats().different >= 1, "这一对算进「不同」的统计");
    assert_eq!(s.stats().pending, 0, "快速档没有待确认这一说");
}
