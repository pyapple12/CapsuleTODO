import { flushPromises, mount, type VueWrapper } from "@vue/test-utils";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

import SettingsOverlay from "../src/components/SettingsOverlay.vue";

describe("SettingsOverlay 热键失败恢复（FIX015.26）", () => {
  let wrapper: VueWrapper | undefined;
  let resumeCalls = 0;

  beforeEach(async () => {
    resumeCalls = 0;
    invokeMock.mockReset();
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "settings_get_bubble_hotkey") return "Ctrl+Alt+C";
      if (cmd === "settings_get_bubble_max_limit") return 20;
      if (cmd === "settings_set_bubble_hotkey") throw new Error("mock save fail");
      if (cmd === "settings_resume_bubble_hotkey") {
        resumeCalls += 1;
        return undefined;
      }
      return undefined;
    });
    wrapper = mount(SettingsOverlay, {
      props: {
        maxBubbles: 5,
        alwaysOnTop: false,
        snapToEdge: false,
        language: "system",
      },
    });
    await flushPromises();
  });

  afterEach(() => {
    wrapper?.unmount();
    wrapper = undefined;
    vi.restoreAllMocks();
  });

  it("收起态透明根不再把 mousedown 翻回开板（FIX017.11）", async () => {
    const overlay = wrapper!.find(".settings-overlay");
    expect(overlay.classes()).not.toContain("open");
    await overlay.trigger("mousedown");
    await flushPromises();
    expect(wrapper!.find(".settings-overlay").classes()).not.toContain("open");
  });

  it("保存/parse 早退失败时调用幂等 resume", async () => {
    await wrapper!.find(".hotkey-btn").trigger("click");
    await flushPromises();

    document.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "b",
        ctrlKey: true,
        altKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    await flushPromises();

    expect(resumeCalls).toBe(1);
  });

  it("固定暗色：仅 5 行且无主题开关", () => {
    expect(wrapper!.findAll(".setting-row")).toHaveLength(5);
    expect(wrapper!.findAll(".theme-switch")).toHaveLength(0);
    expect(wrapper!.text()).not.toContain("跟随系统");
    expect(wrapper!.text()).not.toContain("日夜切换");
  });

  it("语言行三态点击上抛 update:language", async () => {
    const buttons = wrapper!.findAll(".lang-btn");
    expect(buttons).toHaveLength(3);
    await buttons[2]!.trigger("click");
    const emitted = wrapper!.emitted("update:language") as Array<[string]>;
    expect(emitted[0]![0]).toBe("en-US");
  });

  it("语言保存期间禁用三态，prop 变化后解锁", async () => {
    const buttons = wrapper!.findAll(".lang-btn");
    await buttons[2]!.trigger("click");
    expect(buttons[0]!.attributes("disabled")).toBeDefined();
    expect(buttons[1]!.attributes("disabled")).toBeDefined();
    expect(buttons[2]!.attributes("disabled")).toBeDefined();

    await wrapper!.setProps({ language: "en-US" });
    expect(buttons[0]!.attributes("disabled")).toBeUndefined();
  });

  it("语言保存失败（languageError 到达）解除保存锁", async () => {
    const buttons = wrapper!.findAll(".lang-btn");
    await buttons[2]!.trigger("click");
    expect(buttons[2]!.attributes("disabled")).toBeDefined();

    await wrapper!.setProps({ languageError: "Language switch failed" });
    expect(buttons[2]!.attributes("disabled")).toBeUndefined();
  });
});
