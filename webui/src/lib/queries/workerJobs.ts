import { createQuery, useQueryClient } from "@tanstack/svelte-query";
import { api } from "../api";
import type { WorkerJobs } from "@bindings/WorkerJobs";
import {
  useDismissFailedDispatch,
  useRedispatch,
} from "./failedDispatches.ts";

const key = ["dispatch-records", "worker-jobs"] as const;

export const useWorkerJobs = () =>
  createQuery(() => ({
    queryKey: key,
    queryFn: () => api.get<WorkerJobs>("/dispatch-records/worker-jobs"),
    refetchInterval: 60_000,
  }));

/** The two answers to a lost job; each reads the list again, refused or not:
 *  a refusal means it changed under the page. */
export function useWorkerJobAnswers() {
  const qc = useQueryClient();
  const redispatch = useRedispatch();
  const dismiss = useDismissFailedDispatch();
  const then = async (answer: Promise<unknown>) => {
    try {
      await answer;
    } finally {
      await qc.invalidateQueries({ queryKey: key });
    }
  };
  return {
    runAgain: (sessionId: string) => then(redispatch(sessionId)),
    dismiss: (sessionId: string) => then(dismiss(sessionId)),
  };
}
