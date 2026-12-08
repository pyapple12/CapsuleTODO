import { beforeEach, describe, expect, it } from "vitest";

import { applyLocale, applyLocaleTag, enUS, locale, parseLocale, t, zhCN } from "../src/i18n";

describe("i18n 字典与切换（PL029）", () => {
  beforeEach(() => applyLocale("zh-CN"));

  it("zh / en key 完全一致", () => {
    expect(Object.keys(enUS).sort()).toEqual(Object.keys(zhCN).sort());
  });

  it("主题设置文案已移除", () => {
    const removed = [
      "settings.followSystem",
      "settings.followDesc",
      "settings.daynight",
      "settings.daynightFollow",
      "settings.daynightManual",
    ];
    expect(Object.keys(enUS)).toEqual(expect.not.arrayContaining(removed));
    expect(Object.keys(zhCN)).toEqual(expect.not.arrayContaining(removed));
  });

  it("t() 按当前语言取值并可插值", () => {
    expect(t("app.tab.todos")).toBe("清单");
    expect(t("bubbles.clearConfirm", { count: 3 })).toBe("确认清空 3 条？");

    applyLocale("en-US");
    expect(t("app.tab.todos")).toBe("Todos");
    expect(t("bubbles.clearConfirm", { count: 3 })).toBe("Clear 3?");
  });

  it("applyLocale 同步 <html lang>", () => {
    applyLocale("en-US");
    expect(locale.value).toBe("en-US");
    expect(document.documentElement.lang).toBe("en-US");
  });

  it("parseLocale 只接受受支持 tag", () => {
    expect(parseLocale("zh-CN")).toBe("zh-CN");
    expect(parseLocale("en-US")).toBe("en-US");
    expect(parseLocale("fr-FR")).toBeNull();
    expect(parseLocale(null)).toBeNull();
  });

  it("applyLocaleTag 非法 payload 不改变语言", () => {
    applyLocale("zh-CN");
    applyLocaleTag("fr-FR");
    expect(locale.value).toBe("zh-CN");
    applyLocaleTag("en-US");
    expect(locale.value).toBe("en-US");
  });

  it("英文长文案不超过预算", () => {
    const budgets: Record<string, number> = {
      "settings.alwaysOnTop": 16,
      "settings.alwaysOnTopDesc": 30,
      "settings.snap": 14,
      "settings.snapDesc": 34,
      "settings.bubbleLimit": 18,
      "settings.bubbleLimitDesc": 32,
      "settings.hotkey": 18,
      "settings.hotkeyDesc": 32,
      "settings.language": 10,
      "settings.languageDesc": 18,
      "bubbles.capture": 10,
      "bubbles.clearAll": 10,
      "bubbles.duplicate": 20,
      "bubbles.empty": 30,
      "trayMenu.show": 14,
      "trayMenu.top": 14,
      "trayMenu.quit": 8,
    };
    const en = enUS as unknown as Record<string, string>;
    const over = Object.entries(budgets).filter(([key, max]) => (en[key] ?? "").length > max);
    expect(over, "英文长文案超出预算").toEqual([]);
  });
});
