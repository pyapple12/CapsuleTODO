<script setup lang="ts">
import { nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import type { TodoItem } from "../../types";
import DelButton from "./DelButton.vue";
import NeonCheckbox from "./NeonCheckbox.vue";
import { t } from "../i18n";
import { useBoardRead } from "../composables/useBoardRead";
import { useGlassBar } from "../composables/useGlassBar";
import { rowElById, clearLeaving, pinLeaveHeight } from "../composables/useListRow";
import { rowMaskDead } from "../composables/useMaskDead";
import { useEmptyState } from "../composables/useEmptyState";
import { useDelConfirmGroup } from "../composables/useDelConfirmGroup";
import { bindOverlayState, syncVeils } from "../composables/useVeils";
import { rollbackAllDelConfirms } from "../composables/delConfirmBus";

// ===== 归档板（PL011.2）：已完成条目管理（勾选退回 / 删除二态）。
// 板揭示 = 动态落位（板顶=页签顶-4）+ origin 注入 scale 回弹（从归档图标飞出）；
// 三角 hintHost = 板内玻璃（V0.028 方案 B：随板缩放生长）；滑杆锚板内（right 4.5）。
// 职责切分（2026-09-27 修正，与 design 对齐）：按钮出入场（archive-fx）只在页签切换时
// 编排、由父级经 setArchiveVisible 驱动——此前误绑在开合上，收板触发按钮塌缩隐藏、
// 复开落空（第三次点击无按钮可点，用户实测）；开合只管 .open 类与动态落位。
// 行为红线（V0.015 定案）：归档行点正文 no-op；归档态不显示 note；板内浮现动画不做 =====

const props = defineProps<{
  /** 归档视图（父级经 todo_archive_list 拉取） */
  items: TodoItem[];
}>();

const emit = defineEmits<{ changed: []; opened: [] }>();

const overlay = ref<HTMLElement | null>(null);
const listEl = ref<HTMLElement | null>(null);
const isOpen = ref(false);
const btnLeaving = ref(false);
const btnEntering = ref(false);
const btnHidden = ref(false);

// —— 板内滚动套件（整板阅读 + 玻璃滑杆）：开板 listKey++ 重建 UL（重播勾选动画），
// 套件必须拆旧挂新随行——旧的一次性挂载守卫（!boardRead）让第二开板起绑在已换下
// 文档的旧 UL 上，三角/滑杆/整板阅读全失联（FIX003.3，TodoList 同款 destroy 链）
let boardRead: { sync: () => void; settle: () => void; destroy: () => void } | null = null;
let glassBar: { sync: () => void; destroy: () => void } | null = null;

/** 拆旧套件（监听/observer/三角/浮钮全清） */
function unmountScrollKit(): void {
  boardRead?.destroy();
  glassBar?.destroy();
  boardRead = null;
  glassBar = null;
}

/** 挂套件到当前 UL（listEl ref 指向 TransitionGroup 组件实例——真实 UL 须经 $el 取） */
function mountScrollKit(): void {
  const listDom = (listEl.value as unknown as { $el?: HTMLElement })?.$el ?? listEl.value;
  if (!listDom || boardRead) return;
  boardRead = useBoardRead(listDom, {
    hintHost: overlay.value?.querySelector(".board-glass") as HTMLElement,
    layout: true,
  });
  glassBar = useGlassBar(listDom, {
    anchor: overlay.value?.querySelector(".board-glass") as HTMLElement,
    inset: true,
    right: 4.5, // 几何缝心 6 左移 0.5（用户定案：微避描边亮线）
  });
}

// 帘联动注册：归档滑杆 veil = !boardOpen（板开则显、关板则隐——design 特例）
bindOverlayState("board", () => isOpen.value);

// —— 归档按钮出入场编排（archive-fx.js 1:1，定时器替代 animationend）——
// 仅页签切换时由父级调用：离清单页塌缩+粒子迸裂，回清单页粒子汇聚+回弹弹出

let animTimer: number | undefined;
const particleHost = () => document.getElementById("board") as HTMLElement | null;

/** 粒子迸裂/汇聚：18~28 颗随机 accent 圆点，从按钮中心定向飞行（播完自摘） */
function spawnParticles(mode: "in" | "out"): void {
  const host = particleHost();
  if (!host) return;
  const count = 18 + Math.floor(Math.random() * 11);
  for (let i = 0; i < count; i += 1) {
    const p = document.createElement("span");
    p.className = `archive-particle${mode === "in" ? " in" : ""}`;
    const angle = (Math.PI * 2 * i) / count + (Math.random() - 0.5) * 0.6;
    const dist = 10 + Math.random() * 8;
    p.style.left = "25px";
    p.style.top = "25px";
    p.style.setProperty("--dx", `${Math.cos(angle) * dist}px`);
    p.style.setProperty("--dy", `${Math.sin(angle) * dist}px`);
    p.addEventListener("animationend", () => p.remove());
    host.appendChild(p);
  }
}

/** 按钮显隐编排：离场 = 吸气塌缩 320ms → 隐藏 + 迸裂；入场 = 汇聚 240ms → 回弹弹出。
 * FIX010.2：掐在飞拍子必须前置到幂等守卫之前——守卫只读终态标志，320ms 塌缩
 * 拍子未落地时切页，守卫命中早退够不着拍子 → 拍子照发把按钮藏进清单页（入口
 * 隐身需再切一轮自愈）。与 design archive-fx.js 同构守卫有意分叉（其只顾粒子面） */
function setArchiveVisible(visible: boolean): void {
  window.clearTimeout(animTimer);
  if (btnHidden.value === !visible) return; // 幂等守卫：防互切误喷粒子
  btnLeaving.value = false;
  btnEntering.value = false;
  if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
    btnHidden.value = !visible;
    return;
  }
  if (visible) {
    spawnParticles("in");
    animTimer = window.setTimeout(() => {
      btnHidden.value = false;
      btnEntering.value = true; // 回弹弹出（entering 类）
    }, 240);
  } else {
    btnLeaving.value = true; // 吸气塌缩（leaving 类）
    animTimer = window.setTimeout(() => {
      btnHidden.value = true;
      btnLeaving.value = false;
      spawnParticles("out");
    }, 320);
  }
}

/** 开合归档板：开板仅 `listKey++` 重建列表（**不做开板重拉，见 T27**）+ 动态落位 + 揭示动画
 * + 450ms 后 settle（揭示中几何中间态防御）。开合都先收口未决删除确认（A2 = design setBoard
 * 首行：板开遮盖清单行、收板后板内行复见）。开板 listKey++ 强制列表重建（design renderBoard
 * 每次开板 innerHTML 重建 → 勾选态的粒子迸发/环脉冲/对勾描画在新元素上重播——Vue 持久 vnode
 * 不重建则开屏无动画，真窗口实测 2026-09-28） */
async function toggle(): Promise<void> {
  rollbackAllDelConfirms();
  const next = !isOpen.value;
  if (next) {
    emit("opened"); // 三板互斥：父级收其余两板
    listKey.value += 1;
    isOpen.value = true;
    syncVeils();
    await nextTick();
    // 动态落位（panels.js 同款）：板顶 = 页签顶再上扩 4px；揭示原点注入图标中心
    // 的板内坐标（板左缘 14px，图标中心卡内 x=20 → 板内 x=6，y=20-top）
    const board = document.getElementById("board");
    const tabsEl = document.querySelector(".tabs");
    if (board && tabsEl && overlay.value) {
      const br = board.getBoundingClientRect();
      const tr = tabsEl.getBoundingClientRect();
      const top = Math.max(0, tr.top - br.top - 4);
      overlay.value.style.top = `${top}px`;
      overlay.value.style.setProperty("--origin-x", "6px");
      overlay.value.style.setProperty("--origin-y", `${20 - top}px`);
    }
    // 开板重建 UL 后拆旧挂新：三角/滑杆/整板阅读绑定当次列表（FIX003.3）
    unmountScrollKit();
    mountScrollKit();
    // 揭示动画落定后重算滑杆/三角/收尾带（transform 中间态不取几何——V0.015 实测）
    window.setTimeout(() => {
      boardRead?.settle();
      glassBar?.sync();
    }, 450);
  } else {
    isOpen.value = false;
    syncVeils();
  }
}

/** 收板（互斥出口：详情/设置板开启时由父级调用）；已关早退 */
function close(): void {
  if (!isOpen.value) return;
  rollbackAllDelConfirms();
  isOpen.value = false;
  syncVeils();
}

defineExpose({ toggle, close, setArchiveVisible });

/** 点板空白收板（与再点按钮双出口；行内交互 stop 传播不误触） */
function onOverlayDown(e: MouseEvent): void {
  if (!isOpen.value) return; // FIX016.15：收起态透明根不得翻回开板
  if ((e.target as HTMLElement).closest(".board-glass") === null) toggle();
}

// 点板外任何位置收板（panels.js 同款 document 级）；目标已脱离文档（重渲染摘除
// 原节点）不视为板外点击，防误收
function onDocClick(e: MouseEvent): void {
  if (!isOpen.value) return;
  const t = e.target as HTMLElement;
  if (!t.isConnected) return;
  if (t.closest(".archive-overlay") || t.closest(".deleteButton")) return;
  close();
}

onMounted(() => {
  document.addEventListener("click", onDocClick);
});

onUnmounted(() => {
  document.removeEventListener("click", onDocClick);
  window.clearTimeout(animTimer);
  unmountScrollKit();
  restoreTimers.forEach((handle) => window.clearTimeout(handle));
  restoreTimers.clear();
  disposeEmptyState();
});

// —— 二态确认删除（与清单同款；FIX005.24 收敛至 useDelConfirmGroup）——

// 列表重建计数：开板时勾选态粒子/环/描画动画重播（design renderBoard 重建语义）
const listKey = ref(0);

// 空态显隐（删末条动画定案 2026-09-30；FIX005.24 收敛至 useEmptyState）：
// TransitionGroup 恒挂载（不再与空态 v-if/v-else 互斥——删末条走分支整体卸载时
// leave 无机会播 = 瞬间消失，CDP 实测），空态文案延至末条 leave 播完（after-leave）
// 出现；无 leave 路径（清空两段式 DOM 直改）由定时器兜底置位
const {
  showEmpty,
  onAfterLeave,
  dispose: disposeEmptyState,
} = useEmptyState(() => props.items.length);

const { confirmingId, setDelRef, onPress, onConfirm, onCancel } = useDelConfirmGroup<TodoItem>(
  async (item) => {
    try {
      await invoke("todo_remove", { id: item.id });
      emit("changed");
    } catch (err) {
      console.error("删除失败", err);
    }
  },
);

// FIX007.9 收敛：退场钉高走 useListRow 共享件（导入名即模板 @before-leave 绑定名）

// 罩死判定取元素入口（FIX007.9 共享件；页选择器 = 归档浮层）
function rowEl(id: number): HTMLElement {
  return rowElById(".archive-overlay", id);
}

/** 勾选退回（⑥ = design 归档分支时序 1:1）：invoke 成功后**乐观置位**——勾选框
 * 熄灭 + 删除线摘除（design input.checked=false + 摘 is-done 的立即置位，退回视觉
 * 起播），300ms 主拍播完才塌缩离场。逐行状态 + 逐行拍子（FIX003.5）：单值
 * restoringId 在快速连点时被第二行抢写（首行退回动画闪回 = 挂假勾行），单句柄
 * 拍子被 clearTimeout 掐死（TodoList toggleTimer 同根）——改 Set + Map<id, handle> */
const restoringIds = ref(new Set<number>());
const restoreTimers = new Map<number, number>();
// FIX010.12 登记维持现状：与 TodoList.toggle 同构状态机（登记理由见彼处注释）
async function restore(item: TodoItem): Promise<void> {
  if (rowMaskDead(rowEl(item.id))) return; // 罩死行退回失效（2026-10-18 用户定案：归档纳入罩死）
  // FIX007.4 in-flight 守卫：主拍在飞二次点击忽略（与 TodoList toggle 同病同修）
  if (restoreTimers.has(item.id)) return;
  // FIX008.7：哨兵先行覆盖 await 在飞期（TodoList 同款）；失败摘哨兵防行锁死
  restoreTimers.set(item.id, 0);
  try {
    await invoke("todo_toggle", { id: item.id });
    restoringIds.value.add(item.id);
    clearTimeout(restoreTimers.get(item.id));
    restoreTimers.set(
      item.id,
      window.setTimeout(() => {
        restoreTimers.delete(item.id);
        // 末拍收口：提前拍的 changed 会全量重拉，截断其他行在飞的主拍
        if (restoreTimers.size === 0) emit("changed");
      }, 300), // 主拍 300ms（用户定案）
    );
  } catch (err) {
    restoreTimers.delete(item.id); // FIX008.7：失败摘哨兵
    // FIX009.2：失败路径参与末拍收口（TodoList 同构）
    if (restoreTimers.size === 0) emit("changed");
    console.error("退回失败", err);
  }
}

// restoringIds 的清空必须等 items 真正更新移除该行之后（flush post）：changed 后
// refresh 是异步的——同步清会让该行在离场前恢复勾选态（粒子动画重播 + 删除线闪回，
// 真窗口实测 2026-09-28）。逐行摘除（FIX003.5）：仅清已从视图消失的 id，交错刷新
// （如删除重拉）不抢走在飞主拍行的退回视觉
watch(
  () => props.items,
  () => {
    if (restoringIds.value.size === 0) return;
    const present = new Set(props.items.map((it) => it.id));
    for (const id of [...restoringIds.value]) {
      if (!present.has(id)) restoringIds.value.delete(id);
    }
  },
  { flush: "post" },
);
</script>

<template>
  <!-- 归档按钮：常驻清单页左上角（非清单页由父级 hidden 控制） -->
  <button
    class="deleteButton"
    :class="{ open: isOpen, leaving: btnLeaving, entering: btnEntering }"
    :hidden="btnHidden"
    :aria-label="t('archive.tooltip')"
    @click="toggle"
  >
    <svg class="bin" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" aria-hidden="true">
      <path
        fill="#B5BAC1"
        stroke="#B5BAC1"
        stroke-width="1"
        stroke-linejoin="round"
        d="M0 2a1 1 0 0 1 1-1h14a1 1 0 0 1 1 1v2a1 1 0 0 1-1 1v7.5a2.5 2.5 0 0 1-2.5 2.5h-9A2.5 2.5 0 0 1 1 12.5V5a1 1 0 0 1-1-1zm2 3v7.5A1.5 1.5 0 0 0 3.5 14h9a1.5 1.5 0 0 0 1.5-1.5V5zm13-3H1v2h14zM5 7.5a.5.5 0 0 1 .5-.5h5a.5.5 0 0 1 0 1h-5a.5.5 0 0 1-.5-.5"
      ></path>
    </svg>
    <span class="tooltip">{{ t("archive.tooltip") }}</span>
  </button>

  <div ref="overlay" class="archive-overlay" :class="{ open: isOpen }" @mousedown="onOverlayDown">
    <div class="board-glass">
      <p class="board-title title-plate">
        {{ t("archive.completed", { count: items.length }) }}
      </p>
      <p v-if="showEmpty" class="empty">{{ t("archive.empty") }}</p>
      <!-- 裁剪层（只负责把列表的负外边距溢出裁掉；浮钮是玻璃卡的子元素，
           玻璃卡自己一旦裁剪就会把"滑到底部"的 thumb 切掉 → 故裁剪下沉到这一层） -->
      <div class="board-clip">
        <TransitionGroup
          ref="listEl"
          tag="ul"
          name="todo"
          id="archive-list"
          class="board-list board-read"
          :key="listKey"
          :duration="320"
          @before-leave="pinLeaveHeight"
          @leave-cancelled="clearLeaving"
          @after-leave="onAfterLeave"
        >
          <li v-for="item in items" :key="item.id" class="todo-item">
            <!-- 整行点击驱动勾选退回（design 语义：checkbox pointer-events 关闭，
               行 click 触发 toggle；删除钮 stop 自有语义）。data-row-id = 罩死判定
               取行入口（rowElById，2026-10-18 归档纳入罩死） -->
            <div
              class="todo-row"
              :data-row-id="item.id"
              :class="{ 'is-done': !restoringIds.has(item.id) }"
              @click="restore(item)"
            >
              <NeonCheckbox :checked="!restoringIds.has(item.id)" />
              <span class="t-text">{{ item.text }}</span>
              <DelButton
                :ref="(el) => setDelRef(item.id, el as InstanceType<typeof DelButton>)"
                :confirming="confirmingId === item.id"
                @press="onPress(item)"
                @confirm="onConfirm(item)"
                @leave="onCancel(item)"
              />
            </div>
          </li>
        </TransitionGroup>
      </div>
    </div>
  </div>
</template>

<!-- 归档按钮/浮层/行样式均已全局挂载（main.ts） -->
