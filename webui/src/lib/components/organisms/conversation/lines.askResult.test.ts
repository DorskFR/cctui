import { describe, expect, it } from "vitest";
import type { AgentEvent } from "@bindings/AgentEvent";
import { allFilter } from "./filters";
import { mergeEventSources } from "./format";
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

  it("stay apart when questions are asked at once or again", () => {
    const call = (seq: number, id: string, text: string) => ({
      type: "tool_call",
      tool: "AskUserQuestion",
      input: { questions: [{ question: text, options: [{ label: "Red" }] }] },
      ts: seq,
      seq,
      tool_use_id: id,
    });
    const refusal = (seq: number, id: string) => ({
      type: "tool_result",
      output_summary: "User declined to answer questions",
      ts: seq,
      seq,
      tool_use_id: id,
    });
    const stored = [
      call(1, "a", question),
      call(2, "b", "Which font?"),
      refusal(3, "a"),
      refusal(4, "b"),
      call(5, "c", question),
      refusal(6, "c"),
    ] as unknown as AgentEvent[];
    const live = stored.map((e) => ({ ...e, ts: Number(e.ts) + 100 }));
    const lines = buildLines(mergeEventSources(stored, [], live), ctx(false));
    expect(lines.map((l) => l.toolUseId)).toEqual(["a", "b", "a", "b", "c", "c"]);
  });

  it("show equal results of two commands", () => {
    const call = (seq: number, id: string) => ({
      type: "tool_call",
      tool: "Bash",
      input: { command: "true" },
      ts: seq,
      seq,
      tool_use_id: id,
    });
    const result = (seq: number, id: string) => ({
      type: "tool_result",
      output_summary: "(no output)",
      ts: seq,
      seq,
      tool_use_id: id,
    });
    const events = [call(1, "a"), call(2, "b"), result(3, "a"), result(4, "b"), result(5, "b")];
    const lines = buildLines(mergeEventSources(events as unknown as AgentEvent[], [], []), ctx(true));
    expect(lines.map((l) => [l.role, l.toolUseId])).toEqual([
      ["tool", "a"],
      ["tool", "b"],
      ["result", "a"],
      ["result", "b"],
    ]);
  });

  it("leave other results to the filter", () => {
    const lines = buildLines(events("Bash", { command: "ls" }), ctx(false));
    expect(lines.map((l) => l.role)).toEqual(["tool"]);
  });
});
