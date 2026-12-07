<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { t, type MessageKey } from "../i18n";
import type {
  BlockInput,
  BlockView,
  NoteCopyBlockInput,
  NotePasteOutcome,
  PasteHtmlResult,
  PendingImageJob,
} from "../../types";
import BlockEditor from "./BlockEditor.vue";
import { useBoardRead } from "../composables/useBoardRead";
import { useGlassBar } from "../composables/useGlassBar";

// ===== 白板页（PL014.1 换装实验场形态；**PL028 接入块编辑器**）：board-shell 卡壳
// 静止承担玻璃外观，内层滚动容器 `#wb-board` 挂块编辑器——一块一行、图块混排、
// 拆合/粘贴/撤销/框选/拖拽全部复用清单详情同一编辑器（owner=board/1）。
// 保留：玻璃滑杆（right 7.75）+ 整板阅读（软边/三角）、Ctrl+S = flush + 退出输入、
// loadFailed 禁编辑、错误行 + 10s 重试、关窗 / 切页由 App 调 flush。
// 自动保存 = 编辑器内 800ms 等价防抖（300ms 编辑器拍 + host 错误重试不另造保存链）。

const RETRY_MS = 10_000; // PATCH002.66：加载/保存失败 10s 自动重试
const BOARD_OWNER_ID = 1; // 白板单实例（PL028 合同：owner_kind='board', owner_id=1）

const props = withDefaults(
  defineProps<{
    /** 白板页是否激活（切页后不响应 Ctrl+S） */
    active?: boolean;
  }>(),
  { active: true },
);

const editor = ref<InstanceType<typeof BlockEditor> | null>(null);
const boardEl = ref<HTMLElement | null>(null);
const errorKey = ref<MessageKey | null>(null);
const error = computed(() => (errorKey.value ? t(errorKey.value) : ""));
const loadFailed = ref(false); // 载入失败态：禁编辑防"空白覆盖旧草稿"（FIX004.19）
let retryTimer = 0;
let glassBar: { sync: () => void; destroy: () => void } | null = null;
let boardRead: { sync: () => void; settle: () => void; destroy: () => void } | null = null;

/** 10s 自动重试（加载/保存共用；成功即清 timer；失败重新排） */
function scheduleRetry(kind: "load" | "save"): void {
  window.clearTimeout(retryTimer);
  retryTimer = window.setTimeout(() => {
    retryTimer = 0;
    if (kind === "load") void editor.value?.reload();
    else void flush();
  }, RETRY_MS);
}

/** 载入成功：解除禁编辑并清错误（编辑器已完成块装载） */
function onLoadOk(): void {
  loadFailed.value = false;
  errorKey.value = null;
  window.clearTimeout(retryTimer);
  retryTimer = 0;
  void nextTick(() => {
    boardRead?.sync();
    glassBar?.sync();
  });
}

/** 载入失败：错误行 + 禁编辑（防空白覆盖旧草稿），10s 自动重试 */
function onLoadError(err: unknown): void {
  console.error("白板块拉取失败", err);
  loadFailed.value = true;
  errorKey.value = "whiteboard.loadFail";
  scheduleRetry("load");
}

/** 保存失败：错误短句 + 10s 自动重试（内容不锁，编辑器继续可写） */
function onSaveError(err: unknown): void {
  console.error("白板块保存失败", err);
  errorKey.value = "whiteboard.saveFail";
  scheduleRetry("save");
}

/** 保存成功：清错误与重试拍子（保留编辑器内部自动保存链） */
function onSaveOk(): void {
  errorKey.value = null;
  window.clearTimeout(retryTimer);
  retryTimer = 0;
}

/** 内容变化：同步滑杆/溶解带（design syncDetailBar 同款） */
function onChanged(): void {
  glassBar?.sync();
  void nextTick(() => boardRead?.sync());
}

/** 立即落库（供切页 / 关窗 flush 判定；成功返回 true） */
async function flush(): Promise<boolean> {
  const ok = (await editor.value?.flush()) ?? true;
  if (!ok) scheduleRetry("save");
  return ok;
}

defineExpose({ flush });

/** 板级保存手势（PATCH002.43 / PL028.6）：Ctrl+S / Ctrl+Enter = **保存 + 退出输入**。
 * 只在白板页激活且焦点在块区内响应——切到清单/气泡页后不截走全局键位。 */
function onWindowKeydown(e: KeyboardEvent): void {
  if (!props.active || e.isComposing) return;
  const key = e.key.toLowerCase();
  if (!(e.ctrlKey || e.metaKey) || (key !== "s" && e.key !== "Enter")) return;
  const active = document.activeElement;
  if (!(active instanceof Node) || !boardEl.value?.contains(active)) return;
  e.preventDefault(); // Ctrl+S 免触发"保存网页"
  void flush().then(() => (document.activeElement as HTMLElement | null)?.blur());
}

// —— 白板块宿主注入（ownerKind = board / ownerId = 1）——

/** 拉取白板块 */
function loadBoardBlocks(ownerId: number): Promise<BlockView[]> {
  return invoke<BlockView[]>("blocks_list", { ownerKind: "board", ownerId });
}

/** 保存白板块全量 */
function saveBoardBlocks(ownerId: number, blocks: BlockInput[]): Promise<BlockView[]> {
  return invoke<BlockView[]>("blocks_save", { ownerKind: "board", ownerId, blocks });
}

/** 复制白板选区 */
function copyBoardSelection(ownerId: number, blocks: NoteCopyBlockInput[]): Promise<void> {
  return invoke("blocks_copy_selection", { ownerKind: "board", ownerId, blocks });
}

/** 白板粘贴图片 */
function pasteBoardImage(
  ownerId: number,
  blockId: number,
  before: string,
  after: string,
): Promise<NotePasteOutcome> {
  return invoke<NotePasteOutcome>("blocks_paste_image", {
    ownerKind: "board",
    ownerId,
    blockId,
    before,
    after,
  });
}

/** 白板粘贴 HTML 多段 */
function pasteBoardHtml(
  ownerId: number,
  blockId: number,
  before: string,
  after: string,
  html: string,
): Promise<PasteHtmlResult> {
  return invoke<PasteHtmlResult>("blocks_paste_html", {
    ownerKind: "board",
    ownerId,
    blockId,
    before,
    after,
    html,
  });
}

/** 白板双击图块开原图 */
function openBoardImage(ownerId: number, blockId: number): Promise<void> {
  return invoke("blocks_open_image", { ownerKind: "board", ownerId, blockId });
}

/** 白板远端图后台下载 */
function fetchBoardPending(ownerId: number, jobs: PendingImageJob[]): Promise<void> {
  return invoke("blocks_fetch_pending_images", { ownerKind: "board", ownerId, jobs });
}

/** 白板图块重排 */
function reorderBoardBlocks(ownerId: number, ids: number[]): Promise<void> {
  return invoke("blocks_reorder", { ownerKind: "board", ownerId, ids });
}

/** 白板软删除收口 */
function purgeBoardDeleted(ownerId: number): Promise<void> {
  return invoke("blocks_purge_deleted", { ownerKind: "board", ownerId });
}

onMounted(() => {
  // 板内挂点（design glass-bar.js：滑杆悬浮右缝 7.75 + 整板阅读恒定软边带）
  void nextTick(() => {
    const el = boardEl.value;
    if (el && !glassBar) {
      glassBar = useGlassBar(el, { right: 7.75 });
      boardRead = useBoardRead(el);
    }
  });
  window.addEventListener("keydown", onWindowKeydown, true);
});

onUnmounted(() => {
  window.clearTimeout(retryTimer);
  glassBar?.destroy();
  boardRead?.destroy();
  glassBar = null;
  boardRead = null;
  window.removeEventListener("keydown", onWindowKeydown, true);
});
</script>

<template>
  <section class="whiteboard">
    <div class="board-shell">
      <div ref="boardEl" id="wb-board" class="note-scroll board-blocks">
        <BlockEditor
          ref="editor"
          owner-kind="board"
          :owner-id="BOARD_OWNER_ID"
          :active="active"
          :disabled="loadFailed"
          :placeholder="t('whiteboard.placeholder')"
          :load="loadBoardBlocks"
          :save="saveBoardBlocks"
          :copy-selection="copyBoardSelection"
          :paste-image="pasteBoardImage"
          :paste-html="pasteBoardHtml"
          :open-image="openBoardImage"
          :fetch-pending="fetchBoardPending"
          :reorder="reorderBoardBlocks"
          :purge-deleted="purgeBoardDeleted"
          @edit="onChanged"
          @changed="onChanged"
          @load-ok="onLoadOk"
          @load-error="onLoadError"
          @save-ok="onSaveOk"
          @save-error="onSaveError"
        />
      </div>
    </div>
    <p v-if="error" class="error">{{ error }}</p>
  </section>
</template>

<!-- 白板样式已全局挂载（styles/whiteboard.css + styles/detail.css 经 main.ts） -->
