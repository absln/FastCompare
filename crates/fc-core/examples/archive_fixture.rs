//! 造一对归档样本，给 rar / 7z 的写入做手工验收用（zip 用系统自带能力就能造，不需要它）。
//!
//! ```text
//! cargo run -p fc-core --example archive_fixture -- <输出目录> rar
//! cargo run -p fc-core --example archive_fixture -- <输出目录> 7z
//! ```
//!
//! 会在目录里写 `left.<ext>` 与 `right.<ext>`：README.md / src/main.rs 两边不同，
//! docs/ 下各有独有文件，外加一个空目录 `empty/`，方便试新建、重命名、删除。

use std::io::Cursor;
use std::path::{Path, PathBuf};

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args
        .next()
        .map(PathBuf::from)
        .expect("用法：archive_fixture <输出目录> <rar|7z>");
    let kind = args.next().expect("缺少格式（rar / 7z）");
    std::fs::create_dir_all(&out).expect("建目录失败");

    let ext = match kind.as_str() {
        "rar" => "rar",
        "7z" => "7z",
        other => panic!("不认识的格式：{other}"),
    };
    let left = out.join(format!("left.{ext}"));
    let right = out.join(format!("right.{ext}"));
    let _ = std::fs::remove_file(&left);
    let _ = std::fs::remove_file(&right);

    let left_members = vec![
        ("README.md", "# fcmp\n".as_bytes().to_vec()),
        ("docs/only-a.txt", b"only on the left\n".to_vec()),
        (
            "src/main.rs",
            b"fn main() {\n    println!(\"left\");\n}\n".to_vec(),
        ),
    ];
    let right_members = vec![
        ("README.md", "# fcmp tool\n".as_bytes().to_vec()),
        ("docs/only-b.txt", b"only on the right\n".to_vec()),
        (
            "src/main.rs",
            b"fn main() {\n    println!(\"right\");\n}\n".to_vec(),
        ),
    ];

    match ext {
        "rar" => {
            write_rar(&left, &left_members);
            write_rar(&right, &right_members);
        }
        _ => {
            write_7z(&left, &left_members);
            write_7z(&right, &right_members);
        }
    }

    println!("wrote {}", left.display());
    println!("wrote {}", right.display());
}

fn write_rar(path: &Path, members: &[(&str, Vec<u8>)]) {
    use rar_rs::{ArchiveWriter, EntryWriteOptions};

    let mut writer = ArchiveWriter::create(path).expect("建 rar 失败");
    let empty = path.with_extension("empty-dir");
    std::fs::create_dir_all(&empty).unwrap();
    writer
        .add_directory(&empty, "empty")
        .expect("加空目录到 rar 失败");
    for (name, bytes) in members {
        writer
            .add_bytes(name, bytes, EntryWriteOptions::default())
            .expect("写 rar 成员失败");
    }
    writer.finish().expect("收尾 rar 失败");
    let _ = std::fs::remove_dir_all(&empty);
}

fn write_7z(path: &Path, members: &[(&str, Vec<u8>)]) {
    use sevenz_rust::{SevenZArchiveEntry, SevenZWriter};

    let mut writer = SevenZWriter::create(path).expect("建 7z 失败");

    let mut dir = SevenZArchiveEntry::new();
    dir.name = "empty".to_string();
    dir.is_directory = true;
    dir.has_stream = false;
    writer
        .push_archive_entry::<Cursor<Vec<u8>>>(dir, None)
        .expect("加空目录到 7z 失败");

    for (name, bytes) in members {
        let mut entry = SevenZArchiveEntry::new();
        entry.name = (*name).to_string();
        entry.has_stream = true;
        entry.has_last_modified_date = true;
        writer
            .push_archive_entry(entry, Some(Cursor::new(bytes.clone())))
            .expect("写 7z 成员失败");
    }
    writer.finish().expect("收尾 7z 失败");
}
