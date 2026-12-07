// ===== DEV 冒烟基座（PL008.1）：纯浏览器环境的 invoke 内存模拟 =====
// 背景：真 invoke 依赖 Tauri IPC（window.__TAURI_INTERNALS__），纯浏览器不可用——
// vite dev + IAB 是 APP 回归期（PL008–PL014）的自动化验证通道，本模块在 DEV 且
// 非 Tauri 环境时注入假 internals，把 invoke 路由到内存态模拟。
// 红线：import.meta.env.DEV 死分支，生产构建被 vite 静态消除（dist 不得含本模块痕迹）。
// PL028：块模型统一为多态 blocks（note / bubble / board），气泡退为薄壳 + 派生预览。

import { htmlHasImage, htmlImageCount } from "../composables/htmlImage";

/** 待办条目（镜像 ui/types.ts TodoItem：PL010 三字段扩容后契约对齐；PL027 退役 note） */
interface MockTodo {
  id: number;
  text: string;
  done: boolean;
  created_at: number | null;
  done_at: number | null;
  /** 详情有无裁决（镜像 Rust has_note：PL028 口径 = 任一块非空） */
  has_note: boolean;
  /** 拖拽排序键（PL013；种子行未赋值回退 id 序） */
  sort_order?: number;
}

/** 块（镜像 BlockView + mock 内部字段；owner 由 Map 键承载） */
interface MockBlock {
  id: number;
  kind: "Text" | "Image";
  text: string;
  image_path: string | null;
  /** 软删除墓碑（FIX017.10）：图块删除后保留行，Ctrl+Z 可按 id 复活 */
  deleted_at?: number | null;
  /** 首块为图时的预览占位（镜像 Rust 派生文案；仅 mock 内部使用） */
  image_preview?: string;
}

/** 块域（镜像 BlockOwnerKind） */
type MockOwnerKind = "note" | "bubble" | "board";

/** 详情图块 mock 图（data URL 直用，前端 convertFileSrc 放行 data: 前缀） */
const MOCK_NOTE_IMAGE =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";

/** 龄期档位（镜像 AgeLevel） */
type MockAgeLevel = "None" | "Yellow" | "Red";

/** 龄期阈值（与 Rust todo.rs AGE_YELLOW_MS/AGE_RED_MS 同源） */
const AGE_YELLOW_MS = 24 * 3600 * 1000;
const AGE_RED_MS = 48 * 3600 * 1000;

/** 龄期裁决（对齐 Rust age_level：严格大于才升级） */
function ageLevel(created_at: number | null, now: number): MockAgeLevel {
  if (created_at == null) return "None";
  const age = now - created_at;
  if (age > AGE_RED_MS) return "Red";
  if (age > AGE_YELLOW_MS) return "Yellow";
  return "None";
}

/** 清单视图条目（镜像 TodoView） */
type MockTodoView = MockTodo & { age_level: MockAgeLevel };

/** 气泡壳（PL028：内容全在 blocks(owner='bubble')，壳只留 id / sort_order） */
interface MockBubbleShell {
  id: number;
  /** 拖拽排序键（PL013；种子行未赋值回退 id 序） */
  sort_order?: number;
}

/** 气泡预览（镜像 BubbleItem：首块派生 text/kind + has_image） */
interface MockBubbleView {
  id: number;
  text: string;
  kind: "Text" | "Image";
  has_image: boolean;
}

/** 气泡页快照（镜像 BubbleSnapshot） */
interface MockBubbleSnapshot {
  items: MockBubbleView[];
}

/** 气泡提醒阈值（PL014 接配置前的硬编码对齐值） */
let MAX_BUBBLES = 5;
/** 气泡上限单源（FIX005.25）：与 Rust settings::MAX_BUBBLES_LIMIT 对齐 */
const BUBBLE_MAX_LIMIT = 20;
let MOCK_ALWAYS_ON_TOP = false; // PL017 设置板置顶开关 mock 态（V0.2.0.0 首启默认关）
let MOCK_SNAP_TO_EDGE = false; // PL017 设置板贴边吸附开关 mock 态（同上）
let MOCK_THEME = 0; // FIX013.2 设置板主题三态 mock 态（0 跟随/1 浅/2 暗）
let MOCK_LANGUAGE: "system" | "zh-CN" | "en-US" = "system"; // PL029 语言模式 mock 态
let MOCK_BUBBLE_HOTKEY = "Ctrl+Alt+C"; // PL015 mock 内存态；busy 标志模拟占用失败
let mockBubbleHotkeyBusy = false;

const HOUR = 3600 * 1000;
const WEEK_NOTE = `本周完成事项：
一、玻璃材质迁移。卡片、页签、输入条三处背景从纯色叠加切换为 backdrop-filter 实时采样，实测 GPU 占用峰值从 12% 降到 7%，滚动帧率稳定在 60fps。踩坑记录：嵌套采样边界——外层 backdrop 会把内层 backdrop 的输出当作背景再模糊一次，双层叠加区域整体发糊，最终采用"内层只描边、不做磨砂"的方案绕过，视觉层次反而比原设计更好。
二、勾选组件本地化。uiverse 霓虹勾选框的原始实现依赖 fixed 定位的粒子层，在卡片 overflow 裁剪下粒子整体丢失；改为随行内绝对定位后，粒子抛洒半径从 24px 压缩到 14px，配合 keyframes 全程 transform 合成，动画期间零布局重排，快速连点也不掉帧。
三、数据层联调。todos 表新增 created_at 字段并建索引，查询按未完成优先排序；过期提醒的阈值判断保留在渲染层完成，避免每条查询携带时间条件，列表拉取保持全量。
四、气泡捕获链路。剪贴板文本捕获从轮询改为事件驱动，捕获延迟从平均 800ms 降到 60ms 以内；气泡去重采用文本指纹前 32 位哈希对比，重复捕获直接置顶原气泡并计数加一。
遇到的问题：一、Windows 下 DWM 材质切换在窗口最小化恢复的瞬间闪烁一次，怀疑是 backdrop 类型写入与合成器帧没有对齐，暂以延迟一帧写入规避，等真机验证。二、拖拽排序的让位动画在快速甩动时追不上指针，计划引入滞后区间，只有越过目标槽位中线 4px 才提交换位。三、输入法组合输入期间 keydown 会误触发清空，需要改用 compositionend 提交。
下周计划：一、详情编辑面板接入撤销栈，支持三十步回退；二、收敛 glass.css 的阴影令牌为三档规格；三、补齐触摸屏长按拖拽，为平板形态留口子；四、把 reduced-motion 的全链路过一遍；五、给清单行加键盘可达性，Tab 聚焦加空格勾选。
心得：这周最大的收获是吃透了"动效是覆盖层、重绘是事实源"这句话——所有位移都建立在数据一次性提交的基础上，顺序一旦颠倒，动画就成了修不完的补丁。第二个体会是占位符的价值：它让"拖走"与"放回"共用同一套布局数学，代码量直接省了一半。第三点是测试先行在动效上也成立：先写好断言的最终布局，动画随便怎么调，收不住布局就过不了关。`;

/** 内存态（模块级单例：跨组件共享，等价 Rust 侧 db 单一事实源） */
const state = {
  todoSeq: 0,
  bubbleSeq: 0,
  blockSeq: 0,
  todos: [] as MockTodo[],
  bubbles: [] as MockBubbleShell[],
  /** 块表（owner 键 → 有序块序列；PL028 多态） */
  blocks: new Map<string, MockBlock[]>(),
};

/** owner 键（镜像 Rust 复合索引条件：kind + id 双条件） */
function ownerKey(kind: MockOwnerKind, id: number): string {
  return `${kind}:${id}`;
}

/** 某 owner 的全部块（含软删除墓碑；仅保存 / 撤销内部使用） */
function allBlocks(kind: MockOwnerKind, id: number): MockBlock[] {
  return state.blocks.get(ownerKey(kind, id)) ?? [];
}

/** 某 owner 的活跃块（过滤墓碑；列表 / 粘贴 / 重排 / 红点使用） */
function activeBlocks(kind: MockOwnerKind, id: number): MockBlock[] {
  return allBlocks(kind, id).filter((block) => !block.deleted_at);
}

/** DTO 视图（剥掉 mock 内部字段，镜像 BlockView） */
function toBlockView(block: MockBlock): {
  id: number;
  kind: "Text" | "Image";
  text: string;
  image_path: string | null;
} {
  return {
    id: block.id,
    kind: block.kind,
    text: block.text,
    image_path: block.image_path,
  };
}

/** 文本 → 块（一段一行一块；镜像 Rust 迁移 / 纯文本捕获语义） */
function splitLines(text: string, preview?: string): MockBlock[] {
  return text.split("\n").map((line, index) => ({
    id: ++state.blockSeq,
    kind: "Text" as const,
    text: line.replace(/\r$/, ""),
    image_path: null,
    ...(index === 0 && preview ? { image_preview: preview } : {}),
  }));
}

/** 校验 owner 是否存在（note = todo 行；bubble = 壳；board = 单例常驻） */
function ownerExists(kind: MockOwnerKind, id: number): boolean {
  if (kind === "note") return state.todos.some((item) => item.id === id);
  if (kind === "bubble") return state.bubbles.some((item) => item.id === id);
  return id === 1;
}

/** 任意 owner 列表里查块 id 的归属（跨域拒绝依据） */
function blockOwnerOf(id: number): string | null {
  for (const [key, list] of state.blocks) {
    if (list.some((block) => block.id === id)) return key;
  }
  return null;
}

/** has_note 重算（镜像 Rust：任一块非空——图块或 trim 非空文本块） */
function recomputeHasNote(todoId: number): void {
  const item = state.todos.find((x) => x.id === todoId);
  if (!item) return;
  item.has_note = activeBlocks("note", todoId).some(
    (block) => block.kind === "Image" || block.text.trim() !== "",
  );
}

/** 气泡派生预览（镜像 Rust bubble_list：首块文本 / 图占位 + has_image） */
function bubbleView(shell: MockBubbleShell): MockBubbleView {
  const list = activeBlocks("bubble", shell.id);
  const first = list[0];
  const hasImage = list.some((block) => block.kind === "Image");
  if (!first) {
    return { id: shell.id, text: "", kind: "Text", has_image: false };
  }
  if (first.kind === "Image") {
    return {
      id: shell.id,
      text: first.image_preview ?? "🖼️ 图片",
      kind: "Image",
      has_image: true,
    };
  }
  return { id: shell.id, text: first.text, kind: "Text", has_image: hasImage };
}

/** 整条块签名（镜像 Rust 捕获去重：kind + text + image_hash 序列；
 * mock 无图片哈希，用 image_path + 预览占位近似） */
function bubbleSignature(id: number): string {
  return JSON.stringify(
    activeBlocks("bubble", id).map((block) => [
      block.kind,
      block.text,
      block.image_path ?? "",
      block.image_preview ?? "",
    ]),
  );
}

/** 种子装载（装载时快照 Date.now，断言可复现） */
function seed(): void {
  const now = Date.now();
  const t = (text: string, done: boolean, ageHours = 0, noteText = ""): MockTodo => {
    const item: MockTodo = {
      id: ++state.todoSeq,
      text,
      done,
      created_at: now - ageHours * HOUR,
      done_at: done ? now : null,
      has_note: noteText.trim() !== "",
    };
    state.blocks.set(ownerKey("note", item.id), splitLines(noteText));
    return item;
  };
  state.todos = [
    t("买牛奶", false, 0, "2L 全脂一盒\n鸡蛋一排\n顺路取快递"),
    t("写周报", false, 30, WEEK_NOTE),
    t(
      "读一章 Rust 书",
      false,
      50,
      "第 4 章：所有权与借用。重点标注移动语义、借用检查器报错的三种典型场景，习题留到周末。",
    ),
    t("给 CapsuleTODO 画个图标", true, 0, "三版草图：玻璃质感、描边、纯色剪影，定了玻璃质感方向。"),
    t("定稿玻璃令牌三档阴影", true, 50, "贴边/悬浮/环境三档，落影与棱光分离。"),
    t("修复详情板收板闪烁", true, 72, "缩回曲线改平缓，越 0 镜像闪动已消除。"),
    t("归档板交互原型评审", true, 96, "评审结论：勾退/删除两语义够用，批量缓议。"),
    t("预约牙医（洗牙）", false, 0, "工作日晚上有号，周五前订好。"),
    t("交房租", false, 0, "每月 5 号前，银行卡留够余额。"),
    t("回复设计评审邮件", false, 0, "重点回复动效时长那两条意见，语气放软。"),
  ];
  // FIX018.13：对齐 Rust migrate_sort_order 的回填口径——按 done 段内 id 升序计 0..n
  let activeSort = 0;
  let doneSort = 0;
  for (const todo of state.todos) {
    todo.sort_order = todo.done ? doneSort++ : activeSort++;
  }
  const b = (text: string): MockBubbleShell => {
    const shell: MockBubbleShell = { id: ++state.bubbleSeq };
    state.blocks.set(ownerKey("bubble", shell.id), splitLines(text));
    return shell;
  };
  state.bubbles = [
    b("示例片段：把设计实验场的配方读数抄回 glass.css"),
    b("示例片段：uiverse 动效候选 R001-5 成功对勾曲线"),
    b(
      "中长气泡：玻璃质感是三层叠加的产物——半透明底色给体积，backdrop-filter 给实时模糊，描边与落影给边界，单独任何一层都不构成玻璃，叠在一起才是玻璃。这一条在行里超过两行，只露两行并以省略号收尾。",
    ),
    b("复制的一段话：玻璃的质感来自克制，而不是效果的堆叠"),
    b(
      "超长气泡：玻璃质感是三层叠加的产物——半透明底色给体积，backdrop-filter 给实时模糊，描边与落影给边界。模糊半径不追大，8 到 20px 足够柔化背景又不把层次糊成一团；着色永远浅，21% 的 accent 淡染只负责提示身份；边界必须交代，1px 内描边加一道向下落影，玻璃才有厚度而不是一块滤镜。这一条故意写得足够长——行内只露两行加省略号，开板后内容超过玻璃板高度，板内滑杆出现，按住拖拽即滚动全文。临时剪贴板的定位本来就是十五秒记忆：捕获的成本必须远低于打开备忘录，看完即弃；溢出提醒只是温和地催你清台面。滚动在手写实现里比看起来简单——scrollHeight 减 clientHeight 得到总行程，scrollTop 除以它就是比例，比例乘轨道高就是浮钮位置；难的是手感，拖拽要跟手、松手要即停、边界不弹跳。",
    ),
  ];
  // 白板种子（PL028：blocks(owner='board', owner_id=1)）
  state.blocks.set(
    ownerKey("board", 1),
    splitLines("白板草稿：玻璃质感是三层叠加的产物……（长文种子，验证板内滑杆与防抖保存）"),
  );
}

/** 文本校验（对齐 Rust TodoError 语义：trim 后非空、≤MAX_TEXT_LEN=24 字符 */
function validateText(text: string): string | null {
  const trimmed = text.trim();
  if (!trimmed) return "待办文本不能为空";
  if (trimmed.length > 24) return "待办文本过长";
  return null;
}

/** 块集校验（与 Rust `validate_blocks` 同步的最小 mock 校验：块数 / 文本 / 形态 / 总长） */
function validateMockBlocks(
  blocks: ReadonlyArray<{ kind: "Text" | "Image"; text: string }>,
): string | null {
  if (blocks.length > 100) return "详情块数超限（上限 100 块）";
  if (!blocks.some((block) => block.kind === "Text")) return "详情块为空（至少保留一个文本块）";
  if (blocks.some((block) => block.kind === "Text" && /[\n\r]/.test(block.text))) {
    return "文本块不允许含换行";
  }
  if (blocks.some((block) => block.kind === "Image" && block.text !== "")) {
    return "详情块形态非法：图块 text 必须为空";
  }
  const totalChars = blocks
    .filter((block) => block.kind === "Text")
    .reduce((sum, block) => sum + Array.from(block.text).length, 0);
  if (totalChars > 10_000) return "笔记超长（上限 10000 字符）";
  return null;
}

/** 排序视图（PL013 起对齐 Rust：未完成按 sort_order、已完成按 sort_order 殿后 */
function sortedTodos(): MockTodo[] {
  return [...state.todos].sort((a, b) => {
    if (a.done !== b.done) return a.done ? 1 : -1;
    const sa = a.sort_order ?? a.id;
    const sb = b.sort_order ?? b.id;
    return sa - sb || a.id - b.id;
  });
}

/** 命令参数 → owner（合同：ownerKind / ownerId；非法值直接抛错） */
function parseOwner(args: Record<string, unknown>): { kind: MockOwnerKind; id: number } {
  const kind = String(args.ownerKind ?? "");
  const id = Number(args.ownerId);
  if (kind !== "note" && kind !== "bubble" && kind !== "board") {
    throw `未知块域：${kind}`;
  }
  if (!Number.isInteger(id) || id <= 0) throw `块域 id 非法：${String(args.ownerId)}`;
  return { kind, id };
}

/** 命令路由表：键 = Tauri 命令名，值 = args → 结果（reject = CommandError 透传） */
type CommandHandler = (args: Record<string, unknown>) => unknown;
const handlers: Record<string, CommandHandler> = {
  todo_list: (): MockTodoView[] =>
    sortedTodos().map((item) => ({ ...item, age_level: ageLevel(item.created_at, Date.now()) })),
  todo_add: (args) => {
    const text = String(args.text ?? "");
    const err = validateText(text);
    if (err) throw err;
    const activeSorts = state.todos
      .filter((todo) => !todo.done)
      .map((todo) => todo.sort_order ?? todo.id);
    const sortOrder = activeSorts.length > 0 ? Math.min(...activeSorts) - 1 : -1;
    const item: MockTodo = {
      id: ++state.todoSeq,
      text: text.trim(),
      done: false,
      created_at: Date.now(),
      done_at: null,
      has_note: false,
      sort_order: sortOrder,
    };
    state.todos.push(item);
    // 新建 todo 没有块行（Rust 同等：空列表，首块由编辑器本地懒创建）
    return item;
  },
  todo_toggle: (args) => {
    const id = Number(args.id);
    const item = state.todos.find((x) => x.id === id);
    if (!item) throw `待办条目不存在：${id}`;
    item.done = !item.done;
    item.done_at = item.done ? Date.now() : null;
    return item;
  },
  todo_rename: (args) => {
    const id = Number(args.id);
    const text = String(args.text ?? "");
    const err = validateText(text);
    if (err) throw err;
    const item = state.todos.find((x) => x.id === id);
    if (!item) throw `待办条目不存在：${id}`;
    item.text = text.trim();
    return item;
  },
  blocks_list: (args) => {
    const { kind, id } = parseOwner(args);
    // 清单缺失条目返回空数组（对齐 Rust；气泡/白板 owner 必须存在）
    if (kind !== "note" && !ownerExists(kind, id)) throw `块域不存在：${kind}:${id}`;
    return activeBlocks(kind, id).map(toBlockView);
  },
  blocks_save: (args) => {
    const { kind, id } = parseOwner(args);
    if (!ownerExists(kind, id)) throw `块域不存在：${kind}:${id}`;
    const input = (args.blocks ?? []) as Array<{
      id: number;
      kind: "Text" | "Image";
      text: string;
    }>;
    const validationError = validateMockBlocks(input);
    if (validationError) throw validationError;
    const old = allBlocks(kind, id);
    const seen = new Set<number>();
    for (const block of input) {
      if (block.id > 0) {
        if (seen.has(block.id)) throw `详情块 id 重复：${block.id}`;
        seen.add(block.id);
        const owner = blockOwnerOf(block.id);
        if (owner != null && owner !== ownerKey(kind, id)) {
          throw `详情块 id 属于其他条目：${block.id}`;
        }
      }
      if (block.kind === "Image" && block.id <= 0) {
        throw "图块必须来自已落盘图块（id > 0）";
      }
      if (block.kind === "Image") {
        const prev = old.find((item) => item.id === block.id);
        if (!prev || prev.kind !== "Image" || !prev.image_path) {
          throw `图块 id 不是有效图块：${block.id}`;
        }
      }
    }
    const keep = new Set(input.filter((block) => block.id > 0).map((block) => block.id));
    const saved: MockBlock[] = [];
    // 图块删除先软删除保留行；文本块直接删除（镜像 Rust set_blocks）
    for (const prev of old) {
      if (keep.has(prev.id)) continue;
      if (prev.kind === "Image") {
        saved.push({ ...prev, deleted_at: prev.deleted_at ?? Date.now() });
      }
    }
    for (const block of input) {
      const prev = block.id > 0 ? old.find((item) => item.id === block.id) : undefined;
      if (block.kind === "Image") {
        saved.push({
          ...prev!,
          text: "",
          image_path: prev!.image_path,
          deleted_at: null,
        });
        continue;
      }
      if (prev?.kind === "Image") {
        // 本地图块不能原地降级为文本（镜像 Rust FIX015.2）
        throw `本地图块不能原地降级为文本块：${block.id}`;
      }
      saved.push({
        id: prev ? prev.id : ++state.blockSeq,
        kind: "Text",
        text: block.text,
        image_path: null,
        deleted_at: null,
      });
    }
    // 空块规则是"显示/保存点"规则（前端归一化）——DB 侧不校验中间态
    state.blocks.set(ownerKey(kind, id), saved);
    if (kind === "note") recomputeHasNote(id);
    return activeBlocks(kind, id).map(toBlockView);
  },
  blocks_purge_deleted: (args): void => {
    const { kind, id } = parseOwner(args);
    state.blocks.set(
      ownerKey(kind, id),
      allBlocks(kind, id).filter((block) => !block.deleted_at),
    );
    if (kind === "note") recomputeHasNote(id);
  },
  blocks_paste_image: (args) => {
    const { kind, id } = parseOwner(args);
    if (!ownerExists(kind, id)) throw `块域不存在：${kind}:${id}`;
    const blockId = Number(args.blockId);
    const list = activeBlocks(kind, id);
    const idx = list.findIndex((block) => block.id === blockId);
    if (idx < 0) throw `详情块不存在：${blockId}`;
    const before = String(args.before ?? "");
    const after = String(args.after ?? "");
    const keepBefore = before.trim() !== "";
    const keepAfter = after.trim() !== "";
    const next: MockBlock[] = list.map((block) => ({ ...block }));
    if (!keepBefore) {
      // 上段为空 → 原块顶替为图块（不再留一个空文本块）
      next[idx] = {
        id: next[idx].id,
        kind: "Image",
        text: "",
        image_path: MOCK_NOTE_IMAGE,
        deleted_at: null,
      };
    } else {
      next[idx].text = before;
      next.splice(idx + 1, 0, {
        id: ++state.blockSeq,
        kind: "Image",
        text: "",
        image_path: MOCK_NOTE_IMAGE,
        deleted_at: null,
      });
    }
    const imageIdx = keepBefore ? idx + 1 : idx;
    if (keepAfter) {
      next.splice(imageIdx + 1, 0, {
        id: ++state.blockSeq,
        kind: "Text",
        text: after,
        image_path: null,
        deleted_at: null,
      });
    } else if (next[next.length - 1]?.kind === "Image") {
      // 末图补空文本块：图成为最后一块时必须可继续输入
      next.push({
        id: ++state.blockSeq,
        kind: "Text",
        text: "",
        image_path: null,
        deleted_at: null,
      });
    }
    const validationError = validateMockBlocks(next);
    if (validationError) throw validationError;
    const tombstones = allBlocks(kind, id).filter((block) => block.deleted_at);
    state.blocks.set(ownerKey(kind, id), [...tombstones, ...next]);
    if (kind === "note") recomputeHasNote(id);
    // 返回深拷贝，不把内部数组交给调用方
    return { status: "image", blocks: next.map(toBlockView) };
  },
  blocks_paste_html: (args) => {
    // DEV 最小镜像——只处理单图 + 前后文本；远端图不入 mock 下载链
    const { kind, id } = parseOwner(args);
    if (!ownerExists(kind, id)) throw `块域不存在：${kind}:${id}`;
    const blockId = Number(args.blockId);
    const html = String(args.html ?? "");
    const list = activeBlocks(kind, id);
    const idx = list.findIndex((block) => block.id === blockId);
    if (idx < 0) throw `详情块不存在：${blockId}`;
    if (!htmlHasImage(html)) {
      return { outcome: { status: "no_image" }, pending: [] };
    }
    const before = String(args.before ?? "");
    const after = String(args.after ?? "");
    const keepBefore = before.trim() !== "";
    const keepAfter = after.trim() !== "";
    const imageCount = htmlImageCount(html);
    const next: MockBlock[] = list.map((block) => ({ ...block }));
    const images: MockBlock[] = Array.from({ length: imageCount }, () => ({
      id: ++state.blockSeq,
      kind: "Image" as const,
      text: "",
      image_path: MOCK_NOTE_IMAGE,
      deleted_at: null,
    }));
    if (!keepBefore) {
      // 上段为空：首图顶替原块，其余图顺延
      next[idx] = { ...images[0], id: next[idx].id };
      next.splice(idx + 1, 0, ...images.slice(1));
    } else {
      next[idx].text = before;
      next.splice(idx + 1, 0, ...images);
    }
    const cursor = (keepBefore ? idx + 1 : idx) + imageCount;
    if (keepAfter) {
      next.splice(cursor, 0, {
        id: ++state.blockSeq,
        kind: "Text",
        text: after,
        image_path: null,
        deleted_at: null,
      });
    } else if (next[next.length - 1]?.kind === "Image") {
      next.push({
        id: ++state.blockSeq,
        kind: "Text",
        text: "",
        image_path: null,
        deleted_at: null,
      });
    }
    const validationError = validateMockBlocks(next);
    if (validationError) throw validationError;
    const tombstones = allBlocks(kind, id).filter((block) => block.deleted_at);
    state.blocks.set(ownerKey(kind, id), [...tombstones, ...next]);
    if (kind === "note") recomputeHasNote(id);
    return {
      outcome: { status: "image", blocks: next.map(toBlockView) },
      pending: [],
    };
  },
  blocks_copy_selection: () => null,
  blocks_fetch_pending_images: () => null,
  set_board_backdrop: () => null,
  settings_suspend_bubble_hotkey: () => null,
  settings_resume_bubble_hotkey: () => null,
  tray_preview_resize: () => null,
  tray_menu_resize: () => null,
  tray_menu_action: () => null,
  main_hide_to_tray: () => null,
  blocks_reorder: (args) => {
    const { kind, id } = parseOwner(args);
    const ids = (args.ids ?? []) as number[];
    const list = activeBlocks(kind, id);
    const byId = new Map(list.map((block) => [block.id, block]));
    const reordered = ids
      .map((blockId) => byId.get(blockId))
      .filter((block): block is MockBlock => block != null);
    if (reordered.length !== list.length) throw "重排 id 集合不合法：详情块集";
    const tombstones = allBlocks(kind, id).filter((block) => block.deleted_at);
    state.blocks.set(ownerKey(kind, id), [...tombstones, ...reordered]);
    return null;
  },
  blocks_open_image: () => null,
  todo_archive_list: () =>
    state.todos
      .filter((todo) => todo.done)
      .sort((a, b) => (b.done_at ?? 0) - (a.done_at ?? 0) || b.id - a.id),
  todo_remove: (args) => {
    const id = Number(args.id);
    const idx = state.todos.findIndex((x) => x.id === id);
    if (idx < 0) throw `待办条目不存在：${id}`;
    state.todos.splice(idx, 1);
    state.blocks.delete(ownerKey("note", id)); // 连带清块（镜像 Rust 连带删除）
    return null;
  },
  // 重排（PL013）：ids = 未完成条目目标全量序——校验语义对齐 Rust（长度/幽灵/重复）
  todo_reorder: (args) => {
    const ids = (args.ids as unknown[]).map(Number);
    const actives = state.todos.filter((todo) => !todo.done);
    const uniq = new Set(ids);
    if (ids.length !== uniq.size || ids.length !== actives.length) {
      throw "重排 id 集合不合法：与未完成集不一致";
    }
    const set = new Set(actives.map((todo) => todo.id));
    for (const id of ids) {
      if (!set.has(id)) throw `重排 id 集合不合法：幽灵 id ${id}`;
    }
    ids.forEach((id, order) => {
      const item = state.todos.find((todo) => todo.id === id);
      if (item) item.sort_order = order;
    });
    return null;
  },
  bubble_list: (): MockBubbleSnapshot => ({
    // 展示 = sort_order 升序（PL013 拖拽序；缺省回退 id 序）——对齐 Rust list_bubbles
    items: [...state.bubbles]
      .sort((a, b) => (a.sort_order ?? a.id) - (b.sort_order ?? b.id) || a.id - b.id)
      .map(bubbleView),
  }),
  // 捕获：mock 环境无剪贴板——localStorage 开关造图片气泡走全链，默认模拟文本。
  // PL028：内容按块写入 blocks(owner='bubble')，壳只留 id / sort_order
  bubble_capture: () => {
    if (localStorage.getItem("mock-capture-fail") === "1") {
      throw "剪贴板读取失败：The clipboard could not be read";
    }
    const min = Math.min(0, ...state.bubbles.map((shell) => shell.sort_order ?? shell.id));
    if (localStorage.getItem("mock-capture-image") === "1") {
      const d = new Date();
      const p = (n: number): string => String(n).padStart(2, "0");
      const stamp = `${String(d.getFullYear()).slice(2)}${p(d.getMonth() + 1)}${p(d.getDate())}${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
      const preview = `🖼️ 截图 ${stamp}`;
      const shell: MockBubbleShell = { id: ++state.bubbleSeq, sort_order: min - 1 };
      state.bubbles.push(shell);
      state.blocks.set(ownerKey("bubble", shell.id), [
        {
          id: ++state.blockSeq,
          kind: "Image",
          text: "",
          image_path: MOCK_NOTE_IMAGE,
          image_preview: preview,
        },
        {
          id: ++state.blockSeq,
          kind: "Text",
          text: "",
          image_path: null,
        },
      ]);
      return { status: "added", item: bubbleView(shell) };
    }
    const text = `[mock 捕获] ${new Date().toLocaleTimeString()} 的剪贴板内容`;
    const signature = JSON.stringify([["Text", text, ""]]);
    if (state.bubbles.some((shell) => bubbleSignature(shell.id) === signature)) {
      return { status: "duplicate" };
    }
    const shell: MockBubbleShell = { id: ++state.bubbleSeq, sort_order: min - 1 };
    state.bubbles.push(shell);
    state.blocks.set(ownerKey("bubble", shell.id), splitLines(text));
    return { status: "added", item: bubbleView(shell) };
  },
  // 整条复制（Rust 保留的后端便捷命令；前端详情/列表统一走 blocks_copy_selection）
  bubble_copy: (args) => {
    const id = Number(args.id);
    if (!state.bubbles.some((shell) => shell.id === id)) throw `气泡条目不存在：${id}`;
    return null;
  },
  bubble_remove: (args) => {
    const id = Number(args.id);
    const idx = state.bubbles.findIndex((x) => x.id === id);
    if (idx < 0) throw `气泡条目不存在：${id}`;
    state.bubbles.splice(idx, 1);
    state.blocks.delete(ownerKey("bubble", id));
    return null;
  },
  bubble_clear: () => {
    const removed = state.bubbles.length;
    for (const shell of state.bubbles) state.blocks.delete(ownerKey("bubble", shell.id));
    state.bubbles = [];
    return removed;
  },
  // 重排（PL013）：ids = 全量气泡目标序——校验语义对齐 Rust
  bubble_reorder: (args) => {
    const ids = (args.ids as unknown[]).map(Number);
    const uniq = new Set(ids);
    if (ids.length !== uniq.size || ids.length !== state.bubbles.length) {
      throw "重排 id 集合不合法：与气泡集不一致";
    }
    const set = new Set(state.bubbles.map((shell) => shell.id));
    for (const id of ids) {
      if (!set.has(id)) throw `重排 id 集合不合法：幽灵 id ${id}`;
    }
    ids.forEach((id, order) => {
      const shell = state.bubbles.find((item) => item.id === id);
      if (shell) shell.sort_order = order;
    });
    return null;
  },
  // 设置（PL014.2）：读取/写入气泡提醒上限（内存态，设置板步进回显用）
  settings_get_max_bubbles: () => MAX_BUBBLES,
  settings_get_bubble_max_limit: () => BUBBLE_MAX_LIMIT,
  settings_set_max_bubbles: (args) => {
    const value = Number(args.value);
    MAX_BUBBLES = Number.isFinite(value)
      ? Math.min(BUBBLE_MAX_LIMIT, Math.max(1, Math.trunc(value)))
      : 5;
    return null;
  },
  // 窗口偏好（PL017）：置顶与贴边吸附开关（内存态，设置板 toggle 断言用）
  settings_get_always_on_top: () => MOCK_ALWAYS_ON_TOP,
  settings_set_always_on_top: (args) => {
    MOCK_ALWAYS_ON_TOP = Boolean(args.on);
    return null;
  },
  settings_get_snap_to_edge: () => MOCK_SNAP_TO_EDGE,
  settings_set_snap_to_edge: (args) => {
    MOCK_SNAP_TO_EDGE = Boolean(args.on);
    return null;
  },
  // 主题三态（FIX013.2）：读取/写入（内存态，越界钳 0 对齐 Rust clamp_theme）
  settings_get_theme: () => MOCK_THEME,
  settings_set_theme: (args) => {
    const theme = Number(args.theme);
    MOCK_THEME = theme === 1 || theme === 2 ? theme : 0;
    return null;
  },
  // 界面语言（PL029）：system / zh-CN / en-US；mock system 固定回 zh-CN。
  settings_get_language: () => MOCK_LANGUAGE,
  settings_set_language: (args) => {
    const mode = String(args.mode ?? "");
    if (!["system", "zh-CN", "en-US"].includes(mode)) {
      throw `界面语言非法：${mode}（应为 system / zh-CN / en-US）`;
    }
    MOCK_LANGUAGE = mode as "system" | "zh-CN" | "en-US";
    return null;
  },
  effective_language: (args) => {
    const mode = String(args.mode ?? "");
    if (!["system", "zh-CN", "en-US"].includes(mode)) {
      throw `界面语言非法：${mode}（应为 system / zh-CN / en-US）`;
    }
    return mode === "en-US" ? "en-US" : "zh-CN";
  },
  // 气泡热键（PL015，FIX004.5）：读取/写入组合键（内存态 + parse 同规校验）
  settings_get_bubble_hotkey: () => MOCK_BUBBLE_HOTKEY,
  settings_set_bubble_hotkey: (args) => {
    const combo = String(args.combo ?? "");
    const aliases = new Map([
      ["CTRL", "CTRL"],
      ["CONTROL", "CTRL"],
      ["ALT", "ALT"],
      ["SHIFT", "SHIFT"],
      ["WIN", "WIN"],
      ["SUPER", "WIN"],
    ]);
    const mods = ["CTRL", "ALT", "SHIFT", "WIN"];
    const parts = combo
      .toUpperCase()
      .split("+")
      .map((part) => part.trim());
    const modParts = parts
      .filter((part) => aliases.has(part))
      .map((part) => aliases.get(part) as string);
    const main = parts.filter((part) => !aliases.has(part));
    if (new Set(modParts).size !== modParts.length) throw `热键组合含重复修饰键：${combo}`;
    const modOk = modParts.length >= 1;
    const mainOk =
      main.length === 1 && (/^[A-Z0-9]$/.test(main[0]) || /^F([1-9]|1[0-2])$/.test(main[0]));
    if (!modOk || !mainOk) throw `热键组合不合法：${combo}`;
    if (mockBubbleHotkeyBusy) throw "热键注册失败（热键可能被其它程序占用）";
    // FIX016.19：只排序修饰键，主键单独追加；主键不能参与 mods.indexOf 排序
    const ordered = [...mods.filter((mod) => modParts.includes(mod)), ...main];
    MOCK_BUBBLE_HOTKEY = ordered
      .map((part) =>
        part === "CTRL"
          ? "Ctrl"
          : part === "WIN"
            ? "Win"
            : part.charAt(0) + part.slice(1).toLowerCase(),
      )
      .join("+");
    return MOCK_BUBBLE_HOTKEY;
  },
};

/** mock invoke 主入口（签名对齐 @tauri-apps/api/core invoke）。
 * plugin:* 命令（event|listen / window|is_focused 等）= Tauri 官方插件 IPC——
 * 一律安全假响应（unlistenId / false），防组件 onMounted 链路被拒中断 */
export async function mockInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (cmd.startsWith("plugin:")) {
    if (cmd.includes("listen") || cmd.includes("register")) return ++callbackSeq as T;
    if (cmd.includes("is_focused")) return false as T;
    return null as T;
  }
  const handler = handlers[cmd];
  if (!handler) throw `未知命令（mock 未实现）：${cmd}`;
  return handler(args ?? {}) as T;
}

/** 是否应启用 mock：DEV 构建 且 非 Tauri 运行时（真 internals 缺席） */
export function shouldMock(): boolean {
  return import.meta.env.DEV && !("__TAURI_INTERNALS__" in window);
}

/** 测试辅助：mock 是否覆盖某真机命令（FIX014.27 命令清单一致性）。 */
export function hasMockCommand(name: string): boolean {
  return Object.prototype.hasOwnProperty.call(handlers, name);
}

/** 事件回调注册计数（transformCallback 分配 id 用） */
let callbackSeq = 0;

/** 安装假 internals：invoke 路由内存模拟 + 补全 event/window API 依赖的最小 internals 面 */
export function installMockInvoke(): void {
  if (!shouldMock()) return;
  seed();
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
    invoke: mockInvoke,
    transformCallback: (callback: unknown, once?: boolean) => {
      void callback;
      void once;
      return ++callbackSeq;
    },
    unregisterCallback: (id: number) => {
      void id;
    },
    convertFileSrc: (filePath: string, protocol = "asset") => `${protocol}://localhost/${filePath}`,
    metadata: { currentWindow: { label: "mock" }, currentWebview: { label: "mock" } },
  };
  console.info("[mock] invoke 通道已切换内存模拟（DEV-only，生产构建不存在）");
}
