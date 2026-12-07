<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  BlockInput,
  BlockOwnerKind,
  BlockView,
  BubbleItem,
  NoteCopyBlockInput,
  NotePasteOutcome,
  PasteHtmlResult,
  PendingImageJob,
  TodoItem,
} from "../../types";
import { PENDING_IMAGE_TEXT, UI_TEXT_MAX_LEN } from "../../types";
import BlockEditor from "./BlockEditor.vue";
import BubbleBlockView from "./BubbleBlockView.vue";
import { useBoardRead } from "../composables/useBoardRead";
import { useGlassBar } from "../composables/useGlassBar";
import { shouldIgnoreImeEnter } from "../composables/imeEnter";
import { shouldCloseDetailOnOutsideClick } from "../composables/detailOutsideClick";
import { bindOverlayState, syncVeils } from "../composables/useVeils";
import { t } from "../i18n";
import { DIAG, dragDiag as diagLog } from "../dev/diagnostics";

// ===== 详情板（PL010.5 todo 模式；bubble 模式 PL012 填充；**PL028 块编辑器抽取**）：
// 宿主壳 = 揭示动画 / 标题行内改名 / 板内滚动 + 玻璃滑杆 + 阅读套件 / 板外点击收板。
// 清单块编辑整体交给 `BlockEditor`（owner=note）；气泡详情 = `BubbleBlockView`
// 只读块视图（owner=bubble）。数据装载/保存/复制/粘贴/开原图全部由本宿主注入。

const props = defineProps<{
  /** 开板数据源：当前详情条目（null = 关板） */
  todo: TodoItem | null;
  /** 气泡全文板数据源（PL012.3 bubble 模式；todo 优先级低——两源互斥由父级保证） */
  bubble: BubbleItem | null;
  /** 被点行中心视口坐标（A3：飞出原点 = 行中心） */
  anchor: { x: number; y: number } | null;
}>();

const emit = defineEmits<{ changed: []; close: [] }>();

/** 双模式（V0.020 ⑩ 定案）：bubble = 单层玻璃（标签头摘除 + 只读块视图） */
const isBubbleMode = computed(() => props.bubble !== null);

const overlay = ref<HTMLElement | null>(null);
const titleDraft = ref("");
const blockEditor = ref<InstanceType<typeof BlockEditor> | null>(null);
const bubbleView = ref<InstanceType<typeof BubbleBlockView> | null>(null);

const isOpen = ref(false);
// 帘联动注册（FIX003.7）：详情开合进 useVeils 全局读取器（按容器 id=detail-note 特判）
bindOverlayState("detail", () => isOpen.value);

// 板内整板阅读 + 玻璃滑杆：挂**内层滚动容器**（PATCH002.11 内外分层；id 沿用 detail-note）
const scrollEl = ref<HTMLElement | null>(null);
interface DetailKit {
  boardRead: {
    sync: () => void;
    settle: () => void;
    destroy: () => void;
    setPinned: (v: boolean) => void;
  };
  glassBar: { sync: () => void; destroy: () => void };
}
let kit: DetailKit | null = null;

/** 挂/卸套件（幂等：关板即卸——FIX013.5 显式清理先例） */
function syncKit(): void {
  kit?.boardRead.destroy();
  kit?.glassBar.destroy();
  kit = null;
  if (!isOpen.value || !scrollEl.value) return;
  kit = {
    boardRead: useBoardRead(scrollEl.value, {
      gate: () => isOpen.value,
      layout: true,
      ...(DIAG ? { diag: diagLog } : {}),
    }),
    // 气泡模式：滑杆在玻璃内部但本板有内外板 → 轨道按**内层容器的 inset** 定上下；
    // 清单模式的视觉逻辑保持原样，故不传 inset
    glassBar: useGlassBar(scrollEl.value, {
      anchor: overlay.value ?? undefined,
      right: 4,
      inset: isBubbleMode.value,
    }),
  };
}

/** 开板：揭示动画几何注入（页签顶实测上扩 4px；飞出原点 = 被点行中心——A3） */
function open(): void {
  const ov = overlay.value;
  if (!ov) return;
  const boardEl = document.getElementById("board");
  const tabsEl = document.querySelector(".tabs");
  if (boardEl && tabsEl) {
    const cr = boardEl.getBoundingClientRect();
    const tr = tabsEl.getBoundingClientRect();
    ov.style.top = `${Math.max(0, tr.top - cr.top - 4)}px`;
  }
  isOpen.value = true;
  syncVeils();
  void nextTick(() => {
    if (props.anchor) {
      const or = ov.getBoundingClientRect();
      ov.style.setProperty("--origin-x", `${Math.round(props.anchor.x - or.left)}px`);
      ov.style.setProperty("--origin-y", `${Math.round(props.anchor.y - or.top)}px`);
    }
    syncKit();
    // 开板先显式取消贴底，块到达后保持顶部（不依赖装载与 open 的竞速）
    kit?.boardRead.setPinned(false);
    // 滚动复位（A4 = design resetDetailScroll）：换内容必归零
    const shell = scrollEl.value;
    if (shell) {
      shell.scrollTop = 0;
      shell.dispatchEvent(new Event("scroll"));
    }
    window.setTimeout(() => {
      if (!isOpen.value) return; // 早关板防污染
      kit?.boardRead.settle();
      kit?.glassBar.sync();
    }, 450);
  });
}

/** 关板：清瞬态 + 摘 open 类 + 帘布复位 + 卸套件。
 * 未决块保存由 BlockEditor 的 owner 变化 / 卸载链收口；标题 flush 先在此排队。 */
function close(): void {
  bubbleGen += 1; // 使仍在装载/解码的旧气泡任务失效
  if (!isOpen.value) return; // 幂等守卫：已关再调不重复 emit（FIX003.10⑧）
  void flushTitle();
  blockEditor.value?.deactivate();
  bubbleView.value?.deactivate();
  isOpen.value = false;
  syncKit();
  syncVeils();
  emit("close");
}

// —— 清单块宿主注入（ownerKind = note）——

/** 拉取清单块 */
function loadNoteBlocks(ownerId: number): Promise<BlockView[]> {
  return invoke<BlockView[]>("blocks_list", { ownerKind: "note", ownerId });
}

/** 保存清单块全量 */
function saveNoteBlocks(ownerId: number, blocks: BlockInput[]): Promise<BlockView[]> {
  return invoke<BlockView[]>("blocks_save", { ownerKind: "note", ownerId, blocks });
}

/** 复制清单选区 */
function copyNoteSelection(ownerId: number, blocks: NoteCopyBlockInput[]): Promise<void> {
  return invoke("blocks_copy_selection", { ownerKind: "note", ownerId, blocks });
}

/** 清单粘贴图片 */
function pasteNoteImage(
  ownerId: number,
  blockId: number,
  before: string,
  after: string,
): Promise<NotePasteOutcome> {
  return invoke<NotePasteOutcome>("blocks_paste_image", {
    ownerKind: "note",
    ownerId,
    blockId,
    before,
    after,
  });
}

/** 清单粘贴 HTML 多段 */
function pasteNoteHtml(
  ownerId: number,
  blockId: number,
  before: string,
  after: string,
  html: string,
): Promise<PasteHtmlResult> {
  return invoke<PasteHtmlResult>("blocks_paste_html", {
    ownerKind: "note",
    ownerId,
    blockId,
    before,
    after,
    html,
  });
}

/** 清单双击图块开原图 */
function openNoteImage(ownerId: number, blockId: number): Promise<void> {
  return invoke("blocks_open_image", { ownerKind: "note", ownerId, blockId });
}

/** 清单远端图后台下载 */
function fetchNotePending(ownerId: number, jobs: PendingImageJob[]): Promise<void> {
  return invoke("blocks_fetch_pending_images", { ownerKind: "note", ownerId, jobs });
}

/** 清单图块重排 */
function reorderNoteBlocks(ownerId: number, ids: number[]): Promise<void> {
  return invoke("blocks_reorder", { ownerKind: "note", ownerId, ids });
}

/** 清单软删除收口 */
function purgeNoteDeleted(ownerId: number): Promise<void> {
  return invoke("blocks_purge_deleted", { ownerKind: "note", ownerId });
}

/** 结构变更前声明贴底态（板内阅读套件） */
function setEditorPinned(pinned: boolean): void {
  kit?.boardRead.setPinned(pinned);
}

// —— 气泡只读块视图（ownerKind = bubble）——

/** 气泡块序列（装载后交给只读视图） */
const bubbleBlocks = ref<BlockView[]>([]);
/** 气泡载入失败文案（只读视图内展示；不阻断开板） */
const bubbleLoadFailed = ref(false);
/** 气泡异步装载代际（切页 / 关板 / 换源都会使旧结果失效） */
let bubbleGen = 0;

/** 复制气泡选区 */
function copyBubbleSelection(ownerId: number, blocks: NoteCopyBlockInput[]): Promise<void> {
  return invoke("blocks_copy_selection", { ownerKind: "bubble", ownerId, blocks });
}

/** 打开气泡原图 */
function openBubbleImage(ownerId: number, blockId: number): Promise<void> {
  return invoke("blocks_open_image", { ownerKind: "bubble", ownerId, blockId });
}

/** 解析图片 src：data:/asset:/http(s) 直用，否则转 asset 协议 URL */
function resolveImageSrc(value: string): string {
  if (value.startsWith("data:") || value.startsWith("asset:") || value.startsWith("http")) {
    return value;
  }
  return convertFileSrc(value);
}

/** 等图片就绪（PATCH002.51）：`decode()` 完成才开板 ⇒ 无"空板面/黑纱褪去"。
 * 800ms 安全阀只为防 `decode()` 死锁；解码失败不阻断（交给 @error 走失效态） */
async function decodeImageSrc(src: string, timeoutMs = 800): Promise<void> {
  const img = new Image();
  img.src = src;
  const decoded = typeof img.decode === "function" ? img.decode() : Promise.resolve();
  await Promise.race([
    decoded.catch(() => undefined),
    new Promise<void>((resolve) => window.setTimeout(resolve, timeoutMs)),
  ]);
}

/** 揭纱推进距离（PATCH002.51）：按视口高给 `--veil-h`（px），超高图按可见段推进 */
function setVeilHeight(): void {
  void nextTick(() => {
    const el = scrollEl.value;
    if (!el) return;
    const box = el.querySelector<HTMLElement>(".bubble-img-wrap");
    const visible = el.clientHeight;
    const imgH = box?.clientHeight ?? 0;
    const base = imgH > 0 ? Math.min(visible, imgH) : visible;
    if (base > 0) el.style.setProperty("--veil-h", `${Math.round(base) + 100}px`);
  });
}

/** 装载气泡块：先取列表 + 首图解码，再开板（沿 PL025 观感口径） */
async function loadBubbleBlocks(b: BubbleItem): Promise<void> {
  const gen = ++bubbleGen;
  bubbleBlocks.value = [];
  bubbleLoadFailed.value = false;
  try {
    const list = await invoke<BlockView[]>("blocks_list", {
      ownerKind: "bubble",
      ownerId: b.id,
    });
    if (gen !== bubbleGen || props.bubble?.id !== b.id) return;
    bubbleBlocks.value = list;
    const firstImage = list.find((block) => block.kind === "Image" && block.image_path);
    if (firstImage?.image_path) {
      await decodeImageSrc(resolveImageSrc(firstImage.image_path));
      if (gen !== bubbleGen || props.bubble?.id !== b.id) return;
    }
    open();
    setVeilHeight();
  } catch (err) {
    console.error("气泡块拉取失败", err);
    if (gen !== bubbleGen || props.bubble?.id !== b.id) return;
    bubbleLoadFailed.value = true;
    open();
  }
}

/** 后台图事件载荷（PL028 合同） */
interface BlockImageEvent {
  ownerKind: BlockOwnerKind;
  ownerId: number;
  blockId?: number;
  block?: BlockView;
  url: string;
}

/** 气泡后台图就绪：占位文本块原位换图块（只读视图不动库） */
function applyBubbleImageReady(payload: BlockImageEvent): void {
  const b = props.bubble;
  if (!b || payload.ownerKind !== "bubble" || payload.ownerId !== b.id) return;
  const ready = payload.block;
  const blockId = ready?.id ?? payload.blockId;
  if (blockId == null) return;
  const index = bubbleBlocks.value.findIndex((block) => block.id === blockId);
  if (index < 0) return;
  const current = bubbleBlocks.value[index];
  if (current.kind === "Image") return;
  if (current.text !== PENDING_IMAGE_TEXT) return;
  bubbleBlocks.value = bubbleBlocks.value.map((block, i) =>
    i === index
      ? {
          ...block,
          kind: "Image",
          text: "",
          image_path: ready?.image_path ?? null,
        }
      : block,
  );
}

/** 气泡后台图失败：占位文本块换成 URL 文本 */
function applyBubbleImageFailed(payload: BlockImageEvent): void {
  const b = props.bubble;
  if (!b || payload.ownerKind !== "bubble" || payload.ownerId !== b.id) return;
  const blockId = payload.blockId ?? payload.block?.id;
  if (blockId == null) return;
  bubbleBlocks.value = bubbleBlocks.value.map((block) =>
    block.id === blockId && block.kind === "Text" && block.text === PENDING_IMAGE_TEXT
      ? { ...block, text: payload.url }
      : block,
  );
}

// —— 标题改名（maxlength 12，input 实时同步回清单——debounce 300ms 合并 IPC）——
// FIX003.4：待保存快照 = { 触发时刻 id + 草稿 }，回调与 flush 只用快照、不回读 props.todo

/** 改名待保存快照（null = 无未决保存） */
let renamePending: { id: number; text: string } | null = null;
let renameTimer: number | undefined;
/** 最近一次成功落库的标题基准（FIX007.5 基准机制 + FIX008.2 带条目 id） */
let lastSavedText: { id: number; text: string } | null = null;
/** FIX018.2：标题保存串行代际；清空 Enter 期间若已有保存，排队回滚。 */
let titleSaveInFlight = 0;
let titleRollback: { id: number; text: string } | null = null;

/** 当前标题基准：同条目优先最近成功落库值，回退开板快照 */
function titleBase(): string {
  const todo = props.todo;
  if (todo == null) return "";
  return lastSavedText?.id === todo.id ? lastSavedText.text : todo.text;
}

/** 保存一次标题改名（失败只落 console，不阻断块/关板）。
 * FIX018.2：基准改用服务端 trim 后文本；飞行期间清空并 Enter 时串行补一次回滚。 */
async function saveTitleRename(pending: { id: number; text: string }): Promise<void> {
  titleSaveInFlight += 1;
  try {
    const saved = await invoke<TodoItem>("todo_rename", {
      id: pending.id,
      text: pending.text,
    });
    if (props.todo?.id === pending.id) {
      lastSavedText = { id: pending.id, text: saved.text };
      if (titleDraft.value === pending.text) titleDraft.value = saved.text;
    }
    emit("changed");
  } catch (err) {
    console.error("改名失败", err);
  } finally {
    titleSaveInFlight -= 1;
    let rollback: { id: number; text: string } | null = null;
    if (titleSaveInFlight === 0) {
      rollback = titleRollback;
      titleRollback = null;
    }
    if (rollback) await saveTitleRename(rollback);
  }
}

/** FIX017.19：空标题按 Enter 退回原标题；空串/纯空白永不排 rename */
function onTitleEnter(e: KeyboardEvent): void {
  // FIX018.3：输入法选词 Enter 不是提交，必须交还输入法
  if (shouldIgnoreImeEnter(e)) return;
  if (titleDraft.value.trim() !== "") return;
  const todo = props.todo;
  const base = titleBase();
  if (todo != null && titleSaveInFlight > 0) {
    titleRollback = { id: todo.id, text: base };
  }
  titleDraft.value = base;
  clearTimeout(renameTimer);
  renamePending = null;
}

watch(titleDraft, (text) => {
  const todo = props.todo;
  if (titleRollback != null && text !== titleRollback.text) titleRollback = null;
  const savedBase = todo == null ? null : titleBase();
  if (todo == null || text.trim() === "" || text === savedBase) {
    clearTimeout(renameTimer);
    renamePending = null;
    return;
  }
  clearTimeout(renameTimer);
  renamePending = { id: todo.id, text };
  renameTimer = window.setTimeout(() => {
    const pending = renamePending;
    renamePending = null;
    if (pending == null) return;
    void saveTitleRename(pending);
  }, 300);
});

/** 立即保存未决标题草稿（关板 / 切源 / Ctrl+Enter flush） */
async function flushTitle(): Promise<void> {
  clearTimeout(renameTimer);
  renameTimer = undefined;
  const rename = renamePending;
  renamePending = null;
  if (rename != null) await saveTitleRename(rename);
}

// 数据源变化驱动开合与标题装载（块装载/保存由 BlockEditor 的 owner 变化自行收口）
watch(
  () => props.todo,
  (t) => {
    if (t) {
      void flushTitle(); // 旧条目的未决标题先写回旧 id
      titleDraft.value = t.text;
      open();
    } else if (!props.bubble) {
      close();
    }
  },
);

watch(
  () => props.bubble,
  (b) => {
    bubbleGen += 1; // 切源 / 关板都使旧装载结果失效（loadBubbleBlocks 内部再取新代际）
    if (b) {
      // 气泡优先：若清单板同开，块编辑器随 v-if 卸载并自行 flush 旧条目
      void loadBubbleBlocks(b);
    } else if (!props.todo) {
      bubbleBlocks.value = [];
      bubbleLoadFailed.value = false;
      close();
    } else if (isOpen.value) {
      // 气泡 → 清单源切换但板未关：滑杆 inset 随模式回退，重挂套件
      void nextTick(() => {
        syncKit();
        kit?.boardRead.settle();
        kit?.glassBar.sync();
      });
    }
  },
);

/** 结构 / 内容变更后重算滑杆（块编辑器输入不会触发行数 watch，宿主统一在 changed 时同步） */
function onBlocksChanged(): void {
  emit("changed");
  void nextTick(() => kit?.glassBar.sync());
}

// 板级 Ctrl+Enter：清单 = 保存并关板；气泡 = 直接关板（只读无草稿）
function onWindowKeydown(e: KeyboardEvent): void {
  if (!isOpen.value || e.isComposing) return;
  if (!(e.ctrlKey || e.metaKey) || e.key !== "Enter") return;
  e.preventDefault();
  if (isBubbleMode.value) {
    close();
    return;
  }
  void (async () => {
    await blockEditor.value?.flush();
    await flushTitle();
    close();
  })();
}

// 板内 mousedown / 板外 click 收板（PATCH002.49 甲案：click 而非 mousedown）
// PATCH002.88：记录本次 mousedown 是否从板内起手——框选到板外松手时补发的 click
// target 是最近公共祖先（通常已在板外），不能把它当成“板外新点击”。
let downInsideBoard = false;

/** 板内 mousedown：只记录起手位置；块选区清理由 BlockEditor / BubbleBlockView 处理 */
function onGlobalDown(e: MouseEvent): void {
  if (!isOpen.value) return;
  const ov = overlay.value;
  downInsideBoard = !!ov && e.target instanceof Node && ov.contains(e.target);
}

/** 板外点击收板；行 / 气泡行上的点击是“切换详情源”，由开板流程接管 */
function onDocClick(e: MouseEvent): void {
  if (!isOpen.value) return;
  const startedInside = downInsideBoard;
  downInsideBoard = false;
  const ov = overlay.value;
  const target = e.target instanceof HTMLElement ? e.target : null;
  const targetInside = !!ov && e.target instanceof Node && ov.contains(e.target);
  const targetIsRow = !!(target?.closest(".todo-row") || target?.closest(".bubble-row"));
  if (shouldCloseDetailOnOutsideClick({ startedInside, targetInside, targetIsRow })) {
    close();
  }
}

/** 拦截板内原生 HTML5 拖拽（自绘跨块圈选 / 图块调序均走 pointer/mouse 机制） */
function onBoardDragStart(e: DragEvent): void {
  e.preventDefault();
  if (DIAG) diagLog("dnd:blocked");
}

let unlistenImageReady: UnlistenFn | undefined;
let unlistenImageFailed: UnlistenFn | undefined;
window.addEventListener("mousedown", onGlobalDown, true);
window.addEventListener("keydown", onWindowKeydown, true);
document.addEventListener("click", onDocClick);

onMounted(async () => {
  try {
    unlistenImageReady = await listen<BlockImageEvent>("block-image-ready", (event) =>
      applyBubbleImageReady(event.payload),
    );
    unlistenImageFailed = await listen<BlockImageEvent>("block-image-failed", (event) =>
      applyBubbleImageFailed(event.payload),
    );
  } catch (err) {
    console.error("详情图片后台事件监听注册失败", err);
  }
});

onBeforeUnmount(() => {
  clearTimeout(renameTimer);
  renameTimer = undefined;
  unlistenImageReady?.();
  unlistenImageFailed?.();
  kit?.boardRead.destroy(); // 卸载即卸套件（FIX013.5 显式清理）
  kit?.glassBar.destroy();
  kit = null;
  window.removeEventListener("mousedown", onGlobalDown, true);
  window.removeEventListener("keydown", onWindowKeydown, true);
  document.removeEventListener("click", onDocClick);
});
</script>

<template>
  <div
    ref="overlay"
    class="detail-overlay"
    :class="{ open: isOpen, 'bubble-mode': isBubbleMode }"
    @dragstart="onBoardDragStart"
  >
    <div class="board-glass detail-glass">
      <div v-if="!isBubbleMode" class="detail-head">
        <span class="detail-label">{{ t("detail.titleLabel") }}</span>
        <input
          v-model="titleDraft"
          class="detail-title"
          :maxlength="UI_TEXT_MAX_LEN"
          :placeholder="t('detail.titlePlaceholder')"
          @keydown.enter="onTitleEnter"
        />
      </div>
      <!-- 滚动容器：id 沿用 detail-note（帘特判与板内套件零改动） -->
      <!-- PATCH002.11 内外分层：外壳只做圆角/描边/落影；套件挂**内层**（mask 不吃壳装饰） -->
      <!-- PATCH002.27：`glass-scroll`/`board-read` 写进**静态 class**（沿 #todo-active / #bubble-list
           先例）——模式翻转会触发 Vue 按 vdom 整体重写 class，抹掉套件运行时 add 的类；
           静态 + 动态合并后 patch 两者恒在 -->
      <div class="note-shell">
        <div
          ref="scrollEl"
          id="detail-note"
          class="note-scroll glass-scroll board-read"
          :class="{
            'bubble-shell': isBubbleMode,
            'bubble-blocks': isBubbleMode,
            'note-blocks': !isBubbleMode,
          }"
        >
          <template v-if="isBubbleMode">
            <p v-if="bubbleLoadFailed" class="bubble-blocks-error">
              {{ t("detail.bubbleLoadFail") }}
            </p>
            <BubbleBlockView
              v-else
              ref="bubbleView"
              :blocks="bubbleBlocks"
              :active="isOpen"
              :owner-id="bubble?.id ?? 0"
              :copy-selection="copyBubbleSelection"
              :open-image="openBubbleImage"
            />
          </template>
          <BlockEditor
            v-else
            ref="blockEditor"
            owner-kind="note"
            :owner-id="todo?.id ?? null"
            :active="isOpen"
            :placeholder="t('detail.bodyPlaceholder')"
            :load="loadNoteBlocks"
            :save="saveNoteBlocks"
            :copy-selection="copyNoteSelection"
            :paste-image="pasteNoteImage"
            :paste-html="pasteNoteHtml"
            :open-image="openNoteImage"
            :fetch-pending="fetchNotePending"
            :reorder="reorderNoteBlocks"
            :purge-deleted="purgeNoteDeleted"
            :set-pinned="setEditorPinned"
            @changed="onBlocksChanged"
          />
        </div>
      </div>
    </div>
  </div>
</template>
