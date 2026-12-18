//! 真机取证：按「智能」档（Word 比正文、Excel 比单元格、文本折换行符、其余逐字节）
//! 扫一遍两个目录，带上默认过滤清单，把不是「相同」的条目打出来。
//!
//! 用法：`cargo run --offline --release --example smart_check -- <左> <右>`

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use fc_core::dircmp;
use fc_core::dirdiff::{ContentMode, DirOptions, Status};

/// 跟界面上那份默认清单一致（`crates/fc-app/src/pattern.rs` 的 DEFAULT_RULES）。
const RULES: &str = ".git/
.vs/
.idea/
wwwroot/
bin/
obj/
target/
node_modules/
dist/
build/
out/
output/
logs/
artifacts/
tests/
.workbuddy/
.ruff_cache/
__pycache__/
*.log";

fn show(session: &mut fc_core::DirSession, rel: &str, depth: usize) {
    let page = match session.children(rel, 0, 20_000) {
        Ok(page) => page,
        Err(_) => return,
    };
    for entry in page.entries.iter() {
        if entry.status == Status::Same {
            continue;
        }
        println!(
            "{:indent$}{:?}\t{}",
            "",
            entry.status,
            entry.name,
            indent = depth * 2
        );
        if entry.is_dir {
            show(session, &entry.rel, depth + 1);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let left = std::path::PathBuf::from(args.first().expect("左目录"));
    let right = std::path::PathBuf::from(args.get(1).expect("右目录"));
    let opts = DirOptions {
        ignore_git: true,
        content: ContentMode::Smart,
    };
    let patterns = fc_core::pattern::Patterns::parse(RULES);
    let mut session = dircmp::open(
        &left,
        &right,
        opts,
        dircmp::DEFAULT_LIMIT,
        Arc::new(AtomicBool::new(false)),
        &mut |_| {},
    )
    .expect("scan");
    session.set_exclusions(patterns);

    println!(
        "扫完：{} ms，左 {} 项 / 右 {} 项，读了 {} 个文件的内容",
        session.elapsed_ms,
        session.left_total,
        session.right_total,
        session.content_read()
    );
    let stats = session.stats();
    println!(
        "相同 {}，不同 {}，仅左 {}，仅右 {}",
        stats.same, stats.different, stats.left_only, stats.right_only
    );
    println!("---- 不是「相同」的条目 ----");
    show(&mut session, "", 0);
}
