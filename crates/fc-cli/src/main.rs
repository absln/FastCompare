use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use fc_core::diff::{DiffOptions, DiffResult, Tag, WsPolicy, diff_files};
use fc_core::hexdiff::{self, HexCell};
use fc_core::streamdiff::{self, LineReader, Pair, Scan};
use fc_core::{DirStatus, Error, FileInfo, FinalNewline, Mode, TextFile, TextReport, binary};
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

    /// Report format: text (default), json, html, csv
    #[arg(long, value_enum, default_value = "text")]
    report: ReportArg,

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

    /// Compare as tables (CSV / TSV / xlsx): rows pair by key column, not by position
    #[arg(long)]
    table: bool,

    /// Compare JSON / HTML / DOCX by path (same pipe as the GUI structural view):
    /// rows pair by `.a.b[0]` / `tbl[1].r[2].c[3]`, not by line number
    #[arg(long = "struct")]
    struct_mode: bool,

    /// Key column for `--table`: 1-based column number (matches the spreadsheet's column letters)
    #[arg(long, default_value_t = 1)]
    key: usize,

    /// Numeric tolerance for `--table`: values within this are treated as equal
    #[arg(long, allow_negative_numbers = true, default_value_t = 0.0)]
    tolerance: f64,

    /// The first table row is not a header (no column mapping by name)
    #[arg(long)]
    no_header: bool,

    /// Pair columns by hand for `--table`, e.g. `1:3,3:1` (left:right, 1-based).
    /// Use it when the headers were renamed, so name matching finds nothing.
    #[arg(long)]
    map: Option<String>,

    /// Read-only preview: list what "make the right like the left" (or the other
    /// way round) would change, without writing anything
    #[arg(long, value_enum)]
    preview_adopt: Option<SideArg>,
}

/// Which side would be copied over the other one (for `--preview-adopt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SideArg {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ModeArg {
    Auto,
    Text,
    Bin,
}

/// 输出格式。`--json` 是历史开关，优先级高于 `--report`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ReportArg {
    Text,
    Json,
    Html,
    Csv,
}

impl Cli {
    fn format(&self) -> ReportArg {
        if self.json {
            ReportArg::Json
        } else {
            self.report
        }
    }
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
    if cli.struct_mode {
        return struct_report(&cli);
    }
    if cli.table {
        return table_report(&cli);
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
    let ending = FinalNewline::of(left, right);
    let format = cli.format();

    // `--preview-adopt`：只说「若全部采用某一侧」会改哪几处、多少字节，不写盘。
    if let Some(side) = cli.preview_adopt {
        print_adopt_preview(cli, left, right, opts, &diff, side);
        return Ok(exit_code(diff.stats.hunks, ending.differs()));
    }

    match format {
        ReportArg::Json => {
            let report = TextReport {
                mode: "text",
                left: FileInfo::of(left),
                right: FileInfo::of(right),
                stats: diff.stats,
                hunks: diff.hunks.clone(),
                final_newline: ending,
            };
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        ReportArg::Text => {
            if !cli.stats_only {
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
            print_summary(&diff, ending);
        }
        ReportArg::Html | ReportArg::Csv => {
            let mut left_lines = Mapped(left);
            let mut right_lines = Mapped(right);
            emit_table(
                format,
                &mut left_lines,
                &mut right_lines,
                &left.path.display().to_string(),
                &right.path.display().to_string(),
                &diff,
                cli.context,
            )?;
        }
    }

    Ok(exit_code(diff.stats.hunks, ending.differs()))
}

/// Same report, but the lines are pulled back out of the files on demand
/// instead of being mapped up front.
fn text_report_streamed(
    cli: &Cli,
    left: &Scan,
    right: &Scan,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let diff = streamdiff::diff_scans(left, right);
    let ending = FinalNewline::of_paths(&left.path, &right.path);
    let format = cli.format();

    // 走流式管线时也一样：`--preview-adopt` 只列要改哪几处，不写盘。
    if let Some(side) = cli.preview_adopt {
        // 流式路径不接 `opts`，口径按命令行现算一份，只用于这一段提示。
        let opts = DiffOptions {
            ws: cli.whitespace.into(),
            ignore_case: cli.ignore_case,
            ignore_blank: cli.ignore_blank,
        };
        print_adopt_preview_streamed(cli, left, right, &opts, &diff, side);
        return Ok(exit_code(diff.stats.hunks, ending.differs()));
    }

    match format {
        ReportArg::Json => {
            let report = TextReport {
                mode: "text",
                left: left.info(),
                right: right.info(),
                stats: diff.stats,
                hunks: diff.hunks.clone(),
                final_newline: ending,
            };
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        ReportArg::Text => {
            if !cli.stats_only {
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
            print_summary(&diff, ending);
        }
        ReportArg::Html | ReportArg::Csv => {
            let mut left_lines = Streamed(LineReader::new(left)?);
            let mut right_lines = Streamed(LineReader::new(right)?);
            emit_table(
                format,
                &mut left_lines,
                &mut right_lines,
                &left.path.display().to_string(),
                &right.path.display().to_string(),
                &diff,
                cli.context,
            )?;
        }
    }

    Ok(exit_code(diff.stats.hunks, ending.differs()))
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
                let prev_change = index > 0 && diff.hunks[index - 1].tag.is_change();
                let next_change = index + 1 < count && diff.hunks[index + 1].tag.is_change();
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
            Tag::Minor => {
                // 次要差异：忽略空白/大小写之后其实相同，用 `~` 标出来，不假装成
                // 逐行增删。
                for offset in 0..hunk.left_len {
                    println!("~{}", left.line(hunk.left_start + offset)?);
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

fn print_context(file: &mut dyn Lines, start: usize, count: usize) -> fc_core::Result<()> {
    let end = (start + count).min(file.count());
    for index in start..end {
        println!(" {}", file.line(index)?);
    }
    Ok(())
}

/// `--preview-adopt`：只读预览「若全部采用某一侧」，逐个差异段说清改哪几行、换进什么、
/// 一共多少字节。不做任何写盘，方便在动手之前先看一眼。
fn print_adopt_preview(
    cli: &Cli,
    left: &TextFile,
    right: &TextFile,
    opts: &DiffOptions,
    diff: &DiffResult,
    side: SideArg,
) {
    let left_lines = left.line_strs();
    let right_lines = right.line_strs();
    let (from_name, to_name) = match side {
        SideArg::Left => (
            cli.left.display().to_string(),
            cli.right.display().to_string(),
        ),
        SideArg::Right => (
            cli.right.display().to_string(),
            cli.left.display().to_string(),
        ),
    };
    println!(
        "若全部采用{}侧（只读预览，没有写任何文件）",
        side_label(side)
    );
    println!("  源：{from_name}");
    println!("  目标：{to_name}");
    println!("  对比口径：{}", describe_opts(opts));

    let mut places = 0usize;
    let mut moved_lines = 0usize;
    let mut bytes = 0u64;
    let mut shown = 0usize;
    for hunk in diff.hunks.iter().filter(|hunk| hunk.tag.is_change()) {
        let (from_lines, to_range) = match side {
            SideArg::Left => (
                &left_lines[hunk.left_start..hunk.left_start + hunk.left_len],
                (hunk.right_start, hunk.right_len),
            ),
            SideArg::Right => (
                &right_lines[hunk.right_start..hunk.right_start + hunk.right_len],
                (hunk.left_start, hunk.left_len),
            ),
        };
        places += 1;
        moved_lines += from_lines.len();
        bytes += from_lines
            .iter()
            .map(|line| line.len() as u64 + 1)
            .sum::<u64>();
        if shown >= cli.context.max(1) * 3 {
            continue;
        }
        shown += 1;
        let (from_start, from_len) = match side {
            SideArg::Left => (hunk.left_start, hunk.left_len),
            SideArg::Right => (hunk.right_start, hunk.right_len),
        };
        println!(
            "  · {}",
            describe_place(to_range.0, to_range.1, from_start, from_len)
        );
        let sample_cap = cli.context.clamp(1, 3);
        for line in from_lines.iter().take(sample_cap) {
            println!("      {}", line.trim_end_matches(['\r', '\n']));
        }
        if from_lines.len() > sample_cap {
            println!("      …（还有 {} 行）", from_lines.len() - sample_cap);
        }
    }
    if diff.hunks.iter().all(|hunk| !hunk.tag.is_change()) {
        // 只差末尾换行也算「有差异」，但那不是按行能搬的。
        if diff.stats.minor > 0 {
            println!(
                "  只有 {} 行「次要差异」（空白 / 大小写），按当前口径不算改动",
                diff.stats.minor
            );
        } else {
            println!("  两侧已经一样，没有要改的地方");
        }
    }
    println!(
        "共 {places} 处 · {moved_lines} 行 · 约 {}（只读预览，没有写盘；去掉 --preview-adopt 才是真比较）",
        human_bytes(bytes)
    );
}

fn human_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// 流式管线上的同一份预览：行按需从文件里取，不把整份文件读进内存。
fn print_adopt_preview_streamed(
    cli: &Cli,
    left: &Scan,
    right: &Scan,
    opts: &DiffOptions,
    diff: &DiffResult,
    side: SideArg,
) {
    let (from_name, to_name, from_scan) = match side {
        SideArg::Left => (
            cli.left.display().to_string(),
            cli.right.display().to_string(),
            left,
        ),
        SideArg::Right => (
            cli.right.display().to_string(),
            cli.left.display().to_string(),
            right,
        ),
    };
    println!(
        "若全部采用{}侧（只读预览，没有写任何文件）",
        side_label(side)
    );
    println!("  源：{from_name}");
    println!("  目标：{to_name}");
    println!("  对比口径：{}", describe_opts(opts));
    let mut lines = streamdiff::LineReader::new(from_scan).ok();
    let mut places = 0usize;
    let mut moved = 0usize;
    let mut bytes = 0u64;
    let mut shown = 0usize;
    for hunk in diff.hunks.iter().filter(|hunk| hunk.tag.is_change()) {
        let (from_start, from_len, to_start, to_len) = match side {
            SideArg::Left => (
                hunk.left_start,
                hunk.left_len,
                hunk.right_start,
                hunk.right_len,
            ),
            SideArg::Right => (
                hunk.right_start,
                hunk.right_len,
                hunk.left_start,
                hunk.left_len,
            ),
        };
        places += 1;
        moved += from_len;
        let mut sample = Vec::new();
        if let Some(reader) = lines.as_mut() {
            for index in from_start..from_start + from_len {
                if let Ok(line) = reader.line(index) {
                    bytes += line.len() as u64;
                    if sample.len() < 3 {
                        sample.push(line);
                    }
                }
            }
        }
        if shown >= 3 {
            continue;
        }
        shown += 1;
        println!(
            "  · {}",
            describe_place(to_start, to_len, from_start, from_len)
        );
        for line in &sample {
            println!("      {}", line.trim_end_matches(['\r', '\n']));
        }
    }
    if places == 0 {
        println!("  两侧已经一样，没有要改的地方");
    }
    println!(
        "共 {places} 处 · {moved} 行 · 约 {}（只读预览，没有写盘）",
        human_bytes(bytes)
    );
}

/// 一处差异的人话说明：换掉 / 删掉 / 在前面插入。行号从 1 数给用户看。
fn describe_place(to_start: usize, to_len: usize, from_start: usize, from_len: usize) -> String {
    let range = |start: usize, len: usize| -> String {
        if len <= 1 {
            format!("第 {} 行", start + 1)
        } else {
            format!("第 {}–{} 行", start + 1, start + len)
        }
    };
    match (from_len, to_len) {
        // 源侧没有对应行：采用过去就是把这截删掉。
        (0, n) if n > 0 => format!("删掉目标{}（{n} 行）——源侧没有对应内容", range(to_start, n)),
        // 目标侧没有对应行：采用过去就是插进去。
        (m, 0) if m > 0 => format!(
            "在目标第 {} 行前插入源{}（{m} 行）",
            to_start + 1,
            range(from_start, m)
        ),
        (m, n) => format!(
            "目标{}（{n} 行）→ 换成源{}（{m} 行）",
            range(to_start, n),
            range(from_start, m)
        ),
    }
}

fn side_label(side: SideArg) -> &'static str {
    match side {
        SideArg::Left => "左",
        SideArg::Right => "右",
    }
}

fn describe_opts(opts: &DiffOptions) -> String {
    let mut parts = vec![match opts.ws {
        WsPolicy::None => "空白照常".to_string(),
        WsPolicy::Trailing => "忽略行尾空白".to_string(),
        WsPolicy::All => "忽略所有空白".to_string(),
    }];
    if opts.ignore_case {
        parts.push("忽略大小写".to_string());
    }
    if opts.ignore_blank {
        parts.push("忽略空行".to_string());
    }
    parts.join(" · ")
}

fn print_summary(diff: &DiffResult, ending: FinalNewline) {
    // 「只差末尾换行」以前会被读成「完全相同」——字节数不同、目录视图也判它不同，
    // 只有文件视图这么说，所以这里必须单独说清楚。
    let tail = if ending.differs() {
        Some(format!(
            "末尾换行：左 {} / 右 {}",
            yes_no(ending.left),
            yes_no(ending.right)
        ))
    } else {
        None
    };
    // 只有次要差异（空白 / 大小写）时，增删改计数全是 0，旧文案会变成
    // 「0 insertion(s), 0 deletion(s), 0 changed block(s)」却 exit 1，自相矛盾。
    let only_minor = diff.stats.minor > 0
        && diff.stats.added == 0
        && diff.stats.removed == 0
        && diff.stats.changed == 0;
    if diff.stats.hunks == 0 {
        match tail {
            Some(tail) => println!("\nfiles differ only in the final newline ({tail})"),
            None => println!("\nfiles are identical"),
        }
    } else if only_minor {
        println!(
            "\nfiles differ only in whitespace / letter case ({} minor line(s))",
            diff.stats.minor
        );
        if let Some(tail) = tail {
            println!("also: {tail}");
        }
    } else {
        println!(
            "\n{} insertion(s)(+), {} deletion(s)(-), {} changed block(s), {} minor line(s)",
            diff.stats.added, diff.stats.removed, diff.stats.changed, diff.stats.minor
        );
        if let Some(tail) = tail {
            println!("also: {tail}");
        }
    }
}

fn yes_no(has: bool) -> &'static str {
    if has { "有" } else { "无" }
}

// ---- HTML / CSV 输出 -------------------------------------------------------
//
// 纯渲染层：hunk 数据与终端摘要同源（同一份 `DiffResult`），不碰差分引擎。

#[allow(clippy::too_many_arguments)]
fn emit_table(
    format: ReportArg,
    left: &mut dyn Lines,
    right: &mut dyn Lines,
    left_label: &str,
    right_label: &str,
    diff: &DiffResult,
    context: usize,
) -> fc_core::Result<()> {
    if format == ReportArg::Csv {
        // `kind` 列区分「内容改动」与「次要差异（空白 / 大小写）」：没有它，脚本
        // 会把只差行尾空格的行也当成实改动。
        let mut out = String::from("side,line,kind,text\n");
        for hunk in &diff.hunks {
            if hunk.tag == Tag::Equal {
                continue;
            }
            let kind = if hunk.tag == Tag::Minor {
                "minor"
            } else {
                "change"
            };
            for offset in 0..hunk.left_len {
                let text = left.line(hunk.left_start + offset)?;
                csv_row(&mut out, "left", hunk.left_start + offset + 1, kind, &text);
            }
            for offset in 0..hunk.right_len {
                let text = right.line(hunk.right_start + offset)?;
                csv_row(
                    &mut out,
                    "right",
                    hunk.right_start + offset + 1,
                    kind,
                    &text,
                );
            }
        }
        print!("{out}");
        return Ok(());
    }

    let mut out = html_head(left_label, right_label);
    render_html_diff(&mut out, left, right, diff, context)?;
    out.push_str("</table>\n</body>\n</html>\n");
    print!("{out}");
    Ok(())
}

/// 把一份文件差异画成四列表（不带 `<table>` 头尾），单文件报告和目录报告里的
/// 「跳到这个文件的差异」共用这一段。
fn render_html_diff(
    out: &mut String,
    left: &mut dyn Lines,
    right: &mut dyn Lines,
    diff: &DiffResult,
    context: usize,
) -> fc_core::Result<()> {
    let count = diff.hunks.len();
    for (index, hunk) in diff.hunks.iter().enumerate() {
        match hunk.tag {
            Tag::Equal => {
                let prev_change = index > 0 && diff.hunks[index - 1].tag.is_change();
                let next_change = index + 1 < count && diff.hunks[index + 1].tag.is_change();
                let len = hunk.left_len;
                if prev_change && next_change && len > context * 2 {
                    html_context(out, left, hunk.left_start, context)?;
                    html_gap(out, len - context * 2);
                    html_context(out, left, hunk.left_start + len - context, context)?;
                } else if prev_change {
                    html_context(out, left, hunk.left_start, context)?;
                } else if next_change {
                    html_context(
                        out,
                        left,
                        hunk.left_start + len.saturating_sub(context),
                        context,
                    )?;
                }
            }
            Tag::Minor => {
                for offset in 0..hunk.left_len {
                    let text = left.line(hunk.left_start + offset)?;
                    let other = right.line(hunk.right_start + offset)?;
                    html_row(
                        out,
                        "minor",
                        Some(hunk.left_start + offset + 1),
                        Some(&text),
                        Some(hunk.right_start + offset + 1),
                        Some(&other),
                    );
                }
            }
            _ => {
                html_hunk(
                    out,
                    hunk.left_start,
                    hunk.left_len,
                    hunk.right_start,
                    hunk.right_len,
                );
                for offset in 0..hunk.left_len.max(hunk.right_len) {
                    let lno = (offset < hunk.left_len).then_some(hunk.left_start + offset + 1);
                    let rno = (offset < hunk.right_len).then_some(hunk.right_start + offset + 1);
                    let ltext = match lno {
                        Some(_) => Some(left.line(hunk.left_start + offset)?),
                        None => None,
                    };
                    let rtext = match rno {
                        Some(_) => Some(right.line(hunk.right_start + offset)?),
                        None => None,
                    };
                    html_row(out, "diff", lno, ltext.as_deref(), rno, rtext.as_deref());
                }
            }
        }
    }
    Ok(())
}

fn html_context(
    out: &mut String,
    left: &mut dyn Lines,
    start: usize,
    count: usize,
) -> fc_core::Result<()> {
    let end = (start + count).min(left.count());
    for index in start..end {
        let text = left.line(index)?;
        html_row(
            out,
            "same",
            Some(index + 1),
            Some(&text),
            Some(index + 1),
            Some(&text),
        );
    }
    Ok(())
}

fn html_row(
    out: &mut String,
    class: &str,
    lno: Option<usize>,
    ltext: Option<&str>,
    rno: Option<usize>,
    rtext: Option<&str>,
) {
    out.push_str("<tr class=\"");
    out.push_str(class);
    out.push_str("\"><td class=\"no\">");
    if let Some(n) = lno {
        out.push_str(&n.to_string());
    }
    out.push_str("</td><td class=\"code\">");
    if let Some(text) = ltext {
        out.push_str(&html_escape(text.trim_end_matches(['\r', '\n'])));
    }
    out.push_str("</td><td class=\"no\">");
    if let Some(n) = rno {
        out.push_str(&n.to_string());
    }
    out.push_str("</td><td class=\"code\">");
    if let Some(text) = rtext {
        out.push_str(&html_escape(text.trim_end_matches(['\r', '\n'])));
    }
    out.push_str("</td></tr>\n");
}

fn html_hunk(out: &mut String, lstart: usize, llen: usize, rstart: usize, rlen: usize) {
    out.push_str(&format!(
        "<tr class=\"hunk\"><td colspan=\"4\">@@ -{},{} +{},{} @@</td></tr>\n",
        lstart + 1,
        llen,
        rstart + 1,
        rlen
    ));
}

fn html_gap(out: &mut String, lines: usize) {
    out.push_str(&format!(
        "<tr class=\"gap\"><td colspan=\"4\">… {lines} 行相同 …</td></tr>\n"
    ));
}

fn html_head(left: &str, right: &str) -> String {
    format!(
        concat!(
            "<!doctype html>\n<html lang=\"zh\">\n<head>\n<meta charset=\"utf-8\">\n",
            "<title>fcmp 比较报告</title>\n<style>\n",
            "body{{background:#14161a;color:#e6e8eb;font:13px/1.5 'Cascadia Mono',Consolas,monospace;margin:24px}}\n",
            "h1{{font-size:16px;font-weight:600;margin:0 0 12px}}\n",
            ".labels{{color:#8b93a1;margin:0 0 16px}}\n",
            ".labels span+span:before{{content:'  ⇄  ';color:#3d7eff}}\n",
            "table{{border-collapse:collapse;width:100%;table-layout:fixed}}\n",
            "td{{padding:1px 8px;vertical-align:top;white-space:pre-wrap;word-break:break-all}}\n",
            "td.no{{width:64px;text-align:right;color:#5d6674;user-select:none}}\n",
            "tr.diff td.code{{background:#2a1f16}}\n",
            "tr.minor td.code{{background:#1b2330;color:#8296b4}}\n",
            "tr.same td.code{{color:#8b93a1}}\n",
            "tr.hunk td{{background:#22262e;color:#3d7eff;padding:2px 8px;font-weight:600}}\n",
            "tr.gap td{{color:#5d6674;background:#191c22;padding:2px 8px}}\n",
            "tr.more td{{color:#5d6674;padding:2px 8px}}\n",
            "a{{color:#7ea6ff;text-decoration:none}}\n",
            "a:hover{{text-decoration:underline}}\n",
            "h2{{font-size:13px;font-weight:600;margin:20px 0 6px;padding-top:8px;border-top:1px solid #2a2e36}}\n",
            "h2:target{{color:#7ea6ff}}\n",
            "</style>\n</head>\n<body>\n<h1>fcmp 比较报告</h1>\n",
            "<p class=\"labels\"><span>{}</span><span>{}</span></p>\n<table>\n"
        ),
        html_escape(left),
        html_escape(right),
    )
}

fn csv_row(out: &mut String, side: &str, line: usize, kind: &str, text: &str) {
    out.push_str(side);
    out.push(',');
    out.push_str(&line.to_string());
    out.push(',');
    out.push_str(kind);
    out.push_str(",\"");
    for ch in text.trim_end_matches(['\r', '\n']).chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push_str("\"\n");
}

fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn binary_report(cli: &Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let summary = binary::compare(&cli.left, &cli.right)?;

    match cli.format() {
        ReportArg::Json => println!("{}", serde_json::to_string_pretty(&summary)?),
        ReportArg::Csv => {
            println!("field,value");
            println!("left,{}", csv_quote(&cli.left.display().to_string()));
            println!("right,{}", csv_quote(&cli.right.display().to_string()));
            println!("left_size,{}", summary.left_size);
            println!("right_size,{}", summary.right_size);
            println!("identical,{}", summary.identical);
            println!("diff_bytes,{}", summary.diff_bytes);
            println!("diff_blocks,{}", summary.diff_blocks);
            match summary.first_diff {
                None => println!("first_diff,"),
                Some(offset) => println!("first_diff,{offset}"),
            }
        }
        ReportArg::Html => {
            let mut out = html_head(
                &cli.left.display().to_string(),
                &cli.right.display().to_string(),
            );
            out.push_str("<tr class=\"hunk\"><td colspan=\"4\">二进制比较</td></tr>\n");
            let rows = [
                ("左侧大小", format!("{} 字节", summary.left_size)),
                ("右侧大小", format!("{} 字节", summary.right_size)),
                (
                    "结论",
                    if summary.identical {
                        "相同"
                    } else {
                        "不同"
                    }
                    .to_string(),
                ),
                (
                    "首个差异偏移",
                    match summary.first_diff {
                        None => "—".to_string(),
                        Some(offset) => offset.to_string(),
                    },
                ),
                (
                    "差异字节",
                    format!("{} 字节 / {} 块", summary.diff_bytes, summary.diff_blocks),
                ),
            ];
            for (label, value) in rows {
                html_row(&mut out, "same", None, Some(label), None, Some(&value));
            }
            out.push_str("</table>\n</body>\n</html>\n");
            print!("{out}");
        }
        ReportArg::Text => {
            if !cli.stats_only {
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

            // 和文本侧对齐：--stats-only 也要给一行结论，不能什么都不打。
            if cli.stats_only {
                match summary.first_diff {
                    None => println!("identical, {} bytes", summary.left_size),
                    Some(offset) => println!(
                        "differ, first difference at byte offset {offset}, {} differing byte(s) across {} block(s)",
                        summary.diff_bytes, summary.diff_blocks
                    ),
                }
            } else {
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
        }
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

/// 目录报告里「点这个文件跳到差异」的目标：生成一节差异表，返回锚点 id。
/// 二进制 / 太大 / 读不出来只写一句实话，不硬凑内容。
fn file_section(
    out: &mut String,
    left_root: &Path,
    right_root: &Path,
    rel: &str,
    ix: usize,
) -> Option<String> {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    const MAX_LINES: usize = 20_000;

    let anchor = format!("f{ix}");
    let too_big = |path: &Path| {
        std::fs::metadata(path)
            .map(|meta| meta.len() > MAX_BYTES)
            .unwrap_or(false)
    };
    let lpath = left_root.join(rel);
    let rpath = right_root.join(rel);

    out.push_str(&format!(
        "<h2 id=\"{anchor}\">{}</h2>\n<p class=\"labels\"><a href=\"#top\">↑ 回到目录</a></p>\n",
        html_escape(rel)
    ));
    if too_big(&lpath) || too_big(&rpath) {
        out.push_str("<p class=\"labels\">文件超过 2 MiB，这一节不展开差异。</p>\n");
        return Some(anchor);
    }
    let (Ok(left), Ok(right)) = (
        fc_core::TextFile::open(&lpath),
        fc_core::TextFile::open(&rpath),
    ) else {
        out.push_str("<p class=\"labels\">不是文本（或读不出来），这一节不展开差异。</p>\n");
        return Some(anchor);
    };
    if left.line_count() > MAX_LINES || right.line_count() > MAX_LINES {
        out.push_str("<p class=\"labels\">行数超过 2 万，这一节省掉差异明细。</p>\n");
        return Some(anchor);
    }

    let diff = diff_files(&left, &right, &DiffOptions::default());
    let mut left_lines = Mapped(&left);
    let mut right_lines = Mapped(&right);
    out.push_str("<table>\n");
    if render_html_diff(out, &mut left_lines, &mut right_lines, &diff, 2).is_err() {
        out.push_str("<tr><td colspan=\"4\">渲染这一节失败</td></tr>\n");
    }
    out.push_str("</table>\n");
    Some(anchor)
}

/// 表格比较（O5）：CSV / TSV / xlsx 按主键的行对齐。页面上的每一行都说明
/// 「左第几行 ↔ 右第几行、主键是什么、哪几列不一样、差多少」。
fn table_report(cli: &Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let opts = table_options(cli);
    let (left_names, left_tables) = load_tables(&cli.left, opts.has_header)?;
    let (right_names, right_tables) = load_tables(&cli.right, opts.has_header)?;

    // 工作表按名字配：左表全走一遍，右表多出来的工作表单独列出「右表独有」。
    let mut sections: Vec<(String, fc_core::table::TableDiff)> = Vec::new();
    for (name, left) in left_names.iter().zip(&left_tables) {
        let right = right_names
            .iter()
            .position(|other| other == name)
            .map(|ix| &right_tables[ix]);
        match right {
            Some(right) => {
                sections.push((name.clone(), fc_core::table::compare(left, right, &opts)))
            }
            None => {
                let empty = fc_core::table::Table {
                    rows: Vec::new(),
                    has_header: left.has_header,
                };
                sections.push((name.clone(), fc_core::table::compare(left, &empty, &opts)));
            }
        }
    }
    for (name, right) in right_names.iter().zip(&right_tables) {
        if !left_names.iter().any(|other| other == name) {
            let empty = fc_core::table::Table {
                rows: Vec::new(),
                has_header: right.has_header,
            };
            sections.push((name.clone(), fc_core::table::compare(&empty, right, &opts)));
        }
    }

    let differ: usize = sections
        .iter()
        .map(|(_, diff)| diff.different + diff.left_only + diff.right_only)
        .sum();

    match cli.format() {
        ReportArg::Json => {
            let sheets: Vec<serde_json::Value> = sections
                .iter()
                .map(|(name, diff)| {
                    let rows: Vec<serde_json::Value> = diff
                        .rows
                        .iter()
                        .filter(|row| row.kind != fc_core::table::RowKind::Same)
                        .map(|row| {
                            let cells: Vec<serde_json::Value> = row
                                .cells
                                .iter()
                                .map(|cell| {
                                    serde_json::json!({
                                        "column": cell.label,
                                        "left": cell.left,
                                        "right": cell.right,
                                        "kind": match cell.kind {
                                            fc_core::table::CellKind::Same => "same",
                                            fc_core::table::CellKind::WithinTolerance => "within-tolerance",
                                            fc_core::table::CellKind::Different => "different",
                                            fc_core::table::CellKind::LeftOnly => "left-only",
                                            fc_core::table::CellKind::RightOnly => "right-only",
                                        },
                                    })
                                })
                                .collect();
                            serde_json::json!({
                                "left_row": row.left_row.map(|row| row + 1),
                                "right_row": row.right_row.map(|row| row + 1),
                                "key": row.key,
                                "kind": match row.kind {
                                    fc_core::table::RowKind::Same => "same",
                                    fc_core::table::RowKind::Different => "different",
                                    fc_core::table::RowKind::LeftOnly => "left-only",
                                    fc_core::table::RowKind::RightOnly => "right-only",
                                },
                                "note": row.note,
                                "cells": cells,
                            })
                        })
                        .collect();
                    serde_json::json!({
                        "sheet": name,
                        "same": diff.same,
                        "different": diff.different,
                        "left_only": diff.left_only,
                        "right_only": diff.right_only,
                        "moved": diff.moved,
                        "within_tolerance": diff.within_tolerance,
                        "rows": rows,
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "left": cli.left.to_string_lossy(),
                    "right": cli.right.to_string_lossy(),
                    "key": opts.key.map(|key| key + 1),
                    "tolerance": opts.tolerance,
                    "sheets": sheets,
                }))?
            );
        }
        ReportArg::Csv => {
            print!("{}", table_csv_report(cli, &opts, &sections));
        }
        ReportArg::Html => {
            print!("{}", table_html_report(cli, &opts, &sections));
        }
        _ => {
            let mut out = String::new();
            out.push_str(&format!(
                "表格比较：{} ↔ {}\n",
                cli.left.display(),
                cli.right.display()
            ));
            out.push_str(&table_settings_line(&opts));
            for (name, diff) in &sections {
                out.push('\n');
                // 分隔符文本表没有工作表名：用文件名当标题。
                let title = if name.is_empty() {
                    cli.left
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_default()
                } else {
                    name.clone()
                };
                out.push_str(&table_section_text(&title, diff));
            }
            if differ == 0 {
                out.push_str("\n结论：表格内容一致（按主键对齐后逐格相同）\n");
            }
            print!("{out}");
        }
    }

    Ok(if differ == 0 {
        ExitCode::from(0)
    } else {
        ExitCode::from(1)
    })
}

fn row_kind_name(kind: fc_core::table::RowKind) -> &'static str {
    use fc_core::table::RowKind;
    match kind {
        RowKind::Same => "same",
        RowKind::Different => "different",
        RowKind::LeftOnly => "left-only",
        RowKind::RightOnly => "right-only",
    }
}

fn cell_kind_name(kind: fc_core::table::CellKind) -> &'static str {
    use fc_core::table::CellKind;
    match kind {
        CellKind::Same => "same",
        CellKind::WithinTolerance => "within-tolerance",
        CellKind::Different => "different",
        CellKind::LeftOnly => "left-only",
        CellKind::RightOnly => "right-only",
    }
}

fn sheet_title(cli: &Cli, name: &str) -> String {
    // 分隔符文本表没有工作表名：用文件名当标题。
    if name.is_empty() {
        cli.left
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default()
    } else {
        name.to_string()
    }
}

/// 表格比较的 CSV：一行一条**有差的格**。`kind` / `cell_kind` 两列把
/// 「整行只有一侧」「整行都变」「只有某几格变」「数值在容差内」分开，脚本才好筛。
fn table_csv_report(
    cli: &Cli,
    _opts: &fc_core::table::TableOptions,
    sections: &[(String, fc_core::table::TableDiff)],
) -> String {
    let mut out = String::from("sheet,kind,key,left_row,right_row,column,left,right,cell_kind\n");
    for (name, diff) in sections {
        let sheet = csv_quote(&sheet_title(cli, name));
        for row in &diff.rows {
            if row.kind == fc_core::table::RowKind::Same {
                continue;
            }
            let left_row = row.left_row.map(|row| (row + 1).to_string());
            let right_row = row.right_row.map(|row| (row + 1).to_string());
            if row.cells.is_empty() {
                out.push_str(&format!(
                    "{sheet},{},{},{},{},,,,\n",
                    row_kind_name(row.kind),
                    csv_quote(&row.key),
                    left_row.unwrap_or_default(),
                    right_row.unwrap_or_default(),
                ));
                continue;
            }
            for cell in &row.cells {
                out.push_str(&format!(
                    "{sheet},{},{},{},{},{},{},{},{}\n",
                    row_kind_name(row.kind),
                    csv_quote(&row.key),
                    left_row.clone().unwrap_or_default(),
                    right_row.clone().unwrap_or_default(),
                    csv_quote(&cell.label),
                    csv_quote(&cell.left),
                    csv_quote(&cell.right),
                    cell_kind_name(cell.kind),
                ));
            }
        }
    }
    out
}

/// 表格比较的 HTML：每张工作表一节，一行差异占两格（左行号 / 右行号），
/// 下面逐格列出「哪一列、左值 → 右值」。
fn table_html_report(
    cli: &Cli,
    opts: &fc_core::table::TableOptions,
    sections: &[(String, fc_core::table::TableDiff)],
) -> String {
    let mut out = html_head(
        &cli.left.display().to_string(),
        &cli.right.display().to_string(),
    );
    out.push_str(&format!(
        "<tr class=\"hunk\"><td colspan=\"4\">{}</td></tr>\n",
        html_escape(table_settings_line(opts).trim_end())
    ));
    for (name, diff) in sections {
        if diff
            .rows
            .iter()
            .all(|row| row.kind == fc_core::table::RowKind::Same)
        {
            continue;
        }
        // h2 不能放在 table 里：关表、开标题、再开表。
        out.push_str(&format!(
            "</table>\n<h2>{}</h2>\n<table>\n",
            html_escape(&sheet_title(cli, name))
        ));
        out.push_str(&format!(
            "<tr class=\"hunk\"><td colspan=\"4\">行：相同 {} / 不同 {} / 只有左侧 {} / 只有右侧 {}</td></tr>\n",
            diff.same, diff.different, diff.left_only, diff.right_only
        ));
        for row in &diff.rows {
            if row.kind == fc_core::table::RowKind::Same {
                continue;
            }
            let left = match row.left_row {
                Some(row) => format!("左第 {} 行", row + 1),
                None => "左：—".to_string(),
            };
            let right = match row.right_row {
                Some(row) => format!("右第 {} 行", row + 1),
                None => "右：—".to_string(),
            };
            out.push_str(&format!(
                "<tr class=\"diff\"><td colspan=\"2\">{} · 主键 {}</td><td colspan=\"2\">{} · {}</td></tr>\n",
                html_escape(&left),
                html_escape(&row.key),
                html_escape(&right),
                html_escape(&row.note),
            ));
            for cell in &row.cells {
                let class = if cell.kind == fc_core::table::CellKind::WithinTolerance {
                    "minor"
                } else {
                    "diff"
                };
                out.push_str(&format!(
                    "<tr class=\"{}\"><td colspan=\"4\">列「{}」：{} → {}（{}）</td></tr>\n",
                    class,
                    html_escape(&cell.label),
                    html_escape(&cell.left),
                    html_escape(&cell.right),
                    cell_kind_name(cell.kind),
                ));
            }
        }
    }
    out.push_str("</table>\n</body>\n</html>\n");
    out
}
fn table_options(cli: &Cli) -> fc_core::table::TableOptions {
    fc_core::table::TableOptions {
        // `--key` 从 1 数（跟 Excel 的列号一致），内部按 0 数。
        key: Some(cli.key.saturating_sub(1)),
        tolerance: cli.tolerance.abs(),
        has_header: !cli.no_header,
        ignore_case: cli.ignore_case,
        map: cli
            .map
            .as_deref()
            .map(fc_core::table::parse_column_map)
            .unwrap_or_default(),
    }
}

fn table_settings_line(opts: &fc_core::table::TableOptions) -> String {
    let key = opts
        .key
        .map(|key| format!("第 {} 列", key + 1))
        .unwrap_or_else(|| "按行位置".to_string());
    let tolerance = if opts.tolerance > 0.0 {
        format!("，数值容差 {}", opts.tolerance)
    } else {
        String::new()
    };
    let header = if !opts.map.is_empty() {
        let pairs: Vec<String> = opts
            .map
            .iter()
            .map(|(left, right)| format!("{}:{}", left + 1, right + 1))
            .collect();
        format!("，列映射 {}", pairs.join(","))
    } else if opts.has_header {
        "，按表头映射列".to_string()
    } else {
        "，按列位置映射".to_string()
    };
    format!("对齐：{key}{tolerance}{header}\n")
}

fn table_section_text(name: &str, diff: &fc_core::table::TableDiff) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "[{name}] 行：相同 {} / 不同 {} / 只有左侧 {} / 只有右侧 {}",
        diff.same, diff.different, diff.left_only, diff.right_only
    ));
    if diff.moved > 0 {
        out.push_str(&format!("（其中 {} 行顺序不同）", diff.moved));
    }
    if diff.within_tolerance > 0 {
        out.push_str(&format!("，{} 格在容差内", diff.within_tolerance));
    }
    out.push('\n');

    for row in &diff.rows {
        let place = match (row.left_row, row.right_row) {
            (Some(left), Some(right)) => format!("左第 {} 行 ↔ 右第 {} 行", left + 1, right + 1),
            (Some(left), None) => format!("左第 {} 行 · 右侧没有", left + 1),
            (None, Some(right)) => format!("右第 {} 行 · 左侧没有", right + 1),
            (None, None) => continue,
        };
        match row.kind {
            fc_core::table::RowKind::Same => {
                // 只有「容差内」的行值得提一句：用户要知道差了多少。
                let soft: Vec<&fc_core::table::CellDiff> = row
                    .cells
                    .iter()
                    .filter(|cell| cell.kind == fc_core::table::CellKind::WithinTolerance)
                    .collect();
                if soft.is_empty() {
                    continue;
                }
                let detail: Vec<String> = soft
                    .iter()
                    .map(|cell| format!("{}: {} → {}", cell.label, cell.left, cell.right))
                    .collect();
                out.push_str(&format!(
                    "  ~ {place}（容差内，算相同）{}\n",
                    detail.join("；")
                ));
            }
            fc_core::table::RowKind::Different => {
                let key = if row.key.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", row.key)
                };
                out.push_str(&format!("  - {place}{key}\n"));
                for cell in &row.cells {
                    let mark = match cell.kind {
                        fc_core::table::CellKind::WithinTolerance => "（容差内）",
                        fc_core::table::CellKind::LeftOnly => "（右侧没有这一列）",
                        fc_core::table::CellKind::RightOnly => "（左侧没有这一列）",
                        _ => "",
                    };
                    out.push_str(&format!(
                        "      列「{}」: {} → {}{mark}\n",
                        cell.label, cell.left, cell.right
                    ));
                }
            }
            fc_core::table::RowKind::LeftOnly | fc_core::table::RowKind::RightOnly => {
                out.push_str(&format!("  + {place}：{}\n", row.note));
            }
        }
    }
    out
}

/// 读一张表：xlsx 读工作簿里的每个工作表，其余当分隔符文本（CSV / TSV）。
fn load_tables(
    path: &std::path::Path,
    has_header: bool,
) -> Result<(Vec<String>, Vec<fc_core::table::Table>), Box<dyn std::error::Error>> {
    let is_xlsx = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xlsx") || ext.eq_ignore_ascii_case("xlsm"));
    if is_xlsx {
        let sheets = fc_core::office::sheet_tables(path)?;
        let names = sheets.iter().map(|(name, _)| name.clone()).collect();
        let tables = sheets
            .into_iter()
            .map(|(_, mut table)| {
                table.has_header = has_header;
                table
            })
            .collect();
        return Ok((names, tables));
    }
    let text = std::fs::read_to_string(path)?;
    Ok((
        vec![String::new()],
        vec![fc_core::table::parse_text(&text, has_header)],
    ))
}

fn dir_report(cli: &Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    // 跟界面的默认规则一致：智能档 —— Word 比正文、Excel 比单元格、文本折 BOM/CRLF，
    // 其余逐字节。目录扫描只把「疑似差异」挑出来，结论由这条规则定。
    let mut report = fc_core::compare_dirs(
        &cli.left,
        &cli.right,
        &fc_core::DirOptions::smart(),
    )?;
    // 大小不同 ≠ 内容不同：同一份文本一侧带 UTF-8 BOM、或 CRLF 与 LF 混用，字节数会差几个。
    // 归档等没有本地路径的来源走不到智能档，这里按文本口径再复核一遍兜底。
    for entry in &mut report.entries {
        if entry.is_dir || entry.status != DirStatus::Different {
            continue;
        }
        let (Some(left_size), Some(right_size)) = (entry.left_size, entry.right_size) else {
            continue;
        };
        if left_size == right_size {
            continue;
        }
        let left = cli.left.join(&entry.rel);
        let right = cli.right.join(&entry.rel);
        if fc_core::text_equivalent(&left, &right) {
            entry.status = DirStatus::Same;
            report.stats.different = report.stats.different.saturating_sub(1);
            report.stats.same += 1;
        }
    }

    match cli.format() {
        ReportArg::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        ReportArg::Csv => {
            let mut out = String::from("rel,status,depth,is_dir\n");
            for entry in &report.entries {
                out.push_str(&csv_quote(&entry.rel));
                out.push(',');
                out.push_str(status_word(entry.status));
                out.push(',');
                out.push_str(&entry.depth.to_string());
                out.push(',');
                out.push_str(if entry.is_dir { "true" } else { "false" });
                out.push('\n');
            }
            print!("{out}");
        }
        ReportArg::Html => {
            let mut out = html_head(&report.left_label, &report.right_label);
            out.push_str("<a id=\"top\"></a>\n");
            // 目录行由引擎递归摊平（`compare_dirs` 自带子目录条目与 depth）；
            // 差异文件的目录行带锚点，表格后面跟这个文件的差异表（O11）。
            let mut sections = String::new();
            let mut linked = 0usize;
            out.push_str("<tr class=\"hunk\"><td colspan=\"4\">目录比较</td></tr>\n");
            for (ix, entry) in report.entries.iter().enumerate() {
                let class = if entry.status == DirStatus::Same {
                    "same"
                } else {
                    "diff"
                };
                let name = if entry.is_dir {
                    format!("{}/", entry.rel)
                } else {
                    entry.rel.clone()
                };
                let label = format!("{}{}", "  ".repeat(entry.depth), name);
                let mut name_html = html_escape(&label);
                if !entry.is_dir && entry.status == DirStatus::Different {
                    if let Some(anchor) =
                        file_section(&mut sections, &cli.left, &cli.right, &entry.rel, ix)
                    {
                        name_html = format!("<a href=\"#{anchor}\">{name_html}</a>");
                        linked += 1;
                    }
                }
                out.push_str(&format!(
                    "<tr class=\"{class}\"><td class=\"no\"></td><td class=\"code\">{}</td>\
                     <td class=\"no\">{}</td><td class=\"code\">{name_html}</td></tr>\n",
                    html_escape(status_word(entry.status)),
                    entry.depth
                ));
            }
            html_gap(
                &mut out,
                report.stats.same
                    + report.stats.different
                    + report.stats.left_only
                    + report.stats.right_only,
            );
            out.push_str("</table>\n");
            if linked > 0 {
                out.push_str(&format!(
                    "<p class=\"labels\">已链接 {linked} 个差异文件的详细差异，点目录行里的名字跳过去。</p>\n"
                ));
            }
            out.push_str(&sections);
            out.push_str("</body>\n</html>\n");
            print!("{out}");
        }
        ReportArg::Text => {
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
    }

    let dirty = report.stats.different + report.stats.left_only + report.stats.right_only > 0;
    Ok(if dirty {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

fn csv_quote(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn status_word(status: DirStatus) -> &'static str {
    match status {
        DirStatus::Same => "same",
        DirStatus::LeftOnly => "left_only",
        DirStatus::RightOnly => "right_only",
        DirStatus::Different => "different",
    }
}

/// `--struct`：JSON / HTML / DOCX 按路径配对比较（`FMT-08` 的 CLI 侧）。
/// 和界面里的结构视图同一套摊平与对齐，输出带路径的差异行——脚本能按 `.a.b[0]`
/// 定位到具体那一处，而不是「第 17 行变了」。
fn struct_report(cli: &Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    use fc_core::structview::{self, Kind};
    let kind = struct_kind_of(&cli.left)
        .or_else(|| struct_kind_of(&cli.right))
        .ok_or("--struct 只认 JSON / JSONC / HTML / DOCX（按扩展名判断）")?;
    let sides = match kind {
        Kind::Json => structview::json_sides(
            Some(&std::fs::read(&cli.left)?),
            Some(&std::fs::read(&cli.right)?),
        )?,
        Kind::Html => structview::html_sides(
            Some(&std::fs::read(&cli.left)?),
            Some(&std::fs::read(&cli.right)?),
        )?,
        Kind::Word => structview::word_sides(Some(&cli.left), Some(&cli.right))?,
    };
    let diff = fc_core::table::compare(&sides.left, &sides.right, &sides.opts);
    let grid = fc_core::table::grid(&sides.left, &sides.right, &diff);
    let changes = diff.different + diff.left_only + diff.right_only;

    // 右侧独有的行左侧几列是空的，路径 / 名字要落到右边去找。
    let cell = |row: &fc_core::table::GridRow, col: usize| -> String {
        row.left
            .get(col)
            .filter(|text| !text.is_empty())
            .or_else(|| row.right.get(col))
            .cloned()
            .unwrap_or_default()
    };
    let kind_name = |row: &fc_core::table::GridRow| -> &'static str {
        match row.kind {
            fc_core::table::RowKind::Same => "same",
            fc_core::table::RowKind::Different => "different",
            fc_core::table::RowKind::LeftOnly => "left-only",
            fc_core::table::RowKind::RightOnly => "right-only",
        }
    };

    if cli.format() == ReportArg::Json {
        let rows: Vec<serde_json::Value> = grid
            .rows
            .iter()
            .filter(|row| row.differs())
            .map(|row| {
                serde_json::json!({
                    "path": cell(row, 1),
                    "name": cell(row, 0).trim().to_string(),
                    "kind": kind_name(row),
                    "type": cell(row, 2),
                    // 两侧各给各的原值：右侧独有的行左边是空的，别用右边的值冒充。
                    "left": row.left.get(3).cloned().unwrap_or_default(),
                    "right": row.right.get(3).cloned().unwrap_or_default(),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "left": cli.left.to_string_lossy(),
                "right": cli.right.to_string_lossy(),
                "kind": match kind {
                    Kind::Json => "json",
                    Kind::Html => "html",
                    Kind::Word => "word",
                },
                "summary": {
                    "same": diff.same,
                    "different": diff.different,
                    "left_only": diff.left_only,
                    "right_only": diff.right_only,
                    "moved": diff.moved,
                },
                "notes": sides.notes,
                "rows": rows,
            }))?
        );
        return Ok(exit_code(changes, false));
    }

    println!(
        "{}（{} 行）· 相同 {} / 不同 {} / 仅左 {} / 仅右 {}",
        kind.label(),
        grid.rows.len(),
        diff.same,
        diff.different,
        diff.left_only,
        diff.right_only
    );
    for row in grid.rows.iter().filter(|row| row.differs()) {
        let path = cell(row, 1);
        let path = if path.is_empty() {
            "(无路径)"
        } else {
            &path
        };
        let (left, right) = (
            row.left.get(3).cloned().unwrap_or_default(),
            row.right.get(3).cloned().unwrap_or_default(),
        );
        // 容器行的值列为空：差异在「数组 · 2 项」这种类型描述上，那就打印类型。
        let (left_type, right_type) = (
            row.left.get(2).cloned().unwrap_or_default(),
            row.right.get(2).cloned().unwrap_or_default(),
        );
        match row.kind {
            fc_core::table::RowKind::LeftOnly => println!("  仅左  {path}  「{left}」"),
            fc_core::table::RowKind::RightOnly => println!("  仅右  {path}  「{right}」"),
            _ if left.is_empty() && right.is_empty() => {
                println!("  不同  {path}  「{left_type}」→「{right_type}」")
            }
            _ => println!("  不同  {path}  「{left}」→「{right}」"),
        }
    }
    for note in &sides.notes {
        println!("  · {note}");
    }
    println!(
        "共 {} 处差异（按路径配对；Ctrl+H 之类的行号口径请看不带 --struct 的输出）",
        changes
    );
    Ok(exit_code(changes, false))
}

fn struct_kind_of(path: &Path) -> Option<fc_core::structview::Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "json" | "jsonc" | "json5" => Some(fc_core::structview::Kind::Json),
        "html" | "htm" | "xhtml" => Some(fc_core::structview::Kind::Html),
        "docx" => Some(fc_core::structview::Kind::Word),
        _ => None,
    }
}

fn exit_code(hunks: usize, ending_differs: bool) -> ExitCode {
    if hunks == 0 && !ending_differs {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
