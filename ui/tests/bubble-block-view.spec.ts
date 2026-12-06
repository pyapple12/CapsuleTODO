import { flushPromises, mount, type VueWrapper } from "@vue/test-utils";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { BubbleItem, NoteBlock } from "../types";
import { PENDING_IMAGE_TEXT } from "../types";

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
  convertFileSrc: (path: string) => path,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: listenMock,
}));

import DetailOverlay from "../src/components/DetailOverlay.vue";

const BUBBLE: BubbleItem = {
  id: 8,
  text: "abc",
  kind: "Text",
  has_image: true,
};

const BUBBLE_BLOCKS: NoteBlock[] = [
  { id: 81, kind: "Text", text: "abc", image_path: null },
  { id: 82, kind: "Text", text: "def", image_path: null },
  { id: 83, kind: "Image", text: "", image_path: "C:/tmp/bubble.png" },
];

describe("气泡只读块视图（PL028.7）", () => {
  let wrapper: VueWrapper | undefined;

  beforeEach(async () => {
    const board = document.createElement("div");
    board.id = "board";
    document.body.append(board);
    invokeMock.mockReset();
    listenMock.mockReset();
    listenMock.mockResolvedValue(() => {});
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "blocks_list") return BUBBLE_BLOCKS;
      return undefined;
    });
  });

  afterEach(() => {
    wrapper?.unmount();
    wrapper = undefined;
    document.getElementById("board")?.remove();
    vi.restoreAllMocks();
  });

  async function openBubble(): Promise<void> {
    wrapper = mount(DetailOverlay, {
      attachTo: document.body,
      props: { todo: null, bubble: null, anchor: null },
    });
    await wrapper.setProps({ todo: null, bubble: BUBBLE, anchor: null });
    await flushPromises();
    await flushPromises();
  }

  it("装载气泡块并渲染只读文本 / 只读图块", async () => {
    await openBubble();
    const listCall = invokeMock.mock.calls.find(([cmd]) => cmd === "blocks_list");
    expect(listCall?.[1]).toEqual({ ownerKind: "bubble", ownerId: BUBBLE.id });

    const textareas = wrapper!.findAll<HTMLTextAreaElement>("textarea.note-block-text");
    expect(textareas.map((el) => el.element.value)).toEqual(["abc", "def"]);
    expect(textareas.every((el) => el.element.hasAttribute("readonly"))).toBe(true);
    expect(wrapper!.findAll(".note-block-readimage")).toHaveLength(1);
  });

  it("Ctrl+A / Ctrl+C 走 blocks_copy_selection（跨块含图）", async () => {
    await openBubble();
    window.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "a",
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    await flushPromises();
    window.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "c",
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    await flushPromises();

    const copyCall = invokeMock.mock.calls.find(([cmd]) => cmd === "blocks_copy_selection");
    expect(copyCall?.[1]).toEqual({
      ownerKind: "bubble",
      ownerId: BUBBLE.id,
      blocks: [
        { kind: "Text", text: "abc", block_id: 81 },
        { kind: "Text", text: "def", block_id: 82 },
        { kind: "Image", text: "", block_id: 83 },
      ],
    });
  });

  it("Enter / Backspace / Delete / Ctrl+X / 粘贴均不响应", async () => {
    await openBubble();
    const first = wrapper!.find<HTMLTextAreaElement>("textarea.note-block-text");
    first.element.focus();
    first.element.setSelectionRange(1, 2);

    for (const key of ["Enter", "Backspace", "Delete"]) {
      const event = new KeyboardEvent("keydown", {
        key,
        bubbles: true,
        cancelable: true,
      });
      first.element.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(false);
    }
    const cut = new KeyboardEvent("keydown", {
      key: "x",
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    });
    first.element.dispatchEvent(cut);
    expect(cut.defaultPrevented).toBe(false);

    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", {
      value: {
        types: ["text/plain"],
        getData: () => "zzz",
      },
    });
    first.element.dispatchEvent(paste);
    await flushPromises();

    expect(first.element.value).toBe("abc");
    expect(
      invokeMock.mock.calls.some(([cmd]) =>
        ["blocks_save", "blocks_paste_image", "blocks_paste_html"].includes(cmd),
      ),
    ).toBe(false);
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "blocks_copy_selection")).toBe(false);
  });

  it("后台图事件按 ownerKind / ownerId 过滤，命中后占位原位换图", async () => {
    const callbacks = new Map<string, (event: { payload: unknown }) => void>();
    listenMock.mockImplementation(
      async (event: string, cb: (event: { payload: unknown }) => void) => {
        callbacks.set(event, cb);
        return () => {};
      },
    );
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "blocks_list") {
        return [
          { id: 91, kind: "Text", text: PENDING_IMAGE_TEXT, image_path: null },
          { id: 92, kind: "Text", text: "尾", image_path: null },
        ];
      }
      return undefined;
    });
    await openBubble();
    expect(wrapper!.findAll<HTMLTextAreaElement>("textarea.note-block-text")).toHaveLength(2);

    // 他域事件（note）必须忽略
    callbacks.get("block-image-ready")?.({
      payload: {
        ownerKind: "note",
        ownerId: BUBBLE.id,
        block: { id: 91, kind: "Image", text: "", image_path: "C:/tmp/other.png" },
        url: "https://example.com/a.png",
      },
    });
    await flushPromises();
    expect(wrapper!.findAll(".note-block-readimage")).toHaveLength(0);

    // 本域事件（bubble + 同 id）→ 占位块换成图块
    callbacks.get("block-image-ready")?.({
      payload: {
        ownerKind: "bubble",
        ownerId: BUBBLE.id,
        block: { id: 91, kind: "Image", text: "", image_path: "C:/tmp/ready.png" },
        url: "https://example.com/a.png",
      },
    });
    await flushPromises();
    expect(wrapper!.findAll(".note-block-readimage")).toHaveLength(1);
    expect(wrapper!.findAll<HTMLTextAreaElement>("textarea.note-block-text")).toHaveLength(1);
  });

  it("图块双击开原图走 blocks_open_image（owner=bubble）", async () => {
    await openBubble();
    await wrapper!.find(".note-block-readimage img").trigger("dblclick");
    await flushPromises();

    const openCall = invokeMock.mock.calls.find(([cmd]) => cmd === "blocks_open_image");
    expect(openCall?.[1]).toEqual({ ownerKind: "bubble", ownerId: BUBBLE.id, blockId: 83 });
  });
});
