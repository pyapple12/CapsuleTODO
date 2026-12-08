import { readFileSync } from "node:fs";

import { mount } from "@vue/test-utils";
import { defineComponent, h } from "vue";
import { describe, expect, it, vi } from "vitest";

import { clearLeaving, markLeaving, pinLeaveHeight } from "../src/composables/useListRow";
import { isLeavingRow, useDragReorder } from "../src/composables/useDragReorder";

describe("PATCH005 data-leaving 与 --z-drag", () => {
  it("pinLeaveHeight 写标记，clearLeaving 清标记与内联样式", () => {
    const el = document.createElement("li");
    Object.defineProperty(el, "offsetHeight", { value: 42 });

    pinLeaveHeight(el);
    expect(el.dataset.leaving).toBe("1");
    expect(el.style.height).toBe("42px");
    expect(el.style.boxSizing).toBe("border-box");

    clearLeaving(el);
    expect(el.hasAttribute("data-leaving")).toBe(false);
    expect(el.style.height).toBe("");
    expect(el.style.boxSizing).toBe("");
  });

  it("markLeaving 可单独使用，clearLeaving 幂等", () => {
    const el = document.createElement("li");
    markLeaving(el);
    expect(el.dataset.leaving).toBe("1");
    clearLeaving(el);
    clearLeaving(el);
    expect(el.hasAttribute("data-leaving")).toBe(false);
  });

  it("isLeavingRow 只认 data-leaving，不再认旧离场类", () => {
    const el = document.createElement("li");
    el.classList.add("leaving", "todo-leave-active", "note-block-leaving");
    expect(isLeavingRow(el)).toBe(false);

    el.dataset.leaving = "1";
    expect(isLeavingRow(el)).toBe(true);
  });

  it("mousedown 后行才开始离场，长按到点仍不起拖", () => {
    vi.useFakeTimers();
    const Host = defineComponent({
      setup() {
        useDragReorder();
        return () =>
          h("div", { id: "board" }, [
            h("ul", { id: "todo-active", class: "board-read" }, [
              h("li", { class: "todo-item" }, [
                h("div", { class: "todo-row", "data-row-id": "1" }, [
                  h("span", { class: "neon-checkbox" }),
                ]),
              ]),
            ]),
          ]);
      },
    });
    const wrapper = mount(Host, { attachTo: document.body });
    const list = document.getElementById("todo-active") as HTMLElement;
    list.getBoundingClientRect = () =>
      ({ top: 0, bottom: 1000, left: 0, right: 100, height: 1000, width: 100 }) as DOMRect;
    const row = wrapper.find(".todo-row").element as HTMLElement;
    row.getBoundingClientRect = () =>
      ({ top: 100, bottom: 140, left: 0, right: 100, height: 40, width: 100 }) as DOMRect;
    const li = wrapper.find(".todo-item").element as HTMLElement;

    row.dispatchEvent(
      new MouseEvent("mousedown", { bubbles: true, button: 0, clientX: 10, clientY: 120 }),
    );
    // mousedown 已放行，行随后才开始离场（pinLeaveHeight 标在 li 上）
    li.dataset.leaving = "1";
    vi.advanceTimersByTime(300);

    expect(list.classList.contains("drag-live")).toBe(false);
    wrapper.unmount();
    document.body.innerHTML = "";
    vi.useRealTimers();
  });

  it("--z-drag 令牌与三处 var 使用在位", () => {
    const glass = readFileSync("ui/src/styles/glass.css", "utf8");
    expect(glass).toMatch(/--z-drag:\s*5/);

    for (const file of ["todos.css", "bubbles.css", "detail.css"]) {
      const css = readFileSync(`ui/src/styles/${file}`, "utf8");
      expect(css, file).toMatch(/z-index:\s*var\(--z-drag,\s*5\)/);
    }
  });
});
