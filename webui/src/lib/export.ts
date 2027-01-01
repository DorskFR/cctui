/**
 * Export a conversation as a single self-contained HTML document.
 *
 * Built entirely client-side from the merged event list the drawer already
 * holds — no server round-trip. The file embeds all CSS so the browser's
 * Print → "Save as PDF" yields a clean PDF: that IS the PDF path; we don't
 * ship a PDF generator.
 *
 * The export mirrors the live view (follow-up to the first cut):
 *  - THEME: the active theme's palette tokens (dark/light/sepia) are read
 *    from the document's computed styles at export time and baked into the
 *    file, so a sepia screen exports a sepia transcript.
 *  - FILTERS: the drawer's message-category checkboxes and the JSON / Diff
 *    prettification toggles gate the export the same way they gate the
 *    on-screen lines — what you see is what you save.
 */

import { formatTimestamp } from "@dorsk/tsumikit";
import type { AgentEvent } from "@bindings/AgentEvent";
import type { SessionListItem } from "@bindings/SessionListItem";
import type {
  MsgCategory,
  MsgFilter,
} from "#lib/components/organisms/conversation/types.ts";
import {
  breaksPollRun,
  looksPoll,
  newPollSeen,
  openPrompts,
  pollDuplicate,
  resultCategory,
  worthALine,
  type PollSeen,
} from "#lib/components/organisms/conversation/lines.ts";
import {
  formatToolInput,
  looksMeta,
  parseCctuiverseLinked,
  parseRoomJoined,
  splitInjected,
  type InjectedBlock,
} from "#lib/components/organisms/conversation/format.ts";
import {
  inboxBatchMarkdown,
  parseInboxBatch,
} from "#lib/components/organisms/conversation/inboxBatch.ts";
import {
  looksKeepaliveTick,
  timerWake,
} from "#lib/components/organisms/conversation/keepalive.ts";
import { m } from "#lib/paraglide/messages.js";
import { resultDisplayText } from "#lib/resultImages.ts";
import {
  renderMarkdown,
  highlightBlock,
  prettyJson,
  escapeHtml,
} from "#lib/markdown.ts";
import { USER_PREFIX } from "#lib/ws.svelte.ts";
import { parsePeerMessage } from "#lib/components/organisms/conversation/format.ts";

/** The subset of the drawer's ViewOpts the export honors. Typed from the
 * drawer's own categories so a new filter cannot silently skip the export. */
export interface ExportOpts {
  msgFilter: MsgFilter;
  prettyJson: boolean;
  prettyDiff: boolean;
  prettyTables: boolean;
}

const visible = (opts: ExportOpts, c: MsgCategory): boolean =>
  opts.msgFilter[c] !== false;

const pollRole = (
  content: string,
  system: boolean,
  seen: PollSeen,
  turnId?: string | null,
): "poll" | "system" | "user" => {
  if (looksPoll(content)) return "poll";
  if (system) return "system";
  return pollDuplicate(content, turnId, seen) ? "poll" : "user";
};

type Role =
  | "assistant"
  | "thinking"
  | "user"
  | "context"
  | "poll"
  | "peer"
  | "system"
  | "marker"
  | "tool"
  | "result"
  | "reset"
  | "compact"
  | "summary"
  | "ask";

/** One exported piece of the conversation, before either format prints it. */
interface Entry {
  role: Role;
  label?: string; // tool name / divider text
  text: string;
}

function toolInputHtml(tool: string, input: unknown, opts: ExportOpts): string {
  const { text, lang } = formatToolInput(tool, input, opts);
  return highlightBlock(text, lang);
}

// AskUserQuestion inputs render as a readable Q/options card, not raw JSON.
function formatAsk(input: unknown): string | null {
  const qs = (input as { questions?: unknown })?.questions;
  if (!Array.isArray(qs) || qs.length === 0) return null;
  const parts: string[] = [];
  for (const q of qs as {
    question?: string;
    options?: { label?: string; description?: string }[];
  }[]) {
    if (typeof q?.question !== "string") continue;
    const opts = (q.options ?? [])
      .map(
        (o) =>
          `<li><strong>${escapeHtml(String(o.label ?? ""))}</strong>${o.description ? ` — ${escapeHtml(o.description)}` : ""}</li>`,
      )
      .join("");
    parts.push(
      `<p class="ask-q">${escapeHtml(q.question)}</p><ul class="ask-opts">${opts}</ul>`,
    );
  }
  return parts.length ? parts.join("") : null;
}

function contextLabel(b: InjectedBlock): string {
  if (b.kind !== "previous-conversation") return "Session context";
  return b.attrs.session
    ? `Previous conversation · ${b.attrs.session}`
    : "Previous conversation";
}

/** A user turn cctui wrote, named as the drawer names it; null for a human's. */
function deliveredByCctui(
  content: string,
): { role: "marker" | "system"; text: string } | null {
  const linked = parseCctuiverseLinked(content);
  if (linked)
    return { role: "marker", text: m.cctuiverse_linked_marker({ peer: linked.peer }) };
  if (parseRoomJoined(content) !== null)
    return { role: "marker", text: m.rooms_joined_marker() };
  const inbox = parseInboxBatch(content);
  if (inbox) return { role: "system", text: inboxBatchMarkdown(inbox) };
  const wake = timerWake(content);
  if (wake !== null)
    return { role: "system", text: m.conversation_timer_wake({ prompt: wake }) };
  return looksKeepaliveTick(content)
    ? { role: "marker", text: m.conversation_keepalive_tick() }
    : null;
}

/** What the export shows of one event, filters applied. A tool call has no
 *  text: each format prints its input in its own way. */
function entriesOf(
  e: AgentEvent,
  opts: ExportOpts,
  seen: PollSeen,
  openPrompt: (e: AgentEvent) => string | undefined,
): Entry[] {
  if (breaksPollRun(e)) seen.last = null;
  const entry = (
    cat: MsgCategory,
    role: Role,
    text: string,
    label?: string,
  ): Entry[] => (visible(opts, cat) ? [{ role, text, label }] : []);
  switch (e.type) {
    case "text": {
      if (!e.content.trim()) return [];
      switch (e.kind) {
        case "thinking":
          return entry("thinking", "thinking", e.content);
        case "redacted_thinking":
          return entry("redacted", "thinking", e.content);
        // Turn annotations belong to a turn, not the transcript body.
        case "turn_annotation":
          return [];
        case "system_marker":
          return entry("marker", "marker", e.content);
        // A delivered prompt has a turn of its own further down.
        case "queue_op": {
          const words = openPrompt(e);
          return words ? entry("user", "user", words) : [];
        }
      }
      if (!e.content.startsWith(USER_PREFIX)) {
        const cat = e.kind === "attachment" ? "attachment" : "assistant";
        return entry(cat, "assistant", e.content);
      }
      const raw = e.content.slice(USER_PREFIX.length).trimStart();
      const { blocks, prose: content } = splitInjected(raw);
      const head = blocks.filter(worthALine).flatMap((b) =>
        entry("context", "context", b.body, contextLabel(b)),
      );
      if (!content.trim()) return head;
      const peer = parsePeerMessage(content);
      if (peer)
        return [
          ...head,
          ...entry("peer", "peer", peer.body, peer.from ?? undefined),
        ];
      const own = deliveredByCctui(content);
      if (own) return [...head, ...entry(own.role, own.role, own.text)];
      const meta = looksMeta(content) || (!blocks.length && e.meta);
      const role = pollRole(content, meta, seen, e.turn_id);
      return [...head, ...entry(role, role, content)];
    }
    case "reply": {
      if (!e.content.trim()) return [];
      const role = pollRole(e.content, false, seen, e.turn_id);
      return entry(role, role, e.content);
    }
    case "tool_call": {
      const isMcp = e.tool.startsWith("mcp__");
      const cat =
        e.kind === "server_tool_use" ? "server_tool" : isMcp ? "mcp" : "tool";
      return entry(cat, "tool", "", e.tool);
    }
    case "tool_result":
      return entry(
        resultCategory(e),
        "result",
        resultDisplayText(e.output_summary),
        e.tool,
      );
    case "context_reset":
      return entry("reset", "reset", "⟳ context reset · /clear or /compact");
    case "compact_summary":
      if (!e.content.trim()) return [];
      return entry("compact", "compact", e.content);
    case "turn_summary": {
      const detail = e.detail.trim() || (e.status_category ?? "").trim();
      if (!detail) return [];
      const label = e.needs_action ? "needs action" : undefined;
      return entry("summary", "summary", detail, label);
    }
    default:
      return []; // heartbeat, turn_end
  }
}

const ROLE_LABEL: Record<Role, string> = {
  assistant: "Assistant",
  thinking: "Thinking",
  user: "User",
  context: "Context",
  poll: "Poll",
  peer: "Peer",
  system: "System",
  marker: "Marker",
  tool: "Tool",
  result: "Result",
  summary: "Summary",
  ask: "Question",
  reset: "",
  compact: "Compacted context",
};

/** "Peer · kumo", or the bare role. A served result carries no tool name — it
 *  belongs to the call above — so it goes unlabelled. */
const heading = ({ role, label }: Entry): string =>
  label ? `${ROLE_LABEL[role]} · ${label}` : ROLE_LABEL[role];

function fmtTs(ts: number): string {
  return formatTimestamp(ts, "datetime");
}

interface Block extends Entry {
  ts: number;
  html: string; // inner HTML, already escaped/rendered
}

function entryHtml({ role, text }: Entry, opts: ExportOpts): string {
  switch (role) {
    case "result":
      return `<pre><code>${highlightBlock(text, "")}</code></pre>`;
    case "reset":
    case "summary":
      return escapeHtml(text);
    default:
      return renderMarkdown(text, {
        tables: opts.prettyTables,
        own: role === "user",
      });
  }
}

function toBlocks(
  e: AgentEvent,
  opts: ExportOpts,
  seen: PollSeen,
  openPrompt: (e: AgentEvent) => string | undefined,
): Block[] {
  const entries = entriesOf(e, opts, seen, openPrompt);
  if (e.type === "tool_call") {
    const ts = Number(e.ts);
    // A question is shown whatever the tool filter says.
    const ask = e.tool === "AskUserQuestion" ? formatAsk(e.input) : null;
    if (ask) return [{ role: "ask", ts, label: e.tool, text: "", html: ask }];
    const html = `<pre><code>${toolInputHtml(e.tool, e.input, opts)}</code></pre>`;
    return entries.map((b) => ({ ...b, ts, html }));
  }
  return entries.map((b) => ({
    ...b,
    ts: Number(e.ts),
    html: entryHtml(b, opts),
  }));
}

// ── Theme capture ────────────────────────────────────────────────────────────
// The app's themes (dark/light/sepia) live as `--c-*` / `--md-*` / `--syn-*`
// custom properties on <html> (variables.css, switched by [data-theme]). Read
// the ACTIVE theme's computed values at export time and bake them into the
// file's :root so the export matches what's on screen. `var()` references are
// substituted in computed values; a remaining `color-mix(...)` expression is
// still valid CSS in the standalone file. Fallbacks = the dark palette, for
// safety if a token is ever missing.
const TOKEN_FALLBACKS: Record<string, string> = {
  "--c-bg": "#0f1115",
  "--c-bg-elev": "#171a21",
  "--c-border": "#2c323d",
  "--c-text": "#e6e9ef",
  "--c-text-muted": "#9aa3b2",
  "--c-text-faint": "#6b7384",
  "--c-blue": "#5aa9ff",
  "--c-green": "#5ad6a0",
  "--c-amber": "#f0b454",
  "--c-red": "#f0716b",
  "--c-violet": "#b48ef0",
  "--role-user": "#5ad6a0",
  "--role-assistant": "#5aa9ff",
  "--role-system": "#b48ef0",
  "--role-peer": "#cc7fb0",
  "--role-poll": "#f09a5d",
  "--role-context": "#8a9bb3",
  "--role-tool": "#f0b454",
  "--role-mcp": "#4fd6cf",
  "--role-thinking": "#d69d76",
  "--role-summary": "#9aa3b2",
  "--font-sans":
    "ui-sans-serif,system-ui,-apple-system,'Segoe UI',Roboto,'Helvetica Neue',Arial,sans-serif",
  "--font-mono":
    "ui-monospace,'SF Mono','JetBrains Mono','Fira Code',Menlo,Consolas,monospace",
  "--md-text": "#9aa3b2",
  "--md-strong": "#e6e9ef",
  "--md-code": "#5aa9ff",
  "--md-code-bg": "rgba(90,169,255,.12)",
  "--md-heading": "#e6e9ef",
  "--syn-keyword": "#b48ef0",
  "--syn-string": "#5ad6a0",
  "--syn-number": "#f0b454",
  "--syn-comment": "#6b7384",
  "--syn-function": "#5aa9ff",
};

function themeVarsCss(): string {
  const cs =
    typeof document !== "undefined"
      ? getComputedStyle(document.documentElement)
      : null;
  return Object.entries(TOKEN_FALLBACKS)
    .map(
      ([name, fb]) =>
        `${name}:${(cs?.getPropertyValue(name) || "").trim() || fb}`,
    )
    .join(";");
}

// Layout/structure CSS. Colors come exclusively from the captured theme tokens
// above. Print keeps the same palette (the export matches the screen theme —
// a sepia screen prints sepia); it only adds page setup + break rules.
const CSS = `
*{box-sizing:border-box}
body{margin:0;background:var(--c-bg);color:var(--c-text);font:14px/1.5 var(--font-sans);print-color-adjust:exact;-webkit-print-color-adjust:exact}
.page{max-width:900px;margin:0 auto;padding:24px 20px 48px}
header{border-bottom:1px solid var(--c-border);padding-bottom:14px;margin-bottom:18px}
header h1{font-size:18px;margin:0 0 8px;word-break:break-word}
.meta{display:flex;flex-wrap:wrap;gap:6px 14px;color:var(--c-text-muted);font-size:12px}
.meta b{color:var(--c-text);font-weight:600}
.msg{margin:10px 0;border:1px solid var(--c-border);border-left-width:3px;padding:6px 12px;border-radius:4px;background:var(--c-bg-elev)}
.msg .who{display:flex;gap:8px;align-items:baseline;font-size:11px;color:var(--c-text-faint);margin-bottom:4px}
.msg .who .r{font-weight:700;text-transform:uppercase;letter-spacing:.04em}
.msg .body{color:var(--md-text);word-break:break-word;overflow-wrap:anywhere;white-space:normal}
.user{border-color:color-mix(in srgb,var(--role-user) 45%,transparent);border-left-color:var(--role-user);background:color-mix(in srgb,var(--role-user) 14%,var(--c-bg-elev))}.user .who .r{color:var(--role-user)}
.assistant{border-color:color-mix(in srgb,var(--role-assistant) 28%,var(--c-border));border-left-color:var(--role-assistant);background:color-mix(in srgb,var(--role-assistant) 7%,var(--c-bg-elev))}.assistant .who .r{color:var(--role-assistant)}
.peer{border-color:color-mix(in srgb,var(--role-peer) 40%,transparent);border-left-color:var(--role-peer);background:color-mix(in srgb,var(--role-peer) 12%,var(--c-bg-elev))}.peer .who .r{color:var(--role-peer)}
.context{border-color:color-mix(in srgb,var(--role-context) 35%,transparent);border-left-color:var(--role-context);background:color-mix(in srgb,var(--role-context) 8%,var(--c-bg-elev));font-size:12px}.context .who .r{color:var(--role-context)}
.poll{border-color:color-mix(in srgb,var(--role-poll) 40%,transparent);border-left-color:var(--role-poll);background:color-mix(in srgb,var(--role-poll) 12%,var(--c-bg-elev))}.poll .who .r{color:var(--role-poll)}
.system{border-color:color-mix(in srgb,var(--role-system) 24%,var(--c-border));border-left-color:var(--role-system);background:color-mix(in srgb,var(--role-system) 7%,var(--c-bg-elev));opacity:.9}.system .who .r{color:var(--role-system)}
.tool{border-color:color-mix(in srgb,var(--role-tool) 26%,var(--c-border));border-left-color:var(--role-tool);background:color-mix(in srgb,var(--role-tool) 6%,var(--c-bg-elev))}.tool .who .r{color:var(--role-tool)}
.result{border-color:color-mix(in srgb,var(--c-amber) 26%,var(--c-border));border-left-color:var(--c-amber);background:color-mix(in srgb,var(--c-amber) 6%,var(--c-bg-elev))}.result .who .r{color:var(--c-amber)}
.thinking{border-color:color-mix(in srgb,var(--role-thinking) 30%,var(--c-border));border-left-color:var(--role-thinking);background:color-mix(in srgb,var(--role-thinking) 8%,var(--c-bg-elev))}.thinking .who .r{color:var(--role-thinking)}
.summary{border-color:color-mix(in srgb,var(--role-summary) 22%,var(--c-border));border-left-color:var(--role-summary);background:none;font-size:12px}.summary .who .r{color:var(--role-summary)}
.marker{border-color:var(--c-border);border-left-color:var(--c-text-faint);background:none;font-size:12px}.marker .who .r{color:var(--c-text-faint)}
.ask{border-left-color:var(--c-red)}.ask .who .r{color:var(--c-red)}
.compact{border-left-color:var(--c-amber)}
.reset{border-left:none;background:none;text-align:center;color:var(--c-text-faint);font-size:12px;margin:18px 0}
pre{margin:4px 0;padding:8px 10px;background:color-mix(in srgb,var(--c-text) 5%,var(--c-bg));border:1px solid var(--c-border);border-radius:4px;overflow-x:auto;white-space:pre-wrap;word-break:break-word;font-size:12px;line-height:1.45}
code{font-family:var(--font-mono)}
.md-pre{margin:6px 0}
.md-code{color:var(--md-code);background:var(--md-code-bg);padding:0 4px;border-radius:3px}
.md-h{display:block;font-weight:700;color:var(--md-heading);margin-top:6px}
.md-quote{margin:0;border-left:2px solid var(--c-border);padding-left:8px;color:var(--c-text-faint)}
.md-list{margin:0;padding:0;list-style:none}
.md-li{position:relative;padding-left:1.4em}
ol>.md-li{padding-left:1.8em}
ol>.md-wide{padding-left:2.6em}
.md-gap{margin-top:.8em}
.md-mark{position:absolute;left:0;color:var(--c-text-muted)}
.md-hr{border:0;border-top:1px solid var(--c-border);margin:12px 0}
.md-table{display:block;max-width:100%;overflow-x:auto;border-collapse:collapse;margin:6px 0}
.md-table th,.md-table td{border:1px solid var(--c-border);padding:3px 8px;text-align:left;vertical-align:top}
.md-meta-tag{color:var(--c-text-faint);font-style:italic}
strong{color:var(--md-strong)}
a{color:var(--c-blue)}
.syn-keyword,.hljs-keyword,.hljs-built_in,.hljs-type,.hljs-literal,.hljs-symbol,.hljs-selector-tag{color:var(--syn-keyword)}
.syn-string,.hljs-string,.hljs-char,.hljs-regexp{color:var(--syn-string)}
.syn-number,.hljs-number,.hljs-attr,.hljs-attribute,.hljs-variable,.hljs-template-variable{color:var(--syn-number)}
.syn-comment,.hljs-comment,.hljs-quote{color:var(--syn-comment);font-style:italic}
.syn-function,.hljs-title,.hljs-section,.hljs-name,.hljs-meta,.hljs-property{color:var(--syn-function)}
.hljs-addition{color:var(--syn-string)}.hljs-deletion{color:var(--c-red)}
.ask-q{margin:2px 0;color:var(--c-text);font-weight:600}
.ask-opts{margin:4px 0 2px;padding-left:18px}
footer{margin-top:28px;color:var(--c-text-faint);font-size:11px;text-align:center}
@media print{
body{font-size:11px}
.msg{break-inside:avoid-page}
a{text-decoration:none}
@page{margin:14mm}}
`;

export function buildConversationHtml(
  session: SessionListItem,
  events: AgentEvent[],
  opts: ExportOpts,
): string {
  const seen = newPollSeen();
  const openPrompt = openPrompts(events);
  const blocks = events.flatMap((e) => toBlocks(e, opts, seen, openPrompt));
  const title = session.name || session.working_dir || session.id;
  const first = blocks[0]?.ts;
  const last = blocks[blocks.length - 1]?.ts;
  const meta: string[] = [
    `<span><b>session</b> ${escapeHtml(session.id)}</span>`,
    session.machine_name
      ? `<span><b>machine</b> ${escapeHtml(session.machine_name)}</span>`
      : "",
    session.model
      ? `<span><b>model</b> ${escapeHtml(session.model)}${session.effort ? ` · ${escapeHtml(session.effort)}` : ""}</span>`
      : "",
    session.working_dir
      ? `<span><b>cwd</b> ${escapeHtml(session.working_dir)}</span>`
      : "",
    first ? `<span><b>from</b> ${escapeHtml(fmtTs(first))}</span>` : "",
    last ? `<span><b>to</b> ${escapeHtml(fmtTs(last))}</span>` : "",
    `<span><b>events</b> ${blocks.length}</span>`,
  ].filter(Boolean);

  const body = blocks
    .map((b) => {
      if (b.role === "reset") return `<div class="reset">${b.html}</div>`;
      return `<div class="msg ${b.role}"><div class="who"><span class="r">${escapeHtml(heading(b))}</span><span>${escapeHtml(fmtTs(b.ts))}</span></div><div class="body">${b.html}</div></div>`;
    })
    .join("\n");

  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>${escapeHtml(title)} — cctui transcript</title>
<style>:root{${themeVarsCss()}}${CSS}</style>
</head>
<body>
<div class="page">
<header><h1>${escapeHtml(title)}</h1><div class="meta">${meta.join("")}</div></header>
${body}
<footer>Exported from cctui · ${escapeHtml(formatTimestamp(Date.now(), "datetime"))} · use your browser's Print → Save as PDF for a PDF copy</footer>
</div>
</body>
</html>
`;
}

// ── Copy-as-Markdown ────────────────────────────────────────
// Serialize the conversation to a plain-Markdown string for the clipboard, so a
// whole chat can be pasted into a PR/issue/notes. Honors the same view filters
// as the HTML export. Tool inputs / results go in fenced code blocks; the
// pretty-diff/json toggles shape the body the same way the screen does.

function fenced(body: string, lang = ""): string {
  // Avoid breaking out of the fence if the body itself contains ```.
  const safe = body.replace(/```/g, "` ` `");
  return `\`\`\`${lang}\n${safe}\n\`\`\``;
}

function toolInputMarkdown(input: unknown, opts: ExportOpts): string {
  const o = input as Record<string, unknown> | null;
  if (opts.prettyDiff && o && "old_string" in o && "new_string" in o) {
    const minus = String(o.old_string ?? "")
      .split("\n")
      .map((l) => `- ${l}`)
      .join("\n");
    const plus = String(o.new_string ?? "")
      .split("\n")
      .map((l) => `+ ${l}`)
      .join("\n");
    return fenced(`${o.file_path ?? ""}\n${minus}\n${plus}`.trim(), "diff");
  }
  if (o && typeof o.command === "string") {
    const desc =
      typeof o.description === "string" && o.description.trim()
        ? `# ${o.description.trim()}\n`
        : "";
    return fenced(`${desc}${o.command}`, "sh");
  }
  const json = prettyJson(input).replace(/\\n/g, "\n").replace(/\\t/g, "\t");
  return fenced(json, "json");
}

function toMarkdown(b: Entry, e: AgentEvent, opts: ExportOpts): string {
  if (e.type === "tool_call")
    return `**Tool · ${e.tool}**\n\n${toolInputMarkdown(e.input, opts)}`;
  switch (b.role) {
    case "marker":
      return `_${b.text}_`;
    case "result":
      return `**${heading(b)}**\n\n${fenced(b.text)}`;
    case "reset":
      return `---\n\n_${b.text}_\n\n---`;
    case "summary":
      return `_${b.label ? "Needs action" : "Summary"}: ${b.text}_`;
    case "context":
      return `**${b.label}:**\n\n${b.text}`;
    default:
      return `**${heading(b)}:**\n\n${b.text}`;
  }
}

export function conversationToMarkdown(
  session: SessionListItem,
  events: AgentEvent[],
  opts: ExportOpts,
): string {
  const title = session.name || session.working_dir || session.id;
  const head: string[] = [`# ${title}`, ""];
  const metaBits = [
    `session: \`${session.id}\``,
    session.machine_name ? `machine: ${session.machine_name}` : "",
    session.model
      ? `model: ${session.model}${session.effort ? ` · ${session.effort}` : ""}`
      : "",
    session.working_dir ? `cwd: \`${session.working_dir}\`` : "",
  ].filter(Boolean);
  if (metaBits.length) head.push(metaBits.join(" · "), "");
  const mdSeen = newPollSeen();
  const openPrompt = openPrompts(events);
  const body = events
    .flatMap((e) => entriesOf(e, opts, mdSeen, openPrompt).map((b) => toMarkdown(b, e, opts)))
    .join("\n\n");
  return `${head.join("\n")}${body}\n`;
}

/** Trigger a client-side download of the built HTML transcript. */
export function downloadConversationHtml(
  session: SessionListItem,
  events: AgentEvent[],
  opts: ExportOpts,
) {
  const html = buildConversationHtml(session, events, opts);
  const stamp = new Date().toISOString().slice(0, 10);
  const base =
    (session.name || session.id).replace(/[^\w.-]+/g, "_").slice(0, 60) ||
    "conversation";
  const blob = new Blob([html], { type: "text/html;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `cctui-${base}-${stamp}.html`;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}
