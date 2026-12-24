import { createQuery, useQueryClient } from "@tanstack/svelte-query";
import type { ContextItem } from "@bindings/ContextItem";
import type { ContextItemSpec } from "@bindings/ContextItemSpec";
import type { AttachContextResponse } from "@bindings/AttachContextResponse";
import type { ResolvedContextResponse } from "@bindings/ResolvedContextResponse";
import type { SessionContextResponse } from "@bindings/SessionContextResponse";
import type { BulkContextUpdate } from "@bindings/BulkContextUpdate";
import type { BulkContextOutcome } from "@bindings/BulkContextOutcome";
import type { AttachedContextRef } from "@bindings/AttachedContextRef";
import type { SavedContextItem } from "@bindings/SavedContextItem";
import type { SettlePendingRequest } from "@bindings/SettlePendingRequest";
import type { ContextRevision } from "@bindings/ContextRevision";
import type { MachineGroup } from "@bindings/MachineGroup";
import type { MachineGroupSpec } from "@bindings/MachineGroupSpec";
import { endpoints } from "./endpoints";
import { qk } from "./keys";
import { hasFeature } from "#lib/features.svelte.ts";
import { waiting } from "#lib/waiting.svelte.ts";
import { toasts } from "#lib/toast.svelte.ts";
import { m } from "#lib/paraglide/messages.js";

const list = <T>(v: unknown): T[] => (Array.isArray(v) ? v : []);
const field = (v: unknown, key: string): unknown =>
  v && typeof v === "object" ? (v as Record<string, unknown>)[key] : undefined;

/** The item as the user saw it, so the server refuses to settle a proposal
 * that changed since. */
export const renderedAs = (
  item: Pick<ContextItem, "version" | "updated_at">,
): SettlePendingRequest => ({ version: item.version, updated_at: item.updated_at });

/** A server that predates these endpoints answers 404 or another shape; the
 * drawer and spawn modal must still render, so every body is coerced. */
export const asItems = (v: unknown): ContextItem[] =>
  list<ContextItem>(v)
    .filter((i) => !!i && typeof i === "object")
    .map((i) => ({ ...i, tags: list<string>(i.tags) }));
export const asResolved = (v: unknown): ResolvedContextResponse => ({
  rules: asItems(field(v, "rules")),
  memories: asItems(field(v, "memories")),
  dropped: list(field(v, "dropped")),
  total_bytes: Number(field(v, "total_bytes") ?? 0),
  max_bytes: Number(field(v, "max_bytes") ?? 0),
});
export const asSessionContext = (v: unknown): SessionContextResponse => ({
  rules: list(field(v, "rules")),
  memories: list(field(v, "memories")),
  dropped: list(field(v, "dropped")),
});
/** The owner's current version of an item a session received, when it has
 * moved past the one delivered. */
export const newerVersion = (
  delivered: AttachedContextRef,
  items: readonly ContextItem[] | undefined,
): number | null => {
  const now = items?.find((i) => i.id === delivered.id)?.version;
  return now !== undefined && now > delivered.version ? now : null;
};
export const asAttached = (v: unknown): AttachContextResponse => ({
  attached: list(field(v, "attached")),
  unknown: list(field(v, "unknown")),
});

export const asRevisions = (v: unknown): ContextRevision[] =>
  list<ContextRevision>(v)
    .filter((r) => !!r && typeof r === "object" && typeof r.version === "number" && !!r.spec)
    .sort((a, b) => b.version - a.version);
export const asGroups = (v: unknown): MachineGroup[] =>
  list<MachineGroup>(v)
    .filter((g) => !!g && typeof g === "object" && typeof g.id === "string")
    .map((g) => ({ ...g, machine_ids: list<string>(g.machine_ids) }))
    .sort((a, b) => a.name.localeCompare(b.name));

/** `group_machines` is the server's reading of `groups`; it is never written back. */
export const writableSpec = (spec: ContextItemSpec): ContextItemSpec => {
  const { group_machines: _resolved, ...match } = spec.match;
  return { ...spec, match };
};

export const useContextItems = (
  enabled: () => boolean = () => true,
  everyone: () => boolean = () => false,
) =>
  createQuery(() => {
    const all = everyone();
    return {
      queryKey: all ? qk.contextEveryone : qk.context,
      queryFn: async () => asItems(await endpoints.contextItems(all)),
      enabled: enabled() && hasFeature("context"),
    };
  });

export const useContextRevisions = (id: () => string | null) =>
  createQuery(() => ({
    queryKey: qk.contextRevisions(id() ?? ""),
    queryFn: async () => asRevisions(await endpoints.contextRevisions(id() ?? "")),
    enabled: !!id() && hasFeature("context"),
    retry: false,
  }));

export const useMachineGroups = (enabled: () => boolean = () => true) =>
  createQuery(() => ({
    queryKey: qk.contextGroups,
    queryFn: async () => asGroups(await endpoints.machineGroups()),
    enabled: enabled() && hasFeature("context"),
    retry: false,
  }));

export function useMachineGroupActions() {
  const qc = useQueryClient();
  const invalidate = () => qc.invalidateQueries({ queryKey: qk.context });
  return {
    create: async (spec: MachineGroupSpec): Promise<MachineGroup> => {
      const group = await endpoints.createMachineGroup(spec);
      await invalidate();
      return group;
    },
    update: async (id: string, spec: MachineGroupSpec): Promise<MachineGroup> => {
      const group = await endpoints.updateMachineGroup(id, spec);
      await invalidate();
      return group;
    },
    remove: async (id: string): Promise<void> => {
      await endpoints.deleteMachineGroup(id);
      await invalidate();
    },
  };
}

export interface ContextCoords {
  machine_id?: string;
  working_dir?: string;
  /** Label ids. */
  labels?: string[];
  adapter?: string;
  /** Resolve as a worker the caller dispatches, on no machine. */
  dispatch?: boolean;
  dispatcher?: string;
  profile?: string;
}

export function resolveParams(c: ContextCoords): Record<string, string> {
  const out: Record<string, string> = {};
  if (c.dispatch) {
    out.dispatch = "true";
    if (c.dispatcher?.trim()) out.dispatcher = c.dispatcher.trim();
    if (c.profile?.trim()) out.profile = c.profile.trim();
  } else if (c.machine_id) out.machine_id = c.machine_id;
  if (c.working_dir?.trim()) out.working_dir = c.working_dir.trim();
  if (c.labels?.length) out.labels = [...c.labels].sort().join(",");
  if (c.adapter) out.adapter = c.adapter;
  return out;
}

export const useResolvedContext = (
  coords: () => ContextCoords,
  enabled: () => boolean = () => true,
) =>
  createQuery(() => {
    const params = resolveParams(coords());
    return {
      queryKey: qk.contextResolve(params),
      queryFn: async () => asResolved(await endpoints.resolveContext(params)),
      retry: false,
      enabled:
        enabled() &&
        (!!params.machine_id || !!params.dispatch) &&
        hasFeature("context"),
    };
  });

export const useSessionContext = (
  sessionId: () => string,
  enabled: () => boolean = () => true,
) =>
  createQuery(() => ({
    queryKey: qk.sessionContext(sessionId()),
    queryFn: async () =>
      asSessionContext(await endpoints.sessionContext(sessionId())),
    retry: false,
    enabled: enabled() && !!sessionId() && hasFeature("context"),
  }));

const kb = (bytes: number) => `${(bytes / 1024).toFixed(1)} KB`;

/** Says so when a saved rule pushes others out of a session. */
function told(saved: SavedContextItem): SavedContextItem {
  const o = saved?.overflow;
  if (!o) return saved;
  const machine = o.machine ?? "";
  toasts.info(
    m.context_page_overflow({
      where: o.path
        ? m.context_page_overflow_in({ machine, path: o.path })
        : m.context_page_overflow_on({ machine }),
      total: kb(o.total_bytes),
      max: kb(o.max_bytes),
      names: o.dropped.join(", "),
    }),
  );
  return saved;
}

export function useContextActions() {
  const qc = useQueryClient();
  const invalidate = () => qc.invalidateQueries({ queryKey: qk.context });
  return {
    create: async (spec: ContextItemSpec): Promise<ContextItem> => {
      const item = told(await endpoints.createContextItem(writableSpec(spec)));
      await invalidate();
      return item;
    },
    update: async (id: string, spec: ContextItemSpec): Promise<ContextItem> => {
      const item = told(await endpoints.updateContextItem(id, { spec: writableSpec(spec) }));
      await invalidate();
      return item;
    },
    remove: async (id: string): Promise<void> => {
      await endpoints.deleteContextItem(id);
      await invalidate();
    },
    bulk: async (req: BulkContextUpdate): Promise<BulkContextOutcome[]> => {
      const res = await endpoints.bulkUpdateContext(req);
      await invalidate();
      return list<BulkContextOutcome>(field(res, "outcomes"));
    },
    approvePending: async (seen: ContextItem): Promise<ContextItem> => {
      try {
        return told(await endpoints.approveContextPending(seen.id, renderedAs(seen)));
      } finally {
        waiting.refreshSoon();
        await invalidate();
      }
    },
    rejectPending: async (seen: ContextItem): Promise<ContextItem> => {
      try {
        return await endpoints.rejectContextPending(seen.id, renderedAs(seen));
      } finally {
        waiting.refreshSoon();
        await invalidate();
      }
    },
  };
}

export function useAttachContext() {
  const qc = useQueryClient();
  return async (
    sessionId: string,
    names: string[],
  ): Promise<AttachContextResponse> => {
    const res = asAttached(
      await endpoints.attachSessionContext(sessionId, { names }),
    );
    await qc.invalidateQueries({ queryKey: qk.sessionContext(sessionId) });
    return res;
  };
}
