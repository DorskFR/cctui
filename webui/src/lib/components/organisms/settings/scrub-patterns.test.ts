import { describe, expect, it } from "vitest";
import { editScrubPatterns, parseScrubPatterns } from "./scrub-patterns";

describe("parseScrubPatterns", () => {
  it("keeps one entry per non-empty line", () => {
    const { patterns, issues } = parseScrubPatterns("ACME-[0-9]{6}\n\n  MYCORP_\\w+  \n");
    expect(issues).toEqual([]);
    expect(patterns).toEqual([
      { name: "custom", regex: "ACME-[0-9]{6}", enabled: true },
      { name: "custom", regex: "MYCORP_\\w+", enabled: true },
    ]);
  });

  it("drops duplicates, as the server does", () => {
    const { patterns } = parseScrubPatterns("a\\d+\na\\d+");
    expect(patterns).toHaveLength(1);
  });

  it("reports a glob-style line by number and keeps it out of the payload", () => {
    const { patterns, issues } = parseScrubPatterns("ACME-[0-9]{6}\n*_token\nMYCORP_\\w+");
    expect(patterns.map((p) => p.regex)).toEqual(["ACME-[0-9]{6}", "MYCORP_\\w+"]);
    expect(issues).toHaveLength(1);
    expect(issues[0].line).toBe(2);
    expect(issues[0].regex).toBe("*_token");
    expect(issues[0].message).not.toBe("");
  });

  it("keeps a line the server would refuse for its length out of the payload", () => {
    const fits = "é".repeat(400);
    const { patterns, issues } = parseScrubPatterns(`${fits}\n${fits}é\nb`);
    expect(patterns.map((p) => p.regex)).toEqual([fits, "b"]);
    expect(issues).toEqual([
      { line: 2, regex: `${fits}é`, message: "401 characters, at most 400 are allowed" },
    ]);
  });

  it("has nothing to save and nothing to complain about when empty", () => {
    expect(parseScrubPatterns("\n  \n")).toEqual({ patterns: [], issues: [] });
  });
});

describe("editScrubPatterns", () => {
  const list = (...lines: string[]) => parseScrubPatterns(lines.join("\n")).patterns;
  const names = (edit: { patterns: { regex: string }[] }) => edit.patterns.map((p) => p.regex).sort();

  it("keeps a pattern another device added while one was typed here", () => {
    const edit = editScrubPatterns(list("a", "b"), "a\nb\nhere", list("a", "b", "there"));
    expect(names(edit)).toEqual(["a", "b", "here", "there"]);
    expect(edit.text).toBeNull();
  });

  it("takes out what was taken out here", () => {
    const edit = editScrubPatterns(list("a", "b"), "a", list("a", "b", "there"));
    expect(names(edit)).toEqual(["a", "there"]);
  });

  it("goes on showing a line that can't be saved, with the pattern from elsewhere below it", () => {
    const edit = editScrubPatterns(list("a"), "a\n*_token", list("a", "there"));
    expect(names(edit)).toEqual(["a", "there"]);
    expect(edit.text).toBe("a\n*_token\nthere");
  });
});
