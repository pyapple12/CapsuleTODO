import { flushPromises, mount, type VueWrapper } from "@vue/test-utils";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { NoteBlock } from "../types";

const { invokeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

import WhiteboardView from "../src/components/WhiteboardView.vue";

describe("WhiteboardView 块编辑器接入（PL028.6）", () => {
  let wrapper: VueWrapper | undefined;
  let releaseFirstSave!: () => void;
  const saved: string[] = [];

  beforeEach(async () => {
    const board = document.createElement("div");
    board.id = "board";
    document.body.append(board);
    vi.useFakeTimers();
    invokeMock.mockReset();
    saved.length = 0;
    invokeMock.mockImplementation(
      async (cmd: string, args?: Record<string, unknown>): Promise<unknown> => {
        if (cmd === "blocks_list") return [];
        if (cmd === "blocks_save") {
          const input = (args?.blocks ?? []) as NoteBlock[];
          saved.push(input.map((block) => block.text).join("\n"));
          if (saved.length === 1) {
            await new Promise<void>((resolve) => {
              releaseFirstSave = resolve;
            });
          }
          return input.map((block, index) => ({ ...block, id: block.id || 100 + index }));
        }
        return undefined;
      },
    );
    wrapper = mount(WhiteboardView, { attachTo: document.body });
    await flushPromises();
  });

  afterEach(() => {
    wrapper?.unmount();
    wrapper = undefined;
    document.getElementById("board")?.remove();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("空态首开不建行，输入后才保存（owner=board/1）", async () => {
    // 装载后本地补一个空文本块，但不得落库（空态首开不建行）
    const textarea = wrapper!.find<HTMLTextAreaElement>("textarea.note-block-text");
    expect(textarea.exists()).toBe(true);
    expect(saved).toEqual([]);

    // 点进空白再失焦也不得凭空建行（空块占位不是待落库内容）
    textarea.element.focus();
    textarea.element.blur();
    await flushPromises();
    expect(saved).toEqual([]);
    await textarea.setValue("第一版");
    vi.advanceTimersByTime(300);
    await flushPromises();

    expect(saved).toEqual(["第一版"]);
    const saveCall = invokeMock.mock.calls.find(([cmd]) => cmd === "blocks_save");
    expect(saveCall?.[1]).toMatchObject({ ownerKind: "board", ownerId: 1 });
  });

  it("保存飞行中继续输入，成功后仍会再次保存新文本", async () => {
    const textarea = wrapper?.find<HTMLTextAreaElement>("textarea.note-block-text");
    expect(textarea).toBeDefined();
    await textarea!.setValue("第一版");
    const firstFlush = (wrapper!.vm as unknown as { flush: () => Promise<boolean> }).flush();
    await flushPromises();
    expect(saved).toEqual(["第一版"]);

    await textarea!.setValue("第二版");
    releaseFirstSave();
    await firstFlush;
    await flushPromises();

    vi.advanceTimersByTime(800);
    await flushPromises();
    expect(saved).toEqual(["第一版", "第二版"]);
    expect(wrapper?.find("p.error").exists()).toBe(false);
  });

  it("Ctrl+S 在块区内 = flush + 退出输入", async () => {
    const textarea = wrapper!.find<HTMLTextAreaElement>("textarea.note-block-text");
    textarea.element.focus();
    await textarea.setValue("白板手势");
    vi.advanceTimersByTime(300);
    await flushPromises();
    expect(saved).toEqual(["白板手势"]);

    const before = (wrapper!.vm as unknown as { flush: () => Promise<boolean> }).flush();
    const event = new KeyboardEvent("keydown", {
      key: "s",
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    });
    document.activeElement?.dispatchEvent(event);
    await before;
    await flushPromises();
    expect(event.defaultPrevented).toBe(true);
  });

  it("载入失败禁编辑并 10s 后重试", async () => {
    wrapper?.unmount();
    invokeMock.mockReset();
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "blocks_list") throw new Error("boom");
      return undefined;
    });
    wrapper = mount(WhiteboardView, { attachTo: document.body });
    await flushPromises();
    expect(wrapper.find("p.error").text()).toBe("白板加载失败");
    expect(wrapper.find(".block-editor").classes()).toContain("block-editor-disabled");

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "blocks_list") return [];
      return undefined;
    });
    vi.advanceTimersByTime(10_000);
    await flushPromises();
    expect(wrapper.find("p.error").exists()).toBe(false);
  });
});
