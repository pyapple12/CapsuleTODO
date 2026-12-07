/**
 * 界面文案字典与语言切换（PL029）。
 *
 * 设计：`zhCN` 是 key 事实源（`as const`），`enUS` 用 `Record<keyof typeof zhCN, string>`
 * 强制 key 对齐；`t()` 读响应式 `locale`，组件只写 key、不写中文。
 * 首帧语言由 Rust 的 `initialization_script` 注入 `window.__CT_LOCALE__`；
 * 纯浏览器 / 单测无注入时默认中文。
 */
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";

export type Locale = "zh-CN" | "en-US";
export type LanguageMode = "system" | Locale;

/** 中文 = key 事实源：所有用户可见文案 key 在此定义。 */
export const zhCN = {
  "app.tab.todos": "清单",
  "app.tab.bubbles": "气泡",
  "app.tab.board": "白板",

  "add.placeholder": "添加一条待办…",
  "add.fail": "添加失败！",
  "todo.empty": "暂无待办，添加一条吧",
  "todo.hasNote": "有笔记",
  "todo.ageYellow": "已超过24小时了哦\u00a0\u00a0｜ω･) WATCHING",
  "todo.ageRed": "2天都过去了哟\u00a0\u00a0( ﾟдﾟ) …… 大懒虫",

  "archive.tooltip": "归档",
  "archive.completed": "已完成 {count}",
  "archive.empty": "暂无已完成，去清单勾一条吧",

  "settings.tooltip": "设置",
  "settings.title": "设置",
  "settings.followSystem": "跟随系统",
  "settings.followDesc": "开启后主题随系统深浅自动切换",
  "settings.daynight": "日夜切换",
  "settings.daynightFollow": "跟随系统当前深浅自动切换",
  "settings.daynightManual": "手动选择浅色或暗色",
  "settings.alwaysOnTop": "窗口置顶",
  "settings.alwaysOnTopDesc": "关闭后板子允许被其他窗口遮挡",
  "settings.snap": "贴边吸附",
  "settings.snapDesc": "拖到屏幕边缘 50px 内自动贴边停驻",
  "settings.bubbleLimit": "气泡提醒数量",
  "settings.bubbleLimitDesc": "超过该数量时显示清理提醒",
  "settings.decrease": "减少",
  "settings.increase": "增加",
  "settings.hotkey": "气泡捕获热键",
  "settings.hotkeyDesc": "任意应用复制文本后按此键捕获",
  "settings.hotkeyRecording": "按下新组合键（Esc 取消）",
  "settings.hotkeyNotSet": "未设置",
  "settings.hotkeyRecordingLabel": "录制中…",
  "settings.hotkeyFail": "热键注册失败",
  "settings.language": "语言",
  "settings.languageDesc": "界面语言",
  "settings.languageSystem": "System",
  "settings.languageZh": "中文",
  "settings.languageEn": "EN",
  "settings.languageFail": "语言切换失败",

  "detail.titleLabel": "标题",
  "detail.titlePlaceholder": "最多 12 字",
  "detail.bodyPlaceholder": "添加描述、清单、想法…",
  "detail.bubbleLoadFail": "气泡内容加载失败",

  "block.brokenImage": "图片文件已移动或删除",
  "block.deleteImage": "删除图片",
  "block.detailImageAlt": "详情图片",

  "bubbleView.empty": "暂无内容",
  "bubbleView.imageAlt": "气泡图片",

  "bubbles.capture": "捕获剪贴板",
  "bubbles.captured": "已捕获",
  "bubbles.copied": "已复制",
  "bubbles.duplicate": "重复捕获，无效！",
  "bubbles.clearAll": "一键清空",
  "bubbles.clearConfirm": "确认清空 {count} 条？",
  "bubbles.warning": "气泡已经超过{max}个啦！都溢出来啦！(*ﾉωﾉ) EEK",
  "bubbles.empty": "暂无气泡，点上方捕获剪贴板",
  "bubbles.hasImage": "含图片",
  "bubbles.captureFail": "捕获失败",
  "bubbles.clearFail": "清空失败",

  "whiteboard.placeholder": "随手记点什么…",
  "whiteboard.loadFail": "白板加载失败",
  "whiteboard.saveFail": "白板保存失败",

  "del.aria": "删除",

  "trayMenu.show": "聚焦主窗",
  "trayMenu.snap": "贴边吸附",
  "trayMenu.top": "窗口置顶",
  "trayMenu.quit": "退出",
  "trayPreview.empty": "暂无待办",
} as const;

/** 英文：必须与中文 key 完全一致（缺 key 编译报错）。 */
export const enUS: Record<keyof typeof zhCN, string> = {
  "app.tab.todos": "Todos",
  "app.tab.bubbles": "Bubbles",
  "app.tab.board": "Board",

  "add.placeholder": "Add a todo…",
  "add.fail": "Add failed!",
  "todo.empty": "No todos yet; add one",
  "todo.hasNote": "Has note",
  "todo.ageYellow": "Over 24 hours\u00a0\u00a0｜ω･) WATCHING",
  "todo.ageRed": "2 days passed\u00a0\u00a0( ﾟдﾟ) … lazybones",

  "archive.tooltip": "Archive",
  "archive.completed": "Completed {count}",
  "archive.empty": "Nothing completed yet",

  "settings.tooltip": "Settings",
  "settings.title": "Settings",
  "settings.followSystem": "Follow system",
  "settings.followDesc": "Theme follows system light/dark",
  "settings.daynight": "Light / dark",
  "settings.daynightFollow": "Following system light/dark",
  "settings.daynightManual": "Manual light or dark",
  "settings.alwaysOnTop": "Always on top",
  "settings.alwaysOnTopDesc": "Allow other windows to cover",
  "settings.snap": "Snap to edge",
  "settings.snapDesc": "Snap within 50px of a screen edge",
  "settings.bubbleLimit": "Bubble reminder",
  "settings.bubbleLimitDesc": "Warn when exceeding this count",
  "settings.decrease": "Decrease",
  "settings.increase": "Increase",
  "settings.hotkey": "Capture hotkey",
  "settings.hotkeyDesc": "Copy text anywhere, then press",
  "settings.hotkeyRecording": "Press keys (Esc cancels)",
  "settings.hotkeyNotSet": "Not set",
  "settings.hotkeyRecordingLabel": "Recording…",
  "settings.hotkeyFail": "Hotkey failed",
  "settings.language": "Language",
  "settings.languageDesc": "Interface language",
  "settings.languageSystem": "System",
  "settings.languageZh": "中文",
  "settings.languageEn": "EN",
  "settings.languageFail": "Language switch failed",

  "detail.titleLabel": "Title",
  "detail.titlePlaceholder": "12 chars max",
  "detail.bodyPlaceholder": "Add details, lists, ideas…",
  "detail.bubbleLoadFail": "Bubble load failed",

  "block.brokenImage": "Image moved or deleted",
  "block.deleteImage": "Delete image",
  "block.detailImageAlt": "Detail image",

  "bubbleView.empty": "No content",
  "bubbleView.imageAlt": "Bubble image",

  "bubbles.capture": "Capture",
  "bubbles.captured": "Captured",
  "bubbles.copied": "Copied",
  "bubbles.duplicate": "Duplicate, ignored!",
  "bubbles.clearAll": "Clear all",
  "bubbles.clearConfirm": "Clear {count}?",
  "bubbles.warning": "Too many bubbles! Max {max}. (*ﾉωﾉ) EEK",
  "bubbles.empty": "No bubbles yet; capture above",
  "bubbles.hasImage": "Has image",
  "bubbles.captureFail": "Capture failed",
  "bubbles.clearFail": "Clear failed",

  "whiteboard.placeholder": "Jot something…",
  "whiteboard.loadFail": "Whiteboard load failed",
  "whiteboard.saveFail": "Whiteboard save failed",

  "del.aria": "Delete",

  "trayMenu.show": "Show window",
  "trayMenu.snap": "Snap to edge",
  "trayMenu.top": "Always on top",
  "trayMenu.quit": "Quit",
  "trayPreview.empty": "No todos",
};

export type MessageKey = keyof typeof zhCN;

const dicts: Record<Locale, Record<MessageKey, string>> = {
  "zh-CN": zhCN,
  "en-US": enUS,
};

/** 注入的启动语言（Rust initialization_script）；无则 null。 */
function injectedLocale(): Locale | null {
  const raw = (window as Window & { __CT_LOCALE__?: unknown }).__CT_LOCALE__;
  return parseLocale(raw);
}

/** 只接受受支持的 BCP-47 tag；其它值返回 null。 */
export function parseLocale(raw: unknown): Locale | null {
  return raw === "en-US" ? "en-US" : raw === "zh-CN" ? "zh-CN" : null;
}

/** 当前语言（响应式；`t()` 读它，组件模板自动重渲染）。 */
export const locale = ref<Locale>(injectedLocale() ?? "zh-CN");
const mode = ref<LanguageMode>("system");

/** 取当前语言文案；`{name}` 占位符替换；缺 key 回退中文/key。 */
export function t(key: MessageKey, params?: Record<string, string | number>): string {
  let text = dicts[locale.value][key] ?? dicts["zh-CN"][key] ?? key;
  if (params != null) {
    for (const [name, value] of Object.entries(params)) {
      text = text.replaceAll(`{${name}}`, String(value));
    }
  }
  return text;
}

/** 应用语言：更新响应式状态 + `<html lang>`。 */
export function applyLocale(next: Locale): void {
  locale.value = next;
  document.documentElement.lang = next;
}

/** 事件 / 注入 tag 的统一入口：非法值不改语言，只落 console。 */
export function applyLocaleTag(raw: unknown): void {
  const next = parseLocale(raw);
  if (next == null) {
    console.warn("忽略非法语言 tag", raw);
    return;
  }
  applyLocale(next);
}

applyLocale(locale.value);

/** 切换语言模式：显式值本地应用；`system` 交给 Rust 解析。 */
export async function setLanguageMode(next: LanguageMode): Promise<void> {
  mode.value = next;
  if (next === "system") {
    const resolved = await invoke<Locale>("effective_language", { mode: next });
    applyLocaleTag(resolved);
  } else {
    applyLocale(next);
  }
}

/** 启动初始化：显式值直接应用；`system` 已由注入脚本解析则跳过重复 IPC。 */
export async function initLanguage(next: LanguageMode): Promise<void> {
  const modeNext: LanguageMode = next === "zh-CN" || next === "en-US" ? next : "system";
  mode.value = modeNext;
  if (modeNext !== "system") {
    applyLocale(modeNext);
    return;
  }
  if (injectedLocale() != null) {
    return;
  }
  try {
    const resolved = await invoke<Locale>("effective_language", { mode: "system" });
    applyLocaleTag(resolved);
  } catch (err) {
    console.error("effective_language 调用失败，保持当前语言", err);
  }
}

/** 当前语言模式（测试/诊断用）。 */
export function currentMode(): LanguageMode {
  return mode.value;
}
