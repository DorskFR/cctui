import { describe, expect, it } from "vitest";
import type { AgentEvent } from "@bindings/AgentEvent";
import type { SessionListItem } from "@bindings/SessionListItem";
import {
  allFilter,
  defaultFilter,
} from "#lib/components/organisms/conversation/filters.ts";
import type { MsgCategory } from "#lib/components/organisms/conversation/types.ts";
import spokenTurns from "#lib/components/organisms/conversation/spokenTurns.fixture.json";
import { parityFixture } from "#lib/parity/fixtures.ts";
import {
  buildConversationHtml,
  conversationToMarkdown,
  type ExportOpts,
} from "./export";

const opts = (
  overrides: Partial<Record<MsgCategory, boolean>> = {},
): ExportOpts => ({
  msgFilter: { ...allFilter(true), ...overrides },
  prettyJson: true,
  prettyDiff: true,
  prettyTables: true,
});

const only = (...cats: MsgCategory[]): ExportOpts => {
  const msgFilter = allFilter(false);
  for (const c of cats) msgFilter[c] = true;
  return { ...opts(), msgFilter };
};

const session = { id: "s1", name: "demo" } as SessionListItem;

const text = (
  content: string,
  ts: number,
  kind: string | null = null,
): AgentEvent => ({
  type: "text",
  content,
  meta: false,
  kind,
  ts,
  message_id: null,
  usage: null,
  seq: null,
});

const events: AgentEvent[] = [
  text("▷ User: launch-the-deploy", 1),
  text("▷ User: <system-reminder>stay-terse</system-reminder>", 2),
  text("weighing-the-options", 3, "thinking"),
  text("provider-withheld-this", 4, "redacted_thinking"),
  text("here-is-the-answer", 5),
  text("image-attachment-stub", 6, "attachment"),
  text("· permission mode: plan-only", 7, "system_marker"),
  {
    type: "tool_call",
    tool: "Bash",
    input: { command: "ls /tmp/tool-call-dir" },
    ts: 8,
    seq: null,
  },
  {
    type: "tool_call",
    tool: "mcp__pg__query",
    input: { sql: "select mcp_call" },
    ts: 9,
    seq: null,
  },
  {
    type: "tool_result",
    tool: "Bash",
    output_summary: "tool-result-payload",
    error: false,
    ts: 10,
    seq: null,
  },
  { type: "compact_summary", content: "compacted-history", ts: 11, seq: null },
  { type: "context_reset", ts: 12, seq: null },
  {
    type: "turn_summary",
    detail: "turn-wrapped-up",
    status_category: null,
    needs_action: false,
    ts: 13,
    seq: null,
  },
  {
    type: "tool_call",
    tool: "web_search",
    input: { query: "server-side-search" },
    kind: "server_tool_use",
    ts: 14,
    seq: null,
  },
  {
    type: "tool_result",
    tool: "web_search",
    output_summary: "server-search-hits",
    kind: "server_tool_result",
    error: false,
    ts: 15,
    seq: null,
  },
  {
    type: "tool_result",
    tool: "Bash",
    output_summary: "errored-tool-output",
    error: true,
    ts: 16,
    seq: null,
  },
];

const NEEDLES: [MsgCategory, string][] = [
  ["user", "launch-the-deploy"],
  ["system", "stay-terse"],
  ["thinking", "weighing-the-options"],
  ["redacted", "provider-withheld-this"],
  ["assistant", "here-is-the-answer"],
  ["attachment", "image-attachment-stub"],
  ["marker", "plan-only"],
  ["tool", "tool-call-dir"],
  ["mcp", "select mcp_call"],
  ["result", "tool-result-payload"],
  ["compact", "compacted-history"],
  ["reset", "context reset"],
  ["summary", "turn-wrapped-up"],
  ["server_tool", "server-side-search"],
  ["server_result", "server-search-hits"],
  ["error", "errored-tool-output"],
];

describe("conversationToMarkdown", () => {
  it("includes every category by default", () => {
    const md = conversationToMarkdown(session, events, opts());
    for (const [, needle] of NEEDLES) expect(md).toContain(needle);
  });

  it.each(NEEDLES)("omits %s content when it is switched off", (cat, needle) => {
    const md = conversationToMarkdown(session, events, opts({ [cat]: false }));
    expect(md).not.toContain(needle);
  });

  it.each(NEEDLES)(
    "keeps only %s content when it is the sole category",
    (cat, needle) => {
      const md = conversationToMarkdown(session, events, only(cat));
      expect(md).toContain(needle);
      for (const [other, otherNeedle] of NEEDLES) {
        if (other !== cat) expect(md).not.toContain(otherNeedle);
      }
    },
  );

  it("exports nothing but the header with every category off", () => {
    const md = conversationToMarkdown(session, events, opts(allFilter(false)));
    for (const [, needle] of NEEDLES) expect(md).not.toContain(needle);
    expect(md).toContain("# demo");
  });
});

describe("buildConversationHtml", () => {
  it("honours the same filter as the markdown path", () => {
    const html = buildConversationHtml(session, events, opts());
    for (const [, needle] of NEEDLES) expect(html).toContain(needle);

    const narrow = buildConversationHtml(session, events, only("assistant"));
    expect(narrow).toContain("here-is-the-answer");
    expect(narrow).not.toContain("weighing-the-options");
    expect(narrow).not.toContain("plan-only");
  });

  it("still exports a full transcript under the shipped defaults", () => {
    const html = buildConversationHtml(session, events, {
      ...opts(),
      msgFilter: defaultFilter(),
    });
    expect(html).toContain("here-is-the-answer");
    expect(html).toContain("tool-result-payload");
  });
});

// The Rust port in `crates/cctui-tui/src/app/export.rs` replays this same file,
// so a change to either implementation fails on both sides until they agree.
describe("exportMarkdown parity fixture", () => {
  interface Fixture {
    session: Record<string, string | null>;
    events: AgentEvent[];
    expected: string;
  }

  it("drops the label when the served result carries no tool name", () => {
    const fx = parityFixture<Fixture>("exportMarkdown");
    const md = conversationToMarkdown(
      fx.session as unknown as SessionListItem,
      fx.events,
      opts(),
    );
    expect(md).toContain("**Result**");
    expect(md).not.toContain("**Result · undefined**");
  });

  it("renders the golden transcript byte for byte", () => {
    const fx = parityFixture<Fixture>("exportMarkdown");
    const md = conversationToMarkdown(
      fx.session as unknown as SessionListItem,
      fx.events,
      opts(),
    );
    expect(md).toBe(fx.expected);
  });
});

describe("a prompt that waited in the queue", () => {
  const queued = (content: string, ts: number, operation = "queued") =>
    ({ ...text(content, ts, "queue_op"), operation, seq: ts }) as AgentEvent;
  const asked = /Tell me in four or five sentences why the sky is blue\./g;
  const spoken = spokenTurns as unknown as AgentEvent[];

  it("is copied once for each time it was spoken, without the mic's note", () => {
    const md = conversationToMarkdown(session, spoken, opts());
    expect(md.match(asked)).toHaveLength(5);
    expect(md).not.toContain("The user spoke this message aloud");
    expect(md).not.toContain("cctui-session-context");
    expect(md).toContain("session: ttfa target");
  });

  it("stands once in the saved page too", () => {
    const html = buildConversationHtml(session, spoken, opts());
    expect(html.match(asked)).toHaveLength(5);
    expect(html).not.toContain("The user spoke this message aloud");
  });

  it("is copied while it still waits", () => {
    const md = conversationToMarkdown(session, [queued("and the tests", 1)], opts());
    expect(md.match(/and the tests/g)).toHaveLength(1);
  });

  it("keeps the same words sent twice", () => {
    const md = conversationToMarkdown(
      session,
      [
        queued("go on", 1),
        queued("", 2, "dequeued"),
        { ...text("▷ User: go on", 3), seq: 3 } as AgentEvent,
        text("done", 4),
        queued("go on", 5),
        queued("", 6, "dequeued"),
        { ...text("▷ User: go on", 7), seq: 7 } as AgentEvent,
      ],
      opts(),
    );
    expect(md.match(/go on/g)).toHaveLength(2);
  });
});

describe("turns cctui wrote", () => {
  it("are never the user's", () => {
    const md = conversationToMarkdown(
      session,
      [
        text("▷ User: ship it", 1),
        text("▷ User: [cctui inbox: 1 event]\n1. (n8n, t) ticket moved", 2),
        text('▷ User: <cctuiverse-linked peer="bob" id="x">\nhi\n</cctuiverse-linked>', 3),
        text('▷ User: <cctui-room-joined name="lane">\nYou were added.\n</cctui-room-joined>', 4),
        text("▷ User: [cctui keep-alive timer 2026-12-25T09:00:00Z] check CI", 5),
      ],
      only("user", "system", "marker"),
    );
    expect(md.match(/User/g)).toHaveLength(1);
    expect(md).toContain("ticket moved");
    expect(md).toContain("Linked with bob");
    expect(md).toContain("check CI");
    expect(md).not.toContain("[cctui");
    expect(md).not.toContain("<cctui");
  });
});
