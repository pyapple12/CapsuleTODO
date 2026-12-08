<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

// IPC DTO 镜像类型统一收敛在 types.ts（单一来源 = Rust serde 结构，防多处声明漂移）
import type { BubbleItem, BubbleSnapshot, PrefsView, TodoItem, TodoView } from "./types";
import AddBar from "./src/components/AddBar.vue";
import TabsBar from "./src/components/TabsBar.vue";
import TodoList from "./src/components/TodoList.vue";
import DetailOverlay from "./src/components/DetailOverlay.vue";
import ArchiveOverlay from "./src/components/ArchiveOverlay.vue";
import SettingsOverlay from "./src/components/SettingsOverlay.vue";
import BubblesView from "./src/components/BubblesView.vue";
import WhiteboardView from "./src/components/WhiteboardView.vue";

import { initTitleParticles } from "./src/composables/titleParticles";
import { useThresholdDrag } from "./src/composables/useThresholdDrag";
import { useDragReorder } from "./src/composables/useDragReorder";
import { rollbackAllDelConfirms } from "./src/composables/delConfirmBus";
import { syncGlassBars } from "./src/composables/useGlassBar";
import { syncHints } from "./src/composables/useBoardRead";
import { latestOnly } from "./src/composables/latestOnly";
import { boardOpen } from "./src/composables/useVeils";
import { isEffectivelyFocused } from "./src/composables/focusState";
import { applyLocaleTag, initLanguage, setLanguageMode, t, type LanguageMode } from "./src/i18n";

const titleEl = ref<HTMLHeadingElement | null>(null);
const topbarEl = ref<HTMLElement | null>(null);
// 粒子引擎句柄：仅持有 destroy（固定暗色，无换色 refresh）
// （shallowRef：volar 对裸 let 的模板收窄会把回调内赋值判成 never，实测 TS2339）
const titleFX = shallowRef<{ destroy: () => void } | null>(null);
// FIX013.5：两套件清理句柄——套件在 onMounted 异步上下文初始化，其内部卸载钩子
// 不生效（Vue 铁律），destroy 由顶层 onUnmounted 显式调用
let titleFXDestroy: (() => void) | null = null;
let dragDestroy: (() => void) | null = null;

// 拖拽机制安装（PL013：document 级 mousedown/mousemove/mouseup + blur 收尾，
// App 顶层一次安装，机制对全部 DRAG_TARGETS 生效）
useDragReorder();

// PL011 管线：分态纱浓度由 .focused class 驱动——初值经 isFocused 查询兜底，
// 此后随 Rust 的 window-focus 事件翻转（窗口恒纯 alpha 透明，2026-09-28 定案）
const windowFocused = ref(false);
let unlistenFocus: UnlistenFn | undefined;
// 拖拽中标记（PATCH002.61）：原生窗口拖拽循环会给出**成对** `Focused(false/true)` 抖动——
// 拖拽期间把它视作"仍聚焦"，避免系统背板 / 纱态被误摘再挂（"磨砂闪烁"）
const windowDragging = ref(false);
/** FIX015.34：原生拖拽的 Focused(false/true) 抖动期间仍按聚焦绘纱，统一 CSS/背板语义。 */
const effectiveFocused = computed(() =>
  isEffectivelyFocused(windowFocused.value, windowDragging.value),
);
/** 安全阀（ms）：`drag-end` 因故未到（事件丢失 / 异常路径）时最多屏蔽焦点这么久 */
const DRAG_SAFETY_MS = 10_000;
let dragSafetyTimer: number | undefined;
let unlistenDragEnd: UnlistenFn | undefined;
// 关窗 T 腿句柄（FIX004.19 T+R3 双腿）：白板组件引用供关窗前强制落库
let unlistenClose: UnlistenFn | undefined;
// 热键失焦刷新句柄（PL016.1）：徽章随 bubble-changed 事件实时 +1
let unlistenBubbleChanged: UnlistenFn | undefined;
// 托盘预览打勾同步句柄（PL018.6）：主窗随 todo-changed 刷新
let unlistenTodoChanged: UnlistenFn | undefined;
// 窗口偏好回显句柄（PL021）：托盘菜单切开关广播 prefs-changed → 设置板同步
let unlistenPrefsChanged: UnlistenFn | undefined;
// 界面语言广播句柄（PL029）：系统守候 / 设置保存后三窗同步
let unlistenLanguage: UnlistenFn | undefined;
const whiteboardRef = ref<InstanceType<typeof WhiteboardView> | null>(null);

// 二期三页签（PL004）：清单（一期功能）/ 气泡（临时剪贴板）/ 白板（临时草稿）
type TabKey = "todos" | "bubbles" | "whiteboard";
const activeTab = ref<TabKey>("todos");

// 页签徽章：气泡未读计数（PL008.4 接 mock/真实 bubble_list 长度；≥10 显示 9+）
const bubbleCount = ref(0);
const writeBadge = latestOnly<BubbleSnapshot>((snap) => {
  bubbleCount.value = snap.items.length;
});

/** 拉取气泡徽章计数（复用 BubbleSnapshot 契约类型，items 长度即条目数，与页内同源） */
async function refreshBadge(): Promise<void> {
  try {
    await writeBadge(() => invoke<BubbleSnapshot>("bubble_list"));
  } catch (err) {
    console.error("bubble_list 徽章计数拉取失败", err);
  }
}

/** 页签定义（TabsBar props）：徽章挂气泡页；whiteboard 键也要在列（glider 定位序号）。
 * computed 保持徽章计数响应式——静态数组写 badgeCount: bubbleCount.value 是一次性
 * 快照，ref 更新后不回写（实测徽章不显示的根因） */
const tabDefs = computed(() => [
  { key: "todos", label: t("app.tab.todos") },
  { key: "bubbles", label: t("app.tab.bubbles"), badgeCount: bubbleCount.value },
  { key: "whiteboard", label: t("app.tab.board") },
]);

/** TabKey 兼容 TabsBar 字符串 key（v-model 回写收敛回三键类型） */
function onTabChange(key: string): void {
  activeTab.value = key as TabKey;
  // 换页重算挂点（design glass-bar.js 换页监听同款）：白板页 v-show 常驻不卸载，
  // 切走时锚层滑杆/三角无人驱动——nextTick 等 display 生效后逐实例 sync，
  // 宿主 rect 归零即自动隐藏，切回白板页按新几何恢复
  void nextTick(() => {
    syncGlassBars();
    syncHints();
  });
}

// —— 详情板（PL010.5）：行单击 openDetail 上抛 → 置 detailTodo 开板 ——

const detailTodo = ref<TodoItem | null>(null);
const detailBubble = ref<BubbleItem | null>(null);
/** FIX015.9：清单行归档离场动画结束后的详情关板兜底（正常由 TodoList row-leave 触发）。 */
const DETAIL_ARCHIVE_CLOSE_FALLBACK_MS = 600;
let detailArchiveCloseTimer: number | undefined;

/** 清掉待关闭详情板的兜底拍子。 */
function clearDetailArchiveClose(): void {
  if (detailArchiveCloseTimer !== undefined) {
    window.clearTimeout(detailArchiveCloseTimer);
    detailArchiveCloseTimer = undefined;
  }
}

/** 详情条目已归档/消失：开始等行离场；正常路径由 row-leave 收口，超时才兜底关板。 */
function scheduleDetailArchiveClose(id: number): void {
  if (detailTodo.value?.id !== id) return;
  if (detailArchiveCloseTimer !== undefined) return;
  detailArchiveCloseTimer = window.setTimeout(() => {
    detailArchiveCloseTimer = undefined;
    if (detailTodo.value?.id === id) closeDetail();
  }, DETAIL_ARCHIVE_CLOSE_FALLBACK_MS);
}
// 气泡全文板数据源（PL012.3）：与 detailTodo 互斥（一开一关）
// 飞出原点（A3）：被点行中心视口坐标，DetailOverlay 开板时换算板内 origin
const detailAnchor = ref<{ x: number; y: number } | null>(null);

// 三板互斥（design panels.js 定案）：任一板开启即收其余两板；开详情（行/气泡点击）同理
const archiveRef = ref<InstanceType<typeof ArchiveOverlay> | null>(null);
const settingsRef = ref<InstanceType<typeof SettingsOverlay> | null>(null);

function closeDetail(): void {
  clearDetailArchiveClose();
  detailTodo.value = null;
  detailBubble.value = null;
}

/** 双击标题缩回托盘（用户需求 2026-10-03）：复用关窗链（Rust 侧保存位置 +
 * 隐藏到托盘，与 Alt+F4 同语义；真退仍只走托盘菜单） */
async function onTitleDblClick(): Promise<void> {
  try {
    await invoke("main_hide_to_tray");
  } catch (err) {
    console.error("缩回托盘失败", err);
  }
}

/** 行单击开详情板：以最新视图中的条目为数据源（防陈旧）+ 行中心作飞出原点。
 * FIX010.1：find 不中（拍子武装期间条目已删）不再用快照回落——回落 = 复活死
 * 条目开幽灵板，直接放弃开板 */
function onOpenDetail(item: TodoItem, anchor: { x: number; y: number }): void {
  const live = items.value.find((it) => it.id === item.id);
  if (!live) return;
  clearDetailArchiveClose();
  archiveRef.value?.close();
  settingsRef.value?.close();
  detailAnchor.value = anchor;
  detailTodo.value = live;
}

/** 气泡行单击开全文板：置 detailBubble（bubble-mode 单层玻璃只读）+ 行中心原点。
 * 存活复核单点在 BubblesView 拍子回调（FIX010.1）——App 不持气泡全量列表
 * （仅徽章计数），事件唯一来源已复核，此处不重复造数据源 */
function onOpenBubble(item: BubbleItem, anchor: { x: number; y: number }): void {
  archiveRef.value?.close();
  settingsRef.value?.close();
  detailAnchor.value = anchor;
  detailBubble.value = item;
}

/** 勾选入档联动（A7 = design 勾选分支同款）：详情板正开着这条则随行收起。
 * FIX015.9：不再在 300ms 主拍时立刻关板，等 TodoList 行离场动画结束后由
 * `onDetailRowLeave` 收口；若离场事件缺失，600ms 兜底。 */
function onArchived(item: TodoItem): void {
  if (detailTodo.value?.id === item.id) scheduleDetailArchiveClose(item.id);
}

/** 清单行离场动画结束：若正是详情当前条目，且该条已归档/消失，则关板。 */
function onDetailRowLeave(id: number): void {
  if (detailTodo.value?.id !== id) return;
  const live = items.value.find((it) => it.id === id);
  if (!live || live.done) closeDetail();
}

// —— 归档板（PL011）：数据源 + 变更重拉 —— 非清单页隐藏归档按钮（V0.015 定案：
// 归档仅清单页生效），组件经 ref expose 的 toggle 由按钮内部自管 ——

const archiveItems = ref<TodoItem[]>([]);
const writeArchive = latestOnly<TodoItem[]>((list) => {
  archiveItems.value = list;
});

/** 拉取归档视图（板开着时才可见，惰性拉取零浪费） */
async function refreshArchive(): Promise<void> {
  try {
    await writeArchive(() => invoke<TodoItem[]>("todo_archive_list"));
  } catch (err) {
    console.error("todo_archive_list 拉取失败", err);
  }
}

// 清单/归档/徽章刷新合并窗（FIX014.34）：同一拍内多个 changed 只发一轮请求；
// 60ms 足够吞掉详情保存/连续勾选的突发，又不影响用户感知。详情保存只影响清单
// （has_note / 标题），不触发归档/徽章两条无关链路。
let listRefreshTimer: number | undefined;
let refreshFull = false;

/** @param full true = 清单 + 归档 + 徽章；false = 只刷新清单 */
function scheduleRefresh(full: boolean): void {
  refreshFull ||= full;
  if (listRefreshTimer != null) return;
  listRefreshTimer = window.setTimeout(() => {
    listRefreshTimer = undefined;
    const runFull = refreshFull;
    refreshFull = false;
    void refresh();
    if (runFull) {
      void refreshArchive();
      void refreshBadge();
    }
  }, 60);
}

/** 清单变更统一出口：重拉清单/归档/徽章三源 + 三板互斥（开详情板时归档收）。
 * 拖拽期冻结防线挂组件层（TodoList/BubblesView 列表 watch deferDuringDrag 早退）；
 * 收场重拉的顺序由 useDragReorder 等 reorder + TodoList 的 expectedIds 交接保证。 */
function onListChanged(): void {
  scheduleRefresh(true);
}

/** 详情内容变更：只刷新当前清单（has_note/标题），归档与气泡徽章不受影响。 */
function onDetailChanged(): void {
  scheduleRefresh(false);
}

/** 新增待办收口：统一刷新 + 清单滚动回顶（新行置顶定案的配套——无论滚动在哪，
 * 新条目必在顶部，拉顶保证立即可见；平滑滚动避免硬跳） */
function onTodoAdded(): void {
  onListChanged();
  document.querySelector("#page-todos .group")?.scrollTo({ top: 0, behavior: "smooth" });
}

// —— 三板互斥出口（design panels.js：两板互斥 + 详情板三方互斥） ——

/** 归档板开启：收设置板 + 详情板；开合都收口未决删除确认（A2 = design setBoard 首行） */
function onArchiveOpened(): void {
  settingsRef.value?.close();
  closeDetail();
}

/** 设置板开启：收归档板 + 详情板 */
function onSettingsOpened(): void {
  archiveRef.value?.close();
  closeDetail();
}

// 气泡提醒数量（PL014.2 持久化）：启动自 config.json 加载，设置板步进落库
const maxBubbles = ref(5);
// 窗口偏好（PL017 持久化）：置顶与贴边吸附开关，设置板 toggle 落库
//（初值 false 对齐 V0.2.0.0 首启默认关定案——拉取失败降级态显示与真机一致，FIX013.1）
const alwaysOnTop = ref(false);
const snapToEdge = ref(false);
// 界面语言模式（PL029）：system / zh-CN / en-US；初值 system，命令成功后覆盖
const language = ref<LanguageMode>("system");
const languageError = ref("");
let languageErrorTimer: number | undefined;

/** 语言错误短提示：10s 自隐，只上屏固定短句。 */
function showLanguageError(): void {
  languageError.value = t("settings.languageFail");
  window.clearTimeout(languageErrorTimer);
  languageErrorTimer = window.setTimeout(() => {
    languageError.value = "";
  }, 10_000);
}

/** 拉取语言模式并应用（失败保持 system / 注入 locale，不阻断启动）。 */
async function refreshLanguage(): Promise<void> {
  try {
    const mode = await invoke<string>("settings_get_language");
    language.value = mode === "zh-CN" || mode === "en-US" ? mode : "system";
  } catch (err) {
    console.error("settings_get_language 拉取失败", err);
    language.value = "system";
  }
  try {
    await initLanguage(language.value);
  } catch (err) {
    console.error("initLanguage 失败，保持当前语言", err);
  }
}

/** 设置板切换语言：先落库；保存失败回弹，保存成功但应用失败不回滚 config。 */
async function onLanguageChange(next: LanguageMode): Promise<void> {
  const previous = language.value;
  languageError.value = "";
  try {
    await invoke("settings_set_language", { mode: next });
  } catch (err) {
    console.error("settings_set_language 保存失败", err);
    language.value = previous;
    showLanguageError();
    return;
  }
  language.value = next;
  try {
    await setLanguageMode(next);
  } catch (err) {
    console.error("setLanguageMode 应用失败（配置已保存，下次启动生效）", err);
    showLanguageError();
  }
}

/** 拉取气泡提醒上限（启动时初始化；失败保持默认 5） */
async function refreshMaxBubbles(): Promise<void> {
  try {
    maxBubbles.value = await invoke<number>("settings_get_max_bubbles");
  } catch (err) {
    console.error("settings_get_max_bubbles 拉取失败", err);
  }
}

/** 拉取窗口偏好（PL017 置顶/吸附；失败保持默认 false，对齐 V0.2.0.0 首启定案） */
async function refreshWindowPrefs(): Promise<void> {
  try {
    alwaysOnTop.value = await invoke<boolean>("settings_get_always_on_top");
    snapToEdge.value = await invoke<boolean>("settings_get_snap_to_edge");
  } catch (err) {
    console.error("窗口偏好拉取失败", err);
  }
}

// 清单数据源：挂载拉取 + 动作后重拉（排序视图由 Rust 侧裁决，前端无轮询——无计时需求）
const items = ref<TodoView[]>([]);
const writeItems = latestOnly<TodoView[]>((list) => {
  items.value = list;
});

/** 拉取清单排序视图（todo_list 返回 TodoView：条目 + 龄期档位，PL010 起）。
 * PATCH002.89：请求代际守卫——并发重拉只应用最新一次响应，旧序后到不能覆盖新序。 */
async function refresh(): Promise<void> {
  try {
    await writeItems(() => invoke<TodoView[]>("todo_list"));
  } catch (err) {
    console.error("todo_list 拉取失败", err);
  }
}

/** FIX015.9：托盘预览勾选走 todo-changed → 清单刷新，没有 TodoList 的 archived 事件；
 * 这里按条目是否仍在活动集兜底，等行离场动画后关详情板；活动条目恢复则取消。 */
watch(
  items,
  (list) => {
    const current = detailTodo.value;
    if (!current) return;
    const live = list.find((it) => it.id === current.id);
    if (!live || live.done) {
      scheduleDetailArchiveClose(current.id);
    } else {
      clearDetailArchiveClose();
    }
  },
  { deep: false },
);

// 切页编排（design tabs.js 同款）：回清单页重拉兜底 + 归档按钮出入场动画
// （离清单页塌缩+粒子迸裂、回清单页粒子汇聚+回弹弹出——仅此处编排，与板开合解耦）；
// 切页收口未决删除确认（A2 = design tabs.js rollbackDelConfirms）
watch(activeTab, (tab, prev) => {
  // PL028：离开白板页先落库（保留"切页 flush"语义；编辑器防抖之外的双保险）
  if (prev === "whiteboard" && tab !== "whiteboard") void whiteboardRef.value?.flush();
  // FIX015.33：切页即收详情（含仍在解码的图片气泡，由 DetailOverlay 代际守卫兜底）。
  closeDetail();
  rollbackAllDelConfirms();
  if (tab === "todos") {
    void refresh();
  }
  archiveRef.value?.setArchiveVisible(tab === "todos");
});

// —— PATCH002.60 系统背板（按需毛玻璃）：板开 && 聚焦 ⇒ 挂；收板 / 失焦 ⇒ 摘 ——
/** 开板**挂**背板的延时（ms）：开板动画 0.4s ⇒ 取"结束前 200ms"，板已基本展开、起手不突变 */
const BACKDROP_ON_DELAY_MS = 200;
/** 收板**摘**背板的延时（ms）：收板动画 0.35s ⇒ 取"开始后 200ms"（板已明显缩小再摘） */
const BACKDROP_OFF_DELAY_MS = 200;
let backdropOnTimer: number | undefined;
let backdropOffTimer: number | undefined;
/** 当前已下发的背板态（去重：避免重复 invoke） */
let backdropOn = false;

/** 挂背板（唯一出口）：清两定时器 + 下发。失败只落 console——材质是纯装饰层 */
function turnBackdropOn(): void {
  window.clearTimeout(backdropOnTimer);
  window.clearTimeout(backdropOffTimer);
  backdropOnTimer = undefined;
  backdropOffTimer = undefined;
  backdropOn = true;
  void invoke("set_board_backdrop", { open: true }).catch((err) =>
    console.error("set_board_backdrop 调用失败", err),
  );
}

/** 摘背板（唯一出口）：清两定时器 + 下发 */
function turnBackdropOff(): void {
  window.clearTimeout(backdropOnTimer);
  window.clearTimeout(backdropOffTimer);
  backdropOnTimer = undefined;
  backdropOffTimer = undefined;
  backdropOn = false;
  void invoke("set_board_backdrop", { open: false }).catch((err) =>
    console.error("set_board_backdrop 调用失败", err),
  );
}

/** 板开合 / 焦点 / 拖拽变化 ⇒ 同步系统背板：开板延时挂、收板延时摘、**失焦立即摘**
 *（DWM 材质焦点绑定，不摘会退回不透明灰板）；**拖拽期间视作仍聚焦**（PATCH002.61） */
function syncBoardBackdrop(): void {
  const want = boardOpen.value && (windowFocused.value || windowDragging.value);
  if (want) {
    window.clearTimeout(backdropOffTimer);
    backdropOffTimer = undefined;
    if (!backdropOn && backdropOnTimer === undefined) {
      backdropOnTimer = window.setTimeout(turnBackdropOn, BACKDROP_ON_DELAY_MS);
    }
    return;
  }
  // 不再需要：撤掉"待挂"（开板动画中途又收板 ⇒ 干脆不挂）
  window.clearTimeout(backdropOnTimer);
  backdropOnTimer = undefined;
  if (!backdropOn || backdropOffTimer !== undefined) {
    return;
  }
  if (!windowFocused.value) {
    turnBackdropOff(); // 失焦：立即摘（防 DWM 灰板）
    return;
  }
  backdropOffTimer = window.setTimeout(turnBackdropOff, BACKDROP_OFF_DELAY_MS);
}

watch([boardOpen, windowFocused, windowDragging], syncBoardBackdrop);

// —— PATCH006 失焦 15s 自动收全部浮板（CP 口径）——
// 板开 + 窗口失焦持续满 15s ⇒ 设置 / 归档 / 详情 / 气泡全文一起收；重新聚焦 /
// 手动收板 / 三板互斥切换即清计时。与亚克力「失焦立即摘」解耦。
const BOARD_AUTOCLOSE_MS = 15_000;
let boardAutocloseTimer: number | undefined;

watch([windowFocused, boardOpen], () => {
  window.clearTimeout(boardAutocloseTimer);
  boardAutocloseTimer = undefined;
  if (windowFocused.value || !boardOpen.value) return;
  boardAutocloseTimer = window.setTimeout(() => {
    boardAutocloseTimer = undefined;
    settingsRef.value?.close();
    archiveRef.value?.close();
    closeDetail();
  }, BOARD_AUTOCLOSE_MS);
});

/** 标记"开始拖拽"（PATCH002.61）：置位 + 起安全阀（防 `drag-end` 丢失致永久屏蔽） */
function markWindowDragStart(): void {
  windowDragging.value = true;
  window.clearTimeout(dragSafetyTimer);
  dragSafetyTimer = window.setTimeout(() => {
    dragSafetyTimer = undefined;
    windowDragging.value = false;
  }, DRAG_SAFETY_MS);
}

/** 解除"拖拽中"（Rust `drag-end` 事件；watch 随之按真实焦点重算一次） */
function clearWindowDragging(): void {
  window.clearTimeout(dragSafetyTimer);
  dragSafetyTimer = undefined;
  windowDragging.value = false;
}

onMounted(async () => {
  // FIX006.10：四个 listen 逐个补 catch——注册失败只损失单个监听（该事件不刷新），
  // 不再中断启动链（原 await 串行链任一 reject 即跳过 refresh×5/关窗 T 腿注册等
  // 全部后续初始化 = 恒空态；mock-invoke.ts 注释自记同款教训）
  unlistenFocus = await listen<boolean>("window-focus", (event) => {
    windowFocused.value = event.payload;
  }).catch((err) => {
    console.error("window-focus 监听注册失败", err);
    return undefined;
  });
  // 拖拽结束（PATCH002.61）：Rust 在**真拖动**收场发 `drag-end` ⇒ 解除焦点抖动屏蔽
  unlistenDragEnd = await listen("drag-end", () => {
    clearWindowDragging();
  }).catch((err) => {
    console.error("drag-end 监听注册失败", err);
    return undefined;
  });
  // 热键失焦刷新（PL016.1）：Rust 热键入库发 bubble-changed → 徽章实时 +1
  //（气泡页内刷新由 BubblesView 自身的同款监听负责）
  unlistenBubbleChanged = await listen("bubble-changed", () => {
    void refreshBadge();
  }).catch((err) => {
    console.error("bubble-changed 监听注册失败", err);
    return undefined;
  });
  // 托盘预览打勾同步（PL018.6）：广播载荷 = 发起窗 label（FIX006.1）——本窗
  // 发起的变更早退（刷新走组件链时序，300ms 主拍不被截断），跨窗变更照常刷新
  unlistenTodoChanged = await listen<string>("todo-changed", (event) => {
    if (event.payload === getCurrentWindow().label) return;
    onListChanged();
  }).catch((err) => {
    console.error("todo-changed 监听注册失败", err);
    return undefined;
  });
  // 窗口偏好回显（PL021，补齐 PL018.3 三入口双向）：托盘菜单切开关落库后广播
  // → 设置板 ref 同步刷新（托盘侧勾选态由 TrayMenu.vue 自身监听同款事件负责）
  unlistenPrefsChanged = await listen<PrefsView>("prefs-changed", (event) => {
    alwaysOnTop.value = event.payload.always_on_top;
    snapToEdge.value = event.payload.snap_to_edge;
  }).catch((err) => {
    console.error("prefs-changed 监听注册失败", err);
    return undefined;
  });
  // 界面语言广播（PL029）：系统守候 / 设置保存后同步；非法 payload 由 i18n 单点忽略
  unlistenLanguage = await listen<string>("language-changed", (event) => {
    applyLocaleTag(event.payload);
  }).catch((err) => {
    console.error("language-changed 监听注册失败", err);
    return undefined;
  });
  getCurrentWindow()
    .isFocused()
    .then((focused) => {
      windowFocused.value = focused;
    })
    .catch((err) => console.error("isFocused 查询失败（纱态保持透明态默认）", err));
  // 关窗 T 腿（FIX004.19 T+R3 双腿）：关窗请求先过白板 flush（组件暴露的强制落库）。
  // FIX006.5 preventDefault 语义正确化：JS API 在 handler 未拦截时会自动 destroy
  //（window.cjs:1637）——此前靠 ACL 删权限的静默拒绝才保住 Rust hide 语义（脆弱
  // 副作用）；现在显式拦截，关窗决策全权归 Rust 双腿（Alt+F4 = hide 分支 / 菜单
  // 退出 = EXITING 销毁分支），flush 照跑不受影响。注册失败落日志——纯浏览器冒烟
  // 环境无窗口事件，关窗链路仍由 R3 腿保证
  try {
    unlistenClose = await getCurrentWindow().onCloseRequested(async (event) => {
      event.preventDefault();
      await whiteboardRef.value?.flush();
    });
  } catch (err) {
    console.error("onCloseRequested 注册失败（关窗依赖 Rust 600ms 兜底腿）", err);
  }
  // 白板数据安全 = 800ms 防抖自动保存（组件常驻挂载，计时器切页不中断）；
  await refresh();
  await refreshBadge();
  await refreshArchive();
  await refreshMaxBubbles();
  await refreshWindowPrefs();
  await refreshLanguage();
  // 标题粒子化（design text-particles.js 移植）：reduced-motion 下不初始化回退静态文字
  if (titleEl.value) {
    titleFX.value = initTitleParticles(titleEl.value);
    titleFXDestroy = titleFX.value?.destroy ?? null;
  }
  // 标题阈值拖拽：单击不吞 click（浮板可点标题关闭），按住移动才拖窗；
  // onDragStart（PATCH002.61）在 `startDragging()` 前触发 ⇒ 置"拖拽中"标记屏蔽焦点抖动
  if (topbarEl.value) {
    dragDestroy = useThresholdDrag(topbarEl.value, {
      onDragStart: markWindowDragStart,
      onDragStartError: clearWindowDragging,
    });
  }
});

onUnmounted(() => {
  unlistenFocus?.();
  unlistenClose?.();
  unlistenBubbleChanged?.();
  unlistenTodoChanged?.();
  unlistenPrefsChanged?.();
  unlistenLanguage?.();
  unlistenDragEnd?.();
  window.clearTimeout(languageErrorTimer);
  window.clearTimeout(dragSafetyTimer);
  window.clearTimeout(backdropOnTimer);
  window.clearTimeout(backdropOffTimer);
  window.clearTimeout(boardAutocloseTimer);
  boardAutocloseTimer = undefined;
  boardOpen.value = false;
  window.clearTimeout(listRefreshTimer);
  clearDetailArchiveClose();
  titleFXDestroy?.(); // FIX013.5：粒子/拖拽套件显式清理
  dragDestroy?.();
});
</script>

<template>
  <!-- PL008.3 骨架 Vue 化（design/index.html 对应）：id=board 保留为卡片层锚点——
       浮板/滑杆/三角/拖拽重挂全部以它为宿主（useVeils/useGlassBar/useBoardRead 依赖）；
       拖动收敛 topbar：交互区（页签/行/输入）不再依赖白名单排除，误触面归零 -->
  <main id="board" class="glass-card" :class="{ focused: effectiveFocused }">
    <header ref="topbarEl" class="topbar">
      <h1 ref="titleEl" class="title" @dblclick="onTitleDblClick">
        CapsuleTODO<canvas class="title-canvas" aria-hidden="true"></canvas>
      </h1>
    </header>
    <nav class="tabs-slot">
      <TabsBar :model-value="activeTab" :tabs="tabDefs" @update:model-value="onTabChange" />
    </nav>
    <div v-if="activeTab === 'todos'" class="page" id="page-todos">
      <AddBar @added="onTodoAdded" />
      <TodoList
        :items="items"
        @changed="onListChanged"
        @open-detail="onOpenDetail"
        @archived="onArchived"
        @row-leave="onDetailRowLeave"
      />
    </div>
    <div v-if="activeTab === 'bubbles'" class="page" id="page-bubbles">
      <BubblesView :max-bubbles="maxBubbles" @open-bubble="onOpenBubble" @changed="refreshBadge" />
    </div>
    <!-- 白板页常驻挂载（v-show）：组件内草稿状态不因切页丢失 -->
    <div v-show="activeTab === 'whiteboard'" class="page" id="page-whiteboard">
      <WhiteboardView ref="whiteboardRef" :active="activeTab === 'whiteboard'" />
    </div>
    <!-- 归档板（PL011）：按钮常驻清单页左上角（切页由 archive-fx 出入场动画编排，
         非清单页塌缩隐藏）；v-if 会销毁按钮出入场状态，故常驻挂载 -->
    <ArchiveOverlay
      ref="archiveRef"
      :items="archiveItems"
      @changed="onListChanged"
      @opened="onArchiveOpened"
    />
    <!-- 设置板（PL014 前置）：齿轮开合 + 气泡提醒步进；互斥经 opened 上抛 -->
    <SettingsOverlay
      ref="settingsRef"
      v-model:max-bubbles="maxBubbles"
      v-model:always-on-top="alwaysOnTop"
      v-model:snap-to-edge="snapToEdge"
      :language="language"
      :language-error="languageError"
      @update:language="onLanguageChange"
      @opened="onSettingsOpened"
    />
    <!-- 详情板（PL010.5）：todo 非 null 即开；三板互斥由其内部 syncVeils 联动；
         anchor = 被点行中心（A3 飞出原点）。close 双清——只清 bubble 时同一条 todo
         再点击会因 watch 同引用不触发而开不了板（真窗口实测 2026-09-28） -->
    <DetailOverlay
      :todo="detailTodo"
      :bubble="detailBubble"
      :anchor="detailAnchor"
      @changed="onDetailChanged"
      @close="closeDetail"
    />
  </main>
</template>

<style>
/* —— 设计令牌：PL008.2 起收敛到 ui/src/styles/glass.css（design/glass.css 1:1 落位，
   单一来源设计文档化），本文件不再内联令牌—— */
@import "./src/styles/glass.css";
</style>

<style scoped>
/* 玻璃板（全窗单层）：恒纯 alpha 透明 + 30% 黑纱（固定暗色，保可读）+ 亮边
   + rim + 落影；聚焦态与失焦态同为 30% 黑纱；8px 圆角对齐系统窗口圆角 */
.glass-card {
  position: relative;
  display: flex;
  flex-direction: column;
  width: 100%;
  height: 100vh;
  padding: 18px 18px 20px; /* design 定案：顶 18 = 标题距卡顶；左右 18、底 20 */
  box-sizing: border-box;
  border-radius: var(--radius-board);
  box-shadow: var(--glass-stroke), var(--rim-light), var(--shadow-candy);
  overflow: hidden;
  text-shadow: var(--text-shadow);
  user-select: none;
  color: var(--ink);
  font-family: var(--font-stack);
}

/* 纱体色层：叠在透明底之上、内容之下；固定暗色 30% 黑纱（聚焦 / 失焦同值） */
.glass-card::before {
  content: "";
  position: absolute;
  inset: 0;
  z-index: 1;
  border-radius: inherit;
  background: var(--glass-bg);
  pointer-events: none;
}

.glass-card.focused::before {
  /* 固定暗色：聚焦态与失焦态同为 30% 黑纱（`--glass-focus-bg: var(--glass-bg)`） */
  background: var(--glass-focus-bg);
}

/* 流内直接子件浮于纱层之上（显式列举——通配 `.glass-card > *` 会以 scoped 高特异性
   压掉浮层组件（归档/详情/按钮/滑杆）的 position:absolute + z-index，实测图标被
   顶进 flex 流后"完全看不见"——2026-09-27 用户截图定案修复） */
.topbar,
.tabs-slot,
.page {
  position: relative;
  z-index: 1;
}

.topbar {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: center; /* 标题居中（design 定案） */
  margin-bottom: 15.5px; /* 墨迹底 → 页签 18px 节奏（design base.css 同值） */
  cursor: default; /* 拖动区光标语义（data-tauri-drag-region 按下即窗口拖拽） */
}

.title {
  position: relative; /* 粒子画布定位基准 */
  margin: 0;
  font-size: 30px; /* 放大一倍（原 15px，design 用户定案） */
  line-height: 1; /* 盒高=字高：排版内衬清零 */
  font-weight: 700; /* 加粗（design 用户定案） */
  letter-spacing: 0.3px;
  opacity: 0.8;
  cursor: default;
}

/* 标题粒子化：画布接管视觉，原文字透明让位（reduced-motion 不挂此类回退静态文字） */
.title--particles {
  color: transparent;
  text-shadow: none; /* 杀掉继承的字形影：透明文字仍投静态残影（design 定案） */
}

.title-canvas {
  position: absolute;
  left: -30px; /* 画布外扩余量：粒子散开/辉光侧摆不被裁 */
  top: -20px; /* 与粒子引擎 MARGIN_TOP 联动 */
  pointer-events: none; /* 事件穿透，交互监听在 window 上 */
}

/* 页签槽位（TabsBar 组件自带 .tabs 样式，此处只占位） */
.tabs-slot {
  flex-shrink: 0;
}

/* 页容器：占满页签以下空间，滚动交给页内列表 */
.page {
  display: flex;
  flex-direction: column;
  gap: 10px;
  width: 100%;
  min-height: 0;
  flex: 1;
}
</style>
