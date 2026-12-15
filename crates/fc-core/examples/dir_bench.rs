//! 目录比较的耗时拆解：扫描（元数据）与在界面上展开某一层（`children`）。
//!
//! ```text
//! cargo run --release -p fc-core --example dir_bench -- <左> <右> [每页行数]
//! ```
//!
//! 输出三行：`open` 多久、展开根一层多久、展开第一个子目录多久；后两项各跑两遍，
//! 第二遍是「同一层再看一次」——界面每重绘一次就会这么调一次。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use fc_core::dircmp;
use fc_core::dirdiff::ContentMode;
use fc_core::DirOptions;

fn main() {
    let mut args = std::env::args().skip(1);
    let left = args.next().expect("<左> <右>");
    let right = args.next().expect("<右>");
    let page: usize = args.next().and_then(|n| n.parse().ok()).unwrap_or(200);
    // DEEP=1 走二进制校验，CRC=1 走 CRC 档（可以顺带看缓存命中）。
    let content = if std::env::var("CRC").is_ok() {
        ContentMode::Crc
    } else if std::env::var("DEEP").is_ok() {
        ContentMode::Binary
    } else {
        ContentMode::Quick
    };
    let cache_path = std::env::var("CRC_CACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("fcmp-crc-bench.json"));

    let opts = DirOptions {
        ignore_git: true,
        content,
    };
    let cache = Arc::new(std::sync::Mutex::new(fc_core::CrcCache::load(&cache_path)));
    let started = Instant::now();
    let mut session = match content {
        ContentMode::Crc => dircmp::open_cached(
            left.as_ref(),
            right.as_ref(),
            opts,
            200_000,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
            cache.clone(),
        ),
        _ => dircmp::open(
            left.as_ref(),
            right.as_ref(),
            opts,
            200_000,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
        ),
    }
    .expect("open");
    println!(
        "open      {:>8.1} ms  (左 {} 项 / 右 {} 项, 内容档 {}, 读过 {} 个, 其中缓存命中 {})",
        started.elapsed().as_secs_f64() * 1000.0,
        session.left_total,
        session.right_total,
        content.label(),
        session.content_read(),
        session.content_from_cache()
    );
    if content == ContentMode::Crc {
        if let Ok(cache) = cache.lock() {
            // 界面就是这样收尾的：比完把校验值写回缓存，下次直接命中。
            let _ = cache.save();
            println!(
                "crc 缓存  {} 条（命中 {} / 未命中 {}，{}）",
                cache.len(),
                cache.hits(),
                cache.misses(),
                cache_path.display()
            );
        }
    }

    for _ in 0..2 {
        let t = Instant::now();
        let page_rows = session.children("", 0, page).expect("root");
        println!(
            "children  {:>8.1} ms  (根 {}, {} 行)",
            t.elapsed().as_secs_f64() * 1000.0,
            page_rows.total,
            page_rows.entries.len()
        );
    }

    let first_dir = session
        .children("", 0, page)
        .expect("root")
        .entries
        .into_iter()
        .find(|node| node.is_dir)
        .map(|node| node.rel);
    if let Some(rel) = first_dir {
        for _ in 0..2 {
            let t = Instant::now();
            let page_rows = session.children(&rel, 0, page).expect("sub");
            println!(
                "子目录    {:>8.1} ms  ({rel}, {} 行, 待读 {} 行)",
                t.elapsed().as_secs_f64() * 1000.0,
                page_rows.entries.len(),
                page_rows.deferred
            );
        }
    }
}
