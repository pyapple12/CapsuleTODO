<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch, watchEffect } from "vue";
import { invoke } from "@tauri-apps/api/core";
import type { TodoItem, TodoView } from "../../types";
import { UI_TEXT_MAX_LEN } from "../../types";
import DelButton from "./DelButton.vue";
import NeonCheckbox from "./NeonCheckbox.vue";
import { t } from "../i18n";
import { rowMaskDead, syncMaskDead } from "../composables/useMaskDead";
import { rowElById, clearLeaving, pinLeaveHeight } from "../composables/useListRow";
import { useEmptyState } from "../composables/useEmptyState";
import { useDelConfirmGroup } from "../composables/useDelConfirmGroup";
import { useScrollKit } from "../composables/useScrollKit";
import {
  deferDuringDrag,
  installDragHooks,
  isSuppressed,
  type DragCtx,
} from "../composables/useDragReorder";
import { expectedOrderMatches } from "../composables/dragHandoff";
import { shouldIgnoreImeEnter } from "../composables/imeEnter";

// ===== 清单页（PL010.4 换装实验场形态）：行模板 1:1（NeonCheckbox + t-text +
// DelButton 二态 + age-alert 黄红提醒）+ TransitionGroup 出入场（0.3s 显式 duration——
// 遮挡 webview 不派发动画事件）+ 罩死禁交互 + DelButton 单实例收口。
// PL013.3a 补挂点：ul 补 id=todo-active（useMaskDead/useVeils/drag 机制按 id 找容器）+
// 玻璃滑杆（inset）与整板阅读（skipDuringDrag）——design 主窗挂点补齐 =====

const props = defineProps<{
  /** 清单排序视图（父级经 todo_list 拉取；含龄期档位） */
  items: TodoView[];
}>();

const emit = defineEmits<{
  changed: [];
  openDetail: [item: TodoItem, anchor: { x: number; y: number }];
  /** 勾选入档成功（A7：详情板若正开着这条随行收起——design 勾选分支同款联动） */
  archived: [item: TodoItem];
  /** 行离场动画结束（detail 在归档动画后再关板；FIX015.9） */
  rowLeave: [id: number];
}>();

const listEl = ref<HTMLElement | null>(null);

/** 拖拽交接期的显示缓冲（PATCH002.89）：ghost 未撤前不直接渲染父级新数据，
 * 命中 expectedIds 后与撤 ghost 同一任务写回，避免旧序/首行中间帧 */
const renderItems = ref<TodoView[]>(props.items);

/** 未完成行（排序视图已由 Rust 裁决，此处不再排序只过滤） */
const active = computed(() => renderItems.value.filter((it) => !it.done));

// —— DelButton 二态单实例（FIX005.24 收敛至 useDelConfirmGroup）：全列表同时
// 只允许一行处于确认态；再点执行 = 删除 + 变更上抛 ——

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

// —— 勾选 / 点击语义 ——

// FIX007.9 收敛：rowEl 定位走 useListRow 共享件（页选择器参数化）
function rowEl(id: number): HTMLElement {
  return rowElById("#page-todos", id);
}

/** 勾选翻转（⑥ = design 勾选分支时序 1:1）。勾选视觉用 **DOM 直改**（input.checked
 * + 删除线类，= design 的 input.checked=true 立即置位）——不能走响应式乐观置位：
 * item.done=true 会瞬时触发 active computed 重算把行从列表剔除（比主拍快），勾选
 * 视觉没机会播 = "勾选瞬间坍缩"（真窗口实测 2026-09-28）。
 * 勾选视觉播 300ms 主拍，播完 emit changed（行离场）+ archived（详情联动） */
/** 逐行勾选主拍定时器（id → handle，FIX003.5）：单句柄版在 300ms 内连勾两行时
 * clearTimeout 掐死前行拍子——前行 archived 上抛丢失（A7 详情联动失效）、离场搭
 * 后行拍子。每行各自 300ms 到点互不取消；changed 由末拍收口一次（提前收口的
 * 全量重拉会把其他行在飞的主拍截断，"勾选瞬间坍缩"换入口复活） */
const toggleTimers = new Map<number, number>();
// FIX010.12 登记维持现状：本函数与 ArchiveOverlay.restore 约 30 行同构状态机
// （哨兵先行→await→乐观视觉→300ms 拍子→末拍收口→catch 摘+收口）——FIX007.4/
// 008.7/009.2 三轮修复均双写同构补丁（漂移成本实证）。收敛 useToggleBeat 需注入
// archived 上抛 vs restoringIds 视觉集差异，收益与 FIX007.9 消歧件裁量同级（收益
// 低风险高）；第三处同构出现时再做（rule of three）
async function toggle(item: TodoItem): Promise<void> {
  if (rowMaskDead(rowEl(item.id))) return; // 罩死行勾选失效（V0.022 定案）
  // FIX007.4 in-flight 守卫：主拍在飞的同名行二次点击直接忽略（无守卫时第二次
  // invoke 把落库翻回，拍子到点刷新行"弹回" = 勾选意图被静默撤销）
  if (toggleTimers.has(item.id)) return;
  const wasUndone = item.done === false; // 未完成 → 勾选入档方向
  // FIX008.7：哨兵先行——await 在飞期（IPC 往返本地 1~10ms，被杀软/高载拖长时
  // 可被人手双击命中）也受上方守卫保护；失败路径必须摘哨兵，否则该行永久
  // has=true 再也点不动
  toggleTimers.set(item.id, 0);
  try {
    await invoke("todo_toggle", { id: item.id });
    // 乐观视觉置位（DOM 直改，绕开响应式——见上注）
    const row = rowEl(item.id);
    const input = row.querySelector("input");
    if (input) input.checked = wasUndone;
    row.querySelector(".t-text")?.classList.toggle("is-done-text", wasUndone);
    // 同行再点重挂自家拍子（design row._moveTimer 同款）；跨行拍子互不取消
    clearTimeout(toggleTimers.get(item.id));
    toggleTimers.set(
      item.id,
      window.setTimeout(() => {
        toggleTimers.delete(item.id);
        if (wasUndone) emit("archived", item); // A7 联动随自家拍子逐行上抛
        if (toggleTimers.size === 0) emit("changed"); // 末拍收口
      }, 300), // 勾选动效主拍 300ms（用户定案）
    );
  } catch (err) {
    toggleTimers.delete(item.id); // FIX008.7：失败摘哨兵防行锁死
    // FIX009.2：失败路径参与末拍交接——摘到 0 时收口（否则行 1 主拍到点 size
    // 已非首发态，本轮 changed 整体丢失，行滞留"视觉已勾"）
    if (toggleTimers.size === 0) emit("changed");
    console.error("勾选失败", err);
  }
}

// FIX007.9 收敛：退场钉高走 useListRow 共享件（pinLeaveHeight 导入名即模板绑定名）

let clickTimer: number | undefined;
function onRowClick(item: TodoItem, e: MouseEvent): void {
  // 编辑态点击抑制（用户定案）：编辑中点任何位置都只是结束编辑，绝不开详情——
  // 点自己行 = 收回输入框焦点（仅行内空白区；点输入框本体保留原生光标落点）；
  // 点其他行 = 提交后离开。
  // 判据含 pendingExit（已提交待切回）态：rename IPC 极快，blur 提交后主窗 refresh
  // 可在 click 事件前清掉 editingId（用户实测 bug 复发根因）
  if (editingId.value !== null || pendingExitId.value !== null) {
    const editingNow = editingId.value ?? pendingExitId.value;
    if (editingNow === item.id) {
      // 点输入框本体不调 focusEditEnd：click 自输入框冒泡而来，原生光标刚落到
      // 点击处，重聚焦会把位置重钉行尾（用户实测 bug）；只拦行内空白区/勾选框
      // 的点击。FIX005.19：聚焦走 DOM 直查——v-for 模板 ref 被 Vue 收集为数组，
      // editEl.value?.focus() 恒静默失效（本文件同款坑自记）
      if (!(e.target as HTMLElement).closest(".t-edit")) {
        focusEditEnd();
      }
    } else if (editingId.value !== null) {
      // 仍有未提交编辑（pendingExit 态则 rename 已落库，无需二次提交）
      const editing = props.items.find((t) => t.id === editingId.value);
      if (editing) commitEdit(editing);
    }
    return;
  }
  // FIX009.4：离场塌缩窗口（320~480ms 无 mask-dead）交互防幽灵面——条目已删
  // 则静默忽略（开详情/勾选 toggle 均不再携死条目快照；编辑态分支用 editingId
  // 做主体不涉 item，保持其先行的抑制语义不受影响）
  if (!props.items.some((it) => it.id === item.id)) return;
  // 勾选框坐标分流（A10 = design todos.js 行 click 分支 1:1）：点中勾选框范围 =
  // 勾选入档（不受拖拽落点抑制约束——design suppress 只拦开详情）；点正文 = 开详情
  const row = e.currentTarget as HTMLElement;
  const cb = row.querySelector(".neon-checkbox")?.getBoundingClientRect();
  const inBox =
    cb != null &&
    e.clientX >= cb.left &&
    e.clientX <= cb.right &&
    e.clientY >= cb.top &&
    e.clientY <= cb.bottom;
  if (inBox) {
    void toggle(item);
    return;
  }
  if (isSuppressed()) return; // 拖拽落点抑制（useDragReorder 350ms 窗口）
  if (rowMaskDead(rowEl(item.id))) return;
  clearTimeout(clickTimer);
  // 行中心视口坐标随行上抛（A3：详情板飞出原点 = 被点行中心）
  const anchor = (() => {
    const r = row.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
  })();
  clickTimer = window.setTimeout(() => {
    // FIX010.1：拍子到点复核——click 时刻校验 ≠ 180ms 后的事实（武装期间条目
    // 可被删，如删除二态第二击与单击拍子窗口重叠），已删则静默放弃不开幽灵板
    if (!props.items.some((it) => it.id === item.id)) return;
    emit("openDetail", item, anchor);
  }, 180);
}

function onRowDblClick(item: TodoItem): void {
  // FIX010.1：掐已武装拍子前置——条目已删早退发生在 clearTimeout 之后会留下
  // 未掐的开板拍子（同窗口同后果）
  clearTimeout(clickTimer);
  // FIX014.10：勾选 300ms 主拍内双击该行不得进入编辑——否则行归档后 editingId
  // 悬挂，后续单击被编辑态分支整片吞掉。只加这一道早退，不扩大状态机。
  if (toggleTimers.has(item.id)) return;
  // FIX009.4：离场塌缩窗口双击防幽灵编辑——已删条目不进行内编辑态
  if (!props.items.some((it) => it.id === item.id)) return;
  // 已在编辑本条（含 pendingExit 态）= 双击选词/双击行内的原生行为，不重启
  // 编辑流程——startInlineEdit 会把 editDraft 复位回已存文本（丢未保存草稿）
  // 并把光标重钉行尾（与单击同根：行级处理器截胡输入框内操作）
  if ((editingId.value ?? pendingExitId.value) === item.id) return;
  // FIX013.4：罩死行/拖拽收场抑制窗内不进编辑（对齐 BubblesView 同构两查与
  // 本文件单击侧）；置于同条守卫之后——编辑本条时双击是选词原生行为（1665b52
  // 定案），不得被抑制窗/罩死误拦
  if (isSuppressed()) return;
  if (rowMaskDead(rowEl(item.id))) return;
  startInlineEdit(item);
}

// —— 行内改标题（双击；≤12 字与详情板同规） ——

const editingId = ref<number | null>(null);
const editDraft = ref("");

function startInlineEdit(item: TodoItem): void {
  // FIX013.3：换条编辑先掐上一条的待退残留（时序：A 提交在飞 → 双击 B → A 落库
  // 置待退 → 旧兜底拍子到点无条件清 editingId 强拆 B 编辑器）；清残留后 A 的
  // 切回走数据到达 watch 正常路——editingId 已易主，A 的待退本已无意义
  if (pendingExitTimer !== undefined) {
    window.clearTimeout(pendingExitTimer);
    pendingExitTimer = undefined;
  }
  pendingExitId.value = null;
  editingId.value = item.id;
  editDraft.value = item.text;
  startEditFocusFlow(); // 挂载聚焦 + 80ms 重申（光标行尾）
}

// 编辑框挂载即聚焦 + 光标行尾（PL018 光标不显示根治）：DOM 直查——v-for 内
// 模板 ref 被 Vue 收集为数组，`.focus()` 调用抛 TypeError 静默死亡（CDP 实测
// focus 从未被调用，"全选也从未出现过"同根因）；挂载后 80ms 重申兜底
//（CDP 实测挂载瞬间有一次性焦点重置回 BODY，重申在其后必然生效）
function focusEditEnd(): void {
  const inp = document.querySelector<HTMLInputElement>(".t-edit");
  if (!inp) return;
  inp.focus();
  const len = inp.value.length;
  inp.setSelectionRange(len, len);
}

function startEditFocusFlow(): void {
  void nextTick(focusEditEnd);
  window.setTimeout(focusEditEnd, 80);
}

/** 提交后待退出编辑的条目 id：editingId 保持到 refresh 数据到达（该条 text 变新值）
 * 才切回文本元素——消除"切回瞬间显示旧文本 → 刷新跳新文本"的闪帧（用户实测）；
 * 1.5s 超时兜底防 refresh 失败卡编辑态 */
const pendingExitId = ref<number | null>(null);
let pendingExitTimer: number | undefined; // FIX013.3：兜底拍子句柄（换条编辑时须掐）

/** FIX014.30：输入法组字中的 Enter 只选词，不提交行内标题。 */
function onEditEnter(item: TodoItem, e: KeyboardEvent): void {
  if (shouldIgnoreImeEnter(e)) return;
  void commitEdit(item);
}

async function commitEdit(item: TodoItem): Promise<void> {
  const text = editDraft.value.trim();
  if (!text || text === item.text) {
    editingId.value = null;
    return;
  }
  try {
    await invoke("todo_rename", { id: item.id, text });
    emit("changed");
    // FIX013.3：提交在飞期用户已切到他条编辑（editingId 易主）则跳过待退态——
    // 旧形态无条件置位 + 1500ms 兜底无条件清 editingId，会强拆新行编辑器
    //（聚焦元素被摘不派发 blur，新行草稿丢失）；本条仍在编辑才挂待退态
    if (editingId.value === item.id) {
      pendingExitId.value = item.id; // 退出编辑延到数据到达（watch props.items 兜底超时）
      pendingExitTimer = window.setTimeout(() => {
        if (pendingExitId.value === item.id) {
          pendingExitId.value = null;
          editingId.value = null;
        }
      }, 1500);
    }
  } catch (err) {
    console.error("改名失败", err); // input 保留：失败可就地重试
  }
}

// 内容增删后罩死复核（滚动监听经 useGlassBar 钩子已通；此处补重渲染路径）。
// Vue 冻结防线（PL013 红线）：拖拽 engaged 期间外部 items 到达不重渲染——重挂 DOM
// 与虚拟 DOM 打架防线；落点收场 rerender 统一重拉
watchEffect(
  () => {
    void props.items.length; // 依赖收集（FIX009.3：必须先于早退——拖拽期重跑若
    // 零依赖登记即返回，effect 从此失活，收场 rerender 复核承诺落空）
    syncMaskDead("todo-active");
    if (deferDuringDrag()) return; // 冻结期跳过（拖拽收场 rerender 统一复核）
  },
  { flush: "post" }, // PATCH002.19：改 post——pre 跑在 DOM 更新前，首次装载恒扫空
);

// 主窗挂点（design glass-bar.js 同款）：滑杆 inset + 整板阅读 skipDuringDrag。
// 挂载时机（泄漏教训 2026-09-28）：此前用 rAF 链轮询等 .list 入 DOM——组件卸载后
// rAF 闭包仍存活，切页往返会给新 DOM 重复挂载滑杆/三角且无人清理（白板页黄三角
// 残留的根因）。改为 items 长度 watch + nextTick：挂载时机与数据到达对齐；
// composable 在异步上下文挂载时生命周期钩子失效（无组件实例），destroy 由本组件
// 持有，重挂/卸载时显式调用（FIX005.24 收敛至 useScrollKit）
// 整板阅读套件：滑杆 + 阅读三角挂卸显式管理
const scrollKit = useScrollKit(listEl, {
  boardRead: { skipDuringDrag: true },
  glassBar: { inset: true },
  mountedFlag: { key: "mounted", hostId: "todo-active" },
});
const mountScrollKit = scrollKit.mount;
const unmountScrollKit = scrollKit.unmount;
const setPinned = scrollKit.setPinned;

// —— PATCH002.89 拖拽收场交接（详情板 .82 同款）——
// 收场保留 ghost，父级数据到达后仅当活动行顺序命中 expectedIds 时才在同一任务
// 撤 ghost + 换行 key + 写显示缓冲；旧刷新响应不能把列表打回旧序。
const HANDOFF_TIMEOUT_MS = 500;
const rowEpoch = ref(0);
const dragRemounting = ref(false);
interface DragHandoff {
  ghost: HTMLElement;
  expectedIds: number[] | null;
  atBottom: boolean;
  /** 交接前的视口偏移（同轮 nextTick 只兜底“被夹回 0”，不做跨帧恢复） */
  scrollTop: number;
}
let pendingHandoff: DragHandoff | null = null;
let handoffFallback: number | undefined;

/** 当前清单滚动容器（TransitionGroup template ref 的 $el 也指向它） */
function listContainer(): HTMLElement | null {
  return document.getElementById("todo-active");
}

/** 活动行 id 序（done 项不参与拖拽排序） */
function displayedIds(list: TodoView[]): number[] {
  return list.filter((it) => !it.done).map((it) => it.id);
}

/** 收场时是否贴底（ghost 仍占高，此刻测得的底部是有效贴底态） */
function isAtBottom(): boolean {
  const el = listContainer();
  return el ? el.scrollTop + el.clientHeight >= el.scrollHeight - 1 : false;
}

/** 同一任务交接：撤 ghost + 行重建 + 写显示缓冲；只让浏览器 paint 最终列表 */
function finishHandoff(list: TodoView[]): void {
  const pending = pendingHandoff;
  if (!pending) {
    renderItems.value = list;
    return;
  }
  pendingHandoff = null;
  if (handoffFallback !== undefined) {
    window.clearTimeout(handoffFallback);
    handoffFallback = undefined;
  }
  pending.ghost.remove();
  dragRemounting.value = true;
  rowEpoch.value += 1;
  renderItems.value = list;
  void nextTick(() => {
    const el = listContainer();
    if (el) {
      if (pending.atBottom) {
        el.scrollTop = el.scrollHeight;
      } else if (el.scrollTop < 1 && pending.scrollTop >= 1) {
        // 同一轮 nextTick 兜底：部分浏览器在 keyed 全量替换时会把 scrollTop 夹到 0；
        // 此时新 DOM 已就位、尚未 paint，补回仍是零可见帧（不改变正常稳定路径）
        el.scrollTop = Math.min(pending.scrollTop, Math.max(0, el.scrollHeight - el.clientHeight));
      }
    }
    syncMaskDead("todo-active"); // 行全量换 key 后重扫罩死态（滚动位置未变，scroll 事件不会补）
    setPinned(pending.atBottom);
    dragRemounting.value = false;
  });
}

/** 收到拖拽收场：登记 ghost/目标序，触发父级重拉；数据命中目标序才交接 */
function beginHandoff(ctx?: DragCtx): void {
  const ghost = ctx?.ghost;
  if (!ghost) {
    emit("changed");
    return;
  }
  if (pendingHandoff) {
    // 连续拖拽取代上一轮：旧 ghost 立即撤掉，定时器重挂
    pendingHandoff.ghost.remove();
    if (handoffFallback !== undefined) window.clearTimeout(handoffFallback);
  }
  pendingHandoff = {
    ghost,
    expectedIds: ctx?.expectedIds ?? null,
    atBottom: isAtBottom(),
    scrollTop: listContainer()?.scrollTop ?? 0,
  };
  setPinned(false); // 交接期间别让 RO 按 ghost/旧行中间高度贴底
  handoffFallback = window.setTimeout(() => {
    handoffFallback = undefined;
    // 重排失败 / 重拉失败 / 数据序异常：兜底撤 ghost，显示当前真实数据，不永久卡住
    finishHandoff(props.items);
  }, HANDOFF_TIMEOUT_MS);
  emit("changed"); // 父级重拉（commit 已完成，读到的是新序）
}

watch(
  () => props.items,
  (list) => {
    if (deferDuringDrag()) return; // 拖拽期冻结显示；收场 rerender 会重拉
    if (!pendingHandoff) {
      renderItems.value = list;
      return;
    }
    if (!expectedOrderMatches(displayedIds(list), pendingHandoff.expectedIds)) return;
    finishHandoff(list);
  },
  { flush: "pre" },
);

// 拖拽钩子安装（本组件只装一次——气泡组件重复调用幂等覆盖，钩子语义一致）
installDragHooks({
  cancelPendingClick: () => clearTimeout(clickTimer),
  markSuppress: () => {}, // suppress 时间戳在 useDragReorder 模块内自持，无需写回
  rerenderTodos: (ctx) => beginHandoff(ctx),
  rerenderBubbles: () => {}, // 气泡路 rerender 由 BubblesView 覆盖注册
});

// items 到达/清空 → 渲染完成后挂载（覆盖首挂与重建两种时机）
watch(
  () => props.items.length,
  () => {
    void nextTick(mountScrollKit);
  },
);

// 行内编辑退出时机（用户实测闪帧修复）：refresh 数据到达且该条文本已更新为新值
// 时才退出编辑态——文本元素直接以新文本首现，无"旧文本→新文本"中间帧
watch(
  () => props.items,
  (list) => {
    // FIX014.10 / FIX015.9：编辑中的条目可能被托盘预览勾选归档。判断“已离开显示集”
    // 必须用 !done，而不是 props.items 是否存在（done 行仍在 props 里）。
    const editing =
      editingId.value != null ? list.find((t) => t.id === editingId.value) : undefined;
    if (editingId.value != null && (!editing || editing.done)) {
      // 行已归档：先把尚未提交的行内标题落库，再清编辑态；不能让 watcher 静默丢草稿。
      if (editing) {
        const draft = editDraft.value.trim();
        if (draft && draft !== editing.text) {
          void invoke("todo_rename", { id: editing.id, text: draft })
            .then(() => emit("changed"))
            .catch((err) => console.error("归档时提交行内编辑失败", err));
        }
      }
      editingId.value = null;
      pendingExitId.value = null;
      if (pendingExitTimer !== undefined) {
        window.clearTimeout(pendingExitTimer);
        pendingExitTimer = undefined;
      }
    }
    if (pendingExitId.value === null) return;
    const it = list.find((t) => t.id === pendingExitId.value);
    if (!it || it.done) {
      pendingExitId.value = null;
      editingId.value = null;
    } else if (it.text === editDraft.value.trim()) {
      pendingExitId.value = null;
      editingId.value = null;
    }
  },
  { deep: true },
);

// —— 空态显隐（FIX005.24 收敛至 useEmptyState，与归档/气泡同款共存渲染）——
const {
  showEmpty,
  onAfterLeave: onEmptyAfterLeave,
  dispose: disposeEmptyState,
} = useEmptyState(() => active.value.length);

/** TransitionGroup 行离场结束：透传 id，App 据此在动画结束后关闭对应详情板。 */
function onAfterLeave(el: Element): void {
  onEmptyAfterLeave();
  const row = (el as HTMLElement).querySelector<HTMLElement>(".todo-row");
  const id = Number(row?.dataset.rowId);
  if (Number.isInteger(id) && id > 0) emit("rowLeave", id);
}

// v-else 切换重建 ul 兜底（items 长度不变但 ul 换元素的场景）：观测 section.list
// 子树替换即重挂
let rebuildObserver: MutationObserver | null = null;

onMounted(() => {
  rebuildObserver = new MutationObserver(() => {
    const ul =
      (listEl.value as unknown as { $el?: HTMLElement })?.$el ??
      (listEl.value as HTMLElement | null);
    if (!ul) return;
    if (ul.dataset.mounted !== "1") {
      unmountScrollKit();
      mountScrollKit();
    }
  });
  rebuildObserver.observe(document.querySelector(".list") ?? document.body, {
    childList: true,
  });
  void nextTick(mountScrollKit);
});

onUnmounted(() => {
  clearTimeout(clickTimer);
  toggleTimers.forEach((handle) => clearTimeout(handle));
  toggleTimers.clear();
  if (handoffFallback !== undefined) window.clearTimeout(handoffFallback);
  pendingHandoff?.ghost.remove();
  pendingHandoff = null;
  rebuildObserver?.disconnect();
  unmountScrollKit();
  disposeEmptyState();
});
</script>

<template>
  <section class="list">
    <p v-if="showEmpty" class="empty">{{ t("todo.empty") }}</p>
    <!-- board-read/glass-scroll 写进静态 class（沿 #bubble-list / #detail-note 先例）：
         空态切换等结构重建时新元素**天生带套件类**，不留"类缺席 → 原生滑轨现形"的
         空窗；套件挂载只是幂等补挂（拖拽收场不再重建 <ul>） -->
    <TransitionGroup
      ref="listEl"
      tag="ul"
      name="todo"
      id="todo-active"
      class="group board-read glass-scroll"
      :class="{ 'drag-remounting': dragRemounting }"
      :css="!dragRemounting"
      :duration="320"
      @before-leave="pinLeaveHeight"
      @leave-cancelled="clearLeaving"
      @after-leave="onAfterLeave"
    >
      <li v-for="item in active" :key="`${rowEpoch}-${item.id}`" class="todo-item">
        <div
          class="todo-row"
          :data-row-id="item.id"
          @click="onRowClick(item, $event)"
          @dblclick="onRowDblClick(item)"
        >
          <NeonCheckbox :checked="item.done" />
          <input
            v-if="editingId === item.id"
            v-model="editDraft"
            class="t-edit"
            :maxlength="UI_TEXT_MAX_LEN"
            @keydown.enter="onEditEnter(item, $event)"
            @blur="commitEdit(item)"
            @keydown.esc="editingId = null"
          />
          <span v-else class="t-text" :class="{ 'is-done-text': item.done }">{{ item.text }}</span>
          <DelButton
            :ref="(el) => setDelRef(item.id, el as InstanceType<typeof DelButton>)"
            :confirming="confirmingId === item.id"
            @press="onPress(item)"
            @confirm="onConfirm(item)"
            @leave="onCancel(item)"
          />
          <span v-if="item.has_note" class="note-dot" :title="t('todo.hasNote')"></span>
        </div>
        <p v-if="item.age_level === 'Yellow'" class="age-alert age-alert--yellow">
          {{ t("todo.ageYellow") }}
        </p>
        <p v-else-if="item.age_level === 'Red'" class="age-alert age-alert--red">
          {{ t("todo.ageRed") }}
        </p>
      </li>
    </TransitionGroup>
  </section>
</template>

<!-- 行样式已全局挂载（styles/todos.css 经 main.ts）——归档行复用同款需全局作用域 -->
