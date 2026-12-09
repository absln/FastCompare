use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use fc_core::diff::{diff_files, DiffOptions, DiffResult, Tag, WsPolicy};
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

    /// Compare two trees instead of two files (folders, or zip archives as trees)
    #[arg(long)]
    dir: bool,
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
    if cli.dir {
        return dir_report(&cli);
    }
    let opts = DiffOptions {
        ws: cli.whitespace.into(),
        ignore_case: cli.ignore_case,
        ignore_blank: cli.ignore_blank,
    };
    let mode: Mode = cli.mode.into();

    if mode == Mode::Binary {
        return binary_report(&cli);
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
        print_unified(left, right, &diff, cli.context);
    }

    if !cli.json {
        print_summary(&diff);
    }

    Ok(exit_code(diff.stats.hunks))
}

fn print_unified(left: &TextFile, right: &TextFile, diff: &DiffResult, context: usize) {
    println!("--- {}", left.path.display());
    println!("+++ {}", right.path.display());

    let count = diff.hunks.len();
    for (index, hunk) in diff.hunks.iter().enumerate() {
        match hunk.tag {
            Tag::Equal => {
                let prev_change = index > 0 && diff.hunks[index - 1].tag != Tag::Equal;
                let next_change = index + 1 < count && diff.hunks[index + 1].tag != Tag::Equal;
                let len = hunk.left_len;

                if prev_change && next_change && len > context * 2 {
                    print_context(left, hunk.left_start, context);
                    println!("...");
                    print_context(left, hunk.left_start + len - context, context);
                } else if prev_change {
                    print_context(left, hunk.left_start, context);
                } else if next_change {
                    print_context(left, hunk.left_start + len.saturating_sub(context), context);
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
                    println!("-{}", left.line(hunk.left_start + offset));
                }
                for offset in 0..hunk.right_len {
                    println!("+{}", right.line(hunk.right_start + offset));
                }
            }
        }
    }
}

fn print_context(file: &TextFile, start: usize, count: usize) {
    let end = (start + count).min(file.line_count());
    for index in start..end {
        println!(" {}", file.line(index));
    }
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

    Ok(if summary.identical {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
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

fn exit_code(hunks: usize) -> ExitCode {
    if hunks == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
