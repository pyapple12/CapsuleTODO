<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { bindOverlayState, syncVeils } from "../composables/useVeils";
import { t, type LanguageMode } from "../i18n";

// ===== 设置板（design panels.js setSettings 移植）：5 行设置（置顶 / 吸附 / 气泡上限 /
// 热键 / 语言）与气泡提醒数量步进（1~20，PL014.2 起落库持久化）。与归档板同构：
// 齿轮原点缩放飞出、双出口收板（再点齿轮 / 点板外）、三板互斥（经 opened 上抛父级）、
// 开板保色（.open）=====

const emit = defineEmits<{
  opened: [];
  "update:maxBubbles": [value: number];
  "update:alwaysOnTop": [value: boolean];
  "update:snapToEdge": [value: boolean];
  "update:language": [value: LanguageMode];
}>();

const props = defineProps<{
  /** 气泡提醒数量（父级持有，BubblesView 警告阈值同源） */
  maxBubbles: number;
  /** 窗口置顶开关（PL017，父级持有落库） */
  alwaysOnTop: boolean;
  /** 贴边吸附开关（PL017，父级持有落库） */
  snapToEdge: boolean;
  /** 界面语言模式（PL029：system / zh-CN / en-US） */
  language: LanguageMode;
  /** 语言保存失败短错误（父级 10s 自隐） */
  languageError?: string;
}>();

const overlay = ref<HTMLElement | null>(null);
const isOpen = ref(false);

/** 语言行三态（短标签，用户定案 System / 中文 / EN） */
const languageOptions = computed<Array<{ value: LanguageMode; label: string }>>(() => [
  { value: "system", label: t("settings.languageSystem") },
  { value: "zh-CN", label: t("settings.languageZh") },
  { value: "en-US", label: t("settings.languageEn") },
]);
const languageSaving = ref(false);

/** 点语言段：同值 / 保存中忽略；父级保存完成后由 prop 变化解除锁。 */
function pickLanguage(value: LanguageMode): void {
  if (languageSaving.value || value === props.language) return;
  languageSaving.value = true;
  emit("update:language", value);
}

watch(
  () => props.language,
  () => {
    languageSaving.value = false;
  },
);
watch(
  () => props.languageError,
  (error) => {
    if (error) languageSaving.value = false;
  },
);

// 帘联动注册：设置板开 = 其余滑杆/三角吃帘
bindOverlayState("settings", () => isOpen.value);

// —— 开合编排（panels.js setSettings 同构） ——

/** 开合设置板：开板动态落位（板顶=页签顶-4）+ 齿轮中心揭示原点 */
async function toggle(): Promise<void> {
  const next = !isOpen.value;
  if (next) {
    emit("opened"); // 三板互斥：父级收其余两板
    isOpen.value = true;
    syncVeils();
    await nextTick();
    const board = document.getElementById("board");
    const tabsEl = document.querySelector(".tabs");
    if (board && tabsEl && overlay.value) {
      const br = board.getBoundingClientRect();
      const tr = tabsEl.getBoundingClientRect();
      const top = Math.max(0, tr.top - br.top - 4);
      overlay.value.style.top = `${top}px`;
      // 齿轮中心的板内坐标（板左缘 14px，齿轮中心卡内 x = 卡宽 - 落位10 - 半宽15）
      overlay.value.style.setProperty("--origin-x", `${Math.round(br.width - 20 - 14)}px`);
      overlay.value.style.setProperty("--origin-y", `${20 - top}px`);
    }
  } else {
    isOpen.value = false;
    cancelHotkeyRecord(); // FIX004.2：收板必须退出录制态；PATCH002.85：并恢复旧热键
    syncVeils();
  }
}

/** 收板（互斥出口：归档/详情板开启时由父级调用）；已关早退 */
function close(): void {
  if (!isOpen.value) return;
  isOpen.value = false;
  cancelHotkeyRecord(); // FIX004.2 同款：收板退出录制态；PATCH002.85：并恢复旧热键
  syncVeils();
}

// FIX010.13：toggle 成员已从 expose 移除（模板内自用 @click，App 仅用 close）
defineExpose({ close });

/** 点板空白收板；点板外任何位置收板（panels.js 同款 document 级） */
function onOverlayDown(e: MouseEvent): void {
  if (!isOpen.value) return; // FIX016.15：收起态透明根不得翻回开板
  if ((e.target as HTMLElement).closest(".board-glass") === null) toggle();
}

function onDocClick(e: MouseEvent): void {
  if (!isOpen.value) return;
  const t = e.target as HTMLElement;
  if (!t.isConnected) return;
  if (t.closest(".settings-overlay") || t.closest(".settingsButton")) return;
  close();
}

// 固定暗色外观：无开关状态。

onMounted(() => {
  document.addEventListener("click", onDocClick);
  document.addEventListener("keydown", onHotkeyKeydown, true);
  void refreshBubbleLimit();
  void invoke<string>("settings_get_bubble_hotkey")
    .then((value) => (hotkeyText.value = value))
    .catch((err) => console.error("热键读取失败", err));
});

onUnmounted(() => {
  document.removeEventListener("click", onDocClick);
  document.removeEventListener("keydown", onHotkeyKeydown, true);
  if (hotkeyRecording.value) cancelHotkeyRecord(); // PATCH002.85：卸载时恢复旧热键
  window.clearTimeout(hotkeyRecordTimer);
});

// —— 气泡捕获热键（PL015.6）：当前组合显示 / 录制态全局按键录入 / 落库重注册 ——

const hotkeyText = ref("");
const hotkeyRecording = ref(false);
const hotkeyFailed = ref(false);
let hotkeyRecordTimer = 0;

/** 退出录制态并清计时器（FIX004.2：收板/切页签必须复位，否则 keydown capture
 * 持续吞一切按键 = 全应用键盘失灵）。PATCH002.85：只退态，不碰全局热键——
 * 取消/超时路径走 cancelHotkeyRecord 负责 resume。 */
function stopHotkeyRecord(): void {
  hotkeyRecording.value = false;
  window.clearTimeout(hotkeyRecordTimer);
}

/** PATCH002.85：取消录制并恢复旧热键（Esc / 3s 超时 / 收板 / 卸载）。
 * 只有确实处于录制态才 resume，避免非录制收板时误触发重注册。 */
function cancelHotkeyRecord(): void {
  const was = hotkeyRecording.value;
  stopHotkeyRecord();
  if (!was) return;
  void invoke("settings_resume_bubble_hotkey").catch((err) =>
    console.error("恢复气泡热键失败", err),
  );
}

/** 录制 3s 无操作自动结束（用户定案 2026-09-30）：任何按键都算操作，重置计时 */
function armHotkeyRecordTimer(): void {
  window.clearTimeout(hotkeyRecordTimer);
  hotkeyRecordTimer = window.setTimeout(cancelHotkeyRecord, 3000);
}

/** 进入录制态：全局 capture 阶段拦截下一个组合键（Esc 取消；3s 无操作自动结束）。
 * PATCH002.66：不清 hotkeyFailed——错误说明在录制提示后仍保留，取消即回来，保存成功才消失。
 * PATCH002.85：先挂起当前全局热键，否则 OS 会先吃掉当前组合（Ctrl+Alt+C → Ctrl+C）。 */
function startHotkeyRecord(): void {
  hotkeyRecording.value = true;
  armHotkeyRecordTimer();
  void invoke("settings_suspend_bubble_hotkey").catch((err) =>
    console.error("挂起气泡热键失败（录制可能不完整）", err),
  );
}

/** 录制态按键分流：修饰键单独按下继续等待；主键（字母/数字/F1-F12）完成组合；
 * Esc 取消；无修饰键的主键忽略（与 Rust parse 同规防落库即拒）。
 * FIX004.2：任何按键（含修饰键）都重置 3s 无操作计时 */
function onHotkeyKeydown(e: KeyboardEvent): void {
  if (!hotkeyRecording.value) return;
  e.preventDefault();
  e.stopPropagation();
  armHotkeyRecordTimer();
  if (e.key === "Escape") {
    cancelHotkeyRecord();
    return;
  }
  const mods: string[] = [];
  if (e.ctrlKey) mods.push("Ctrl");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (e.metaKey) mods.push("Win");
  if (mods.length === 0) return; // 无修饰键：等待修饰键先按下
  if (["Control", "Alt", "Shift", "Meta"].includes(e.key)) return; // 仍在按修饰键
  const mainKey = e.key.length === 1 ? e.key.toUpperCase() : e.key;
  if (!/^[A-Z0-9]$/.test(mainKey) && !/^F([1-9]|1[0-2])$/.test(mainKey)) return; // 不支持的主键忽略
  stopHotkeyRecord();
  void saveHotkey([...mods, mainKey].join("+"));
}

/** 落库 + 重注册：成功回显规范化组合并清错误；失败短句“热键注册失败”（Rust 已回滚旧键），
 * 完整错误只落 console / 日志。PATCH002.66：错误常驻到下一次成功保存。 */
async function saveHotkey(combo: string): Promise<void> {
  try {
    hotkeyText.value = await invoke<string>("settings_set_bubble_hotkey", { combo });
    hotkeyFailed.value = false;
  } catch (err) {
    console.error("热键注册失败", err);
    hotkeyFailed.value = true;
    // FIX015.26：后端 parse/save 早退恢复失败时的幂等兜底（后端已恢复则 no-op）。
    void invoke("settings_resume_bubble_hotkey").catch((resumeErr) =>
      console.error("热键失败后恢复失败", resumeErr),
    );
  }
}

// —— 气泡提醒数量步进（panels.js 同款）：范围 1~上限钳制，步进即落库持久化（PL014.2） ——

// 步进上限（FIX005.25 单一来源）：启动自 Rust settings_get_bubble_max_limit 拉取
//（默认 20 先行，拉取失败沿用），替代本地硬编码——上限调整只改 Rust 一处
const bubbleMaxLimit = ref(20); // FIX011.7：ref 用常规驼峰名（UPPER_CASE 留给真常量）
let settingBusy = false; // 落库请求防抖：进行中忽略连点

/** 拉取气泡上限（挂载时调用；失败沿用默认 20） */
async function refreshBubbleLimit(): Promise<void> {
  try {
    bubbleMaxLimit.value = await invoke<number>("settings_get_bubble_max_limit");
  } catch (err) {
    console.error("气泡上限拉取失败", err);
  }
}

/** 步进：先落库（settings_set_max_bubbles，Rust 钳制 1~上限），成功后经 v-model
 * 更新父级（PL014.2 持久化——重启后仍生效）；失败静默回退保持原值并落控制台 */
async function step(delta: -1 | 1): Promise<void> {
  const next = Math.min(bubbleMaxLimit.value, Math.max(1, props.maxBubbles + delta));
  if (next === props.maxBubbles || settingBusy) return;
  settingBusy = true;
  try {
    await invoke("settings_set_max_bubbles", { value: next });
    emit("update:maxBubbles", next);
  } catch (err) {
    console.error("保存气泡提醒数量失败", err);
  } finally {
    settingBusy = false;
  }
}

/** 置顶开关（PL017）：invoke 落库（Rust 侧即时 set_always_on_top），失败可见不改观感 */
async function toggleAlwaysOnTop(e: Event): Promise<void> {
  const on = (e.target as HTMLInputElement).checked;
  try {
    await invoke("settings_set_always_on_top", { on });
    emit("update:alwaysOnTop", on);
  } catch (err) {
    console.error("保存置顶开关失败", err);
    (e.target as HTMLInputElement).checked = !on;
  }
}

/** 贴边吸附开关（PL017）：invoke 落库，失败可见不改观感 */
async function toggleSnapToEdge(e: Event): Promise<void> {
  const on = (e.target as HTMLInputElement).checked;
  try {
    await invoke("settings_set_snap_to_edge", { on });
    emit("update:snapToEdge", on);
  } catch (err) {
    console.error("保存贴边吸附开关失败", err);
    (e.target as HTMLInputElement).checked = !on;
  }
}
</script>

<template>
  <!-- 右上角设置按钮：开板保色（.open），与归档按钮同款几何表现 -->
  <button
    class="settingsButton"
    :class="{ open: isOpen }"
    :aria-label="t('settings.tooltip')"
    @click="toggle"
  >
    <svg class="settings-btn" xmlns="http://www.w3.org/2000/svg" viewBox="0 -960 960 960">
      <path
        fill="#B5BAC1"
        d="m370-80-16-128q-13-5-24.5-12T307-235l-119 50L78-375l103-78q-1-7-1-13.5v-27q0-6.5 1-13.5L78-585l110-190 119 50q11-8 23-15t24-12l16-128h220l16 128q13 5 24.5 12t22.5 15l119-50 110 190-103 78q1 7 1 13.5v27q0 6.5-2 13.5l103 78-110 190-118-50q-11 8-23 15t-24 12L590-80H370Zm70-80h79l14-106q31-8 57.5-23.5T639-327l99 41 39-68-86-65q5-14 7-29.5t2-31.5q0-16-2-31.5t-7-29.5l86-65-39-68-99 42q-22-23-48.5-38.5T533-694l-13-106h-79l-14 106q-31 8-57.5 23.5T321-633l-99-41-39 68 86 64q-5 15-7 30t-2 32q0 16 2 31t7 30l-86 65 39 68 99-42q22 23 48.5 38.5T427-266l13 106Zm42-180q58 0 99-41t41-99q0-58-41-99t-99-41q-59 0-99.5 41T342-480q0 58 40.5 99t99.5 41Zm-2-140Z"
      ></path>
    </svg>
    <span class="tooltip">{{ t("settings.tooltip") }}</span>
  </button>

  <div ref="overlay" class="settings-overlay" :class="{ open: isOpen }" @mousedown="onOverlayDown">
    <div class="board-glass">
      <p class="board-title">{{ t("settings.title") }}</p>
      <!-- 设置行从置顶开始 -->
      <div class="setting-row inline">
        <div>
          <p class="setting-name">{{ t("settings.alwaysOnTop") }}</p>
          <p class="setting-desc">{{ t("settings.alwaysOnTopDesc") }}</p>
        </div>
        <div class="setting-control">
          <label class="switch">
            <input type="checkbox" :checked="alwaysOnTop" @change="toggleAlwaysOnTop" />
            <span class="slider"></span>
          </label>
        </div>
      </div>
      <div class="setting-row inline">
        <div>
          <p class="setting-name">{{ t("settings.snap") }}</p>
          <p class="setting-desc">{{ t("settings.snapDesc") }}</p>
        </div>
        <div class="setting-control">
          <label class="switch">
            <input type="checkbox" :checked="snapToEdge" @change="toggleSnapToEdge" />
            <span class="slider"></span>
          </label>
        </div>
      </div>
      <div class="setting-row inline">
        <div>
          <p class="setting-name">{{ t("settings.bubbleLimit") }}</p>
          <p class="setting-desc">{{ t("settings.bubbleLimitDesc") }}</p>
        </div>
        <div class="setting-control stepper">
          <button
            class="stepper-btn"
            :aria-label="t('settings.decrease')"
            :disabled="maxBubbles <= 1"
            @click="step(-1)"
          >
            −
          </button>
          <span class="stepper-value">{{ maxBubbles }}</span>
          <button
            class="stepper-btn"
            :aria-label="t('settings.increase')"
            :disabled="maxBubbles >= bubbleMaxLimit"
            @click="step(1)"
          >
            +
          </button>
        </div>
      </div>
      <div class="setting-row inline">
        <div>
          <p class="setting-name">{{ t("settings.hotkey") }}</p>
          <p class="setting-desc" :class="{ 'is-error': hotkeyFailed && !hotkeyRecording }">
            {{
              hotkeyRecording
                ? t("settings.hotkeyRecording")
                : hotkeyFailed
                  ? t("settings.hotkeyFail")
                  : t("settings.hotkeyDesc")
            }}
          </p>
        </div>
        <button
          class="hotkey-btn"
          :class="{ recording: hotkeyRecording }"
          @click="startHotkeyRecord"
        >
          {{
            hotkeyRecording
              ? t("settings.hotkeyRecordingLabel")
              : hotkeyText || t("settings.hotkeyNotSet")
          }}
        </button>
      </div>
      <div class="setting-row inline">
        <div>
          <p class="setting-name">{{ t("settings.language") }}</p>
          <p
            class="setting-desc"
            :class="{ 'is-error': !!languageError }"
            :title="languageError || t('settings.languageDesc')"
          >
            {{ languageError || t("settings.languageDesc") }}
          </p>
        </div>
        <div class="setting-control lang-seg" role="group" :aria-label="t('settings.language')">
          <button
            v-for="option in languageOptions"
            :key="option.value"
            type="button"
            class="lang-btn"
            :class="{ active: option.value === language }"
            :disabled="languageSaving"
            :aria-pressed="option.value === language"
            @click="pickLanguage(option.value)"
          >
            {{ option.label }}
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

<!-- 设置按钮/浮板/行样式均已全局挂载（main.ts：archive.css 共享几何 + settings.css） -->
