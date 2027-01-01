import { createQuery, useQueryClient } from "@tanstack/svelte-query";
import type { LentApp } from "@bindings/LentApp";
import { hasFeature } from "#lib/features.svelte.ts";
import { endpoints } from "./endpoints";
import { qk } from "./keys";

/** The user's apps that can be lent to a session, and who has each. */
export const useLending = (enabled: () => boolean) =>
  createQuery(() => ({
    queryKey: qk.lending,
    queryFn: endpoints.lending,
    enabled: enabled() && hasFeature("plugins"),
    // One that stops running says nothing.
    refetchInterval: 60_000,
    retry: false,
  }));

export type LendHere = "absent" | "silent" | "free" | "mine" | "elsewhere";

/** Who has `app` on the session's machine, seen from the session. */
export function lendHere(
  apps: LentApp[] | undefined,
  app: string,
  session: { id: string; machine_id: string } | undefined,
): LendHere {
  const place = apps?.find((p) => p.app === app && p.machine_id === session?.machine_id);
  if (!session || !place) return "absent";
  if (place.runs === false) return "silent";
  if (!place.session_id) return "free";
  return place.session_id === session.id ? "mine" : "elsewhere";
}

export function useLendActions() {
  const qc = useQueryClient();
  const then = async (done: Promise<void>) => {
    await done;
    await qc.invalidateQueries({ queryKey: qk.lending });
  };
  return {
    lend: (session: string, app: string) => then(endpoints.lend(session, app)),
    takeBack: (session: string, app: string) => then(endpoints.takeBack(session, app)),
  };
}
