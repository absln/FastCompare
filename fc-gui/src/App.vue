<script setup lang="ts">
import { computed, ref } from "vue";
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

interface Hunk {
  tag: Tag;
  left_start: number;
  left_len: number;
  right_start: number;
  right_len: number;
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
  total_hunks: number;
  hunks: Hunk[];
  truncated: boolean;
}

interface HunkText {
  left: string[];
  right: string[];
}

const PAGE = 40;

const leftPath = ref("");
const rightPath = ref("");
const summary = ref<Summary | null>(null);
const hunkText = ref<Record<number, HunkText>>({});
const error = ref("");
const busy = ref(false);
const visible = ref(PAGE);

const canCompare = computed(() => !!leftPath.value && !!rightPath.value);
const shownHunks = computed(() =>
  summary.value ? summary.value.hunks.slice(0, visible.value) : [],
);
const hasMore = computed(
  () => !!summary.value && visible.value < summary.value.hunks.length,
);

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
  hunkText.value = {};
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
    hunkText.value = {};
    visible.value = PAGE;
    await prefetch();
  } catch (err) {
    summary.value = null;
    error.value = String(err);
  } finally {
    busy.value = false;
  }
}

async function prefetch() {
  const current = summary.value;
  if (!current) return;
  const end = Math.min(visible.value, current.hunks.length);
  for (let index = 0; index < end; index += 1) {
    const hunk = current.hunks[index];
    if (hunk.tag !== "equal" && !hunkText.value[index]) {
      hunkText.value[index] = await invoke<HunkText>("get_hunk", { index });
    }
  }
}

async function loadMore() {
  visible.value += PAGE;
  await prefetch();
}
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
      <button title="交换左右" :disabled="!leftPath && !rightPath" @click="swap">
        ⇄
      </button>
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
      <span>{{ summary.left.lines }} 行 · {{ summary.left.encoding }} · {{ summary.left.eol }}</span>
      <span>→</span>
      <span>{{ summary.right.lines }} 行 · {{ summary.right.encoding }} · {{ summary.right.eol }}</span>
      <span class="stats">
        <b class="add">+{{ summary.stats.added }}</b>
        <b class="del">-{{ summary.stats.removed }}</b>
        <b>{{ summary.stats.changed }} 处修改</b>
        <b v-if="summary.stats.hunks === 0" class="same">内容一致</b>
      </span>
    </section>

    <section v-if="summary && summary.hunks.length" class="diff">
      <div v-for="(hunk, index) in shownHunks" :key="index" class="hunk">
        <div v-if="hunk.tag === 'equal'" class="equal-row">
          相同 {{ hunk.left_len }} 行（第 {{ hunk.left_start + 1 }} 行起）
        </div>
        <template v-else>
          <div class="hunk-head">
            @@ -{{ hunk.left_start + 1 }},{{ hunk.left_len }} +{{ hunk.right_start + 1 }},{{ hunk.right_len }} @@
          </div>
          <div class="rows">
            <div
              v-for="(line, offset) in hunkText[index]?.left ?? []"
              :key="'l' + offset"
              class="row del"
            >
              <span class="ln">{{ hunk.left_start + offset + 1 }}</span>
              <span class="mark">-</span>
              <code>{{ line }}</code>
            </div>
            <div
              v-for="(line, offset) in hunkText[index]?.right ?? []"
              :key="'r' + offset"
              class="row add"
            >
              <span class="ln">{{ hunk.right_start + offset + 1 }}</span>
              <span class="mark">+</span>
              <code>{{ line }}</code>
            </div>
          </div>
        </template>
      </div>

      <button v-if="hasMore" class="more" @click="loadMore">加载更多</button>
      <p v-if="summary.truncated" class="equal-row">
        差异过多，界面只加载了前 {{ summary.hunks.length }} 个差异块（共
        {{ summary.total_hunks }} 个），可用 CLI 获取完整报告。
      </p>
    </section>
  </div>
</template>
