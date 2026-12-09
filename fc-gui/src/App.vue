<script setup lang="ts">
import { computed, nextTick, onMounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";

type Tag = "equal" | "insert" | "delete" | "replace";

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

interface Row {
  tag: Tag;
  ln: number | null;
  rn: number | null;
  lt: string;
  rt: string;
  /** Char-level runs for modified rows; absent when the whole line is plain. */
  lsl?: Segment[];
  rsl?: Segment[];
}

interface Segment {
  text: string;
  changed: boolean;
}

const ROW_H = 20;
const OVERSCAN = 8;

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

const canCompare = computed(() => !!leftPath.value && !!rightPath.value);
const totalRows = computed(() => summary.value?.total_rows ?? 0);
const spacerHeight = computed(() => `${totalRows.value * ROW_H}px`);
const windowOffset = computed(() => `${windowStart.value * ROW_H}px`);

let ticking = false;

async function pick(side: "left" | "right") {
  try {
    const selected = await open({ multiple: false, directory: false });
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
}

async function compare() {
  if (!canCompare.value) return;
  busy.value = true;
  error.value = "";
  try {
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

async function jumpToFirst() {
  const current = summary.value;
  if (!current || current.first_diff_row === null) return;
  if (!scrollEl.value) return;
  scrollEl.value.scrollTop = Math.max(0, current.first_diff_row * ROW_H - 60);
  scrollTop.value = scrollEl.value.scrollTop;
  await fetchWindow(true);
}

onMounted(async () => {
  if (scrollEl.value) viewportH.value = scrollEl.value.clientHeight;
  // Files passed on the command line open straight into a comparison.
  const pending = await invoke<[string, string] | null>("take_pending_pair");
  if (pending) {
    leftPath.value = pending[0];
    rightPath.value = pending[1];
    await compare();
  }
});
</script>

<template>
  <div class="app">
    <header class="toolbar">
      <div class="picker">
        <label>左</label>
        <button class="path" title="选择左侧文件" @click="pick('left')">
          {{ leftPath || "选择文件…" }}
        </button>
      </div>
      <button title="交换左右" @click="swap">⇄</button>
      <div class="picker">
        <label>右</label>
        <button class="path" title="选择右侧文件" @click="pick('right')">
          {{ rightPath || "选择文件…" }}
        </button>
      </div>
      <button class="primary" :disabled="!canCompare || busy" @click="compare">
        {{ busy ? "比较中…" : "比较" }}
      </button>
    </header>

    <p v-if="error" class="error">{{ error }}</p>

    <section v-if="summary" class="meta">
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

    <section ref="scrollEl" class="body" @scroll="onScroll">
      <div v-if="!summary" class="placeholder">
        选择两个文件后点击「比较」
      </div>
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
  </div>
</template>
