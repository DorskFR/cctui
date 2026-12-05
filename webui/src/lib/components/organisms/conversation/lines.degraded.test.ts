import { describe, expect, it } from "vitest";
import type { AgentEvent } from "@bindings/AgentEvent";
import { allFilter } from "./filters";
import { buildLines, DEGRADED_NOTICE_PREFIX, type LineBuildCtx } from "./lines";

const ctx: LineBuildCtx = {
  visible: (c) => allFilter(true)[c],
  renderMarkdown: (s) => `<p>${s}</p>`,
  renderCode: (text) => `<code>${text}</code>`,
  prettyJson: true,
  prettyDiff: true,
};

const text = (
  content: string,
  ts: number,
  messageId: string | null = null,
  flags: { meta?: boolean; degraded?: boolean } = {},
): AgentEvent => ({
  type: "text",
  content,
  meta: flags.meta ?? false,
  kind: null,
  ts,
  message_id: messageId,
  usage: null,
  seq: null,
  ...(flags.degraded ? { degraded: true } : {}),
});

const notice = `${DEGRADED_NOTICE_PREFIX} 300 repeated lines elided`;
const elided = "Done.\n\n… 300 repeated lines elided";

describe("degraded assistant output", () => {
  it("marks the elided message from its degraded flag and folds the warning row into it", () => {
    const lines = buildLines(
      [
        text("▷ User: go", 1),
        text(elided, 2, "msg_1", { degraded: true }),
        text(notice, 3, "msg_1", { degraded: true, meta: true }),
      ],
      ctx,
    );
    expect(lines.map((l) => l.role)).toEqual(["user", "assistant"]);
    expect(lines[1].degraded).toBe(true);
    expect(lines.some((l) => l.text === notice)).toBe(false);
  });

  it("marks a flagged message even when its warning row never arrives", () => {
    const lines = buildLines([text(elided, 1, "msg_1", { degraded: true })], ctx);
    expect(lines[0].degraded).toBe(true);
  });

  it("leaves ordinary assistant prose unmarked", () => {
    const lines = buildLines(
      [text("Use `</function>` to close it.", 1, "msg_1")],
      ctx,
    );
    expect(lines[0].degraded).toBeUndefined();
  });
});

describe("degraded output stored before the flag", () => {
  it("folds the warning row, found by its prefix, into the message it describes", () => {
    const lines = buildLines(
      [text("▷ User: go", 1), text(elided, 2, "msg_1"), text(notice, 3, "msg_1")],
      ctx,
    );
    expect(lines.map((l) => l.role)).toEqual(["user", "assistant"]);
    expect(lines[1].degraded).toBe(true);
  });

  it("marks the message with the notice's id, not merely the latest one", () => {
    const lines = buildLines(
      [
        text("looping", 1, "msg_1"),
        text("a later reply", 2, "msg_2"),
        text(notice, 3, "msg_1"),
      ],
      ctx,
    );
    expect(lines.map((l) => [l.text, !!l.degraded])).toEqual([
      ["looping", true],
      ["a later reply", false],
    ]);
  });

  it("keeps an orphan warning visible when no assistant line owns it", () => {
    const lines = buildLines([text("▷ User: go", 1), text(notice, 2)], ctx);
    expect(lines.map((l) => l.text)).toContain(notice);
  });
});
