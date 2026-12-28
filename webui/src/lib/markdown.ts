/**
 * Safe-ish markdown -> HTML for chat text bubbles. Everything is
 * escaped first, so no raw HTML from the model survives; we then re-introduce a
 * small, fixed set of tags. All colors are CSS-variable driven (see
 * `--md-*` / `--syn-*` in variables.css) so themes adapt.
 */

import { escapeHtml, highlightCode, stripAnsi } from "#lib/highlight.ts";
import { m } from "#lib/paraglide/messages.js";

export { escapeHtml, stripAnsi };

// Sentinels for placeholder protection — characters that never appear in source
// text or in our escaped HTML, so restore passes can't collide with content.
const BLOCK_L = "";
const BLOCK_R = "";

// Harness pseudo-tags and text-form tool-call markup that leak into model text
// as literal markup. We render them as a muted inline chip rather than dropping them.
const PSEUDO_TAG =
  /&lt;(\/?(?:system[- ]message|system-reminder|task-notification|command-name|command-message|local-command[^&]*|bash-input|bash-stdout|bash-stderr|(?:function_calls|function|invoke)(?![\w-]))(?:&quot;|&#39;|[^&])*?)&gt;/gi;

const RUN_MIN = 5;

/** Fold each run of at least `min` identical non-blank lines into its first
 * line followed by `mark(count)`. */
export function collapseRepeatedLines(
  text: string,
  mark: (count: number) => string,
  min = RUN_MIN,
): string {
  const lines = text.split("\n");
  const out: string[] = [];
  for (let i = 0; i < lines.length; ) {
    const line = lines[i] ?? "";
    let j = i + 1;
    while (j < lines.length && lines[j] === line) j++;
    const n = j - i;
    if (n >= min && line.trim()) out.push(`${line} ${mark(n)}`);
    else for (let k = i; k < j; k++) out.push(line);
    i = j;
  }
  return out.join("\n");
}

// Wrap a highlighted code body in a positioned figure carrying a copy button.
// The button is plain markup; a single delegated listener
// (installCodeCopy, src/lib/codecopy.ts) handles the click for every block,
// including those rendered through {@html} in messages and tool-call panes.
function codeBlockHtml(body: string, langAttr: string): string {
  return (
    `<div class="md-pre-wrap">` +
    `<button class="md-copy" type="button" aria-label="Copy code" title="Copy code">` +
    `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>` +
    `</button>` +
    `<pre class="md-pre"${langAttr}><code>${body}</code></pre>` +
    `</div>`
  );
}

// ── Markdown ────────────────────────────────────────────────────────────────

// Sentinels for the autolink protect/restore pass — control chars that never
// survive into source text (stripAnsi runs once up front in renderMarkdown) and
// are fully balanced within `autolinkUrls`, so they never leak into the output.
const AUTO_L = "\x0E";
const AUTO_R = "\x0F";

// A URL stops at a placeholder: swallowing one would restore a whole tag
// inside an href and let the text inject attributes.
const SENTINELS = `${BLOCK_L}${BLOCK_R}${AUTO_L}${AUTO_R}`;
const BARE_URL = new RegExp(
  `\\bhttps?:\\/\\/(?:&amp;|[^\\s&<>"${SENTINELS}])+`,
  "g",
);
const MD_LINK = new RegExp(
  `\\[([^\\]]+)\\]\\((https?:\\/\\/[^\\s)<>"${SENTINELS}]+)\\)`,
  "g",
);

// Turn bare http(s) URLs into clickable links. Runs LAST in inlineMd, after the
// `[text](url)` and inline-code passes, so it can protect already-linked URLs
// and code spans from being re-linked. Operates on already-escaped text, where a
// URL's `&` shows as `&amp;`: that entity is allowed mid-URL (query strings),
// while the other entities (`&lt;`/`&gt;`/`&quot;`) terminate the match so a
// trailing escaped delimiter isn't swallowed into the href.
function autolinkUrls(s: string): string {
  const saved: string[] = [];
  const stash = (html: string) => `${AUTO_L}${saved.push(html) - 1}${AUTO_R}`;
  // Keep existing anchors and inline-code spans out of the autolinker.
  s = s.replace(
    /<a\b[^>]*>[\s\S]*?<\/a>|<code\b[^>]*>[\s\S]*?<\/code>/g,
    stash,
  );
  s = s.replace(BARE_URL, (raw) => {
    let url = raw;
    let trail = "";
    // Trailing sentence punctuation usually isn't part of the URL.
    const punct = url.match(/[.,;:!?]+$/);
    if (punct) {
      trail = punct[0];
      url = url.slice(0, -trail.length);
    }
    // A closing bracket with no matching opener inside the URL is sentence
    // punctuation too (e.g. "(see https://x.com)"); keep balanced ones
    // (e.g. Wikipedia "..._(disambiguation)").
    const close = url.slice(-1);
    if (
      (close === ")" || close === "]") &&
      !url.includes(close === ")" ? "(" : "[")
    ) {
      trail = close + trail;
      url = url.slice(0, -1);
    }
    if (!url) return raw;
    return `<a href="${url}" target="_blank" rel="noopener noreferrer">${url}</a>${trail}`;
  });
  return s.replace(
    new RegExp(`${AUTO_L}(\\d+)${AUTO_R}`, "g"),
    (_m, i) => saved[Number(i)],
  );
}

// Where agent-linked local paths resolve. Both ids are required: the route
// authorises and scopes the read against the session, not the machine.
export interface LocalFileLinks {
  machineId: string;
  sessionId: string;
}

/** Same-origin URL that serves `path` off `links.machineId` (see
 * `GET /api/v1/machines/{id}/fs/file`). */
export function localFileHref(path: string, links: LocalFileLinks): string {
  const href =
    `/api/v1/machines/${encodeURIComponent(links.machineId)}/fs/file` +
    `?path=${encodeURIComponent(path)}`;
  return `${href}&session_id=${encodeURIComponent(links.sessionId)}`;
}

// An absolute (`/a/b.ext`) or home-relative (`~/a/b.ext`) path with a file
// extension. Runs on escaped text, so `&`, `<`, `>`, quotes never appear in a
// path; the left boundary is start / whitespace / an opener / an entity's `;` /
// one of our own tags' `>`, so `</code>` or a URL's path part never match.
// The second name alternative is the Rust `extend_over_spaces` twin: a name may
// absorb spaces (`Screenshot 2026-09-29 at 10.11.12.png`), but only up to the
// first chunk completing an alphabetic extension, and never across a chunk that
// opens a new path, so surrounding prose stays out. The space-free alternative
// comes first and therefore wins whenever it can.
const LOCAL_PATH =
  /(^|[\s([;>])(~?\/(?:[A-Za-z0-9_.@+%-]+\/)*(?:[A-Za-z0-9_.@+%-]+\.[A-Za-z0-9]{1,8}|[A-Za-z0-9_.@+%-]+(?: (?!\/)[A-Za-z0-9_.@+%-]+?){1,5}?\.[A-Za-z]{1,8}))(?=[\s)\],;:!?<]|\.(?:\s|$)|$)/g;

// Turn local file paths into links to the machine-scoped read-file route.
// Runs after autolinkUrls so anchors (and the paths inside their URLs) are
// stashed out of reach first.
function linkifyLocalPaths(s: string, links: LocalFileLinks): string {
  const saved: string[] = [];
  const stash = (html: string) => `${AUTO_L}${saved.push(html) - 1}${AUTO_R}`;
  s = s.replace(/<a\b[^>]*>[\s\S]*?<\/a>/g, stash);
  s = s.replace(LOCAL_PATH, (_m, lead: string, path: string) => {
    const href = localFileHref(path, links);
    const name = escapeHtml(path.slice(path.lastIndexOf("/") + 1));
    return `${lead}<a class="md-file" href="${href}" data-file-name="${name}" rel="noopener noreferrer">${path}</a>`;
  });
  return s.replace(
    new RegExp(`${AUTO_L}(\\d+)${AUTO_R}`, "g"),
    (_m, i) => saved[Number(i)],
  );
}

// Inline markdown passes (code, bold, italic, links) shared between the main
// body render and table-cell rendering. Operates on already-escaped text.
function inlineMd(s: string, links?: LocalFileLinks): string {
  // inline code
  s = s.replace(/`([^`]+)`/g, '<code class="md-code">$1</code>');
  // bold
  s = s.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
  // italic (avoid touching ** already consumed)
  s = s.replace(/(^|[^*])\*([^*\n]+)\*/g, "$1<em>$2</em>");
  // links [text](url)
  s = s.replace(
    MD_LINK,
    '<a href="$2" target="_blank" rel="noopener noreferrer">$1</a>',
  );
  // bare URLs -> links (after the markdown-link pass so they aren't double-linked)
  s = autolinkUrls(s);
  if (links) s = linkifyLocalPaths(s, links);
  return s;
}

// Split a GFM table row into cells. Drops the leading/trailing pipe and honors
// backslash-escaped pipes (`\|`) inside cell content.
function splitRow(row: string): string[] {
  const cells: string[] = [];
  let cur = "";
  const t = row.trim().replace(/^\|/, "").replace(/\|$/, "");
  for (let i = 0; i < t.length; i++) {
    if (t[i] === "\\" && t[i + 1] === "|") {
      cur += "|";
      i++;
    } else if (t[i] === "|") {
      cells.push(cur);
      cur = "";
    } else {
      cur += t[i];
    }
  }
  cells.push(cur);
  return cells;
}

// Agent-posted image markers. The daemon rewrites a message's
// `![alt](/abs/path.png)` into `![alt](cctui-img://<id>)`; only THIS scheme is
// turned into an <img>, served from the session-scoped, cookie-authed blob
// endpoint. Remote/model-authored URLs stay escaped (the XSS/track guard). The
// id is a server-minted uuid, so it is constrained to `[A-Za-z0-9-]` and the
// alt/session id are attribute-escaped before they reach the DOM.
// `cctui-img://<session>/<id>` names the session that owns the blob (a peer
// message, a child's answer): it is fetched from that session, under that
// session's read authz, whichever transcript shows it.
const CCTUI_IMG =
  /!\[([^\]]*)\]\(cctui-img:\/\/(?:([A-Za-z0-9_-]+)\/)?([A-Za-z0-9-]+)\)/g;

function imageSrc(id: string, sessionId: string): string {
  return `/api/v1/sessions/${encodeURIComponent(sessionId)}/images/${encodeURIComponent(id)}`;
}

function imageMarkerHtml(alt: string, id: string, sessionId: string): string {
  const src = imageSrc(id, sessionId);
  const altAttr = escapeHtml(alt);
  return (
    `<img class="md-img" src="${src}" alt="${altAttr}" loading="lazy" ` +
    `data-lightbox="${src}" title="Click to open full image" />`
  );
}

/** Just the images a text carries, for rows rendered as code (a tool's input
 *  or result) whose markers would otherwise show as literal text. */
export function renderImageMarkers(text: string, sessionId: string): string {
  let out = "";
  for (const m of text.matchAll(CCTUI_IMG)) {
    out += imageMarkerHtml(m[1], m[3], m[2] ?? sessionId);
  }
  return out;
}

const COPY_ICON = `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>`;

// Inline code is matched first so a span quoted in backticks stays literal.
// Tags are case-insensitive and an unclosed one is plain text, as in the
// server's scrubber.
const UNREDACTED = /`[^`\n]+`|<unredacted>([\s\S]*?)<\/unredacted>/gi;
const SPAN_URL = /^https?:\/\/[^\s<>"'`]+$/i;

function urlHost(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return "";
  }
}

// The copy button is the delegated `.md-copy` one: it copies the first
// `<code>` of its `.md-pre-wrap`, which holds the span's exact text.
function unredactedHtml(raw: string): string {
  const text = raw.replace(/^\s*\n|\n\s*$/g, "");
  const trimmed = text.trim();
  const copy = escapeHtml(m.l5_unredacted_copy());
  const button = `<button class="md-copy" type="button" aria-label="${copy}" title="${copy}">${COPY_ICON}</button>`;
  const marker = `<span class="md-meta-tag md-unredacted-mark">${escapeHtml(m.l5_unredacted_marker())}</span>`;
  const host = SPAN_URL.test(trimmed) ? urlHost(trimmed) : "";
  if (host) {
    const url = escapeHtml(trimmed);
    return (
      `<div class="md-pre-wrap md-unredacted" data-unredacted="url">${button}` +
      `<span class="md-unredacted-head">${marker} <strong class="md-unredacted-host">${escapeHtml(host)}</strong></span>` +
      `<a class="md-unredacted-open" href="${url}" target="_blank" rel="noopener noreferrer">${escapeHtml(m.l5_unredacted_open())}</a>` +
      `<details class="md-unredacted-full"><summary>${escapeHtml(m.l5_unredacted_full_url())}</summary><code>${url}</code></details>` +
      `</div>`
    );
  }
  return (
    `<span class="md-pre-wrap md-unredacted-inline" data-unredacted="text">${marker}` +
    `<code class="md-code">${escapeHtml(text)}</code>${button}</span>`
  );
}

function userRedactedPill(): string {
  return `<span class="md-redacted" data-redacted="user" title="${escapeHtml(m.redacted_tag_pill_tooltip())}">${escapeHtml(m.redacted_tag_pill())}</span>`;
}

// Each level is a render of its own: a line of a thousand `>` must not be a
// thousand of them.
const QUOTE_DEPTH_MAX = 8;

// Text that is shown as written, whatever its lines start with.
const LITERAL =
  /```[\s\S]*?```|`[^`\n]+`|<unredacted>[\s\S]*?<\/unredacted>/gi;

/** Replaces each run of `>` lines outside literal text with what `render`
 * makes of it. */
function replaceQuotes(
  src: string,
  render: (inner: string, raw: string) => string,
): string {
  const lineEnd = (at: number) => {
    const nl = src.indexOf("\n", at);
    return nl === -1 ? src.length : nl;
  };
  const literal = new RegExp(LITERAL);
  let next = literal.exec(src);
  let out = "";
  for (let pos = 0; ; ) {
    let end = lineEnd(pos);
    if (src[pos] === ">") {
      while (src[end + 1] === ">") end = lineEnd(end + 1);
      const raw = src.slice(pos, end);
      out += render(raw.replace(/^>[ \t]?/gm, ""), raw);
    } else {
      for (let from = pos; ; ) {
        if (next && next.index < from) {
          literal.lastIndex = from;
          next = literal.exec(src);
        }
        if (!next || next.index >= end) break;
        from = next.index + next[0].length;
        if (from > end) end = lineEnd(from);
      }
      out += src.slice(pos, end);
    }
    if (end >= src.length) return out;
    out += "\n";
    pos = end + 1;
  }
}

export interface MarkdownOpts {
  tables?: boolean;
  sessionId?: string;
  machineId?: string;
}

export function renderMarkdown(src: string, opts: MarkdownOpts = {}): string {
  return renderLevel(src, opts, 0);
}

function renderLevel(src: string, opts: MarkdownOpts, depth: number): string {
  const links: LocalFileLinks | undefined =
    opts.machineId && opts.sessionId
    ? { machineId: opts.machineId, sessionId: opts.sessionId }
    : undefined;
  // Render GFM tables as real <table>s by default; when `tables` is false
  // leave the pipe rows as plain text.
  const tables = opts.tables !== false;
  // Strip terminal control sequences before any structural parsing.
  src = stripAnsi(src);
  // Protect fenced code blocks before escaping the rest.
  const blocks: string[] = [];
  // The source of the quotes and pictures, which are the first blocks.
  const markers: string[] = [];

  // Quotes go first: their lines only parse as markdown without the `>`.
  if (depth < QUOTE_DEPTH_MAX)
    src = replaceQuotes(src, (inner, raw) => {
      markers.push(raw);
      const html = renderLevel(inner, opts, depth + 1);
      const i = blocks.push(`<blockquote class="md-quote">${html}</blockquote>`) - 1;
      return `${BLOCK_L}s${i}${BLOCK_R}`;
    });
  const quotes = blocks.length;

  // Protect image markers into the block table so the raw <img> survives the
  // escape + inline passes intact (same mechanism as code blocks). Only when a
  // session id is in scope — without it (export, plan/ask previews) the marker
  // is left to be escaped as plain text, which degrades safely.
  if (opts.sessionId) {
    const sid = opts.sessionId;
    src = src.replace(CCTUI_IMG, (marker, alt: string, owner: string | undefined, id: string) => {
      markers.push(marker);
      const i = blocks.push(imageMarkerHtml(alt, id, owner ?? sid)) - 1;
      return `${BLOCK_L}s${i}${BLOCK_R}`;
    });
  }
  const putBack = (text: string, from: string[]) =>
    text.replace(
      new RegExp(`${BLOCK_L}s(\\d+)${BLOCK_R}`, "g"),
      (_m, i) => from[Number(i)] ?? "",
    );
  const restore = (text: string) => putBack(text, blocks);
  let s = src.replace(
    /```([^\n`]*)(\n?)([\s\S]*?)```/g,
    (_m, first: string, newline: string, rest: string) => {
      // On one line there is no language, only code.
      const [info, written] = newline ? [first, rest] : ["", first + rest];
      // In code a picture's marker is text.
      const code = putBack(written, markers);
      const lang = (info || "").trim().split(/\s+/)[0] ?? "";
      const body = highlightCode(code.replace(/\n$/, ""), lang);
      const cls = lang ? ` data-lang="${escapeHtml(lang)}"` : "";
      const i = blocks.push(codeBlockHtml(body, cls)) - 1;
      // 's'-prefixed for the same reason as the slot placeholders in
      // highlightCode: keep the bare index out of reach of digit-matching passes.
      return `${BLOCK_L}s${i}${BLOCK_R}`;
    },
  );

  s = s.replace(UNREDACTED, (whole, span: string | undefined) => {
    if (span === undefined) return whole;
    const i = blocks.push(unredactedHtml(span)) - 1;
    return `${BLOCK_L}s${i}${BLOCK_R}`;
  });

  s = collapseRepeatedLines(s, (n) => {
    const i =
      blocks.push(
        `<span class="md-meta-tag md-run" title="${escapeHtml(m.runaway_repeated({ count: n }))}">×${n}</span>`,
      ) - 1;
    return `${BLOCK_L}s${i}${BLOCK_R}`;
  });
  s = escapeHtml(s);

  // GFM tables: a header row, a delimiter row (---|:--:|--- with
  // optional alignment colons), then ≥1 body rows. Detected on the escaped text
  // (so cell content stays safe) and rendered to a real <table>. Cells are run
  // through the inline passes below via a placeholder so bold/code/links inside
  // cells still render; we stash the whole table to keep it clear of the
  // list/blockquote/line-break passes.
  if (tables)
    s = s.replace(
      /(?:^|\n)([ \t]*\|.+\|[ \t]*)\n([ \t]*\|(?:[ \t]*:?-+:?[ \t]*\|)+[ \t]*)\n((?:[ \t]*\|.*\|[ \t]*(?:\n|$))+)/g,
      (_m, header: string, delim: string, body: string) => {
        const aligns = splitRow(delim).map((c) => {
          const l = c.startsWith(":");
          const r = c.endsWith(":");
          return r && l ? "center" : r ? "right" : l ? "left" : "";
        });
        const cell = (txt: string, i: number, tag: "th" | "td") => {
          const a = aligns[i] ? ` style="text-align:${aligns[i]}"` : "";
          return `<${tag}${a}>${inlineMd(txt.trim(), links)}</${tag}>`;
        };
        const head = `<tr>${splitRow(header)
          .map((c, i) => cell(c, i, "th"))
          .join("")}</tr>`;
        const rows = body
          .split("\n")
          .filter((r) => r.trim())
          .map(
            (r) =>
              `<tr>${splitRow(r)
                .map((c, i) => cell(c, i, "td"))
                .join("")}</tr>`,
          )
          .join("");
        const i =
          blocks.push(
            // The last pass goes over the text once: what a cell holds goes in now.
            restore(
              `<table class="md-table"><thead>${head}</thead><tbody>${rows}</tbody></table>`,
            ),
          ) - 1;
        return `${BLOCK_L}s${i}${BLOCK_R}`;
      },
    );

  s = s.replace(/\[REDACTED:user\]/g, () => {
    const i = blocks.push(userRedactedPill()) - 1;
    return `${BLOCK_L}s${i}${BLOCK_R}`;
  });

  // Leaked harness pseudo-tags -> muted chip (don't show as broken text).
  s = s.replace(PSEUDO_TAG, '<span class="md-meta-tag">&lt;$1&gt;</span>');

  // inline emphasis/code/links
  s = inlineMd(s, links);
  // headings -> styled bold line
  s = s.replace(/^#{1,6}\s+(.+)$/gm, '<span class="md-h">$1</span>');
  // unordered list items
  s = s.replace(/^\s*[-*]\s+(.+)$/gm, '<span class="md-li">• $1</span>');
  // A quote is a block, so the line end after it is not a break as well.
  s = s.replace(
    new RegExp(`(${BLOCK_L}s(\\d+)${BLOCK_R})\\n`, "g"),
    (whole, block, i) => (Number(i) < quotes ? block : whole),
  );
  // line breaks
  s = s.replace(/\n/g, "<br />");

  // restore code blocks
  return restore(s);
}

/** Highlight a standalone code/JSON string for a <pre> bubble (tool calls,
 * results). Returns escaped, span-wrapped HTML for use with {@html}. */
export function highlightBlock(raw: string, lang = ""): string {
  return highlightCode(raw, lang);
}

export function prettyJson(v: unknown): string {
  try {
    return JSON.stringify(v, null, 2);
  } catch {
    return String(v);
  }
}
