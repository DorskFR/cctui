/**
 * The two passes that decide what a marker means: emphasis inside a line, and
 * the lists, headings and rules that lines make. Both work on text that is
 * escaped already and whose code, links and pictures are placeholders.
 *
 * Twin of the same names in `crates/cctui-server-kernel/src/search_text.rs`:
 * search must find a message by the words this shows.
 */

/** `*x*` in a person's own messages means bold; an agent means italic by it. */
export type SingleStar = "strong" | "em";

const LETTER = /[\p{L}\p{N}]/u;
// Scripts written without spaces: a marker beside such a letter is at an edge.
const UNSPACED =
  /[\u0E00-\u0E7F\u2E80-\u9FFF\uAC00-\uD7AF\uF900-\uFAFF\u{20000}-\u{3FFFF}]/u;
const RUN = /\*+|_+|~+/g;
const SPACE = /\s/;

export const isLetter = (ch: string) => LETTER.test(ch) && !UNSPACED.test(ch);

function charBefore(s: string, at: number): string {
  const low = s.charCodeAt(at - 1);
  return low >= 0xdc00 && low <= 0xdfff
    ? s.slice(at - 2, at)
    : s.charAt(at - 1);
}
function charAt(s: string, at: number): string {
  const cp = s.codePointAt(at);
  return cp === undefined ? "" : String.fromCodePoint(cp);
}

function canOpen(c: string, n: number, prev: string, next: string): boolean {
  if (!next || SPACE.test(next) || ")]},;".includes(next)) return false;
  // `~/a`, `*.ts`, `*/5`: a path, a glob, a schedule.
  if (n === 1 && c !== "_" && "/.".includes(next)) return false;
  if (!prev) return true;
  if (n === 1 && prev === ".") return false;
  return !isLetter(prev) && !"/\\$@#%^".includes(prev);
}

function canClose(
  n: number,
  prev: string,
  next: string,
  after: string,
): boolean {
  if (!prev || SPACE.test(prev) || "([{".includes(prev)) return false;
  if (!next) return true;
  if (next === ".") return !isLetter(after);
  // `**ticket**s` is bold, `**a and x**2` isn't.
  if (isLetter(next)) return n === 2 && /\p{L}/u.test(next);
  return !"/\\$@#%^".includes(next);
}

const TAGS = {
  em: ["<em>", "</em>"],
  strong: ["<strong>", "</strong>"],
  both: ["<strong><em>", "</em></strong>"],
  del: ["<del>", "</del>"],
} as const;

interface Run {
  c: string;
  left: number;
  line: number;
  /** A path or a glob may follow. */
  path: boolean;
  before: string;
  after: string;
}

/** Openers kept in mind: a line of a thousand `*a` is not worth a search each. */
const OPEN_MAX = 32;

export function emphasis(s: string, star: SingleStar): string {
  if (!/[*_~]/.test(s)) return s;
  const parts: (string | Run)[] = [];
  const open: Run[] = [];
  let at = 0;
  let line = 0;
  for (const m of s.matchAll(RUN)) {
    const c = m[0].charAt(0);
    const n = m[0].length;
    const end = m.index + n;
    const gap = s.slice(at, m.index);
    for (let i = gap.indexOf("\n"); i !== -1; i = gap.indexOf("\n", i + 1))
      line++;
    parts.push(gap);
    at = end;
    if (n > (c === "~" ? 2 : 3)) {
      parts.push(m[0]);
      continue;
    }
    const prev = charBefore(s, m.index);
    const next = charAt(s, end);
    const run: Run = {
      c,
      left: n,
      line,
      path: next === "/" || next === "*" || next === ".",
      before: "",
      after: "",
    };
    parts.push(run);
    if (canClose(n, prev, next, charAt(s, end + next.length)))
      while (run.left > 0) {
        const i = open.findLastIndex(
          (o) =>
            o.c === c &&
            (o.left === run.left || o.left === 3 || run.left === 3) &&
            (o.line === line || Math.min(o.left, run.left) > 1) &&
            !(o.path && prev === "/"),
        );
        const o = open[i];
        if (!o) break;
        const k = Math.min(o.left, run.left);
        const single = c === "*" ? star : "em";
        const [on, off] =
          TAGS[c === "~" ? "del" : k === 3 ? "both" : k === 2 ? "strong" : single];
        o.after = on + o.after;
        run.before += off;
        o.left -= k;
        run.left -= k;
        open.length = o.left > 0 ? i + 1 : i;
      }
    if (run.left === n && canOpen(c, n, prev, next)) {
      if (open.length === OPEN_MAX) open.shift();
      open.push(run);
    }
  }
  parts.push(s.slice(at));
  return parts
    .map((p) =>
      typeof p === "string" ? p : p.before + p.c.repeat(p.left) + p.after,
    )
    .join("");
}

const RULE =
  /^[ \t]{0,3}(?:(?:-[ \t]*){3,}|(?:\*[ \t]*){3,}|(?:_[ \t]*){3,})$/;
const HEADING = /^(#{1,6})[ \t]+(.+)$/;
const ITEM = /^([ \t]*)([-*]|\d{1,3}[.)])[ \t]+(\S.*)$/;
/** What all three begin with: most lines are none of them. */
const SPECIAL = /^[ \t]*[-*_#\d]/;
const TASK = /^\[([ xX])\][ \t]+(?=\S)/;

function indentOf(line: string): number {
  let n = 0;
  for (const ch of line) {
    if (ch === " ") n++;
    else if (ch === "\t") n += 4;
    else break;
  }
  return n;
}

/** Emphasis over text of several lines: a pair may span the lines of one
 * paragraph or of one list item, never two of them. */
export function emphasisByBlock(text: string, star: SingleStar): string {
  if (!/[*_~]/.test(text)) return text;
  const out: string[] = [];
  let buf: string[] = [];
  let item = -1;
  const flush = () => {
    if (buf.length) out.push(emphasis(buf.join("\n"), star));
    buf = [];
  };
  for (const line of text.split("\n")) {
    const special = SPECIAL.test(line);
    if (!special && !line.trim()) {
      flush();
      out.push(line);
    } else if (special && RULE.test(line)) {
      flush();
      out.push(line);
      item = -1;
    } else if (special && ITEM.test(line)) {
      flush();
      buf.push(line);
      item = indentOf(line);
    } else if (special && HEADING.test(line)) {
      flush();
      out.push(emphasis(line, star));
      item = -1;
    } else {
      if (item >= 0 && indentOf(line) < item + 2) {
        flush();
        item = -1;
      }
      buf.push(line);
    }
  }
  flush();
  return out.join("\n");
}

/** Deeper lists stay at this level. */
const LIST_DEPTH_MAX = 8;
const BR = "<br />";

function list(lines: string[], from: number): { html: string; next: number } {
  const levels: { indent: number; tag: "ul" | "ol" }[] = [];
  const top = () => levels[levels.length - 1];
  const inTop = (indent: number) => indent >= (top()?.indent ?? 0) + 2;
  let html = "";
  let blank = 0;
  let i = from;
  const open = (indent: number, tag: "ul" | "ol") => {
    html += `<${tag} class="md-list">`;
    levels.push({ indent, tag });
  };
  const close = () => {
    html += `</li></${levels.pop()?.tag}>`;
  };
  for (; i < lines.length; i++) {
    const line = lines[i] ?? "";
    if (!line.trim()) {
      blank++;
      continue;
    }
    const indent = indentOf(line);
    const mark = RULE.test(line) ? null : ITEM.exec(line);
    if (!mark) {
      const depth = levels.length;
      while (levels.length > 1 && !inTop(indent)) close();
      if (!inTop(indent)) break;
      html += BR.repeat(blank + (levels.length < depth ? 0 : 1)) + line.trim();
      blank = 0;
      continue;
    }
    const sign = mark[2] ?? "";
    const written = mark[3] ?? "";
    const tag = sign === "-" || sign === "*" ? "ul" : "ol";
    while (levels.length > 1 && indent < (top()?.indent ?? 0)) close();
    const now = top();
    const deeper = !now || (inTop(indent) && levels.length < LIST_DEPTH_MAX);
    if (deeper) open(indent, tag);
    else if (now.tag === tag) html += "</li>";
    else {
      close();
      open(now.indent, tag);
    }
    const task = tag === "ul" ? TASK.exec(written) : null;
    const done = task !== null && task[1] !== " ";
    const label = task
      ? `<span class="md-mark md-box" data-done="${done}">${done ? "☑" : "☐"}\uFE0E</span>`
      : `<span class="md-mark">${tag === "ul" ? "•" : sign}</span>`;
    // A blank line between numbers shows, one between bullets doesn't.
    const gap = !deeper && tag === "ol" && blank > 0 ? " md-gap" : "";
    const wide = sign.length > 3 ? " md-wide" : "";
    html += `<li class="md-li${gap}${wide}">${label} ${written.slice(task?.[0].length ?? 0)}`;
    blank = 0;
  }
  while (levels.length) close();
  return { html, next: i - blank };
}

/** Lines to HTML: lists, headings, rules, and a break between all others.
 * `kindOf` names a line that is a block of its own: after one the line end is no
 * break as well, and a `table` takes the one before it too. */
export function layout(
  text: string,
  kindOf: (line: string) => "quote" | "table" | null,
): string {
  const lines = text.split("\n");
  const out: { html: string; block?: boolean; tight?: boolean }[] = [];
  const dropBlank = () => {
    while (out.length && !out[out.length - 1]?.html.trim()) out.pop();
  };
  for (let i = 0; i < lines.length; ) {
    const line = lines[i] ?? "";
    const special = SPECIAL.test(line);
    const heading = special ? HEADING.exec(line) : null;
    if (special && RULE.test(line)) {
      dropBlank();
      out.push({ html: '<hr class="md-hr" />', block: true, tight: true });
      i++;
      while (i < lines.length && !lines[i]?.trim()) i++;
    } else if (heading) {
      const level = heading[1]?.length ?? 1;
      const attr = level > 1 ? ` data-level="${level}"` : "";
      out.push({ html: `<span class="md-h"${attr}>${heading[2]}</span>` });
      i++;
    } else if (special && ITEM.test(line)) {
      if (/^[ \t]*[-*]/.test(line)) dropBlank();
      const { html, next } = list(lines, i);
      out.push({ html, block: true, tight: true });
      i = next;
    } else {
      const kind = kindOf(line);
      out.push({ html: line, block: kind !== null, tight: kind === "table" });
      i++;
    }
  }
  return out
    .map((o, i) => (i === 0 || out[i - 1]?.block || o.tight ? "" : BR) + o.html)
    .join("");
}

/** Split a GFM table row into cells. Drops the leading/trailing pipe and honors
 * backslash-escaped pipes (`\|`) inside cell content. */
export function splitRow(row: string): string[] {
  const cells: string[] = [];
  let cur = "";
  const t = row.trim().replace(/^\|/, "").replace(/(^|[^\\])\|$/, "$1");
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

const DELIM =
  /^[ \t]*\|?[ \t]*:?-+:?[ \t]*(?:\|[ \t]*:?-+:?[ \t]*)*\|?[ \t]*$/;
const PIPED = /^[ \t]*\|.*\|[ \t]*$/;

/** The GFM tables of `text`: a header row, a delimiter row and at least one
 * more. The outer pipes may be missing, then both rows must have as many cells. */
export function replaceTables(
  text: string,
  render: (header: string[], delim: string[], rows: string[][]) => string,
): string {
  if (!text.includes("|")) return text;
  const lines = text.split("\n");
  const out: string[] = [];
  for (let i = 0; i < lines.length; ) {
    const head = lines[i] ?? "";
    const delim = lines[i + 1] ?? "";
    if (!head.includes("|") || !delim.includes("|") || !DELIM.test(delim)) {
      out.push(head);
      i++;
      continue;
    }
    const piped = PIPED.test(head) && PIPED.test(delim);
    const cells = splitRow(delim);
    const isRow = (l: string | undefined) =>
      l !== undefined && (piped ? /^[ \t]*\|/.test(l) : l.includes("|"));
    const fits =
      piped || (cells.length > 1 && splitRow(head).length === cells.length);
    let to = i + 2;
    while (fits && isRow(lines[to])) to++;
    if (to === i + 2) {
      out.push(head);
      i++;
      continue;
    }
    out.push(render(splitRow(head), cells, lines.slice(i + 2, to).map(splitRow)));
    i = to;
  }
  return out.join("\n");
}
