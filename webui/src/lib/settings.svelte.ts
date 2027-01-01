import type { VoiceOverride } from "@bindings/VoiceOverride";
import { browser } from "$app/env";
import { api, ApiError } from "./api";
import { auth } from "./auth.svelte";
import { backendHealth } from "./backendHealth.svelte";
import {
  clampLocale,
  locale as localeStore,
  type Locale,
} from "./locale.svelte";
import { theme } from "./theme.svelte";
import { preferenceFrom, type ThemeChoice } from "@dorsk/tsumikit";
import { fontScale, nearestLevel } from "./fontscale.svelte";
import { notify } from "./notify.svelte";
import type { SettingsHistory } from "@bindings/SettingsHistory";
import type { SettingsPayload } from "@bindings/SettingsPayload";
import type { NotificationSettings } from "@bindings/NotificationSettings";
import type { NotificationStage } from "@bindings/NotificationStage";
import {
  mergeNotifications,
  withChannel,
  withStage,
} from "./notificationPrefs";
import { clampDockWidth } from "./dock";
import { saveErrorMessage } from "./saveError";
import { mergeEdits } from "./settingsMerge";
import { DEFAULT_STOP_WORDS, stopWords } from "./voice/stopWords";
import {
  clampFollowupWhenCold,
  resolveFollowupWhenCold,
  type FollowupWhenCold,
} from "./followup";
import { isPluginId } from "./plugins/discovery";
import { clampAutoFollowup } from "./autoFollowup";
import { type DenyRule, clampDenyRules } from "./denyRules";
import { type AgentAnswers, clampAgentAnswers } from "./agentAnswers";
import { clampColdHoldMinTokens } from "./coldHold";
import type { AutoFollowupSetting } from "@bindings/AutoFollowupSetting";
import {
  latestDirFor,
  latestEntryFor,
  putSpawnMemory,
  storableSpawnMemory,
  type SpawnMemoryEntry,
  type SpawnMemoryMap,
} from "./spawnMemory";

// Server-persisted, user-scoped app settings. The whole preference catalogue
// lives in a single JSON blob behind GET/PUT
// /api/v1/settings, mirrored into localStorage for instant paint + offline
// fallback. The `settings` singleton is the single source of truth for the
// webui; the legacy theme/fontScale/notify singletons remain the runtime
// drivers for those three and are simply MIRRORED into this blob (the Settings
// panel drives both).
const KEY = "cctui_settings";
/** What the cached settings were before changes no server copy was read for.
 *  Its presence says that such changes are in the cache. */
const OPEN_KEY = "cctui_settings_open";

// Bumped when the persisted shape changes. v1 is the initial schema.
export const CURRENT_VERSION = 1;

// Debounce window for the PUT — coalesces a burst of toggles into one write.
const SAVE_DEBOUNCE_MS = 400;

export interface SessionListSettings {
  sort: SessionSortField;
  sortDir: SortDir;
  // Per section key; a section without an entry uses `sort`/`sortDir`.
  sectionSorts: Record<string, { sort: SessionSortField; sortDir: SortDir }>;
  density: "compact" | "normal";
  section: string;
  labelFilter: string[];
  // Card accent color and section grouping share the dimension enum of
  // sessions.logic.ts; grouping has no "off" — 'status' is the bucketed list.
  colorBy: "none" | "label" | "working_dir" | "machine" | "room";
  groupBy: "status" | "label" | "working_dir" | "machine" | "room";
  // How wide the centered session-list column is allowed to grow. Only bites on
  // screens wider than the chosen cap, so it is a desktop-only knob in practice:
  // a phone viewport is already narrower than the default.
  width: SessionListWidth;
  // Show the account NAME next to each row instead of the key glyph. Off by
  // default (the glyph keeps the row terse); worth turning on when several
  // accounts of the same provider are in play, where every glyph looks alike.
  accountNames: boolean;
}

/** A clamp onto known values: what an older or corrupt blob holds otherwise
 *  becomes the fallback. */
const oneOf =
  <T>(known: readonly T[], fallback: T) =>
  (v: unknown): T =>
    (known as readonly unknown[]).includes(v) ? (v as T) : fallback;

export const SORT_DIRS = ["asc", "desc"] as const;
export type SortDir = (typeof SORT_DIRS)[number];
export const DEFAULT_SORT_DIR: SortDir = "desc";
export const clampSortDir = oneOf<SortDir>(SORT_DIRS, DEFAULT_SORT_DIR);
export const SESSION_SORT_FIELDS = ["activity", "created", "name"] as const;
export type SessionSortField = (typeof SESSION_SORT_FIELDS)[number];
export function clampSectionSorts(v: unknown): SessionListSettings["sectionSorts"] {
  if (!v || typeof v !== "object" || Array.isArray(v)) return {};
  const out: SessionListSettings["sectionSorts"] = {};
  for (const [key, entry] of Object.entries(v as Record<string, unknown>)) {
    const e = entry as { sort?: unknown; sortDir?: unknown } | null;
    if (!e || !(SESSION_SORT_FIELDS as readonly unknown[]).includes(e.sort)) continue;
    out[key] = { sort: e.sort as SessionSortField, sortDir: clampSortDir(e.sortDir) };
  }
  return out;
}

// Session-list column widths, as the `size` handed to the layout Container.
// `default` keeps --content-wide (the width every other screen uses).
export const SESSION_LIST_WIDTHS = [
  "default",
  "wide",
  "ultra",
  "full",
] as const;
export type SessionListWidth = (typeof SESSION_LIST_WIDTHS)[number];
export const DEFAULT_SESSION_LIST_WIDTH: SessionListWidth = "default";

const GROUP_BY_VALUES = ["status", "label", "working_dir", "machine", "room"] as const;
const COLOR_BY_VALUES = ["none", "label", "working_dir", "machine", "room"] as const;

export const clampColorBy = oneOf<SessionListSettings["colorBy"]>(COLOR_BY_VALUES, "none");

/** Blobs written before grouping had a status mode stored 'none' for it. */
export const clampGroupBy = oneOf<SessionListSettings["groupBy"]>(GROUP_BY_VALUES, "status");

/** The CSS length for a width choice, or `undefined` to keep --content-wide. */
export function sessionListWidthSize(w: SessionListWidth): string | undefined {
  switch (w) {
    case "wide":
      return "80rem";
    case "ultra":
      return "92rem";
    case "full":
      return "100%";
    default:
      return undefined;
  }
}

/** Clamp an arbitrary stored value to a known width (an older/corrupt blob must
 *  not leak an invalid length into the Container's inline style). */
export const clampSessionListWidth = oneOf<SessionListWidth>(SESSION_LIST_WIDTHS, DEFAULT_SESSION_LIST_WIDTH);

// Docked spawn panel: instead of the "+ New" button opening a modal, the whole
// new-session form stays pinned to one edge of the Sessions screen so a serial
// spawner never opens a dialog. Off by default. Desktop-only in practice: a
// narrow viewport falls back to the modal whatever is stored here.
export const SPAWN_DOCK_SIDES = ["left", "right"] as const;
export type SpawnDockSide = (typeof SPAWN_DOCK_SIDES)[number];
export const DEFAULT_SPAWN_DOCK_SIDE: SpawnDockSide = "right";

export interface SpawnDockSettings {
  enabled: boolean;
  side: SpawnDockSide;
  /** Width in px once the user has dragged the panel's grip; unset = default. */
  width?: number;
  /** Minify to the rail while a conversation is open. */
  foldOnChat?: boolean;
  /** Shown as the narrow rail instead of the form. */
  minified?: boolean;
}

// Docked stats panel: the per-account usage gauges, the rolling token windows
// and the Overview figures, pinned to one edge of the Sessions screen. Same
// on/off + side shape as the spawn dock; when both share an edge they stack.
export interface StatsDockSettings {
  enabled: boolean;
  side: SpawnDockSide;
  /** Width in px once the user has dragged the panel's grip; unset = default. */
  width?: number;
}

// Docked conversation: the open session stays pinned beside the list instead
// of sliding in as an overlay drawer, so another row can be clicked without
// closing it first. Same on/off + side shape as the other docks; off by
// default, and a narrow viewport falls back to the drawer.
export interface ConversationDockSettings {
  enabled: boolean;
  side: SpawnDockSide;
  /** Width in px once the user has dragged the panel's grip; unset = default. */
  width?: number;
}

// Header resource gauge: the machines whose CPU / memory / disk the header
// shows a battery-style gauge for. Serializes as `data.resourceMonitor`; the
// server stores the blob untouched. Empty (the default) hides the strip.
export interface ResourceMonitorSettings {
  /** Machine ids ticked in Settings › Resource monitoring. */
  machines: string[];
}

/** Keep only well-formed, de-duplicated machine ids from a stored blob. */
export function clampMonitoredMachines(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  const out: string[] = [];
  for (const id of v) {
    if (typeof id === "string" && id.length > 0 && !out.includes(id))
      out.push(id);
  }
  return out;
}

/** Clamp a stored side to a known one (an older/corrupt blob must not pin the
 *  panel nowhere). */
export const clampSpawnDockSide = oneOf<SpawnDockSide>(SPAWN_DOCK_SIDES, DEFAULT_SPAWN_DOCK_SIDE);

// Horizontal placement of the toast stack (the "Archived" confirmation and
// friends). Centered by default, which is where the stack has always been;
// `left`/`right` pin it to that edge. Purely presentational, so it lives
// entirely in the webui: the value is the Toaster's `position`.
export const DISPATCH_ARCHIVE_GRACE_DEFAULT = 180;
export const DISPATCH_ARCHIVE_GRACE_MAX = 3600;

/** Mirrors the server's clamp: whole seconds in `0..=3600`, else the default. */
export const LIMIT_RESET_WARN_DAYS_DEFAULT = 7;
export const LIMIT_RESET_WARN_DAYS_MAX = 60;

export function clampLimitResetWarnDays(v: unknown): number {
  if (typeof v !== "number" || !Number.isFinite(v))
    return LIMIT_RESET_WARN_DAYS_DEFAULT;
  return Math.min(LIMIT_RESET_WARN_DAYS_MAX, Math.max(1, Math.trunc(v)));
}

export function clampDispatchArchiveGrace(v: unknown): number {
  if (typeof v !== "number" || !Number.isFinite(v))
    return DISPATCH_ARCHIVE_GRACE_DEFAULT;
  return Math.min(DISPATCH_ARCHIVE_GRACE_MAX, Math.max(0, Math.trunc(v)));
}

export function clampProfileNames(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  const out: string[] = [];
  for (const raw of v) {
    const name = typeof raw === "string" ? raw.trim() : "";
    if (name.length > 0 && name.length <= 128 && !out.includes(name))
      out.push(name);
  }
  return out;
}

export const TOAST_POSITIONS = ["center", "left", "right"] as const;
export type ToastPosition = (typeof TOAST_POSITIONS)[number];
export const DEFAULT_TOAST_POSITION: ToastPosition = "center";

/** Clamp a stored position to a known one, so an older/corrupt blob leaves the
 *  toast centered rather than unplaced. */
export const clampToastPosition = oneOf<ToastPosition>(TOAST_POSITIONS, DEFAULT_TOAST_POSITION);

export interface DisplaySettings {
  /** The theme currently painted (resolved from the preference below). Kept
   *  so older builds and the first paint still find a plain id here. */
  theme: string;
  /** `auto` follows the system's colour scheme; `light` / `dark` pin a slot.
   *  Absent in blobs written before the auto mode: `theme` then pins its own slot. */
  themeMode?: ThemeChoice;
  /** Last light theme the user picked (what `auto` paints by day). */
  lightTheme?: string;
  /** Last dark theme the user picked (what `auto` paints by night). */
  darkTheme?: string;
  fontScale: number;
  // Cmd/Ctrl+E in an open conversation interrupts any in-flight turn and then
  // archives the session (Beeper/Slack-style archive chord). Preserved from the
  // previous localStorage-only Settings.
  archiveShortcut: boolean;
  // Bulk-archive control on the Completed group header. Off removes only that
  // affordance; per-session archive stays.
  archiveDoneButton: boolean;
  // Sticky strip at the top of a conversation showing its first user message
  // (the brief). Off hides the strip entirely.
  pinFirstMessage: boolean;
  // What Send does on a cold-cache session; see `FollowupWhenCold`.
  coldFollowup?: FollowupWhenCold;
  // Pre-`auto` value of `coldFollowup` (`off | offer | default`), read once.
  followupWhenCold?: string;
  // Follow-up takes the fork's spot in the drawer header.
  preferFollowupOverFork?: boolean;
  // Tint each conversation bubble's background with its role colour (assistant,
  // tool, user…) on top of the existing left rail, so a fast scroll reads
  // the flow by colour block rather than by badge. Off by default.
  roleTintedBackground: boolean;
  notifyEnabled: boolean;
  // Read once into `notifications.sound`.
  notifySound?: boolean;
  // Where the route navigation lives on a wide screen: tabs inline in the
  // header, or the bottom bar. Below 48rem the bottom bar is always used.
  nav: NavPosition;
}

export const NAV_POSITIONS = ["top", "bottom"] as const;
export type NavPosition = (typeof NAV_POSITIONS)[number];
export const DEFAULT_NAV_POSITION: NavPosition = "top";

export const clampNavPosition = oneOf<NavPosition>(NAV_POSITIONS, DEFAULT_NAV_POSITION);

// The claude-code execution harness modes. Stored top-level in the settings
// blob as `data.harnessMode` because the server reads it from there
// (see settings.rs::harness_mode_of) to drive per-machine Reconcile. Codex
// sessions ignore this. An unknown stored value is clamped to `bg` server-side.
export type HarnessMode = "bg" | "sdk" | "oneshot";
export const HARNESS_MODES: readonly HarnessMode[] = ["bg", "sdk", "oneshot"];
export const DEFAULT_HARNESS_MODE: HarnessMode = "bg";

/** Clamp an arbitrary stored value to a known harness mode (mirrors the server's
 *  clamp so an unknown/missing value renders as `bg`). */
export const clampHarnessMode = oneOf<HarnessMode>(HARNESS_MODES, DEFAULT_HARNESS_MODE);

// Whip-mode stall-phrase override. Stored top-level as
// `data.whipStopPhrases` because the server clamps it there and serves it to the
// whip Stop hook. `extend` appends to the daemon's compiled defaults; `replace`
// swaps them out. Empty phrases + extend + no guidance is a no-op the server drops.
export type WhipMode = "extend" | "replace";
export const WHIP_MODES: readonly WhipMode[] = ["extend", "replace"];
export const DEFAULT_WHIP_MODE: WhipMode = "extend";

export interface WhipStopPhrases {
  mode: WhipMode;
  phrases: string[];
  guidance: string;
}

// A macro: a prompt plus the spawn knobs it runs with, launched from the
// Macros menu on the Sessions screen. `null` model / effort / pool /
// permission mode = the harness or account default. Serializes as
// `data.macros`; the server clamps shape and size but never runs one.
export interface MacroSpec {
  id: string;
  title: string;
  prompt: string;
  adapter: string;
  machine_id: string | null;
  working_dir: string | null;
  model: string | null;
  effort: string | null;
  pool_id: string | null;
  permission_mode: string | null;
  // Ask before spawning (default) or fire on a single click.
  confirm: boolean;
}

export interface MacrosSettings {
  enabled: boolean;
  items: MacroSpec[];
}

/** Clamp a stored value to a known whip mode (mirrors the server's clamp). */
export const clampWhipMode = oneOf<WhipMode>(WHIP_MODES, DEFAULT_WHIP_MODE);

// Daemon-side secret redaction. `secretScrubEnabled` toggles live
// scrubbing; `secretScrubPatterns` are extra user regexes layered on the daemon's
// compiled defaults. Stored top-level as `data.secretScrubEnabled` /
// `data.secretScrubPatterns`, which the server clamps (validates each regex,
// caps count/length) and syncs to the daemon via Reconcile.
export interface SecretScrubPattern {
  name: string;
  regex: string;
  enabled: boolean;
}

// Guided-tour state. Serializes as `data.onboarding` so a tour resumes on any
// device the user signs in from; the server stores the blob untouched.
export interface GuideStepProgress {
  /** Furthest step reached, 0-based. */
  index: number;
  /** Step count of that run, 0 when unknown. */
  total: number;
  version: number;
}

export interface OnboardingSettings {
  /** Journey id -> the version of it the user completed. */
  seenVersion: Record<string, number>;
  /** The runtime's serialized resume record for the tour in progress. */
  progress: string | null;
  /** Journey id -> how far a run ever got. The runtime drops `progress` when a
   *  run ends for any reason, so this is the only record of a half-finished
   *  tour. Absent in blobs written before it existed. */
  stepProgress: Record<string, GuideStepProgress>;
  /** Guides whose `DONE_PROBES` completion is ignored. A reset lists them all:
   *  the probes read live instance state, which a reset cannot undo, so without
   *  this they report done again immediately and the reset reads as a no-op. */
  probeOptOut: string[];
  /** The first-run checklist was closed by hand. Its ticks come from the probes,
   *  so this is the only thing about it worth storing. */
  checklistDismissed?: boolean;
}

function mergeStepProgress(v: unknown): Record<string, GuideStepProgress> {
  const out: Record<string, GuideStepProgress> = {};
  if (!v || typeof v !== "object") return out;
  for (const [id, raw] of Object.entries(v as Record<string, unknown>)) {
    const r = raw as Partial<GuideStepProgress> | null;
    if (!r || typeof r.index !== "number" || !Number.isFinite(r.index))
      continue;
    out[id] = {
      index: Math.max(0, Math.floor(r.index)),
      total:
        typeof r.total === "number" && Number.isFinite(r.total)
          ? Math.max(0, Math.floor(r.total))
          : 0,
      version:
        typeof r.version === "number" && Number.isFinite(r.version)
          ? r.version
          : 1,
    };
  }
  return out;
}

export function mergeOnboarding(v: unknown): OnboardingSettings {
  const raw = (v ?? {}) as Partial<OnboardingSettings>;
  const seenVersion: Record<string, number> = {};
  if (raw.seenVersion && typeof raw.seenVersion === "object") {
    for (const [id, ver] of Object.entries(raw.seenVersion)) {
      if (typeof ver === "number" && Number.isFinite(ver))
        seenVersion[id] = ver;
    }
  }
  return {
    seenVersion,
    progress: typeof raw.progress === "string" ? raw.progress : null,
    stepProgress: mergeStepProgress(raw.stepProgress),
    probeOptOut: Array.isArray(raw.probeOptOut)
      ? [
          ...new Set(
            raw.probeOptOut.filter(
              (id): id is string => typeof id === "string",
            ),
          ),
        ]
      : [],
  };
}

/** Ratchet the furthest-reached step out of a resume record. The record carries
 *  the whole IR, so it also yields the run's step count. Never moves backwards
 *  within a version; a version bump restarts the count. */
export function ratchetStepProgress(
  prev: Record<string, GuideStepProgress>,
  progress: string | null,
): Record<string, GuideStepProgress> {
  if (!progress) return prev;
  let parsed: unknown;
  try {
    parsed = JSON.parse(progress);
  } catch {
    return prev;
  }
  const rec = parsed as 
    { 
      id?: unknown;
      index?: unknown;
      version?: unknown;
        ir?: { steps?: unknown };
      }
    | null
    | undefined;
  const id = rec?.id;
  if (typeof id !== "string" || !id) return prev;
  const index =
    typeof rec?.index === "number" && Number.isFinite(rec.index)
      ? Math.max(0, Math.floor(rec.index))
      : 0;
  const version =
    typeof rec?.version === "number" && Number.isFinite(rec.version)
      ? rec.version
      : 1;
  const steps = rec?.ir?.steps;
  const total = Array.isArray(steps) ? steps.length : 0;
  const seen = prev[id];
  const fresh = !seen || seen.version !== version;
  if (!fresh && seen.index >= index && (total === 0 || seen.total === total))
    return prev;
  return {
    ...prev,
    [id]: {
      index: fresh ? index : Math.max(seen.index, index),
      total: total || (fresh ? 0 : seen.total),
      version,
    },
  };
}

// Opt-in runtime plugins (Settings › Plugins). Serializes as `data.plugins`;
// only well-formed plugin ids survive a load, everything is off unless literally true.
export interface PluginsSettings {
  enabled: Record<string, boolean>;
  // Values for the settings a plugin declares, by plugin id then key. The
  // daemon exports them into the user's own sessions as the declared env vars.
  config: Record<string, Record<string, string>>;
}

export function clampPluginsEnabled(v: unknown): Record<string, boolean> {
  const out: Record<string, boolean> = {};
  if (!v || typeof v !== "object" || Array.isArray(v)) return out;
  for (const [id, on] of Object.entries(v as Record<string, unknown>)) {
    if (isPluginId(id) && typeof on === "boolean") out[id] = on;
  }
  return out;
}

export function clampPluginsConfig(
  v: unknown,
): Record<string, Record<string, string>> {
  const out: Record<string, Record<string, string>> = {};
  if (!v || typeof v !== "object" || Array.isArray(v)) return out;
  for (const [id, cfg] of Object.entries(v as Record<string, unknown>)) {
    if (!isPluginId(id) || !cfg || typeof cfg !== "object" || Array.isArray(cfg)) continue;
    const vals: Record<string, string> = {};
    for (const [k, val] of Object.entries(cfg as Record<string, unknown>)) {
      if (typeof val === "string" && val !== "") vals[k] = val;
    }
    if (Object.keys(vals).length) out[id] = vals;
  }
  return out;
}

/** What one tap on the voice button starts: dictation, live voice, or live
 *  voice tuned for whispers. */
export type VoiceMode = "mic" | "voice" | "whisper";
export const VOICE_MODES: readonly VoiceMode[] = ["mic", "voice", "whisper"];
export type VoiceSpokenStyle = "brief" | "normal" | "verbose";
export type VoiceLanguage = "auto" | "en" | "fr";
/** How loud the user must be to interrupt a reply: any voice counts, or it must
 *  not be the reply's echo, or be clearly louder than that. */
export type BargeInLevel = "any" | "normal" | "louder";
export const BARGE_IN_LEVELS: readonly BargeInLevel[] = ["any", "normal", "louder"];

export type MuteCue = "say" | "sound" | "none";
export const MUTE_CUES: readonly MuteCue[] = ["say", "sound", "none"];

/** A session the user talks with, under the name they call it. */
export interface VoiceCall {
  id: string;
  name: string;
  /** One of `VOICE_COLORS`. */
  color: number;
  /** A voice of its own; the user's voice without one. */
  voice?: string;
}
/** Theme colours that stay apart from each other. */
export const VOICE_COLORS: readonly string[] = [
  "var(--c-amber)", "var(--c-accent)", "var(--c-violet)", "var(--c-green)", "var(--c-red)",
];
export const MAX_VOICE_CALLS = VOICE_COLORS.length;

export function mergeVoiceCalls(raw: unknown): VoiceCall[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>();
  return raw.flatMap((c: Partial<VoiceCall> | null) => {
    const id = typeof c?.id === "string" ? c.id : "";
    const name = typeof c?.name === "string" ? c.name.trim() : "";
    if (!id || !name || seen.has(id)) return [];
    seen.add(id);
    const color = Number.isInteger(c?.color) ? Number(c?.color) % VOICE_COLORS.length : 0;
    return [{ id, name, color: Math.abs(color), ...typeof c?.voice === "string" && c.voice ? { voice: c.voice } : {} }];
  }).slice(0, MAX_VOICE_CALLS);
}

export interface VoiceSettings {
  voice?: string;
  micId?: string;
  speakerId?: string;
  /** On Android, replies go to the phone's media output, not to the microphone's device. */
  phoneHeadphones: boolean;
  language: VoiceLanguage;
  speed: number;
  /** Voices had a speed each once. Only until `settleSpeeds`. */
  speeds?: Record<string, number>;
  autoPlayVoiceNotes: boolean;
  /** The last mode picked. */
  mode: VoiceMode;
  autoSend: boolean;
  /** A headset, media or pen button starts dictation and sends it. */
  mediaButton: boolean;
  bargeIn: boolean;
  /** How long the user talks before that interrupts; within `BARGE_IN_RANGE`. */
  bargeInMs: number;
  bargeInLevel: BargeInLevel;
  /** Said alone over a reply, one of these stops it, whatever `bargeIn` says. */
  stopWords: string[];
  /** Live voice plays a soft sound once a message is sent, another when not. */
  sentSound: boolean;
  /** Saying "mute" in a call mutes it, "unmute" ends that. */
  voiceMute: boolean;
  /** What the page does when the microphone goes off or on in a call. */
  muteCue: MuteCue;
  /** The sessions the user talks with, each a bubble on every page. */
  sessions: VoiceCall[];
  /** What was last picked in a folder, by machine and folder, newest last. */
  folders: Record<string, VoiceOverride>;
  /** How long after the user stops talking a held live reply starts. */
  replyDelayMs: number;
  /** Silence that ends a live voice utterance; within `END_OF_TURN_RANGE`. */
  endOfTurnMs: number;
  spokenStyle: VoiceSpokenStyle;
  /** The first tap on a line's play control reads a summary instead of the full text. */
  summarizeLong: boolean;
}

export const DEFAULT_VOICE: VoiceSettings = {
  speed: 1,
  phoneHeadphones: false,
  language: "auto",
  autoPlayVoiceNotes: false,
  mode: "mic",
  autoSend: false,
  mediaButton: false,
  bargeIn: false,
  bargeInMs: 400,
  bargeInLevel: "normal",
  stopWords: [...DEFAULT_STOP_WORDS],
  sentSound: true,
  voiceMute: true,
  muteCue: "say",
  sessions: [],
  folders: {},
  replyDelayMs: 1000,
  endOfTurnMs: 2000,
  spokenStyle: "brief",
  summarizeLong: true,
};

/** What a slider offers, in ms. */
export interface MsRange {
  min: number;
  max: number;
  step: number;
}
export const REPLY_DELAY_RANGE: MsRange = { min: 0, max: 5000, step: 250 };
export const END_OF_TURN_RANGE: MsRange = { min: 500, max: 6000, step: 250 };
export const BARGE_IN_RANGE: MsRange = { min: 100, max: 2000, step: 100 };

const within = (ms: number, { min, max }: MsRange) => Number.isInteger(ms) && ms >= min && ms <= max;
const onStep = (ms: number, range: MsRange) => within(ms, range) && (ms - range.min) % range.step === 0;

const playable = (speed: unknown): speed is number =>
  typeof speed === "number" && speed >= 0.25 && speed <= 4;

function mergeSpeeds(raw: unknown): Record<string, number> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  return Object.fromEntries(
    Object.entries(raw).filter(([voice, speed]) => voice.trim() && playable(speed)),
  );
}

const MAX_VOICE_FOLDERS = 50;

function mergeFolders(raw: unknown): Record<string, VoiceOverride> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  return Object.fromEntries(
    Object.entries(raw as Record<string, Partial<VoiceOverride> | null>)
      .map(([folder, o]) => [folder, {
        voice: typeof o?.voice === "string" && o.voice.trim() ? o.voice.trim() : null,
        speed: playable(o?.speed) ? Number(o?.speed) : null,
      }] as const)
      .filter(([, o]) => o.voice || o.speed)
      .slice(-MAX_VOICE_FOLDERS),
  );
}

/** `whisper` is how 0.36.0 betas stored whisper mode. */
export function mergeVoice(
  v: (Partial<VoiceSettings> & { whisper?: boolean }) | undefined,
): VoiceSettings {
  const raw = v ?? {};
  const speed = Number(raw.speed);
  const replyDelayMs = Number(raw.replyDelayMs);
  const endOfTurnMs = Number(raw.endOfTurnMs);
  const bargeInMs = Number(raw.bargeInMs);
  const id = (v: unknown) => typeof v === "string" ? v.trim() : "";
  const voice = id(raw.voice);
  const micId = id(raw.micId);
  const speakerId = id(raw.speakerId);
  const speeds = mergeSpeeds(raw.speeds);
  return {
    ...voice ? { voice } : {},
    ...micId ? { micId } : {},
    ...speakerId ? { speakerId } : {},
    phoneHeadphones: raw.phoneHeadphones === true,
    language: raw.language === "en" || raw.language === "fr" ? raw.language : "auto",
    speed: playable(speed) ? speed : DEFAULT_VOICE.speed,
    ...Object.keys(speeds).length ? { speeds } : {},
    autoPlayVoiceNotes: raw.autoPlayVoiceNotes === true,
    mode: VOICE_MODES.includes(raw.mode as VoiceMode)
      ? (raw.mode as VoiceMode)
      : raw.whisper === true ? "whisper" : "mic",
    autoSend: raw.autoSend === true,
    mediaButton: raw.mediaButton === true,
    bargeIn: raw.bargeIn === true,
    bargeInMs: onStep(bargeInMs, BARGE_IN_RANGE) ? bargeInMs : DEFAULT_VOICE.bargeInMs,
    bargeInLevel: BARGE_IN_LEVELS.includes(raw.bargeInLevel as BargeInLevel)
      ? (raw.bargeInLevel as BargeInLevel)
      : DEFAULT_VOICE.bargeInLevel,
    stopWords: raw.stopWords === undefined ? [...DEFAULT_VOICE.stopWords] : stopWords(raw.stopWords),
    sentSound: raw.sentSound !== false,
    voiceMute: raw.voiceMute !== false,
    muteCue: MUTE_CUES.includes(raw.muteCue as MuteCue) ? (raw.muteCue as MuteCue) : DEFAULT_VOICE.muteCue,
    sessions: mergeVoiceCalls(raw.sessions),
    folders: mergeFolders(raw.folders),
    replyDelayMs: within(replyDelayMs, REPLY_DELAY_RANGE) ? replyDelayMs : DEFAULT_VOICE.replyDelayMs,
    endOfTurnMs: onStep(endOfTurnMs, END_OF_TURN_RANGE) ? endOfTurnMs : DEFAULT_VOICE.endOfTurnMs,
    spokenStyle:
      raw.spokenStyle === "normal" || raw.spokenStyle === "verbose"
        ? raw.spokenStyle
        : "brief",
    summarizeLong: raw.summarizeLong !== false,
  };
}

export interface SettingsState {
  sessionList: SessionListSettings;
  display: DisplaySettings;
  // Docked spawn panel (Sessions screen). Top-level so it serializes as
  // `data.spawnDock`; the server passes it through untouched.
  spawnDock: SpawnDockSettings;
  // Docked stats panel (Sessions screen). Serializes as `data.statsDock`.
  statsDock: StatsDockSettings;
  // Docked conversation (Sessions screen). Serializes as `data.conversationDock`.
  conversationDock: ConversationDockSettings;
  // Header resource gauge machines. Serializes as `data.resourceMonitor`.
  resourceMonitor: ResourceMonitorSettings;
  // Claude harness mode. Top-level so it serializes as `data.harnessMode`,
  // which the server reads to drive each daemon's Reconcile.
  harnessMode: HarnessMode;
  // Whip-mode stall-phrase override. Top-level so it serializes as
  // `data.whipStopPhrases`, which the server clamps and feeds to the whip hook.
  whipStopPhrases: WhipStopPhrases;
  // Daemon-side secret redaction. Top-level so they serialize as
  // `data.secretScrubEnabled` / `data.secretScrubPatterns`, which the server
  // clamps and syncs to the daemon via Reconcile.
  secretScrubEnabled: boolean;
  secretScrubPatterns: SecretScrubPattern[];
  // Opt-ins on top of the base scrub: the gateway masks secrets in outbound
  // API requests; the daemon masks the harness's own local transcripts.
  secretScrubOutbound: boolean;
  secretScrubLocalTranscripts: boolean;
  // Prefix auto-generated session names with an emoji. Top-level so it
  // serializes as `data.sessionEmojiPrefix`, which the server reads while it
  // persists the name the agent reported (cctui does not generate the name
  // itself). Off by default; a name the user typed is never decorated.
  sessionEmojiPrefix: boolean;
  // serializes as `data.autoResumeOnConnectionLoss`: the server nudges a
  // session stuck on an "API Error: Connection lost mid-response" with a
  // "continue" reply (1, 5 then 10 minutes) when this is on.
  autoResumeOnConnectionLoss: boolean;
  autoFollowup: AutoFollowupSetting;
  // Server-read: agents' messages to a session with an expired cache wait for
  // the user, when its context has at least that many tokens.
  coldHold: boolean;
  coldHoldMinTokens: number;
  // Server-read: the prompts of a child session its parent may answer.
  agentAnswers: AgentAnswers;
  /** A session's change to a schedule applies without the user's approval. */
  schedulesWithoutAsking: boolean;
  // Server-read: what every Claude Code session is denied beside its account's rules.
  denyRules: DenyRule[];
  // Server-read: archive a dispatched session once its run ends, after the
  // grace, unless its worker profile is listed.
  dispatchAutoArchive: boolean;
  dispatchAutoArchiveGraceSecs: number;
  dispatchAutoArchiveKeepProfiles: string[];
  // A claimable limit reset expiring within this many days is flagged.
  limitResetWarnDays: number;
  // Macros menu (off by default) and its entries. Serializes as `data.macros`.
  macros: MacrosSettings;
  plugins: PluginsSettings;
  // Which edge the toast stack sits on. Top-level so it serializes as
  // `data.toastPosition`; the server stores the blob untouched.
  toastPosition: ToastPosition;
  // Per-(machine, working-dir) spawn memory: the config last
  // submitted from the spawn modal, keyed by machineMemoryKey/dispatchMemoryKey
  // (spawnMemory.ts), LRU-capped. Replaces the localStorage per-machine prefs
  // so the memory follows the user across browsers.
  spawnMemory: SpawnMemoryMap;
  // Reserved for a future keyboard-shortcuts surface (no UI yet).
  shortcutsEnabled: boolean;
  keymap: Record<string, string>;
  // UI language. Top-level so it serializes as `data.locale`, which
  // the server clamps to en|fr|null. `null` means "auto" — fall back to the
  // browser's language / the base locale (Paraglide resolves it at runtime).
  locale: Locale | null;
  onboarding: OnboardingSettings;
  voice: VoiceSettings;
  notifications: NotificationSettings;
}

const LIST_DEFAULTS: SessionListSettings = {
  sort: "activity",
  sortDir: DEFAULT_SORT_DIR,
  sectionSorts: {},
  density: "normal",
  section: "",
  labelFilter: [],
  colorBy: "none",
  groupBy: "status",
  width: DEFAULT_SESSION_LIST_WIDTH,
  accountNames: false,
};

const DISPLAY_DEFAULTS: DisplaySettings = {
  theme: "dark",
  fontScale: 1,
  archiveShortcut: true,
  archiveDoneButton: true,
  pinFirstMessage: true,
  roleTintedBackground: false,
  notifyEnabled: false,
  nav: DEFAULT_NAV_POSITION,
};

// Deep-merge a partial saved blob over the defaults so a value missing from an
// older payload (a field added in a later release) falls back to its default
// rather than becoming undefined. One level of nesting covers the catalogue shape.
// Stale keys in an older blob (e.g. a retired setting) are simply not copied
// over, and get pruned on the next save.
// The list view is the toolbar's own (`cctui_list_view`); a stored copy was never read.
function withoutRetiredListKeys(
  sl: Partial<SessionListSettings> | undefined,
): Partial<SessionListSettings> {
  if (!sl) return {};
  const { view: _view, ...rest } = sl as Partial<SessionListSettings> & { view?: unknown };
  return rest;
}

const mergeDock = (d: Partial<StatsDockSettings> | undefined): StatsDockSettings => ({
  enabled: d?.enabled === true,
  side: clampSpawnDockSide(d?.side),
  width: clampDockWidth(d?.width),
});

const mergeSpawnDock = (d: Partial<SpawnDockSettings> | undefined): SpawnDockSettings => ({
  ...mergeDock(d),
  foldOnChat: d?.foldOnChat !== false,
  minified: d?.minified === true,
});

export function mergeDefaults(
  partial: Partial<SettingsState> | null | undefined,
): SettingsState {
  const p = partial ?? {};
  return {
    sessionList: {
      ...LIST_DEFAULTS,
      ...withoutRetiredListKeys(p.sessionList),
      // Clamp so a stale/unknown stored value renders as the default column
      // width rather than an invalid CSS length.
      width: clampSessionListWidth(p.sessionList?.width),
      sortDir: clampSortDir(p.sessionList?.sortDir),
      sectionSorts: clampSectionSorts(p.sessionList?.sectionSorts),
      groupBy: clampGroupBy(p.sessionList?.groupBy),
      colorBy: clampColorBy(p.sessionList?.colorBy),
      accountNames: p.sessionList?.accountNames === true,
    },
    display: {
      ...DISPLAY_DEFAULTS,
      ...p.display ?? {},
      archiveDoneButton: p.display?.archiveDoneButton !== false,
      pinFirstMessage: p.display?.pinFirstMessage !== false,
      coldFollowup: resolveFollowupWhenCold(
        p.display?.coldFollowup,
        p.display?.followupWhenCold,
      ),
      followupWhenCold: undefined,
      preferFollowupOverFork: p.display?.preferFollowupOverFork === true,
      roleTintedBackground: p.display?.roleTintedBackground === true,
      nav: clampNavPosition(p.display?.nav),
      notifySound: undefined,
    },
    spawnDock: mergeSpawnDock(p.spawnDock),
    statsDock: mergeDock(p.statsDock),
    conversationDock: mergeDock(p.conversationDock),
    resourceMonitor: {
      machines: clampMonitoredMachines(p.resourceMonitor?.machines),
    },
    // Clamp to a known mode so an unknown stored value renders as `bg` (matches
    // the server's clamp on PUT).
    harnessMode: clampHarnessMode(p.harnessMode),
    whipStopPhrases: mergeWhipStopPhrases(p.whipStopPhrases),
    secretScrubEnabled: p.secretScrubEnabled !== false,
    secretScrubPatterns: mergeSecretScrubPatterns(p.secretScrubPatterns),
    secretScrubOutbound: p.secretScrubOutbound === true,
    secretScrubLocalTranscripts: p.secretScrubLocalTranscripts === true,
    sessionEmojiPrefix: p.sessionEmojiPrefix === true,
    autoResumeOnConnectionLoss: p.autoResumeOnConnectionLoss === true,
    autoFollowup: clampAutoFollowup(p.autoFollowup),
    coldHold: p.coldHold === true,
    coldHoldMinTokens: clampColdHoldMinTokens(p.coldHoldMinTokens),
    agentAnswers: clampAgentAnswers(p.agentAnswers),
    schedulesWithoutAsking: p.schedulesWithoutAsking === true,
    denyRules: clampDenyRules(p.denyRules),
    dispatchAutoArchive: p.dispatchAutoArchive !== false,
    dispatchAutoArchiveGraceSecs: clampDispatchArchiveGrace(
      p.dispatchAutoArchiveGraceSecs,
    ),
    dispatchAutoArchiveKeepProfiles: clampProfileNames(
      p.dispatchAutoArchiveKeepProfiles,
    ),
    limitResetWarnDays: clampLimitResetWarnDays(p.limitResetWarnDays),
    macros: mergeMacros(p.macros),
    plugins: {
      enabled: clampPluginsEnabled(p.plugins?.enabled),
      config: clampPluginsConfig(p.plugins?.config),
    },
    toastPosition: clampToastPosition(p.toastPosition),
    spawnMemory: storableSpawnMemory(p.spawnMemory ?? {}),
    shortcutsEnabled: p.shortcutsEnabled ?? false,
    keymap: p.keymap ?? {},
    locale: clampLocale(p.locale),
    onboarding: mergeOnboarding(p.onboarding),
    voice: mergeVoice(p.voice),
    notifications: mergeNotifications(p.notifications, p.display?.notifySound),
  };
}

// Coerce a stored whipStopPhrases value into the UI shape: clamp mode,
// keep only string phrases, coerce guidance to a string. The server drops a
// default block, so an absent value renders as the default.
function mergeWhipStopPhrases(
  v: Partial<WhipStopPhrases> | undefined,
): WhipStopPhrases {
  const raw = (v ?? {}) as Partial<WhipStopPhrases>;
  return {
    mode: clampWhipMode(raw.mode),
    phrases: Array.isArray(raw.phrases)
      ? raw.phrases.filter((p) => typeof p === "string")
      : [],
    guidance: typeof raw.guidance === "string" ? raw.guidance : "",
  };
}

// Coerce a stored secretScrubPatterns value into the UI shape: keep
// only well-formed `{ name, regex, enabled }` entries with a non-empty regex.
function mergeSecretScrubPatterns(v: unknown): SecretScrubPattern[] {
  if (!Array.isArray(v)) return [];
  return v
    .filter((e): e is Record<string, unknown> => !!e && typeof e === "object")
    .map((e) => ({
      name: typeof e.name === "string" ? e.name : "",
      regex: typeof e.regex === "string" ? e.regex : "",
      enabled: e.enabled !== false,
    }))
    .filter((e) => e.regex.trim().length > 0);
}

const optStr = (v: unknown): string | null =>
  typeof v === "string" && v.trim() ? v.trim() : null;

// Coerce a stored macros block into the UI shape: enabled only when literally
// true, and only items with an id, a title and a prompt survive.
function mergeMacros(v: unknown): MacrosSettings {
  const raw = (v ?? {}) as Partial<MacrosSettings>;
  const items = Array.isArray(raw.items)
    ? (raw.items as unknown[])
        .filter(
          (e): e is Record<string, unknown> => !!e && typeof e === "object",
        )
        .map((e): MacroSpec => ({
          id: typeof e.id === "string" ? e.id : "",
          title: typeof e.title === "string" ? e.title.trim() : "",
          prompt: typeof e.prompt === "string" ? e.prompt : "",
          adapter: optStr(e.adapter) ?? "claude-code",
          machine_id: optStr(e.machine_id),
          working_dir: optStr(e.working_dir),
          model: optStr(e.model),
          effort: optStr(e.effort),
          pool_id: optStr(e.pool_id),
          permission_mode: optStr(e.permission_mode),
          confirm: e.confirm !== false,
        }))
        .filter((e) => e.id && e.title && e.prompt.trim())
    : [];
  return { enabled: raw.enabled === true, items };
}

/** How long after a failed read the settings are read again. */
const RELOAD_FIRST_MS = 5_000;
const RELOAD_LAST_MS = 60_000;

function snapshot(state: object): Record<string, unknown> {
  return JSON.parse(JSON.stringify(state)) as Record<string, unknown>;
}

class Settings {
  state = $state<SettingsState>(mergeDefaults(null));

  private saveTimer: ReturnType<typeof setTimeout> | null = null;
  private loading: Promise<void> | null = null;
  private edits = 0;
  /** Goes up at every sign-out: an answer asked for before it is not for the
   *  person signed in now. */
  private person = 0;
  /** The server row this tab last read or wrote, and what it held then. */
  private revision: string | undefined;
  private base: Record<string, unknown> | null = null;
  /** The server's copy was read here. Until then `base` is the cached copy this
   *  page started with, and nothing is saved over a row nobody has seen. */
  private read = false;
  /** What was sent when the server refused a value in it. */
  private refused: Record<string, unknown> | null = null;
  private retryIn = RELOAD_FIRST_MS;
  private reload: ReturnType<typeof setTimeout> | null = null;
  // Save indicator for the Settings screen: `pending` while a debounced PUT is
  // queued or in flight, `saved` once the server acknowledged it (with the
  // time), `error` when the PUT failed (the local cache still holds the value).
  saveStatus = $state<"idle" | "pending" | "saved" | "error">("idle");
  savedAt = $state<number | null>(null);
  /** The server's message when a save was rejected (4xx). Null for network /
   *  5xx failures, where the value is still cached locally and will retry. */
  saveError = $state<string | null>(null);

  constructor() {
    if (browser) {
      // Synchronous seed from the localStorage cache for instant paint (also the
      // offline fallback). Tolerate corrupt/blocked storage — never throw during
      // module init (which would blank the whole UI).
      try {
        const raw = localStorage.getItem(KEY);
        if (raw)
          this.state = mergeDefaults(JSON.parse(raw) as Partial<SettingsState>);
      } catch {
        this.state = mergeDefaults(null);
      }
      this.base = this.openBase() ?? snapshot(this.state);
      backendHealth.onRecover(() => this.resync());
      auth.onSignOut(() => this.forget());
      notify.applyPersisted(this.state.display.notifyEnabled, this.state.notifications.sound);
      const flush = () => this.flush();
      window.addEventListener("pagehide", flush);
      window.addEventListener("focus", () => this.resync());
      // Mobile browsers may never fire `pagehide` before killing the tab.
      document.addEventListener("visibilitychange", () => {
        if (document.visibilityState === "hidden") flush();
        else this.resync();
      });
    }
  }

  /** Changes of an earlier page that was closed before it had read the server's
   *  copy: they are still to be saved, on top of it. */
  private openBase(): Record<string, unknown> | null {
    try {
      const raw = localStorage.getItem(OPEN_KEY);
      if (!raw) return null;
      const base = snapshot(mergeDefaults(JSON.parse(raw) as Partial<SettingsState>));
      this.saveStatus = "error";
      return base;
    } catch {
      return null;
    }
  }

  private keepOpen(open: boolean) {
    try {
      if (open) localStorage.setItem(OPEN_KEY, JSON.stringify(this.base));
      else localStorage.removeItem(OPEN_KEY);
    } catch {
      /* quota / blocked storage: the change lives as long as the page */
    }
  }

  /** The next person to sign in on this page starts from nothing of this one. */
  private forget() {
    if (this.saveTimer) clearTimeout(this.saveTimer);
    if (this.reload) clearTimeout(this.reload);
    this.saveTimer = this.reload = this.loading = null;
    this.person++;
    this.edits++;
    this.state = mergeDefaults(null);
    this.base = snapshot(this.state);
    this.read = false;
    this.refused = null;
    this.revision = undefined;
    this.retryIn = RELOAD_FIRST_MS;
    this.saveStatus = "idle";
    this.savedAt = null;
    this.saveError = null;
  }

  /** Pull the server copy once auth is known, merge it over the
   *  defaults, and refresh the cache. Tolerates failure (401/offline) by
   *  keeping the cached/default state and trying again later. Safe to call
   *  repeatedly; runs once. */
  load(): Promise<void> {
    if (!browser || !auth.isAuthed) return Promise.resolve();
    if (!this.loading && this.unsaved) {
      this.loading = Promise.resolve();
      this.scheduleSave();
    }
    this.loading ??= this.fetchServerCopy(this.edits);
    return this.loading;
  }

  /** A change that could not be saved and was not refused either. */
  private get unsaved(): boolean {
    return this.saveStatus === "error" && this.saveError === null;
  }

  /** A save PUTs the whole blob, so a tab still holding what it loaded earlier
   *  would write that back over another tab's changes. Coming back to a tab
   *  re-reads the server copy, unless this tab has a write of its own pending. */
  resync() {
    if (!auth.isAuthed || !this.loading) return;
    // A change that could not be saved goes first: the server's copy lacks it.
    if (this.unsaved) this.scheduleSave();
    else if (this.saveStatus !== "pending") void this.fetchServerCopy(this.edits);
  }

  private catchUpLater() {
    if (this.read || this.reload) return;
    this.reload = setTimeout(() => {
      this.reload = null;
      if (!this.read) this.resync();
    }, this.retryIn);
    this.retryIn = Math.min(this.retryIn * 2, RELOAD_LAST_MS);
  }

  /** `edits` is how many changes this page had made when it asked: one made
   *  since is saved on top of the server's copy instead. */
  private async fetchServerCopy(edits: number): Promise<void> {
    try {
      const payload = await api.get<SettingsPayload>("/settings");
      if (edits !== this.edits || this.saveStatus === "pending") return;
      const same = this.read && payload.revision && payload.revision === this.revision;
      // What the server refused is still here, and would be refused again with every save.
      if (same && this.saveError === null) return;
      this.adopt(payload);
      if (this.saveError !== null) this.saveStatus = "idle";
      this.saveError = null;
    } catch {
      // 401 / offline / decode error — keep the cached or default state.
      if (auth.isAuthed) this.catchUpLater();
    }
  }

  private adopt(payload: SettingsPayload) {
    this.state = mergeDefaults(payload.data as Partial<SettingsState> | null);
    this.agree(payload.revision);
    this.writeCache();
    this.applyDisplay();
    if (this.state.locale) localeStore.set(this.state.locale);
  }

  /** What these settings were before each change, newest first. */
  history(): Promise<SettingsHistory> {
    return api.get<SettingsHistory>("/settings/history");
  }

  /** Put an earlier version back. A change made while it is on its way is saved
   *  on top of it. */
  async restore(id: number): Promise<void> {
    const edits = this.edits;
    const payload = await api.post<SettingsPayload>(`/settings/history/${id}/restore`);
    if (edits === this.edits) this.adopt(payload);
  }

  private writeCache() {
    if (browser) {
      try {
        localStorage.setItem(KEY, JSON.stringify(this.state));
      } catch {
        /* quota / blocked storage — the in-memory state still holds it */
      }
    }
  }

  private agree(revision: string | undefined) {
    this.read = true;
    this.revision = revision;
    this.base = snapshot(this.state);
    this.refused = null;
    this.keepOpen(false);
  }

  /** The changes made since the refused save, without what was refused. */
  private sinceRefusal(now: Record<string, unknown>): Record<string, unknown> | null {
    if (!this.refused || !this.base) return null;
    const newer = mergeEdits(this.refused, now, this.base) as Record<string, unknown>;
    const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
    return same(newer, this.base) || same(newer, now) ? null : newer;
  }

  /** `sent` was saved without the refused value: the page lets go of it, unless
   *  something was changed meanwhile. */
  private letGoOfRefused(whole: Record<string, unknown>, sent: Record<string, unknown>) {
    if (JSON.stringify(snapshot(this.state)) !== JSON.stringify(whole)) return;
    this.refused = null;
    this.state = mergeDefaults(sent as Partial<SettingsState>);
    this.writeCache();
    this.applyDisplay();
  }

  /** Another tab saved since this one read, or this one never read: put this
   *  tab's own changes on top of the server's copy. False when the person who
   *  made them signed out meanwhile. */
  private async rebase(): Promise<boolean> {
    const person = this.person;
    const payload = await api.get<SettingsPayload>("/settings");
    if (person !== this.person) return false;
    const server = snapshot(
      mergeDefaults(payload.data as Partial<SettingsState> | null),
    );
    const merged = mergeEdits(this.base ?? {}, snapshot(this.state), server);
    this.state = mergeDefaults(merged as Partial<SettingsState>);
    this.read = true;
    this.revision = payload.revision;
    this.base = server;
    this.keepOpen(true);
    this.writeCache();
    this.applyDisplay();
    return true;
  }

  private saveOnServerCopy(keepalive: boolean) {
    const person = this.person;
    void this.rebase()
      .then((mine) => {
        if (mine) this.sendSave(keepalive, true);
      })
      .catch((err: unknown) => {
        if (this.saveTimer || person !== this.person) return;
        this.saveStatus = "error";
        this.saveError = saveErrorMessage(err);
        this.catchUpLater();
      });
  }

  /** The server refuses a save whole. `newer`: once more, without the value it
   *  refused before. */
  private sendSave(keepalive = false, rebased = false, newer: Record<string, unknown> | null = null) {
    if (!this.read) {
      this.saveOnServerCopy(keepalive);
      return;
    }
    const person = this.person;
    const whole = snapshot(this.state);
    const sent = newer ?? whole;
    const body: SettingsPayload = {
      version: CURRENT_VERSION,
      data: sent as SettingsPayload["data"],
      revision: this.revision,
    };
    // Fire-and-forget; the cache already holds the value if the PUT drops.
    void api
      .put<SettingsPayload | undefined>("/settings", body, keepalive ? { keepalive: true } : undefined)
      .then((saved) => {
        if (person !== this.person) return;
        this.revision = saved?.revision;
        this.base = sent;
        if (newer) this.letGoOfRefused(whole, sent);
        else this.refused = null;
        this.keepOpen(false);
        // A later mutation re-armed the timer: stay pending for that one.
        if (this.saveTimer) return;
        this.saveStatus = "saved";
        this.savedAt = Date.now();
        this.saveError = null;
      })
      .catch((e: unknown) => {
        if (person !== this.person) return;
        if (e instanceof ApiError && (e.status === 409 || e.status === 428) && !rebased) {
          this.saveOnServerCopy(keepalive);
          return;
        }
        if (this.saveTimer) return;
        const why = saveErrorMessage(e);
        if (why !== null) {
          const only = newer ? null : this.sinceRefusal(whole);
          this.refused = whole;
          if (only) {
            this.sendSave(keepalive, rebased, only);
            return;
          }
        }
        this.saveStatus = "error";
        this.saveError = why;
        if (this.saveError !== null) this.keepOpen(false);
      });
  }

  private scheduleSave() {
    if (!browser || !auth.isAuthed) return;
    if (this.saveTimer) clearTimeout(this.saveTimer);
    this.saveStatus = "pending";
    this.saveError = null;
    this.saveTimer = setTimeout(() => {
      this.saveTimer = null;
      this.sendSave();
    }, SAVE_DEBOUNCE_MS);
  }

  /** Sends a queued PUT immediately. Without this, a reload inside the debounce
   *  window leaves the value cache-only and the next server fetch overwrites it. */
  flush() {
    if (!this.saveTimer) return;
    clearTimeout(this.saveTimer);
    this.saveTimer = null;
    this.sendSave(true);
  }

  /** Persist after a mutation: cache immediately, debounce the server PUT. */
  private persist() {
    this.edits++;
    if (!this.read) this.keepOpen(true);
    this.writeCache();
    this.scheduleSave();
  }

  private put<K extends keyof SettingsState>(key: K, value: SettingsState[K]) {
    this.state[key] = value;
    this.persist();
  }

  // Section setters — replace a whole group (or a subset of its fields) and
  // persist. Components mutate via these so every write goes through the cache +
  // debounced save path.
  setSessionList(patch: Partial<SessionListSettings>) {
    this.put("sessionList", { ...this.state.sessionList, ...patch });
  }

  get voice(): VoiceSettings {
    return this.state.voice;
  }

  setVoice(patch: Partial<VoiceSettings>) {
    this.put("voice", mergeVoice({ ...this.state.voice, ...patch }));
  }

  /** The speed the default voice had becomes the speed of all, those of other
   *  voices go. */
  settleSpeeds(defaultVoice: string) {
    const { speeds, ...voice } = this.state.voice;
    if (!speeds) return;
    this.state.voice = { ...voice, speed: speeds[defaultVoice] ?? voice.speed };
    this.persist();
  }

  /** Column width of the session list, clamped on read so a blob written by a
   *  newer/older build can never feed a bogus length to the Container. */
  get sessionListWidth(): SessionListWidth {
    return clampSessionListWidth(this.state.sessionList.width);
  }

  /** Whether session rows spell the account name out instead of the key glyph. */
  get accountNames(): boolean {
    return this.state.sessionList.accountNames === true;
  }
  // Docked spawn panel: on/off and which edge it pins to.
  setSpawnDock(patch: Partial<SpawnDockSettings>) {
    this.put("spawnDock", { ...this.state.spawnDock, ...patch });
  }

  get spawnDock(): SpawnDockSettings {
    return mergeSpawnDock(this.state.spawnDock);
  }

  // Docked stats panel: on/off and which edge it pins to.
  /** Machines the header resource gauge shows, in the order they were ticked. */
  get monitoredMachines(): string[] {
    return clampMonitoredMachines(this.state.resourceMonitor?.machines);
  }

  setMonitoredMachine(machineId: string, on: boolean) {
    const cur = this.monitoredMachines;
    const next = on
      ? cur.includes(machineId)
        ? cur
        : [...cur, machineId]
      : cur.filter((id) => id !== machineId);
    if (next.length === cur.length && next.every((id, i) => id === cur[i]))
      return;
    this.put("resourceMonitor", { machines: next });
  }

  setStatsDock(patch: Partial<StatsDockSettings>) {
    this.put("statsDock", { ...this.state.statsDock, ...patch });
  }

  get statsDock(): StatsDockSettings {
    return mergeDock(this.state.statsDock);
  }

  // Docked conversation: on/off, which edge it pins to and its dragged width.
  setConversationDock(patch: Partial<ConversationDockSettings>) {
    this.put("conversationDock", { ...this.state.conversationDock, ...patch });
  }

  get conversationDock(): ConversationDockSettings {
    return mergeDock(this.state.conversationDock);
  }

  setDisplay(patch: Partial<DisplaySettings>) {
    this.put("display", { ...this.state.display, ...patch });
  }

  // Display drivers routed through the blob so theme/font/notify round-trip
  // across devices: every surface (header + settings panel) mutates the runtime
  // singleton AND records the value here, and `load()` replays the blob back
  // into the singletons via `applyDisplay`.
  /** A picker choice: `auto`, or a theme id (which also becomes the memory of
   *  its light/dark slot). The store's `onchange` mirrors it into the blob. */
  setTheme(choice: string) {
    theme.choose(choice);
  }

  setFontScaleLevel(levelId: string) {
    fontScale.set(levelId);
    this.setDisplay({ fontScale: fontScale.current });
  }

  setNotifySound(on: boolean) {
    notify.setSound(on);
    this.setNotifications({ sound: notify.sound });
  }

  setNotifications(patch: Partial<NotificationSettings>) {
    this.put("notifications", mergeNotifications({ ...this.state.notifications, ...patch }));
  }

  setNotificationChannel(channel: string, enabled: boolean) {
    this.put("notifications", withChannel(this.state.notifications, channel, enabled));
  }

  setNotificationStage(kind: string, channel: string, stage: NotificationStage) {
    const next = withStage(this.state.notifications, kind, channel, stage);
    this.put("notifications", mergeNotifications(next));
  }

  /** `display.notifyEnabled` is the one stored value: every toggle goes
   *  through here, and only a granted permission stores `true`. */
  async setNotifyEnabled(on: boolean): Promise<boolean> {
    if (on) {
      const ok = await notify.enable();
      this.setDisplay({ notifyEnabled: ok });
      return ok;
    }
    notify.disable();
    this.setDisplay({ notifyEnabled: false });
    return true;
  }

  get notifyEnabled(): boolean {
    return this.state.display.notifyEnabled && notify.enabled;
  }

  private applyDisplay() {
    const d = this.state.display;
    theme.hydrate(preferenceFrom(d, theme.slotOf));
    fontScale.set(nearestLevel(d.fontScale));
    notify.applyPersisted(d.notifyEnabled, this.state.notifications.sound);
  }

  // Claude harness mode. Persisted top-level so it serializes as
  // `data.harnessMode`; the server clamps unknown values on PUT and pushes a
  // fresh Reconcile to the user's connected daemons within ~1s.
  setHarnessMode(mode: HarnessMode) {
    this.put("harnessMode", clampHarnessMode(mode));
  }

  get harnessMode(): HarnessMode {
    return clampHarnessMode(this.state.harnessMode);
  }

  // Whip stall-phrase override. Persisted top-level; the server clamps
  // (trim/lowercase/dedupe/cap) and serves it to the whip Stop hook on next spawn.
  setWhipStopPhrases(patch: Partial<WhipStopPhrases>) {
    this.put("whipStopPhrases", { ...this.state.whipStopPhrases, ...patch });
  }

  get whipStopPhrases(): WhipStopPhrases {
    return this.state.whipStopPhrases;
  }

  // Secret redaction. The server validates each regex on PUT and syncs
  // the effective list to the daemon via Reconcile.
  setSecretScrubEnabled(on: boolean) {
    this.put("secretScrubEnabled", on);
  }

  setSecretScrubPatterns(patterns: SecretScrubPattern[]) {
    this.put("secretScrubPatterns", patterns);
  }

  get secretScrubEnabled(): boolean {
    return this.state.secretScrubEnabled;
  }

  get secretScrubPatterns(): SecretScrubPattern[] {
    return this.state.secretScrubPatterns;
  }

  setSecretScrubOutbound(on: boolean) {
    this.put("secretScrubOutbound", on);
  }

  get secretScrubOutbound(): boolean {
    return this.state.secretScrubOutbound;
  }

  setSecretScrubLocalTranscripts(on: boolean) {
    this.put("secretScrubLocalTranscripts", on);
  }

  get secretScrubLocalTranscripts(): boolean {
    return this.state.secretScrubLocalTranscripts;
  }

  // Emoji prefix on agent-generated session names. Applied server-side when
  // the name lands, so it shows up everywhere the name does (list, cards,
  // notifications), not just in this browser.
  setSessionEmojiPrefix(on: boolean) {
    this.put("sessionEmojiPrefix", on);
  }

  get sessionEmojiPrefix(): boolean {
    return this.state.sessionEmojiPrefix;
  }

  setAutoResumeOnConnectionLoss(on: boolean) {
    this.put("autoResumeOnConnectionLoss", on);
  }
  get autoResumeOnConnectionLoss(): boolean {
    return this.state.autoResumeOnConnectionLoss;
  }

  get autoFollowup(): AutoFollowupSetting {
    return this.state.autoFollowup;
  }
  setAutoFollowup(patch: Partial<AutoFollowupSetting>) {
    this.put("autoFollowup", clampAutoFollowup({ ...this.state.autoFollowup, ...patch }));
  }

  get coldHold(): boolean {
    return this.state.coldHold;
  }
  setColdHold(on: boolean) {
    this.put("coldHold", on);
  }
  get coldHoldMinTokens(): number {
    return this.state.coldHoldMinTokens;
  }
  setColdHoldMinTokens(tokens: number) {
    this.put("coldHoldMinTokens", clampColdHoldMinTokens(tokens));
  }

  get schedulesWithoutAsking(): boolean {
    return this.state.schedulesWithoutAsking;
  }
  setSchedulesWithoutAsking(on: boolean) {
    this.put("schedulesWithoutAsking", on);
  }

  get agentAnswers(): AgentAnswers {
    return this.state.agentAnswers;
  }
  setAgentAnswers(patch: Partial<AgentAnswers>) {
    this.put("agentAnswers", clampAgentAnswers({ ...this.state.agentAnswers, ...patch }));
  }

  get denyRules(): DenyRule[] {
    return this.state.denyRules;
  }
  setDenyRules(rules: DenyRule[]) {
    this.put("denyRules", rules);
  }

  setDispatchAutoArchive(on: boolean) {
    this.put("dispatchAutoArchive", on);
  }
  get dispatchAutoArchive(): boolean {
    return this.state.dispatchAutoArchive;
  }

  setDispatchAutoArchiveGraceSecs(secs: number) {
    this.put("dispatchAutoArchiveGraceSecs", clampDispatchArchiveGrace(secs));
  }
  get dispatchAutoArchiveGraceSecs(): number {
    return this.state.dispatchAutoArchiveGraceSecs;
  }

  setDispatchAutoArchiveKeepProfiles(names: string[]) {
    this.put("dispatchAutoArchiveKeepProfiles", clampProfileNames(names));
  }
  get dispatchAutoArchiveKeepProfiles(): string[] {
    return this.state.dispatchAutoArchiveKeepProfiles;
  }

  setLimitResetWarnDays(days: number) {
    this.put("limitResetWarnDays", clampLimitResetWarnDays(days));
  }
  get limitResetWarnDays(): number {
    return this.state.limitResetWarnDays;
  }

  get pluginsEnabled(): Record<string, boolean> {
    return this.state.plugins.enabled;
  }
  pluginConfig(id: string): Record<string, string> {
    return this.state.plugins.config[id] ?? {};
  }
  setPluginConfig(id: string, key: string, value: string) {
    const cfg = { ...this.pluginConfig(id) };
    if (value === "") delete cfg[key];
    else cfg[key] = value;
    const config = { ...this.state.plugins.config };
    if (Object.keys(cfg).length) config[id] = cfg;
    else delete config[id];
    this.put("plugins", { ...this.state.plugins, config });
  }
  setPluginEnabled(id: string, on: boolean) {
    this.put("plugins", {
      ...this.state.plugins,
      enabled: { ...this.state.plugins.enabled, [id]: on },
    });
  }

  get macrosEnabled(): boolean {
    return this.state.macros.enabled;
  }
  setMacrosEnabled(on: boolean) {
    this.put("macros", { ...this.state.macros, enabled: on });
  }
  get macros(): MacroSpec[] {
    return this.state.macros.items;
  }
  /** Replace the whole list (add, edit, delete, reorder all go through here). */
  setMacros(items: MacroSpec[]) {
    this.put("macros", { ...this.state.macros, items });
  }

  // Horizontal placement of the toast stack. Clamped on read so a blob written
  // by another build can never feed the Toaster an unknown `position`.
  setToastPosition(pos: ToastPosition) {
    this.put("toastPosition", pos);
  }

  get toastPosition(): ToastPosition {
    return clampToastPosition(this.state.toastPosition);
  }

  // Spawn memory: write on spawn submit, recall on machine/cwd (or
  // dispatcher/repo) change in the spawn modal. Keys come from spawnMemory.ts.
  rememberSpawn(key: string, entry: Omit<SpawnMemoryEntry, "at">) {
    const stamped = { ...entry, at: Date.now() };
    this.put("spawnMemory", putSpawnMemory(this.state.spawnMemory, key, stamped));
  }

  recallSpawn(key: string): SpawnMemoryEntry | null {
    return this.state.spawnMemory[key] ?? null;
  }

  /** The working dir most recently spawned on `machineId`, to pre-fill the cwd
   *  (which then keys the full recall). */
  lastDirFor(machineId: string): string | null {
    return latestDirFor(this.state.spawnMemory, machineId);
  }

  /** The machine's most recent entry regardless of dir, used when the picked
   *  cwd has no memory of its own. */
  lastEntryFor(machineId: string): SpawnMemoryEntry | null {
    return latestEntryFor(this.state.spawnMemory, machineId);
  }

  // UI language. Drives the Paraglide runtime immediately and persists
  // top-level as `data.locale` (server clamps to en|fr|null). `null` = auto.
  setLocale(next: Locale | null) {
    this.state.locale = clampLocale(next);
    if (this.state.locale) localeStore.set(this.state.locale);
    this.persist();
  }

  get locale(): Locale | null {
    return this.state.locale;
  }

  setNav(nav: NavPosition) {
    this.setDisplay({ nav: clampNavPosition(nav) });
  }

  get nav(): NavPosition {
    return clampNavPosition(this.state.display.nav);
  }

  // Guided-tour state, read and written by the journey runtime's storage
  // adapter (journey.ts). Kept opaque here: the runtime owns the shape.
  get onboarding(): OnboardingSettings {
    return mergeOnboarding(this.state.onboarding);
  }

  setOnboarding(patch: Partial<OnboardingSettings>) {
    const current = this.onboarding;
    const next = { ...current, ...patch };
    if (patch.progress !== undefined && patch.stepProgress === undefined) {
      next.stepProgress = ratchetStepProgress(
        current.stepProgress,
        patch.progress,
      );
    }
    this.put("onboarding", next);
  }

  toggleArchiveShortcut() {
    this.setDisplay({ archiveShortcut: !this.state.display.archiveShortcut });
  }

  // Convenience reader for the most-used toggle (keeps call sites terse).
  get archiveShortcut(): boolean {
    return this.state.display.archiveShortcut;
  }

  get archiveDoneButton(): boolean {
    return this.state.display.archiveDoneButton;
  }

  setArchiveDoneButton(on: boolean) {
    this.setDisplay({ archiveDoneButton: on });
  }

  get pinFirstMessage(): boolean {
    return this.state.display.pinFirstMessage;
  }

  setPinFirstMessage(on: boolean) {
    this.setDisplay({ pinFirstMessage: on });
  }

  get followupWhenCold(): FollowupWhenCold {
    return clampFollowupWhenCold(this.state.display.coldFollowup);
  }

  setFollowupWhenCold(v: FollowupWhenCold) {
    this.setDisplay({ coldFollowup: v });
  }

  get preferFollowupOverFork(): boolean {
    return this.state.display.preferFollowupOverFork === true;
  }

  setPreferFollowupOverFork(on: boolean) {
    this.setDisplay({ preferFollowupOverFork: on });
  }

  get roleTintedBackground(): boolean {
    return this.state.display.roleTintedBackground;
  }

  setRoleTintedBackground(on: boolean) {
    this.setDisplay({ roleTintedBackground: on });
  }
}

export const settings = new Settings();

theme.onchange = (pref) =>
  settings.setDisplay({
    theme: theme.resolved,
    themeMode: pref.mode,
    lightTheme: pref.light,
    darkTheme: pref.dark,
  });
