<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";

type Tag = "equal" | "insert" | "delete" | "replace";
type DirStatus = "same" | "left_only" | "right_only" | "different";
type Mode = "file" | "dir";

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

interface Summary {
  left: FileInfo;
  right: FileInfo;
  stats: Stats;
  total_rows: number;
  first_diff_row: number | null;
  hunk_count: number;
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
  collapsed: number;
  kind_mismatch: boolean;
  minor: boolean;
}

interface DirStats {
  same: number;
  different: number;
  left_only: number;
  right_only: number;
  minor: number;
}

interface DirReport {
  entries: DirEntry[];
  stats: DirStats;
  elapsed_ms: number;
  truncated: boolean;
  errors: number;
  left_label: string;
  right_label: string;
}

interface Preview {
  rel: string;
  binary: boolean;
  encoding: string;
  truncated: boolean;
  shown: number;
  text: string;
}

interface SyncAction {
  rel: string;
  is_dir: boolean;
  state: "create" | "overwrite" | "skip";
  bytes: number;
  subtree: number;
  note: string;
}

interface SyncPlan {
  actions: SyncAction[];
  creates: number;
  overwrites: number;
  skipped: number;
  dirs: number;
  bytes: number;
  from: string;
  to: string;
}

interface OpResult {
  copied_files: number;
  created_dirs: number;
  bytes: number;
  errors: string[];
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

const VIEW_MENU: { key: ViewKey; label: string }[] = [
  { key: "diff", label: "显示差异" },
  { key: "diff_no_orphan", label: "显示差异（不含孤立项）" },
  { key: "orphan", label: "显示孤立项" },
  { key: "left_newer", label: "显示左侧较新" },
  { key: "right_newer", label: "显示右侧较新" },
  { key: "left_newer_orphan", label: "显示左侧较新 + 左侧孤立" },
  { key: "right_newer_orphan", label: "显示右侧较新 + 右侧孤立" },
  { key: "left_orphan", label: "显示左侧孤立" },
  { key: "right_orphan", label: "显示右侧孤立" },
];

const VIEW_LABEL: Record<ViewKey, string> = {
  all: "全部",
  diff: "显示差异",
  diff_no_orphan: "差异（不含孤立项）",
  orphan: "孤立项",
  left_newer: "左侧较新",
  right_newer: "右侧较新",
  left_newer_orphan: "左侧较新 + 左侧孤立",
  right_newer_orphan: "右侧较新 + 右侧孤立",
  left_orphan: "左侧孤立",
  right_orphan: "右侧孤立",
  same: "相同",
  structure: "仅结构",
  minor: "次要差异",
};

const ROW_H = 20;
const DIR_ROW_H = 22;
const OVERSCAN = 8;
const ARCHIVE_EXT = /\.(zip|jar|war|apk|docx|xlsx|pptx|rar|7z)$/i;

const mode = ref<Mode>("file");
const leftPath = ref("");
const rightPath = ref("");
const summary = ref<Summary | null>(null);
const rows = ref<Row[]>([]);
const error = ref("");
const busy = ref(false);

const scrollEl = ref<HTMLElement | null>(null);
const scrollTop = ref(0);
const viewportH = ref(600);
const windowStart = ref(0);

const dirReport = ref<DirReport | null>(null);
const dirCollapsed = ref<Set<string>>(new Set());
const dirScrollEl = ref<HTMLElement | null>(null);
const dirScrollTop = ref(0);
const dirViewportH = ref(600);

const view = ref<ViewKey>("diff");
const menuOpen = ref(false);
const filterText = ref("");
const selected = ref<string | null>(null);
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

const planData = ref<SyncPlan | null>(null);
const syncDir = ref<"l2r" | "r2l">("l2r");
const syncBusy = ref(false);
const opNote = ref("");

const confirmBox = ref<{
  kind: "delete" | "move";
  rel: string;
  dir: "l2r" | "r2l";
  sides: ("left" | "right")[];
} | null>(null);

const canCompare = computed(() => !!leftPath.value && !!rightPath.value);
const totalRows = computed(() => summary.value?.total_rows ?? 0);
const spacerHeight = computed(() => `${totalRows.value * ROW_H}px`);
const windowOffset = computed(() => `${windowStart.value * ROW_H}px`);

const isDiffView = computed(
  () => view.value !== "all" && view.value !== "same" && view.value !== "structure" && view.value !== "minor",
);

/** Directories that still have visible children and can be collapsed. */
const expandable = computed(() => {
  const set = new Set<string>();
  const list = dirReport.value?.entries ?? [];
  for (let i = 0; i + 1 < list.length; i++) {
    if (list[i].is_dir && list[i + 1].depth > list[i].depth) set.add(list[i].rel);
  }
  return set;
});

function globToRegex(glob: string): RegExp {
  const escaped = glob.replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".");
  return new RegExp(`^${escaped}$`, "i");
}

interface Term {
  exclude: boolean;
  re: RegExp;
}

const filterTerms = computed<Term[]>(() =>
  filterText.value
    .split(/\s+/)
    .filter(Boolean)
    .map((raw) =>
      raw.startsWith("-")
        ? { exclude: true, re: globToRegex(raw.slice(1)) }
        : { exclude: false, re: globToRegex(raw) },
    ),
);

function excluded(name: string): boolean {
  return filterTerms.value.some((term) => term.exclude && term.re.test(name));
}

function namePasses(name: string): boolean {
  const terms = filterTerms.value;
  if (!terms.length) return true;
  if (terms.some((term) => term.exclude && term.re.test(name))) return false;
  const includes = terms.filter((term) => !term.exclude);
  if (!includes.length) return true;
  return includes.some((term) => term.re.test(name));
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
      return entry.status !== "same" || entry.minor;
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

/**
 * Rows to paint. A row survives when it matches the view and the name filter,
 * and every ancestor of a survivor stays as context so the tree keeps its shape.
 */
const keepFlags = computed<boolean[]>(() => {
  const list = dirReport.value?.entries ?? [];
  const keep = new Array<boolean>(list.length).fill(false);
  if (!list.length) return keep;
  const indexByRel = new Map(list.map((entry, index) => [entry.rel, index]));

  let hiddenBelow = Number.POSITIVE_INFINITY;
  for (let i = 0; i < list.length; i++) {
    const entry = list[i];
    // Leave any excluded subtree once we are back at its level or above.
    if (entry.depth < hiddenBelow) hiddenBelow = Number.POSITIVE_INFINITY;
    if (hiddenBelow !== Number.POSITIVE_INFINITY) continue;
    if (entry.is_dir && excluded(entry.name)) {
      hiddenBelow = entry.depth;
      continue;
    }
    if (!namePasses(entry.name)) continue;
    if (!matchesView(entry)) continue;
    keep[i] = true;
  }

  for (let i = 0; i < list.length; i++) {
    if (!keep[i]) continue;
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
  const list = dirReport.value?.entries ?? [];
  const keep = keepFlags.value;
  const out: DirEntry[] = [];
  let skipDeeperThan = -1;
  for (let i = 0; i < list.length; i++) {
    const entry = list[i];
    if (skipDeeperThan >= 0 && entry.depth > skipDeeperThan) continue;
    skipDeeperThan = -1;
    if (!keep[i]) continue;
    out.push(entry);
    if (entry.is_dir && expandable.value.has(entry.rel) && dirCollapsed.value.has(entry.rel)) {
      skipDeeperThan = entry.depth;
    }
  }
  return out;
});

const hiddenCount = computed(
  () => (dirReport.value?.entries.length ?? 0) - dirVisible.value.length,
);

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
  () => dirReport.value?.entries.find((entry) => entry.rel === selected.value) ?? null,
);

let ticking = false;

function switchMode(next: Mode) {
  if (mode.value === next) return;
  mode.value = next;
  error.value = "";
  summary.value = null;
  rows.value = [];
  dirReport.value = null;
  dirCollapsed.value = new Set();
  selected.value = null;
}

async function pick(side: "left" | "right", kind: "file" | "dir" | "archive") {
  try {
    const selectedPath = await open({
      multiple: false,
      directory: kind === "dir",
      title: kind === "dir" ? "选择目录" : kind === "archive" ? "选择归档" : "选择文件",
    });
    if (typeof selectedPath === "string") {
      if (side === "left") leftPath.value = selectedPath;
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
  dirReport.value = null;
  selected.value = null;
}

async function compare() {
  if (!canCompare.value) return;
  busy.value = true;
  error.value = "";
  try {
    if (mode.value === "dir") {
      const report = await invoke<DirReport>("compare_dirs", {
        left: leftPath.value,
        right: rightPath.value,
      });
      dirReport.value = report;
      dirCollapsed.value = new Set();
      selected.value = null;
      await nextTick();
      if (dirScrollEl.value) {
        dirScrollEl.value.scrollTop = 0;
        dirScrollTop.value = 0;
        dirViewportH.value = dirScrollEl.value.clientHeight;
      }
      // Land on the first row that actually differs (a file, so Peek has something
      // to show), the way a person scans.
      const first =
        dirVisible.value.find((entry) => entry.status !== "same" && !entry.is_dir) ??
        dirVisible.value.find((entry) => entry.status !== "same") ??
        dirVisible.value[0] ??
        null;
      if (first) {
        selected.value = first.rel;
        scrollToRow(dirVisible.value.indexOf(first));
      }
      void loadPreview();
      return;
    }

    summary.value = await invoke<Summary>("compare_files", {
      left: leftPath.value,
      right: rightPath.value,
    });
    rows.value = [];
    windowStart.value = 0;

    const target = summary.value.first_diff_row ?? 0;
    await nextTick();
    if (scrollEl.value) {
      scrollEl.value.scrollTop = Math.max(0, target * ROW_H - 60);
      scrollTop.value = scrollEl.value.scrollTop;
      viewportH.value = scrollEl.value.clientHeight;
    }
    await fetchWindow(true);
  } catch (err) {
    summary.value = null;
    rows.value = [];
    dirReport.value = null;
    error.value = String(err);
  } finally {
    busy.value = false;
  }
}

async function fetchWindow(force = false) {
  const current = summary.value;
  if (!current || current.total_rows === 0) {
    rows.value = [];
    return;
  }
  const first = Math.max(0, Math.floor(scrollTop.value / ROW_H) - OVERSCAN);
  const count = Math.ceil(viewportH.value / ROW_H) + OVERSCAN * 2;

  if (!force && first === windowStart.value && rows.value.length > 0) return;

  windowStart.value = first;
  try {
    rows.value = await invoke<Row[]>("get_rows", { start: first, count });
  } catch (err) {
    error.value = String(err);
  }
}

function onScroll(event: Event) {
  const el = event.target as HTMLElement;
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

function toggleDir(rel: string) {
  const next = new Set(dirCollapsed.value);
  if (next.has(rel)) next.delete(rel);
  else next.add(rel);
  dirCollapsed.value = next;
}

async function jumpToFirst() {
  const current = summary.value;
  if (!current || current.first_diff_row === null) return;
  if (!scrollEl.value) return;
  scrollEl.value.scrollTop = Math.max(0, current.first_diff_row * ROW_H - 60);
  scrollTop.value = scrollEl.value.scrollTop;
  await fetchWindow(true);
}

function setView(next: ViewKey) {
  view.value = next;
  menuOpen.value = false;
  selected.value = null;
  if (dirScrollEl.value) {
    dirScrollEl.value.scrollTop = 0;
    dirScrollTop.value = 0;
  }
}

function expandAll() {
  dirCollapsed.value = new Set();
}

function collapseAll() {
  const next = new Set<string>();
  for (const entry of dirReport.value?.entries ?? []) {
    if (entry.is_dir && expandable.value.has(entry.rel)) next.add(entry.rel);
  }
  dirCollapsed.value = next;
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
  selected.value = list[next].rel;
  scrollToRow(next);
}

function onKey(event: KeyboardEvent) {
  if (mode.value !== "dir") return;
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    moveSelection(event.key === "ArrowDown" ? 1 : -1);
  } else if (event.key === "Delete") {
    if (!selected.value || confirmBox.value) return;
    event.preventDefault();
    askDelete();
  } else if (event.key === "Enter") {
    const entry = selectedEntry.value;
    if (entry?.is_dir && expandable.value.has(entry.rel)) toggleDir(entry.rel);
  }
}

function joinPath(base: string, rel: string): string {
  const sep = base.includes("\\") ? "\\" : "/";
  return `${base.replace(/[\\/]+$/, "")}${sep}${rel.split("/").join(sep)}`;
}

/** Both sides must be plain folders before a row can be opened as a file pair. */
const canOpenPairs = computed(
  () => !ARCHIVE_EXT.test(leftPath.value) && !ARCHIVE_EXT.test(rightPath.value),
);

async function openPair(entry: DirEntry) {
  if (!canOpenPairs.value || entry.is_dir) return;
  mode.value = "file";
  leftPath.value = joinPath(leftPath.value, entry.rel);
  rightPath.value = joinPath(rightPath.value, entry.rel);
  await compare();
}

function onRowClick(entry: DirEntry) {
  selected.value = entry.rel;
  if (entry.is_dir && expandable.value.has(entry.rel)) toggleDir(entry.rel);
}

function onRowDouble(entry: DirEntry) {
  if (entry.is_dir) return;
  void openPair(entry);
}

function toggleTheme() {
  light.value = !light.value;
}

// ---------------------------------------------------------------- peek

let peekToken = 0;

const bothPlainDirs = computed(
  () => !ARCHIVE_EXT.test(leftPath.value) && !ARCHIVE_EXT.test(rightPath.value),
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
watch([selected, peekOn, dirReport], () => {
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

async function afterMutation(keepRel: string | null) {
  await compare();
  if (keepRel && dirReport.value?.entries.some((entry) => entry.rel === keepRel)) {
    selected.value = keepRel;
  }
  await loadPreview();
}

function requestSync(dir: "l2r" | "r2l") {
  if (!bothPlainDirs.value) {
    error.value = "同步需要两侧都是真实目录；归档是只读的";
    return;
  }
  syncDir.value = dir;
  void invoke<SyncPlan>("sync_plan", {
    left: leftPath.value,
    right: rightPath.value,
    direction: dir,
  })
    .then((next) => (planData.value = next))
    .catch((err) => (error.value = String(err)));
}

async function runSync() {
  if (!planData.value) return;
  syncBusy.value = true;
  error.value = "";
  try {
    const result = await invoke<OpResult>("sync_apply", {
      left: leftPath.value,
      right: rightPath.value,
      direction: syncDir.value,
    });
    planData.value = null;
    reportOp("已同步", result);
    await afterMutation(selected.value);
  } catch (err) {
    error.value = String(err);
  } finally {
    syncBusy.value = false;
  }
}

function askDelete() {
  const entry = selectedEntry.value;
  if (!entry) return;
  const sides: ("left" | "right")[] = [];
  if (sideHas(entry, "left")) sides.push("left");
  if (sideHas(entry, "right")) sides.push("right");
  confirmBox.value = { kind: "delete", rel: entry.rel, dir: "l2r", sides };
}

async function runDelete() {
  const box = confirmBox.value;
  if (!box) return;
  confirmBox.value = null;
  error.value = "";
  try {
    let last: OpResult | null = null;
    for (const side of box.sides) {
      const base = side === "left" ? leftPath.value : rightPath.value;
      last = await invoke<OpResult>("row_delete", { base, rel: box.rel });
    }
    if (last) reportOp("已删除", last);
    await afterMutation(null);
  } catch (err) {
    error.value = String(err);
  }
}

async function doCopy(dir: "l2r" | "r2l") {
  const entry = selectedEntry.value;
  if (!entry) return;
  error.value = "";
  const from = dir === "l2r" ? leftPath.value : rightPath.value;
  const to = dir === "l2r" ? rightPath.value : leftPath.value;
  try {
    const result = await invoke<OpResult>("row_copy", { from, to, rel: entry.rel });
    reportOp(`已复制${dir === "l2r" ? "到右侧" : "到左侧"}`, result);
    await afterMutation(entry.rel);
  } catch (err) {
    error.value = String(err);
  }
}

function askMove(dir: "l2r" | "r2l") {
  const entry = selectedEntry.value;
  if (!entry) return;
  confirmBox.value = { kind: "move", rel: entry.rel, dir, sides: [] };
}

async function runMove() {
  const box = confirmBox.value;
  if (!box) return;
  confirmBox.value = null;
  error.value = "";
  const from = box.dir === "l2r" ? leftPath.value : rightPath.value;
  const to = box.dir === "l2r" ? rightPath.value : leftPath.value;
  try {
    const result = await invoke<OpResult>("row_move", { from, to, rel: box.rel });
    reportOp(`已移动到${box.dir === "l2r" ? "右侧" : "左侧"}`, result);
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
  return box.sides.map((side) => (side === "left" ? "左侧" : "右侧")).join(" 与 ") || "无";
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

onMounted(async () => {
  if (scrollEl.value) viewportH.value = scrollEl.value.clientHeight;
  if (dirScrollEl.value) dirViewportH.value = dirScrollEl.value.clientHeight;
  window.addEventListener("keydown", onKey);
  window.addEventListener("click", () => (menuOpen.value = false));

  // Paths passed on the command line open straight into a comparison; folders
  // and archives land in directory mode.
  const pending = await invoke<{ left: string; right: string; dir_mode: boolean } | null>(
    "take_pending_pair",
  );
  if (pending) {
    mode.value = pending.dir_mode ? "dir" : "file";
    leftPath.value = pending.left;
    rightPath.value = pending.right;
    await compare();
  }
});
</script>

<template>
  <div class="app" :class="{ light }">
    <header class="topbar">
      <span class="brand">fcmp</span>

      <div class="seg">
        <button :class="{ on: mode === 'file' }" @click="switchMode('file')">文件</button>
        <button :class="{ on: mode === 'dir' }" @click="switchMode('dir')">目录</button>
      </div>

      <div v-if="mode === 'dir'" class="seg views">
        <button :class="{ on: view === 'all' }" @click="setView('all')">全部</button>
        <div class="split">
          <button :class="{ on: isDiffView }" @click="setView('diff')">差异</button>
          <button
            class="caret"
            :class="{ on: isDiffView }"
            title="查看模式"
            @click.stop="menuOpen = !menuOpen"
          >▾</button>
          <div v-if="menuOpen" class="menu" @click.stop>
            <button
              v-for="item in VIEW_MENU"
              :key="item.key"
              :class="{ active: view === item.key }"
              @click="setView(item.key)"
            >{{ item.label }}</button>
          </div>
        </div>
        <button :class="{ on: view === 'same' }" @click="setView('same')">相同</button>
        <button :class="{ on: view === 'structure' }" @click="setView('structure')">结构</button>
        <button :class="{ on: view === 'minor' }" @click="setView('minor')">次要</button>
      </div>

      <div class="grow"></div>

      <div v-if="mode === 'dir'" class="filterbox">
        <span class="fl">过滤</span>
        <input
          v-model="filterText"
          placeholder="-*.pyc -node_modules"
          spellcheck="false"
        />
        <button v-if="filterText" class="clear" title="清空过滤" @click="filterText = ''">✕</button>
      </div>

      <button
        v-if="mode === 'dir'"
        class="iconbtn"
        title="全部展开"
        @click="expandAll"
      >⊞</button>
      <button
        v-if="mode === 'dir'"
        class="iconbtn"
        title="全部折叠"
        @click="collapseAll"
      >⊟</button>
      <button class="iconbtn" title="交换左右" @click="swap">⇄</button>
      <button class="iconbtn" title="重新比较" :disabled="!canCompare || busy" @click="compare">⟳</button>
      <template v-if="mode === 'dir'">
        <button
          class="iconbtn wide"
          title="把左侧缺失与更新的内容补到右侧（不删除任何东西）"
          :disabled="!dirReport || !bothPlainDirs"
          @click="requestSync('l2r')"
        >→ 同步</button>
        <button
          class="iconbtn wide"
          title="把右侧缺失与更新的内容补到左侧（不删除任何东西）"
          :disabled="!dirReport || !bothPlainDirs"
          @click="requestSync('r2l')"
        >← 同步</button>
      </template>
      <button class="iconbtn" title="切换深浅色" @click="toggleTheme">{{ light ? "☾" : "☀" }}</button>
    </header>

    <div class="pathbar">
      <div class="side">
        <span class="tag">左</span>
        <input v-model="leftPath" placeholder="目录、归档或文件…" spellcheck="false" @keyup.enter="compare" />
        <button class="iconbtn" title="选择目录" @click="pick('left', 'dir')">📁</button>
        <button class="iconbtn" title="选择归档" @click="pick('left', 'archive')">🗜</button>
      </div>
      <div class="side">
        <span class="tag">右</span>
        <input v-model="rightPath" placeholder="目录、归档或文件…" spellcheck="false" @keyup.enter="compare" />
        <button class="iconbtn" title="选择目录" @click="pick('right', 'dir')">📁</button>
        <button class="iconbtn" title="选择归档" @click="pick('right', 'archive')">🗜</button>
      </div>
    </div>

    <div v-if="mode === 'dir' && selectedEntry" class="actionbar">
      <span class="sel" :title="selectedEntry.rel">选中 <b>{{ selectedEntry.rel }}</b></span>
      <button @click="doCopy('l2r')">复制 →</button>
      <button @click="askMove('l2r')">移动 →</button>
      <button @click="doCopy('r2l')">← 复制</button>
      <button @click="askMove('r2l')">← 移动</button>
      <button class="danger" title="删除两侧副本（目录连子树）" @click="askDelete">删除 Del</button>
      <span class="grow"></span>
      <button :class="{ on: peekOn }" title="底部实时预览所选文件" @click="togglePeek">预览</button>
    </div>

    <p v-if="error" class="error">{{ error }}</p>

    <template v-if="mode === 'file'">
      <section v-if="summary" class="meta">
        <span class="dim">{{ summary.left.encoding }} · {{ summary.left.eol }} · {{ summary.left.lines }} 行</span>
        <span class="dim">→</span>
        <span class="dim">{{ summary.right.encoding }} · {{ summary.right.eol }} · {{ summary.right.lines }} 行</span>
        <span class="grow"></span>
        <span class="stats">
          <b class="add">+{{ summary.stats.added }}</b>
          <b class="del">-{{ summary.stats.removed }}</b>
          <b class="mod">{{ summary.stats.changed }} 处修改</b>
          <b v-if="summary.hunk_count === 0" class="same">内容一致</b>
        </span>
        <button v-if="summary.first_diff_row !== null" class="link" @click="jumpToFirst">
          跳到首处差异
        </button>
      </section>

      <section ref="scrollEl" class="body" @scroll="onScroll">
        <div v-if="!summary" class="placeholder">选择两个文件后点击「比较」</div>
        <div v-else class="spacer" :style="{ height: spacerHeight }">
          <div class="window" :style="{ transform: `translateY(${windowOffset})` }">
            <div
              v-for="(row, index) in rows"
              :key="windowStart + index"
              class="pane-row"
              :class="row.tag"
            >
              <div class="cell" :class="{ empty: row.ln === null, changed: row.tag === 'delete' || row.tag === 'replace' }">
                <span class="ln">{{ row.ln ?? "" }}</span>
                <span class="mark">{{ row.tag === "delete" || row.tag === "replace" ? "-" : " " }}</span>
                <span class="text"><span
                  v-for="(seg, i) in row.lsl"
                  :key="i"
                  :class="{ chg: seg.changed }"
                >{{ seg.text }}</span><template v-if="!row.lsl?.length">{{ row.lt }}</template></span>
              </div>
              <div class="cell" :class="{ empty: row.rn === null, changed: row.tag === 'insert' || row.tag === 'replace' }">
                <span class="ln">{{ row.rn ?? "" }}</span>
                <span class="mark">{{ row.tag === "insert" || row.tag === "replace" ? "+" : " " }}</span>
                <span class="text"><span
                  v-for="(seg, i) in row.rsl"
                  :key="i"
                  :class="{ chg: seg.changed }"
                >{{ seg.text }}</span><template v-if="!row.rsl?.length">{{ row.rt }}</template></span>
              </div>
            </div>
          </div>
        </div>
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
        <div v-if="!dirReport" class="placeholder">
          选择两个目录（或一个目录 + 一个归档）后点击「比较」
        </div>
        <div v-else class="spacer" :style="{ height: dirSpacer }">
          <div class="window" :style="{ transform: `translateY(${dirWindowOffset})` }">
            <div
              v-for="(entry, index) in dirWindow"
              :key="dirWindowStart + index"
              class="drow"
              :class="[entry.status, { minor: entry.minor, sel: selected === entry.rel }]"
              @click="onRowClick(entry)"
              @dblclick="onRowDouble(entry)"
            >
              <div class="side">
                <span class="tw">{{ entry.is_dir && expandable.has(entry.rel) ? (dirCollapsed.has(entry.rel) ? "▸" : "▾") : "" }}</span>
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
              <div class="side">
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
          <template v-else-if="dirReport">
            {{ dirReport.elapsed_ms }} ms · {{ VIEW_LABEL[view] }} · 显示 {{ dirVisible.length }} / {{ dirReport.entries.length }} 行
            <template v-if="hiddenCount > 0">（{{ hiddenCount }} 行被隐藏）</template>
            <template v-if="dirReport.truncated"> · 条目过多，已截断</template>
            <template v-if="dirReport.errors"> · {{ dirReport.errors }} 个读取错误</template>
          </template>
          <template v-else>就绪</template>
        </span>
        <span v-if="dirReport" class="counts">
          <b class="same">{{ dirReport.stats.same }} 一致</b>
          <b class="mod">{{ dirReport.stats.different }} 不同</b>
          <b class="del">{{ dirReport.stats.left_only }} 仅左</b>
          <b class="add">{{ dirReport.stats.right_only }} 仅右</b>
          <b v-if="dirReport.stats.minor" class="minor">{{ dirReport.stats.minor }} 次要</b>
        </span>
        <span v-if="selectedEntry" class="selinfo">{{ selectedEntry.rel }}</span>
      </footer>
    </template>

    <div v-if="planData" class="overlay" @click.self="planData = null">
      <div class="dialog">
        <h3>同步预览 · {{ syncDir === "l2r" ? "左 → 右" : "右 → 左" }}</h3>
        <p class="sub">{{ planData.from }} → {{ planData.to }}</p>
        <div class="counts">
          新建 {{ planData.creates }} · 覆盖 {{ planData.overwrites }} · 目录 {{ planData.dirs }} · 跳过
          {{ planData.skipped }} · 约 {{ fmtSize(planData.bytes) }}
        </div>
        <div class="list">
          <div
            v-for="action in planData.actions.slice(0, 200)"
            :key="action.rel + action.state"
            class="arow"
            :class="action.state"
          >
            <span class="st">{{ action.state === "create" ? "+" : action.state === "overwrite" ? "±" : "·" }}</span>
            <span class="r">{{ action.rel }}</span>
            <span class="note">{{ action.note }}</span>
          </div>
          <div v-if="planData.actions.length > 200" class="more">
            还有 {{ planData.actions.length - 200 }} 项未显示
          </div>
          <div v-if="!planData.actions.length" class="more">目标侧已经是最新的，无需操作</div>
        </div>
        <p class="hint">不会删除任何文件：只在目标侧新建与覆盖。</p>
        <div class="buttons">
          <button @click="planData = null">取消</button>
          <button class="primary" :disabled="syncBusy || !planData.actions.length" @click="runSync">
            {{ syncBusy ? "同步中…" : "执行" }}
          </button>
        </div>
      </div>
    </div>

    <div v-if="confirmBox" class="overlay" @click.self="confirmBox = null">
      <div class="dialog narrow">
        <h3>{{ confirmBox.kind === "delete" ? "确认删除" : "确认移动" }}</h3>
        <p class="path">{{ confirmBox.rel }}</p>
        <p class="warn">
          <template v-if="confirmBox.kind === 'delete'">
            将从 {{ confirmTargets() }} 删除。目录会连同整棵子树删除，<b>不可恢复</b>。
          </template>
          <template v-else>
            将从 {{ confirmTargets() }}。移动等于复制后删除源侧，<b>不可恢复</b>。
          </template>
        </p>
        <div class="buttons">
          <button @click="confirmBox = null">取消</button>
          <button class="danger" @click="confirmBox.kind === 'delete' ? runDelete() : runMove()">
            确认
          </button>
        </div>
      </div>
    </div>
  </div>
</template>
