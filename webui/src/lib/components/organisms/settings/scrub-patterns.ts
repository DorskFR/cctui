import type { SecretScrubPattern } from "#lib/settings.svelte.ts";
import { mergeEdits } from "#lib/settingsMerge.ts";

export interface ScrubPatternIssue {
  /** 1-based. */
  line: number;
  regex: string;
  message: string;
}

export interface ParsedScrubPatterns {
  patterns: SecretScrubPattern[];
  issues: ScrubPatternIssue[];
}

/** What the server takes; it refuses the whole save over a longer one. */
const MAX_REGEX_CHARS = 400;

/** Split the Extra-patterns textarea into savable patterns plus the lines that
 *  don't compile or are too long. JS and Rust `regex` syntax differ, so the server stays
 *  authoritative; this only keeps a locally-broken line out of the payload so
 *  one bad pattern can't make every later settings PUT fail. */
export function parseScrubPatterns(text: string): ParsedScrubPatterns {
  const patterns: SecretScrubPattern[] = [];
  const issues: ScrubPatternIssue[] = [];
  const seen = new Set<string>();
  text.split("\n").forEach((raw, i) => {
    const regex = raw.trim();
    if (!regex) return;
    const length = [...regex].length;
    if (length > MAX_REGEX_CHARS) {
      const message = `${length} characters, at most ${MAX_REGEX_CHARS} are allowed`;
      issues.push({ line: i + 1, regex, message });
      return;
    }
    try {
      new RegExp(regex);
    } catch (e) {
      issues.push({
        line: i + 1,
        regex,
        message: e instanceof Error ? e.message : String(e),
      });
      return;
    }
    if (seen.has(regex)) return;
    seen.add(regex);
    patterns.push({ name: "custom", regex, enabled: true });
  });
  return { patterns, issues };
}

/** What typing made of the patterns in `base`, on top of those saved now: one
 *  another device added meanwhile stays. `text` is what the field goes on
 *  showing for the sake of a line that can't be saved. */
export function editScrubPatterns(
  base: SecretScrubPattern[],
  text: string,
  saved: SecretScrubPattern[],
): { patterns: SecretScrubPattern[]; text: string | null } {
  const typed = parseScrubPatterns(text);
  const patterns = mergeEdits(base, typed.patterns, saved) as SecretScrubPattern[];
  if (!typed.issues.length) return { patterns, text: null };
  const known = new Set(typed.patterns.map((p) => p.regex));
  const added = patterns.map((p) => p.regex).filter((regex) => !known.has(regex));
  return { patterns, text: [text, ...added].join("\n") };
}
