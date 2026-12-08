import { flushPromises, mount, type VueWrapper } from "@vue/test-utils";
import { nextTick } from "vue";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { boardOpen } from "../src/composables/useVeils";

const { invokeMock, listenMock, isFocusedMock, startDraggingMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
  isFocusedMock: vi.fn(),
  startDraggingMock: vi.fn(),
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
    isFocused: isFocusedMock,
    onCloseRequested: vi.fn().mockResolvedValue(() => {}),
    startDragging: startDraggingMock,
  }),
}));

vi.mock("../src/composables/titleParticles", () => ({
  initTitleParticles: () => ({ destroy: vi.fn() }),
}));

vi.mock("../src/components/TodoList.vue", () => ({
  default: {
    props: ["items"],
    emits: ["open-detail", "changed", "archived", "row-leave"],
    template:
      '<button class="open-detail" @click="$emit(\'open-detail\', items[0], { x: 50, y: 50 })" />',
  },
}));

vi.mock("../src/components/BubblesView.vue", () => ({
  default: {
    props: ["maxBubbles"],
    emits: ["open-bubble", "changed"],
    template:
      "<button class=\"open-bubble\" @click=\"$emit('open-bubble', { id: 1, kind: 'Text', text: '气泡全文', preview: '气泡全文' }, { x: 50, y: 50 })\" />",
  },
}));

vi.mock("../src/components/TabsBar.vue", () => ({
  default: {
    props: ["modelValue", "tabs"],
    emits: ["update:modelValue"],
    template:
      "<div><button class=\"tab-todos\" @click=\"$emit('update:modelValue', 'todos')\">Todos</button><button class=\"tab-bubbles\" @click=\"$emit('update:modelValue', 'bubbles')\">Bubbles</button></div>",
  },
}));

vi.mock("../src/components/WhiteboardView.vue", () => ({
  default: { template: "<div />" },
}));
vi.mock("../src/components/AddBar.vue", () => ({
  default: { template: "<div />" },
}));
vi.mock("../src/components/BlockEditor.vue", () => ({
  default: { template: "<div />", methods: { deactivate() {} } },
}));
vi.mock("../src/components/BubbleBlockView.vue", () => ({
  default: { template: "<div />", methods: { deactivate() {} } },
}));

vi.mock("../src/composables/useBoardRead", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/composables/useBoardRead")>();
  return {
    ...actual,
    boardReads: [],
    useBoardRead: () => ({
      sync: () => {},
      settle: () => {},
      setPinned: () => {},
      destroy: () => {},
    }),
  };
});

import App from "../App.vue";

/** 失焦后推进 15s，等 Vue watcher 与异步 close 链收口 */
async function advanceAutoclose(ms = 15_000): Promise<void> {
  await vi.advanceTimersByTimeAsync(ms);
  await flushPromises();
  await nextTick();
}

describe("PATCH006 失焦 15s 自动收全部浮板", () => {
  let wrapper: VueWrapper | undefined;
  let listeners: Map<string, (event: { payload: unknown }) => void>;

  const emitFocus = async (focused: boolean): Promise<void> => {
    listeners.get("window-focus")?.({ payload: focused });
    await flushPromises();
    await nextTick();
  };

  const todo = {
    id: 1,
    text: "测试条目",
    done: false,
    has_note: false,
    created_at: 1,
  };

  beforeEach(async () => {
    vi.useFakeTimers();
    listeners = new Map();
    boardOpen.value = false;

    invokeMock.mockReset();
    listenMock.mockReset();
    isFocusedMock.mockReset();
    isFocusedMock.mockResolvedValue(true);
    startDraggingMock.mockReset();
    startDraggingMock.mockResolvedValue(undefined);

    listenMock.mockImplementation(
      async (event: string, handler: (event: { payload: unknown }) => void) => {
        listeners.set(event, handler);
        return () => listeners.delete(event);
      },
    );

    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "todo_list") return [todo];
      if (cmd === "todo_archive_list") return [];
      if (cmd === "bubble_list") return { items: [] };
      if (cmd === "blocks_list") return [];
      if (cmd === "settings_get_max_bubbles" || cmd === "settings_get_bubble_max_limit") {
        return 5;
      }
      if (cmd === "settings_get_bubble_hotkey") return "Ctrl+Alt+C";
      if (cmd === "settings_get_always_on_top" || cmd === "settings_get_snap_to_edge") {
        return false;
      }
      if (cmd === "settings_get_language") return "zh-CN";
      if (cmd === "effective_language") return "zh-CN";
      return undefined;
    });

    wrapper = mount(App);
    await flushPromises();
    await nextTick();
  });

  afterEach(() => {
    wrapper?.unmount();
    wrapper = undefined;
    boardOpen.value = false;
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("基座：聚焦态已落定且无板时不启动", async () => {
    expect(wrapper!.find(".glass-card").classes()).toContain("focused");
    expect(boardOpen.value).toBe(false);
    await emitFocus(false);
    await advanceAutoclose(20_000);
    expect(boardOpen.value).toBe(false);
  });

  it("设置板失焦 15s 收", async () => {
    await wrapper!.find(".settingsButton").trigger("click");
    await flushPromises();
    expect(wrapper!.find(".settings-overlay").classes()).toContain("open");

    await emitFocus(false);
    await advanceAutoclose(14_999);
    expect(wrapper!.find(".settings-overlay").classes()).toContain("open");

    await advanceAutoclose(1);
    expect(wrapper!.find(".settings-overlay").classes()).not.toContain("open");
  });

  it("归档板失焦 15s 收", async () => {
    await wrapper!.find(".deleteButton").trigger("click");
    await flushPromises();
    expect(wrapper!.find(".archive-overlay").classes()).toContain("open");

    await emitFocus(false);
    await advanceAutoclose(14_999);
    expect(wrapper!.find(".archive-overlay").classes()).toContain("open");

    await advanceAutoclose(1);
    expect(wrapper!.find(".archive-overlay").classes()).not.toContain("open");
  });

  it("详情板失焦 15s 收", async () => {
    await wrapper!.find(".open-detail").trigger("click");
    await flushPromises();
    await nextTick();
    expect(wrapper!.find(".detail-overlay").classes()).toContain("open");

    await emitFocus(false);
    await advanceAutoclose();
    expect(wrapper!.find(".detail-overlay").classes()).not.toContain("open");
    expect(boardOpen.value).toBe(false);
  });

  it("气泡全文板失焦 15s 收", async () => {
    await wrapper!.find(".tab-bubbles").trigger("click");
    await flushPromises();
    await wrapper!.find(".open-bubble").trigger("click");
    await flushPromises();
    await nextTick();
    expect(wrapper!.find(".detail-overlay").classes()).toContain("open");

    await emitFocus(false);
    await advanceAutoclose();
    expect(wrapper!.find(".detail-overlay").classes()).not.toContain("open");
  });

  it("失焦 10s 后重新聚焦取消计时", async () => {
    await wrapper!.find(".settingsButton").trigger("click");
    await flushPromises();
    await emitFocus(false);
    await advanceAutoclose(10_000);
    await emitFocus(true);
    await advanceAutoclose(20_000);
    expect(wrapper!.find(".settings-overlay").classes()).toContain("open");
  });

  it("手动收板取消计时，不误收其它板", async () => {
    await wrapper!.find(".settingsButton").trigger("click");
    await flushPromises();
    await emitFocus(false);
    await advanceAutoclose(10_000);
    await wrapper!.find(".settingsButton").trigger("click");
    await flushPromises();
    await advanceAutoclose(20_000);
    expect(wrapper!.find(".settings-overlay").classes()).not.toContain("open");
    expect(wrapper!.find(".archive-overlay").classes()).not.toContain("open");
  });

  it("卸载清计时并复位 boardOpen", async () => {
    await wrapper!.find(".settingsButton").trigger("click");
    await flushPromises();
    await emitFocus(false);
    expect(boardOpen.value).toBe(true);

    wrapper!.unmount();
    wrapper = undefined;
    expect(boardOpen.value).toBe(false);
    await advanceAutoclose(20_000);
  });
});
