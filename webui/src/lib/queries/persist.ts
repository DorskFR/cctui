import type { QueryClient } from "@tanstack/svelte-query";
import type { Persister } from "@tanstack/svelte-query-persist-client";

const PERSISTED = new Set(["sessions", "conversation", "labels"]);

/** Which successful queries are written to the IndexedDB cache. Search and
 *  archive pages are one-off views, not worth restoring on reload. */
export function shouldPersistQuery(q: {
  queryKey: readonly unknown[];
  state: { status: string };
}): boolean {
  const [root, sub] = q.queryKey;
  return (
    q.state.status === "success" &&
    PERSISTED.has(root as string) &&
    !(root === "sessions" && sub === "search")
  );
}

/** Forget every cached answer, in memory and on disk, so the next account
 *  never paints from the previous one's sessions or transcripts. */
export function purgeQueryCache(
  client: QueryClient,
  persister: Pick<Persister, "removeClient">,
): Promise<void> {
  void client.cancelQueries();
  client.clear();
  return Promise.resolve(persister.removeClient()).catch(() => {});
}
