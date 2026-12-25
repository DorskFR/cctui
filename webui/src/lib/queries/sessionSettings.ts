import { createQuery, useQueryClient } from "@tanstack/svelte-query";
import type { SessionSettingsRequest } from "@bindings/SessionSettingsRequest";
import { endpoints } from "./endpoints";

const settingsKey = (id: string) => ["session-settings", id] as const;

export const useSessionSettings = (id: () => string) =>
  createQuery(() => ({
    queryKey: settingsKey(id()),
    queryFn: () => endpoints.sessionSettings(id()),
    enabled: !!id(),
    retry: false,
  }));

export function useSessionSettingsActions() {
  const qc = useQueryClient();
  return {
    set: async (id: string, change: SessionSettingsRequest) => {
      const now = await endpoints.putSessionSettings(id, change);
      qc.setQueryData(settingsKey(id), now);
      return now;
    },
  };
}
