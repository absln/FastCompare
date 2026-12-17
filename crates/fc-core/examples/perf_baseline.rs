//! 关键路径的耗时基线：文本差分、目录快速扫描、CRC 缓存命中。
//!
//! ```text
//! cargo run --release --offline -p fc-core --example perf_baseline
//! cargo run --release --offline -p fc-core --example perf_baseline -- --json
//! ```
//!
//! 为什么不用 criterion：项目只需要「改动前后能不能一眼看出变慢」，不需要统计显著性，
//! 也不愿为基准再拖进二十个依赖（该方案已在 `docs/优化建议.md` 里被否决）。这里改成
//! 「跑一遍、出结构化 JSON、与 `perf/baseline.json` 比阈值」——`scripts/perf-smoke.ps1`
//! 就是照这个思路做的冒烟。
//!
//! 每个用例跑三遍取中位数；目录与 CRC 用例会自己在临时目录里造数据，跑完删掉。

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use fc_core::diff::{diff_slices, DiffOptions};
use fc_core::dircmp;
use fc_core::dirdiff::ContentMode;
use fc_core::DirOptions;

/// 一条用例的结果：名称、中位耗时（毫秒）、一句人话说明。
struct Case {
    name: &'static str,
    ms: f64,
    detail: String,
}

fn main() {
    let json = std::env::args().any(|arg| arg == "--json");
    let mut cases = Vec::new();

    // 1) 文本差分：1 万行 / 2 万行，每 997 行改一处（改动形状接近真实代码审阅）。
    for lines in [10_000usize, 20_000] {
        let left: Vec<String> = (0..lines)
            .map(|i| format!("line {i} 的一行内容，用来量差分"))
            .collect();
        let mut right = left.clone();
        for i in (997..lines).step_by(997) {
            right[i] = format!("line {i} 改过了，长度也变了一点");
        }
        let left_ref: Vec<&str> = left.iter().map(String::as_str).collect();
        let right_ref: Vec<&str> = right.iter().map(String::as_str).collect();
        let opts = DiffOptions::default();
        let ms = median_ms(3, || {
            let result = diff_slices(&left_ref, &right_ref, &opts);
            result.stats.changed > 0
        });
        cases.push(Case {
            name: if lines == 10_000 {
                "text_diff_10k"
            } else {
                "text_diff_20k"
            },
            ms,
            detail: format!("{lines} 行，每 997 行改一处"),
        });
    }

    // 2) 目录扫描（快速档）：3000 文件 / 60 目录，30 处内容不同。
    let tree = Tree::new("perf-dir", 60, 50, 30);
    let opts = DirOptions {
        ignore_git: true,
        content: ContentMode::Quick,
    };
    let ms = median_ms(3, || {
        dircmp::open(
            tree.left.as_path(),
            tree.right.as_path(),
            opts,
            200_000,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
        )
        .map(|session| session.left_total > 0)
        .unwrap_or(false)
    });
    cases.push(Case {
        name: "dir_scan_quick_3k",
        ms,
        detail: "3000 文件 / 60 目录，30 处不同（快速档）".into(),
    });

    // 3) CRC 缓存命中：同一对目录跑两遍，第二遍只读缓存。
    let cache_path =
        std::env::temp_dir().join(format!("fcmp-perf-crc-{}.json", std::process::id()));
    let cache = Arc::new(std::sync::Mutex::new(fc_core::CrcCache::load(&cache_path)));
    let crc_opts = DirOptions {
        ignore_git: true,
        content: ContentMode::Crc,
    };
    let run_crc = |cache: &Arc<std::sync::Mutex<fc_core::CrcCache>>| {
        dircmp::open_cached(
            tree.left.as_path(),
            tree.right.as_path(),
            crc_opts,
            200_000,
            Arc::new(AtomicBool::new(false)),
            &mut |_| {},
            cache.clone(),
        )
        .map(|session| (session.left_total, session.content_from_cache()))
    };
    // 第一遍把校验值写进缓存（不计时），第二遍再量。
    let _ = run_crc(&cache);
    if let Ok(cache) = cache.lock() {
        let _ = cache.save();
    }
    let mut last_hits = 0usize;
    let ms = median_ms(3, || {
        run_crc(&cache)
            .map(|(total, hits)| {
                last_hits = hits;
                total > 0 && hits > 0
            })
            .unwrap_or(false)
    });
    cases.push(Case {
        name: "dir_scan_crc_cached_3k",
        ms,
        detail: format!("同一对目录第二遍，缓存命中 {last_hits} 项"),
    });
    let _ = std::fs::remove_file(&cache_path);
    drop(tree);

    if json {
        print_json(&cases);
    } else {
        println!("关键路径耗时（release，三遍取中位数）");
        for case in &cases {
            println!("  {:<26} {:>8.1} ms   {}", case.name, case.ms, case.detail);
        }
        println!("\n加 --json 可出结构化结果，供 scripts/perf-smoke.ps1 与 baseline 比对。");
    }
}

/// 跑 `rounds` 遍取中位数；`ok` 用来防止编译器把整段优化掉，也顺手当自检。
fn median_ms(rounds: usize, mut body: impl FnMut() -> bool) -> f64 {
    let mut samples = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let started = Instant::now();
        let ok = body();
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        assert!(ok, "用例没有产出结果");
        samples.push(elapsed);
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    samples[samples.len() / 2]
}

fn print_json(cases: &[Case]) {
    let body: Vec<String> = cases
        .iter()
        .map(|case| {
            format!(
                "    {{\"name\": \"{}\", \"ms\": {:.1}, \"detail\": \"{}\"}}",
                case.name,
                case.ms,
                case.detail.replace('"', "'")
            )
        })
        .collect();
    println!("{{\n  \"cases\": [\n{}\n  ]\n}}", body.join(",\n"));
}

/// 造一对目录树：`dirs` 个目录、每个 `per_dir` 个文件，其中 `differing` 个文件内容不同。
struct Tree {
    root: PathBuf,
    left: PathBuf,
    right: PathBuf,
}

impl Tree {
    fn new(tag: &str, dirs: usize, per_dir: usize, differing: usize) -> Self {
        let root = std::env::temp_dir().join(format!("fcmp-perf-{tag}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        let _ = std::fs::remove_dir_all(&root);
        for side in [&left, &right] {
            std::fs::create_dir_all(side).expect("mkdir");
        }
        let mut made = 0usize;
        for d in 0..dirs {
            let rel = PathBuf::from(format!("d{:02}", d / 10)).join(format!("sub{d:02}"));
            std::fs::create_dir_all(left.join(&rel)).expect("mkdir");
            std::fs::create_dir_all(right.join(&rel)).expect("mkdir");
            for f in 0..per_dir {
                let name = format!("f{f:03}.txt");
                let body = format!("文件 {d}-{f}\n内容一行\n");
                std::fs::write(left.join(&rel).join(&name), &body).expect("write");
                let other = if made < differing {
                    format!("文件 {d}-{f}\n内容改过\n")
                } else {
                    body
                };
                std::fs::write(right.join(&rel).join(&name), other).expect("write");
                made += 1;
            }
        }
        Self { root, left, right }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
