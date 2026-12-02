import { createQuery, useQueryClient } from "@tanstack/svelte-query";
import { endpoints } from "./endpoints";

/** Mirrors the server's `inbox::store::Event`, which has no generated binding. */
export interface InboxEvent {
  id: string;
  lane_id: string;
  lane_key: string;
  source: string;
  source_id: string | null;
  body: string;
  payload: Record<string, unknown> | null;
  status: "pending" | "claimed" | "delivered" | "cancelled" | "dead";
  not_before: string;
  expires_at: string | null;
  attempts: number;
  last_error: string | null;
  batch_id: string | null;
  delivered_session_id: string | null;
  delivered_as: string | null;
  created_at: string;
  delivered_at: string | null;
}

const key = ["inbox", "events"] as const;

export const useInboxEvents = (enabled: () => boolean = () => true) =>
  createQuery(() => ({
    queryKey: key,
    queryFn: endpoints.inboxEvents,
    enabled: enabled(),
    refetchInterval: 15_000,
  }));

function useInboxAction(run: (id: string) => Promise<void>) {
  const qc = useQueryClient();
  return async (id: string) => {
    try {
      await run(id);
    } finally {
      await qc.invalidateQueries({ queryKey: key });
    }
  };
}

export const useCancelInboxEvent = () =>
  useInboxAction(endpoints.cancelInboxEvent);

export const useRetryInboxEvent = () =>
  useInboxAction(endpoints.retryInboxEvent);
