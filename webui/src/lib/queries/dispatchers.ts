import { qk } from "./keys";
import { createQuery, useQueryClient } from "@tanstack/svelte-query";
import { endpoints } from "./endpoints";
import type { RenameDispatcher } from "@bindings/RenameDispatcher";

export type { DispatcherInfo as UserDispatcher } from "@bindings/DispatcherInfo";

export type { RenameDispatcher } from "@bindings/RenameDispatcher";

export type { EnrollDispatcherResponse } from "@bindings/EnrollDispatcherResponse";

export const useDispatchers = (enabled: () => boolean) =>
  createQuery(() => ({
    queryKey: qk.dispatchers,
    queryFn: endpoints.dispatchers,
    enabled: enabled(),
    staleTime: 60_000,
  }));

export const useUserDispatchers = () =>
  createQuery(() => ({
    queryKey: qk.userDispatchers,
    queryFn: endpoints.userDispatchers,
  }));

/** Enroll / rename / remove the caller's enrolled dispatchers.
 *  Invalidates both the management list and the merged dispatch picker. */
export function useDispatcherActions() {
  const qc = useQueryClient();
  const inval = () => {
    qc.invalidateQueries({ queryKey: qk.userDispatchers });
    qc.invalidateQueries({ queryKey: qk.dispatchers });
  };
  return {
    enroll: async (body: {
      name: string;
      kind?: string;
      account?: string;
      provider?: string;
      pool?: string;
      permanent?: boolean;
    }) => {
      const r = await endpoints.enrollDispatcher(body);
      inval();
      return r;
    },
    rename: async (id: string, body: RenameDispatcher) => {
      const r = await endpoints.updateDispatcher(id, body);
      inval();
      return r;
    },
    remove: async (id: string) => {
      await endpoints.deleteDispatcher(id);
      inval();
    },
  };
}
