<script setup lang="ts">
import { computed, nextTick, onMounted, ref } from "vue";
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
  collapsed: number;
  kind_mismatch: boolean;
}

interface DirReport {
  entries: DirEntry[];
  stats: { same: number; different: number; left_only: number; right_only: number };
  elapsed_ms: number;
  truncated: boolean;
  errors: number;
  left_label: string;
  right_label: string;
}

const ROW_H = 20;
const DIR_ROW_H = 24;
const OVERSCAN = 8;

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

const canCompare = computed(() => !!leftPath.value && !!rightPath.value);
const totalRows = computed(() => summary.value?.total_rows ?? 0);
const spacerHeight = computed(() => `${totalRows.value * ROW_H}px`);
const windowOffset = computed(() => `${windowStart.value * ROW_H}px`);

/** Directories that still have visible children and can be collapsed. */
const expandable = computed(() => {
  const set = new Set<string>();
  const list = dirReport.value?.entries ?? [];
  for (let i = 0; i + 1 < list.length; i++) {
    if (list[i].is_dir && list[i + 1].depth > list[i].depth) set.add(list[i].rel);
  }
  return set;
});

const dirVisible = computed(() => {
  const list = dirReport.value?.entries ?? [];
  const out: DirEntry[] = [];
  let skipDeeperThan = -1;
  for (const entry of list) {
    if (skipDeeperThan >= 0 && entry.depth > skipDeeperThan) continue;
    skipDeeperThan = -1;
    out.push(entry);
    if (entry.is_dir && expandable.value.has(entry.rel) && dirCollapsed.value.has(entry.rel)) {
      skipDeeperThan = entry.depth;
    }
  }
  return out;
});

const dirSpacer = computed(() => `${dirVisible.value.length * DIR_ROW_H}px`);
const dirWindowStart = computed(() =>
  Math.max(0, Math.floor(dirScrollTop.value / DIR_ROW_H) - OVERSCAN),
);
const dirWindowOffset = computed(() => `${dirWindowStart.value * DIR_ROW_H}px`);
const dirWindow = computed(() => {
  const count = Math.ceil(dirViewportH.value / DIR_ROW_H) + OVERSCAN * 2;
  return dirVisible.value.slice(dirWindowStart.value, dirWindowStart.value + count);
});

let ticking = false;

function switchMode(next: Mode) {
  if (mode.value === next) return;
  mode.value = next;
  error.value = "";
  summary.value = null;
  rows.value = [];
  dirReport.value = null;
  dirCollapsed.value = new Set();
}

async function pick(side: "left" | "right", kind: "file" | "dir" | "archive") {
  try {
    const selected = await open({
      multiple: false,
      directory: kind === "dir",
      title: kind === "dir" ? "选择目录" : kind === "archive" ? "选择归档" : "选择文件",
    });
    if (typeof selected === "string") {
      if (side === "left") leftPath.value = selected;
      else rightPath.value = selected;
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
      await nextTick();
      if (dirScrollEl.value) {
        dirScrollEl.value.scrollTop = 0;
        dirScrollTop.value = 0;
        dirViewportH.value = dirScrollEl.value.clientHeight;
      }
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

function fmtSize(value: number | null): string {
  if (value === null) return "";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let size = value;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  return `${unit === 0 ? size : size.toFixed(1)} ${units[unit]}`;
}

function dirBadge(status: DirStatus): string {
  return { same: "一致", left_only: "仅左", right_only: "仅右", different: "不同" }[status];
}

function dirNote(entry: DirEntry): string {
  if (entry.kind_mismatch) return "类型不一致";
  if (entry.is_dir && entry.collapsed > 0) {
    return entry.status === "same" ? `${entry.collapsed} 项一致` : `${entry.collapsed} 项`;
  }
  if (entry.is_dir) return "";
  if (entry.left_size !== null && entry.right_size !== null) {
    if (entry.status === "different") return `${fmtSize(entry.left_size)} → ${fmtSize(entry.right_size)}`;
    return fmtSize(entry.left_size);
  }
  return fmtSize(entry.left_size ?? entry.right_size);
}

onMounted(async () => {
  if (scrollEl.value) viewportH.value = scrollEl.value.clientHeight;
  if (dirScrollEl.value) dirViewportH.value = dirScrollEl.value.clientHeight;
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
  <div class="app">
    <header class="toolbar">
      <div class="modes">
        <button :class="{ active: mode === 'file' }" @click="switchMode('file')">文件</button>
        <button :class="{ active: mode === 'dir' }" @click="switchMode('dir')">目录</button>
      </div>

      <div class="picker">
        <label>左</label>
        <button class="path" title="选择左侧" @click="pick('left', mode === 'dir' ? 'dir' : 'file')">
          {{ leftPath || (mode === "dir" ? "选择目录或归档…" : "选择文件…") }}
        </button>
        <template v-if="mode === 'dir'">
          <button class="mini" title="选择目录" @click="pick('left', 'dir')">目录</button>
          <button class="mini" title="选择 zip 等归档" @click="pick('left', 'archive')">归档</button>
        </template>
      </div>

      <button title="交换左右" @click="swap">⇄</button>

      <div class="picker">
        <label>右</label>
        <button class="path" title="选择右侧" @click="pick('right', mode === 'dir' ? 'dir' : 'file')">
          {{ rightPath || (mode === "dir" ? "选择目录或归档…" : "选择文件…") }}
        </button>
        <template v-if="mode === 'dir'">
          <button class="mini" title="选择目录" @click="pick('right', 'dir')">目录</button>
          <button class="mini" title="选择 zip 等归档" @click="pick('right', 'archive')">归档</button>
        </template>
      </div>

      <button class="primary" :disabled="!canCompare || busy" @click="compare">
        {{ busy ? "比较中…" : "比较" }}
      </button>
    </header>

    <p v-if="error" class="error">{{ error }}</p>

    <section v-if="mode === 'file' && summary" class="meta">
      <span>{{ summary.left.encoding }} · {{ summary.left.eol }} · {{ summary.left.lines }} 行</span>
      <span>→</span>
      <span>{{ summary.right.encoding }} · {{ summary.right.eol }} · {{ summary.right.lines }} 行</span>
      <span class="stats">
        <b class="add">+{{ summary.stats.added }}</b>
        <b class="del">-{{ summary.stats.removed }}</b>
        <b>{{ summary.stats.changed }} 处修改</b>
        <b v-if="summary.hunk_count === 0" class="same">内容一致</b>
      </span>
      <button v-if="summary.first_diff_row !== null" class="jump" @click="jumpToFirst">
        跳到首处差异
      </button>
    </section>

    <section v-if="mode === 'dir' && dirReport" class="meta">
      <span>{{ dirReport.elapsed_ms }} ms</span>
      <span class="stats">
        <b class="same">{{ dirReport.stats.same }} 一致</b>
        <b class="mod">{{ dirReport.stats.different }} 不同</b>
        <b class="del">{{ dirReport.stats.left_only }} 仅左</b>
        <b class="add">{{ dirReport.stats.right_only }} 仅右</b>
      </span>
      <span v-if="dirReport.truncated" class="warn">条目过多，已截断</span>
      <span class="muted">{{ dirVisible.length }} 行</span>
    </section>

    <section
      v-if="mode === 'file'"
      ref="scrollEl"
      class="body"
      @scroll="onScroll"
    >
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

    <section
      v-else
      ref="dirScrollEl"
      class="body"
      @scroll="onDirScroll"
    >
      <div v-if="!dirReport" class="placeholder">选择两个目录（或一个目录 + 一个归档）后点击「比较」</div>
      <div v-else class="spacer" :style="{ height: dirSpacer }">
        <div class="window" :style="{ transform: `translateY(${dirWindowOffset})` }">
          <div
            v-for="(entry, index) in dirWindow"
            :key="dirWindowStart + index"
            class="dir-row"
            :class="entry.status"
            @click="entry.is_dir && expandable.has(entry.rel) ? toggleDir(entry.rel) : undefined"
          >
            <span class="twisty">
              {{ entry.is_dir ? (expandable.has(entry.rel) ? (dirCollapsed.has(entry.rel) ? "▸" : "▾") : "▸") : "" }}
            </span>
            <span class="name" :style="{ paddingLeft: `${entry.depth * 14}px` }">
              <span class="kind">{{ entry.is_dir ? "📁" : "📄" }}</span>{{ entry.name }}
            </span>
            <span class="badge">{{ dirBadge(entry.status) }}</span>
            <span class="note">{{ dirNote(entry) }}</span>
          </div>
        </div>
      </div>
    </section>
  </div>
</template>
