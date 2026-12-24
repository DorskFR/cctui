import { createQuery, useQueryClient } from "@tanstack/svelte-query";
import type { CreateProfileRequest } from "@bindings/CreateProfileRequest";
import type { SessionProfile } from "@bindings/SessionProfile";
import type { UpdateProfileRequest } from "@bindings/UpdateProfileRequest";
import { andThen } from "./andThen";
import { endpoints } from "./endpoints";
import { hasFeature } from "#lib/features.svelte.ts";

export const PROFILES_KEY = ["profiles"] as const;

/** The caller's spawn profiles (the radio list in the spawn panel). */
export const useProfiles = (enabled: () => boolean = () => true) =>
  createQuery(() => ({
    queryKey: PROFILES_KEY,
    queryFn: endpoints.profiles,
    enabled: enabled() && hasFeature("profiles"),
  }));

/** Create / adjust / delete / reorder profiles; each refreshes the list. */
export function useProfileActions() {
  const qc = useQueryClient();
  const invalidate = () => qc.invalidateQueries({ queryKey: PROFILES_KEY });
  return {
    create: (body: CreateProfileRequest) =>
      andThen(endpoints.createProfile(body), invalidate),
    update: (
      id: string,
      body: UpdateProfileRequest,
    ) =>
      andThen(endpoints.updateProfile(id, body), invalidate),
    remove: (id: string) =>
      andThen(endpoints.deleteProfile(id), invalidate),
    reorder: async (ids: string[]): Promise<SessionProfile[]> => {
      const rows = await endpoints.reorderProfiles({ ids });
      qc.setQueryData(PROFILES_KEY, rows);
      return rows;
    },
  };
}
