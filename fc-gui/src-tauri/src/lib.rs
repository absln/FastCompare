use std::path::Path;
use std::sync::Mutex;

use fc_core::diff::{diff_files, DiffOptions, Hunk, Tag};
use fc_core::{FileInfo, Stats, TextFile};
use serde::Serialize;
use tauri::State;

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

        out.push(Row {
            tag: hunk.tag,
            ln,
            rn,
            lt,
            rt,
        });
        offset += 1;
    }

    Ok(out)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![compare_files, get_rows])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
