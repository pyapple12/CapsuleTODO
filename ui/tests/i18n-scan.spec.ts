import { describe, expect, it } from "vitest";

/**
 * 静态漏翻探针（PL029）：扫描主窗组件 / App，断言除注释、console、
 * `i18n-ignore` 区块与 i18n 字典外不再有硬编码中文。
 */
const files = import.meta.glob("../**/*.{vue,ts}", {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;

/** 去掉 HTML / 块注释（行注释在逐行处理时做）。 */
function stripComments(source: string): string {
  return source.replace(/<!--[\s\S]*?-->/g, "").replace(/\/\*[\s\S]*?\*\//g, "");
}

describe("i18n 静态漏翻探针（PL029）", () => {
  it("受检文件不含硬编码中文（注释 / console / i18n-ignore 除外）", () => {
    const targets = Object.entries(files).filter(([path]) => {
      if (path.includes("/tests/") || path.includes("/src/dev/")) {
        return false;
      }
      if (path.endsWith("/src/i18n.ts") || path.endsWith("/types.ts")) {
        return false;
      }
      return path.includes("/components/") || path.endsWith("/App.vue");
    });

    const offenders: string[] = [];
    for (const [path, source] of targets) {
      const kept: string[] = [];
      let ignore = false;
      for (const line of source.split("\n")) {
        if (line.includes("i18n-ignore-start")) {
          ignore = true;
          continue;
        }
        if (line.includes("i18n-ignore-end")) {
          ignore = false;
          continue;
        }
        if (ignore) {
          continue;
        }
        kept.push(line.replace(/\/\/.*$/, ""));
      }
      const text = stripComments(kept.join("\n"))
        .split("\n")
        .filter((line) => !line.includes("console."))
        .join("\n");
      if (/[\u4e00-\u9fa5]/.test(text)) {
        const bad = text
          .split("\n")
          .filter((line) => /[\u4e00-\u9fa5]/.test(line))
          .slice(0, 3);
        offenders.push(`${path}: ${bad.join(" | ")}`);
      }
    }

    expect(offenders, "以下文件仍有硬编码中文").toEqual([]);
  });
});
