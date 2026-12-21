import { describe, expect, it } from "vitest";
import type { AgentEvent } from "@bindings/AgentEvent";
import { allFilter } from "./filters";
import { buildLines, type LineBuildCtx } from "./lines";

const ctx = (results: boolean): LineBuildCtx => ({
  visible: (c) =>
    c === "result" || c === "error" ? results : allFilter(true)[c],
  renderMarkdown: (s) => `<p>${s}</p>`,
  renderCode: (text) => `<code>${text}</code>`,
  prettyJson: true,
  prettyDiff: true,
});

const question = "Which colour should the banner use?";
const events = (tool: string, input: unknown): AgentEvent[] =>
  [
    { type: "tool_call", tool, input, ts: 1, tool_use_id: "t1" },
    {
      type: "tool_result",
      output_summary: `Your questions have been answered: "${question}"="Red". You can now continue with these answers in mind.`,
      ts: 2,
      tool_use_id: "t1",
    },
  ] as unknown as AgentEvent[];

describe("AskUserQuestion results", () => {
  it("keep their result line when results are filtered out", () => {
    const lines = buildLines(
      events("AskUserQuestion", {
        questions: [{ question, options: [{ label: "Red" }] }],
      }),
      ctx(false),
    );
    expect(lines.map((l) => l.role)).toEqual(["tool", "result"]);
    expect(lines[1].tool).toBe("AskUserQuestion");
  });

  it("leave other results to the filter", () => {
    const lines = buildLines(events("Bash", { command: "ls" }), ctx(false));
    expect(lines.map((l) => l.role)).toEqual(["tool"]);
  });
});
