use std::path::Path;
use std::sync::Mutex;

use fc_core::diff::{diff_files, DiffOptions, Hunk, Tag};
use fc_core::{
    compare_dirs as compare_dir_trees, inline_segments, DirOptions, DirReport, FileInfo, Segment,
    Stats, TextFile,
};
use serde::Serialize;
use tauri::{Manager, State};

/// One visual row per line, so both panes always stay aligned.
struct Session {
    left: TextFile,
    right: TextFile,
    hunks: Vec<Hunk>,
    /// Cumulative first row of each hunk, plus a sentinel at the end.
    hunk_rows: Vec<usize>,
    total_rows: usize,
}

#[derive(Default)]
struct AppState {
    session: Mutex<Option<Session>>,
    /// File pair handed over on the command line (`fcmp-gui.exe a b`), used by
    /// the shell integration once it exists and handy for scripted checks.
    pending: Mutex<Option<PendingPair>>,
}

#[derive(Serialize)]
struct Summary {
    left: FileInfo,
    right: FileInfo,
    stats: Stats,
    total_rows: usize,
    /// Row index of the first non-equal hunk, for the "jump to first change" button.
    first_diff_row: Option<usize>,
    hunk_count: usize,
}

#[derive(Serialize)]
struct Row {
    tag: Tag,
    /// 1-based line number on the left pane, absent when the row is a pure insert.
    ln: Option<usize>,
    rn: Option<usize>,
    lt: String,
    rt: String,
    /// Char-level runs for the left pane; only present on modified rows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    lsl: Vec<Segment>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rsl: Vec<Segment>,
}

fn rows_of(hunk: &Hunk) -> usize {
    hunk.left_len.max(hunk.right_len)
}

#[tauri::command]
fn compare_files(
    left: String,
    right: String,
    state: State<'_, AppState>,
) -> Result<Summary, String> {
    let left_file = TextFile::open(Path::new(&left)).map_err(|err| err.to_string())?;
    let right_file = TextFile::open(Path::new(&right)).map_err(|err| err.to_string())?;

    let diff = diff_files(&left_file, &right_file, &DiffOptions::default());

    let mut hunk_rows = Vec::with_capacity(diff.hunks.len() + 1);
    let mut acc = 0usize;
    let mut first_diff_row = None;
    for hunk in &diff.hunks {
        hunk_rows.push(acc);
        if first_diff_row.is_none() && hunk.tag != Tag::Equal {
            first_diff_row = Some(acc);
        }
        acc += rows_of(hunk);
    }
    hunk_rows.push(acc);

    let summary = Summary {
        left: FileInfo::of(&left_file),
        right: FileInfo::of(&right_file),
        stats: diff.stats,
        total_rows: acc,
        first_diff_row,
        hunk_count: diff.stats.hunks,
    };

    let mut guard = state
        .session
        .lock()
        .map_err(|_| "state poisoned".to_string())?;
    *guard = Some(Session {
        left: left_file,
        right: right_file,
        hunks: diff.hunks,
        hunk_rows,
        total_rows: acc,
    });

    Ok(summary)
}

#[tauri::command]
fn get_rows(start: usize, count: usize, state: State<'_, AppState>) -> Result<Vec<Row>, String> {
    let guard = state
        .session
        .lock()
        .map_err(|_| "state poisoned".to_string())?;
    let session = guard
        .as_ref()
        .ok_or_else(|| "no active comparison".to_string())?;

    let end = (start + count).min(session.total_rows);
    if start >= end {
        return Ok(Vec::new());
    }

    let mut index = session
        .hunk_rows
        .partition_point(|&row| row <= start)
        .saturating_sub(1);
    let mut offset = start - session.hunk_rows[index];
    let mut out = Vec::with_capacity(end - start);

    for _ in start..end {
        // Skip zero-row hunks so the walk always terminates.
        while offset >= rows_of(&session.hunks[index]) {
            index += 1;
            offset = 0;
            if index >= session.hunks.len() {
                return Ok(out);
            }
        }

        let hunk = &session.hunks[index];
        let (ln, rn, lt, rt) = match hunk.tag {
            Tag::Equal => {
                let l = hunk.left_start + offset;
                let r = hunk.right_start + offset;
                (
                    Some(l + 1),
                    Some(r + 1),
                    session.left.line(l).to_string(),
                    session.right.line(r).to_string(),
                )
            }
            Tag::Delete => {
                let l = hunk.left_start + offset;
                (
                    Some(l + 1),
                    None,
                    session.left.line(l).to_string(),
                    String::new(),
                )
            }
            Tag::Insert => {
                let r = hunk.right_start + offset;
                (
                    None,
                    Some(r + 1),
                    String::new(),
                    session.right.line(r).to_string(),
                )
            }
            Tag::Replace => {
                let left = if offset < hunk.left_len {
                    let l = hunk.left_start + offset;
                    Some((l + 1, session.left.line(l).to_string()))
                } else {
                    None
                };
                let right = if offset < hunk.right_len {
                    let r = hunk.right_start + offset;
                    Some((r + 1, session.right.line(r).to_string()))
                } else {
                    None
                };

                match (left, right) {
                    (Some((ln, lt)), Some((rn, rt))) => (Some(ln), Some(rn), lt, rt),
                    (Some((ln, lt)), None) => (Some(ln), None, lt, String::new()),
                    (None, Some((rn, rt))) => (None, Some(rn), String::new(), rt),
                    (None, None) => (None, None, String::new(), String::new()),
                }
            }
        };

        // Modified rows carry char-level runs so the viewer can highlight the
        // exact characters that moved; the cost is bounded by the window size.
        let (lsl, rsl) = if hunk.tag == Tag::Replace && !lt.is_empty() && !rt.is_empty() {
            let (l, r) = inline_segments(&lt, &rt);
            (l, r)
        } else {
            (Vec::new(), Vec::new())
        };

        out.push(Row {
            tag: hunk.tag,
            ln,
            rn,
            lt,
            rt,
            lsl,
            rsl,
        });
        offset += 1;
    }

    Ok(out)
}

#[tauri::command]
fn compare_dirs(left: String, right: String) -> Result<DirReport, String> {
    compare_dir_trees(
        Path::new(&left),
        Path::new(&right),
        &DirOptions::plain(),
    )
    .map_err(|err| err.to_string())
}

/// First screen of a single entry, read through the same source as the
/// comparison so archives preview like folders.
#[tauri::command]
fn peek(base: String, rel: String) -> Result<fc_core::Preview, String> {
    fc_core::preview::preview(
        Path::new(&base),
        &rel,
        fc_core::preview::MAX_PREVIEW_BYTES,
    )
    .map_err(|err| err.to_string())
}

fn parse_direction(raw: &str) -> Result<fc_core::Direction, String> {
    fc_core::Direction::parse(raw).ok_or_else(|| "方向必须是 l2r 或 r2l".to_string())
}

#[tauri::command]
fn sync_plan(left: String, right: String, direction: String) -> Result<fc_core::SyncPlan, String> {
    let dir = parse_direction(&direction)?;
    let report = compare_dir_trees(
        Path::new(&left),
        Path::new(&right),
        &DirOptions::plain(),
    )
    .map_err(|err| err.to_string())?;
    Ok(fc_core::sync::plan(&report, dir))
}

#[tauri::command]
fn sync_apply(
    left: String,
    right: String,
    direction: String,
) -> Result<fc_core::SyncResult, String> {
    let dir = parse_direction(&direction)?;
    let report = compare_dir_trees(
        Path::new(&left),
        Path::new(&right),
        &DirOptions::plain(),
    )
    .map_err(|err| err.to_string())?;
    let plan = fc_core::sync::plan(&report, dir);
    let (from, to) = match dir {
        fc_core::Direction::LeftToRight => {
            (Path::new(&left).to_path_buf(), Path::new(&right).to_path_buf())
        }
        fc_core::Direction::RightToLeft => {
            (Path::new(&right).to_path_buf(), Path::new(&left).to_path_buf())
        }
    };
    fc_core::sync::apply(&from, &to, &plan).map_err(|err| err.to_string())
}

/// One row, one path: used by the Del key and the copy / move buttons.
#[tauri::command]
fn row_delete(base: String, rel: String) -> Result<fc_core::SyncResult, String> {
    fc_core::ops::delete(Path::new(&base), &rel).map_err(|err| err.to_string())
}

#[tauri::command]
fn row_copy(from: String, to: String, rel: String) -> Result<fc_core::SyncResult, String> {
    fc_core::ops::copy(Path::new(&from), Path::new(&to), &rel).map_err(|err| err.to_string())
}

#[tauri::command]
fn row_move(from: String, to: String, rel: String) -> Result<fc_core::SyncResult, String> {
    fc_core::ops::move_entry(Path::new(&from), Path::new(&to), &rel).map_err(|err| err.to_string())
}

#[derive(Serialize, Clone)]
struct PendingPair {
    left: String,
    right: String,
    /// True when both sides should be compared as trees (folder or archive).
    dir_mode: bool,
}

fn looks_like_tree(path: &str) -> bool {
    let p = Path::new(path);
    if p.is_dir() {
        return true;
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "zip" | "jar" | "war" | "apk" | "docx" | "xlsx" | "pptx" | "rar" | "7z" | "tar" | "gz"
            | "tgz" | "bz2" | "xz"
    )
}

#[tauri::command]
fn take_pending_pair(state: State<'_, AppState>) -> Option<PendingPair> {
    state.pending.lock().ok().and_then(|mut guard| guard.take())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // `fcmp-gui.exe <left> <right>` preloads a comparison; anything else falls
    // back to the empty picker.
    let args: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    let pending = if args.len() >= 2 {
        Some(PendingPair {
            left: args[0].clone(),
            right: args[1].clone(),
            dir_mode: looks_like_tree(&args[0]) || looks_like_tree(&args[1]),
        })
    } else {
        None
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            session: Mutex::default(),
            pending: Mutex::new(pending),
        })
        .setup(|app| {
            // Fit the window to the actual monitor: a fixed logical size is
            // meaningless on a 200% display where the desktop is only ~960px
            // wide, and the panes would be clipped off-screen.
            if let Some(window) = app.get_webview_window("main") {
                if let Ok(Some(monitor)) = window.current_monitor() {
                    let scale = monitor.scale_factor();
                    let logical_w = monitor.size().width as f64 / scale;
                    let logical_h = monitor.size().height as f64 / scale;
                    let _ = window.set_size(tauri::LogicalSize::new(
                        (logical_w * 0.86).min(1400.0),
                        (logical_h * 0.86).min(900.0),
                    ));
                    let _ = window.center();
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            compare_files,
            get_rows,
            compare_dirs,
            take_pending_pair,
            peek,
            sync_plan,
            sync_apply,
            row_delete,
            row_copy,
            row_move
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
