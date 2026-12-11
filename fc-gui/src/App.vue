<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { listen } from "@tauri-apps/api/event";
import { isIgnored, parseIgnoreRules } from "./gitignore";
import { LANG_MENU, langFromPath, tokenize } from "./syntax";
import type { LangKey, Token } from "./syntax";

type Tag = "equal" | "insert" | "delete" | "replace";
type DirStatus = "same" | "left_only" | "right_only" | "different";
/** `docx` renders through the text view; `sheet`, `image` and `hex` have their own panes. */
type Mode = "file" | "dir" | "sheet" | "hex" | "image" | "merge";

interface FileInfo {
  path: string;
  size: number;
  lines: number;
  encoding: string;
  eol: string;
  lossy: boolean;
}

interface Stats {
  added: number;
  removed: number;
  changed: number;
  hunks: number;
}

interface HistoryState {
  canUndo: boolean;
  canRedo: boolean;
  undoLabel: string | null;
  redoLabel: string | null;
  path: string | null;
}

interface Summary {
  left: FileInfo;
  right: FileInfo;
  stats: Stats;
  total_rows: number;
  diff_rows: number;
  same_rows: number;
  first_diff_row: number | null;
  hunk_count: number;
  change_rows: number[];
  change_rows_diff: number[];
  change_rows_truncated: boolean;
}

interface Segment {
  text: string;
  changed: boolean;
}

interface Row {
  tag: Tag;
  ln: number | null;
  rn: number | null;
  lt: string;
  rt: string;
  lsl?: Segment[];
  rsl?: Segment[];
}

interface HexCell {
  byte: number | null;
  diff: boolean;
}

interface HexRow {
  index: number;
  offset: number;
  left: HexCell[];
  right: HexCell[];
}

interface HexSummary {
  left_size: number;
  right_size: number;
  identical: boolean;
  first_diff_offset: number | null;
  first_diff_row: number | null;
  diff_bytes: number;
  diff_rows: number;
  total_rows: number;
}

interface DirEntry {
  rel: string;
  name: string;
  depth: number;
  is_dir: boolean;
  status: DirStatus;
  left_size: number | null;
  right_size: number | null;
  left_mtime: number | null;
  right_mtime: number | null;
  children: number;
  collapsed: number;
  kind_mismatch: boolean;
  minor: boolean;
  provisional: boolean;
  /** Synthetic row: this many children of `rel` are still unloaded. */
  more?: number;
}

/** What one folder scan reports, independent of how many rows are loaded. */
interface DirOpen {
  id: number;
  left: string;
  right: string;
  left_total: number;
  right_total: number;
  truncated: boolean;
  elapsed_ms: number;
  /** Root rows only; the deep scan finishes later and fires `dir-ready`. */
  shallow: boolean;
}

interface DirReady {
  id: number;
  left_total: number;
  right_total: number;
  truncated: boolean;
}

interface DirPage {
  entries: DirEntry[];
  offset: number;
  total: number;
  deferred: number;
}

interface Preview {
  rel: string;
  binary: boolean;
  encoding: string;
  truncated: boolean;
  shown: number;
  text: string;
}

interface OpResult {
  copied_files: number;
  created_dirs: number;
  bytes: number;
  errors: string[];
}

interface CellDelta {
  addr: string;
  sheet: string;
  left: string | null;
  right: string | null;
  kind: "same" | "different" | "left_only" | "right_only";
}

interface SheetDiff {
  cells: CellDelta[];
  sheets: string[];
  same: number;
  different: number;
  left_only: number;
  right_only: number;
  merge_same: number;
  merge_different: number;
  truncated: boolean;
}

interface ImageInfo {
  path: string;
  format: string;
  format_label: string;
  width: number;
  height: number;
  bytes: number;
}

interface ImageSide {
  path: string;
  data_url: string;
  info: ImageInfo;
  identical: boolean;
  error: string | null;
}

interface ImagePair {
  left: ImageSide;
  right: ImageSide;
  identical: boolean;
  same_size: boolean;
}

interface PendingPair {
  left: string;
  right: string;
  dir_mode: boolean;
  /** `dir` / `xlsx` / `image` / `file` (decided in Rust from the extension). */
  mode: string;
}

interface FileStamp {
  size: number;
  mtime_ms: number;
}

interface LoadedText {
  path: string;
  text: string;
  lines: number;
  size: number;
  encoding: string;
  eol: string;
}

interface MergeBlock {
  kind: "clean" | "left" | "right" | "conflict";
  base: string[];
  left: string[];
  right: string[];
  conflict: number | null;
}

interface MergeResult {
  blocks: MergeBlock[];
  conflicts: number;
  left_changes: number;
  right_changes: number;
  base_lines: number;
  left_lines: number;
  right_lines: number;
}

type ViewKey =
  | "all"
  | "diff"
  | "diff_no_orphan"
  | "orphan"
  | "left_newer"
  | "right_newer"
  | "left_newer_orphan"
  | "right_newer_orphan"
  | "left_orphan"
  | "right_orphan"
  | "same"
  | "structure"
  | "minor";

const ROW_H = 20;
const DIR_ROW_H = 22;
const DIR_PAGE = 500;
const OVERSCAN = 8;
const TREE_ARCHIVE = /\.(zip|jar|war|apk|rar|7z)$/i;

/** `folder/pack.zip::src/main.rs` is a file that lives inside an archive. */
function isArchiveEntry(path: string): boolean {
  const at = path.indexOf("::");
  return at > 0 && TREE_ARCHIVE.test(path.slice(0, at));
}

/** Turn a folder row into either a real path or an archive-internal path. */
function entryPath(base: string, rel: string): string {
  return TREE_ARCHIVE.test(base) ? `${base}::${rel}` : joinPath(base, rel);
}

/** Parent of a directory path; archive members climb inside the archive first. */
function parentPath(path: string): string {
  const trimmed = path.trim();
  if (!trimmed) return "";
  const at = trimmed.lastIndexOf("::");
  if (at > 0) {
    const base = trimmed.slice(0, at);
    const inner = trimmed.slice(at + 2).replace(/\/+$/, "");
    const slash = inner.lastIndexOf("/");
    if (slash >= 0) return `${base}::${inner.slice(0, slash)}`;
    return base;
  }
  const value = trimmed.replace(/[\\/]+$/, "");
  // A UNC share root has no parent above it that is still a normal folder.
  if (/^(\\\\|\/\/)[^\\/]+[\\/][^\\/]+$/.test(value)) return "";
  const sep = Math.max(value.lastIndexOf("\\"), value.lastIndexOf("/"));
  if (sep < 0) return "";
  const parent = value.slice(0, sep);
  if (/^[A-Za-z]:$/.test(parent)) return `${parent}\\`;
  if (!parent && value.startsWith("/")) return "/";
  return parent;
}

function canGoUp(path: string): boolean {
  return !!path.trim() && !!parentPath(path) && parentPath(path) !== path;
}

async function goUp(side: "left" | "right") {
  const current = side === "left" ? leftPath.value : rightPath.value;
  const parent = parentPath(current);
  if (!parent || parent === current) return;
  if (side === "left") leftPath.value = parent;
  else rightPath.value = parent;
  await compare();
}

const mode = ref<Mode>("file");
/** Set as soon as the user picks a mode by hand; until then extensions decide. */
const modePinned = ref(false);
const leftPath = ref("");
const rightPath = ref("");
/** Which pane was clicked last; decides the direction shown for copy. */
const viewSide = ref<"left" | "right">("left");
const summary = ref<Summary | null>(null);
const history = ref<HistoryState>({
  canUndo: false,
  canRedo: false,
  undoLabel: null,
  redoLabel: null,
  path: null,
});
const rows = ref<Row[]>([]);
const error = ref("");
const busy = ref(false);
type ArchiveStep = { done: number; total: number; name: string };
const archiveWriting = ref(false);
const archiveCancelling = ref(false);
const archiveStep = ref<ArchiveStep>({ done: 0, total: 0, name: "" });
/* ------------------------------------------------- tabs, sessions, home (M11) */

interface SessionRecord {
  id: string;
  name?: string | null;
  left: string;
  right: string;
  base?: string | null;
  comparator: string;
  view: string;
  nameFilter: string;
  pinned: boolean;
  createdAt: number;
  updatedAt: number;
}

interface TabState {
  id: string;
  session: SessionRecord;
}

const tabs = ref<TabState[]>([]);
const activeId = ref<string>("home");
const sessions = ref<SessionRecord[]>([]);
const homeLeft = ref("");
const homeRight = ref("");

/**
 * Ordered file pairs backing each file tab opened by double-clicking a folder
 * row. Ctrl+N / Ctrl+P use it to continue into the neighbouring pair once the
 * current file has no more differences in that direction.
 */
interface PairNav {
  dirLeft: string;
  dirRight: string;
  rels: string[];
  index: number;
}
const pairNav = new Map<string, PairNav>();

function pairKey(left: string, right: string): string {
  return `${left}\u0000${right}`;
}

let tabSeq = 0;
let persistTimer: ReturnType<typeof setTimeout> | undefined;

const COMPARATOR_MENU: { key: string; label: string }[] = [
  { key: "auto", label: "自动（按扩展名）" },
  { key: "file", label: "文本 / Word" },
  { key: "dir", label: "目录" },
  { key: "sheet", label: "表格" },
  { key: "image", label: "图片" },
  { key: "hex", label: "十六进制" },
  { key: "merge", label: "三方合并" },
];

const comparatorChoice = computed(() => (modePinned.value ? mode.value : "auto"));

function comparatorLabel(key: string) {
  return COMPARATOR_MENU.find((item) => item.key === key)?.label ?? key;
}

function newSessionId() {
  tabSeq += 1;
  return `s${Date.now().toString(36)}${tabSeq}`;
}

/** The record a tab would store if the window closed right now. */
function currentRecord(id: string, pinned = false, name: string | null = null): SessionRecord {
  return {
    id,
    name,
    left: leftPath.value,
    right: rightPath.value,
    base: basePath.value || null,
    // "auto" means the extension decides; a comparator that was not inferred
    // from the name (a directory, a forced hex view) is recorded as chosen.
    comparator: modePinned.value ? mode.value : mode.value === "file" ? "auto" : mode.value,
    view: view.value,
    nameFilter: filterText.value,
    pinned,
    createdAt: 0,
    updatedAt: 0,
  };
}

function snapshot(tab: TabState) {
  tab.session = currentRecord(tab.id, tab.session.pinned, tab.session.name ?? null);
}

function applyRecord(record: SessionRecord) {
  leftPath.value = record.left;
  rightPath.value = record.right;
  basePath.value = record.base ?? "";
  filterText.value = record.nameFilter ?? "";
  modePinned.value = record.comparator !== "auto";
  if (modePinned.value) {
    switchMode(record.comparator as Mode);
    modePinned.value = true;
  } else {
    switchMode(inferMode(record.left, record.right));
    modePinned.value = false;
  }
  // Directories are always shown as the full structure; text tabs keep their
  // line-level view.
  const wanted = record.view as ViewKey;
  view.value =
    mode.value === "dir" ? "all" : wanted === "diff" || wanted === "same" ? wanted : "all";
}

function ensureTab(): TabState {
  const found = tabs.value.find((tab) => tab.id === activeId.value);
  if (found) return found;
  const session = currentRecord(newSessionId());
  const tab: TabState = { id: session.id, session };
  tabs.value.push(tab);
  activeId.value = tab.id;
  return tab;
}

async function loadSessions() {
  try {
    sessions.value = await invoke<SessionRecord[]>("session_list");
  } catch {
    sessions.value = [];
  }
}

async function persistSession() {
  if (activeId.value === "home") return;
  const tab = tabs.value.find((item) => item.id === activeId.value);
  if (!tab) return;
  const record = currentRecord(tab.id, tab.session.pinned, tab.session.name ?? null);
  tab.session = record;
  try {
    await invoke("session_upsert", { record });
    await loadSessions();
  } catch (err) {
    error.value = String(err);
  }
}

function queuePersist() {
  if (persistTimer) clearTimeout(persistTimer);
  persistTimer = setTimeout(() => void persistSession(), 600);
}

async function openRecord(record: SessionRecord) {
  const existing = tabs.value.find((tab) => tab.id === record.id);
  if (existing) {
    await activateTab(existing.id);
    return;
  }
  tabs.value.push({ id: record.id, session: { ...record } });
  await activateTab(record.id);
}

async function activateTab(id: string) {
  if (id === activeId.value) return;
  const current = tabs.value.find((tab) => tab.id === activeId.value);
  if (current) snapshot(current);
  activeId.value = id;
  const target = tabs.value.find((tab) => tab.id === id);
  if (!target) return;
  applyRecord(target.session);
  await compare();
}

function activateHome() {
  const current = tabs.value.find((tab) => tab.id === activeId.value);
  if (current) snapshot(current);
  activeId.value = "home";
  error.value = "";
  void loadSessions();
}

async function closeTab(id: string) {
  const index = tabs.value.findIndex((tab) => tab.id === id);
  if (index < 0) return;
  if (activeId.value === id) {
    snapshot(tabs.value[index]);
    await persistSession();
    const next = tabs.value[index + 1] ?? tabs.value[index - 1];
    tabs.value.splice(index, 1);
    if (next) await activateTab(next.id);
    else activeId.value = "home";
  } else {
    tabs.value.splice(index, 1);
  }
}

async function startHomeCompare() {
  if (!homeLeft.value.trim() || !homeRight.value.trim()) return;
  const id = newSessionId();
  const record: SessionRecord = {
    id,
    left: homeLeft.value.trim(),
    right: homeRight.value.trim(),
    base: null,
    comparator: "auto",
    view: "diff",
    nameFilter: "",
    pinned: false,
    createdAt: 0,
    updatedAt: 0,
  };
  tabs.value.push({ id, session: record });
  activeId.value = id;
  applyRecord(record);
  await compare();
}

async function pickHome(which: "left" | "right", kind: "file" | "dir") {
  try {
    const selected = await open({
      multiple: false,
      directory: kind === "dir",
      title: kind === "dir" ? "选择目录" : "选择文件",
    });
    if (typeof selected === "string") {
      if (which === "left") homeLeft.value = selected;
      else homeRight.value = selected;
    }
  } catch (err) {
    error.value = String(err);
  }
}

async function togglePin(record: SessionRecord) {
  try {
    await invoke("session_pin", { id: record.id, pinned: !record.pinned });
    await loadSessions();
  } catch (err) {
    error.value = String(err);
  }
}

async function forgetSession(record: SessionRecord) {
  try {
    await invoke("session_delete", { id: record.id });
    tabs.value = tabs.value.filter((tab) => tab.id !== record.id);
    if (activeId.value === record.id) activeId.value = "home";
    await loadSessions();
  } catch (err) {
    error.value = String(err);
  }
}

/* ------------------------------------------------- rename, starred list, date groups */

const renamingId = ref<string | null>(null);
const renameText = ref("");

function beginRename(record: SessionRecord) {
  renamingId.value = record.id;
  renameText.value = record.name ?? "";
  nextTick(() => {
    const input = document.getElementById(`sess-rename-${record.id}`) as HTMLInputElement | null;
    input?.focus();
    input?.select();
  });
}

function cancelRename() {
  renamingId.value = null;
  renameText.value = "";
}

function finishRenameInput(event: Event) {
  (event.target as HTMLInputElement | null)?.blur();
}

async function commitRename(record: SessionRecord) {
  if (renamingId.value !== record.id) return;
  const cleaned = renameText.value.trim();
  const before = (record.name ?? "").trim();
  cancelRename();
  if (cleaned === before) return;
  try {
    await invoke("session_rename", { id: record.id, name: cleaned || null });
    const tab = tabs.value.find((item) => item.id === record.id);
    if (tab) tab.session.name = cleaned || null;
    await loadSessions();
  } catch (err) {
    error.value = String(err);
  }
}

function sessionStamp(record: SessionRecord): number {
  return record.updatedAt || record.createdAt || 0;
}

function dayStart(d: Date): number {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

function dayLabel(stamp: number): string {
  if (!stamp) return "较早";
  const date = new Date(stamp);
  if (Number.isNaN(date.getTime())) return "较早";
  const today = dayStart(new Date());
  const thatDay = dayStart(date);
  const days = Math.round((today - thatDay) / 86_400_000);
  if (days === 0) return "今天";
  if (days === 1) return "昨天";
  const sameYear = date.getFullYear() === new Date().getFullYear();
  const mm = String(date.getMonth() + 1).padStart(2, "0");
  const dd = String(date.getDate()).padStart(2, "0");
  return sameYear ? `${mm} 月 ${dd} 日` : `${date.getFullYear()} 年 ${mm} 月 ${dd} 日`;
}

const starredSessions = computed(() =>
  sessions.value
    .filter((record) => record.pinned)
    .slice()
    .sort((a, b) => sessionStamp(b) - sessionStamp(a)),
);

interface SessionDayGroup {
  key: string;
  label: string;
  items: SessionRecord[];
}

/** Recent (non-starred) sessions, newest first, cut at local calendar days. */
const recentGroups = computed<SessionDayGroup[]>(() => {
  const groups: SessionDayGroup[] = [];
  const sorted = sessions.value
    .filter((record) => !record.pinned)
    .slice()
    .sort((a, b) => sessionStamp(b) - sessionStamp(a));
  for (const record of sorted) {
    const date = new Date(sessionStamp(record));
    const key = Number.isNaN(date.getTime())
      ? "older"
      : `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`;
    let group = groups[groups.length - 1];
    if (!group || group.key !== key) {
      group = { key, label: dayLabel(sessionStamp(record)), items: [] };
      groups.push(group);
    }
    group.items.push(record);
  }
  return groups;
});

const recentCount = computed(() => sessions.value.length - starredSessions.value.length);

function tabTitle(record: SessionRecord) {
  const custom = record.name?.trim();
  if (custom) return custom;
  const short = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;
  return `${short(record.left)} ↔ ${short(record.right)}`;
}

function tabIcon(record: SessionRecord) {
  const key =
    record.comparator === "auto"
      ? inferMode(record.left, record.right)
      : record.comparator;
  const icons: Record<string, string> = { file: "≡", dir: "▤", sheet: "▦", image: "◫", hex: "0x", merge: "③" };
  return icons[key] ?? "≡";
}

function handleComparator(event: Event) {
  const value = (event.target as HTMLSelectElement).value;
  if (value === "auto") {
    modePinned.value = false;
    void compare();
    return;
  }
  modePinned.value = true;
  switchMode(value as Mode);
  void compare();
}


/** Hex view: 16 bytes per row, read by offset, never mapped whole. */
const hexSummary = ref<HexSummary | null>(null);
const hexRows = ref<HexRow[]>([]);
const hexStart = ref(0);
/** Row the last jump landed on, so 上一处/下一处 step from it rather than the edge. */
const hexCursor = ref<number | null>(null);
const hexScrollEl = ref<HTMLElement | null>(null);
const hexScrollTop = ref(0);
const hexViewportH = ref(600);
let hexJumping = false;

const sheet = ref<SheetDiff | null>(null);
const sheetDiffOnly = ref(false);
const sheetEl = ref<HTMLElement | null>(null);
const sheetScrollTop = ref(0);
const sheetViewportH = ref(600);

const imagePair = ref<ImagePair | null>(null);
type ImageView = "side" | "overlay" | "diff";
const imageView = ref<ImageView>("side");
const imageOverlayOpacity = ref(60);
const diffCanvas = ref<HTMLCanvasElement | null>(null);

/** Three-way merge: base is the ancestor both sides started from. */
const basePath = ref("");
const mergeResult = ref<MergeResult | null>(null);
/** One choice per conflict block: 0 left, 1 right, 2 markers, 3 base. */
const mergeChoices = ref<number[]>([]);

/** Paths sent by Explorer clicks that still wait for a partner. */
const queueHint = ref<string[]>([]);

const scrollEl = ref<HTMLElement | null>(null);
const scrollTop = ref(0);
const viewportH = ref(600);
const windowStart = ref(0);

const dirInfo = ref<DirOpen | null>(null);
/** True while the full tree is still being indexed behind the visible root. */
const dirDeepening = ref(false);
/**
 * A `dir-ready` payload that arrived before `dir_open` returned (a small tree
 * finishes scanning in under a millisecond). It is applied as soon as the new
 * tab knows its own id, instead of being dropped by the id check.
 */
const dirReadyPending = ref<DirReady | null>(null);
/** Children per folder, key = rel ("" is the root). */
const dirChildren = ref<Record<string, DirEntry[]>>({});
/** How many rows that folder has in total, which drives "load more". */
const dirTotals = ref<Record<string, number>>({});
/** Folders the user opened. Everything else stays a single row. */
const dirExpanded = ref<Set<string>>(new Set());
const dirLoading = ref<Set<string>>(new Set());
/** Bumped on every new scan so late page replies cannot land in a newer tree. */
let dirToken = 0;
const dirScrollEl = ref<HTMLElement | null>(null);
const dirScrollTop = ref(0);
const dirViewportH = ref(600);

const view = ref<ViewKey>("all");
const langChoice = ref<LangKey>("auto");
const showLineNumbers = ref(true);
const fileCopyConfirm = ref<"l2r" | "r2l" | null>(null);
const renameBox = ref<{ side: "left" | "right"; rel: string; name: string } | null>(null);
const renameInput = ref<HTMLInputElement | null>(null);
const renameError = ref("");
const mkdirBox = ref<{ side: "left" | "right"; parent: string; name: string } | null>(null);
const mkdirInput = ref<HTMLInputElement | null>(null);
const mkdirError = ref("");
const filterText = ref("");
const selected = ref<string | null>(null);
/** The pane last clicked; a row can be selected on one side or the other. */
const focusedSide = ref<"left" | "right">("left");
/** Selection is per side: `left\0rel`, so a paired row can mean either object. */
const pickedKeys = ref<Set<string>>(new Set());
const pickAnchor = ref<{ rel: string; side: "left" | "right" } | null>(null);
/** Right-click menu for Compare to and rename, anchored at the pointer. */
const compareMenu = ref<{
  x: number;
  y: number;
  entry: DirEntry;
  side: "left" | "right";
} | null>(null);

function pickKey(side: "left" | "right", rel: string): string {
  return `${side}\u0000${rel}`;
}

function hasPick(entry: DirEntry, side: "left" | "right"): boolean {
  if (entry.more) return false;
  if (side === "left" && entry.status === "right_only") return false;
  if (side === "right" && entry.status === "left_only") return false;
  return pickedKeys.value.has(pickKey(side, entry.rel));
}
const light = ref(false);

const peekOn = ref(false);
const peekLeft = ref<Preview | null>(null);
const peekRight = ref<Preview | null>(null);
const peekError = ref("");
const peekBusy = ref(false);

// What an empty Peek slot says: a folder has no bytes worth showing, a one-sided
// file simply has no counterpart on the other side.
const emptyNote = computed(() => {
  if (peekError.value) return peekError.value;
  const entry = selectedEntry.value;
  if (!entry) return "未选中行";
  if (entry.is_dir) return "目录，无文件内容可预览";
  return "此侧无此文件";
});

const opNote = ref("");

const confirmBox = ref<{
  kind: "delete" | "move" | "copy";
  dir: "l2r" | "r2l";
  targets: { rel: string; sides: ("left" | "right")[] }[];
} | null>(null);
/** Deletions go to the OS recycle bin unless the box is cleared. */
const deleteToTrash = ref(true);

const deleteTouchesArchive = computed(() => {
  const box = confirmBox.value;
  if (!box || box.kind !== "delete") return false;
  return box.targets.some((target) =>
    target.sides.some((side) => TREE_ARCHIVE.test(side === "left" ? leftPath.value : rightPath.value)),
  );
});

const copyTouchesArchive = computed(() => {
  const box = confirmBox.value;
  if (!box || box.kind !== "copy") return false;
  return TREE_ARCHIVE.test(box.dir === "l2r" ? rightPath.value : leftPath.value);
});

const canCompare = computed(() => {
  if (mode.value === "merge") {
    return !!leftPath.value && !!rightPath.value && !!basePath.value;
  }
  return !!leftPath.value && !!rightPath.value;
});
const totalRows = computed(() => {
  const current = summary.value;
  if (!current) return 0;
  if (mode.value !== "file") return current.total_rows;
  if (view.value === "diff") return current.diff_rows;
  if (view.value === "same") return current.same_rows;
  return current.total_rows;
});
const spacerHeight = computed(() => `${totalRows.value * ROW_H}px`);

const activeLang = computed<LangKey>(() =>
  langChoice.value === "auto" ? langFromPath(leftPath.value || rightPath.value) : langChoice.value,
);

const emptyHint = computed(() => {
  if (!summary.value) return "选择两个文件后点击「比较」";
  if (view.value === "same") return "两侧没有相同的行";
  if (view.value === "diff") return "两侧内容一致，没有差异";
  return "文件是空的";
});

function tokens(text: string): Token[] {
  return tokenize(text, activeLang.value);
}

/** True when the visible row begins a new difference block. */
function isHunkStart(index: number): boolean {
  const row = rows.value[index];
  const prev = rows.value[index - 1];
  if (!row || row.tag === "equal") return false;
  if (!prev) return true;
  if (prev.tag === "equal") return true;
  if (row.ln !== null && prev.ln !== null && row.ln > prev.ln + 1) return true;
  if (row.rn !== null && prev.rn !== null && row.rn > prev.rn + 1) return true;
  return false;
}

/** Change starts, recomputed only when a new comparison lands. */
const changeStops = computed(() => {
  const current = summary.value;
  if (!current) return [] as number[];
  if (mode.value === "file") {
    if (view.value === "diff") return current.change_rows_diff;
    if (view.value === "same") return [] as number[];
  }
  return current.change_rows;
});

/** Percent offsets for the change marks in the overview strip. */
const changeMarks = computed(() => {
  if (!totalRows.value) return [] as number[];
  return changeStops.value.map((row) =>
    Math.min(99.6, Math.max(0, (row / totalRows.value) * 100)),
  );
});
const windowOffset = computed(() => `${windowStart.value * ROW_H}px`);
const hexSpacer = computed(() => `${(hexSummary.value?.total_rows ?? 0) * ROW_H}px`);
const hexWindowOffset = computed(() => `${hexStart.value * ROW_H}px`);

/** Directories that can be opened: they have something below them. */
const expandable = computed(() => {
  const set = new Set<string>();
  for (const rows of Object.values(dirChildren.value)) {
    for (const entry of rows) {
      if (entry.is_dir && (entry.children > 0 || entry.collapsed > 0)) set.add(entry.rel);
    }
  }
  return set;
});

const ignoreRules = computed(() => parseIgnoreRules(filterText.value));

function ignored(rel: string, isDir: boolean): boolean {
  return isIgnored(ignoreRules.value, rel, isDir);
}

function newerLeft(entry: DirEntry): boolean {
  return (
    !entry.is_dir &&
    entry.left_mtime !== null &&
    entry.right_mtime !== null &&
    entry.left_mtime > entry.right_mtime
  );
}

function newerRight(entry: DirEntry): boolean {
  return (
    !entry.is_dir &&
    entry.left_mtime !== null &&
    entry.right_mtime !== null &&
    entry.right_mtime > entry.left_mtime
  );
}

function matchesView(entry: DirEntry): boolean {
  switch (view.value) {
    case "all":
      return true;
    case "structure":
      return entry.is_dir;
    case "same":
      return entry.status === "same" && !entry.minor;
    case "minor":
      return entry.minor;
    case "diff":
      // "Only differences" means both sides exist but the content differs;
      // one-sided items have their own option in the dropdown.
      return entry.status === "different";
    case "diff_no_orphan":
      return entry.status === "different";
    case "orphan":
      return entry.status === "left_only" || entry.status === "right_only";
    case "left_newer":
      return newerLeft(entry);
    case "right_newer":
      return newerRight(entry);
    case "left_orphan":
      return entry.status === "left_only";
    case "right_orphan":
      return entry.status === "right_only";
    case "left_newer_orphan":
      return newerLeft(entry) || entry.status === "left_only";
    case "right_newer_orphan":
      return newerRight(entry) || entry.status === "right_only";
  }
}

/** A footer row that pulls the next page of one folder. */
function makeMoreRow(rel: string, remaining: number, depth: number): DirEntry {
  return {
    rel,
    name: `还有 ${remaining} 项，点这里继续加载`,
    depth,
    is_dir: false,
    status: "same",
    left_size: null,
    right_size: null,
    left_mtime: null,
    right_mtime: null,
    children: 0,
    collapsed: 0,
    kind_mismatch: false,
    minor: false,
    provisional: false,
    more: remaining,
  };
}

/** Depth-first view of what is loaded; collapsed folders stay a single row. */
const dirRawRows = computed<DirEntry[]>(() => {
  const out: DirEntry[] = [];
  const walk = (rel: string) => {
    const rows = dirChildren.value[rel] ?? [];
    const parentDepth = rel === "" ? 0 : (rows[0]?.depth ?? 1);
    for (const entry of rows) {
      out.push(entry);
      if (entry.is_dir && dirExpanded.value.has(entry.rel)) walk(entry.rel);
    }
    const total = dirTotals.value[rel] ?? 0;
    if (total > rows.length) out.push(makeMoreRow(rel, total - rows.length, parentDepth + 1));
  };
  walk("");
  return out;
});

/**
 * Rows to paint. A row survives when it matches the view and the name filter,
 * and every ancestor of a survivor stays as context so the tree keeps its shape.
 */
const keepFlags = computed<boolean[]>(() => {
  const list = dirRawRows.value;
  const keep = new Array<boolean>(list.length).fill(false);
  if (!list.length) return keep;
  const indexByRel = new Map<string, number>();
  for (let i = 0; i < list.length; i++) {
    if (!list[i].more) indexByRel.set(list[i].rel, i);
  }

  let hiddenBelow = Number.POSITIVE_INFINITY;
  for (let i = 0; i < list.length; i++) {
    const entry = list[i];
    // Leave any excluded subtree once we are back at its level or above.
    if (entry.depth < hiddenBelow) hiddenBelow = Number.POSITIVE_INFINITY;
    if (hiddenBelow !== Number.POSITIVE_INFINITY) continue;
    if (entry.more) {
      keep[i] = true;
      continue;
    }
    if (entry.is_dir && ignored(entry.rel, true)) {
      hiddenBelow = entry.depth;
      continue;
    }
    if (ignored(entry.rel, entry.is_dir)) continue;
    if (!matchesView(entry)) continue;
    keep[i] = true;
  }

  for (let i = 0; i < list.length; i++) {
    if (!keep[i] || list[i].more) continue;
    let rel = list[i].rel;
    let slash = rel.lastIndexOf("/");
    while (slash >= 0) {
      rel = rel.slice(0, slash);
      const index = indexByRel.get(rel);
      if (index !== undefined) keep[index] = true;
      slash = rel.lastIndexOf("/");
    }
  }
  return keep;
});

const dirVisible = computed(() => {
  const list = dirRawRows.value;
  const keep = keepFlags.value;
  return list.filter((_, index) => keep[index]);
});

const hiddenCount = computed(() => dirRawRows.value.length - dirVisible.value.length);

const dirSpacer = computed(() => `${dirVisible.value.length * DIR_ROW_H}px`);
const dirWindowStart = computed(() =>
  Math.max(0, Math.floor(dirScrollTop.value / DIR_ROW_H) - OVERSCAN),
);
const dirWindowOffset = computed(() => `${dirWindowStart.value * DIR_ROW_H}px`);
const dirWindow = computed(() => {
  const count = Math.ceil(dirViewportH.value / DIR_ROW_H) + OVERSCAN * 2;
  return dirVisible.value.slice(dirWindowStart.value, dirWindowStart.value + count);
});

const selectedEntry = computed(
  () => dirRawRows.value.find((entry) => entry.rel === selected.value) ?? null,
);

/** Selected objects, one per side actually picked. */
const selectionPicks = computed(() => {
  const picks: { rel: string; side: "left" | "right"; entry: DirEntry }[] = [];
  for (const entry of dirRawRows.value) {
    if (entry.more) continue;
    if (hasPick(entry, "left")) picks.push({ rel: entry.rel, side: "left", entry });
    if (hasPick(entry, "right")) picks.push({ rel: entry.rel, side: "right", entry });
  }
  return picks;
});

/**
 * Which operation the selection can mean: all selected objects live on one
 * side (`l2r` / `r2l`), or both panes are selected (`both`) and no direction
 * can be inferred.
 */
const selectionSide = computed<"none" | "l2r" | "r2l" | "both">(() => {
  const list = selectionPicks.value;
  if (!list.length) return "none";
  if (list.every((pick) => pick.side === "left")) return "l2r";
  if (list.every((pick) => pick.side === "right")) return "r2l";
  return "both";
});

const selectionCount = computed(() => selectionPicks.value.length);

function selectionRels(side: "left" | "right"): string[] {
  return selectionPicks.value.filter((pick) => pick.side === side).map((pick) => pick.rel);
}

function selectOnly(rel: string | null, side: "left" | "right" = "left") {
  selected.value = rel;
  focusedSide.value = side;
  pickAnchor.value = rel === null ? null : { rel, side };
  pickedKeys.value = rel === null ? new Set() : new Set([pickKey(side, rel)]);
}

/** The row picked with Space as the left side of a Compare to pair. */
const dirAnchor = ref<{ rel: string; isDir: boolean } | null>(null);

let ticking = false;

/** Drop the loaded tree and any in-flight page replies. */
function resetDirTree() {
  dirInfo.value = null;
  dirDeepening.value = false;
  dirChildren.value = {};
  dirTotals.value = {};
  dirExpanded.value = new Set();
  dirLoading.value = new Set();
  selected.value = null;
  pickedKeys.value = new Set();
  focusedSide.value = "left";
  pickAnchor.value = null;
  dirAnchor.value = null;
  dirReadyPending.value = null;
  dirToken += 1;
}

function markDirLoading(rel: string, on: boolean) {
  const next = new Set(dirLoading.value);
  if (on) next.add(rel);
  else next.delete(rel);
  dirLoading.value = next;
}

/** Ask the backend for the next page of one folder. */
async function loadDirChildren(rel: string, reset = false): Promise<void> {
  if (!dirInfo.value) return;
  const have = dirChildren.value[rel] ?? [];
  const offset = reset ? 0 : have.length;
  if (!reset && offset >= (dirTotals.value[rel] ?? 0)) return;
  const token = dirToken;
  markDirLoading(rel, true);
  try {
    const page = await invoke<DirPage>("dir_children", {
      rel,
      offset,
      limit: DIR_PAGE,
    });
    if (token !== dirToken) return;
    const rows = reset ? page.entries : [...have, ...page.entries];
    dirChildren.value = { ...dirChildren.value, [rel]: rows };
    dirTotals.value = { ...dirTotals.value, [rel]: page.total };
  } catch (err) {
    if (token === dirToken) error.value = String(err);
  } finally {
    if (token === dirToken) markDirLoading(rel, false);
  }
}

function switchMode(next: Mode) {
  if (mode.value === next) return;
  // Folder tabs always show the full structure; text tabs start on "all".
  if (mode.value !== "dir" && next === "dir") view.value = "all";
  if (mode.value === "dir" && next !== "dir") view.value = "all";
  modePinned.value = true;
  mode.value = next;
  error.value = "";
  summary.value = null;
  rows.value = [];
  resetDirTree();
  sheet.value = null;
  imagePair.value = null;
  mergeResult.value = null;
  hexSummary.value = null;
  hexRows.value = [];
  hexCursor.value = null;
}

const DOCX_EXT = /\.docx$/i;
const XLSX_EXT = /\.xlsx$/i;
const IMAGE_EXT = /\.(png|jpe?g|gif|bmp|webp|ico|tiff?)$/i;

/** The path inside an archive, used for extension-based view decisions. */
function logicalPath(path: string): string {
  const at = path.indexOf("::");
  return at > 0 ? path.slice(at + 2) : path;
}

/** Archive members can be written back only inside a zip container. */
function writableArchiveEntry(path: string): boolean {
  return (
    isArchiveEntry(path) &&
    /\.(zip|rar|7z)$/i.test(path.slice(0, path.indexOf("::")))
  );
}

/** Office and picture pairs get their own view without the user choosing. */
function inferMode(left: string, right: string): Mode {
  const l = logicalPath(left);
  const r = logicalPath(right);
  // A whole archive pairs with a folder/archive as a tree; its members are
  // ordinary files from here on, including Office and pictures.
  if (TREE_ARCHIVE.test(left) || TREE_ARCHIVE.test(right)) return "dir";
  if (XLSX_EXT.test(l) && XLSX_EXT.test(r)) return "sheet";
  if (IMAGE_EXT.test(l) && IMAGE_EXT.test(r)) return "image";
  return "file";
}

/** Word documents keep the text view but are compared paragraph by paragraph. */
const isDocxPair = computed(
  () =>
    DOCX_EXT.test(logicalPath(leftPath.value)) &&
    DOCX_EXT.test(logicalPath(rightPath.value)),
);

const canSheet = computed(
  () =>
    XLSX_EXT.test(logicalPath(leftPath.value)) &&
    XLSX_EXT.test(logicalPath(rightPath.value)),
);
const canImage = computed(
  () =>
    IMAGE_EXT.test(logicalPath(leftPath.value)) &&
    IMAGE_EXT.test(logicalPath(rightPath.value)),
);
const readOnlyPair = computed(
  () =>
    (isArchiveEntry(leftPath.value) && !writableArchiveEntry(leftPath.value)) ||
    (isArchiveEntry(rightPath.value) && !writableArchiveEntry(rightPath.value)),
);
const leftArchive = computed(
  () => isArchiveEntry(leftPath.value) && !writableArchiveEntry(leftPath.value),
);
const rightArchive = computed(
  () => isArchiveEntry(rightPath.value) && !writableArchiveEntry(rightPath.value),
);

/** Difference-only by default would hide the "same" context people scan for. */
const sheetVisible = computed(() => {
  const cells = sheet.value?.cells ?? [];
  return sheetDiffOnly.value ? cells.filter((cell) => cell.kind !== "same") : cells;
});
const sheetSpacer = computed(() => `${sheetVisible.value.length * DIR_ROW_H}px`);
const sheetWindowStart = computed(() =>
  Math.max(0, Math.floor(sheetScrollTop.value / DIR_ROW_H) - OVERSCAN),
);
const sheetWindowOffset = computed(() => `${sheetWindowStart.value * DIR_ROW_H}px`);
const sheetWindow = computed(() => {
  const count = Math.ceil(sheetViewportH.value / DIR_ROW_H) + OVERSCAN * 2;
  return sheetVisible.value.slice(sheetWindowStart.value, sheetWindowStart.value + count);
});

function onSheetScroll(event: Event) {
  sheetScrollTop.value = (event.target as HTMLElement).scrollTop;
}

/* ---------------------------------------------------------- three-way merge */

/** The merged file as text, honouring every conflict decision so far. */
const mergeText = computed(() => {
  const blocks = mergeResult.value?.blocks ?? [];
  const lines: string[] = [];
  let conflict = 0;
  for (const block of blocks) {
    if (block.kind === "conflict") {
      const choice = mergeChoices.value[conflict] ?? 2;
      conflict += 1;
      if (choice === 0) lines.push(...block.left);
      else if (choice === 1) lines.push(...block.right);
      else if (choice === 3) lines.push(...block.base);
      else {
        lines.push("<<<<<<< LEFT", ...block.left, "||||||| BASE", ...block.base, "=======", ...block.right, ">>>>>>> RIGHT");
      }
      continue;
    }
    if (block.kind === "left") lines.push(...block.left);
    else if (block.kind === "right") lines.push(...block.right);
    else lines.push(...block.base);
  }
  return lines.length ? `${lines.join("\n")}\n` : "";
});

const mergeOpenConflicts = computed(
  () => mergeChoices.value.filter((choice) => choice === 2).length,
);

function chooseConflict(index: number, choice: number) {
  mergeChoices.value[index] = choice;
}

async function saveMerge() {
  try {
    const target = await save({
      title: "保存合并结果",
      defaultPath: rightPath.value || leftPath.value,
      filters: [{ name: "文本", extensions: ["txt", "md", "rs", "json", "yml", "toml", "*"] }],
    });
    if (typeof target !== "string") return;
    await invoke("save_text", { path: target, text: mergeText.value });
    error.value = "";
  } catch (err) {
    error.value = String(err);
  }
}

/* -------------------------------------- editing and auto refresh (M7) */

const editing = ref(false);
const editLeft = ref("");
const editRight = ref("");
const editActive = ref<"left" | "right">("left");
const editDirty = ref({ left: false, right: false });
/** Size:mtime of each side when the current comparison was made. */
const stamps = ref({ left: "", right: "" });
const refreshNotice = ref("");

const fileName = (path: string) => path.split(/[\\/]/).pop() ?? path;

async function stampOf(path: string): Promise<string> {
  const stamp = await invoke<FileStamp | null>("file_stamp", { path });
  return stamp ? `${stamp.size}:${stamp.mtime_ms}` : "";
}

async function rememberStamps() {
  stamps.value = {
    left: await stampOf(leftPath.value),
    right: await stampOf(rightPath.value),
  };
}

async function toggleEdit() {
  if (editing.value) {
    editing.value = false;
    return;
  }
  if (!summary.value) return;
  error.value = "";
  try {
    const [left, right] = await Promise.all([
      invoke<LoadedText>("load_text", { path: leftPath.value }),
      invoke<LoadedText>("load_text", { path: rightPath.value }),
    ]);
    editLeft.value = left.text;
    editRight.value = right.text;
    editDirty.value = { left: false, right: false };
    editActive.value = "left";
    editing.value = true;
  } catch (err) {
    error.value = String(err);
  }
}

async function revertEdit(side: "left" | "right") {
  try {
    const loaded = await invoke<LoadedText>("load_text", {
      path: side === "left" ? leftPath.value : rightPath.value,
    });
    if (side === "left") editLeft.value = loaded.text;
    else editRight.value = loaded.text;
    editDirty.value[side] = false;
    error.value = "";
  } catch (err) {
    error.value = String(err);
  }
}

/** Write the active pane back to its original file, then compare again. */
async function saveEdit() {
  const side = editActive.value;
  const text = side === "left" ? editLeft.value : editRight.value;
  const target = side === "left" ? leftPath.value : rightPath.value;
  try {
    await invoke("save_text", { path: target, text });
    editing.value = false;
    editDirty.value = { left: false, right: false };
    refreshNotice.value = `已保存${side === "left" ? "左" : "右"}侧：${fileName(target)}`;
    error.value = "";
    await compare();
  } catch (err) {
    error.value = String(err);
  }
}

async function refreshHistory() {
  if (mode.value !== "file" || !leftPath.value || !rightPath.value) {
    history.value = {
      canUndo: false,
      canRedo: false,
      undoLabel: null,
      redoLabel: null,
      path: null,
    };
    return;
  }
  try {
    history.value = await invoke<HistoryState>("history_state", {
      left: leftPath.value,
      right: rightPath.value,
    });
  } catch {
    // History is a safety net, not a reason to keep the tab from opening.
  }
}

async function undoContent() {
  if (!history.value.canUndo || busy.value) return;
  try {
    history.value = await invoke<HistoryState>("history_undo", {
      left: leftPath.value,
      right: rightPath.value,
    });
    editing.value = false;
    editDirty.value = { left: false, right: false };
    await compare();
    refreshNotice.value = "已撤销上一次写入";
  } catch (err) {
    error.value = String(err);
  }
}

async function redoContent() {
  if (!history.value.canRedo || busy.value) return;
  try {
    history.value = await invoke<HistoryState>("history_redo", {
      left: leftPath.value,
      right: rightPath.value,
    });
    editing.value = false;
    editDirty.value = { left: false, right: false };
    await compare();
    refreshNotice.value = "已重做上一次写入";
  } catch (err) {
    error.value = String(err);
  }
}

function askFileCopy(dir: "l2r" | "r2l") {
  if (!summary.value || isDocxPair.value) return;
  if ((dir === "l2r" && rightArchive.value) || (dir === "r2l" && leftArchive.value)) {
    error.value = "该归档不支持写回，只支持 zip / rar / 7z";
    return;
  }
  fileCopyConfirm.value = dir;
}

/** Replace the target file with the source file's whole current content. */
async function runFileCopy() {
  const dir = fileCopyConfirm.value;
  if (!dir) return;
  const source = dir === "l2r" ? leftPath.value : rightPath.value;
  const target = dir === "l2r" ? rightPath.value : leftPath.value;
  try {
    await invoke<number>("file_copy", { from: source, to: target });
    fileCopyConfirm.value = null;
    editing.value = false;
    editDirty.value = { left: false, right: false };
    refreshNotice.value = `已把${dir === "l2r" ? "左" : "右"}侧内容复制到${dir === "l2r" ? "右" : "左"}侧`;
    error.value = "";
    await compare();
  } catch (err) {
    fileCopyConfirm.value = null;
    error.value = String(err);
  }
}

/** Write whichever pane is active to a brand-new file; the originals stay untouched. */
async function saveEditAs() {
  const side = editActive.value;
  const text = side === "left" ? editLeft.value : editRight.value;
  try {
    const target = await save({
      title: `保存为第三份（${side === "left" ? "左" : "右"}侧内容）`,
      defaultPath: `edited-${fileName(leftPath.value)}`,
      filters: [{ name: "文本", extensions: ["txt", "md", "rs", "json", "yml", "toml", "*"] }],
    });
    if (typeof target !== "string") return;
    await invoke("save_text", { path: target, text: text.endsWith("\n") ? text : `${text}\n` });
    editing.value = false;
    refreshNotice.value = `已把${side === "left" ? "左" : "右"}侧内容保存为 ${fileName(target)}`;
    error.value = "";
  } catch (err) {
    error.value = String(err);
  }
}

/** Cheap poll: if either file changed on disk, re-run the comparison. */
async function detectExternalChange() {
  if (editing.value || busy.value || !summary.value) return;
  if (mode.value !== "file" || !stamps.value.left) return;
  const left = await stampOf(leftPath.value);
  const right = await stampOf(rightPath.value);
  if (left === stamps.value.left && right === stamps.value.right) return;
  modePinned.value = true;
  refreshNotice.value = "文件已在外部改动，已自动重新比较";
  await compare();
}

async function cancelArchiveWrite() {
  archiveCancelling.value = true;
  try {
    await invoke("archive_cancel");
  } catch (err) {
    archiveCancelling.value = false;
    error.value = String(err);
  }
}

watch(refreshNotice, (value) => {
  if (!value) return;
  setTimeout(() => {
    if (refreshNotice.value === value) refreshNotice.value = "";
  }, 4000);
});

async function pick(side: "left" | "right" | "base", kind: "file" | "dir" | "archive") {
  try {
    const selectedPath = await open({
      multiple: false,
      directory: kind === "dir",
      title: kind === "dir" ? "选择目录" : kind === "archive" ? "选择归档" : "选择文件",
    });
    if (typeof selectedPath === "string") {
      if (side === "left") leftPath.value = selectedPath;
      else if (side === "base") basePath.value = selectedPath;
      else rightPath.value = selectedPath;
    }
  } catch (err) {
    error.value = String(err);
  }
}

function swap() {
  const temp = leftPath.value;
  leftPath.value = rightPath.value;
  rightPath.value = temp;
  summary.value = null;
  rows.value = [];
  resetDirTree();
  hexSummary.value = null;
  hexRows.value = [];
  hexCursor.value = null;
}

async function compare() {
  if (!canCompare.value) return;
  // A folder and a file are never a pair. Archives are the exception: they are
  // opened as trees even though the filesystem calls them files.
  if (!TREE_ARCHIVE.test(leftPath.value) && !TREE_ARCHIVE.test(rightPath.value)) {
    const [leftKind, rightKind] = await Promise.all([
      invoke<string>("path_kind", { path: leftPath.value }),
      invoke<string>("path_kind", { path: rightPath.value }),
    ]);
    if (leftKind !== rightKind) {
      error.value =
        leftKind === "dir" || rightKind === "dir"
          ? "文件和目录不能直接比较：两边都选目录，或两边都选文件。"
          : "这两个位置类型不同，换一个同类型的再试。";
      return;
    }
  }
  ensureTab();
  busy.value = true;
  error.value = "";
  try {
    // Extensions win unless the user pressed a mode button for this pair.
    if (!modePinned.value && mode.value !== "hex") {
      const inferred = inferMode(leftPath.value, rightPath.value);
      if (inferred !== mode.value && mode.value !== "dir") mode.value = inferred;
    }

    // A pair with non-text bytes (including legacy .doc/.xls) opens the hex
    // view instead of failing with "content looks binary".
    if (mode.value === "file" && !isDocxPair.value) {
      const binary = await invoke<boolean>("binary_pair", {
        left: leftPath.value,
        right: rightPath.value,
      });
      if (binary) mode.value = "hex";
    }

    if (mode.value === "hex") {
      await compareHex();
      return;
    }

    if (mode.value === "dir") {
      resetDirTree();
      const info = await invoke<DirOpen>("dir_open", {
        left: leftPath.value,
        right: rightPath.value,
      });
      dirInfo.value = info;
      dirDeepening.value = info.shallow;
      // A tiny tree can finish its deep scan before this reply even lands.
      const ready = dirReadyPending.value;
      dirReadyPending.value = null;
      if (info.shallow && ready?.id === info.id) {
        await applyDirReady(ready);
      } else {
        await loadDirChildren("", true);
      }
      await nextTick();
      if (dirScrollEl.value) {
        dirScrollEl.value.scrollTop = 0;
        dirScrollTop.value = 0;
        dirViewportH.value = dirScrollEl.value.clientHeight;
      }
      // Land on the first row that differs (a file, so Peek has something to
      // show), the way a person scans. Only the loaded page can be searched.
      const first =
        dirVisible.value.find((entry) => entry.status !== "same" && !entry.is_dir) ??
        dirVisible.value.find((entry) => entry.status !== "same") ??
        dirVisible.value[0] ??
        null;
      if (first && !first.more) {
        selectOnly(first.rel, first.status === "right_only" ? "right" : "left");
        scrollToRow(dirVisible.value.indexOf(first));
      }
      void loadPreview();
      return;
    }

    if (mode.value === "sheet") {
      sheet.value = await invoke<SheetDiff>("compare_xlsx", {
        left: leftPath.value,
        right: rightPath.value,
      });
      stamps.value = { left: "", right: "" };
      sheetScrollTop.value = 0;
      await nextTick();
      if (sheetEl.value) {
        sheetEl.value.scrollTop = 0;
        sheetViewportH.value = sheetEl.value.clientHeight;
      }
      return;
    }

    if (mode.value === "image") {
      imagePair.value = await invoke<ImagePair>("image_pair", {
        left: leftPath.value,
        right: rightPath.value,
      });
      stamps.value = { left: "", right: "" };
      imageView.value = "side";
      return;
    }

    if (mode.value === "merge") {
      mergeResult.value = await invoke<MergeResult>("compare_merge", {
        base: basePath.value,
        left: leftPath.value,
        right: rightPath.value,
      });
      mergeChoices.value = (mergeResult.value.blocks ?? [])
        .filter((block) => block.kind === "conflict")
        .map(() => 2); // keep the markers until somebody decides
      return;
    }

    const command = isDocxPair.value ? "compare_docx" : "compare_files";
    summary.value = await invoke<Summary>(command, {
      left: leftPath.value,
      right: rightPath.value,
    });
    rows.value = [];
    windowStart.value = 0;

    const target =
      view.value === "diff" || view.value === "same"
        ? 0
        : (summary.value.first_diff_row ?? 0);
    await nextTick();
    if (scrollEl.value) {
      scrollEl.value.scrollTop = Math.max(0, target * ROW_H - 60);
      scrollTop.value = scrollEl.value.scrollTop;
      viewportH.value = scrollEl.value.clientHeight;
    }
    await fetchWindow(true);
    await rememberStamps();
    await refreshHistory();
  } catch (err) {
    summary.value = null;
    rows.value = [];
    resetDirTree();
    const text = String(err);
    // A scan the user cancelled is not a failure worth a red banner.
    error.value = text.includes("已取消") ? "" : text;
  } finally {
    busy.value = false;
    if (!error.value) void persistSession();
  }
}

async function fetchWindow(force = false) {
  if (!summary.value || totalRows.value === 0) {
    rows.value = [];
    return;
  }
  const first = Math.max(0, Math.floor(scrollTop.value / ROW_H) - OVERSCAN);
  const count = Math.ceil(viewportH.value / ROW_H) + OVERSCAN * 2;

  if (!force && first === windowStart.value && rows.value.length > 0) return;

  windowStart.value = first;
  try {
    rows.value =
      mode.value === "file" && view.value !== "all"
        ? await invoke<Row[]>("get_view_rows", { start: first, count, view: view.value })
        : await invoke<Row[]>("get_rows", { start: first, count });
  } catch (err) {
    error.value = String(err);
  }
}

async function pickTextView(event: Event) {
  const next = (event.target as HTMLSelectElement).value as ViewKey;
  if (next === view.value) return;
  view.value = next;
  selected.value = null;
  scrollTop.value = 0;
  windowStart.value = 0;
  rows.value = [];
  await nextTick();
  if (scrollEl.value) scrollEl.value.scrollTop = 0;
  await fetchWindow(true);
}

function pickDirView(event: Event) {
  view.value = (event.target as HTMLSelectElement).value as ViewKey;
  selectOnly(null);
  dirScrollTop.value = 0;
  void nextTick(() => {
    if (dirScrollEl.value) dirScrollEl.value.scrollTop = 0;
    const first = dirVisible.value.find((entry) => !entry.more) ?? null;
    if (first) selectOnly(first.rel, first.status === "right_only" ? "right" : "left");
    void loadPreview();
  });
}

function onScroll(event: Event) {  const el = event.target as HTMLElement;
  scrollTop.value = el.scrollTop;
  if (ticking) return;
  ticking = true;
  requestAnimationFrame(async () => {
    ticking = false;
    await fetchWindow();
  });
}

function onDirScroll(event: Event) {
  dirScrollTop.value = (event.target as HTMLElement).scrollTop;
}

async function toggleDir(rel: string) {
  const next = new Set(dirExpanded.value);
  if (next.has(rel)) {
    next.delete(rel);
    dirExpanded.value = next;
    return;
  }
  next.add(rel);
  dirExpanded.value = next;
  // Opening a folder is the first moment its rows are needed; ask for them now.
  if (!dirChildren.value[rel]) await loadDirChildren(rel, true);
}

/** Open every ancestor of `rel` so a newly made or renamed nested row is
 * actually visible; a full re-compare starts with everything collapsed. */
async function expandFolderPath(rel: string) {
  if (!rel || mode.value !== "dir") return;
  const parts = rel.split("/");
  let path = "";
  for (const part of parts) {
    path = path ? `${path}/${part}` : part;
    if (!dirExpanded.value.has(path)) await toggleDir(path);
  }
}

/** Swap the shallow root for the real totals and reload the visible root. */
async function applyDirReady(payload: DirReady) {
  const info = dirInfo.value;
  if (!info || payload.id !== info.id) return;
  info.left_total = payload.left_total;
  info.right_total = payload.right_total;
  info.truncated = payload.truncated;
  dirDeepening.value = false;
  // Deeper pages were empty/unknown during the shallow phase, so start the
  // visible tree again from the root, keeping the tab and its paths as-is.
  dirChildren.value = {};
  dirTotals.value = {};
  dirExpanded.value = new Set();
  dirLoading.value = new Set();
  selected.value = null;
  dirReadyPending.value = null;
  dirToken += 1;
  await loadDirChildren("", true);
}

function cancelDirScan() {
  // Flipping the flag is enough: the scan thread checks it every 1024 entries.
  void invoke("dir_cancel");
  dirDeepening.value = false;
  busy.value = false;
  error.value = "";
}

/** Clicking the strip jumps to roughly that part of the file. */
function onOverviewClick(event: MouseEvent) {  const el = scrollEl.value;
  const bar = event.currentTarget as HTMLElement | null;
  if (!el || !bar) return;
  const rect = bar.getBoundingClientRect();
  const ratio = Math.min(1, Math.max(0, (event.clientX - rect.left) / rect.width));
  el.scrollTop = Math.max(0, ratio * (totalRows.value - 1) * ROW_H - 60);
}

/** F7 / F8: step to the previous / next change and wrap at the ends. */
/**
 * Step to the next / previous change. When the current file has no change left
 * in that direction, continue with the neighbouring file pair from the folder
 * comparison that opened this tab.
 */
async function jumpChange(forward: boolean, allowSibling = true): Promise<boolean> {
  const rows = changeStops.value;
  const el = scrollEl.value;
  if (!el) return false;
  if (!rows.length) {
    return allowSibling ? jumpSibling(forward) : false;
  }
  const top = el.scrollTop / ROW_H + 0.5;
  let target: number | undefined;
  if (forward) {
    target = rows.find((row) => row > top + 1);
  } else {
    for (let i = rows.length - 1; i >= 0; i -= 1) {
      if (rows[i] < top - 1) {
        target = rows[i];
        break;
      }
    }
  }
  if (target === undefined) {
    if (allowSibling && (await jumpSibling(forward))) return true;
    target = forward ? rows[0] : rows[rows.length - 1];
  }
  el.scrollTop = Math.max(0, target * ROW_H - 60);
  return true;
}

/** Open the next / previous paired file recorded by the originating folder tab. */
async function jumpSibling(forward: boolean): Promise<boolean> {
  const key = pairKey(leftPath.value, rightPath.value);
  const nav = pairNav.get(key);
  if (!nav) return false;
  const index = nav.index + (forward ? 1 : -1);
  if (index < 0 || index >= nav.rels.length) return false;
  const rel = nav.rels[index];
  const [left, right] = navPairPath(nav, rel);
  pairNav.set(pairKey(left, right), { ...nav, index });
  // Continue in this tab: Ctrl+N across a folder should feel like one
  // continuous walk, not a pile of new tabs.
  leftPath.value = left;
  rightPath.value = right;
  view.value = "all";
  editing.value = false;
  rows.value = [];
  windowStart.value = 0;
  await compare();
  if (!forward) await jumpChange(false, false);
  return true;
}

async function jumpToFirst() {  const current = summary.value;
  if (!current || current.first_diff_row === null) return;
  if (!scrollEl.value) return;
  scrollEl.value.scrollTop = Math.max(0, current.first_diff_row * ROW_H - 60);
  scrollTop.value = scrollEl.value.scrollTop;
  await fetchWindow(true);
}

/* ------------------------------------------------------------- hex view */

function hex2(byte: number | null): string {
  return byte === null ? "  " : byte.toString(16).padStart(2, "0");
}

function hexAscii(byte: number | null): string {
  if (byte === null) return " ";
  return byte >= 0x20 && byte <= 0x7e ? String.fromCharCode(byte) : ".";
}

function hexOffset(offset: number): string {
  return offset.toString(16).padStart(8, "0");
}

async function compareHex() {
  summary.value = null;
  rows.value = [];
  hexSummary.value = null;
  hexRows.value = [];
  hexCursor.value = null;

  const next = await invoke<HexSummary>("compare_hex", {
    left: leftPath.value,
    right: rightPath.value,
  });
  hexSummary.value = next;
  stamps.value = { left: "", right: "" };

  await nextTick();
  if (hexScrollEl.value) {
    hexScrollEl.value.scrollTop = 0;
    hexScrollTop.value = 0;
    hexViewportH.value = hexScrollEl.value.clientHeight;
  }
  if (next.first_diff_row !== null) await hexGoTo(next.first_diff_row);
  else await fetchHexWindow(true);
}

async function fetchHexWindow(force = false) {
  const current = hexSummary.value;
  if (!current || current.total_rows === 0) {
    hexRows.value = [];
    return;
  }
  const first = Math.max(0, Math.floor(hexScrollTop.value / ROW_H) - OVERSCAN);
  const count = Math.ceil(hexViewportH.value / ROW_H) + OVERSCAN * 2;
  if (!force && first === hexStart.value && hexRows.value.length > 0) return;

  hexStart.value = first;
  try {
    hexRows.value = await invoke<HexRow[]>("hex_rows", {
      left: leftPath.value,
      right: rightPath.value,
      start: first,
      count,
    });
  } catch (err) {
    error.value = String(err);
  }
}

function onHexScroll(event: Event) {
  const el = event.target as HTMLElement;
  hexScrollTop.value = el.scrollTop;
  // A manual scroll drops the jump anchor; our own jumps keep it.
  if (!hexJumping) hexCursor.value = null;
  if (ticking) return;
  ticking = true;
  requestAnimationFrame(async () => {
    ticking = false;
    await fetchHexWindow();
  });
}

async function hexGoTo(row: number) {
  if (!hexScrollEl.value) return;
  hexCursor.value = row;
  hexJumping = true;
  hexScrollEl.value.scrollTop = Math.max(
    0,
    row * ROW_H - Math.floor(hexViewportH.value / 3),
  );
  hexScrollTop.value = hexScrollEl.value.scrollTop;
  await fetchHexWindow(true);
  requestAnimationFrame(() => {
    hexJumping = false;
  });
}

async function jumpHex(forward: boolean) {
  const current = hexSummary.value;
  if (!current || !hexScrollEl.value) return;
  const from = hexCursor.value ?? Math.floor(hexScrollTop.value / ROW_H);
  try {
    const row = await invoke<number | null>("hex_jump", {
      left: leftPath.value,
      right: rightPath.value,
      from,
      forward,
    });
    if (row !== null) await hexGoTo(row);
  } catch (err) {
    error.value = String(err);
  }
}

async function jumpHexFirst() {
  const row = hexSummary.value?.first_diff_row;
  if (row === null || row === undefined) return;
  await hexGoTo(row);
}

/** Expand every loaded folder, pulling one page per folder, up to a budget. */
async function expandAll() {
  let budget = 400;
  const expanded = new Set(dirExpanded.value);
  const visit = async (rel: string) => {
    const rows = dirChildren.value[rel] ?? [];
    for (const entry of rows) {
      if (!entry.is_dir || !expandable.value.has(entry.rel)) continue;
      if (budget <= 0) return;
      expanded.add(entry.rel);
      dirExpanded.value = new Set(expanded);
      if (!dirChildren.value[entry.rel]) {
        budget -= 1;
        await loadDirChildren(entry.rel, true);
      }
      await visit(entry.rel);
    }
  };
  await visit("");
}

function collapseAll() {
  dirExpanded.value = new Set();
}

function scrollToRow(index: number) {
  if (!dirScrollEl.value) return;
  const top = index * DIR_ROW_H;
  const bottom = top + DIR_ROW_H;
  const viewTop = dirScrollEl.value.scrollTop;
  const viewBottom = viewTop + dirScrollEl.value.clientHeight;
  if (top < viewTop) dirScrollEl.value.scrollTop = top;
  else if (bottom > viewBottom) dirScrollEl.value.scrollTop = bottom - dirScrollEl.value.clientHeight;
  dirScrollTop.value = dirScrollEl.value.scrollTop;
}

function moveSelection(delta: number) {
  const list = dirVisible.value;
  if (!list.length) return;
  const current = list.findIndex((entry) => entry.rel === selected.value);
  const next = Math.min(list.length - 1, Math.max(0, current < 0 ? 0 : current + delta));
  const target = list[next];
  const side =
    focusedSide.value === "right" && target.status !== "left_only"
      ? "right"
      : target.status !== "right_only"
        ? "left"
        : "right";
  selectOnly(target.rel, side);
  scrollToRow(next);
}

function cycleTab(step: number) {
  const order = ["home", ...tabs.value.map((tab) => tab.id)];
  const index = order.indexOf(activeId.value);
  if (index < 0) return;
  const next = order[(index + step + order.length) % order.length];
  if (next === "home") activateHome();
  else void activateTab(next);
}

function onKey(event: KeyboardEvent) {
  // A name dialog owns the keyboard while it is open: Enter confirms, Esc
  // cancels, and arrows must move the caret instead of the folder selection.
  if (renameBox.value || mkdirBox.value) {
    if (event.key === "Escape") {
      event.preventDefault();
      renameBox.value = null;
      mkdirBox.value = null;
    }
    return;
  }
  // Tab switching works from anywhere, the way Ctrl+Tab does in a browser.
  if (event.ctrlKey && event.key === "Tab") {
    event.preventDefault();
    cycleTab(event.shiftKey ? -1 : 1);
    return;
  }
  if (event.ctrlKey && event.key.toLowerCase() === "t") {
    event.preventDefault();
    activateHome();
    return;
  }
  if (compareMenu.value) {
    if (event.key === "Escape") {
      event.preventDefault();
      closeCompareMenu();
    }
    return;
  }
  if (mode.value === "file" && summary.value && !editing.value) {
    if (event.ctrlKey && event.key.toLowerCase() === "z") {
      event.preventDefault();
      if (event.shiftKey) void redoContent();
      else void undoContent();
      return;
    }
    if (event.ctrlKey && !event.shiftKey && event.key.toLowerCase() === "n") {
      event.preventDefault();
      void jumpChange(true);
      return;
    }
    if (event.ctrlKey && !event.shiftKey && event.key.toLowerCase() === "p") {
      event.preventDefault();
      void jumpChange(false);
      return;
    }
    if (event.key === "F8" || event.key === "F7") {
      event.preventDefault();
      void jumpChange(event.key === "F8");
      return;
    }
  }
  if (mode.value !== "dir") return;
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    moveSelection(event.key === "ArrowDown" ? 1 : -1);
  } else if (event.key === "Delete") {
    if (!selectionCount.value || confirmBox.value) return;
    event.preventDefault();
    askDelete();
  } else if (event.key === "F2") {
    event.preventDefault();
    renameSelection();
  } else if (event.ctrlKey && event.shiftKey && event.key.toLowerCase() === "n") {
    event.preventDefault();
    newFolderAtFocus();
  } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "a") {
    event.preventDefault();
    const side = focusedSide.value;
    const list = dirVisible.value.filter(
      (entry) =>
        !entry.more &&
        (side === "left" ? entry.status !== "right_only" : entry.status !== "left_only"),
    );
    pickedKeys.value = new Set(list.map((entry) => pickKey(side, entry.rel)));
    pickAnchor.value = list[0] ? { rel: list[0].rel, side } : null;
    if (!selected.value || !pickedKeys.value.has(pickKey(side, selected.value))) {
      selected.value = list[0]?.rel ?? null;
    }
  } else if (event.key === "Enter") {
    const entry = selectedEntry.value;
    if (!entry) return;
    if (entry.is_dir) {
      if (expandable.value.has(entry.rel)) void toggleDir(entry.rel);
    } else {
      // Keyboard equivalent of the double-click: open the pair in a new tab.
      void openPair(entry);
    }
  } else if (event.key === " ") {
    event.preventDefault();
    markForCompare();
  } else if (event.key === "Escape") {
    dirAnchor.value = null;
    opNote.value = "";
    if (selectionCount.value > 1) selectOnly(selected.value, focusedSide.value);
  }
}

function joinPath(base: string, rel: string): string {
  const sep = base.includes("\\") ? "\\" : "/";
  return `${base.replace(/[\\/]+$/, "")}${sep}${rel.split("/").join(sep)}`;
}

async function openPair(entry: DirEntry) {
  if (entry.is_dir) return;
  if (entry.status === "left_only" || entry.status === "right_only") {
    error.value = "只有两侧都存在的文件才能做内容比较";
    return;
  }
  const left = entryPath(leftPath.value, entry.rel);
  const right = entryPath(rightPath.value, entry.rel);
  rememberPairNav(left, right, entry.rel);
  await openPairPaths(left, right, false);
}

/** Remember the ordered file list of the folder tab a file pair came from. */
function rememberPairNav(left: string, right: string, rel: string) {
  const rels = dirRawRows.value
    .filter(
      (row) =>
        !row.is_dir &&
        !row.more &&
        row.status !== "left_only" &&
        row.status !== "right_only",
    )
    .map((row) => row.rel);
  const index = rels.indexOf(rel);
  if (index < 0) return;
  pairNav.set(pairKey(left, right), {
    dirLeft: leftPath.value,
    dirRight: rightPath.value,
    rels,
    index,
  });
}

/** Rebuild a sibling file path from the folder / archive pair it came from. */
function navPairPath(nav: PairNav, rel: string): [string, string] {
  return [entryPath(nav.dirLeft, rel), entryPath(nav.dirRight, rel)];
}

/**
 * Space or the context menu marks a row as the left side; a second Space or
 * "Compare with the left" on a row of the same kind completes the pair in a new
 * tab. This is the in-window version of Explorer's Compare to, without leaving
 * the folder tab.
 */
function markForCompare(target?: DirEntry) {
  const entry = target ?? selectedEntry.value;
  if (!entry || entry.more) return;
  if (entry.status === "left_only" || entry.status === "right_only") {
    error.value = "只有两侧都存在的项才能作为比较对象";
    return;
  }
  const anchor = dirAnchor.value;
  if (!anchor) {
    setCompareLeft(entry);
    return;
  }
  if (anchor.rel === entry.rel) {
    dirAnchor.value = null;
    opNote.value = "";
    return;
  }
  compareToLeft(entry);
}

function openCompareMenu(entry: DirEntry, event: MouseEvent) {
  if (entry.more) return;
  const sideEl = (event.target as HTMLElement).closest("[data-side]") as HTMLElement | null;
  const clicked = sideEl?.dataset.side;
  let side: "left" | "right" = focusedSide.value;
  if (clicked === "left" || clicked === "right") {
    side = clicked;
  }
  // An empty half of a one-sided row has nothing to rename: use the half that
  // actually holds the object.
  if (entry.status === "left_only") {
    side = "left";
  } else if (entry.status === "right_only") {
    side = "right";
  }
  compareMenu.value = {
    x: Math.max(8, Math.min(event.clientX, window.innerWidth - 280)),
    y: Math.max(8, Math.min(event.clientY, window.innerHeight - 260)),
    entry,
    side,
  };
}

function closeCompareMenu() {
  compareMenu.value = null;
}

/** Make one row the fixed left side, replacing any earlier anchor. */
function setCompareLeft(entry: DirEntry) {
  if (entry.more) return;
  if (entry.status === "left_only" || entry.status === "right_only") {
    error.value = "只有两侧都存在的项才能作为比较对象";
    closeCompareMenu();
    return;
  }
  dirAnchor.value = { rel: entry.rel, isDir: entry.is_dir };
  error.value = "";
  opNote.value = `已把 ${entry.rel} 设为左侧：右键另一项选「与左侧比较」，或按空格`;
  closeCompareMenu();
}

/** Drop the Compare to anchor without opening a pair. */
function clearCompareLeft() {
  dirAnchor.value = null;
  opNote.value = "";
  closeCompareMenu();
}

/** Open a new tab comparing the anchored left row with this right row. */
function compareToLeft(entry: DirEntry) {
  if (entry.more) return;
  if (entry.status === "left_only" || entry.status === "right_only") {
    error.value = "只有两侧都存在的项才能作为比较对象";
    closeCompareMenu();
    return;
  }
  const anchor = dirAnchor.value;
  if (!anchor) {
    error.value = "还没有左侧项：先右键一项选「设为比较左侧」";
    closeCompareMenu();
    return;
  }
  if (anchor.rel === entry.rel) {
    dirAnchor.value = null;
    opNote.value = "";
    closeCompareMenu();
    return;
  }
  if (anchor.isDir !== entry.is_dir) {
    error.value = "目录和文件不能配成一对";
    closeCompareMenu();
    return;
  }
  const left = entryPath(leftPath.value, anchor.rel);
  const right = entryPath(rightPath.value, entry.rel);
  dirAnchor.value = null;
  opNote.value = "";
  closeCompareMenu();
  void openPairPaths(left, right, anchor.isDir);
}

/** Open a comparison in its own tab, keeping the current tab untouched. */
async function openPairPaths(left: string, right: string, dirMode: boolean) {
  // Already open in another tab: bring that one forward instead of stacking
  // duplicates on every double-click.
  const existing = tabs.value.find(
    (tab) => tab.session.left === left && tab.session.right === right,
  );
  if (existing) {
    await activateTab(existing.id);
    return;
  }
  // Keep the folder tab (paths, view, filter) as it is; the pair opens in its
  // own tab the way "Open in New View" does in BC.
  const current = tabs.value.find((tab) => tab.id === activeId.value);
  if (current) snapshot(current);
  const id = newSessionId();
  const record: SessionRecord = {
    id,
    left,
    right,
    base: null,
    comparator: dirMode ? "dir" : "auto",
    view: "all",
    nameFilter: "",
    pinned: false,
    createdAt: 0,
    updatedAt: 0,
  };
  tabs.value.push({ id, session: record });
  activeId.value = id;
  applyRecord(record);
  await compare();
}

function onRowClick(entry: DirEntry, event: MouseEvent) {
  if (entry.more) {
    event.preventDefault();
    void loadDirChildren(entry.rel);
  }
}

/** A click lands on one pane, and that pane is what the operation acts on. */
function onSideClick(entry: DirEntry, side: "left" | "right", event: MouseEvent) {
  if (entry.more) return;
  if (side === "left" && entry.status === "right_only") return;
  if (side === "right" && entry.status === "left_only") return;

  if (event.shiftKey && pickAnchor.value) {
    const list = dirVisible.value.filter(
      (row) =>
        !row.more &&
        (side === "left" ? row.status !== "right_only" : row.status !== "left_only"),
    );
    const from = list.findIndex((row) => row.rel === pickAnchor.value?.rel);
    const to = list.findIndex((row) => row.rel === entry.rel);
    if (from >= 0 && to >= 0) {
      const [start, end] = from <= to ? [from, to] : [to, from];
      const next = event.ctrlKey || event.metaKey ? new Set(pickedKeys.value) : new Set<string>();
      for (let i = start; i <= end; i++) next.add(pickKey(side, list[i].rel));
      pickedKeys.value = next;
      selected.value = entry.rel;
      focusedSide.value = side;
      return;
    }
  }

  if (event.ctrlKey || event.metaKey) {
    const key = pickKey(side, entry.rel);
    const next = new Set(pickedKeys.value);
    if (next.has(key)) {
      next.delete(key);
      if (selected.value === entry.rel && !next.size) selected.value = null;
    } else {
      next.add(key);
      selected.value = entry.rel;
      focusedSide.value = side;
      pickAnchor.value = { rel: entry.rel, side };
    }
    pickedKeys.value = next;
    return;
  }

  selectOnly(entry.rel, side);
}

function onRowDouble(entry: DirEntry) {
  if (entry.is_dir) {
    if (expandable.value.has(entry.rel)) void toggleDir(entry.rel);
    return;
  }
  void openPair(entry);
}

function toggleTheme() {
  light.value = !light.value;
}

// ---------------------------------------------------------------- peek

let peekToken = 0;

const bothPlainDirs = computed(
  () => !TREE_ARCHIVE.test(leftPath.value) && !TREE_ARCHIVE.test(rightPath.value),
);

function sideHas(entry: DirEntry, side: "left" | "right"): boolean {
  return side === "left" ? entry.status !== "right_only" : entry.status !== "left_only";
}

async function loadPreview() {
  const token = ++peekToken;
  const entry = selectedEntry.value;
  if (!peekOn.value || !entry || entry.is_dir) {
    peekLeft.value = null;
    peekRight.value = null;
    return;
  }

  peekBusy.value = true;
  peekError.value = "";
  try {
    const wantLeft = sideHas(entry, "left");
    const wantRight = sideHas(entry, "right");
    if (!wantLeft) peekLeft.value = null;
    if (!wantRight) peekRight.value = null;

    const leftJob = wantLeft
      ? invoke<Preview>("peek", { base: leftPath.value, rel: entry.rel })
      : Promise.resolve(null);
    const rightJob = wantRight
      ? invoke<Preview>("peek", { base: rightPath.value, rel: entry.rel })
      : Promise.resolve(null);
    const [leftResult, rightResult] = await Promise.all([leftJob, rightJob]);
    if (token !== peekToken) return;
    if (leftResult) peekLeft.value = leftResult;
    if (rightResult) peekRight.value = rightResult;
  } catch (err) {
    if (token === peekToken) peekError.value = String(err);
  } finally {
    if (token === peekToken) peekBusy.value = false;
  }
}

function togglePeek() {
  peekOn.value = !peekOn.value;
  void loadPreview();
}

let peekTimer: number | undefined;
watch([selected, peekOn, dirInfo, dirRawRows], () => {
  window.clearTimeout(peekTimer);
  peekTimer = window.setTimeout(() => void loadPreview(), 120);
});

// ---------------------------------------------------------------- sync / row ops

function reportOp(label: string, result: OpResult) {
  const skipped = result.errors.length ? `，${result.errors.length} 处失败` : "";
  opNote.value = `${label}：${result.copied_files} 个文件 / ${result.created_dirs} 个目录，${fmtSize(
    result.bytes,
  )}${skipped}`;
  if (result.errors.length) error.value = result.errors.join("；");
}

async function afterMutation(keepRel: string | null, expandParent = false) {
  await compare();
  if (keepRel && expandParent) await expandFolderPath(parentOfRel(keepRel));
  if (keepRel && dirRawRows.value.some((entry) => entry.rel === keepRel)) {
    const kept = dirRawRows.value.find((entry) => entry.rel === keepRel);
    const side =
      kept?.status === "right_only" || focusedSide.value === "right" ? "right" : "left";
    selectOnly(keepRel, side);
  }
  await loadPreview();
}

function askDelete() {
  const picks = selectionPicks.value;
  if (!picks.length || confirmBox.value) return;
  const grouped = new Map<string, ("left" | "right")[]>();
  for (const pick of picks) {
    const sides = grouped.get(pick.rel) ?? [];
    if (!sides.includes(pick.side)) sides.push(pick.side);
    grouped.set(pick.rel, sides);
  }
  confirmBox.value = {
    kind: "delete",
    dir: "l2r",
    targets: [...grouped].map(([rel, sides]) => ({ rel, sides })),
  };
  deleteToTrash.value = true;
}

function relUnder(rel: string, root: string): boolean {
  return rel === root || rel.startsWith(`${root}/`);
}

function dropDirRowSide(entry: DirEntry, side: "left" | "right"): boolean {
  const hadLeft = entry.status !== "right_only";
  const hadRight = entry.status !== "left_only";
  const left = hadLeft && side !== "left";
  const right = hadRight && side !== "right";
  if (!left && !right) return false;
  entry.status = left ? "left_only" : "right_only";
  if (!left) {
    entry.left_size = null;
    entry.left_mtime = null;
  }
  if (!right) {
    entry.right_size = null;
    entry.right_mtime = null;
  }
  entry.kind_mismatch = false;
  entry.minor = false;
  return true;
}

/**
 * After a delete, take the rows out of the loaded pages in place. A full
 * re-compare would reset scroll, expansion and the current selection.
 */
function applyDeleteToTree(
  applied: { rel: string; sides: ("left" | "right")[] }[],
  removed: { left: number; right: number },
) {
  if (mode.value !== "dir" || !applied.length) return;
  const next: Record<string, DirEntry[]> = {};
  const totals = { ...dirTotals.value };
  const expanded = new Set(dirExpanded.value);
  const removedRoots = new Set<string>();
  for (const target of applied) {
    const entry = Object.values(dirChildren.value)
      .flat()
      .find((item) => item.rel === target.rel);
    if (!entry) continue;
    const hadLeft = entry.status !== "right_only";
    const hadRight = entry.status !== "left_only";
    const left = hadLeft && !target.sides.includes("left");
    const right = hadRight && !target.sides.includes("right");
    if (!left && !right) removedRoots.add(target.rel);
  }

  for (const [folder, rows] of Object.entries(dirChildren.value)) {
    next[folder] = rows.filter((entry) => {
      for (const target of applied) {
        if (!relUnder(entry.rel, target.rel)) continue;
        if (removedRoots.has(target.rel)) return false;
        let alive = true;
        for (const side of target.sides) alive = dropDirRowSide(entry, side) && alive;
        if (!alive) return false;
      }
      return true;
    });
  }

  for (const root of removedRoots) {
    const parent = root.includes("/") ? root.slice(0, root.lastIndexOf("/")) : "";
    totals[parent] = Math.max(0, (totals[parent] ?? 0) - 1);
    for (const rel of expanded) {
      if (relUnder(rel, root)) expanded.delete(rel);
    }
  }
  for (const key of Object.keys(totals)) {
    if ([...removedRoots].some((root) => relUnder(key, root))) delete totals[key];
  }
  for (const key of Object.keys(next)) {
    if ([...removedRoots].some((root) => relUnder(key, root))) delete next[key];
  }

  dirChildren.value = next;
  dirTotals.value = totals;
  dirExpanded.value = expanded;
  if (dirInfo.value) {
    dirInfo.value.left_total = Math.max(0, dirInfo.value.left_total - removed.left);
    dirInfo.value.right_total = Math.max(0, dirInfo.value.right_total - removed.right);
  }
  selected.value = null;
  pickedKeys.value = new Set();
  focusedSide.value = "left";
  pickAnchor.value = null;
  dirAnchor.value = null;
  peekLeft.value = null;
  peekRight.value = null;
}

async function runDelete() {
  const box = confirmBox.value;
  if (!box) return;
  const toTrash = deleteToTrash.value;
  const hasArchive = deleteTouchesArchive.value;
  confirmBox.value = null;
  error.value = "";
  try {
    let files = 0;
    let dirs = 0;
    let bytes = 0;
    let count = 0;
    const errors: string[] = [];
    const applied: { rel: string; sides: ("left" | "right")[] }[] = [];
    const removed = { left: 0, right: 0 };
    for (const target of box.targets) {
      const done: ("left" | "right")[] = [];
      for (const side of target.sides) {
        const base = side === "left" ? leftPath.value : rightPath.value;
        try {
          const result = await invoke<OpResult>("row_delete", {
            base,
            rel: target.rel,
            recycle: toTrash,
          });
          count += 1;
          files += result.copied_files;
          dirs += result.created_dirs;
          bytes += result.bytes;
          errors.push(...result.errors);
          removed[side] += result.copied_files + result.created_dirs;
          done.push(side);
        } catch (err) {
          errors.push(`${target.rel}（${side === "left" ? "左" : "右"}）：${String(err)}`);
        }
      }
      if (done.length) applied.push({ rel: target.rel, sides: done });
    }
    const how = toTrash && !hasArchive ? "已移入回收站" : "已删除";
    const detail =
      dirs > 0
        ? `${count} 项，含 ${files} 个文件、${dirs} 个目录`
        : `${count} 项，${files} 个文件`;
    opNote.value = `${how} ${detail}，${fmtSize(bytes)}${
      errors.length ? `，${errors.length} 处失败` : ""
    }`;
    if (errors.length) error.value = errors.join("；");
    applyDeleteToTree(applied, removed);
  } catch (err) {
    error.value = String(err);
  }
}

async function beginRowRename(side: "left" | "right", rel: string) {
  const entry = dirRawRows.value.find((row) => row.rel === rel);
  if (!entry || entry.more) return;
  renameError.value = "";
  renameBox.value = { side, rel, name: rel.split("/").pop() ?? rel };
  await nextTick();
  renameInput.value?.focus();
  renameInput.value?.select();
}

function renameSelection() {
  if (renameBox.value) return;
  if (selectionCount.value !== 1) {
    error.value = "重命名一次只能选一项";
    return;
  }
  const pick = selectionPicks.value[0];
  void beginRowRename(pick.side, pick.rel);
}

function renameFromMenu() {
  const menu = compareMenu.value;
  if (!menu) return;
  const { entry, side } = menu;
  closeCompareMenu();
  void beginRowRename(side, entry.rel);
}

async function runRename() {
  const box = renameBox.value;
  if (!box) return;
  const name = box.name.trim();
  if (!name || name === "." || name === ".." || name.includes("/") || name.includes("\\")) {
    renameError.value = "名称不能为空，也不能包含 / 或 \\";
    return;
  }
  if (name === box.rel.split("/").pop()) {
    renameBox.value = null;
    return;
  }
  renameError.value = "";
  const base = box.side === "left" ? leftPath.value : rightPath.value;
  try {
    const newRel = await invoke<string>("row_rename", {
      base,
      rel: box.rel,
      newName: name,
    });
    renameBox.value = null;
    opNote.value = `已重命名 ${box.rel} → ${newRel}`;
    await afterMutation(newRel, true);
  } catch (err) {
    renameError.value = String(err);
  }
}

function newFolderAtFocus() {
  if (mode.value !== "dir" || busy.value) return;
  if (selectionCount.value > 1) {
    error.value = "新建文件夹时请只选一项，或不选（建在焦点窗格根目录）";
    return;
  }
  let side = focusedSide.value;
  let parent = "";
  if (selectionCount.value === 1) {
    const pick = selectionPicks.value[0];
    side = pick.side;
    parent = pick.entry.is_dir ? pick.rel : parentOfRel(pick.rel);
  }
  void beginMkdir(side, parent);
}

function mkdirFromMenu() {
  const menu = compareMenu.value;
  if (!menu) return;
  const { entry, side } = menu;
  const parent = entry.is_dir ? entry.rel : parentOfRel(entry.rel);
  closeCompareMenu();
  void beginMkdir(side, parent);
}

async function beginMkdir(side: "left" | "right", parent: string) {
  mkdirError.value = "";
  mkdirBox.value = { side, parent, name: "新建文件夹" };
  await nextTick();
  mkdirInput.value?.focus();
  mkdirInput.value?.select();
}

function parentOfRel(rel: string): string {
  return rel.includes("/") ? rel.slice(0, rel.lastIndexOf("/")) : "";
}

async function runMkdir() {
  const box = mkdirBox.value;
  if (!box) return;
  const name = box.name.trim();
  if (!name || name === "." || name === ".." || name.includes("/") || name.includes("\\")) {
    mkdirError.value = "名称不能为空，也不能包含 / 或 \\";
    return;
  }
  mkdirError.value = "";
  const base = box.side === "left" ? leftPath.value : rightPath.value;
  try {
    const newRel = await invoke<string>("row_mkdir", {
      base,
      parent: box.parent,
      newName: name,
    });
    mkdirBox.value = null;
    opNote.value = `已新建${box.parent ? ` ${box.parent}/` : " "}${name}`;
    await afterMutation(newRel, true);
  } catch (err) {
    mkdirError.value = String(err);
  }
}

async function performCopy(dir: "l2r" | "r2l", rels: string[]) {
  error.value = "";
  const from = dir === "l2r" ? leftPath.value : rightPath.value;
  const to = dir === "l2r" ? rightPath.value : leftPath.value;
  try {
    let files = 0;
    let dirs = 0;
    let bytes = 0;
    const errors: string[] = [];
    for (const rel of rels) {
      const result = await invoke<OpResult>("row_copy", { from, to, rel });
      files += result.copied_files;
      dirs += result.created_dirs;
      bytes += result.bytes;
      errors.push(...result.errors);
    }
    opNote.value = `已复制 ${rels.length} 项到${dir === "l2r" ? "右" : "左"}侧：${files} 个文件 / ${dirs} 个目录，${fmtSize(
      bytes,
    )}${errors.length ? `，${errors.length} 处失败` : ""}`;
    if (errors.length) error.value = errors.join("；");
    await afterMutation(rels[0]);
  } catch (err) {
    error.value = String(err);
  }
}

function doCopy(dir: "l2r" | "r2l") {
  const rels = selectionRels(dir === "l2r" ? "left" : "right");
  if (!rels.length) return;
  const overwritesDir = rels.some((rel) => {
    const entry = dirRawRows.value.find((row) => row.rel === rel);
    if (!entry?.is_dir) return false;
    return dir === "l2r" ? entry.status !== "left_only" : entry.status !== "right_only";
  });
  if (overwritesDir) {
    confirmBox.value = {
      kind: "copy",
      dir,
      targets: rels.map((rel) => ({ rel, sides: [] })),
    };
    return;
  }
  void performCopy(dir, rels);
}

async function runCopy() {
  const box = confirmBox.value;
  if (!box) return;
  confirmBox.value = null;
  await performCopy(box.dir, box.targets.map((target) => target.rel));
}

function askMove(dir: "l2r" | "r2l") {
  const rels = selectionRels(dir === "l2r" ? "left" : "right");
  if (!rels.length) return;
  confirmBox.value = {
    kind: "move",
    dir,
    targets: rels.map((rel) => ({ rel, sides: [] })),
  };
}

async function runMove() {
  const box = confirmBox.value;
  if (!box) return;
  confirmBox.value = null;
  error.value = "";
  const from = box.dir === "l2r" ? leftPath.value : rightPath.value;
  const to = box.dir === "l2r" ? rightPath.value : leftPath.value;
  try {
    let files = 0;
    let dirs = 0;
    let bytes = 0;
    const errors: string[] = [];
    for (const target of box.targets) {
      const result = await invoke<OpResult>("row_move", { from, to, rel: target.rel });
      files += result.copied_files;
      dirs += result.created_dirs;
      bytes += result.bytes;
      errors.push(...result.errors);
    }
    opNote.value = `已移动 ${box.targets.length} 项到${box.dir === "l2r" ? "右" : "左"}侧：${files} 个文件 / ${dirs} 个目录，${fmtSize(
      bytes,
    )}${errors.length ? `，${errors.length} 处失败` : ""}`;
    if (errors.length) error.value = errors.join("；");
    await afterMutation(null);
  } catch (err) {
    error.value = String(err);
  }
}

function confirmTargets(): string {
  const box = confirmBox.value;
  if (!box) return "";
  if (box.kind === "move") {
    return box.dir === "l2r" ? `左侧 → 右侧` : `右侧 → 左侧`;
  }
  const sides = new Set(box.targets.flatMap((target) => target.sides));
  return [...sides].map((side) => (side === "left" ? "左侧" : "右侧")).join(" 与 ") || "无";
}

function fmtSize(value: number | null): string {
  if (value === null) return "";
  return value.toLocaleString("en-US");
}

function fmtTime(ms: number | null): string {
  if (ms === null) return "";
  const date = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}`;
}

function fmtFullTime(ms: number | null): string {
  if (ms === null) return "";
  const date = new Date(ms);
  return date.toLocaleString("zh-CN", { hour12: false });
}

/** Heat map of the two pictures: blue = small difference, red = large. */
async function paintImageDiff() {
  const pair = imagePair.value;
  const canvas = diffCanvas.value;
  if (!pair || !canvas) return;
  const load = (url: string) =>
    new Promise<HTMLImageElement | null>((resolve) => {
      const image = new Image();
      image.onload = () => resolve(image);
      image.onerror = () => resolve(null);
      image.src = url;
    });
  const [left, right] = await Promise.all([load(pair.left.data_url), load(pair.right.data_url)]);
  if (!left || !right) return;

  const width = Math.max(left.naturalWidth, right.naturalWidth);
  const height = Math.max(left.naturalHeight, right.naturalHeight);
  if (width === 0 || height === 0) return;
  canvas.width = width;
  canvas.height = height;

  const scratch = document.createElement("canvas");
  scratch.width = width;
  scratch.height = height;
  const scratchCtx = scratch.getContext("2d");
  const ctx = canvas.getContext("2d");
  if (!scratchCtx || !ctx) return;

  const sample = (image: HTMLImageElement) => {
    scratchCtx.clearRect(0, 0, width, height);
    scratchCtx.drawImage(image, 0, 0);
    return scratchCtx.getImageData(0, 0, width, height).data;
  };
  const leftPixels = sample(left);
  const rightPixels = sample(right);

  const out = ctx.createImageData(width, height);
  for (let i = 0; i < out.data.length; i += 4) {
    const leftAlpha = leftPixels[i + 3];
    const rightAlpha = rightPixels[i + 3];
    const red = Math.abs(leftPixels[i] - rightPixels[i]);
    const green = Math.abs(leftPixels[i + 1] - rightPixels[i + 1]);
    const blue = Math.abs(leftPixels[i + 2] - rightPixels[i + 2]);
    const delta = Math.max(red, green, blue, Math.abs(leftAlpha - rightAlpha));
    if (delta <= 16) {
      // Unchanged pixels stay as a dim ghost so the picture remains readable.
      out.data[i] = 42;
      out.data[i + 1] = 42;
      out.data[i + 2] = 42;
      out.data[i + 3] = 150;
    } else {
      // Blue → yellow → red, so the eye can rank how far a pixel moved.
      const t = Math.min(1, delta / 192);
      if (t < 0.5) {
        const k = t * 2;
        out.data[i] = Math.round(40 + k * 215);
        out.data[i + 1] = Math.round(90 + k * 150);
        out.data[i + 2] = Math.round(255 - k * 255);
      } else {
        const k = (t - 0.5) * 2;
        out.data[i] = 255;
        out.data[i + 1] = Math.round(240 - k * 200);
        out.data[i + 2] = 0;
      }
      out.data[i + 3] = 255;
    }
  }
  ctx.putImageData(out, 0, 0);
}

function setImageView(next: ImageView) {
  imageView.value = next;
}

// A new picture pair or a switch to the heatmap both need a repaint. Doing it
// from a watcher also covers the case where the canvas did not exist yet when
// the compare finished.
watch([imageView, imagePair], async () => {
  if (imageView.value !== "diff") return;
  await nextTick();
  await paintImageDiff();
});

/** Poll for paths delivered by Explorer: two of them make a comparison. */
async function pollQueue() {
  try {
    const hint = await invoke<{ paths: string[] } | null>("pending_hint");
    queueHint.value = hint?.paths ?? [];
    const pending = await invoke<PendingPair | null>("take_pending_pair");
    if (!pending) return;
    leftPath.value = pending.left;
    rightPath.value = pending.right;
    modePinned.value = false;
    mode.value = ({ dir: "dir", xlsx: "sheet", sheet: "sheet", image: "image" } as Record<string, Mode>)[
      pending.mode
    ] ?? "file";
    view.value = "all";
    queueHint.value = [];
    await compare();
  } catch {
    // The poll must never break the window; a bad path simply shows up later.
  }
}

async function dismissQueue() {
  queueHint.value = [];
  await invoke("clear_queue");
}

watch([filterText, view], () => queuePersist());

onMounted(async () => {
  if (scrollEl.value) viewportH.value = scrollEl.value.clientHeight;
  if (dirScrollEl.value) dirViewportH.value = dirScrollEl.value.clientHeight;
  window.addEventListener("keydown", onKey);

  // The home page is the default landing view, so the recent list must be
  // there before the first frame the user sees.
  await loadSessions();
  // The folder tab shows its root rows before the deep scan ends; when that
  // scan lands, reload the root so statuses and child counts become real.
  void listen<DirReady>("dir-ready", (event) => {
    const info = dirInfo.value;
    if (!info || event.payload.id !== info.id) {
      // The reply that owns this id has not reached the window yet; keep the
      // payload so it is not lost to the race.
      dirReadyPending.value = event.payload;
      return;
    }
    void applyDirReady(event.payload);
  });

  // Archive rewrites run on a backend worker; this bar is the only progress
  // they expose. `archive-end` is emitted even when the write is cancelled or
  // fails, so the bar can never get stuck.
  void listen("archive-start", () => {
    archiveWriting.value = true;
    archiveCancelling.value = false;
    archiveStep.value = { done: 0, total: 0, name: "" };
  });
  void listen<ArchiveStep>("archive-progress", (event) => {
    archiveWriting.value = true;
    archiveStep.value = event.payload;
  });
  void listen("archive-end", () => {
    archiveWriting.value = false;
    archiveCancelling.value = false;
  });

  // Paths passed on the command line open straight into a comparison; one path
  // waits in the queue for its partner from a second Explorer click.
  await pollQueue();
  setInterval(pollQueue, 700);
  setInterval(detectExternalChange, 2000);
});
</script>

<template>
  <div class="app" :class="{ light }">
    <header class="topbar">
      <span class="brand">fcmp</span>

      <label v-if="activeId !== 'home' && mode !== 'dir'" class="cmpbox" title="比较器：默认按扩展名自动选择，可手动覆盖本标签">
        <span class="cmpk">比较器</span>
        <select :value="comparatorChoice" @change="handleComparator">
          <option v-for="item in COMPARATOR_MENU" :key="item.key" :value="item.key">{{ item.label }}</option>
        </select>
      </label>
      <label v-if="mode === 'dir'" class="cmpbox" title="目录显示范围">
        <span class="cmpk">范围</span>
        <select :value="view" @change="pickDirView">
          <option value="all">显示所有</option>
          <option value="diff">仅差异</option>
          <option value="orphan">仅独有</option>
          <option value="left_orphan">仅左边独有</option>
          <option value="right_orphan">仅右边独有</option>
          <option value="left_newer">左边最新</option>
          <option value="right_newer">右边最新</option>
          <option value="same">仅相同</option>
        </select>
      </label>
      <label v-if="mode === 'file'" class="cmpbox" title="显示范围">
        <span class="cmpk">范围</span>
        <select :value="view" @change="pickTextView">
          <option value="all">显示所有</option>
          <option value="diff">仅差异</option>
          <option value="same">仅相同</option>
        </select>
      </label>
      <label v-if="mode === 'file'" class="cmpbox" title="语法高亮；默认按扩展名判断">
        <span class="cmpk">语法</span>
        <select v-model="langChoice">
          <option v-for="item in LANG_MENU" :key="item.key" :value="item.key">{{ item.label }}</option>
        </select>
      </label>
      <div class="grow"></div>

      <template v-if="mode === 'file'">
        <button
          v-if="viewSide === 'left'"
          class="iconbtn wide"
          title="把左侧文件内容整体复制到右侧（会覆盖右侧）"
          :disabled="!summary || isDocxPair || rightArchive"
          @click="askFileCopy('l2r')"
        >复制 →</button>
        <button
          v-else
          class="iconbtn wide"
          title="把右侧文件内容整体复制到左侧（会覆盖左侧）"
          :disabled="!summary || isDocxPair || leftArchive"
          @click="askFileCopy('r2l')"
        >← 复制</button>
        <button
          class="iconbtn wide"
          :title="history.undoLabel ? `撤销：${history.undoLabel}（Ctrl+Z）` : '没有可撤销的写入'"
          :disabled="!history.canUndo"
          @click="undoContent"
        >↶ 撤销</button>
        <button
          class="iconbtn wide"
          :title="history.redoLabel ? `重做：${history.redoLabel}（Ctrl+Shift+Z）` : '没有可重做的写入'"
          :disabled="!history.canRedo"
          @click="redoContent"
        >↷ 重做</button>
        <button
          class="iconbtn"
          title="上一差异（Ctrl+P）；已到开头则打开上一对文件"
          :disabled="!summary"
          @click="jumpChange(false)"
        >▲</button>
        <button
          class="iconbtn"
          title="下一差异（Ctrl+N）；已到结尾则打开下一对文件"
          :disabled="!summary"
          @click="jumpChange(true)"
        >▼</button>
      </template>

      <button
        v-if="mode === 'dir'"
        class="iconbtn"
        title="全部展开"
        @click="expandAll"
      >
        <svg class="ic" viewBox="0 0 16 16" aria-hidden="true">
          <path d="M2 3h6M2 8h6M2 13h6M9 7l3 3 3-3" />
        </svg>
      </button>
      <button
        v-if="mode === 'dir'"
        class="iconbtn"
        title="全部折叠"
        @click="collapseAll"
      >
        <svg class="ic" viewBox="0 0 16 16" aria-hidden="true">
          <path d="M2 3h6M2 8h6M2 13h6M9 10l3-3 3 3" />
        </svg>
      </button>
      <button class="iconbtn" title="重新比较" :disabled="!canCompare || busy" @click="compare">⟳</button>
      <button class="iconbtn" title="交换左右" @click="swap">⇄</button>
      <button
        v-if="mode === 'dir'"
        class="iconbtn"
        title="新建文件夹：选中目录建在里面，选中文件建在同级，否则建在焦点窗格根目录（Ctrl+Shift+N）"
        @click="newFolderAtFocus"
      >
        <svg class="ic" viewBox="0 0 16 16" aria-hidden="true">
          <path d="M2 4.5h4l1.5 2H14v7H2z" />
          <path d="M8 8v4M6 10h4" />
        </svg>
      </button>

      <div v-if="mode === 'dir'" class="filterbox" title="gitignore 语法：*.pyc node_modules/ !keep.log">
        <span class="fl">过滤</span>
        <input
          v-model="filterText"
          placeholder="*.pyc  node_modules/  !keep.log"
          spellcheck="false"
        />
        <button v-if="filterText" class="clear" title="清空过滤" @click="filterText = ''">✕</button>
      </div>

      <button class="iconbtn" title="切换深浅色" @click="toggleTheme">{{ light ? "☾" : "☀" }}</button>
    </header>
    <nav class="tabbar">
      <button class="tab tabhome" :class="{ on: activeId === 'home' }" @click="activateHome">
        主页
      </button>
      <button
        v-for="tab in tabs"
        :key="tab.id"
        class="tab"
        :class="{ on: activeId === tab.id }"
        :title="tab.session.left + '  ↔  ' + tab.session.right"
        @click="activateTab(tab.id)"
        @mousedown.middle.prevent="closeTab(tab.id)"
      >
        <span class="tabicon">{{ tabIcon(tab.session) }}</span>
        <span class="tabname">{{ tabTitle(tab.session) }}</span>
        <span class="tabclose" title="关闭标签" @click.stop="closeTab(tab.id)">×</span>
      </button>
      <button class="tab newtab" title="新建比较" @click="activateHome">＋</button>
      <span class="grow"></span>
      <span v-if="mode !== 'dir'" class="tabhint">{{ activeId === 'home' ? '每个标签是一次独立的比较' : comparatorLabel(comparatorChoice) }}</span>
    </nav>

    <div v-if="compareMenu" class="ctxbackdrop" @pointerdown="closeCompareMenu" @contextmenu.prevent="closeCompareMenu"></div>
    <div
      v-if="compareMenu"
      class="menu ctxmenu"
      :style="{ left: `${compareMenu.x}px`, top: `${compareMenu.y}px` }"
    >
      <span class="ctxhead">
        Compare to
        <span class="ctxname" :title="compareMenu.entry.rel">{{ compareMenu.entry.rel }}</span>
      </span>
      <button @click="renameFromMenu">
        重命名为…（{{ compareMenu.side === "left" ? "左" : "右" }}侧）
      </button>
      <button @click="mkdirFromMenu">
        {{ compareMenu.entry.is_dir ? "在此目录内新建文件夹…" : "在所在目录新建文件夹…" }}
      </button>
      <button
        v-if="dirAnchor && dirAnchor.rel !== compareMenu.entry.rel"
        @click="compareToLeft(compareMenu.entry)"
      >
        与左侧「{{ dirAnchor.rel }}」比较
      </button>
      <button
        v-else-if="dirAnchor"
        @click="setCompareLeft(compareMenu.entry)"
      >
        重新设为比较左侧
      </button>
      <button v-else @click="setCompareLeft(compareMenu.entry)">设为比较左侧（Compare to）</button>
      <button v-if="dirAnchor && dirAnchor.rel !== compareMenu.entry.rel" @click="setCompareLeft(compareMenu.entry)">
        改为比较左侧
      </button>
      <button v-if="dirAnchor" class="ctxclear" @click="clearCompareLeft()">
        清除左侧标记
      </button>
    </div>

    <div v-if="queueHint.length" class="queuebar">
      <span class="qk">已收到</span>
      <span class="qp" :title="queueHint[queueHint.length - 1]">{{ queueHint[queueHint.length - 1] }}</span>
      <span class="qh">这是左侧；再右键另一项「与左侧比较」（或「比较两项」）即可成对。类型不同会替换这一个</span>
      <span class="grow"></span>
      <button @click="dismissQueue">清除</button>
    </div>
    <p v-if="error" class="error">{{ error }}</p>

    <section v-if="activeId === 'home'" class="home">
      <div class="home-new">
        <h2>新建比较</h2>
        <p class="home-lead">选两个位置：文件对文件、目录对目录，类型不一致会被拒绝。比较器由扩展名决定，打开后还能改。</p>
        <div class="home-slot">
          <span class="tag">左</span>
          <input v-model="homeLeft" placeholder="左侧目录、归档或文件…" spellcheck="false" @keyup.enter="startHomeCompare" />
          <button class="iconbtn" title="选择目录" @click="pickHome('left', 'dir')">📁</button>
          <button class="iconbtn" title="选择文件" @click="pickHome('left', 'file')">📄</button>
        </div>
        <div class="home-slot">
          <span class="tag">右</span>
          <input v-model="homeRight" placeholder="右侧目录、归档或文件…" spellcheck="false" @keyup.enter="startHomeCompare" />
          <button class="iconbtn" title="选择目录" @click="pickHome('right', 'dir')">📁</button>
          <button class="iconbtn" title="选择文件" @click="pickHome('right', 'file')">📄</button>
        </div>
        <button class="home-go" :disabled="!homeLeft.trim() || !homeRight.trim()" @click="startHomeCompare">
          开始比较
        </button>
        <p class="home-tip">资源管理器里先「选为左侧」，再右键另一项「与 … 比较」，也会落到这里。</p>
      </div>

      <div class="home-recent">
        <div v-if="starredSessions.length" class="sessblock starred">
          <h2>★ 已加星 <span class="count">{{ starredSessions.length }}</span></h2>
          <ul class="sesslist">
            <li v-for="record in starredSessions" :key="record.id" :class="{ pinned: true }">
              <button v-if="renamingId !== record.id" class="sessmain" :title="record.left + '  ↔  ' + record.right" @click="openRecord(record)">
                <span class="sessicon">{{ tabIcon(record) }}</span>
                <span class="sesspaths">
                  <b>{{ tabTitle(record) }}</b>
                  <small :title="record.left + '\n' + record.right">{{ record.left }} ↔ {{ record.right }}</small>
                  <small class="sessmeta">{{ comparatorLabel(record.comparator) }}<template v-if="record.nameFilter"> · 过滤器 {{ record.nameFilter }}</template></small>
                </span>
              </button>
              <input
                v-if="renamingId === record.id"
                :id="`sess-rename-${record.id}`"
                v-model="renameText"
                class="sessrename"
                maxlength="120"
                placeholder="会话名称，留空则用路径"
                @click.stop
                @keyup.enter="($event.target as HTMLInputElement).blur()"
                @keyup.esc="cancelRename"
                @blur="commitRename(record)"
              />
              <button v-else class="sessact" title="重命名" @click.stop="beginRename(record)">✎</button>
              <button class="sessact" :title="record.pinned ? '取消固定' : '固定，不被最近 50 条挤掉'" @click="togglePin(record)">
                {{ record.pinned ? "★" : "☆" }}
              </button>
              <button class="sessact" title="从列表移除（不删文件）" @click="forgetSession(record)">✕</button>
            </li>
          </ul>
        </div>

        <div class="sessblock">
          <h2>最近会话 <span class="count">{{ recentCount }}</span></h2>
          <p v-if="!sessions.length" class="home-empty">还没有会话。比较过一次之后，这里会留下左右路径、比较器与过滤器。</p>
          <p v-else-if="!recentCount" class="home-empty">没有未加星的会话。</p>
          <template v-for="group in recentGroups" :key="group.key">
            <h3 class="sessday">{{ group.label }} <span>{{ group.items.length }}</span></h3>
            <ul class="sesslist">
              <li v-for="record in group.items" :key="record.id">
                <button v-if="renamingId !== record.id" class="sessmain" :title="record.left + '  ↔  ' + record.right" @click="openRecord(record)">
                  <span class="sessicon">{{ tabIcon(record) }}</span>
                  <span class="sesspaths">
                    <b>{{ tabTitle(record) }}</b>
                    <small :title="record.left + '\n' + record.right">{{ record.left }} ↔ {{ record.right }}</small>
                    <small class="sessmeta">{{ comparatorLabel(record.comparator) }}<template v-if="record.nameFilter"> · 过滤器 {{ record.nameFilter }}</template></small>
                  </span>
                </button>
                <input
                  v-if="renamingId === record.id"
                  :id="`sess-rename-${record.id}`"
                  v-model="renameText"
                  class="sessrename"
                  maxlength="120"
                  placeholder="会话名称，留空则用路径"
                  @click.stop
                  @keyup.enter="finishRenameInput"
                  @keyup.esc="cancelRename"
                  @blur="commitRename(record)"
                />
                <button v-else class="sessact" title="重命名" @click.stop="beginRename(record)">✎</button>
                <button class="sessact" :title="record.pinned ? '取消固定' : '固定，不被最近 50 条挤掉'" @click="togglePin(record)">
                  {{ record.pinned ? "★" : "☆" }}
                </button>
                <button class="sessact" title="从列表移除（不删文件）" @click="forgetSession(record)">✕</button>
              </li>
            </ul>
          </template>
        </div>
      </div>
    </section>

    <div v-if="activeId !== 'home'" class="workspace">

    <div class="pathbar">
      <div class="side">
        <span class="tag">左</span>
        <input v-model="leftPath" placeholder="目录、归档或文件…" spellcheck="false" @keyup.enter="compare" />
        <button
          v-if="mode === 'dir'"
          class="iconbtn"
          title="回到上一层目录"
          :disabled="!canGoUp(leftPath)"
          @click="goUp('left')"
        >↑</button>
        <button class="iconbtn" title="选择目录" @click="pick('left', 'dir')">📁</button>
        <button class="iconbtn" title="选择归档" @click="pick('left', 'archive')">🗜</button>
      </div>
      <div class="side">
        <span class="tag">右</span>
        <input v-model="rightPath" placeholder="目录、归档或文件…" spellcheck="false" @keyup.enter="compare" />
        <button
          v-if="mode === 'dir'"
          class="iconbtn"
          title="回到上一层目录"
          :disabled="!canGoUp(rightPath)"
          @click="goUp('right')"
        >↑</button>
        <button class="iconbtn" title="选择目录" @click="pick('right', 'dir')">📁</button>
        <button class="iconbtn" title="选择归档" @click="pick('right', 'archive')">🗜</button>
      </div>
    </div>

    <div v-if="mode === 'merge'" class="pathbar base">
      <div class="side">
        <span class="tag">基准</span>
        <input v-model="basePath" placeholder="共同祖先文件…" spellcheck="false" @keyup.enter="compare" />
        <button class="iconbtn" title="选择基准文件" @click="pick('base', 'file')">📄</button>
      </div>
    </div>


    <div v-if="mode === 'dir' && selectionCount" class="actionbar">
      <span
        class="sel"
        :title="selectionCount === 1 ? selectionPicks[0].rel : `已选 ${selectionCount} 项`"
      >
        选中
        <b v-if="selectionCount === 1">
          {{ selectionPicks[0].side === "left" ? "左" : "右" }} · {{ selectionPicks[0].rel }}
        </b>
        <b v-else>{{ selectionCount }} 项</b>
      </span>
      <template v-if="selectionSide === 'l2r'">
        <button title="把左侧选中的项复制到右边" @click="doCopy('l2r')">复制 →</button>
        <button title="复制到右边后删掉左侧原件" @click="askMove('l2r')">移动 →</button>
      </template>
      <template v-else-if="selectionSide === 'r2l'">
        <button title="把右侧选中的项复制到左边" @click="doCopy('r2l')">← 复制</button>
        <button title="复制到左边后删掉右侧原件" @click="askMove('r2l')">← 移动</button>
      </template>
      <template v-else>
        <span class="dim">左右两侧同时有选中项，无法判断方向；请只选一侧，另一侧用 Ctrl 单击取消。</span>
      </template>
      <button
        v-if="selectionCount === 1"
        title="选目录则建在它里面，选文件则建在同级"
        @click="newFolderAtFocus"
      >
        新建文件夹
      </button>
      <button
        v-if="selectionCount === 1"
        title="只重命名这一侧的同名项，目标已存在会拒绝"
        @click="renameSelection"
      >
        重命名 F2
      </button>
      <button class="danger" title="删除选中项在对应侧的副本（目录连子树）" @click="askDelete">
        删除{{ selectionCount > 1 ? ` ${selectionCount} 项` : "" }} Del
      </button>
      <span class="grow"></span>
      <button :class="{ on: peekOn }" title="底部实时预览所选文件" @click="togglePeek">预览</button>
    </div>

    <template v-if="mode === 'file'">
      <section v-if="summary" class="meta">
        <template v-if="isDocxPair">
          <span class="dim">Word 段落 / 表格 · {{ summary.left.lines }} 行</span>
          <span class="dim">→</span>
          <span class="dim">Word 段落 / 表格 · {{ summary.right.lines }} 行</span>
        </template>
        <template v-else>
          <span class="dim">{{ summary.left.encoding }} · {{ summary.left.eol }} · {{ summary.left.lines }} 行</span>
          <span class="dim">→</span>
          <span class="dim">{{ summary.right.encoding }} · {{ summary.right.eol }} · {{ summary.right.lines }} 行</span>
        </template>
        <span class="grow"></span>
        <span class="stats">
          <b class="add">+{{ summary.stats.added }}</b>
          <b class="del">-{{ summary.stats.removed }}</b>
          <b class="mod">{{ summary.stats.changed }} 处修改</b>
          <b v-if="summary.hunk_count === 0" class="same">内容一致</b>
        </span>
        <span v-if="changeStops.length" class="jumpbox">
          <button class="link" title="上一处差异（Ctrl+P / F7）" @click="jumpChange(false)">▲ 上一处</button>
          <button class="link" title="下一处差异（Ctrl+N / F8）" @click="jumpChange(true)">▼ 下一处</button>
          <span class="dim">
            {{ summary.change_rows.length }}{{ summary.change_rows_truncated ? "+" : "" }} 处标记
          </span>
        </span>
        <button class="link" :class="{ on: showLineNumbers }" @click="showLineNumbers = !showLineNumbers">行号</button>
        <button v-if="!isDocxPair && !readOnlyPair" class="link" @click="toggleEdit">编辑</button>
      </section>

      <section v-if="summary && changeMarks.length" class="ovbar" title="整份文件的差异分布，点击任意位置跳过去" @click="onOverviewClick">
        <i
          v-for="(pos, i) in changeMarks"
          :key="i"
          class="ovtick"
          :style="{ left: pos + '%' }"
        ></i>
      </section>

      <section v-if="archiveWriting" class="archivebar">
        <span class="dim">正在重建归档</span>
        <progress
          :value="archiveStep.total ? archiveStep.done : 0"
          :max="archiveStep.total || 1"
        ></progress>
        <span class="archive-count">{{ archiveStep.done }} / {{ archiveStep.total }}</span>
        <span class="archive-name" :title="archiveStep.name">{{ archiveStep.name }}</span>
        <button :disabled="archiveCancelling" @click="cancelArchiveWrite">
          {{ archiveCancelling ? "取消中…" : "取消" }}
        </button>
      </section>

      <section v-if="refreshNotice" class="notebar">{{ refreshNotice }}</section>

      <section v-if="editing" class="editbar">
        <span class="dim">编辑中 · 保存会写回原文件 · 当前 <b>{{ editActive === "left" ? "左" : "右" }}</b></span>
        <span v-if="editDirty.left || editDirty.right" class="dirty">有未保存的改动</span>
        <span class="grow"></span>
        <button @click="revertEdit('left')">重新载入左</button>
        <button @click="revertEdit('right')">重新载入右</button>
        <button class="link" @click="saveEditAs">保存为第三份…</button>
        <button class="primary" title="把当前编辑侧写回原文件" @click="saveEdit">保存当前</button>
        <button @click="toggleEdit">退出编辑</button>
      </section>

      <section v-if="editing" class="body editview">
        <div class="editpane" :class="{ active: editActive === 'left' }">
          <div class="edithead">
            <b>左</b>
            <span class="dim epath" :title="leftPath">{{ fileName(leftPath) }}</span>
            <span class="grow"></span>
            <span class="dim">{{ editLeft.split("\n").length }} 行</span>
          </div>
          <textarea
            v-model="editLeft"
            spellcheck="false"
            @focus="editActive = 'left'"
            @input="editActive = 'left'; editDirty.left = true"
          ></textarea>
        </div>
        <div class="editpane" :class="{ active: editActive === 'right' }">
          <div class="edithead">
            <b>右</b>
            <span class="dim epath" :title="rightPath">{{ fileName(rightPath) }}</span>
            <span class="grow"></span>
            <span class="dim">{{ editRight.split("\n").length }} 行</span>
          </div>
          <textarea
            v-model="editRight"
            spellcheck="false"
            @focus="editActive = 'right'"
            @input="editActive = 'right'; editDirty.right = true"
          ></textarea>
        </div>
      </section>

      <section v-else ref="scrollEl" class="body" :class="{ nolines: !showLineNumbers }" @scroll="onScroll">
        <div v-if="!summary || totalRows === 0" class="placeholder">{{ emptyHint }}</div>
        <div v-else class="spacer" :style="{ height: spacerHeight }">
          <div class="window" :style="{ transform: `translateY(${windowOffset})` }">
            <div
              v-for="(row, index) in rows"
              :key="windowStart + index"
              class="pane-row"
              :class="[row.tag, { hunkstart: isHunkStart(index) }]"
            >
              <div class="cell" :class="{ empty: row.ln === null, changed: row.tag === 'delete' || row.tag === 'replace' }" @mousedown.left="viewSide = 'left'">
                <span class="ln">{{ row.ln ?? "" }}</span>
                <span class="mark">{{ row.tag === "delete" || row.tag === "replace" ? "-" : " " }}</span>
                <span class="text syntax"><template v-if="row.lsl?.length"><span
                  v-for="(seg, i) in row.lsl"
                  :key="i"
                  :class="{ chg: seg.changed }"
                ><span
                  v-for="(tok, j) in tokens(seg.text)"
                  :key="j"
                  :class="tok.cls ? 'tok-' + tok.cls : ''"
                >{{ tok.text }}</span></span></template><template v-else><span
                  v-for="(tok, j) in tokens(row.lt)"
                  :key="j"
                  :class="tok.cls ? 'tok-' + tok.cls : ''"
                >{{ tok.text }}</span></template></span>
              </div>
              <div class="cell" :class="{ empty: row.rn === null, changed: row.tag === 'insert' || row.tag === 'replace' }" @mousedown.left="viewSide = 'right'">
                <span class="ln">{{ row.rn ?? "" }}</span>
                <span class="mark">{{ row.tag === "insert" || row.tag === "replace" ? "+" : " " }}</span>
                <span class="text syntax"><template v-if="row.rsl?.length"><span
                  v-for="(seg, i) in row.rsl"
                  :key="i"
                  :class="{ chg: seg.changed }"
                ><span
                  v-for="(tok, j) in tokens(seg.text)"
                  :key="j"
                  :class="tok.cls ? 'tok-' + tok.cls : ''"
                >{{ tok.text }}</span></span></template><template v-else><span
                  v-for="(tok, j) in tokens(row.rt)"
                  :key="j"
                  :class="tok.cls ? 'tok-' + tok.cls : ''"
                >{{ tok.text }}</span></template></span>
              </div>
            </div>
          </div>
        </div>
      </section>
    </template>

    <template v-else-if="mode === 'hex'">
      <section v-if="hexSummary" class="meta">
        <span class="dim">左 {{ fmtSize(hexSummary.left_size) }} B</span>
        <span class="dim">→</span>
        <span class="dim">右 {{ fmtSize(hexSummary.right_size) }} B</span>
        <span class="dim">· 16 字节/行</span>
        <span class="grow"></span>
        <b v-if="hexSummary.identical" class="same">字节一致</b>
        <b v-else class="mod">
          {{ hexSummary.diff_rows }} 行 · {{ fmtSize(hexSummary.diff_bytes) }} 字节不同
        </b>
        <button
          v-if="hexSummary.first_diff_row !== null"
          class="link"
          @click="jumpHexFirst"
        >首处</button>
        <button class="link" title="上一处差异" @click="jumpHex(false)">↑ 上一处</button>
        <button class="link" title="下一处差异" @click="jumpHex(true)">下一处 ↓</button>
      </section>

      <section ref="hexScrollEl" class="body hexview" @scroll="onHexScroll">
        <div v-if="!hexSummary" class="placeholder">
          二进制文件按 16 字节一行、左右逐字节对齐比较
        </div>
        <div v-else class="spacer" :style="{ height: hexSpacer }">
          <div class="window" :style="{ transform: `translateY(${hexWindowOffset})` }">
            <div
              v-for="(row, index) in hexRows"
              :key="hexStart + index"
              class="hrow"
              :class="{ dirty: row.left.some((cell) => cell.diff) }"
            >
              <div class="hside">
                <span class="hoff">{{ hexOffset(row.offset) }}</span>
                <span class="hbytes"><span
                  v-for="(cell, i) in row.left"
                  :key="i"
                  class="hb"
                  :class="{ d: cell.diff, hole: cell.byte === null }"
                >{{ hex2(cell.byte) }}</span></span>
                <span class="hascii"><span
                  v-for="(cell, i) in row.left"
                  :key="i"
                  class="ha"
                  :class="{ d: cell.diff }"
                >{{ hexAscii(cell.byte) }}</span></span>
              </div>
              <div class="hside">
                <span class="hoff">{{ hexOffset(row.offset) }}</span>
                <span class="hbytes"><span
                  v-for="(cell, i) in row.right"
                  :key="i"
                  class="hb"
                  :class="{ d: cell.diff, hole: cell.byte === null }"
                >{{ hex2(cell.byte) }}</span></span>
                <span class="hascii"><span
                  v-for="(cell, i) in row.right"
                  :key="i"
                  class="ha"
                  :class="{ d: cell.diff }"
                >{{ hexAscii(cell.byte) }}</span></span>
              </div>
            </div>
          </div>
        </div>
      </section>
    </template>

    <template v-else-if="mode === 'sheet'">
      <section v-if="sheet" class="meta">
        <span class="dim">
          {{ sheet.sheets.length }} 个工作表 · 相同 {{ sheet.same }} · 不同 {{ sheet.different }} · 仅左
          {{ sheet.left_only }} · 仅右 {{ sheet.right_only }}
          <template v-if="sheet.merge_different || sheet.merge_same">
            · 合并区域 相同 {{ sheet.merge_same }} / 不同 {{ sheet.merge_different }}
          </template>
          <template v-if="sheet.truncated"> · 单元格过多，已截断</template>
        </span>
        <span class="grow"></span>
        <button class="link" @click="sheetDiffOnly = !sheetDiffOnly">
          {{ sheetDiffOnly ? "显示全部" : "只看差异" }}
        </button>
      </section>

      <div class="cols cellcols">
        <span class="th addr">单元格</span>
        <span class="th half">左侧</span>
        <span class="th half">右侧</span>
      </div>

      <section ref="sheetEl" class="body" @scroll="onSheetScroll">
        <div v-if="!sheet" class="placeholder">选择两个 .xlsx 工作簿后点击「比较」</div>
        <div v-else-if="!sheetVisible.length" class="placeholder">
          两份工作簿的单元格完全一致
        </div>
        <div v-else class="spacer" :style="{ height: sheetSpacer }">
          <div class="window" :style="{ transform: `translateY(${sheetWindowOffset})` }">
            <div
              v-for="(cell, index) in sheetWindow"
              :key="sheetWindowStart + index"
              class="srow"
              :class="cell.kind"
            >
              <span class="addr">{{ cell.addr }}</span>
              <span class="val" :title="cell.left ?? ''">{{ cell.left ?? "‹空›" }}</span>
              <span class="val" :title="cell.right ?? ''">{{ cell.right ?? "‹空›" }}</span>
            </div>
          </div>
        </div>
      </section>
    </template>

    <template v-else-if="mode === 'image'">
      <section v-if="imagePair" class="meta">
        <span class="dim">
          {{ imagePair.left.info.format_label }}
          {{ imagePair.left.info.width }}×{{ imagePair.left.info.height }}
          · {{ fmtSize(imagePair.left.info.bytes) }} B
        </span>
        <span class="dim">→</span>
        <span class="dim">
          {{ imagePair.right.info.format_label }}
          {{ imagePair.right.info.width }}×{{ imagePair.right.info.height }}
          · {{ fmtSize(imagePair.right.info.bytes) }} B
        </span>
        <span class="grow"></span>
        <span v-if="!imagePair.same_size" class="warn">两侧尺寸不同，叠加与热力图可能错位</span>
        <b v-if="imagePair.identical" class="same">字节一致</b>
        <div class="imgbar">
          <button :class="{ active: imageView === 'side' }" @click="setImageView('side')">双栏</button>
          <button :class="{ active: imageView === 'overlay' }" @click="setImageView('overlay')">叠加</button>
          <button :class="{ active: imageView === 'diff' }" @click="setImageView('diff')">热力图</button>
        </div>
        <label v-if="imageView === 'overlay'" class="opacity">
          右侧透明度
          <input v-model.number="imageOverlayOpacity" type="range" min="0" max="100" step="1" />
          <span>{{ imageOverlayOpacity }}%</span>
        </label>
        <span v-if="imageView === 'diff'" class="legend">蓝＝差异小 · 红＝差异大</span>
      </section>

      <section class="imageview">
        <div v-if="!imagePair" class="placeholder">选择两张图片后点击「比较」</div>
        <div v-else-if="imagePair.left.error || imagePair.right.error" class="placeholder">
          {{ imagePair.left.error ?? imagePair.right.error }}
        </div>
        <canvas v-else-if="imageView === 'diff'" ref="diffCanvas" class="diffcanvas"></canvas>
        <div v-else-if="imageView === 'overlay'" class="images imageoverlay">
          <div class="imgbox overlaybox">
            <img :src="imagePair.left.data_url" alt="左侧图片" />
            <img
              :src="imagePair.right.data_url"
              alt="右侧图片"
              class="overlayimg"
              :style="{ opacity: imageOverlayOpacity / 100 }"
            />
            <span class="imglabel">左 + 右 {{ imageOverlayOpacity }}%</span>
          </div>
        </div>
        <div v-else class="images">
          <div class="imgbox">
            <img :src="imagePair.left.data_url" alt="左侧图片" />
            <span class="imglabel">左</span>
          </div>
          <div class="imgbox">
            <img :src="imagePair.right.data_url" alt="右侧图片" />
            <span class="imglabel">右</span>
          </div>
        </div>
      </section>
    </template>

    <template v-else-if="mode === 'merge'">
      <section v-if="mergeResult" class="meta">
        <span class="dim">
          基准 {{ mergeResult.base_lines }} 行 · 左 {{ mergeResult.left_lines }} 行 · 右
          {{ mergeResult.right_lines }} 行
        </span>
        <span class="dim">
          左 {{ mergeResult.left_changes }} 处改动 · 右 {{ mergeResult.right_changes }} 处改动
        </span>
        <span class="grow"></span>
        <b v-if="mergeResult.conflicts === 0" class="same">无冲突</b>
        <b v-else class="conflicted">{{ mergeResult.conflicts }} 处冲突</b>
        <span v-if="mergeOpenConflicts" class="dim">还有 {{ mergeOpenConflicts }} 处未定</span>
        <button class="link" @click="saveMerge">保存合并结果…</button>
      </section>

      <section class="body mergeview">
        <div v-if="!mergeResult" class="placeholder">
          填好基准、左、右三份文件后点「比较」
        </div>
        <div v-else-if="mergeResult.blocks.length === 0" class="placeholder">
          三份文件内容一致，合并结果就是原文
        </div>
        <template v-else>
          <div
            v-for="(block, index) in mergeResult.blocks"
            :key="index"
            class="mblock"
            :class="block.kind"
          >
            <template v-if="block.kind === 'conflict'">
              <div class="mhead">
                <span class="mtag">冲突 {{ (block.conflict ?? 0) + 1 }}</span>
                <button
                  :class="{ on: mergeChoices[block.conflict ?? 0] === 0 }"
                  @click="chooseConflict(block.conflict ?? 0, 0)"
                >用左</button>
                <button
                  :class="{ on: mergeChoices[block.conflict ?? 0] === 1 }"
                  @click="chooseConflict(block.conflict ?? 0, 1)"
                >用右</button>
                <button
                  :class="{ on: mergeChoices[block.conflict ?? 0] === 3 }"
                  @click="chooseConflict(block.conflict ?? 0, 3)"
                >用基准</button>
                <button
                  :class="{ on: mergeChoices[block.conflict ?? 0] === 2 }"
                  @click="chooseConflict(block.conflict ?? 0, 2)"
                >留标记</button>
              </div>
              <div class="mpanes">
                <div class="mpane left">
                  <div class="mpanehead">左</div>
                  <pre>{{ block.left.join("\n") || "‹空›" }}</pre>
                </div>
                <div class="mpane base">
                  <div class="mpanehead">基准</div>
                  <pre>{{ block.base.join("\n") || "‹空›" }}</pre>
                </div>
                <div class="mpane right">
                  <div class="mpanehead">右</div>
                  <pre>{{ block.right.join("\n") || "‹空›" }}</pre>
                </div>
              </div>
            </template>
            <pre v-else class="mlines" :class="block.kind">{{ block.kind === "left" ? block.left.join("\n") : block.kind === "right" ? block.right.join("\n") : block.base.join("\n") }}</pre>
          </div>
        </template>
      </section>
    </template>
    <template v-else>
      <div class="cols">
        <div class="side">
          <span class="tw"></span>
          <span class="th name">名称</span>
          <span class="th num">大小</span>
          <span class="th time">修改时间</span>
        </div>
        <div class="side">
          <span class="tw"></span>
          <span class="th name">名称</span>
          <span class="th num">大小</span>
          <span class="th time">修改时间</span>
        </div>
      </div>

      <section ref="dirScrollEl" class="body" @scroll="onDirScroll">
        <div v-if="!dirInfo" class="placeholder">
          选择两个目录（或一个目录 + 一个归档）后点击「比较」
        </div>
        <div v-else-if="!dirVisible.length" class="placeholder">
          <p>
            <b>当前过滤</b>下没有可显示的行<template v-if="dirRawRows.length">
              ：已加载的 {{ dirRawRows.length }} 行都被过滤了</template
            >。
          </p>
          <p v-if="dirDeepening" class="dim">完整清单还在建立，稍后会重新加载首层。</p>
          <p><button class="link" @click="view = 'all'">切到「全部」看这棵树</button></p>
        </div>
        <div v-else class="spacer" :style="{ height: dirSpacer }">
          <div class="window" :style="{ transform: `translateY(${dirWindowOffset})` }">
            <div
              v-for="(entry, index) in dirWindow"
              :key="dirWindowStart + index"
              class="drow"
              :class="[
                entry.status,
                {
                  minor: entry.minor,
                  focus: selected === entry.rel,
                  more: !!entry.more,
                  anchor: dirAnchor !== null && dirAnchor.rel === entry.rel,
                },
              ]"
              @click="onRowClick(entry, $event)"
              @dblclick="onRowDouble(entry)"
              @contextmenu.prevent="openCompareMenu(entry, $event)"
            >
              <div v-if="entry.more" class="moreline" :style="{ paddingLeft: `${entry.depth * 12}px` }">
                {{ entry.name }}
              </div>
              <div
                v-else
                class="side"
                data-side="left"
                :class="{ sel: hasPick(entry, 'left'), empty: entry.status === 'right_only' }"
                @click.stop="onSideClick(entry, 'left', $event)"
              >
                <span class="tw">{{ entry.is_dir && expandable.has(entry.rel) ? (dirExpanded.has(entry.rel) ? "▾" : "▸") : "" }}</span>
                <template v-if="entry.status !== 'right_only'">
                  <span class="nm" :style="{ paddingLeft: `${entry.depth * 12}px` }">
                    <span class="dot" :class="{ dir: entry.is_dir }"></span>{{ entry.name }}
                    <span v-if="entry.is_dir && entry.collapsed" class="cnt">{{ entry.collapsed }} 项</span>
                    <span v-if="entry.kind_mismatch" class="cnt">类型不同</span>
                  </span>
                  <span class="num">{{ entry.is_dir ? "" : fmtSize(entry.left_size) }}</span>
                  <span class="time" :title="fmtFullTime(entry.left_mtime)">{{ fmtTime(entry.left_mtime) }}</span>
                </template>
              </div>
              <div
                v-if="!entry.more"
                class="side"
                data-side="right"
                :class="{ sel: hasPick(entry, 'right'), empty: entry.status === 'left_only' }"
                @click.stop="onSideClick(entry, 'right', $event)"
              >
                <span class="tw"></span>
                <template v-if="entry.status !== 'left_only'">
                  <span class="nm" :style="{ paddingLeft: `${entry.depth * 12}px` }">
                    <span class="dot" :class="{ dir: entry.is_dir }"></span>{{ entry.name }}
                    <span v-if="entry.is_dir && entry.collapsed" class="cnt">{{ entry.collapsed }} 项</span>
                  </span>
                  <span class="num">{{ entry.is_dir ? "" : fmtSize(entry.right_size) }}</span>
                  <span class="time" :title="fmtFullTime(entry.right_mtime)">{{ fmtTime(entry.right_mtime) }}</span>
                </template>
              </div>
            </div>
          </div>
        </div>
      </section>

      <div v-if="peekOn" class="peek">
        <div class="pk">
          <div class="pkhead">
            <span class="pkname">{{ selectedEntry?.rel ?? "" }}</span>
            <span class="pkmeta">
              {{ peekLeft ? (peekLeft.binary ? "二进制" : peekLeft.encoding) : "" }}
            </span>
            <span v-if="peekLeft?.truncated" class="pkwarn">已截断</span>
          </div>
          <pre v-if="peekLeft && !peekLeft.binary" class="pkbody">{{ peekLeft.text }}</pre>
          <div v-else-if="peekLeft" class="pkempty">二进制内容，{{ fmtSize(peekLeft.shown) }}</div>
          <div v-else class="pkempty">{{ peekBusy ? "读取中…" : peekError || emptyNote }}</div>
        </div>
        <div class="pk">
          <div class="pkhead">
            <span class="pkname">{{ peekRight ? selectedEntry?.rel ?? "" : "" }}</span>
            <span class="pkmeta">
              {{ peekRight ? (peekRight.binary ? "二进制" : peekRight.encoding) : "" }}
            </span>
            <span v-if="peekRight?.truncated" class="pkwarn">已截断</span>
          </div>
          <pre v-if="peekRight && !peekRight.binary" class="pkbody">{{ peekRight.text }}</pre>
          <div v-else-if="peekRight" class="pkempty">二进制内容，{{ fmtSize(peekRight.shown) }}</div>
          <div v-else class="pkempty">{{ peekBusy ? "读取中…" : emptyNote }}</div>
        </div>
      </div>

      <footer class="statusbar">
        <span class="grow">
          <template v-if="opNote">{{ opNote }}</template>
          <template v-else-if="dirInfo">
            首层 {{ dirInfo.elapsed_ms }} ms · 已加载 {{ dirRawRows.length }} 行
            <template v-if="hiddenCount > 0">（{{ hiddenCount }} 行被过滤）</template>
            <template v-if="dirInfo.truncated"> · 条目过多，已截断</template>
          </template>
          <template v-else-if="busy && mode === 'dir'">扫描目录…</template>
          <template v-else>就绪</template>
        </span>
        <span v-if="dirDeepening" class="counts">
          <span class="dim">正在建立完整清单…</span>
          <button class="link" @click="cancelDirScan">取消</button>
        </span>
        <span v-else-if="busy && mode === 'dir'" class="counts">
          <button class="link" @click="cancelDirScan">取消</button>
        </span>
        <span v-if="dirInfo" class="counts">
          <b class="same">左 {{ dirInfo.left_total }} 项</b>
          <b class="mod">右 {{ dirInfo.right_total }} 项</b>
        </span>
        <span v-if="selectedEntry" class="selinfo">{{ selectedEntry.rel }}</span>
      </footer>
    </template>

    <div v-if="mkdirBox" class="overlay" @click.self="mkdirBox = null">
      <div class="dialog narrow">
        <h3>新建文件夹</h3>
        <p class="sub">
          在{{ mkdirBox.side === "left" ? "左" : "右" }}侧 ·
          {{ mkdirBox.parent || "根目录" }}
        </p>
        <input
          ref="mkdirInput"
          v-model="mkdirBox.name"
          class="renameinput"
          spellcheck="false"
          @input="mkdirError = ''"
          @keyup.enter.stop="runMkdir"
        />
        <p class="hint">只输入文件夹名；目标已存在会拒绝，不会覆盖。</p>
        <p v-if="mkdirError" class="warn">{{ mkdirError }}</p>
        <div class="buttons">
          <button @click="mkdirBox = null">取消</button>
          <button class="primary" @click="runMkdir">创建</button>
        </div>
      </div>
    </div>

    <div v-if="renameBox" class="overlay" @click.self="renameBox = null">
      <div class="dialog narrow">
        <h3>重命名</h3>
        <p class="sub">
          只改{{ renameBox.side === "left" ? "左" : "右" }}侧 · 当前 {{ renameBox.rel }}
        </p>
        <input
          ref="renameInput"
          v-model="renameBox.name"
          class="renameinput"
          spellcheck="false"
          @input="renameError = ''"
          @keyup.enter.stop="runRename"
        />
        <p class="hint">只输入新名称，不能包含 / 或 \；目标已存在会拒绝，不会覆盖。</p>
        <p v-if="renameError" class="warn">{{ renameError }}</p>
        <div class="buttons">
          <button @click="renameBox = null">取消</button>
          <button class="primary" @click="runRename">重命名</button>
        </div>
      </div>
    </div>

    <div v-if="fileCopyConfirm" class="overlay" @click.self="fileCopyConfirm = null">
      <div class="dialog narrow">
        <h3>确认复制文件内容</h3>
        <p class="path">
          {{ fileName(fileCopyConfirm === "l2r" ? rightPath : leftPath) }}
        </p>
        <p class="warn">
          将用{{ fileCopyConfirm === "l2r" ? "左" : "右" }}侧文件的全部内容覆盖这个文件，<b>原内容会丢失</b>。
        </p>
        <div class="buttons">
          <button @click="fileCopyConfirm = null">取消</button>
          <button class="danger" @click="runFileCopy">覆盖</button>
        </div>
      </div>
    </div>

    <div v-if="confirmBox" class="overlay" @click.self="confirmBox = null">
      <div class="dialog narrow">
        <h3>{{ confirmBox.kind === "delete" ? "确认删除" : confirmBox.kind === "move" ? "确认移动" : "确认复制" }}</h3>
        <p class="path">
          {{ confirmBox.targets.length === 1
            ? confirmBox.targets[0].rel
            : `${confirmBox.targets.length} 项：${confirmBox.targets
                .slice(0, 3)
                .map((target) => target.rel)
                .join("、")}${confirmBox.targets.length > 3 ? " …" : ""}` }}
        </p>
        <p class="warn">
          <template v-if="confirmBox.kind === 'delete'">
            <template v-if="deleteToTrash">
              将从 {{ confirmTargets() }} 删除，并默认移入系统<b>回收站</b>，需要时可由你自行恢复。目录会连同整棵子树一起移入。
            </template>
            <template v-else>
              将从 {{ confirmTargets() }} <b>永久删除</b>，不进入回收站，不可恢复。目录会连同整棵子树一起删除。
            </template>
          </template>
          <template v-else-if="confirmBox.kind === 'copy'">
            <template v-if="copyTouchesArchive">
              目标归档里已有同名目录：会先移除这棵子树再写入，归档中独有的成员会丢失。
            </template>
            <template v-else>
              目标里已有同名目录：会合并到现有目录并覆盖同名文件，目标中独有的文件会保留。
            </template>
          </template>
          <template v-else>
            将从 {{ confirmTargets() }}。移动等于复制后删除源侧，<b>不可恢复</b>。
          </template>
        </p>
        <label v-if="confirmBox.kind === 'delete'" class="trashline">
          <input v-model="deleteToTrash" type="checkbox" />
          移入回收站（默认）
        </label>
        <p v-if="confirmBox.kind === 'delete' && deleteTouchesArchive" class="warn sub">
          选中的归档成员无法单独放入回收站：会直接重写 zip 容器，rar / 7z 成员仍不可删。
        </p>
        <div class="buttons">
          <button @click="confirmBox = null">取消</button>
          <button
            class="danger"
            @click="
              confirmBox.kind === 'delete'
                ? runDelete()
                : confirmBox.kind === 'move'
                  ? runMove()
                  : runCopy()
            "
          >
            确认
          </button>
        </div>
      </div>
    </div>
    </div>
  </div>
</template>
