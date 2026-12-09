use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use fc_core::diff::{diff_files, DiffOptions, DiffResult, Tag, WsPolicy};
use fc_core::hexdiff::{self, HexCell};
use fc_core::streamdiff::{self, LineReader, Pair, Scan};
use fc_core::{binary, DirStatus, Error, FileInfo, Mode, TextFile, TextReport};
#[derive(Parser, Debug)]
#[command(
    name = "fcmp",
    version,
    about = "Compare two files and report differences (text or binary)"
)]
struct Cli {
    /// Left / original file
    left: PathBuf,
    /// Right / modified file
    right: PathBuf,

    /// Force text or binary comparison
    #[arg(long, value_enum, default_value_t = ModeArg::Auto)]
    mode: ModeArg,

    /// Whitespace handling for text comparison
    #[arg(long, value_enum, default_value_t = WsArg::None)]
    whitespace: WsArg,

    /// Ignore letter case
    #[arg(long)]
    ignore_case: bool,

    /// Ignore blank lines (diff -B style)
    #[arg(long)]
    ignore_blank: bool,

    /// Context lines around each change
    #[arg(long, default_value_t = 3)]
    context: usize,

    /// Emit a machine readable JSON report
    #[arg(long)]
    json: bool,

    /// Only print the summary line
    #[arg(long)]
    stats_only: bool,

    /// Print differing rows as 16-byte hex (implies binary comparison)
    #[arg(long)]
    hex: bool,

    /// Force the memory-mapped pipeline (maps both files whole). Faster on
    /// small inputs, but a 1 GB pair costs 2 GB of address space.
    #[arg(long)]
    mapped: bool,

    /// Compare two trees instead of two files (folders, or zip archives as trees)
    #[arg(long)]
    dir: bool,

    /// One-way sync of the trees named by the two paths (never deletes anything)
    #[arg(long, value_enum)]
    sync: Option<SyncArg>,

    /// With --sync: print the plan and stop, copying nothing
    #[arg(long)]
    dry_run: bool,

    /// Three-way merge: LEFT and RIGHT share BASE as their common ancestor
    #[arg(long)]
    merge: bool,

    /// Common ancestor for --merge
    #[arg(long, value_name = "BASE")]
    base: Option<PathBuf>,

    /// With --merge: write the merged text here instead of stdout
    #[arg(long, short = 'o', value_name = "FILE")]
    output: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SyncArg {
    /// Left → right
    L2r,
    /// Right → left
    R2l,
}

impl From<SyncArg> for fc_core::Direction {
    fn from(value: SyncArg) -> Self {
        match value {
            SyncArg::L2r => fc_core::Direction::LeftToRight,
            SyncArg::R2l => fc_core::Direction::RightToLeft,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ModeArg {
    Auto,
    Text,
    Bin,
}

impl From<ModeArg> for Mode {
    fn from(value: ModeArg) -> Self {
        match value {
            ModeArg::Auto => Mode::Auto,
            ModeArg::Text => Mode::Text,
            ModeArg::Bin => Mode::Binary,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum WsArg {
    None,
    Trailing,
    All,
}

impl From<WsArg> for WsPolicy {
    fn from(value: WsArg) -> Self {
        match value {
            WsArg::None => WsPolicy::None,
            WsArg::Trailing => WsPolicy::Trailing,
            WsArg::All => WsPolicy::All,
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("fcmp: {err}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    if cli.merge {
        return merge_report(&cli);
    }
    if let Some(direction) = cli.sync {
        return sync_report(&cli, direction.into());
    }
    if cli.dir {
        return dir_report(&cli);
    }
    let opts = DiffOptions {
        ws: cli.whitespace.into(),
        ignore_case: cli.ignore_case,
        ignore_blank: cli.ignore_blank,
    };
    let mode: Mode = cli.mode.into();

    if mode == Mode::Binary || cli.hex {
        return binary_report(&cli);
    }

    // Streaming first: it never maps the files, so peak memory is one 64-bit
    // hash per line instead of the file pair. It reports itself out of scope
    // for encodings and options it cannot reproduce byte for byte.
    if !cli.mapped {
        match streamdiff::probe_pair(&cli.left, &cli.right, &opts)? {
            Pair::Ready(left, right) => return text_report_streamed(&cli, &left, &right),
            Pair::Binary => {
                if mode == Mode::Auto {
                    return binary_report(&cli);
                }
                return Err(Box::new(Error::Binary(cli.left.clone())));
            }
            Pair::Fallback => {}
        }
    }

    match (TextFile::open(&cli.left), TextFile::open(&cli.right)) {
        (Ok(left), Ok(right)) => text_report(&cli, &left, &right, &opts),
        (Err(Error::Binary(_)), _) | (_, Err(Error::Binary(_))) if mode == Mode::Auto => {
            binary_report(&cli)
        }
        (Err(err), _) | (_, Err(err)) => Err(Box::new(err)),
    }
}

fn text_report(
    cli: &Cli,
    left: &TextFile,
    right: &TextFile,
    opts: &DiffOptions,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let diff = diff_files(left, right, opts);

    if cli.json {
        let report = TextReport {
            mode: "text",
            left: FileInfo::of(left),
            right: FileInfo::of(right),
            stats: diff.stats,
            hunks: diff.hunks.clone(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if !cli.stats_only {
        let mut left_lines = Mapped(left);
        let mut right_lines = Mapped(right);
        print_unified(
            &mut left_lines,
            &mut right_lines,
            &left.path.display().to_string(),
            &right.path.display().to_string(),
            &diff,
            cli.context,
        )?;
    }

    if !cli.json {
        print_summary(&diff);
    }

    Ok(exit_code(diff.stats.hunks))
}

/// Same report, but the lines are pulled back out of the files on demand
/// instead of being mapped up front.
fn text_report_streamed(
    cli: &Cli,
    left: &Scan,
    right: &Scan,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let diff = streamdiff::diff_scans(left, right);

    if cli.json {
        let report = TextReport {
            mode: "text",
            left: left.info(),
            right: right.info(),
            stats: diff.stats,
            hunks: diff.hunks.clone(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if !cli.stats_only {
        let mut left_lines = Streamed(LineReader::new(left)?);
        let mut right_lines = Streamed(LineReader::new(right)?);
        print_unified(
            &mut left_lines,
            &mut right_lines,
            &left.path.display().to_string(),
            &right.path.display().to_string(),
            &diff,
            cli.context,
        )?;
    }

    if !cli.json {
        print_summary(&diff);
    }

    Ok(exit_code(diff.stats.hunks))
}

/// Where a printed line comes from: a mapped file or a checkpointed re-read.
trait Lines {
    fn count(&self) -> usize;
    fn line(&mut self, index: usize) -> fc_core::Result<String>;
}

struct Mapped<'a>(&'a TextFile);

impl Lines for Mapped<'_> {
    fn count(&self) -> usize {
        self.0.line_count()
    }

    fn line(&mut self, index: usize) -> fc_core::Result<String> {
        Ok(self.0.line(index).to_string())
    }
}

struct Streamed(LineReader);

impl Lines for Streamed {
    fn count(&self) -> usize {
        self.0.lines()
    }

    fn line(&mut self, index: usize) -> fc_core::Result<String> {
        self.0.line(index)
    }
}

fn print_unified(
    left: &mut dyn Lines,
    right: &mut dyn Lines,
    left_label: &str,
    right_label: &str,
    diff: &DiffResult,
    context: usize,
) -> fc_core::Result<()> {
    println!("--- {left_label}");
    println!("+++ {right_label}");

    let count = diff.hunks.len();
    for (index, hunk) in diff.hunks.iter().enumerate() {
        match hunk.tag {
            Tag::Equal => {
                let prev_change = index > 0 && diff.hunks[index - 1].tag != Tag::Equal;
                let next_change = index + 1 < count && diff.hunks[index + 1].tag != Tag::Equal;
                let len = hunk.left_len;

                if prev_change && next_change && len > context * 2 {
                    print_context(left, hunk.left_start, context)?;
                    println!("...");
                    print_context(left, hunk.left_start + len - context, context)?;
                } else if prev_change {
                    print_context(left, hunk.left_start, context)?;
                } else if next_change {
                    print_context(left, hunk.left_start + len.saturating_sub(context), context)?;
                }
            }
            _ => {
                println!(
                    "@@ -{},{} +{},{} @@",
                    hunk.left_start + 1,
                    hunk.left_len,
                    hunk.right_start + 1,
                    hunk.right_len
                );
                for offset in 0..hunk.left_len {
                    println!("-{}", left.line(hunk.left_start + offset)?);
                }
                for offset in 0..hunk.right_len {
                    println!("+{}", right.line(hunk.right_start + offset)?);
                }
            }
        }
    }

    Ok(())
}

fn print_context(
    file: &mut dyn Lines,
    start: usize,
    count: usize,
) -> fc_core::Result<()> {
    let end = (start + count).min(file.count());
    for index in start..end {
        println!(" {}", file.line(index)?);
    }
    Ok(())
}

fn print_summary(diff: &DiffResult) {
    if diff.stats.hunks == 0 {
        println!("\nfiles are identical");
    } else {
        println!(
            "\n{} insertion(s)(+), {} deletion(s)(-), {} changed block(s)",
            diff.stats.added, diff.stats.removed, diff.stats.changed
        );
    }
}

fn binary_report(cli: &Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let summary = binary::compare(&cli.left, &cli.right)?;

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else if !cli.stats_only {
        println!("--- {}", cli.left.display());
        println!("+++ {}", cli.right.display());
        println!("left size : {} bytes", summary.left_size);
        println!("right size: {} bytes", summary.right_size);
        match summary.first_diff {
            None => println!("no differing byte"),
            Some(offset) => println!("first difference at byte offset {offset}"),
        }
        println!(
            "differing bytes: {} across {} block(s) of 64 bytes",
            summary.diff_bytes, summary.diff_blocks
        );
    }

    if !cli.stats_only {
        println!(
            "\n{}",
            if summary.identical {
                "files are identical"
            } else {
                "files differ"
            }
        );
    }

    if cli.hex && !cli.stats_only {
        print_hex_windows(&cli.left, &cli.right)?;
    }

    Ok(if summary.identical {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// Print the differing rows plus one row of context on each side. Long files
/// stop after `MAX_RUNS` windows; the summary above already says how much
/// differs.
fn print_hex_windows(left: &Path, right: &Path) -> Result<(), Box<dyn std::error::Error>> {
    const MAX_RUNS: usize = 200;
    let runs = hexdiff::diff_runs(left, right, MAX_RUNS)?;
    if runs.runs.is_empty() {
        return Ok(());
    }
    let total = hexdiff::summary(left, right)?.total_rows;

    println!();
    let mut last_printed: Option<usize> = None;
    for &(start, end) in &runs.runs {
        let from = start.saturating_sub(1);
        let to = (end + 1).min(total);
        if let Some(prev) = last_printed {
            if from > prev {
                println!("   …");
            }
        }
        for row in hexdiff::rows(left, right, from, to - from)? {
            let dirty = row.left.iter().any(|cell| cell.diff);
            let line = hex_line(&row.left, row.offset);
            let other = hex_line(&row.right, row.offset);
            if dirty {
                println!("- {line}");
                println!("+ {other}");
            } else {
                println!("  {line}");
            }
        }
        last_printed = Some(to);
    }
    if runs.truncated {
        println!("\n(only the first {MAX_RUNS} differing runs are shown)");
    }
    Ok(())
}

fn hex_line(cells: &[HexCell], offset: u64) -> String {
    let mut out = format!("{offset:08x}  ");
    for cell in cells {
        match cell.byte {
            Some(byte) => out.push_str(&format!("{byte:02x} ")),
            None => out.push_str("   "),
        }
    }
    for _ in cells.len()..16 {
        out.push_str("   ");
    }
    out.push(' ');
    for cell in cells {
        match cell.byte {
            Some(byte) if (0x20..=0x7e).contains(&byte) => out.push(byte as char),
            Some(_) => out.push('.'),
            None => out.push(' '),
        }
    }
    out
}

fn dir_report(cli: &Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let report = fc_core::compare_dirs(
        &cli.left,
        &cli.right,
        &fc_core::DirOptions::plain(),
    )?;

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("--- {}", report.left_label);
        println!("+++ {}", report.right_label);
        if !cli.stats_only {
            for entry in &report.entries {
                let mark = match entry.status {
                    DirStatus::Same => "=",
                    DirStatus::LeftOnly => "-",
                    DirStatus::RightOnly => "+",
                    DirStatus::Different => "~",
                };
                println!(
                    "{}{} {}{}",
                    "  ".repeat(entry.depth.saturating_sub(1)),
                    mark,
                    entry.rel,
                    if entry.is_dir { "/" } else { "" }
                );
            }
        }
        println!(
            "\n{} same, {} different, {} left only, {} right only ({} ms)",
            report.stats.same,
            report.stats.different,
            report.stats.left_only,
            report.stats.right_only,
            report.elapsed_ms
        );
        if report.truncated {
            println!("entries truncated at the safety limit");
        }
    }

    let dirty =
        report.stats.different + report.stats.left_only + report.stats.right_only > 0;
    Ok(if dirty {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

/// `--merge`: LEFT and RIGHT are two versions of BASE. Non-overlapping edits
/// are applied, overlapping ones stay as conflict blocks.
fn merge_report(cli: &Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let base_path = match &cli.base {
        Some(path) => path,
        None => return Err("--merge 需要 --base <基准文件>".into()),
    };

    let base = TextFile::open(base_path)?;
    let left = TextFile::open(&cli.left)?;
    let right = TextFile::open(&cli.right)?;
    let result = fc_core::merge::merge(&base, &left, &right);
    let text = fc_core::merge::render(&result, &[]);

    if let Some(path) = &cli.output {
        std::fs::write(path, text.as_bytes())?;
    }

    if cli.json {
        let body = serde_json::json!({
            "clean": result.clean(),
            "conflicts": result.conflicts,
            "left_changes": result.left_changes,
            "right_changes": result.right_changes,
            "base": FileInfo::of(&base),
            "left": FileInfo::of(&left),
            "right": FileInfo::of(&right),
            "merged": text,
            "blocks": result.blocks,
        });
        println!("{}", serde_json::to_string_pretty(&body)?);
    } else {
        if cli.output.is_none() && !cli.stats_only {
            print!("{text}");
        }
        let target = match &cli.output {
            Some(path) => format!("，已写入 {}", path.display()),
            None => String::new(),
        };
        if result.clean() {
            println!(
                "\n干净合并：左 {} 处改动、右 {} 处改动，无冲突{}",
                result.left_changes, result.right_changes, target
            );
        } else {
            println!(
                "\n{} 处冲突：左 {} 处改动、右 {} 处改动，冲突处已标上 <<<<<<< / ======= / >>>>>>>{}",
                result.conflicts, result.left_changes, result.right_changes, target
            );
        }
    }

    Ok(if result.clean() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// `--sync`: plan first, apply only when asked. Never deletes anything, so this
/// is safe to run against folders people actually care about.
fn sync_report(
    cli: &Cli,
    direction: fc_core::Direction,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let report = fc_core::compare_dirs(&cli.left, &cli.right, &fc_core::DirOptions::plain())?;
    let plan = fc_core::sync::plan(&report, direction);

    if !cli.json {
        println!("--- {}", plan.from);
        println!("+++ {}", plan.to);
        if !cli.stats_only {
            for action in &plan.actions {
                let mark = match action.state {
                    fc_core::SyncState::Create => "+",
                    fc_core::SyncState::Overwrite => "±",
                    fc_core::SyncState::Skip => "·",
                };
                println!(
                    "{} {}{}    {}",
                    mark,
                    action.rel,
                    if action.is_dir { "/" } else { "" },
                    action.note
                );
            }
        }
        // Folded folders are listed as one row and carry no size of their own,
        // so the total is a lower bound whenever a folder is in the plan.
        let size = if plan.dirs > 0 {
            format!("at least {}", human_bytes(plan.bytes))
        } else {
            format!("about {}", human_bytes(plan.bytes))
        };
        println!(
            "\n{} create, {} overwrite, {} folder(s), {} skipped, {}",
            plan.creates, plan.overwrites, plan.dirs, plan.skipped, size
        );
    }

    if cli.dry_run {
        if cli.json {
            let body = serde_json::json!({ "plan": plan, "applied": false });
            println!("{}", serde_json::to_string_pretty(&body)?);
        } else {
            println!("\ndry run: nothing was copied");
        }
        return Ok(if plan.actions.iter().any(|a| a.state != fc_core::SyncState::Skip) {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        });
    }

    let (from, to) = match direction {
        fc_core::Direction::LeftToRight => (&cli.left, &cli.right),
        fc_core::Direction::RightToLeft => (&cli.right, &cli.left),
    };
    let result = fc_core::sync::apply(from, to, &plan)?;

    if cli.json {
        let body = serde_json::json!({ "plan": plan, "result": result, "applied": true });
        println!("{}", serde_json::to_string_pretty(&body)?);
    } else {
        println!(
            "\ncopied {} file(s) into {} new folder(s), {} written",
            result.copied_files,
            result.created_dirs,
            human_bytes(result.bytes)
        );
        for error in &result.errors {
            println!("error: {error}");
        }
    }

    Ok(if result.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn exit_code(hunks: usize) -> ExitCode {    if hunks == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
