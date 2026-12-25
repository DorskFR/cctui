import { describe, expect, it } from "vitest";
import {
  rescrubApplyRequest,
  rescrubCategoryRows,
  rescrubHasFindings,
  rescrubIdentifierWarnings,
  rescrubIsRunning,
  rescrubLocal,
  rescrubMachineLine,
  rescrubPreview,
  rescrubProgress,
  rescrubScopeSince,
  rescrubSettleNotice,
} from "./rescrub.logic";
import type { LocalTranscriptsScan } from "@bindings/LocalTranscriptsScan";
import type { MachineTranscriptScan } from "@bindings/MachineTranscriptScan";
import type { PrivacyScanJob } from "@bindings/PrivacyScanJob";
import type { ScanCategory } from "@bindings/ScanCategory";
import type { TranscriptAuditReport } from "@bindings/TranscriptAuditReport";

const NOW = new Date("2026-09-08T12:00:00.000Z");

const category = (over: Partial<ScanCategory> = {}): ScanCategory => ({
  category: "github_token",
  count: 1,
  samples: [],
  identifier_warning: false,
  ...over,
});

const job = (over: Partial<PrivacyScanJob> = {}): PrivacyScanJob => ({
  id: "job-1",
  status: "running",
  dry_run: true,
  cancel_requested: false,
  rows_total: 100,
  rows_scanned: 20,
  rows_changed: 3,
  substitutions: 6,
  by_category: {},
  categories: [],
  error: null,
  created_at: NOW.toISOString(),
  finished_at: null,
  local_transcripts: null,
  session_ids: null,
  since: null,
  ...over,
});

describe("rescrubScopeSince", () => {
  it("leaves all history unbounded", () => {
    expect(rescrubScopeSince("all", NOW)).toBeNull();
  });

  it("maps the windowed scopes to an RFC3339 instant", () => {
    expect(rescrubScopeSince("30d", NOW)).toBe("2026-08-09T12:00:00.000Z");
    expect(rescrubScopeSince("7d", NOW)).toBe("2026-09-01T12:00:00.000Z");
  });
});

describe("rescrubPreview", () => {
  const since = "2026-09-01T12:00:00Z";
  const done = job({ status: "completed", since, session_ids: ["s-1"] });

  it("is applied with exactly what it covered", () => {
    expect(rescrubPreview(done)).toBe(done);
    expect(rescrubApplyRequest(done)).toEqual({
      dry_run: false,
      session_ids: ["s-1"],
      since,
      preview: done.id,
    });
  });

  it("is not offered while running, after an apply or without a finding", () => {
    expect(rescrubPreview(null)).toBeNull();
    expect(rescrubPreview(job())).toBeNull();
    expect(rescrubPreview({ ...done, dry_run: false })).toBeNull();
    expect(rescrubPreview({ ...done, substitutions: 0 })).toBeNull();
  });

  it("is not offered when an older server does not say what it covered", () => {
    const { since: _, ...older } = done;
    expect(rescrubPreview(older as PrivacyScanJob)).toBeNull();
  });
});

describe("rescrubCategoryRows", () => {
  it("has nothing to show before a scan", () => {
    expect(rescrubCategoryRows(null)).toEqual([]);
  });

  it("keeps the server's ordering", () => {
    const categories = [category({ category: "secret_field", count: 4 }), category()];
    expect(rescrubCategoryRows(job({ categories }))).toEqual(categories);
  });
});

describe("rescrubProgress", () => {
  it("is determinate once the estimate is known", () => {
    expect(rescrubProgress(job())).toEqual({ value: 20, max: 100 });
  });

  it("falls back to indeterminate with no estimate or an overrun", () => {
    expect(rescrubProgress(null)).toBeNull();
    expect(rescrubProgress(job({ rows_total: null }))).toBeNull();
    expect(rescrubProgress(job({ rows_total: 0 }))).toBeNull();
    expect(rescrubProgress(job({ rows_total: 10, rows_scanned: 11 }))).toBeNull();
  });
});

describe("rescrubIsRunning", () => {
  it("is true only while the job runs", () => {
    expect(rescrubIsRunning(null)).toBe(false);
    expect(rescrubIsRunning(job())).toBe(true);
    expect(rescrubIsRunning(job({ status: "completed" }))).toBe(false);
    expect(rescrubIsRunning(job({ status: "cancelled" }))).toBe(false);
  });
});

describe("rescrubIdentifierWarnings", () => {
  it("names the categories the server flagged", () => {
    const categories = [
      category({ category: "mytoken", identifier_warning: true }),
      category(),
    ];
    expect(rescrubIdentifierWarnings(job({ categories }))).toEqual(["mytoken"]);
    expect(rescrubIdentifierWarnings(null)).toEqual([]);
  });
});

describe("rescrubSettleNotice", () => {
  const applied = job({ status: "completed", dry_run: false });

  it("stays silent for a job finished before this panel mounted", () => {
    expect(rescrubSettleNotice(applied, null)).toBeNull();
    expect(rescrubSettleNotice(job({ status: "failed" }), null)).toBeNull();
  });

  it("stays silent for a different job than the one watched", () => {
    expect(rescrubSettleNotice(applied, "job-0")).toBeNull();
  });

  it("notifies a watched apply that completed", () => {
    expect(rescrubSettleNotice(applied, "job-1")).toBe("done");
  });

  it("notifies a watched job that failed", () => {
    expect(rescrubSettleNotice(job({ status: "failed" }), "job-1")).toBe("failed");
  });

  it("does not toast a watched dry run or a cancelled apply", () => {
    expect(rescrubSettleNotice(job({ status: "completed" }), "job-1")).toBeNull();
    expect(rescrubSettleNotice(job({ status: "cancelled", dry_run: false }), "job-1")).toBeNull();
  });
});

const machine = (over: Partial<MachineTranscriptScan> = {}): MachineTranscriptScan => ({
  machine_id: "m-1",
  machine_name: "laptop",
  state: "pending",
  reason: null,
  detail: null,
  report: null,
  ...over,
});

const local = (over: Partial<LocalTranscriptsScan> = {}): LocalTranscriptsScan => ({
  machines: [],
  categories: [],
  substitutions: 0,
  files_changed: 0,
  ...over,
});

describe("local transcripts", () => {
  it("is absent from a database-only job", () => {
    expect(rescrubLocal(job())).toBeNull();
    expect(rescrubLocal(null)).toBeNull();
  });

  it("counts local findings when the stored messages are clean", () => {
    expect(rescrubHasFindings(job({ substitutions: 0 }))).toBe(false);
    const withLocal = job({ substitutions: 0, local_transcripts: local({ substitutions: 2 }) });
    expect(rescrubHasFindings(withLocal)).toBe(true);
    expect(rescrubLocal(withLocal)?.substitutions).toBe(2);
  });

  const report = (over: Partial<TranscriptAuditReport> = {}): TranscriptAuditReport => ({
    dry_run: false,
    files_scanned: 40,
    files_changed: 3,
    files_read_only: 0,
    files_live: 1,
    files_busy: 0,
    files_failed: 0,
    lines_changed: 5,
    lines_unfit: 0,
    substitutions: 6,
    values_left: 0,
    open_files_unknown: false,
    by_category: { github_token: 6 },
    samples: {},
    ...over,
  });

  it("reports a scanned machine's totals", () => {
    expect(rescrubMachineLine(machine({ state: "scanned", report: report() }))).toEqual({
      kind: "scanned",
      files: 40,
      values: 6,
      changed: 3,
      dryRun: false,
      notes: [{ kind: "live", count: 1 }],
    });
  });

  it("counts only masked values and lists what stays on disk", () => {
    const left = report({
      files_changed: 0,
      substitutions: 0,
      values_left: 4,
      lines_unfit: 1,
      files_read_only: 2,
      files_live: 0,
      files_busy: 1,
    });
    const line = rescrubMachineLine(machine({ state: "scanned", report: left }));
    expect(line.kind === "scanned" && line.values).toBe(0);
    expect(line.kind === "scanned" && line.notes).toEqual([
      { kind: "left", count: 4 },
      { kind: "unfit", count: 1 },
      { kind: "read_only", count: 2 },
      { kind: "busy", count: 1 },
    ]);
  });

  it("says when a machine cannot tell which files are open", () => {
    const unknown = report({ open_files_unknown: true, files_live: 40, files_changed: 0 });
    const line = rescrubMachineLine(machine({ state: "scanned", report: unknown }));
    expect(line.kind === "scanned" && line.notes).toEqual([
      { kind: "open_unknown" },
      { kind: "live", count: 40 },
    ]);
  });

  it("never shows an unscanned machine as clean", () => {
    expect(rescrubMachineLine(machine())).toEqual({ kind: "pending" });
    expect(
      rescrubMachineLine(machine({ state: "not_scanned", reason: "offline" })),
    ).toEqual({ kind: "not_scanned", reason: "offline", detail: null });
    expect(
      rescrubMachineLine(machine({ state: "not_scanned", reason: "failed", detail: "disk" })),
    ).toEqual({ kind: "not_scanned", reason: "failed", detail: "disk" });
    expect(rescrubMachineLine(machine({ state: "scanned", report: null })).kind).toBe(
      "not_scanned",
    );
  });
});
