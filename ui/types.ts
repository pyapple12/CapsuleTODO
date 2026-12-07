// IPC DTO 镜像类型：Rust serde 为契约单一来源（core/src/todo.rs、commands/todo.rs），防多处声明漂移

/** UI 文本输入上限（FIX007.10 单源：三处 maxlength 引用；= Rust MAX_TEXT_LEN 24
 * 的一半兼容余量，联动关系锚 core/src/todo.rs 注释——改上限两端同步） */
export const UI_TEXT_MAX_LEN = 12;

/** 详情笔记长度上限（PL028：与 Rust `block::MAX_BLOCK_TEXT_LEN` 同值；改一处两端同步） */
export const UI_NOTE_MAX_LEN = 10_000;

/** 详情块数上限（PL028：与 Rust `block::MAX_BLOCKS` 同值；改一处两端同步） */
export const UI_NOTE_MAX_BLOCKS = 100;

/** 远端图下载占位文案（PL028 / PL029：与 Rust `storage::PENDING_IMAGE_TEXT` 同源，
 * 改一处必须同步；后台成功/失败事件都按这个文本判断本地是否仍是占位） */
export const PENDING_IMAGE_TEXT = "🖼 …";

/** 龄期提醒档位（镜像 AgeLevel；裁决在 Rust，前端只读渲染） */
export type AgeLevel = "None" | "Yellow" | "Red";

/** 界面语言模式（PL029；与 config.json 的 language 同值） */
export type LanguageMode = "system" | "zh-CN" | "en-US";

/** 单条待办（镜像 TodoItem；PL010 三字段扩容） */
export interface TodoItem {
  /** 条目唯一标识（创建序） */
  id: number;
  /** 待办文本 */
  text: string;
  /** 完成态 */
  done: boolean;
  /** 创建时刻 epoch 毫秒（存量迁移行 = null，不模拟时间） */
  created_at: number | null;
  /** 完成时刻 epoch 毫秒（勾选置值、退回清空） */
  done_at: number | null;
  /** 详情有无裁决（PL027 改口径：任一块非空——存在图块或存在 trim 非空文本块；
   * Rust SQL 单源下发，红点指示依据——前端禁自行判空） */
  has_note: boolean;
}

/** 块类型（镜像 BlockKind，PL028） */
export type BlockKind = "Text" | "Image";

/** 详情块类型别名（PL028 起统一 BlockView；保留旧名供既有用例与语义引用） */
export type NoteBlockKind = BlockKind;

/** 块域（镜像 BlockOwner）：note = 清单详情 / bubble = 气泡 / board = 白板 */
export type BlockOwnerKind = "note" | "bubble" | "board";

/** 块视图（镜像 BlockView，PL028）：有序块序列（一段一行一块，图块插在文字之间） */
export interface BlockView {
  /** 块唯一标识（本地新块在保存前为 0） */
  id: number;
  /** 块类型 */
  kind: BlockKind;
  /** 文本内容（图块恒空串） */
  text: string;
  /** 图片绝对路径（图块专用，文本块 null）——有预览时后端回预览路径 */
  image_path: string | null;
}

/** 详情块别名（PL027 名称，PL028 起 = BlockView） */
export type NoteBlock = BlockView;

/** 块保存入参（镜像 BlockInput，PL028）：新块 id = 0，图块只回既有 id */
export interface BlockInput {
  /** 块 id（0 = 本地新文本块） */
  id: number;
  /** 块类型 */
  kind: BlockKind;
  /** 文本内容（图块恒空串） */
  text: string;
}

/** 复制入参（镜像 Rust NoteCopyBlockInput，PL028）：文本块原文 + 图块 id */
export interface NoteCopyBlockInput {
  /** 块类型 */
  kind: BlockKind;
  /** 选区内的文本（图块恒空串） */
  text: string;
  /** 图块 id（文本块也带，供原地复用） */
  block_id: number;
}

/** 粘贴插图结果（镜像 NotePasteOutcome，PL027）：image = 已插入并回新块列表；
 * no_image = 剪贴板无图（前端回落文本粘贴） */
export type NotePasteOutcome = { status: "image"; blocks: BlockView[] } | { status: "no_image" };

/** 远端图后台任务（镜像 PendingImageJob，PATCH002.76）：blockId = 占位文本块 id */
export interface PendingImageJob {
  /** 占位文本块 id */
  blockId: number;
  /** 规范化后的 http(s) URL */
  url: string;
}

/** HTML 粘贴结果（镜像 PasteHtmlResult，PATCH002.76）：先应用 outcome，再启动 pending 后台 */
export interface PasteHtmlResult {
  /** 粘贴结果（占位块已入库） */
  outcome: NotePasteOutcome;
  /** 待后台下载的远端图任务 */
  pending: PendingImageJob[];
}

/** 清单视图条目（镜像 TodoView = TodoItem 扁平 + 龄期档位） */
export type TodoView = TodoItem & {
  /** 龄期提醒档位（无/黄/红） */
  age_level: AgeLevel;
};

/** 单条气泡（镜像 BubbleItem，PL028 起为块壳的派生预览） */
export interface BubbleItem {
  /** 条目唯一标识（创建序） */
  id: number;
  /** 预览文本 = 首块文本；首块为图 → 占位文案（截图 / 文件图按后端派生） */
  text: string;
  /** 首块类型（Image = 首块即图，列表行仍只显示占位文案） */
  kind: BlockKind;
  /** 任意图块存在（列表红点角标依据，PL028） */
  has_image: boolean;
}

/** 气泡页快照（镜像 BubbleSnapshot；满额提醒显隐由前端本地阈值裁决，FIX004.23） */
export interface BubbleSnapshot {
  /** 气泡列表（sort_order 升序 = 拖拽序，PL013 起） */
  items: BubbleItem[];
}

/** 气泡捕获结果（镜像 BubbleCaptureOutcome；duplicate = 重复内容未入库，PL015.5） */
export type BubbleCaptureOutcome = { status: "added"; item: BubbleItem } | { status: "duplicate" };

/** 窗口偏好广播载荷（FIX006.11 镜像 PrefsSnapshot；Rust 侧单一来源 = commands/settings.rs） */
export interface PrefsView {
  /** 窗口置顶开关 */
  always_on_top: boolean;
  /** 贴边吸附开关 */
  snap_to_edge: boolean;
  /** 主题三态（FIX013.2：0=跟随系统/1=浅色/2=暗色） */
  theme: number;
}
