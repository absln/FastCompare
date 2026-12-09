use std::path::Path;
use std::sync::Mutex;

use fc_core::diff::{diff_files, DiffOptions, Hunk};
use fc_core::{FileInfo, Stats, TextFile};
use serde::Serialize;
use tauri::State;

/// How many hunks the UI receives in the initial payload. The full list stays
/// on the Rust side and is fetched lazily through `get_hunk`.
const MAX_HUNKS: usize = 5000;

struct Session {
    left: TextFile,
    right: TextFile,
    hunks: Vec<Hunk>,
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
    total_hunks: usize,
    hunks: Vec<Hunk>,
    truncated: bool,
}

#[derive(Serialize)]
struct HunkText {
    left: Vec<String>,
    right: Vec<String>,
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

    let summary = Summary {
        left: FileInfo::of(&left_file),
        right: FileInfo::of(&right_file),
        stats: diff.stats,
        total_hunks: diff.stats.hunks,
        truncated: diff.hunks.len() > MAX_HUNKS,
        hunks: diff.hunks.iter().take(MAX_HUNKS).cloned().collect(),
    };

    let mut guard = state.session.lock().map_err(|_| "state poisoned".to_string())?;
    *guard = Some(Session {
        left: left_file,
        right: right_file,
        hunks: diff.hunks,
    });

    Ok(summary)
}

#[tauri::command]
fn get_hunk(index: usize, state: State<'_, AppState>) -> Result<HunkText, String> {
    let guard = state.session.lock().map_err(|_| "state poisoned".to_string())?;
    let session = guard.as_ref().ok_or_else(|| "no active comparison".to_string())?;
    let hunk = session
        .hunks
        .get(index)
        .ok_or_else(|| format!("hunk {index} out of range"))?;

    let left = (0..hunk.left_len)
        .map(|offset| session.left.line(hunk.left_start + offset).to_string())
        .collect();
    let right = (0..hunk.right_len)
        .map(|offset| session.right.line(hunk.right_start + offset).to_string())
        .collect();

    Ok(HunkText { left, right })
}

/// Viewport access used by the virtualised panes: the frontend never receives
/// the whole document, only the lines it is about to draw.
#[tauri::command]
fn get_viewport(
    side: String,
    start: usize,
    count: usize,
    state: State<'_, AppState>,
) -> Result<Vec<String>, String> {
    let guard = state.session.lock().map_err(|_| "state poisoned".to_string())?;
    let session = guard.as_ref().ok_or_else(|| "no active comparison".to_string())?;
    let file = match side.as_str() {
        "left" => &session.left,
        "right" => &session.right,
        other => return Err(format!("unknown side: {other}")),
    };

    Ok(file
        .window(start, count)
        .into_iter()
        .map(|(_, text)| text)
        .collect())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            compare_files,
            get_hunk,
            get_viewport
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
