use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;


use fc_core::diff::{diff_files, DiffOptions, Hunk, Tag};
use fc_core::streamdiff::{self, LineReader, Pair, Scan};
use fc_core::{
    compare_dirs as compare_dir_trees, inline_segments, DirOptions, DirReport, FileInfo, Segment,
    Stats, TextFile,
};
use serde::Serialize;
mod sessions;
mod undo;

use tauri::{Emitter, Manager, State};

/// Above this size one side, the session streams instead of mapping the pair.
const STREAM_THRESHOLD: u64 = 64 * 1024 * 1024;

/// One side of the comparison. Small files stay mapped (random access is free
/// and the file is already in the page cache); big ones are scanned into a
/// hash table and re-read by line number, which is what keeps a 1 GB pair off
/// the 2 GB memory floor.
enum Doc {
    Mapped(TextFile),
    Streamed {
        scan: Box<Scan>,
        reader: Mutex<LineReader>,
    },
}

impl Doc {
    fn streamed(scan: Box<Scan>) -> Result<Self, String> {
        let reader = LineReader::new(&scan).map_err(|err| err.to_string())?;
        Ok(Doc::Streamed {
            scan,
            reader: Mutex::new(reader),
        })
    }

    fn info(&self) -> FileInfo {
        match self {
            Doc::Mapped(file) => FileInfo::of(file),
            Doc::Streamed { scan, .. } => scan.info(),
        }
    }

    fn line(&self, index: usize) -> Result<String, String> {
        match self {
            Doc::Mapped(file) => Ok(file.line(index).to_string()),
            Doc::Streamed { reader, .. } => {
                let mut guard = reader.lock().map_err(|_| "session poisoned".to_string())?;
                guard.line(index).map_err(|err| err.to_string())
            }
        }
    }
}

/// One visual row per line, so both panes always stay aligned.
struct Session {
    left: Doc,
    right: Doc,
    hunks: Vec<Hunk>,
    /// Cumulative first row of each hunk, plus a sentinel at the end.
    hunk_rows: Vec<usize>,
    total_rows: usize,
}

#[derive(Default)]
struct AppState {
    session: Mutex<Option<Session>>,
    /// Paths handed over by launches after the first one (one per Explorer
    /// "compare" click); two of them make a pair.
    queue: Queue,
    /// The folder session behind the open directory tab. Scanning happens once;
    /// every later request is a page of an already-built index.
    dir: Mutex<Option<DirState>>,
    /// Archive members unpacked into a temp file for views that need a real
    /// path (Office, pictures, hex) and for later windowed hex reads.
    archive_cache: Mutex<HashMap<String, CachedEntry>>,
}

struct CachedEntry {
    /// Kept alive so the temp file exists for as long as the cache entry does.
    _temp: tempfile::TempDir,
    path: PathBuf,
    base_len: u64,
    base_mtime: Option<SystemTime>,
}

/// A folder tab: the scanner index plus the flag the cancel button flips.
struct DirState {
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Shared with the background scan so the deep session can replace the
    /// shallow one without touching this struct.
    session: SharedDirSession,
}

/// Slot the background deep scan writes into; the command layer reads the same
/// slot, so replacing a shallow session never needs the `DirState` lock.
type SharedDirSession =
    std::sync::Arc<Mutex<Option<std::sync::Arc<Mutex<fc_core::DirSession>>>>>;

type Queue = std::sync::Arc<Mutex<Vec<String>>>;

/// One archive rewrite at a time: the slot holds its cancel flag so the window
/// can stop a long RAR/7z rebuild, and a second write gets a clear refusal.
#[derive(Clone, Default)]
struct ArchiveJob {
    slot: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

struct ArchiveGuard {
    slot: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    flag: Arc<AtomicBool>,
    app: tauri::AppHandle,
}

impl ArchiveGuard {
    fn flag(&self) -> Arc<AtomicBool> {
        self.flag.clone()
    }
}

impl Drop for ArchiveGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.slot.lock() {
            if slot
                .as_ref()
                .is_some_and(|flag| Arc::ptr_eq(flag, &self.flag))
            {
                *slot = None;
            }
        }
        let _ = self.app.emit("archive-end", ());
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveProgressEvent {
    done: usize,
    total: usize,
    name: String,
}

fn begin_archive_job(state: &ArchiveJob, app: &tauri::AppHandle) -> Result<ArchiveGuard, String> {
    let mut slot = state
        .slot
        .lock()
        .map_err(|_| "归档任务忙，稍后再试".to_string())?;
    if slot.is_some() {
        return Err("已有归档写入正在进行，请等它结束或先取消".to_string());
    }
    let flag = Arc::new(AtomicBool::new(false));
    *slot = Some(flag.clone());
    drop(slot);
    let _ = app.emit("archive-start", ());
    Ok(ArchiveGuard {
        slot: state.slot.clone(),
        flag,
        app: app.clone(),
    })
}

/// Run the core rewrite off the UI thread so the progress bar can paint and
/// the cancel command can be handled while a large archive is rebuilt.
async fn run_archive_write(
    app: tauri::AppHandle,
    flag: Arc<AtomicBool>,
    path: PathBuf,
    writes: Vec<(String, Vec<u8>)>,
    dirs: Vec<String>,
    remove: Vec<String>,
) -> std::io::Result<()> {
    let app_progress = app.clone();
    let task = tauri::async_runtime::spawn_blocking(move || {
        let mut progress = move |step: fc_core::archive::ArchiveProgress| {
            let _ = app_progress.emit(
                "archive-progress",
                ArchiveProgressEvent {
                    done: step.done,
                    total: step.total,
                    name: step.name,
                },
            );
            !flag.load(Ordering::SeqCst)
        };
        fc_core::archive::update_archive_entries_with_dirs(
            &path,
            &writes,
            &dirs,
            &remove,
            &mut progress,
        )
    });
    match task.await {
        Ok(result) => result,
        Err(err) => Err(std::io::Error::other(format!("归档写入线程失败：{err}"))),
    }
}

fn archive_write_error(label: &str, err: std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::Interrupted {
        format!("{label}: 已取消归档写入，原归档未改动")
    } else {
        format!("{label}: {err}")
    }
}

#[tauri::command]
fn archive_cancel(state: State<'_, ArchiveJob>) -> bool {
    let Ok(slot) = state.slot.lock() else {
        return false;
    };
    match slot.as_ref() {
        Some(flag) => {
            flag.store(true, Ordering::SeqCst);
            true
        }
        None => false,
    }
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
    /// Start row of every non-equal hunk, capped so a pathological diff cannot
    /// blow up the summary payload. Drives the overview strip and F7/F8.
    change_rows: Vec<usize>,
    /// Rows that survive the "only differences" filter, and where each change
    /// starts once equal hunks are removed. Lets the frontend switch views
    /// without rebuilding the session.
    diff_rows: usize,
    same_rows: usize,
    change_rows_diff: Vec<usize>,
    change_rows_truncated: bool,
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

/// Above this many change markers the summary stops listing them; the strip
/// and the jump buttons then work on the first N and say so.
const CHANGE_MARKER_LIMIT: usize = 4096;

fn rows_of(hunk: &Hunk) -> usize {
    hunk.left_len.max(hunk.right_len)
}

#[tauri::command]
fn compare_files(
    left: String,
    right: String,
    state: State<'_, AppState>,
) -> Result<Summary, String> {
    let opts = DiffOptions::default();
    // Big UTF-8 pairs stream; anything this module hands back (Binary /
    // Fallback) goes through the mapped pipeline exactly as before.
    let virtual_pair =
        archive_path_parts(&left).is_some() || archive_path_parts(&right).is_some();
    let streamed = if virtual_pair {
        None
    } else {
        match streamdiff::probe_pair(Path::new(&left), Path::new(&right), &opts) {
            Ok(Pair::Ready(left_scan, right_scan))
                if left_scan.size.max(right_scan.size) >= STREAM_THRESHOLD =>
            {
                Some((left_scan, right_scan))
            }
            _ => None,
        }
    };

    match streamed {
        Some((left_scan, right_scan)) => {
            start_session(Doc::streamed(left_scan)?, Doc::streamed(right_scan)?, &state)
        }
        None => {
            let left_file = open_text_file(&left)?;
            let right_file = open_text_file(&right)?;
            start_session(Doc::Mapped(left_file), Doc::Mapped(right_file), &state)
        }
    }
}

/// Word documents: paragraphs become lines, then everything downstream (diff,
/// viewport, inline highlight) is the ordinary text pipeline.
#[tauri::command]
fn compare_docx(
    left: String,
    right: String,
    state: State<'_, AppState>,
) -> Result<Summary, String> {
    let left_file = docx_text_file(&left, &state)?;
    let right_file = docx_text_file(&right, &state)?;
    start_session(Doc::Mapped(left_file), Doc::Mapped(right_file), &state)
}

fn docx_text_file(path: &str, state: &AppState) -> Result<TextFile, String> {
    let real = materialize(path, state)?;
    let lines = fc_core::docx_lines(&real).map_err(|err| format!("{path}: {err}"))?;
    let mut text = lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    TextFile::from_bytes(std::path::PathBuf::from(path), text.into_bytes())
        .map_err(|err| err.to_string())
}

fn start_session(
    left_doc: Doc,
    right_doc: Doc,
    state: &State<'_, AppState>,
) -> Result<Summary, String> {
    let diff = match (&left_doc, &right_doc) {
        (Doc::Mapped(left), Doc::Mapped(right)) => {
            diff_files(left, right, &DiffOptions::default())
        }
        (Doc::Streamed { scan: left, .. }, Doc::Streamed { scan: right, .. }) => {
            streamdiff::diff_scans(left, right)
        }
        _ => return Err("两侧的打开方式不一致".to_string()),
    };

    let mut hunk_rows = Vec::with_capacity(diff.hunks.len() + 1);
    let mut acc = 0usize;
    let mut diff_rows = 0usize;
    let mut same_rows = 0usize;
    let mut first_diff_row = None;
    let mut change_rows = Vec::new();
    let mut change_rows_diff = Vec::new();
    for hunk in &diff.hunks {
        hunk_rows.push(acc);
        if hunk.tag != Tag::Equal {
            if first_diff_row.is_none() {
                first_diff_row = Some(acc);
            }
            if change_rows.len() < CHANGE_MARKER_LIMIT {
                change_rows.push(acc);
                change_rows_diff.push(diff_rows);
            }
            diff_rows += rows_of(hunk);
        } else {
            same_rows += rows_of(hunk);
        }
        acc += rows_of(hunk);
    }
    hunk_rows.push(acc);

    let summary = Summary {
        left: left_doc.info(),
        right: right_doc.info(),
        stats: diff.stats,
        total_rows: acc,
        diff_rows,
        same_rows,
        first_diff_row,
        hunk_count: diff.stats.hunks,
        change_rows_truncated: change_rows.len() >= CHANGE_MARKER_LIMIT,
        change_rows,
        change_rows_diff,
    };

    let mut guard = state
        .session
        .lock()
        .map_err(|_| "state poisoned".to_string())?;
    *guard = Some(Session {
        left: left_doc,
        right: right_doc,
        hunks: diff.hunks,
        hunk_rows,
        total_rows: acc,
    });

    Ok(summary)
}

/// Byte-level summary for the hex view (sizes, first difference, differing rows).
#[tauri::command]
fn compare_hex(
    left: String,
    right: String,
    state: State<'_, AppState>,
) -> Result<fc_core::HexSummary, String> {
    let left_real = materialize(&left, &state)?;
    let right_real = materialize(&right, &state)?;
    fc_core::hexdiff::summary(&left_real, &right_real).map_err(|err| err.to_string())
}

/// One screen of 16-byte rows, read by offset so a 1 GB pair never loads whole.
#[tauri::command]
fn hex_rows(
    left: String,
    right: String,
    start: usize,
    count: usize,
    state: State<'_, AppState>,
) -> Result<Vec<fc_core::HexRow>, String> {
    let left_real = materialize(&left, &state)?;
    let right_real = materialize(&right, &state)?;
    fc_core::hexdiff::rows(&left_real, &right_real, start, count)
        .map_err(|err| err.to_string())
}

/// Next / previous differing row, scanning outward from the current window.
#[tauri::command]
fn hex_jump(
    left: String,
    right: String,
    from: usize,
    forward: bool,
    state: State<'_, AppState>,
) -> Result<Option<usize>, String> {
    let left_real = materialize(&left, &state)?;
    let right_real = materialize(&right, &state)?;
    fc_core::hexdiff::jump(&left_real, &right_real, from, forward)
        .map_err(|err| err.to_string())
}

/// True when at least one side cannot be read as text: the GUI opens the pair
/// straight into the hex view instead of failing with an error.
#[tauri::command]
fn binary_pair(left: String, right: String, state: State<'_, AppState>) -> bool {
    let (Ok(left_real), Ok(right_real)) = (materialize(&left, &state), materialize(&right, &state))
    else {
        return false;
    };
    matches!(
        streamdiff::probe_pair(&left_real, &right_real, &DiffOptions::default()),
        Ok(Pair::Binary)
    )
}

/// Workbook cells, compared one cell at a time.
#[tauri::command]
fn compare_xlsx(
    left: String,
    right: String,
    state: State<'_, AppState>,
) -> Result<fc_core::SheetDiff, String> {
    let left_real = materialize(&left, &state)?;
    let right_real = materialize(&right, &state)?;
    fc_core::xlsx_diff(&left_real, &right_real).map_err(|err| err.to_string())
}

/// Three versions of one file: the common ancestor plus the two sides.
#[tauri::command]
fn compare_merge(
    base: String,
    left: String,
    right: String,
    state: State<'_, AppState>,
) -> Result<fc_core::MergeResult, String> {
    let base_real = materialize(&base, &state)?;
    let left_real = materialize(&left, &state)?;
    let right_real = materialize(&right, &state)?;
    let base_file = fc_core::TextFile::open(&base_real).map_err(|err| err.to_string())?;
    let left_file = fc_core::TextFile::open(&left_real).map_err(|err| err.to_string())?;
    let right_file = fc_core::TextFile::open(&right_real).map_err(|err| err.to_string())?;
    Ok(fc_core::merge::merge(&base_file, &left_file, &right_file))
}

/// Write the merged text wherever the user picked.
#[tauri::command]
async fn save_text(
    state: State<'_, undo::HistoryStore>,
    app: tauri::AppHandle,
    cancel: State<'_, ArchiveJob>,
    path: String,
    text: String,
) -> Result<(), String> {
    if let Some((base, rel)) = archive_path_parts(&path) {
        if fc_core::archive::archive_format(Path::new(&base)).is_none() {
            return Err("该容器不支持写回，只支持 zip / rar / 7z".to_string());
        }
        let guard = begin_archive_job(&cancel, &app)?;
        let snapshot = state.snapshot(Path::new(&base), "保存归档内文件")?;
        match run_archive_write(
            app.clone(),
            guard.flag(),
            PathBuf::from(&base),
            vec![(rel.to_string(), text.into_bytes())],
            Vec::new(),
            Vec::new(),
        )
        .await
        {
            Ok(()) => {
                drop_archive_cache(&app.state::<AppState>());
                state.commit(snapshot)
            }
            Err(err) => {
                state.abort(snapshot);
                Err(archive_write_error(&path, err))
            }
        }
    } else {
        let snapshot = state.snapshot(Path::new(&path), "保存编辑")?;
        match fc_core::textfile::rewrite_text(Path::new(&path), &text) {
            Ok(()) => state.commit(snapshot),
            Err(err) => {
                state.abort(snapshot);
                Err(err)
            }
        }
    }
}

/// Replace one side of a file pair with the other side, byte for byte. Keeps
/// the source encoding, BOM and line endings intact and has no edit-size cap.
#[tauri::command]
async fn file_copy(
    state: State<'_, undo::HistoryStore>,
    app: tauri::AppHandle,
    cancel: State<'_, ArchiveJob>,
    from: String,
    to: String,
) -> Result<u64, String> {
    if let Some((to_base, to_rel)) = archive_path_parts(&to) {
        if fc_core::archive::archive_format(Path::new(to_base)).is_none() {
            return Err("该容器不支持写回，只支持 zip / rar / 7z".to_string());
        }
        if let Some((from_base, from_rel)) = archive_path_parts(&from) {
            if from_base == to_base && from_rel == to_rel {
                return Err("左右两侧指向同一归档成员，无需复制".to_string());
            }
        }
        let bytes = if let Some((base, rel)) = archive_path_parts(&from) {
            archive_entry_bytes(base, rel)?
        } else {
            std::fs::read(Path::new(&from)).map_err(|err| format!("{from}: {err}"))?
        };
        let guard = begin_archive_job(&cancel, &app)?;
        let snapshot = state.snapshot(Path::new(to_base), "写入归档成员")?;
        match run_archive_write(
            app.clone(),
            guard.flag(),
            PathBuf::from(to_base),
            vec![(to_rel.to_string(), bytes.clone())],
            Vec::new(),
            Vec::new(),
        )
        .await
        {
            Ok(()) => {
                drop_archive_cache(&app.state::<AppState>());
                state.commit(snapshot)?;
                return Ok(bytes.len() as u64);
            }
            Err(err) => {
                state.abort(snapshot);
                return Err(archive_write_error(&to, err));
            }
        }
    }
    if let Some((base, rel)) = archive_path_parts(&from) {
        if std::fs::canonicalize(Path::new(base)).ok()
            == std::fs::canonicalize(Path::new(&to)).ok()
        {
            return Err("目标路径就是归档文件本身，不能覆盖".to_string());
        }
        let snapshot = state.snapshot(Path::new(&to), "从归档复制")?;
        let bytes = match archive_entry_bytes(base, rel) {
            Ok(bytes) => bytes,
            Err(err) => {
                state.abort(snapshot);
                return Err(err);
            }
        };
        if let Err(err) = std::fs::write(Path::new(&to), &bytes) {
            state.abort(snapshot);
            return Err(format!("{to}: {err}"));
        }
        state.commit(snapshot)?;
        return Ok(bytes.len() as u64);
    }
    if std::fs::canonicalize(Path::new(&from)).ok() == std::fs::canonicalize(Path::new(&to)).ok() {
        return Err("左右两侧指向同一个文件，无需复制".to_string());
    }
    let snapshot = state.snapshot(Path::new(&to), "复制文件内容")?;
    match std::fs::copy(Path::new(&from), Path::new(&to)) {
        Ok(size) => {
            state.commit(snapshot)?;
            Ok(size)
        }
        Err(err) => {
            state.abort(snapshot);
            Err(format!("{to}: {err}"))
        }
    }
}

/// Whole file as UTF-8 text, for the editable panes.
#[derive(Serialize)]
struct LoadedText {
    path: String,
    text: String,
    lines: usize,
    size: u64,
    encoding: String,
    eol: String,
}

/// Editing loads everything into the webview, so cap it.
const EDIT_LIMIT: u64 = 32 * 1024 * 1024;

#[tauri::command]
fn load_text(path: String) -> Result<LoadedText, String> {
    let file = if let Some((base, rel)) = archive_path_parts(&path) {
        let bytes = archive_entry_bytes(base, rel)?;
        TextFile::from_bytes(std::path::PathBuf::from(&path), bytes)
            .map_err(|err| err.to_string())?
    } else {
        // Check the size before opening: opening would map the whole file just
        // to reject it.
        let size = std::fs::metadata(Path::new(&path))
            .map_err(|err| err.to_string())?
            .len();
        if size > EDIT_LIMIT {
            return Err(format!(
                "{} 有 {:.1} MiB，超过编辑上限 32 MiB",
                path,
                size as f64 / (1024.0 * 1024.0)
            ));
        }
        TextFile::open(Path::new(&path)).map_err(|err| err.to_string())?
    };
    if file.size > EDIT_LIMIT {
        return Err(format!(
            "{} 有 {:.1} MiB，超过编辑上限 32 MiB",
            path,
            file.size as f64 / (1024.0 * 1024.0)
        ));
    }
    let text = (0..file.line_count())
        .map(|idx| file.line(idx))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(LoadedText {
        path,
        lines: file.line_count(),
        size: file.size,
        encoding: file.encoding.label().to_string(),
        eol: file.eol.label().to_string(),
        text,
    })
}

/// Undo lives at the container level for archive members, because a member
/// write rewrites the whole zip.
fn history_path(path: &str) -> String {
    archive_path_parts(path)
        .map(|(base, _)| base.to_string())
        .unwrap_or_else(|| path.to_string())
}

#[tauri::command]
fn history_state(
    state: State<'_, undo::HistoryStore>,
    left: String,
    right: String,
) -> undo::HistoryView {
    state.view(&history_path(&left), &history_path(&right))
}

#[tauri::command]
fn history_undo(
    state: State<'_, undo::HistoryStore>,
    app: State<'_, AppState>,
    left: String,
    right: String,
) -> Result<undo::HistoryView, String> {
    let view = state.undo(&history_path(&left), &history_path(&right))?;
    drop_archive_cache(&app);
    Ok(view)
}

#[tauri::command]
fn history_redo(
    state: State<'_, undo::HistoryStore>,
    app: State<'_, AppState>,
    left: String,
    right: String,
) -> Result<undo::HistoryView, String> {
    let view = state.redo(&history_path(&left), &history_path(&right))?;
    drop_archive_cache(&app);
    Ok(view)
}

/// Size + modification time, used to notice edits made outside the app.
#[derive(Serialize)]
struct FileStamp {
    size: u64,
    mtime_ms: i64,
}

/// Paths inside an archive use `container.zip::dir/file.txt`. A colon cannot
/// appear in a Windows file name, so the split is unambiguous.
fn archive_path_parts(path: &str) -> Option<(&str, &str)> {
    let (base, rel) = path.split_once("::")?;
    if rel.is_empty() || !is_tree_archive(base) {
        return None;
    }
    Some((base, rel))
}

fn archive_entry_bytes(base: &str, rel: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut source =
        fc_core::dirdiff::open_source(Path::new(base)).map_err(|err| err.to_string())?;
    let mut reader = source
        .open(rel)
        .map_err(|err| format!("{base}::{rel}: {err}"))?;
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|err| format!("{base}::{rel}: {err}"))?;
    Ok(bytes)
}

/// Give an archive member a real path for views that only speak paths. The
/// extracted copy is cached and invalidated when the container changes.
fn materialize(path: &str, state: &AppState) -> Result<PathBuf, String> {
    let Some((base, rel)) = archive_path_parts(path) else {
        return Ok(PathBuf::from(path));
    };
    let meta = std::fs::metadata(base).map_err(|err| format!("{base}: {err}"))?;
    let stamp = (meta.len(), meta.modified().ok());
    {
        let cache = state
            .archive_cache
            .lock()
            .map_err(|_| "archive cache poisoned".to_string())?;
        if let Some(entry) = cache.get(path) {
            if entry.base_len == stamp.0 && entry.base_mtime == stamp.1 {
                return Ok(entry.path.clone());
            }
        }
    }

    let bytes = archive_entry_bytes(base, rel)?;
    let temp = tempfile::Builder::new()
        .prefix("fcmp-entry-")
        .tempdir()
        .map_err(|err| err.to_string())?;
    let name = archive_member_name(rel);
    let file = temp.path().join(name);
    std::fs::write(&file, &bytes).map_err(|err| err.to_string())?;
    let mut cache = state
        .archive_cache
        .lock()
        .map_err(|_| "archive cache poisoned".to_string())?;
    cache.insert(
        path.to_string(),
        CachedEntry {
            _temp: temp,
            path: file.clone(),
            base_len: stamp.0,
            base_mtime: stamp.1,
        },
    );
    Ok(file)
}

/// Keep the extension: Office and picture readers rely on it, while the stem
/// only has to be a safe single path segment.
fn archive_member_name(rel: &str) -> String {
    let base = rel.rsplit('/').next().unwrap_or("entry");
    let clean: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "entry.bin".to_string()
    } else {
        clean
    }
}

fn drop_archive_cache(state: &AppState) {
    if let Ok(mut cache) = state.archive_cache.lock() {
        cache.clear();
    }
}/// Open a text source that may live inside a zip / rar / 7z container.
fn open_text_file(path: &str) -> Result<TextFile, String> {
    if let Some((base, rel)) = archive_path_parts(path) {
        let bytes = archive_entry_bytes(base, rel)?;
        TextFile::from_bytes(std::path::PathBuf::from(path), bytes)
            .map_err(|err| err.to_string())
    } else {
        TextFile::open(Path::new(path)).map_err(|err| err.to_string())
    }
}

#[tauri::command]
fn file_stamp(path: String) -> Option<FileStamp> {
    let meta_path = archive_path_parts(&path)
        .map(|(base, _)| base.to_string())
        .unwrap_or_else(|| path.clone());
    let meta = std::fs::metadata(&meta_path).ok()?;
    let mtime = meta.modified().ok()?;
    let mtime_ms = mtime
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()?;
    Some(FileStamp {
        size: meta.len(),
        mtime_ms,
    })
}

fn make_row(session: &Session, index: usize, offset: usize) -> Result<Row, String> {
    let hunk = &session.hunks[index];
    let (ln, rn, lt, rt) = match hunk.tag {
        Tag::Equal => {
            let l = hunk.left_start + offset;
            let r = hunk.right_start + offset;
            (
                Some(l + 1),
                Some(r + 1),
                session.left.line(l)?,
                session.right.line(r)?,
            )
        }
        Tag::Delete => {
            let l = hunk.left_start + offset;
            (
                Some(l + 1),
                None,
                session.left.line(l)?,
                String::new(),
            )
        }
        Tag::Insert => {
            let r = hunk.right_start + offset;
            (None, Some(r + 1), String::new(), session.right.line(r)?)
        }
        Tag::Replace => {
            let left = if offset < hunk.left_len {
                let l = hunk.left_start + offset;
                Some((l + 1, session.left.line(l)?))
            } else {
                None
            };
            let right = if offset < hunk.right_len {
                let r = hunk.right_start + offset;
                Some((r + 1, session.right.line(r)?))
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

    Ok(Row {
        tag: hunk.tag,
        ln,
        rn,
        lt,
        rt,
        lsl,
        rsl,
    })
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
    get_rows_inner(session, start, count)
}

/// Rows for the "only differences" / "only identical" views. Equal and
/// non-equal hunks are contiguous, so the filtered row number maps back by
/// walking the hunk table; no separate index is stored.
#[tauri::command]
fn get_view_rows(
    start: usize,
    count: usize,
    view: String,
    state: State<'_, AppState>,
) -> Result<Vec<Row>, String> {
    let guard = state
        .session
        .lock()
        .map_err(|_| "state poisoned".to_string())?;
    let session = guard
        .as_ref()
        .ok_or_else(|| "no active comparison".to_string())?;

    let want_same = match view.as_str() {
        "all" => return get_rows_inner(session, start, count),
        "diff" => false,
        "same" => true,
        _ => return Err(format!("未知的查看模式：{view}")),
    };
    filtered_rows(session, want_same, start, count)
}

fn filtered_rows(
    session: &Session,
    want_same: bool,
    start: usize,
    count: usize,
) -> Result<Vec<Row>, String> {
    let mut seen = 0usize;
    let mut out = Vec::with_capacity(count.min(session.total_rows));
    for (index, hunk) in session.hunks.iter().enumerate() {
        if (hunk.tag == Tag::Equal) != want_same {
            continue;
        }
        let rows = rows_of(hunk);
        if rows == 0 {
            continue;
        }
        if seen + rows <= start {
            seen += rows;
            continue;
        }
        let skip = start.saturating_sub(seen);
        for offset in skip..rows {
            out.push(make_row(session, index, offset)?);
            if out.len() >= count {
                return Ok(out);
            }
        }
        seen += rows;
    }

    Ok(out)
}

fn get_rows_inner(session: &Session, start: usize, count: usize) -> Result<Vec<Row>, String> {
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
        while offset >= rows_of(&session.hunks[index]) {
            index += 1;
            offset = 0;
            if index >= session.hunks.len() {
                return Ok(out);
            }
        }
        out.push(make_row(session, index, offset)?);
        offset += 1;
    }
    Ok(out)
}

#[tauri::command]
fn compare_dirs(left: String, right: String) -> Result<DirReport, String> {    compare_dir_trees(
        Path::new(&left),
        Path::new(&right),
        &DirOptions::plain(),
    )
    .map_err(|err| err.to_string())
}

/// What the folder tab shows after the one scan behind it finished.
#[derive(Serialize)]
struct DirOpen {
    id: u64,
    left: String,
    right: String,
    left_total: usize,
    right_total: usize,
    truncated: bool,
    elapsed_ms: u128,
    /// The root listing came back before the deep scan started; the window
    /// shows "deepening" until the `dir-ready` event arrives.
    shallow: bool,
}

/// Payload of `dir-ready`: the true totals once the deep scan has finished.
#[derive(Clone, Serialize)]
struct DirReady {
    id: u64,
    left_total: usize,
    right_total: usize,
    truncated: bool,
}

/// Read the two root listings and return immediately; the full tree is scanned
/// in the background and announced with the `dir-ready` event. This is what
/// keeps a 200k-entry folder from showing an empty window for seconds.
#[tauri::command]
async fn dir_open(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    left: String,
    right: String,
) -> Result<DirOpen, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let cancel = Arc::new(AtomicBool::new(false));
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let slot: SharedDirSession = Arc::new(Mutex::new(None));
    {
        let mut dir_slot = state.dir.lock().map_err(|_| "目录会话忙".to_string())?;
        *dir_slot = Some(DirState {
            cancel: cancel.clone(),
            session: slot.clone(),
        });
    }

    let l = left.clone();
    let r = right.clone();
    let c = cancel.clone();
    let opened = tauri::async_runtime::spawn_blocking(move || {
        fc_core::dircmp::open_shallow(
            Path::new(&l),
            Path::new(&r),
            DirOptions {
                ignore_git: false,
                // Folders compare on size + mtime like BC's "quick" mode; reading
                // every file turned one 1000-file page into four seconds.
                content_check: false,
            },
            fc_core::dircmp::DEFAULT_LIMIT,
            c,
            &mut |_| {},
        )
    })
    .await
    .map_err(|err| err.to_string())?;

    let shallow = match opened {
        Ok(session) => session,
        Err(err) => {
            if let Ok(mut dir_slot) = state.dir.lock() {
                *dir_slot = None;
            }
            return Err(err.to_string());
        }
    };
    if cancel.load(Ordering::Relaxed) {
        if let Ok(mut dir_slot) = state.dir.lock() {
            *dir_slot = None;
        }
        return Err("已取消".to_string());
    }

    let info = DirOpen {
        id,
        left: shallow.left_label.clone(),
        right: shallow.right_label.clone(),
        left_total: shallow.left_total,
        right_total: shallow.right_total,
        truncated: shallow.truncated,
        elapsed_ms: shallow.elapsed_ms,
        shallow: true,
    };
    *slot.lock().map_err(|_| "目录会话忙".to_string())? =
        Some(Arc::new(Mutex::new(shallow)));

    // Deep scan: same cancel flag, same slot. When it lands, the window reloads
    // the root page (and with it the real per-folder status and counts).
    let app2 = app.clone();
    let slot2 = slot.clone();
    let deep_left = left;
    let deep_right = right;
    let deep_cancel = cancel.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let scanned = fc_core::dircmp::open(
            Path::new(&deep_left),
            Path::new(&deep_right),
            DirOptions {
                ignore_git: false,
                content_check: false,
            },
            fc_core::dircmp::DEFAULT_LIMIT,
            deep_cancel.clone(),
            &mut |_| {},
        );
        if deep_cancel.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(session) = scanned {
            let ready = DirReady {
                id,
                left_total: session.left_total,
                right_total: session.right_total,
                truncated: session.truncated,
            };
            if let Ok(mut guard) = slot2.lock() {
                *guard = Some(Arc::new(Mutex::new(session)));
            }
            let _ = app2.emit("dir-ready", ready);
        }
    });

    Ok(info)
}

/// One level of the open tree, at most `limit` rows.
#[tauri::command]
fn dir_children(
    state: State<'_, AppState>,
    rel: String,
    offset: usize,
    limit: usize,
) -> Result<fc_core::DirPage, String> {
    let slot = state.dir.lock().map_err(|_| "目录会话忙".to_string())?;
    let dir = slot.as_ref().ok_or_else(|| "没有打开的目录".to_string())?;
    let guard = dir.session.lock().map_err(|_| "目录会话忙".to_string())?;
    let session = guard.as_ref().ok_or_else(|| "正在扫描".to_string())?;
    let mut session = session.lock().map_err(|_| "目录会话忙".to_string())?;
    session.children(&rel, offset, limit)
}

/// Stop the scan (or drop the index) when the user closes the tab.
#[tauri::command]
fn dir_cancel(state: State<'_, AppState>) {
    use std::sync::atomic::Ordering;
    if let Ok(mut slot) = state.dir.lock() {
        if let Some(dir) = slot.as_ref() {
            dir.cancel.store(true, Ordering::Relaxed);
        }
        *slot = None;
    }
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

#[tauri::command]
fn session_list(store: State<'_, sessions::SessionStore>) -> Vec<sessions::SessionRecord> {
    store.list()
}

#[tauri::command]
fn session_upsert(
    store: State<'_, sessions::SessionStore>,
    record: sessions::SessionRecord,
) -> Result<(), String> {
    store.upsert(record)
}

#[tauri::command]
fn session_delete(store: State<'_, sessions::SessionStore>, id: String) -> Result<(), String> {
    store.delete(&id)
}

#[tauri::command]
fn session_pin(
    store: State<'_, sessions::SessionStore>,
    id: String,
    pinned: bool,
) -> Result<(), String> {
    store.pin(&id, pinned)
}

#[tauri::command]
fn session_rename(
    store: State<'_, sessions::SessionStore>,
    id: String,
    name: Option<String>,
) -> Result<(), String> {
    store.rename(&id, name.as_deref())
}
/// One row, one path: used by the Del key and the copy / move buttons.
#[tauri::command]
async fn row_delete(
    state: State<'_, undo::HistoryStore>,
    app: tauri::AppHandle,
    cancel: State<'_, ArchiveJob>,
    base: String,
    rel: String,
    recycle: bool,
) -> Result<fc_core::OpResult, String> {
    if is_tree_archive(&base) {
        let (count, dirs, bytes) = measure_tree(&base, &rel)?;
        let guard = begin_archive_job(&cancel, &app)?;
        let snapshot = state.snapshot(Path::new(&base), "删除归档成员")?;
        match run_archive_write(
            app.clone(),
            guard.flag(),
            PathBuf::from(&base),
            Vec::new(),
            Vec::new(),
            vec![rel.clone()],
        )
        .await
        {
            Ok(()) => {
                drop_archive_cache(&app.state::<AppState>());
                state.commit(snapshot)?;
                return Ok(fc_core::OpResult {
                    copied_files: count,
                    created_dirs: dirs,
                    bytes,
                    errors: Vec::new(),
                });
            }
            Err(err) => {
                state.abort(snapshot);
                return Err(archive_write_error(&format!("{base}::{rel}"), err));
            }
        }
    }
    if recycle {
        fc_core::ops::recycle(Path::new(&base), &rel).map_err(|err| err.to_string())
    } else {
        fc_core::ops::delete(Path::new(&base), &rel).map_err(|err| err.to_string())
    }
}

#[tauri::command]
async fn row_copy(
    app: tauri::AppHandle,
    cancel: State<'_, ArchiveJob>,
    from: String,
    to: String,
    rel: String,
) -> Result<fc_core::OpResult, String> {
    if is_tree_archive(&to) {
        return copy_into_archive_job(&app, &cancel, &from, &to, &rel, false).await;
    }
    if is_tree_archive(&from) {
        return copy_out_of_archive(&from, &to, &rel);
    }
    fc_core::ops::copy(Path::new(&from), Path::new(&to), &rel).map_err(|err| err.to_string())
}

#[tauri::command]
async fn row_move(
    app: tauri::AppHandle,
    cancel: State<'_, ArchiveJob>,
    from: String,
    to: String,
    rel: String,
) -> Result<fc_core::OpResult, String> {
    if is_tree_archive(&to) {
        return copy_into_archive_job(&app, &cancel, &from, &to, &rel, true).await;
    }
    if is_tree_archive(&from) {
        let result = copy_out_of_archive(&from, &to, &rel)?;
        let guard = begin_archive_job(&cancel, &app)?;
        run_archive_write(
            app.clone(),
            guard.flag(),
            PathBuf::from(&from),
            Vec::new(),
            Vec::new(),
            vec![rel.clone()],
        )
        .await
        .map_err(|err| archive_write_error(&format!("{from}::{rel}"), err))?;
        drop_archive_cache(&app.state::<AppState>());
        Ok(result)
    } else {
        fc_core::ops::move_entry(Path::new(&from), Path::new(&to), &rel)
            .map_err(|err| err.to_string())
    }
}

/// Rename one row in place. Real folders use the filesystem rename, which
/// keeps the entry's timestamps; archives are rewritten under the new member
/// name. The caller supplies only a name, never a path: a rename stays in the
/// same parent and can never overwrite an existing entry.
#[tauri::command]
async fn row_rename(
    state: State<'_, undo::HistoryStore>,
    app: tauri::AppHandle,
    cancel: State<'_, ArchiveJob>,
    base: String,
    rel: String,
    new_name: String,
) -> Result<String, String> {
    if !is_tree_archive(&base) {
        return fc_core::ops::rename(Path::new(&base), &rel, &new_name)
            .map_err(|err| err.to_string());
    }
    let new_rel = renamed_rel(&rel, &new_name)?;
    if new_rel == rel {
        return Ok(new_rel);
    }
    if tree_exists(&base, &new_rel)? {
        return Err(format!("归档里已有同名成员：{new_rel}"));
    }
    let (files, dirs) = archive_rename_plan(&base, &rel, &new_rel)?;

    let guard = begin_archive_job(&cancel, &app)?;
    let snapshot = state.snapshot(Path::new(&base), "重命名归档成员")?;
    match run_archive_write(
        app.clone(),
        guard.flag(),
        PathBuf::from(&base),
        files,
        dirs,
        vec![rel.clone()],
    )
    .await
    {
        Ok(()) => {
            drop_archive_cache(&app.state::<AppState>());
            state.commit(snapshot)?;
            Ok(new_rel)
        }
        Err(err) => {
            state.abort(snapshot);
            Err(archive_write_error(&format!("{base}::{rel}"), err))
        }
    }
}

/// Create one empty folder on either side. Real folders use `create_dir`;
/// archives add one directory member and rewrite the container.
#[tauri::command]
async fn row_mkdir(
    state: State<'_, undo::HistoryStore>,
    app: tauri::AppHandle,
    cancel: State<'_, ArchiveJob>,
    base: String,
    parent: String,
    new_name: String,
) -> Result<String, String> {
    if !is_tree_archive(&base) {
        return fc_core::ops::create_dir(Path::new(&base), &parent, &new_name)
            .map_err(|err| err.to_string());
    }
    let new_rel = child_rel(&parent, &new_name)?;
    if !parent.is_empty() {
        if !tree_exists(&base, &parent)? {
            return Err(format!("归档里没有目录 {parent}"));
        }
        if !tree_is_dir(&base, &parent)? {
            return Err(format!("{parent} 不是目录"));
        }
    }
    if tree_exists(&base, &new_rel)? {
        return Err(format!("归档里已有同名成员：{new_rel}"));
    }

    let guard = begin_archive_job(&cancel, &app)?;
    let snapshot = state.snapshot(Path::new(&base), "新建归档目录")?;
    match run_archive_write(
        app.clone(),
        guard.flag(),
        PathBuf::from(&base),
        Vec::new(),
        vec![new_rel.clone()],
        Vec::new(),
    )
    .await
    {
        Ok(()) => {
            drop_archive_cache(&app.state::<AppState>());
            state.commit(snapshot)?;
            Ok(new_rel)
        }
        Err(err) => {
            state.abort(snapshot);
            Err(archive_write_error(&format!("{base}::{new_rel}"), err))
        }
    }
}

fn child_rel(parent: &str, new_name: &str) -> Result<String, String> {
    if !parent.is_empty() {
        safe_rel(parent)?;
    }
    let name = new_name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(format!("非法名称：{new_name}"));
    }
    Ok(if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    })
}

fn renamed_rel(rel: &str, new_name: &str) -> Result<String, String> {
    let name = new_name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(format!("非法名称：{new_name}"));
    }
    let parent = rel.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
    Ok(if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    })
}

fn remap_archive_rel(name: &str, old: &str, new: &str) -> Result<String, String> {
    if name == old {
        return Ok(new.to_string());
    }
    match name.strip_prefix(&format!("{old}/")) {
        Some(rest) => Ok(format!("{new}/{rest}")),
        None => Err(format!("成员 {name} 不在 {old} 下面")),
    }
}

/// File writes and directory members for an archive rename.
type RenamePlan = (Vec<(String, Vec<u8>)>, Vec<String>);

/// Read one archive subtree and rewrite every member name under `new_rel`.
/// The caller then removes `rel` and writes this plan through the same archive
/// writer used by copy and delete.
fn archive_rename_plan(
    base: &str,
    rel: &str,
    new_rel: &str,
) -> Result<RenamePlan, String> {
    let content = read_tree(base, rel)?;
    let mut files = Vec::with_capacity(content.files.len());
    for (name, bytes) in content.files {
        files.push((remap_archive_rel(&name, rel, new_rel)?, bytes));
    }
    let mut dirs = Vec::with_capacity(content.dirs.len());
    for name in content.dirs {
        dirs.push(remap_archive_rel(&name, rel, new_rel)?);
    }
    Ok((files, dirs))
}

fn safe_rel(rel: &str) -> Result<(), String> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || rel
            .split(['/', '\\'])
            .any(|part| part == ".." || part.is_empty())
    {
        return Err(format!("不安全的相对路径：{rel}"));
    }
    Ok(())
}

/// File bytes and directory counts for one row (a file or a whole subtree),
/// read through the same source abstraction folders and archives share.
struct TreeContent {
    files: Vec<(String, Vec<u8>)>,
    dirs: Vec<String>,
    bytes: u64,
}

fn read_tree(base: &str, rel: &str) -> Result<TreeContent, String> {
    safe_rel(rel)?;
    let mut source =
        fc_core::dirdiff::open_source(Path::new(base)).map_err(|err| err.to_string())?;
    let manifest = source.scan().map_err(|err| err.to_string())?;
    let prefix = format!("{}/", rel.trim_end_matches('/'));
    let mut content = TreeContent {
        files: Vec::new(),
        dirs: Vec::new(),
        bytes: 0,
    };
    let mut found = false;
    for entry in manifest {
        let in_row = entry.rel == rel || entry.rel.starts_with(&prefix);
        if !in_row {
            continue;
        }
        found = true;
        if entry.is_dir {
            content.dirs.push(entry.rel);
            continue;
        }
        use std::io::Read;
        let mut reader = source
            .open(&entry.rel)
            .map_err(|err| format!("{base}::{}: {err}", entry.rel))?;
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|err| format!("{base}::{}: {err}", entry.rel))?;
        content.bytes += bytes.len() as u64;
        content.files.push((entry.rel, bytes));
    }
    if !found {
        return Err(format!("{base} 中找不到 {rel}"));
    }
    Ok(content)
}

/// Does this relative path name a file or directory in the base? Used before
/// a rename so the writer never silently replaces an existing member.
fn tree_exists(base: &str, rel: &str) -> Result<bool, String> {
    safe_rel(rel)?;
    let mut source =
        fc_core::dirdiff::open_source(Path::new(base)).map_err(|err| err.to_string())?;
    let manifest = source.scan().map_err(|err| err.to_string())?;
    let prefix = format!("{}/", rel.trim_end_matches('/'));
    Ok(manifest
        .iter()
        .any(|entry| entry.rel == rel || entry.rel.starts_with(&prefix)))
}

/// Is this path a directory, either through an explicit entry or because some
/// member lives below it? New folders may only be placed below a directory.
fn tree_is_dir(base: &str, rel: &str) -> Result<bool, String> {
    safe_rel(rel)?;
    let mut source =
        fc_core::dirdiff::open_source(Path::new(base)).map_err(|err| err.to_string())?;
    let manifest = source.scan().map_err(|err| err.to_string())?;
    if let Some(entry) = manifest.iter().find(|entry| entry.rel == rel) {
        return Ok(entry.is_dir);
    }
    // Some zip writers omit explicit directory members; a folder still exists
    // logically when a member lives below it.
    let prefix = format!("{}/", rel.trim_end_matches('/'));
    Ok(manifest.iter().any(|entry| entry.rel.starts_with(&prefix)))
}

/// Count and measure one row without reading any file bytes.
fn measure_tree(base: &str, rel: &str) -> Result<(usize, usize, u64), String> {
    safe_rel(rel)?;
    let mut source =
        fc_core::dirdiff::open_source(Path::new(base)).map_err(|err| err.to_string())?;
    let manifest = source.scan().map_err(|err| err.to_string())?;
    let prefix = format!("{}/", rel.trim_end_matches('/'));
    let mut files = 0;
    let mut dirs = 0;
    let mut bytes = 0u64;
    let mut found = false;
    for entry in manifest {
        if entry.rel == rel || entry.rel.starts_with(&prefix) {
            found = true;
            if entry.is_dir {
                dirs += 1;
            } else {
                files += 1;
                bytes += entry.size;
            }
        }
    }
    if !found {
        return Err(format!("{base} 中找不到 {rel}"));
    }
    Ok((files, dirs, bytes))
}

#[cfg(test)]
fn copy_into_archive(
    app: &AppState,
    from: &str,
    to: &str,
    rel: &str,
    remove_source: bool,
) -> Result<fc_core::OpResult, String> {
    if from == to {
        return Err("源和目标相同".to_string());
    }
    let content = read_tree(from, rel)?;
    // Copy replaces the destination row: stale members below a copied
    // directory must not survive as a merged tree.
    let remove = vec![rel.to_string()];
    fc_core::archive::update_archive_entries_with_dirs(
        Path::new(to),
        &content.files,
        &content.dirs,
        &remove,
        &mut |_| true,
    )
        .map_err(|err| format!("{to}: {err}"))?;
    drop_archive_cache(app);
    if from != to && remove_source {
        // Across two containers the source goes only after the target has been
        // committed. A failed source rewrite leaves both copies rather than
        // losing data.
        if is_tree_archive(from) {
            fc_core::archive::update_archive_entries(Path::new(from), &[], &[rel.to_string()])
                .map_err(|err| format!("{from}::{rel}: {err}"))?;
            drop_archive_cache(app);
        } else {
            fc_core::ops::delete(Path::new(from), rel).map_err(|err| err.to_string())?;
        }
    }
    Ok(fc_core::OpResult {
        copied_files: content.files.len(),
        created_dirs: content.dirs.len(),
        bytes: content.bytes,
        errors: Vec::new(),
    })
}

async fn copy_into_archive_job(
    app: &tauri::AppHandle,
    cancel: &ArchiveJob,
    from: &str,
    to: &str,
    rel: &str,
    remove_source: bool,
) -> Result<fc_core::OpResult, String> {
    if from == to {
        return Err("源和目标相同".to_string());
    }
    let content = read_tree(from, rel)?;
    let copied_files = content.files.len();
    let guard = begin_archive_job(cancel, app)?;
    let remove = vec![rel.to_string()];
    run_archive_write(
        app.clone(),
        guard.flag(),
        PathBuf::from(to),
        content.files,
        content.dirs.clone(),
        remove,
    )
    .await
    .map_err(|err| archive_write_error(to, err))?;
    drop_archive_cache(&app.state::<AppState>());
    if from != to && remove_source {
        // Only remove the source after the target is complete; a cancelled or
        // failed source rewrite leaves both copies instead of losing data.
        if is_tree_archive(from) {
            run_archive_write(
                app.clone(),
                guard.flag(),
                PathBuf::from(from),
                Vec::new(),
                Vec::new(),
                vec![rel.to_string()],
            )
            .await
            .map_err(|err| archive_write_error(&format!("{from}::{rel}"), err))?;
            drop_archive_cache(&app.state::<AppState>());
        } else {
            fc_core::ops::delete(Path::new(from), rel).map_err(|err| err.to_string())?;
        }
    }
    Ok(fc_core::OpResult {
        copied_files,
        created_dirs: content.dirs.len(),
        bytes: content.bytes,
        errors: Vec::new(),
    })
}

fn copy_out_of_archive(
    from: &str,
    to: &str,
    rel: &str,
) -> Result<fc_core::OpResult, String> {
    let content = read_tree(from, rel)?;
    let dest_root = Path::new(to);
    for dir_rel in &content.dirs {
        safe_rel(dir_rel)?;
        let dest = dest_root.join(dir_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        std::fs::create_dir_all(&dest).map_err(|err| format!("{}: {err}", dest.display()))?;
    }
    for (file_rel, bytes) in &content.files {
        safe_rel(file_rel)?;
        let dest = dest_root.join(file_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("{}: {err}", parent.display()))?;
        }
        std::fs::write(&dest, bytes).map_err(|err| format!("{}: {err}", dest.display()))?;
    }
    Ok(fc_core::OpResult {
        copied_files: content.files.len(),
        created_dirs: content.dirs.len(),
        bytes: content.bytes,
        errors: Vec::new(),
    })
}

#[derive(Serialize)]
struct ImageSide {
    path: String,
    /// `data:image/png;base64,…`, ready for `<img src>`.
    data_url: String,
    info: fc_core::ImageInfo,
    identical: bool,
    error: Option<String>,
}

#[derive(Serialize)]
struct ImagePair {
    left: ImageSide,
    right: ImageSide,
    /// Byte-for-byte equality, decided in Rust; the view also offers a pixel
    /// difference for pictures that differ only in metadata.
    identical: bool,
    /// True when both sides decoded to the same pixel dimensions.
    same_size: bool,
}

/// Bigger than this and we refuse to inflate it into a data URL.
const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

#[tauri::command]
fn image_pair(
    left: String,
    right: String,
    state: State<'_, AppState>,
) -> Result<ImagePair, String> {
    let left_side = image_side(&left, &state)?;
    let right_side = image_side(&right, &state)?;
    let identical = left_side.identical && right_side.identical;
    let same_size = left_side.info.width == right_side.info.width
        && left_side.info.height == right_side.info.height
        && left_side.info.width > 0;
    Ok(ImagePair {
        left: left_side,
        right: right_side,
        identical,
        same_size,
    })
}

fn image_side(path: &str, state: &AppState) -> Result<ImageSide, String> {
    let real = materialize(path, state)?;
    let info = fc_core::image_info::info(&real).map_err(|err| format!("{path}: {err}"))?;
    if info.bytes > MAX_IMAGE_BYTES {
        return Ok(ImageSide {
            path: path.to_string(),
            data_url: String::new(),
            info,
            identical: false,
            error: Some("图片超过 64 MB，未载入预览".to_string()),
        });
    }
    let bytes = std::fs::read(&real).map_err(|err| err.to_string())?;
    let mime = match info.format_label {
        "PNG" => "image/png",
        "JPEG" => "image/jpeg",
        "GIF" => "image/gif",
        "BMP" => "image/bmp",
        "WebP" => "image/webp",
        "ICO" => "image/x-icon",
        _ => "application/octet-stream",
    };
    Ok(ImageSide {
        path: path.to_string(),
        data_url: format!("data:{mime};base64,{}", base64(&bytes)),
        info,
        identical: true,
        error: None,
    })
}

/// Minimal base64: avoids a dependency for the one place that needs it.
fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len() / 3 * 4 + 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).map(|b| u32::from(*b)).unwrap_or(0);
        let b2 = chunk.get(2).map(|b| u32::from(*b)).unwrap_or(0);
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// What the shell integration should open: decided by extension, so a second
/// Explorer click lands in the right view without touching the mode buttons.
fn suggest_mode(left: &str, right: &str) -> &'static str {
    let ext = |path: &str| {
        Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
    };
    let l = ext(left);
    let r = ext(right);
    let tree = |e: &str| {
        matches!(
            e,
            "zip" | "jar" | "war" | "apk" | "pptx" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2"
                | "xz"
        )
    };
    if Path::new(left).is_dir() || Path::new(right).is_dir() || tree(&l) || tree(&r) {
        return "dir";
    }
    if l == "xlsx" && r == "xlsx" {
        return "xlsx";
    }
    if fc_core::is_image(Path::new(left)) && fc_core::is_image(Path::new(right)) {
        return "image";
    }
    "file"
}

#[derive(Serialize, Clone)]
struct PendingPair {
    left: String,
    right: String,
    /// True when both sides should be compared as trees (folder or archive).
    dir_mode: bool,
    /// `dir` / `docx` / `xlsx` / `image` / `file`.
    mode: &'static str,
}

/// A folder vs a file is never a valid pair, so the queue needs to know which
/// side each waiting path belongs to. A path that no longer exists falls back
/// to its trailing separator.
/// Archives that are compared as trees, so pairing treats them like folders.
/// Office files are zip containers but get their own comparator instead.
fn is_tree_archive(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "zip" | "jar" | "war" | "apk" | "rar" | "7z"
    )
}

fn path_is_dir(path: &str) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_dir())
        .unwrap_or_else(|_| path.ends_with('\\') || path.ends_with('/'))
        || is_tree_archive(path)
}

/// Explorer sends one path per invocation. Keep at most one waiting path: a
/// path of the other kind replaces it, the way picking a new left side does.
fn enqueue_path(queue: &mut Vec<String>, path: String) {
    let same_kind = queue
        .last()
        .map(|waiting| path_is_dir(waiting) == path_is_dir(&path))
        .unwrap_or(true);
    if !same_kind || queue.len() >= 2 {
        queue.clear();
    }
    queue.push(path);
}

#[tauri::command]
fn take_pending_pair(state: State<'_, AppState>) -> Option<PendingPair> {
    // Two paths queued up (each right-click launches us once) become a pair.
    let pair = {
        let mut queue = state.queue.lock().ok()?;
        if queue.len() < 2 {
            None
        } else if path_is_dir(&queue[0]) != path_is_dir(&queue[1]) {
            // Never compare a folder against a file: the newer pick stays waiting.
            let kept = queue.pop()?;
            queue.clear();
            queue.push(kept);
            None
        } else {
            let left = queue.remove(0);
            let right = queue.remove(0);
            Some(PendingPair {
                mode: suggest_mode(&left, &right),
                dir_mode: suggest_mode(&left, &right) == "dir",
                left,
                right,
            })
        }
    };
    sync_compare_with_queue(&state.queue);
    pair
}

/// What is waiting for a partner, so the window can say so instead of looking
/// stuck after a single right-click.
#[derive(Serialize)]
struct QueueHint {
    paths: Vec<String>,
}

#[tauri::command]
fn pending_hint(state: State<'_, AppState>) -> Option<QueueHint> {
    let queue = state.queue.lock().ok()?;
    if queue.is_empty() {
        return None;
    }
    Some(QueueHint {
        paths: queue.clone(),
    })
}

#[tauri::command]
fn clear_queue(state: State<'_, AppState>) {
    if let Ok(mut queue) = state.queue.lock() {
        queue.clear();
    }
    sync_compare_with_queue(&state.queue);
}

/// What a path is, so the window can refuse a file-vs-folder comparison before
/// it runs instead of failing deep inside the engine.
#[tauri::command]
fn path_kind(path: String) -> &'static str {
    if archive_path_parts(&path).is_some() {
        return "file";
    }
    if is_tree_archive(&path) {
        return "dir";
    }
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => "dir",
        Ok(_) => "file",
        Err(_) if path.ends_with('\\') || path.ends_with('/') => "dir",
        Err(_) => "missing",
    }
}

/// `%TEMP%\fcmp-gui.port` holds the port of the running instance.
fn instance_file() -> std::path::PathBuf {
    std::env::temp_dir().join("fcmp-gui.port")
}

/// Explorer has two verbs: `--left` plants the comparison anchor, `--with`
/// pairs the anchor with the picked item. Without a verb the path simply joins
/// the queue, which is the old "pick two" flow.
fn launch_lines(raw: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut action = "";
    for arg in raw {
        match arg.as_str() {
            "--left" => {
                action = "left";
                continue;
            }
            "--with" => {
                action = "with";
                continue;
            }
            other if other.starts_with('-') => continue,
            _ => {}
        }
        if action.is_empty() {
            lines.push(arg.clone());
        } else {
            // A tab cannot appear in a Windows file name, so it is a safe
            // separator between the verb and the path.
            lines.push(format!("{action}\t{arg}"));
        }
        action = "";
    }
    lines
}

fn apply_launch(queue: &mut Vec<String>, line: &str) {
    if let Some(path) = line.strip_prefix("left\t") {
        queue.clear();
        queue.push(path.to_string());
    } else if let Some(path) = line.strip_prefix("with\t") {
        enqueue_path(queue, path.to_string());
    } else {
        enqueue_path(queue, line.to_string());
    }
}

/// Hand the paths to the instance that is already running.
fn forward_to_running(lines: &[String]) -> bool {
    let Some(port) = std::fs::read_to_string(instance_file())
        .ok()
        .and_then(|text| text.trim().parse::<u16>().ok())
    else {
        return false;
    };
    let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    use std::io::Write;
    let payload = format!("{}\n", lines.join("\n"));
    stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok()
}

/// Own the single-instance port and push incoming paths into the queue.
fn start_listener(queue: Queue) {
    let listener = match std::net::TcpListener::bind(("127.0.0.1", 0)) {
        Ok(listener) => listener,
        Err(_) => return,
    };
    let Ok(port) = listener.local_addr().map(|addr| addr.port()) else {
        return;
    };
    let _ = std::fs::write(instance_file(), port.to_string());

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut payload = String::new();
            let mut stream = stream;
            // The sender closes right after writing, so this reads to EOF.
            let _ = std::io::Read::read_to_string(&mut stream, &mut payload);
            if let Ok(mut queue) = queue.lock() {
                for line in payload.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    apply_launch(&mut queue, line);
                }
            }
            sync_compare_with_queue(&queue);
        }
    });
}

/// Explorer builds its shortcut menu from the registry for every right-click.
/// Keep "与左侧比较" disabled until the app actually has a left anchor, so a
/// single item never offers a comparison that cannot run.
#[cfg(windows)]
fn set_compare_with_visible(visible: bool) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // The front end polls the queue every 700 ms; only touch the registry when
    // the state actually changes.
    static LAST: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|err| err.into_inner());
        if *last == Some(visible) {
            return;
        }
        *last = Some(visible);
    }
    for parent in [
        r"Software\Classes\*\shell",
        r"Software\Classes\Directory\shell",
        r"Software\Classes\Drive\shell",
    ] {
        let key = format!("HKCU\\{parent}\\fcmp.with");
        let mut command = std::process::Command::new("reg.exe");
        if visible {
            command.args(["delete", &key, "/v", "LegacyDisable", "/f"]);
        } else {
            command.args(["add", &key, "/v", "LegacyDisable", "/t", "REG_SZ", "/d", "", "/f"]);
        }
        command.creation_flags(CREATE_NO_WINDOW);
        let _ = command.status();
    }
}

#[cfg(not(windows))]
fn set_compare_with_visible(_visible: bool) {}

/// Explorer's 「与左侧比较」 is useful only while exactly one path is waiting
/// as the left anchor; hide it once the pair is formed or the queue is cleared.
fn sync_compare_with_queue(queue: &Queue) {
    let waiting = queue
        .lock()
        .map(|paths| paths.len() == 1)
        .unwrap_or(false);
    set_compare_with_visible(waiting);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // `fcmp-gui.exe <left> <right>` preloads a comparison; `--left` / `--with`
    // are the two Explorer verbs, and a bare path waits for its partner.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let lines = launch_lines(&args);

    if !lines.is_empty() && forward_to_running(&lines) {
        // Another window already owns this session: it got the paths, we exit.
        return;
    }

    let queue: Queue = std::sync::Arc::new(Mutex::new(Vec::new()));
    start_listener(queue.clone());

    // Both shapes go into the same queue: two paths are a ready pair, one path
    // waits for its partner.
    if let Ok(mut guard) = queue.lock() {
        for line in lines.iter().take(2) {
            apply_launch(&mut guard, line);
        }
    }
    sync_compare_with_queue(&queue);

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            session: Mutex::default(),
            queue,
            dir: Mutex::new(None),
            archive_cache: Mutex::default(),
        })
        .manage(ArchiveJob::default())
        .setup(|app| {
            // Recent sessions live beside the app config so a folder comparison
            // can be reopened next launch without picking both paths again.
            let sessions_path = app
                .path()
                .app_config_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
                .join("sessions.json");
            app.manage(sessions::SessionStore::load(sessions_path));

            let history_path = app
                .path()
                .app_config_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
                .join("undo");
            app.manage(undo::HistoryStore::load(history_path));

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
            compare_docx,
            compare_xlsx,
            compare_hex,
            compare_merge,
            save_text,
            file_copy,
            archive_cancel,
            history_state,
            history_undo,
            history_redo,
            load_text,
            file_stamp,
            image_pair,
            get_rows,
            get_view_rows,
            hex_rows,
            hex_jump,
            binary_pair,
            compare_dirs,
            take_pending_pair,
            pending_hint,
            clear_queue,
            path_kind,
            dir_open,
            dir_children,
            dir_cancel,
            peek,
            row_delete,
            row_copy,
            row_move,
            row_rename,
            row_mkdir,
            session_list,
            session_upsert,
            session_delete,
            session_pin,
            session_rename
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");
    app.run(|_, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            // A closed window no longer has an anchor; hide the pairing verb
            // so Explorer never offers a comparison that would immediately fail.
            set_compare_with_visible(false);
        }
    });
}
#[cfg(test)]
mod view_tests {
    use super::*;

    fn sample() -> Session {
        let left = TextFile::from_bytes(
            std::path::PathBuf::from("left.txt"),
            b"a\nb\nc\nd\ne\n".to_vec(),
        )
        .unwrap();
        let right = TextFile::from_bytes(
            std::path::PathBuf::from("right.txt"),
            b"a\nB\nc\nD\ne\nf\n".to_vec(),
        )
        .unwrap();
        let diff = diff_files(&left, &right, &DiffOptions::default());
        let mut hunk_rows = Vec::with_capacity(diff.hunks.len() + 1);
        let mut total_rows = 0usize;
        for hunk in &diff.hunks {
            hunk_rows.push(total_rows);
            total_rows += rows_of(hunk);
        }
        hunk_rows.push(total_rows);
        Session {
            left: Doc::Mapped(left),
            right: Doc::Mapped(right),
            hunks: diff.hunks,
            hunk_rows,
            total_rows,
        }
    }

    #[test]
    fn filtered_views_stay_inside_the_requested_kind() {
        let session = sample();
        let diff = filtered_rows(&session, false, 0, usize::MAX).unwrap();
        let same = filtered_rows(&session, true, 0, usize::MAX).unwrap();
        assert!(!diff.is_empty() && !same.is_empty());
        assert!(diff.iter().all(|row| row.tag != Tag::Equal));
        assert!(same.iter().all(|row| row.tag == Tag::Equal));
        assert_eq!(diff.len() + same.len(), session.total_rows);
    }

    #[test]
    fn a_window_in_the_middle_matches_the_full_slice() {
        let session = sample();
        let full = filtered_rows(&session, false, 0, usize::MAX).unwrap();
        let window = filtered_rows(&session, false, 1, 2).unwrap();
        let expected: Vec<_> = full[1..3]
            .iter()
            .map(|row| (row.tag, row.ln, row.rn, row.lt.clone(), row.rt.clone()))
            .collect();
        let got: Vec<_> = window
            .iter()
            .map(|row| (row.tag, row.ln, row.rn, row.lt.clone(), row.rt.clone()))
            .collect();
        assert_eq!(got, expected);
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    fn file(name: &str) -> String {
        format!("C:\\tmp\\{name}.txt")
    }

    fn dir(name: &str) -> String {
        format!("C:\\tmp\\{name}\\")
    }

    #[test]
    fn two_files_pair_up() {
        let mut queue = Vec::new();
        enqueue_path(&mut queue, file("a"));
        enqueue_path(&mut queue, file("b"));
        assert_eq!(queue.len(), 2);
    }

    #[test]
    fn a_folder_never_pairs_with_a_file() {
        let mut queue = Vec::new();
        enqueue_path(&mut queue, file("a"));
        enqueue_path(&mut queue, dir("docs"));
        assert_eq!(queue, vec![dir("docs")]);
    }

    #[test]
    fn a_file_replaces_a_waiting_folder() {
        let mut queue = Vec::new();
        enqueue_path(&mut queue, dir("docs"));
        enqueue_path(&mut queue, file("a"));
        assert_eq!(queue, vec![file("a")]);
    }

    #[test]
    fn a_third_pick_starts_a_new_pair() {
        let mut queue = Vec::new();
        enqueue_path(&mut queue, dir("a"));
        enqueue_path(&mut queue, dir("b"));
        enqueue_path(&mut queue, dir("c"));
        assert_eq!(queue, vec![dir("c")]);
    }

    #[test]
    fn an_archive_pairs_with_a_folder() {
        let mut queue = Vec::new();
        enqueue_path(&mut queue, dir("docs"));
        enqueue_path(&mut queue, r"C:\tmp\pack.zip".to_string());
        assert_eq!(queue.len(), 2);
        assert!(path_is_dir(r"C:\tmp\pack.zip"));
        assert_eq!(path_kind(r"C:\tmp\pack.zip".to_string()), "dir");
    }

    #[test]
    fn an_office_file_is_not_a_tree() {
        assert!(!path_is_dir(r"C:\tmp\report.docx"));
        assert_eq!(path_kind(r"C:\tmp\report.docx".to_string()), "missing");
    }

    #[test]
    fn the_left_verb_replaces_the_anchor() {
        let mut queue = Vec::new();
        enqueue_path(&mut queue, file("old"));
        apply_launch(&mut queue, "left\tC:\\tmp\\a.txt");
        assert_eq!(queue, vec![r"C:\tmp\a.txt".to_string()]);
    }

    #[test]
    fn the_with_verb_completes_the_pair() {
        let mut queue = Vec::new();
        apply_launch(&mut queue, "left\tC:\\tmp\\a");
        apply_launch(&mut queue, "with\tC:\\tmp\\b");
        assert_eq!(queue.len(), 2);
    }

    #[test]
    fn archive_virtual_paths_split_on_the_double_colon() {
        let parts = archive_path_parts(r"C:\tmp\pack.zip::src/main.rs").unwrap();
        assert_eq!(parts.0, r"C:\tmp\pack.zip");
        assert_eq!(parts.1, "src/main.rs");
        assert!(archive_path_parts(r"C:\tmp\plain.txt").is_none());
        assert!(archive_path_parts(r"C:\tmp\report.docx::word/document.xml").is_none());
    }

    fn zip_with(path: &std::path::Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, bytes) in entries {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn archive_member_is_materialized_with_its_own_extension() {
        let dir = tempfile::TempDir::new().unwrap();
        let archive = dir.path().join("pack.zip");
        zip_with(&archive, &[("docs/readme.md", b"hello\n")]);
        let virtual_path = format!("{}::docs/readme.md", archive.display());
        let app = AppState::default();

        let real = materialize(&virtual_path, &app).unwrap();
        assert_eq!(real.extension().and_then(|e| e.to_str()), Some("md"));
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "hello\n");

        // A second call reuses the cached extraction, not a new temp file.
        let again = materialize(&virtual_path, &app).unwrap();
        assert_eq!(real, again);
    }

    #[test]
    fn docx_inside_a_zip_reaches_the_word_reader() {
        use std::io::Write;
        // Inner docx as bytes.
        let mut docx = zip::ZipWriter::new(std::io::Cursor::new(Vec::<u8>::new()));
        docx.start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        docx.write_all(
            br#"<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#,
        )
        .unwrap();
        let docx_bytes = docx.finish().unwrap().into_inner();

        let dir = tempfile::TempDir::new().unwrap();
        let archive = dir.path().join("pack.zip");
        zip_with(&archive, &[("docs/report.docx", docx_bytes.as_slice())]);
        let virtual_path = format!("{}::docs/report.docx", archive.display());
        let app = AppState::default();

        let real = materialize(&virtual_path, &app).unwrap();
        assert_eq!(real.extension().and_then(|e| e.to_str()), Some("docx"));
        let lines = fc_core::docx_lines(&real).unwrap();
        assert_eq!(lines, vec!["Hello".to_string()]);
    }

    #[test]
    fn a_folder_file_can_be_copied_into_a_zip() {
        let dir = tempfile::TempDir::new().unwrap();
        let left = dir.path().join("left");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("a.txt"), b"from folder\n").unwrap();
        let archive = dir.path().join("pack.zip");
        zip_with(&archive, &[]);

        let app = AppState::default();
        let result = copy_into_archive(
            &app,
            &left.display().to_string(),
            &archive.display().to_string(),
            "a.txt",
            false,
        )
        .unwrap();

        assert_eq!(result.copied_files, 1);
        let mut reader = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut reader.by_name("a.txt").unwrap(), &mut text).unwrap();
        assert_eq!(text, "from folder\n");
    }

    #[test]
    fn a_folder_with_empty_subdirectories_keeps_them_in_a_zip() {
        let dir = tempfile::TempDir::new().unwrap();
        let left = dir.path().join("left");
        std::fs::create_dir_all(left.join("tree/empty/nested")).unwrap();
        std::fs::write(left.join("tree/file.txt"), b"body\n").unwrap();
        let archive = dir.path().join("pack.zip");
        zip_with(&archive, &[]);

        let app = AppState::default();
        let result = copy_into_archive(
            &app,
            &left.display().to_string(),
            &archive.display().to_string(),
            "tree",
            false,
        )
        .unwrap();

        assert_eq!(result.copied_files, 1);
        assert_eq!(result.created_dirs, 3);
        let mut reader = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
        let dirs: Vec<String> = (0..reader.len())
            .map(|index| {
                let entry = reader.by_index(index).unwrap();
                (entry.name().to_string(), entry.is_dir())
            })
            .filter(|(_, is_dir)| *is_dir)
            .map(|(name, _)| name.trim_end_matches('/').to_string())
            .collect();
        assert!(dirs.iter().any(|name| name == "tree"), "{dirs:?}");
        assert!(dirs.iter().any(|name| name == "tree/empty"));
        assert!(dirs.iter().any(|name| name == "tree/empty/nested"));

        // The reverse direction must materialize those empty folders too.
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        copy_out_of_archive(
            &archive.display().to_string(),
            &out.display().to_string(),
            "tree",
        )
        .unwrap();
        assert!(out.join("tree/empty/nested").is_dir());
        assert_eq!(
            std::fs::read_to_string(out.join("tree/file.txt")).unwrap(),
            "body\n"
        );
    }

    #[test]
    fn an_archive_rename_carries_files_and_empty_folders() {
        use std::io::Write;
        let dir = tempfile::TempDir::new().unwrap();
        let archive = dir.path().join("pack.zip");
        let file = std::fs::File::create(&archive).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file("tree/a.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"a\n").unwrap();
        writer
            .add_directory("tree/empty", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.finish().unwrap();

        let base = archive.display().to_string();
        let (files, dirs) = archive_rename_plan(&base, "tree", "tree2").unwrap();
        fc_core::archive::update_archive_entries_with_dirs(
            &archive,
            &files,
            &dirs,
            &["tree".to_string()],
            &mut |_| true,
        )
        .unwrap();

        let mut reader = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
        let names: Vec<String> = (0..reader.len())
            .map(|index| reader.by_index(index).unwrap().name().to_string())
            .collect();
        assert!(names.iter().any(|name| name == "tree2/a.txt"), "{names:?}");
        assert!(
            names.iter().any(|name| name.trim_end_matches('/') == "tree2/empty"),
            "{names:?}"
        );
        assert!(!names.iter().any(|name| name.starts_with("tree/")), "{names:?}");
    }

    #[test]
    fn a_new_archive_folder_is_added_below_its_parent() {
        let dir = tempfile::TempDir::new().unwrap();
        let archive = dir.path().join("pack.zip");
        zip_with(&archive, &[("tree/a.txt", b"a\n")]);
        let base = archive.display().to_string();
        let new_rel = child_rel("tree", "fresh").unwrap();
        assert!(!tree_exists(&base, &new_rel).unwrap());
        assert!(tree_is_dir(&base, "tree").unwrap());
        fc_core::archive::update_archive_entries_with_dirs(
            &archive,
            &[],
            std::slice::from_ref(&new_rel),
            &[],
            &mut |_| true,
        )
        .unwrap();
        assert!(tree_exists(&base, &new_rel).unwrap());
        assert!(tree_is_dir(&base, &new_rel).unwrap());
        assert!(child_rel("", "../escape").is_err());
    }

    #[test]
    fn flags_are_encoded_for_the_running_instance() {
        let raw: Vec<String> = ["--left", r"C:\tmp\a", "--with", r"C:\tmp\b"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            launch_lines(&raw),
            vec!["left\tC:\\tmp\\a".to_string(), "with\tC:\\tmp\\b".to_string()]
        );
    }
}
