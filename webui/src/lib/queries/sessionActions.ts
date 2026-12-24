import { useQueryClient } from "@tanstack/svelte-query";
import { api } from "../api";
import { endpoints } from "./endpoints";
import { qk } from "./keys";
import type { SessionListItem } from "@bindings/SessionListItem";
import type { SessionListResponse } from "@bindings/SessionListResponse";
import type { DispatchRequest } from "@bindings/DispatchRequest";
import type { SpawnRequest } from "@bindings/SpawnRequest";
import type { SpawnResponse } from "@bindings/SpawnResponse";
import type { GuardStepState } from "@bindings/GuardStepState";
import type { GuardTransitionRequest } from "@bindings/GuardTransitionRequest";
import type { ForkRequest } from "@bindings/ForkRequest";
import type { Label } from "@bindings/Label";
import type { LabelOwner } from "../labels";
import type { KeepaliveState } from "@bindings/KeepaliveState";
import type { SessionKeepaliveRequest } from "@bindings/SessionKeepaliveRequest";
import { m } from "#lib/paraglide/messages.js";
import { toasts } from "../toast.svelte";
import type { BatchArchiveResponse } from "@bindings/BatchArchiveResponse";

/** Build a placeholder card for an in-flight dispatch. Mirrors the
 * fields the worker will report once its daemon registers, so the optimistic
 * card looks like the real one until the refetch reconciles it by id. */
function optimisticDispatchCard(
  id: string,
  body: DispatchRequest,
): SessionListItem {
  const p = (body.payload ?? {}) as Record<string, string>;
  return {
    id,
    parent_id: null,
    machine_id: "dispatch",
    origin: "fleet",
    // Real cwd is unknown until the worker registers; show the target repo if
    // the payload carries one, else nothing (no `dispatch:<origin>` noise).
    working_dir: p.repo ?? "",
    status: "new",
    liveness: "stale",
    attention: null,
    bucket: "working",
    token_usage: {
      tokens_in: 0,
      tokens_out: 0,
      cost_usd: 0,
      cache_read_tokens: 0,
      cache_creation_tokens: 0,
    },
    metadata: null,
    adapter_id: "claude-code",
    machine_name: "dispatch",
    machine_hue: null,
    // Lands the optimistic card straight in the Dispatched group.
    machine_kind: "dispatch",
    last_message_text: "Dispatching…",
    last_message_at: null,
    registered_at: null,
    name:
      p.name ||
      p.prompt_file ||
      (p.prompt ? p.prompt.slice(0, 40) : null) ||
      id.slice(0, 6),
    model: p.model ?? null,
    effort: p.effort ?? null,
    auto_approve: false,
    match_snippet: null,
    last_activity_at: null,
    cache_cold: false,
    estimated_burst_tokens: null,
    context_tokens: null,
    context_window: null,
    auto_followup_at: null,
    auto_followup_override: null,
    hibernated: false,
    pinned: false,
    labels: [],
    last_heartbeat: null,
    pr_links: [],
    account_name: body.account ?? null,
    unread_count: 0,
    activity_detail: null,
    last_tool_at: null,
    last_tool_name: null,
    tool_use_count: 0,
    todos: [],
    has_token_credentials: false,
    account_traffic_observed: false,
  };
}

/** Refetch every session list (active and archived). */
export function useInvalidateSessions() {
  const qc = useQueryClient();
  return () => qc.invalidateQueries({ queryKey: qk.sessionsAll });
}

export function useSessionActions() {
  const qc = useQueryClient();
  const inval = () => qc.invalidateQueries({ queryKey: qk.sessionsAll });
  const invalLabels = () => qc.invalidateQueries({ queryKey: qk.labels });
  return {
    rename: async (id: string, name: string) => {
      await api.patch<void>(`/sessions/${id}`, { name });
      inval();
    },
    // Mark a session's messages seen. The caller invalidates the list
    // itself once the seen-mark lands, so this doesn't refetch on its own.
    markSeen: async (id: string) => {
      await endpoints.markSeen(id);
    },
    // Single-row archive is a deliberate gesture on that one session, so it
    // may archive a pinned session; batches and automations never can.
    archive: async (id: string) => {
      await api.post<void>(`/sessions/${id}/archive?force=true`);
      inval();
    },
    unarchive: async (id: string) => {
      await api.post<void>(`/sessions/${id}/unarchive`);
      inval();
    },
    setAgentAnswers: async (id: string, enabled: boolean) => {
      await api.put<void>(`/sessions/${id}/agent-answers`, { enabled });
      inval();
    },
    detach: async (id: string) => {
      await api.post<void>(`/sessions/${id}/detach`);
      inval();
    },
    // Pin/unpin: pinned sessions sort to the top and are exempt
    // from auto-archive. Pinning an archived session keeps it archived.
    pin: async (id: string) => {
      await api.post<void>(`/sessions/${id}/pin`);
      inval();
    },
    unpin: async (id: string) => {
      await api.post<void>(`/sessions/${id}/unpin`);
      inval();
    },
    /** Archive once the current turn ends, or call that off. */
    setAutoArchive: async (id: string, enabled: boolean) => {
      await api.put<void>(`/sessions/${id}/auto-archive`, { enabled });
      inval();
    },
    setKeepalive: async (
      id: string,
      body: SessionKeepaliveRequest,
    ): Promise<KeepaliveState | null> => {
      const state = await api.post<KeepaliveState | null>(
        `/sessions/${id}/keepalive`,
        body,
      );
      inval();
      return state;
    },
    // Labels. `createLabel` is get-or-create by name (and recolors an
    // existing one); attach/detach wire a label to a session. Each mutation
    // refreshes the session list so the chips update in place. `owner` names
    // the session or machine the label is for: an admin, who sees every
    // user's labels, then creates it in that owner's vocabulary (a session's
    // labels always live there). The server ignores it for anyone else.
    createLabel: async (
      name: string,
      color: string,
      owner?: LabelOwner,
    ): Promise<Label> => {
      const label = await api.post<Label>("/labels", { name, color, ...owner });
      invalLabels();
      return label;
    },
    // Edit a specific label in place (rename and/or recolor) — keyed on id, so
    // unlike `createLabel` it can rename without orphaning the old name.
    updateLabel: async (
      labelId: string,
      patch: { name?: string; color?: string },
    ): Promise<Label> => {
      const label = await api.patch<Label>(`/labels/${labelId}`, patch);
      invalLabels();
      inval();
      return label;
    },
    deleteLabel: async (labelId: string) => {
      await api.del<void>(`/labels/${labelId}`);
      invalLabels();
      inval();
    },
    attachLabel: async (id: string, labelId: string) => {
      await api.post<void>(`/sessions/${id}/labels`, { label_id: labelId });
      inval();
    },
    detachLabel: async (id: string, labelId: string) => {
      await api.del<void>(`/sessions/${id}/labels/${labelId}`);
      inval();
    },
    // Batch archive/unarchive. One request, one invalidation.
    archiveMany: async (ids: string[]) => {
      if (ids.length === 0) return;
      const res = await api.post<BatchArchiveResponse>("/sessions/archive", { ids });
      const refused = res.skipped_pinned.length;
      if (refused > 0) toasts.info(m.archive_refused_pinned({ count: refused }));
      inval();
      return res;
    },
    unarchiveMany: async (ids: string[]) => {
      if (ids.length === 0) return;
      await api.post<void>("/sessions/unarchive", { ids });
      inval();
    },
    /** Stop the in-flight turn. Returns a `command_id` to await on
     *  the ws so the caller can tell whether the agent actually
     *  accepted the interrupt instead of firing-and-forgetting. */
    interrupt: async (id: string) =>
      api.post<SpawnResponse>(`/sessions/${id}/interrupt`),
    /** The session's mirrored workflow-guard step; null without a guard. */
    guardStep: async (id: string) =>
      api.get<GuardStepState | null>(`/sessions/${id}/guard`),
    /** Ask the pod's guard to move to `step` (a number or `exit`). The
     *  guard decides: await the returned `command_id` on the ws for its
     *  verdict; the new step arrives as a `guard_step_state` frame. */
    guardTransition: async (id: string, step: string) =>
      api.post<SpawnResponse>(`/sessions/${id}/guard/transition`, { step } satisfies GuardTransitionRequest),
    // In-place model/effort switch. Codex carries it on the next
    // turn/start and echoes the resolved values back via Status; claude rejects
    // it (the UI offers fork-to-change-model for claude instead). Returns a
    // `command_id` to await on the ws so the caller confirms the
    // change only once the adapter truthfully applied it.
    setModel: async (id: string, model?: string, effort?: string) => {
      const res = await api.post<SpawnResponse>(`/sessions/${id}/set-model`, {
        model: model || null,
        effort: effort || null,
      });
      inval();
      return res;
    },
    setAutoApprove: async (id: string, enabled: boolean) => {
      await api.post<void>(`/sessions/${id}/auto-approve`, { enabled });
      inval();
    },
    spawn: (body: SpawnRequest, files: File[] = []) =>
      endpoints.spawn(body, files),
    // Draft sessions: launch promotes a draft to a live spawn, discard
    // deletes it. Both refetch the roster.
    launchDraft: async (id: string, env: Record<string, string> = {}) => {
      const res = await endpoints.launchDraft(id, env);
      inval();
      return res;
    },
    scheduleDraftLaunch: async (id: string, launchAt: string) => {
      await endpoints.scheduleDraftLaunch(id, launchAt);
      inval();
    },
    cancelDraftLaunch: async (id: string) => {
      await endpoints.cancelDraftLaunch(id);
      inval();
    },
    discardDraft: async (id: string) => {
      await endpoints.discardDraft(id);
      inval();
    },
    cancelQueuedSpawn: async (id: string) => {
      await endpoints.cancelQueuedSpawn(id);
      inval();
    },
    updateDraft: async (id: string, body: SpawnRequest) => {
      const res = await endpoints.updateDraft(id, body);
      inval();
      return res;
    },
    setDraftAttachments: (id: string, files: File[]) =>
      endpoints.setDraftAttachments(id, files),
    // Fork a conversation into a new session. Optionally overrides
    // model/effort (the "fork to change model" path for claude). The new
    // session links back to the parent and registers shortly after; refetch.
    fork: async (id: string, body: ForkRequest) => {
      const res = await endpoints.fork(id, body);
      inval();
      return res;
    },
    resume: async (id: string) => {
      const res = await endpoints.resume(id);
      inval();
      return res;
    },
    // Mid-chat attachments: stage files for a running session and
    // return the staged paths the composer references under the reply.
    // The recorded names are what keeps the next paste off a colliding
    // `paste-N.txt`, so they must not stay stale for the query's staleTime.
    stageFiles: async (id: string, files: File[]) => {
      const res = await endpoints.stageFiles(id, files);
      await qc.invalidateQueries({ queryKey: qk.sessionAttachments(id) });
      return res;
    },
    // Dispatch returns synchronously (no daemon ACK / command_id), so unlike
    // spawn there's nothing to await on the ws — the worker pod registers the
    // pre-minted session_id later. We optimistically insert a placeholder card
    // keyed by the client-minted session_id so the list updates IMMEDIATELY
    //; the eventual refetch reconciles it by id (the worker pod, or
    // the server's `failed` row on a backend error, both carry the same id).
    dispatch: async (body: DispatchRequest) => {
      const key = qk.sessions(false);
      const id = body.session_id ?? crypto.randomUUID();
      if (body.session_id == null) body = { ...body, session_id: id };
      const placeholder = optimisticDispatchCard(id, body);
      qc.setQueryData<SessionListResponse>(key, (prev) => ({
        sessions: [
          placeholder,
          ...(prev?.sessions ?? []).filter((s) => s.id !== id),
        ],
        parents: prev?.parents ?? [],
        next_cursor: prev?.next_cursor ?? null,
        partial: prev?.partial ?? false,
      }));
      try {
        const res = await endpoints.dispatch(body);
        inval();
        return res;
      } catch (e) {
        // Reconcile to server truth (the row exists as `failed`); the card
        // stays visible so the user can see + retry the failed dispatch.
        inval();
        throw e;
      }
    },
  };
}
