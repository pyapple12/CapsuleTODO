<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { convertFileSrc } from "@tauri-apps/api/core";
import type { BlockView, NoteCopyBlockInput } from "../../types";
import { useNoteSelection, type SelPoint } from "../composables/useNoteSelection";
import { DIAG, dragDiag as diagLog } from "../dev/diagnostics";
import { t } from "../i18n";

// ===== 气泡详情只读块视图（PL028.7）=====
// 与 BlockEditor 共用块 DOM / 选区视觉，但**不接编辑器**：文本块 = readonly textarea
// （保住 selectionStart / caret API），图块只读；只开放跨块框选 / Shift 扩选 /
// Ctrl+A / Ctrl+C / 图块选中 + 双击开原图。Enter / Backspace / Delete / Ctrl+X /
// 粘贴 / 撤销 / 块拖拽一律不响应（不注册编辑键位、图块不用 note-block-image 类，
// 原生拖拽在根上 preventDefault）。

const props = defineProps<{
  /** 已由宿主装载的气泡块序列 */
  blocks: BlockView[];
  /** 宿主是否可见（气泡板开） */
  active: boolean;
  /** 气泡条目 id（复制 / 开原图的 owner） */
  ownerId: number;
  /** 复制选区（宿主注入 blocks_copy_selection） */
  copySelection: (ownerId: number, blocks: NoteCopyBlockInput[]) => Promise<void>;
  /** 双击图块开原图（宿主注入 blocks_open_image） */
  openImage: (ownerId: number, blockId: number) => Promise<void>;
}>();

const rootEl = ref<HTMLElement | null>(null);
const textEls = new Map<string, HTMLTextAreaElement>();
/** 图片加载失败的块 id（失效态文案；文件缺失不阻断整条） */
const brokenIds = ref<number[]>([]);
/** 最近一次获得焦点的文本块 key（焦点已丢时提升原生选区锚点的兜底） */
let lastTextKey = "";

/** 块 key：气泡块均已落库，id 即稳定标识 */
function blockKey(block: BlockView): string {
  return String(block.id);
}

/** 文本域 ref 登记（挂/卸） */
function setTextEl(key: string, el: unknown): void {
  if (el) textEls.set(key, el as HTMLTextAreaElement);
  else textEls.delete(key);
}

/** 浏览器原生按内容定高（Chromium 123+）：可用时不做 JS 增高 */
const NATIVE_FIELD_SIZING =
  typeof CSS !== "undefined" && typeof CSS.supports === "function"
    ? CSS.supports("field-sizing", "content")
    : false;

/** 自动增高（内容换行显示）；原生 `field-sizing` 可用时交由浏览器 */
function autosize(el: HTMLTextAreaElement): void {
  if (NATIVE_FIELD_SIZING) return;
  el.style.height = "auto";
  el.style.height = `${el.scrollHeight}px`;
}

/** 全部文本域重算高度（装载 / 尺寸变化后） */
function autosizeAll(): void {
  textEls.forEach((el) => autosize(el));
}

const selection = useNoteSelection({
  collapseAll: (exceptKey?: string) => {
    for (const [key, el] of textEls) {
      if (key === exceptKey) continue;
      const start = el.selectionStart ?? 0;
      if (start !== (el.selectionEnd ?? 0)) el.setSelectionRange(start, start);
    }
  },
  collapseTo: (key: string, offset: number) => {
    textEls.get(key)?.setSelectionRange(offset, offset);
  },
});
const {
  anchor: selAnchor,
  range: selRange,
  crossing: crossSelecting,
  hideKey: selCrossKey,
  hoverIndex: selHoverIndex,
  imageKey: selectedKey,
  dragAnchor: selDragAnchor,
  sourceIndex: selDragIndex,
  down: selDown,
  suppressImageClick: shiftGesture,
} = selection;

/** 整篇生效的选区 / 图块选中（根类，供只读态压制原生 caret 命中） */
const selecting = computed(() => crossSelecting.value || selRange.value !== null);

/** 图块 src（绝对路径 → asset 协议 URL；data: 直用） */
function blockSrc(block: BlockView): string {
  if (!block.image_path) return "";
  return block.image_path.startsWith("data:") ? block.image_path : convertFileSrc(block.image_path);
}

/** 文本块获得焦点：记最近聚焦块并退出图片选中态（键盘 Ctrl+C 不命中旧图） */
function onTextFocus(key: string): void {
  selection.clearImage();
  lastTextKey = key;
}

/** 聚焦某文本块并置光标（只读态只定位焦点，不改 value） */
function focusBlock(key: string, caret: number): void {
  void nextTick(() => {
    const el = textEls.get(key);
    if (!el) return;
    el.focus({ preventScroll: true });
    el.setSelectionRange(caret, caret);
    autosize(el);
  });
}

/** 图块容器聚焦（Ctrl+A 单选图块 / 方向键落点） */
function focusImageBlock(index: number): void {
  const el = rootEl.value?.querySelector<HTMLElement>(`.note-block[data-row-id="${index + 1}"]`);
  el?.focus({ preventScroll: true });
}

// —— 选区视图派生（与 BlockEditor 同构） ——

/** 块内选区区间（供高亮与拼接）；null = 该块未入选 */
function blockSelRange(i: number): { start: number; end: number } | null {
  const r = selRange.value;
  if (!r || i < r.from.index || i > r.to.index) return null;
  const block = props.blocks[i];
  if (!block) return null;
  const len = block.kind === "Text" ? block.text.length : 0;
  const start = i === r.from.index ? r.from.offset : 0;
  const end = i === r.to.index ? r.to.offset : len;
  return { start: Math.max(0, Math.min(start, len)), end: Math.max(0, Math.min(end, len)) };
}

/** 高亮层三段（head/mark/tail）；未入选时 head = 全文（覆盖层始终可命中测试） */
function selParts(i: number): { head: string; mark: string; tail: string } {
  const block = props.blocks[i];
  const text = block && block.kind === "Text" ? block.text : "";
  const seg = blockSelRange(i);
  if (!seg) return { head: text, mark: "", tail: "" };
  return {
    head: text.slice(0, seg.start),
    mark: text.slice(seg.start, seg.end),
    tail: text.slice(seg.end),
  };
}

/** 清文本 + 图块选中并收掉所有原生残留 */
function clearSelAll(): void {
  selection.clearAll();
}

/** 全选所有块（Ctrl+A）：单块改走原生全选 / 图块选中态；多块自绘整篇选区 */
function selectAllBlocks(): void {
  const active = document.activeElement as HTMLElement | null;
  const activeInBlock = !!active?.closest(".note-block-text");
  const last = props.blocks.length - 1;
  if (last < 0) return;
  if (last === 0) {
    const only = props.blocks[0];
    if (only.kind === "Text") {
      selection.clear();
      const el = textEls.get(blockKey(only));
      if (el) {
        el.focus({ preventScroll: true });
        el.setSelectionRange(0, el.value.length);
        if (DIAG) diagLog(`bubble-ctrlA:single len=${el.value.length}`);
      }
    } else {
      selection.selectImage(blockKey(only));
      focusImageBlock(0);
    }
    return;
  }
  selection.selectAll(
    { index: 0, offset: 0 },
    { index: last, offset: props.blocks[last].text.length },
  );
  if (!activeInBlock) {
    const firstText = props.blocks.find((b) => b.kind === "Text");
    if (firstText) focusBlock(blockKey(firstText), 0);
  }
}

/** 收集待复制块：跨块选区优先，否则图块单击选中态单块 */
function copyPayload(): NoteCopyBlockInput[] {
  const r = selRange.value;
  if (r) {
    const out: NoteCopyBlockInput[] = [];
    for (let i = r.from.index; i <= r.to.index; i += 1) {
      const block = props.blocks[i];
      const seg = blockSelRange(i);
      if (!block || !seg) continue;
      out.push({
        kind: block.kind,
        text: block.kind === "Text" ? block.text.slice(seg.start, seg.end) : "",
        block_id: block.id,
      });
    }
    return out;
  }
  const key = selectedKey.value;
  const picked = key ? props.blocks.find((b) => blockKey(b) === key) : undefined;
  return picked && picked.kind === "Image"
    ? [{ kind: "Image", text: "", block_id: picked.id }]
    : [];
}

/** 复制选区 / 图块到系统剪贴板（复用 blocks_copy_selection） */
async function copySelection(): Promise<void> {
  const payload = copyPayload();
  if (payload.length === 0 || props.ownerId <= 0) return;
  try {
    await props.copySelection(props.ownerId, payload);
  } catch (err) {
    console.error("复制气泡选区失败", err);
  }
}

// —— 命中测试（与 BlockEditor 同款：覆盖层文本节点取块内偏移） ——

/** 命中测试取块内字符偏移（焦点端精度） */
function offsetFromPoint(x: number, y: number): SelPoint | null {
  const pos = document.caretPositionFromPoint?.(x, y);
  const node = pos?.offsetNode ?? null;
  if (!node || node.nodeType !== Node.TEXT_NODE) return null;
  const host = (node.parentElement as HTMLElement | null)?.closest<HTMLElement>(
    ".note-block-sel-overlay",
  );
  if (!host) return null;
  const index = Number(host.dataset.selIndex);
  const base = Number((node.parentElement as HTMLElement | null)?.dataset.selBase ?? NaN);
  if (!Number.isInteger(index) || Number.isNaN(base)) return null;
  return { index, offset: base + (pos?.offset ?? 0) };
}

/** 拖选焦点落点：caret 命中失败退回元素命中 + 越过块中线取首/尾 */
function focusPointAt(x: number, y: number): SelPoint | null {
  const hit = offsetFromPoint(x, y);
  if (hit) return hit;
  const el = document.elementFromPoint(x, y)?.closest<HTMLElement>(".note-block");
  if (!el) return null;
  const index = Number(el.dataset.rowId) - 1;
  if (!Number.isInteger(index) || index < 0) return null;
  const block = props.blocks[index];
  const len = block?.kind === "Text" ? block.text.length : 0;
  const rect = el.getBoundingClientRect();
  return { index, offset: y < rect.top + rect.height / 2 ? 0 : len };
}

/** 源块文本域：优先当前焦点；焦点已丢则回落最近聚焦块 */
function sourceTextEl(): HTMLTextAreaElement | null {
  const active = document.activeElement as HTMLTextAreaElement | null;
  if (active?.classList.contains("note-block-text")) return active;
  return lastTextKey ? (textEls.get(lastTextKey) ?? null) : null;
}

/** 把块内原生选区 / 光标提升为跨块锚点（无锚点时才做；方向按 selectionDirection） */
function promoteNativeSelectionAnchor(): SelPoint | null {
  if (selAnchor.value) return selAnchor.value;
  const el = sourceTextEl();
  if (!el) return null;
  const start = el.selectionStart ?? 0;
  const end = el.selectionEnd ?? 0;
  const host = el.closest<HTMLElement>(".note-block");
  const index = Number(host?.dataset.rowId) - 1;
  if (!Number.isInteger(index) || index < 0) return null;
  const point: SelPoint = { index, offset: el.selectionDirection === "backward" ? end : start };
  selection.setAnchor(point);
  return point;
}

/** 文本块 mousedown：Shift 且已有锚点 = 扩选；否则记拖源块与按下点坐标 */
function onTextMouseDown(index: number, e: MouseEvent): void {
  if (e.shiftKey && selAnchor.value) {
    extendSelectionByShiftClick(e);
    return;
  }
  selection.press(index, { x: e.clientX, y: e.clientY });
}

/** Shift+点击扩选（文本块字符级命中借自绘覆盖层；图块点上半止于图前、下半含图） */
function extendSelectionByShiftClick(e: MouseEvent): void {
  const x = e.clientX;
  const y = e.clientY;
  const el = document.elementFromPoint(x, y)?.closest<HTMLElement>(".note-block");
  if (!el) return;
  const index = Number(el.dataset.rowId) - 1;
  const block = props.blocks[index];
  if (!block) return;
  const rect = el.getBoundingClientRect();
  const upperHalf = y < rect.top + rect.height / 2;
  const anchor = selAnchor.value ?? promoteNativeSelectionAnchor();
  if (!anchor) return;
  if (anchor.index === index) {
    selection.shiftExit(blockKey(block), anchor.offset);
    return;
  }
  const hideKey = props.blocks[anchor.index] ? blockKey(props.blocks[anchor.index]) : "";
  if (block.kind === "Image") {
    const prev = index > 0 ? props.blocks[index - 1] : null;
    const point: SelPoint =
      upperHalf && prev
        ? { index: index - 1, offset: prev.kind === "Text" ? prev.text.length : 0 }
        : { index, offset: 0 };
    selection.shiftFocus(point, hideKey, anchor);
    return;
  }
  selection.beginCross(hideKey);
  selection.setHover(index);
  void nextTick(() => {
    const at = offsetFromPoint(x, y);
    const focus: SelPoint = at ?? { index, offset: upperHalf ? 0 : block.text.length };
    selection.shiftFocus(focus, hideKey, anchor);
    const tel = textEls.get(blockKey(block));
    if (tel) {
      const pos = Math.min(focus.offset, block.text.length);
      tel.setSelectionRange(pos, pos);
    }
  });
}

/** 图块点击：Shift 扩选优先，否则单选（Ctrl+C 可复制该图） */
function onImageClick(block: BlockView, e: MouseEvent): void {
  if (shiftGesture.value) return;
  if (e.shiftKey && selAnchor.value) {
    extendSelectionByShiftClick(e);
    return;
  }
  selection.selectImage(blockKey(block));
}

/** 锚点偏移：先按按下点坐标精确命中，失败按方向取原生选区端 */
function anchorOffset(el: HTMLTextAreaElement, pointerY: number): number {
  const down = selDown.value;
  if (down) {
    const hit = offsetFromPoint(down.x, down.y);
    if (hit && hit.index === selDragIndex.value) return hit.offset;
  }
  const rect = el.getBoundingClientRect();
  const upward = pointerY < rect.top;
  return (upward ? el.selectionEnd : el.selectionStart) ?? 0;
}

/** 文档级 mousemove：单块原生 ↔ 跨块自绘 ↔ 回源（只读版；无编辑副作用） */
function onDocMouseMove(e: MouseEvent): void {
  if (!props.active) return;
  const srcIndex = selDragIndex.value;
  if (srcIndex < 0) return;
  const src = props.blocks[srcIndex];
  if (!src || src.kind !== "Text") return;
  const hovered = document
    .elementFromPoint(e.clientX, e.clientY)
    ?.closest<HTMLElement>(".note-block");
  const hoverIndex = hovered ? Number(hovered.dataset.rowId) - 1 : -1;
  const hoverChanged =
    Number.isInteger(hoverIndex) && hoverIndex >= 0 && hoverIndex !== selHoverIndex.value;
  if (hoverChanged) selection.setHover(hoverIndex);
  const point = focusPointAt(e.clientX, e.clientY);
  if (!point) return;
  const srcKey = blockKey(src);
  if (point.index === srcIndex) {
    if (selAnchor.value) {
      const anchor = selDragAnchor.value;
      selection.exitToNative(srcKey);
      const el = textEls.get(srcKey);
      if (el && anchor) {
        const from = Math.min(anchor.offset, point.offset);
        const to = Math.max(anchor.offset, point.offset);
        el.focus({ preventScroll: true });
        el.setSelectionRange(from, to, anchor.offset <= point.offset ? "forward" : "backward");
      }
    } else {
      selection.moveInSource(srcKey);
    }
    return;
  }
  if (!selAnchor.value) {
    const x = e.clientX;
    const y = e.clientY;
    selection.beginCross(srcKey);
    void nextTick(() => {
      if (selDragIndex.value < 0) return;
      const el = textEls.get(srcKey);
      if (!el) {
        selection.exitToNative(srcKey);
        return;
      }
      const anchor: SelPoint = selDragAnchor.value ?? {
        index: srcIndex,
        offset: anchorOffset(el, y),
      };
      const at = focusPointAt(x, y) ?? point;
      selection.enterCross(anchor, at, srcKey);
    });
    return;
  }
  if (hoverChanged) {
    const x = e.clientX;
    const y = e.clientY;
    selection.setSampling(true);
    void nextTick(() => {
      if (selDragIndex.value < 0) return;
      const at = focusPointAt(x, y);
      if (at) selection.setFocus(at);
      selection.setSampling(false);
    });
    return;
  }
  selection.setFocus(point);
}

/** 文档级 mouseup：结束拖源（cross → selected 保留选区；native → idle） */
function onDocMouseUp(): void {
  selection.up();
}

/** 失焦 / 鼠标移出页面按“松手”收尾（只处理进行中的手势） */
function endStuckSelection(): void {
  if (!props.active) return;
  if (selection.state.phase === "cross" || selection.state.phase === "pressed") {
    selection.up();
  }
}

/** 块区内 mousedown：Shift 扩选 / 清互斥态（只处理只读视图根内） */
function onGlobalDown(e: MouseEvent): void {
  if (!props.active) return;
  const root = rootEl.value;
  if (!root || !(e.target instanceof Node) || !root.contains(e.target)) return;
  selection.setSuppressImageClick(false);
  const target = e.target instanceof HTMLElement ? e.target : null;
  if (e.shiftKey) {
    const onText = target?.closest(".note-block-text");
    const inBlock = target?.closest(".note-block");
    const promoted = promoteNativeSelectionAnchor();
    if (promoted && inBlock && !onText) {
      const targetIdx = Number((inBlock as HTMLElement).dataset.rowId) - 1;
      extendSelectionByShiftClick(e);
      if (promoted.index !== targetIdx) e.preventDefault();
      selection.setSuppressImageClick(true);
    }
    return;
  }
  if (selectedKey.value && !target?.closest(".note-block-readimage")) selection.clearImage();
  if (!target?.closest(".note-block-text")) clearSelAll();
}

/** 只读版板级键位：Ctrl+A 全选 / Ctrl+C 复制；其余键一律交原生（不编辑、不剪切、不粘贴） */
function onWindowKeydown(e: KeyboardEvent): void {
  if (!props.active || e.isComposing) return;
  const mod = e.ctrlKey || e.metaKey;
  if (!mod || e.altKey || e.shiftKey) return;
  if (e.key === "a" || e.key === "A") {
    e.preventDefault();
    selectAllBlocks();
    return;
  }
  if ((e.key === "c" || e.key === "C") && (selRange.value || selectedKey.value)) {
    e.preventDefault();
    void copySelection();
  }
}

/** 打开原图（双击图块） */
async function onImageDblClick(block: BlockView): Promise<void> {
  if (block.id <= 0 || props.ownerId <= 0) return;
  selection.clearAll();
  try {
    await props.openImage(props.ownerId, block.id);
  } catch (err) {
    console.error("打开原图失败", err);
  }
}

/** 图片加载失败 → 失效态文案（占位保留，不阻断其它块） */
function onImageError(block: BlockView): void {
  if (!brokenIds.value.includes(block.id)) brokenIds.value = [...brokenIds.value, block.id];
}

/** 宿主关板：清选区与原生残留 */
function deactivate(): void {
  selection.clearAll();
}

defineExpose({ deactivate, crossing: crossSelecting });

watch(
  () => props.blocks,
  () => {
    brokenIds.value = [];
    lastTextKey = "";
    selection.reset();
    void nextTick(autosizeAll);
  },
);

/** 视口宽度变化会重排文本 → 重算高度 */
function onViewportResize(): void {
  autosizeAll();
}

window.addEventListener("mousedown", onGlobalDown, true);
window.addEventListener("keydown", onWindowKeydown, true);
window.addEventListener("mousemove", onDocMouseMove, true);
window.addEventListener("mouseup", onDocMouseUp, true);
window.addEventListener("blur", endStuckSelection);
document.documentElement.addEventListener("mouseleave", endStuckSelection);
window.addEventListener("resize", onViewportResize);

onMounted(() => {
  void nextTick(autosizeAll);
});

onBeforeUnmount(() => {
  window.removeEventListener("mousedown", onGlobalDown, true);
  window.removeEventListener("keydown", onWindowKeydown, true);
  window.removeEventListener("mousemove", onDocMouseMove, true);
  window.removeEventListener("mouseup", onDocMouseUp, true);
  window.removeEventListener("blur", endStuckSelection);
  document.documentElement.removeEventListener("mouseleave", endStuckSelection);
  window.removeEventListener("resize", onViewportResize);
});
</script>

<template>
  <div
    ref="rootEl"
    class="bubble-block-view"
    :class="{ 'cross-selecting': crossSelecting, 'has-selection': selecting }"
    @dragstart.prevent
  >
    <p v-if="blocks.length === 0" class="bubble-blocks-empty">{{ t("bubbleView.empty") }}</p>
    <div
      v-for="(block, i) in blocks"
      :key="block.id"
      class="note-block"
      :class="{
        'note-block-readimage': block.kind === 'Image',
        'note-block-selected': selectedKey === String(block.id),
        'note-block-sel': block.kind === 'Image' && blockSelRange(i) !== null,
        'sel-crossing': selCrossKey === String(block.id) && (crossSelecting || selRange !== null),
      }"
      :data-row-id="i + 1"
      :tabindex="block.kind === 'Image' ? 0 : undefined"
      @click="block.kind === 'Image' ? onImageClick(block, $event) : undefined"
    >
      <template v-if="block.kind === 'Image'">
        <div v-if="!brokenIds.includes(block.id)" class="bubble-img-wrap">
          <img
            class="note-block-img"
            :src="blockSrc(block)"
            :alt="t('bubbleView.imageAlt')"
            draggable="false"
            @dblclick="onImageDblClick(block)"
            @error="onImageError(block)"
          />
        </div>
        <p v-else class="note-block-broken">{{ t("block.brokenImage") }}</p>
      </template>
      <textarea
        v-else
        :ref="(el) => setTextEl(String(block.id), el)"
        class="note-block-text bubble-block-text"
        :value="block.text"
        readonly
        spellcheck="false"
        rows="1"
        @focus="onTextFocus(String(block.id))"
        @mousedown="onTextMouseDown(i, $event)"
      ></textarea>
      <!-- 跨块选区高亮层：与清单详情同款（文本透明只显底色，拖选期间接管指针） -->
      <div
        v-if="
          block.kind === 'Text' &&
          (crossSelecting || selRange) &&
          (selCrossKey === String(block.id) || i === selHoverIndex || blockSelRange(i) !== null)
        "
        class="note-block-sel-overlay"
        :class="{ 'sel-live': crossSelecting }"
        :data-sel-index="i"
        aria-hidden="true"
      >
        <span :data-sel-base="0">{{ selParts(i).head }}</span
        ><span class="sel-mark" :data-sel-base="selParts(i).head.length">{{
          selParts(i).mark
        }}</span
        ><span :data-sel-base="selParts(i).head.length + selParts(i).mark.length">{{
          selParts(i).tail
        }}</span>
      </div>
    </div>
  </div>
</template>
