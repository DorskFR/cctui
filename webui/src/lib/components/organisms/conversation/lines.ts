import type { AgentEvent } from "@bindings/AgentEvent";
import { USER_PREFIX } from "#lib/ws.svelte.ts";
import { looksKeepaliveTick, timerWake } from "./keepalive";
import { inboxBatchMarkdown, parseInboxBatch } from "./inboxBatch";
import { m } from "#lib/paraglide/messages.js";
import {
  assignLineKeys,
  formatToolInput,
  looksMeta,
  parseAsk,
  IMAGE_TOKEN_RUN_RE,
  isSyntheticImageNotice,
  harnessCommandText,
  parseHarnessCommand,
  parsePeerMessage,
  parseRoomJoined,
  parseCctuiverseLinked,
  parsePlan,
  parseTaskNotification,
  parseToolBlock,
  splitInjected,
  type InjectedBlock,
  taskNotificationText,
  parseTodos,
  stampTurns,
  todoSignature,
  stripAttachmentDecorations,
} from "./format";
import type { Line, MsgCategory } from "./types";
import { parseResultImages } from "#lib/resultImages.ts";
import { VOICE_TOOL } from "./voiceNote";
import { redactUserSpans } from "#lib/redactTag.ts";

export interface LineBuildCtx {
  visible: (c: MsgCategory) => boolean;
  /** `sessionId`: whose pictures and files the text names, when not this session's. */
  renderMarkdown: (s: string, sessionId?: string) => string;
  /** The same for what the person wrote; without it `renderMarkdown` serves. */
  renderOwn?: (s: string) => string;
  renderCode: (text: string, lang: string) => string;
  prettyJson: boolean;
  prettyDiff: boolean;
  /** turn_id → deliver_at of delivered scheduled messages. */
  scheduledTurns?: ReadonlyMap<string, string>;
  /** Identifies the options `renderMarkdown`/`renderCode` close over; a change
   * drops every memoized render. */
  renderKey?: string;
}

export interface DeliveryState {
  pending: Set<number>;
  handed?: Set<number>;
  failed: Map<number, string>;
  retrying: Map<number, { attempt: number; max: number }>;
}

// `# Autonomous loop` is also in `META_TAGS` and the daemon's `META_MARKERS`.
const POLL_PREFIXES = ["# Autonomous loop"];
const POLL_SENTINELS = ["<<autonomous-loop>>", "<<autonomous-loop-dynamic>>"];

export function looksPoll(text: string): boolean {
  const t = text.trimStart();
  return (
    POLL_PREFIXES.some((mk) => t.startsWith(mk)) ||
    POLL_SENTINELS.some((mk) => t.includes(mk))
  );
}

export function normalizePollText(text: string): string {
  return text.trim().replace(/\s+/g, " ");
}

export interface PollSeen {
  /** Normalised text of the immediately preceding user turn. */
  last: string | null;
}

export function newPollSeen(): PollSeen {
  return { last: null };
}

// Only a *consecutive* repeat with no `turn_id` demotes: cctui stamps a
// `turn_id` on everything a human sends, a monitor re-injection never carries
// one, and anything looser demotes a human typing `continue` twice.
export function pollDuplicate(
  content: string,
  turnId: string | null | undefined,
  state: PollSeen,
): boolean {
  const norm = normalizePollText(content);
  if (!norm) return false;
  const dup = !turnId && state.last === norm;
  state.last = norm;
  return dup;
}

export function breaksPollRun(e: AgentEvent): boolean {
  switch (e.type) {
    case "text":
      if (e.kind === "turn_annotation" || e.kind === "system_marker")
        return false;
      if (e.kind === "queue_op") return false;
      return !e.content.startsWith(USER_PREFIX);
    case "tool_call":
    case "tool_result":
    case "context_reset":
    case "compact_summary":
      return true;
    default:
      return false;
  }
}

// The mic's own wrappers are not context worth a line.
export const worthALine = (b: InjectedBlock): boolean =>
  b.attrs.voice !== "spoken" && b.attrs.input !== "dictated";

// The blocks cctui injects ahead of the human's words become `context` lines;
// the prose after them is classified on its own.
function userTurn(
  content: string,
  ts: number,
  mayBeMeta: boolean,
  ctx: LineBuildCtx,
  poll?: PollSeen,
  turnId?: string | null,
  scheduledAt?: string | null,
): Line[] {
  const { blocks: all, prose } = splitInjected(content);
  const spoken = all.some((b) => b.attrs.voice === "spoken");
  const dictated = all.some((b) => b.attrs.input === "dictated");
  const blocks = all.filter(worthALine);
  const meta = mayBeMeta && looksMeta(prose);
  const body = prose.trim()
    ? userOrSystem(prose, ts, meta, ctx, poll, turnId, scheduledAt)
    : null;
  if (body?.role === "user") {
    if (spoken) body.voice = true;
    else if (dictated) body.dictated = true;
  }
  if (!blocks.length || !ctx.visible("context")) return body ? [body] : [];
  const eventBase = `${ts}|user|${stripAttachmentDecorations(prose).slice(0, 24)}`;
  const segments = blocks.map((b, index) =>
    contextLine(b, index, !!body, eventBase, ts, ctx),
  );
  return body ? [...segments, body] : segments;
}

function contextLine(
  b: InjectedBlock,
  index: number,
  owned: boolean,
  eventBase: string,
  ts: number,
  ctx: LineBuildCtx,
): Line {
  return {
    role: "context",
    ts,
    html: ctx.renderMarkdown(b.body, b.attrs.id || undefined),
    text: b.body,
    context: {
      kind: b.kind,
      index,
      owned,
      eventBase,
      session: b.attrs.session || undefined,
      sessionId: b.attrs.id || undefined,
    },
  };
}

// History stores user turns as a `text` event prefixed with USER_PREFIX; some
// "user" turns are really harness/system messages (detected structurally via
// `looksMeta`) and render in a distinct hue.
function userOrSystem(
  content: string,
  ts: number,
  meta: boolean,
  ctx: LineBuildCtx,
  poll?: PollSeen,
  turnId?: string | null,
  scheduledAt?: string | null,
): Line | null {
  const peer = parsePeerMessage(content);
  if (peer) {
    if (!ctx.visible("peer")) return null;
    return {
      role: "peer",
      ts,
      html: ctx.renderMarkdown(peer.body),
      text: peer.body,
      peerFrom: peer.from ?? undefined,
      peerRoom: peer.room,
      peerRemote: peer.remote || undefined,
    };
  }
  const linked = parseCctuiverseLinked(content);
  if (linked) {
    if (!ctx.visible("marker")) return null;
    const label = m.cctuiverse_linked_marker({ peer: linked.peer });
    return { role: "marker", ts, text: label, markerTexts: [label] };
  }
  const joined = parseRoomJoined(content);
  if (joined) {
    if (!ctx.visible("marker")) return null;
    const label = m.rooms_joined_marker();
    return { role: "marker", ts, text: label, markerTexts: [label] };
  }
  const inbox = parseInboxBatch(content);
  if (inbox) {
    if (!ctx.visible("system")) return null;
    const prose = inboxBatchMarkdown(inbox);
    return {
      role: "system",
      ts,
      html: ctx.renderMarkdown(prose),
      text: prose,
      inbox: inbox.count,
    };
  }
  const wake = timerWake(content);
  if (wake !== null) {
    if (!ctx.visible("system")) return null;
    const prose = m.conversation_timer_wake({ prompt: wake });
    return { role: "system", ts, html: ctx.renderMarkdown(prose), text: prose };
  }
  if (looksKeepaliveTick(content)) {
    if (!ctx.visible("marker")) return null;
    const label = m.conversation_keepalive_tick();
    return {
      role: "marker",
      ts,
      text: label,
      markerTexts: [label],
      keepalive: true,
    };
  }
  if (meta) {
    const note = parseTaskNotification(content);
    if (note) {
      if (!ctx.visible("system")) return null;
      return {
        role: "system",
        ts,
        notification: note,
        text: taskNotificationText(note),
      };
    }
    const cmd = parseHarnessCommand(content);
    if (cmd) {
      if (!ctx.visible("system")) return null;
      return {
        role: "system",
        ts,
        command: cmd,
        text: harnessCommandText(cmd),
      };
    }
  }
  let role: Line["role"] = meta ? "system" : "user";
  if (scheduledAt) {
    role = "user";
  } else if (looksPoll(content)) {
    role = "poll";
  } else if (role === "user" && poll && pollDuplicate(content, turnId, poll)) {
    role = "poll";
  }
  if (!ctx.visible(role)) return null;
  const render =
    role === "user" ? (ctx.renderOwn ?? ctx.renderMarkdown) : ctx.renderMarkdown;
  // Claude's synthetic `[Image: source: …]` turn carries no human content; it
  // exists only to echo what it ingested, and rendering it duplicates the turn.
  if (isSyntheticImageNotice(content)) return null;
  const uploads = parseUserUploadRefs(content);
  const prose = stripAttachmentDecorations(content);
  return {
    role,
    ts,
    html: prose ? render(prose) : "",
    text: prose,
    uploads:
      uploads.names.length || uploads.unnamedImages ? uploads : undefined,
    scheduledAt: scheduledAt ? Date.parse(scheduledAt) : undefined,
  };
}

export function scheduledAtOf(e: AgentEvent, ctx: LineBuildCtx): string | null {
  const meta = (e as { metadata?: { scheduled_at?: unknown } }).metadata;
  if (typeof meta?.scheduled_at === "string") return meta.scheduled_at;
  const turnId = "turn_id" in e ? e.turn_id : null;
  return (turnId && ctx.scheduledTurns?.get(turnId)) || null;
}

// A result names its call by id; without one only a matching tool name will do.
export function resultAnswers(
  call: { tool: string; toolUseId?: string | null },
  result: AgentEvent & { type: "tool_result" },
): boolean {
  if (result.tool_use_id && call.toolUseId)
    return result.tool_use_id === call.toolUseId;
  return call.tool === result.tool;
}

// Errors win so one toggle isolates every failed result, server or client.
export function resultCategory(
  e: AgentEvent & { type: "tool_result" },
): MsgCategory {
  return e.error
    ? "error"
    : e.kind === "server_tool_result"
      ? "server_result"
      : "result";
}

export function toLine(
  e: AgentEvent,
  ctx: LineBuildCtx,
  poll?: PollSeen,
): Line | null {
  return toLines(e, ctx, poll)[0] ?? null;
}

// One event, one or more lines. Only the last carries the event's `seq`, so
// pins, jumps and search hits land on the prose rather than on a context block.
export function toLines(
  e: AgentEvent,
  ctx: LineBuildCtx,
  poll?: PollSeen,
): Line[] {
  const built = buildLine(e, ctx, poll);
  const lines = Array.isArray(built) ? built : built ? [built] : [];
  const last = lines[lines.length - 1];
  if (last && typeof e.seq === "number") last.seq = e.seq;
  return lines;
}

function buildLine(
  e: AgentEvent,
  ctx: LineBuildCtx,
  poll?: PollSeen,
): Line | Line[] | null {
  switch (e.type) {
    case "text": {
      // Streaming emits an empty text event before the populated one — skip
      // empties so they don't render as blank assistant blocks.
      if (!e.content.trim()) return null;
      if (e.kind === "thinking" || e.kind === "redacted_thinking") {
        const redacted = e.kind === "redacted_thinking";
        if (!ctx.visible(redacted ? "redacted" : "thinking")) return null;
        return {
          role: "thinking",
          ts: Number(e.ts),
          html: ctx.renderMarkdown(e.content),
          text: e.content,
          redacted,
        };
      }
      // Markers carry no USER_PREFIX, so they must be claimed before the
      // assistant fallthrough or they read as assistant prose.
      if (e.kind === "system_marker") {
        if (!ctx.visible("marker")) return null;
        return {
          role: "marker",
          ts: Number(e.ts),
          text: e.content,
          markerTexts: [e.content],
        };
      }
      // Turn annotations are never lines of their own; `buildLines`
      // re-anchors them onto the turn they describe.
      if (e.kind === "turn_annotation") return null;
      if (e.content.startsWith(USER_PREFIX)) {
        const content = e.content.slice(USER_PREFIX.length).trimStart();
        // Classify structurally from content, not the stored `meta` bit —
        // cctui-injected human replies carry a spurious `isMeta:true` and
        // must stay `user` on reload.
        const scheduledAt = scheduledAtOf(e, ctx);
        return userTurn(
          content,
          Number(e.ts),
          !scheduledAt,
          ctx,
          poll,
          e.turn_id,
          scheduledAt,
        );
      }
      if (e.kind === "voice") {
        if (!ctx.visible("assistant")) return null;
        return {
          role: "assistant",
          ts: Number(e.ts),
          html: "",
          text: e.content,
          messageId: e.message_id ?? undefined,
          voiceNoteId: e.message_id ?? undefined,
        };
      }
      const toolBlock = e.kind ? null : parseToolBlock(e.content);
      if (toolBlock) {
        if (!ctx.visible("error")) return null;
        return { role: "marker", ts: Number(e.ts), text: e.content, toolBlock };
      }
      if (!ctx.visible(e.kind === "attachment" ? "attachment" : "assistant"))
        return null;
      return {
        role: "assistant",
        ts: Number(e.ts),
        html: ctx.renderMarkdown(e.content),
        text: e.content,
        messageId: e.message_id ?? undefined,
        usage: e.usage ?? undefined,
        degraded: e.degraded || undefined,
      };
    }
    case "reply":
      // `reply` is only ever our own optimistic echo of typed input.
      if (!e.content.trim()) return null;
      return userTurn(redactUserSpans(e.content), Number(e.ts), false, ctx, poll, e.turn_id);
    case "tool_call": {
      if (e.tool === "AskUserQuestion") {
        const ask = parseAsk(e.input);
        if (ask)
          return {
            role: "tool",
            ts: Number(e.ts),
            tool: e.tool,
            toolUseId: e.tool_use_id ?? undefined,
            ask,
          };
      }
      if (e.tool === "ExitPlanMode") {
        const plan = parsePlan(e.input);
        if (plan) return { role: "tool", ts: Number(e.ts), tool: e.tool, plan };
      }
      if (e.tool === "TodoWrite" || e.tool === "update_plan") {
        const todos = parseTodos(e.input);
        if (todos)
          return { role: "tool", ts: Number(e.ts), tool: e.tool, todos };
      }
      const isMcp = e.tool.startsWith("mcp__");
      const cat =
        e.kind === "server_tool_use" ? "server_tool" : isMcp ? "mcp" : "tool";
      if (!ctx.visible(cat)) return null;
      const { text, lang } = formatToolInput(e.tool, e.input, {
        prettyDiff: ctx.prettyDiff,
        prettyJson: ctx.prettyJson,
      });
      return {
        role: "tool",
        ts: Number(e.ts),
        tool: e.tool,
        toolUseId: e.tool_use_id ?? undefined,
        mcp: isMcp,
        text,
        lang,
        htmlCode: ctx.renderCode(text, lang),
      };
    }
    case "tool_result": {
      if (!ctx.visible(resultCategory(e))) return null;
      const parsed = parseResultImages(e.output_summary);
      const text = parsed?.text ?? e.output_summary;
      return {
        role: "result",
        ts: Number(e.ts),
        tool: e.tool,
        toolUseId: e.tool_use_id ?? undefined,
        text,
        htmlCode: ctx.renderCode(text, ""),
        ...(parsed?.images.length ? { images: parsed.images } : {}),
      };
    }
    case "context_reset":
      // /clear: the session id rotated under the same worker.
      if (!ctx.visible("reset")) return null;
      return {
        role: "reset",
        ts: Number(e.ts),
        text: m.conversation_context_reset(),
      };
    case "compact_summary":
      // /compact appends a summary in place (no session-id rotation), so it
      // arrives with its text.
      if (!ctx.visible("compact")) return null;
      if (!e.content.trim()) return null;
      return {
        role: "compact",
        ts: Number(e.ts),
        html: ctx.renderMarkdown(e.content),
        text: e.content,
      };
    default:
      return null; // heartbeat, turn_end, turn_summary
  }
}

// A turn summary belongs to the last assistant bubble of its turn. Scan back
// only to the turn boundary (a user/system prompt or a /clear), so a summary
// never lands on an assistant message from an earlier turn.
function attachSummary(
  out: Line[],
  e: AgentEvent & { type: "turn_summary" },
): Line | null {
  const detail = e.detail.trim() || (e.status_category ?? "").trim();
  if (!detail) return null;
  const summary = { detail, needsAction: e.needs_action, ts: Number(e.ts) };
  for (let i = out.length - 1; i >= 0; i--) {
    const ln = out[i];
    if (ln.role === "assistant" && !ln.summary) {
      ln.summary = summary;
      return null;
    }
    if (ln.role === "user" || ln.role === "system" || ln.role === "reset")
      break;
  }
  // No assistant bubble to hang it on (filtered out, or paged away): keep it as
  // a standalone footer rather than dropping it.
  return { role: "summary", ts: summary.ts, summary, text: detail };
}

// Annotations arrive as `<kind>[:<detail>]` in a `turn_annotation` text event.
export function parseAnnotation(content: string): {
  kind: string;
  detail: string;
} {
  const at = content.indexOf(":");
  return at === -1
    ? { kind: content, detail: "" }
    : { kind: content.slice(0, at), detail: content.slice(at + 1) };
}

// Scans back to the nearest line of `roles`, stopping at a turn boundary so an
// annotation never lands on an earlier turn.
function ownerLine(
  out: Line[],
  roles: Line["role"][],
  stopAt: Line["role"][],
): Line | null {
  for (let i = out.length - 1; i >= 0; i--) {
    const ln = out[i];
    if (roles.includes(ln.role)) return ln;
    if (stopAt.includes(ln.role)) break;
  }
  return null;
}

/** Identifies the warning row on events stored without the `degraded` flag. */
export const DEGRADED_NOTICE_PREFIX = "· degenerate model output:";

function isDegradedNotice(e: AgentEvent): e is AgentEvent & { type: "text" } {
  if (e.type !== "text" || e.kind) return false;
  if (e.degraded) return e.meta;
  return e.content.startsWith(DEGRADED_NOTICE_PREFIX);
}

function markDegraded(out: Line[], messageId?: string | null): boolean {
  let owner: Line | null = null;
  for (let i = out.length - 1; messageId && i >= 0 && !owner; i--) {
    const ln = out[i];
    if (ln.role === "assistant" && ln.messageId === messageId) owner = ln;
  }
  owner ??= ownerLine(out, ["assistant"], ["user", "poll", "peer", "reset"]);
  if (!owner) return false;
  owner.degraded = true;
  return true;
}

function attachAnnotation(out: Line[], content: string): void {
  const { kind, detail } = parseAnnotation(content);
  switch (kind) {
    case "turn_duration": {
      const ms = Number(detail);
      const owner = ownerLine(
        out,
        ["assistant"],
        ["user", "poll", "peer", "reset"],
      );
      if (owner && Number.isFinite(ms) && ms > 0) owner.durationMs = ms;
      return;
    }
    case "stop_hook_summary": {
      const owner = ownerLine(
        out,
        ["assistant"],
        ["user", "poll", "peer", "reset"],
      );
      if (owner && detail) owner.stopHook = detail;
      return;
    }
    case "file_history": {
      const owner = ownerLine(out, ["tool"], ["user", "poll", "peer", "reset"]);
      if (owner && detail) {
        owner.fileHistory ??= [];
        owner.fileHistory.push(detail);
      }
      return;
    }
  }
}

// What the composer wrote for a message that carried uploads: `[name]` tokens
// in the prose plus an "Attached file(s)" block listing the daemon's staged
// paths (`/tmp/cctui-uploads/<session>/<name>`). The session id is taken from
// those paths so the line can resolve its blobs without the drawer threading
// it through. Mirrors the composer's naming in `#lib/attachments.ts`.
export const PASTE_NAME_RE = /^paste-\d+\.txt$/;
const STAGED_PATH_RE = /^- \/tmp\/cctui-uploads\/([^/\s]+)\/(\S.*?)\s*$/;
const BRACKET_TOKEN_RE = /\[([^[\]\n]+\.[A-Za-z0-9]{1,8})\]/g;
const IMAGE_NUMBER_RE = /\[Image #\d+\]/g;

export interface UserUploadRefs {
  sessionId: string | null;
  names: string[];
  /** Images Claude's copy of the turn counts with `[Image #N]` but names nowhere. */
  unnamedImages?: number;
}

export function isPasteName(name: string): boolean {
  return PASTE_NAME_RE.test(name);
}

export function parseUserUploadRefs(text: string | undefined): UserUploadRefs {
  const names: string[] = [];
  let sessionId: string | null = null;
  if (!text) return { sessionId, names };
  const seen = new Set<string>();
  const push = (n: string) => {
    if (!seen.has(n)) {
      seen.add(n);
      names.push(n);
    }
  };
  for (const line of text.split("\n")) {
    const st = STAGED_PATH_RE.exec(line);
    if (st) {
      sessionId ??= st[1];
      push(st[2]);
    }
  }
  // The staged block is authoritative: staging renames a colliding name, and a
  // `[paste-1.txt]` token the composer left on the old one resolves by name to
  // another message's upload.
  if (names.length) return { sessionId, names };
  for (const m of text.matchAll(BRACKET_TOKEN_RE)) {
    if (isPasteName(m[1])) push(m[1]);
  }
  // Claude's own copy of the turn carries no staged paths, only a leading run
  // of `[Image #N][name]` tokens. Names are taken from that run alone: a
  // `[name.ext]` later in the prose is the human's own text, not an upload.
  const run = IMAGE_TOKEN_RUN_RE.exec(text);
  if (run) {
    for (const m of run[0].matchAll(BRACKET_TOKEN_RE)) push(m[1]);
    const unnamedImages = names.length
      ? 0
      : (run[0].match(IMAGE_NUMBER_RE)?.length ?? 0);
    if (unnamedImages) return { sessionId, names, unnamedImages };
  }
  return { sessionId, names };
}

// Claude's `queue-operation` records carry no queue id, so a queued prompt is
// correlated with its delivered turn by text. `excerpt` keeps only the first
// line (120 chars on rows written before `queue_text`), hence first-line prefix
// matching on normalised text rather than equality.
// The prose is keyed, not the decorations: a user line has already had its
// `[name]` token run stripped while the enqueue row still carries it.
export function queueKey(text: string | undefined): string {
  const first = stripAttachmentDecorations(text ?? "").split("\n")[0] ?? "";
  return normalizePollText(first).replace(/…$/, "");
}

// Claude Code can deliver several queued prompts as ONE user turn, stacked line
// by line: every line of a delivered turn is a candidate match.
function deliveredKeys(text: string | undefined): string[] {
  return stripAttachmentDecorations(text ?? "")
    .split("\n")
    .map((l) => normalizePollText(l).replace(/…$/, ""))
    .filter((l) => l.length > 0);
}

interface QueueClose {
  key: string;
  absorbed: boolean;
}

// A real user line absorbs the placeholder it matches: the real event's `seq`
// wins, because pins, forks and jump-to-seq address user messages by `seq` and
// the enqueue row's id must never leak into them.
function reconcileQueued(
  out: Line[],
  placeholders: Line[],
  closes: QueueClose[],
): Line[] {
  if (!placeholders.length) return out;
  const open = [...placeholders];
  const absorbed = new Set<Line>();
  for (const ln of out) {
    if (ln.queued || ln.role !== "user") continue;
    for (const delivered of deliveredKeys(ln.text)) {
      const at = open.findIndex((p) => {
        const key = queueKey(p.text);
        return key.length > 0 && delivered.startsWith(key);
      });
      if (at === -1) continue;
      const [ph] = open.splice(at, 1);
      ln.queuedAt = Math.min(ln.queuedAt ?? ph.ts, ph.ts);
      absorbed.add(ph);
    }
  }
  // A `dequeue` record never carries its content, so a bodiless close is only
  // consumed once no texted close claims the placeholder.
  const texted = closes.filter((c) => c.key);
  const bodiless = closes.filter((c) => !c.key);
  for (const ph of open) {
    const key = queueKey(ph.text);
    const at = texted.findIndex(
      (c) => key && (c.key.startsWith(key) || key.startsWith(c.key)),
    );
    const close = at !== -1 ? texted.splice(at, 1)[0] : bodiless.shift();
    if (!close) continue;
    if (close.absorbed) ph.queuedAt = ph.ts;
    else ph.cancelled = true;
  }
  return out.filter((l) => !absorbed.has(l));
}

// Reset/compact markers are keyed by ts so two back-to-back ones aren't
// collapsed by the consecutive-duplicate guard. Two calls or results may read
// alike, "(no output)" say: each counts by its call.
function dedupKey(ln: Line, turnId: string): string {
  if (ln.role === "reset" || ln.role === "compact") return `${ln.role}|${ln.ts}`;
  if (ln.tool === "AskUserQuestion")
    return `${ln.role}|${ln.toolUseId ?? ""}|${JSON.stringify(ln.ask ?? ln.text)}`;
  return `${ln.role}|${ln.toolUseId ?? ""}|${ln.tool ?? ""}|${(ln.uploads?.names ?? []).join(",")}|${ln.text ?? ln.html ?? ""}|${
    ln.todos ? todoSignature(ln.todos) : ""
  }|${turnId}`;
}

// Agent prose the user receives, judged on the event so a filtered-out reply
// still counts.
function isReplyText(e: AgentEvent): boolean {
  if (e.type !== "text" || !e.content.trim()) return false;
  if (e.content.startsWith(USER_PREFIX)) return false;
  if (!e.kind) return !parseToolBlock(e.content);
  return e.kind === "voice" || e.kind === "attachment";
}

function endsTurn(e: AgentEvent): boolean {
  if (e.type === "turn_end" || e.type === "turn_summary") return true;
  return (
    e.type === "text" &&
    e.kind === "turn_annotation" &&
    parseAnnotation(e.content).kind === "turn_duration"
  );
}

function markDelivery(ln: Line, delivery: DeliveryState | undefined): void {
  if ((ln.role !== "user" && ln.role !== "poll") || !delivery) return;
  if (delivery.pending.has(ln.ts)) ln.pending = true;
  if (delivery.handed?.has(ln.ts)) ln.handed = true;
  const retry = delivery.retrying.get(ln.ts);
  if (retry !== undefined) ln.retrying = retry;
  const reason = delivery.failed.get(ln.ts);
  if (reason !== undefined) ln.failed = reason;
}

const eventId = (e: { seq?: unknown; ts: unknown }): string =>
  `${e.seq ?? ""}|${e.ts}`;

/** The queued prompts no delivered turn stands for, by event, with the words
 *  the thread shows for them. */
export function openPrompts(
  events: AgentEvent[],
): (e: AgentEvent) => string | undefined {
  const open = new Map<string, string>();
  const plain: LineBuildCtx = {
    visible: () => true,
    renderMarkdown: () => "",
    renderCode: () => "",
    prettyJson: false,
    prettyDiff: false,
  };
  for (const l of buildLines(events, plain))
    if (l.queued) open.set(eventId(l), l.text ?? "");
  return (e) => ("ts" in e ? open.get(eventId(e)) : undefined);
}

export function buildLines(
  events: AgentEvent[],
  ctx: LineBuildCtx,
  delivery?: DeliveryState,
): Line[] {
  const out: Line[] = [];
  const poll = newPollSeen();
  const placeholders: Line[] = [];
  const closes: QueueClose[] = [];
  let prevKey = "";
  let hiddenTick = false;
  const callTools = new Map<string, string>();
  let prevCallTool: string | null = null;
  // A turn that ended on thinking sent the user nothing: its narration must
  // not read as the reply.
  let turnThinking: Line | null = null;
  let turnReplied = false;
  const closeTurn = () => {
    if (turnThinking && !turnReplied) turnThinking.noReply = true;
    turnThinking = null;
    turnReplied = false;
  };
  for (const e of events) {
    if (isReplyText(e)) turnReplied = true;
    if (endsTurn(e)) closeTurn();
    if (breaksPollRun(e)) poll.last = null;
    const posCallTool = prevCallTool;
    prevCallTool = e.type === "tool_call" ? e.tool : null;
    if (e.type === "tool_call" && e.tool_use_id)
      callTools.set(e.tool_use_id, e.tool);
    if (
      e.type === "text" &&
      e.content.startsWith(USER_PREFIX) &&
      looksKeepaliveTick(e.content.slice(USER_PREFIX.length)) &&
      !ctx.visible("marker")
    ) {
      hiddenTick = true;
      continue;
    }
    if (e.type === "text" && e.kind === "queue_op") {
      const raw = e.content.trim();
      const body = splitInjected(raw).prose.trim();
      const op = e.operation ?? "queued";
      if (op !== "queued") {
        // Only the human withdrawing a prompt strikes it out; `dequeued`
        // is Claude taking it off the queue to run it.
        closes.push({
          key: queueKey(body),
          absorbed: op !== "removed" && op !== "cleared",
        });
        continue;
      }
      // A harness- or cctui-injected prompt is not a human one: the delivered
      // turn renders it, and no `user` line can ever absorb the placeholder.
      if (
        looksMeta(raw) ||
        parsePeerMessage(raw) ||
        parseRoomJoined(raw) !== null ||
        parseCctuiverseLinked(raw) !== null
      )
        continue;
      if (!body || !ctx.visible("user")) continue;
      const ln: Line = {
        role: "user",
        ts: Number(e.ts),
        text: body,
        html: (ctx.renderOwn ?? ctx.renderMarkdown)(body),
        queued: true,
      };
      if (typeof e.seq === "number") ln.seq = e.seq;
      placeholders.push(ln);
      out.push(ln);
      // A placeholder must stay invisible to the consecutive-duplicate guard:
      // it keeps the FIRST line, which would hand the real user bubble the
      // enqueue row's `seq`.
      prevKey = "";
      continue;
    }
    if (e.type === "text" && e.kind === "turn_annotation") {
      attachAnnotation(out, e.content);
      continue;
    }
    if (isDegradedNotice(e) && markDegraded(out, e.message_id)) continue;
    if (e.type === "turn_summary") {
      if (!ctx.visible("summary")) continue;
      const orphan = attachSummary(out, e);
      // An attached summary is not a line, so it must stay invisible to the
      // consecutive-duplicate guard below.
      if (orphan) {
        out.push(orphan);
        prevKey = `summary|${orphan.ts}`;
      }
      continue;
    }
    // An AskUserQuestion result carries the answer its question card shows, so
    // it survives the filter that hides other results.
    const askResult =
      e.type === "tool_result" &&
      (e.tool ||
        (e.tool_use_id ? callTools.get(e.tool_use_id) : posCallTool)) ===
        "AskUserQuestion";
    const produced = toLines(
      e,
      askResult ? Object.create(ctx, { visible: { value: () => true } }) : ctx,
      poll,
    );
    if (!produced.length) continue;
    if (produced.some((l) => l.role === "user" || l.role === "reset"))
      closeTurn();
    // The three encodings Claude stores ONE human turn in share its `turn_id`,
    // so keying on it still collapses them while two composer sends of the same
    // text — always distinct ids — stay two messages.
    const turnId =
      (e.type === "text" || e.type === "reply" ? e.turn_id : null) ?? "";
    if (produced.some((l) => l.context)) {
      const key = produced.map((l) => dedupKey(l, turnId)).join("\n");
      if (key === prevKey) continue;
      prevKey = key;
      hiddenTick = false;
      for (const l of produced) {
        markDelivery(l, delivery);
        out.push(l);
      }
      continue;
    }
    const ln = produced[0];
    if (e.type === "tool_result" && !ln.tool) {
      const call = e.tool_use_id ? callTools.get(e.tool_use_id) : posCallTool;
      if (call) ln.tool = call;
    }
    if (
      ln.tool &&
      VOICE_TOOL.test(ln.tool) &&
      (e.type === "tool_call" || (e.type === "tool_result" && !e.error))
    )
      continue;
    if (hiddenTick && (ln.role === "assistant" || ln.role === "thinking"))
      continue;
    hiddenTick = false;
    const key = dedupKey(ln, turnId);
    if (key === prevKey) continue;
    prevKey = key;
    // Consecutive markers collapse into one row: they arrive in bursts at the
    // same second and each is a single line of bookkeeping.
    const prevLine = out[out.length - 1];
    if (
      prevLine?.keepalive &&
      (ln.role === "assistant" || ln.role === "thinking")
    ) {
      if (ln.role === "assistant" && ln.text?.trim()) {
        prevLine.markerTexts = [
          ...(prevLine.markerTexts ?? []),
          ln.text.trim(),
        ];
        prevLine.text = prevLine.markerTexts.join(" · ");
      }
      continue;
    }
    if (
      ln.role === "marker" &&
      prevLine?.role === "marker" &&
      !ln.toolBlock &&
      !prevLine.toolBlock
    ) {
      prevLine.keepalive = prevLine.keepalive || ln.keepalive;
      prevLine.markerTexts = [
        ...(prevLine.markerTexts ?? []),
        ...(ln.markerTexts ?? []),
      ];
      prevLine.text = prevLine.markerTexts.join(" · ");
      continue;
    }
    markDelivery(ln, delivery);
    out.push(ln);
    if (ln.role === "thinking") turnThinking = ln;
  }
  const lines = reconcileQueued(out, placeholders, closes);
  // `events` is already ordered causally by `orderEvents` (server insert
  // `seq`), so `out` is built in causal order and rendered as-is — no role
  // grouping, no structural re-anchoring. Ordering by `seq` is what keeps
  // a reloaded AskUserQuestion in [preamble, card, answer] order.
  let prev: Line | undefined;
  for (const ln of lines) {
    // A `system/turn_duration` annotation is exact; only estimate without one.
    if (
      ln.role === "assistant" &&
      ln.durationMs === undefined &&
      prev &&
      ln.ts > prev.ts
    ) {
      ln.durationMs = ln.ts - prev.ts;
    }
    if (ln.role === "user" || ln.role === "assistant") prev = ln;
  }
  return assignLineKeys(stampTurns(lines));
}

// `buildLines` with its renders memoized across calls, so a live event only
// renders its own markdown. Entries unused by the latest build are dropped.
export function createLineBuilder(): typeof buildLines {
  let renderKey: string | undefined;
  let md = new Map<string, string>();
  let code = new Map<string, string>();
  return (events, ctx, delivery) => {
    if (ctx.renderKey !== renderKey) {
      renderKey = ctx.renderKey;
      md = new Map();
      code = new Map();
    }
    const nextMd = new Map<string, string>();
    const nextCode = new Map<string, string>();
    const memo = (
      prev: Map<string, string>,
      next: Map<string, string>,
      key: string,
      render: () => string,
    ) => {
      let html = next.get(key) ?? prev.get(key);
      if (html === undefined) html = render();
      next.set(key, html);
      return html;
    };
    const memoCtx: LineBuildCtx = Object.create(ctx, {
      renderMarkdown: {
        value: (s: string, sessionId?: string) =>
          memo(md, nextMd, sessionId ? `${sessionId}\u0000${s}` : s, () =>
            ctx.renderMarkdown(s, sessionId),
          ),
      },
      renderOwn: {
        value: (s: string) =>
          memo(md, nextMd, `own\u0000${s}`, () =>
            (ctx.renderOwn ?? ctx.renderMarkdown)(s),
          ),
      },
      renderCode: {
        value: (text: string, lang: string) =>
          memo(code, nextCode, `${lang}\u0000${text}`, () =>
            ctx.renderCode(text, lang),
          ),
      },
    });
    const out = buildLines(events, memoCtx, delivery);
    md = nextMd;
    code = nextCode;
    return out;
  };
}
