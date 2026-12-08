import { readFileSync } from "node:fs";

import { describe, expect, it } from "vitest";

const glassCss = readFileSync("ui/src/styles/glass.css", "utf8");

describe("固定暗色玻璃令牌（PL030）", () => {
  it("glass.css 无系统主题 / 属性主题分支", () => {
    expect(glassCss).not.toContain("prefers-color-scheme");
    expect(glassCss).not.toContain("data-theme");
  });

  it(":root 固定暗色令牌", () => {
    expect(glassCss).toContain("--glass-bg: rgba(0, 0, 0, 0.3)");
    expect(glassCss).toContain("--panel-bg: rgba(255, 255, 255, 0.14)");
    expect(glassCss).toContain("--panel-shadow: rgba(0, 0, 0, 0.566) 1.7px 1.7px 4px");
  });
});
