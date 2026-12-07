import { flushPromises, mount, type VueWrapper } from "@vue/test-utils";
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
  getCurrentWindow: () => ({ label: "tray-preview" }),
}));

import TrayMenu from "../src/components/TrayMenu.vue";
import TrayPreview from "../src/components/TrayPreview.vue";
import { applyLocale } from "../src/i18n";

/** 收集 listen 回调，供测试手动触发 language-changed。 */
function captureListeners(): Map<string, (event: { payload: string }) => void> {
  const handlers = new Map<string, (event: { payload: string }) => void>();
  listenMock.mockImplementation(async (event: string, cb: (event: { payload: string }) => void) => {
    handlers.set(event, cb);
    return () => {};
  });
  return handlers;
}

describe("托盘两窗语言切换（PL029）", () => {
  let wrapper: VueWrapper | undefined;
  let handlers: Map<string, (event: { payload: string }) => void>;

  beforeEach(() => {
    applyLocale("zh-CN");
    invokeMock.mockReset();
    listenMock.mockReset();
    handlers = captureListeners();
  });

  afterEach(() => {
    wrapper?.unmount();
    wrapper = undefined;
    vi.restoreAllMocks();
    applyLocale("zh-CN");
  });

  it("菜单窗按语言切换文案并重设宽度（隐藏窗按兜底宽）", async () => {
    const widths: number[] = [];
    invokeMock.mockImplementation(async (cmd: string, args?: { width?: number }) => {
      if (cmd === "settings_get_language") return "en-US";
      if (cmd === "settings_get_snap_to_edge" || cmd === "settings_get_always_on_top") {
        return false;
      }
      if (cmd === "tray_menu_resize") {
        widths.push(Number(args?.width));
        return undefined;
      }
      return undefined;
    });

    wrapper = mount(TrayMenu);
    await flushPromises();

    expect(wrapper.text()).toContain("Show window");
    expect(widths).toContain(140);

    handlers.get("language-changed")?.({ payload: "zh-CN" });
    await flushPromises();

    expect(wrapper.text()).toContain("聚焦主窗");
    expect(widths).toContain(100);
  });

  it("预览窗按语言切换空态文案并重测高度", async () => {
    let resizeCalls = 0;
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "settings_get_language") return "en-US";
      if (cmd === "todo_list") return [];
      if (cmd === "tray_preview_resize") {
        resizeCalls += 1;
        return undefined;
      }
      return undefined;
    });

    wrapper = mount(TrayPreview);
    await flushPromises();

    expect(wrapper.find(".tp-empty").text()).toBe("No todos");

    handlers.get("language-changed")?.({ payload: "zh-CN" });
    await flushPromises();

    expect(wrapper.find(".tp-empty").text()).toBe("暂无待办");
    expect(resizeCalls).toBeGreaterThanOrEqual(2);
  });
});
