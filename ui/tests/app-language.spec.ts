import { flushPromises, mount, type VueWrapper } from "@vue/test-utils";
import { nextTick } from "vue";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: listenMock,
}));

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    label: "main",
    onCloseRequested: vi.fn().mockResolvedValue(() => {}),
    startDragging: vi.fn().mockResolvedValue(undefined),
    isFocused: vi.fn().mockResolvedValue(false),
  }),
}));

vi.mock("../src/composables/titleParticles", () => ({
  initTitleParticles: () => ({ refresh: vi.fn(), destroy: vi.fn() }),
}));

vi.mock("../src/components/TodoList.vue", () => ({ default: { template: "<div />" } }));
vi.mock("../src/components/BubblesView.vue", () => ({ default: { template: "<div />" } }));
vi.mock("../src/components/WhiteboardView.vue", () => ({ default: { template: "<div />" } }));
vi.mock("../src/components/ArchiveOverlay.vue", () => ({ default: { template: "<div />" } }));
vi.mock("../src/components/DetailOverlay.vue", () => ({ default: { template: "<div />" } }));
vi.mock("../src/components/AddBar.vue", () => ({ default: { template: "<div />" } }));
vi.mock("../src/components/TabsBar.vue", () => ({ default: { template: "<div />" } }));

// 设置板桩：只保留语言行两条通路（prop 回显 + 手动 emit），便于断言 App 的回弹语义。
vi.mock("../src/components/SettingsOverlay.vue", () => ({
  default: {
    props: ["language", "languageError"],
    emits: ["update:language"],
    template: `
      <div>
        <span class="stub-language">{{ language }}</span>
        <span class="stub-error">{{ languageError }}</span>
        <button class="pick-system" @click="$emit('update:language', 'system')" />
        <button class="pick-zh" @click="$emit('update:language', 'zh-CN')" />
        <button class="pick-en" @click="$emit('update:language', 'en-US')" />
      </div>
    `,
  },
}));

import App from "../App.vue";
import { applyLocale } from "../src/i18n";

describe("App 语言保存/应用两段语义（PL029）", () => {
  let wrapper: VueWrapper | undefined;

  beforeEach(() => {
    applyLocale("zh-CN");
    invokeMock.mockReset();
    listenMock.mockReset();
    listenMock.mockResolvedValue(() => {});
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "todo_list" || cmd === "todo_archive_list") return [];
      if (cmd === "bubble_list") return { items: [] };
      if (cmd === "blocks_list") return [];
      if (cmd === "settings_get_max_bubbles" || cmd === "settings_get_bubble_max_limit") {
        return 5;
      }
      if (cmd === "settings_get_bubble_hotkey") return "Ctrl+Alt+C";
      if (cmd === "settings_get_always_on_top" || cmd === "settings_get_snap_to_edge") {
        return false;
      }
      if (cmd === "settings_get_theme") return 0;
      if (cmd === "settings_get_language") return "system";
      if (cmd === "effective_language") return "zh-CN";
      return undefined;
    });
  });

  afterEach(() => {
    wrapper?.unmount();
    wrapper = undefined;
    vi.restoreAllMocks();
    applyLocale("zh-CN");
  });

  async function mountApp(): Promise<void> {
    wrapper = mount(App);
    await flushPromises();
    await nextTick();
  }

  it("保存失败回弹旧语言并显示短错误", async () => {
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "settings_get_language") return "en-US";
      if (cmd === "settings_set_language") throw new Error("save fail");
      if (cmd === "todo_list" || cmd === "todo_archive_list") return [];
      if (cmd === "bubble_list") return { items: [] };
      if (cmd === "blocks_list") return [];
      if (cmd === "settings_get_max_bubbles" || cmd === "settings_get_bubble_max_limit") {
        return 5;
      }
      if (cmd === "settings_get_bubble_hotkey") return "Ctrl+Alt+C";
      if (cmd === "settings_get_always_on_top" || cmd === "settings_get_snap_to_edge") {
        return false;
      }
      if (cmd === "settings_get_theme") return 0;
      return undefined;
    });
    await mountApp();
    expect(wrapper!.find(".stub-language").text()).toBe("en-US");

    await wrapper!.find(".pick-system").trigger("click");
    await flushPromises();

    expect(wrapper!.find(".stub-language").text()).toBe("en-US");
    expect(wrapper!.find(".stub-error").text()).not.toBe("");
    expect(document.documentElement.lang).toBe("en-US");
  });

  it("保存成功但应用失败不回滚已保存值", async () => {
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "settings_get_language") return "zh-CN";
      if (cmd === "settings_set_language") return undefined;
      if (cmd === "effective_language") throw new Error("apply fail");
      if (cmd === "todo_list" || cmd === "todo_archive_list") return [];
      if (cmd === "bubble_list") return { items: [] };
      if (cmd === "blocks_list") return [];
      if (cmd === "settings_get_max_bubbles" || cmd === "settings_get_bubble_max_limit") {
        return 5;
      }
      if (cmd === "settings_get_bubble_hotkey") return "Ctrl+Alt+C";
      if (cmd === "settings_get_always_on_top" || cmd === "settings_get_snap_to_edge") {
        return false;
      }
      if (cmd === "settings_get_theme") return 0;
      return undefined;
    });
    await mountApp();
    expect(wrapper!.find(".stub-language").text()).toBe("zh-CN");

    await wrapper!.find(".pick-system").trigger("click");
    await flushPromises();

    // 配置已保存 system → 语言行前进不回头；应用失败只出短错误，界面保持旧 locale
    expect(wrapper!.find(".stub-language").text()).toBe("system");
    expect(wrapper!.find(".stub-error").text()).not.toBe("");
    expect(document.documentElement.lang).toBe("zh-CN");
  });

  it("保存并应用成功切换界面语言", async () => {
    await mountApp();
    await wrapper!.find(".pick-en").trigger("click");
    await flushPromises();

    expect(wrapper!.find(".stub-language").text()).toBe("en-US");
    expect(wrapper!.find(".stub-error").text()).toBe("");
    expect(document.documentElement.lang).toBe("en-US");
  });
});
