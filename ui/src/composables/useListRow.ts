// ===== 列表行通用小工具（FIX007.9 收敛 FIX005.24 遗漏面）：rowEl 定位 /
// pinLeaveHeight 退场钉高 + data-leaving 离场标记。TodoList/BubblesView/
// ArchiveOverlay 三列表组件共用（180ms 单双击消歧维持两组件本地实现——
// FIX007.9 裁量在案：迁移牵动 installDragHooks cancelPendingClick 签名收益低
// 风险高；曾建的共享件零引用已随 FIX008.6 删除）

/**
 * 按条目 id 定位行元素（罩死判定/视觉直改的取元素入口）
 * @param pageSelector 页级行选择器前缀（如 "#page-todos"/"#page-bubbles"）
 * @param id 条目 id
 * @returns 行元素；行不在 DOM（塌缩离场中）返回脱管 div（罩死判定视为不罩死，
 * 视觉直改 no-op——调用方语义天然安全）
 */
export function rowElById(pageSelector: string, id: number): HTMLElement {
  return (
    (document.querySelector(`${pageSelector} [data-row-id="${id}"]`) as HTMLElement | null) ??
    document.createElement("div")
  );
}

/**
 * 标记行进入离场（PATCH005）：拖拽引擎统一只认 `data-leaving="1"`，
 * 不再依赖 TransitionGroup 的类名。
 * @param el 离场行元素
 */
export function markLeaving(el: Element): void {
  (el as HTMLElement).dataset.leaving = "1";
}

/**
 * 清除离场标记并恢复 `pinLeaveHeight` 钉的内联样式（PATCH005）。
 * 取消离场时 Vue 只摘过渡类，不摘内联 `height` / `box-sizing`；不恢复会让行
 * 保持固定高 / 裁切。仅清本 helper 造成的两项，不碰其它内联样式。
 * @param el 离场取消的行元素
 */
export function clearLeaving(el: Element): void {
  const h = el as HTMLElement;
  h.removeAttribute("data-leaving");
  h.style.removeProperty("height");
  h.style.removeProperty("box-sizing");
}

/**
 * 退场钉高（design collapseRow 第一步 1:1）：height auto→0 不可过渡，leave 前
 * 钉实测高度作过渡起点，缺失即"行直接消失"。boxSizing 一并钉 border-box
 *（气泡行有 padding，不钉则塌缩终值偏大）。同时写 `data-leaving` 供拖拽引擎判据。
 * @param el TransitionGroup leave 钩子收到的行元素
 */
export function pinLeaveHeight(el: Element): void {
  const h = el as HTMLElement;
  markLeaving(h);
  h.style.boxSizing = "border-box";
  h.style.height = `${h.offsetHeight}px`;
}
