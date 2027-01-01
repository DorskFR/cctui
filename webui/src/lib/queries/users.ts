import { createQuery, useQueryClient } from "@tanstack/svelte-query";
import { api } from "../api";
import { endpoints } from "./endpoints";
import { qk } from "./keys";
import { hasFeature } from "#lib/features.svelte.ts";
import { path } from "@bindings/routes";
import type { ClientKeySpec } from "@bindings/ClientKeySpec";
import type { CreateUserResponse } from "@bindings/CreateUserResponse";
import type { MintTokenResponse } from "@bindings/MintTokenResponse";
import type { MintKeyResponse } from "@bindings/MintKeyResponse";
import type { RevokeKeysResponse } from "@bindings/RevokeKeysResponse";
import type { DispatchPolicy } from "@bindings/DispatchPolicy";
import type { DispatchPolicyRules } from "@bindings/DispatchPolicyRules";

export const useUsers = (enabled: () => boolean = () => true) =>
  createQuery(() => ({
    queryKey: qk.users,
    queryFn: endpoints.users,
    enabled: enabled(),
  }));

/** A user's scope ceiling. Self or admin. */
export const useUserAcls = (userId: () => string) =>
  createQuery(() => ({
    queryKey: qk.userAcls(userId()),
    queryFn: () => endpoints.userAcls(userId()),
    enabled: !!userId(),
  }));

/** A user's api_keys with granted scopes. Self or admin. */
export const useUserKeys = (userId: () => string) =>
  createQuery(() => ({
    queryKey: qk.userKeys(userId()),
    queryFn: () => endpoints.userKeys(userId()),
    enabled: !!userId(),
  }));

/** A user's dispatch policy (admin only); `null` means unrestricted. */
export const useUserDispatchPolicy = (userId: () => string, enabled: () => boolean) =>
  createQuery(() => ({
    queryKey: qk.userDispatchPolicy(userId()),
    queryFn: () => endpoints.userDispatchPolicy(userId()),
    enabled: enabled() && !!userId(),
  }));

export const useAllMachines = (enabled: () => boolean) =>
  createQuery(() => ({
    queryKey: qk.machinesAll,
    queryFn: endpoints.allMachines,
    enabled: enabled() && hasFeature("machine_spawn"),
  }));

export const useMachines = (userId: () => string, enabled: () => boolean) =>
  createQuery(() => ({
    queryKey: qk.machines(userId()),
    queryFn: () => endpoints.machines(userId()),
    enabled: enabled() && hasFeature("machine_spawn"),
  }));

export const useTokens = (userId: () => string, enabled: () => boolean) =>
  createQuery(() => ({
    queryKey: qk.tokens(userId()),
    queryFn: () => endpoints.tokens(userId()),
    enabled: enabled(),
  }));

/** What a program key's deletion would take now, and what stays and why. */
export const useClientKeyPurge = (userId: () => string, keyId: () => string) =>
  createQuery(() => ({
    queryKey: qk.clientKeyPurge(userId(), keyId()),
    queryFn: () => endpoints.clientKeyPurge(userId(), keyId()),
  }));

/** Another user's passkeys (admin only). */
export const useUserPasskeys = (userId: () => string, enabled: () => boolean) =>
  createQuery(() => ({
    queryKey: qk.userPasskeys(userId()),
    queryFn: () => endpoints.userPasskeys(userId()),
    enabled: enabled() && hasFeature("passkeys") && !!userId(),
  }));

export function useUserActions() {
  const qc = useQueryClient();
  const invalUsers = () => qc.invalidateQueries({ queryKey: qk.users });
  const invalUser = (userId: string) =>
    qc.invalidateQueries({ queryKey: qk.user(userId) });
  return {
    create: async (name: string): Promise<CreateUserResponse> => {
      const r = await api.post<CreateUserResponse>("/admin/users", { name });
      invalUsers();
      return r;
    },
    rename: async (id: string, name: string) => {
      await api.patch<void>(`/admin/users/${id}`, { name });
      invalUsers();
    },
    setCanDispatch: async (id: string, canDispatch: boolean) => {
      await api.patch<void>(`/admin/users/${id}`, {
        can_dispatch: canDispatch,
      });
      invalUsers();
    },
    // Temporary on/off switch — unlike revoke, nothing is
    // invalidated; flipping back restores all tokens + machines.
    setDisabled: async (id: string, disabled: boolean) => {
      await api.patch<void>(`/admin/users/${id}`, { disabled });
      invalUsers();
    },
    revoke: async (id: string) => {
      await api.del<void>(`/admin/users/${id}`);
      invalUsers();
    },
    purgeUser: async (id: string) => {
      await api.del<void>(`/admin/users/${id}/purge`);
      invalUsers();
    },
    mintToken: async (
      userId: string,
      label: string | null,
    ): Promise<MintTokenResponse> => {
      const r = await api.post<MintTokenResponse>(`/users/${userId}/tokens`, {
        label,
      });
      invalUser(userId);
      return r;
    },
    relabelToken: async (
      userId: string,
      tokenId: string,
      label: string | null,
    ) => {
      await api.patch<void>(`/admin/users/${userId}/tokens/${tokenId}`, {
        label,
      });
      invalUser(userId);
    },
    revokeToken: async (userId: string, tokenId: string) => {
      await api.del<void>(`/admin/users/${userId}/tokens/${tokenId}`);
      invalUser(userId);
    },
    purgeToken: async (userId: string, tokenId: string) => {
      await api.del<void>(`/admin/users/${userId}/tokens/${tokenId}/purge`);
      invalUser(userId);
    },
    revokePasskey: async (userId: string, passkeyId: string) => {
      await api.del<void>(`/admin/users/${userId}/passkeys/${passkeyId}`);
      invalUser(userId);
    },
    // The PATCH replaces both fields (display_name + hue), so callers pass
    // the full pair — send the current value for the field they didn't touch.
    updateMachine: async (
      userId: string,
      id: string,
      displayName: string | null,
      hue: number | null,
      isolated: boolean,
    ) => {
      await api.patch<void>(`/admin/machines/${id}`, {
        display_name: displayName,
        hue,
        isolated,
      });
      invalUser(userId);
    },
    revokeMachine: async (userId: string, id: string) => {
      await api.del<void>(`/admin/machines/${id}`);
      invalUser(userId);
    },
    // One of the caller's own machines; needs no admin.
    revokeOwnMachine: async (id: string) => {
      await api.del<void>(path("delete_machines_by_machine", { machine_id: id }));
      qc.invalidateQueries({ queryKey: qk.machineResources });
      invalUsers();
    },
    purgeMachine: async (userId: string, id: string) => {
      await api.del<void>(`/admin/machines/${id}/purge`);
      invalUser(userId);
    },
    // Edits a user's ceiling (admin only); re-intersects every key at the
    // next request, and purges the server auth cache immediately.
    setUserScopes: async (userId: string, scopes: string[]) => {
      await api.patch<void>(`/users/${userId}/acls`, { scopes });
      invalUser(userId);
      invalUsers();
    },
    // Mint a scoped key (self or admin). The grant is clamped to ⊆ the owner's
    // ceiling server-side; the plaintext is returned ONCE.
    mintKey: async (
      userId: string,
      label: string | null,
      scopes: string[],
      expires: Date | null = null,
    ): Promise<MintKeyResponse> => {
      const r = await api.post<MintKeyResponse>(`/users/${userId}/keys`, {
        label,
        scopes,
        expires_at: expires?.toISOString() ?? null,
      });
      invalUser(userId);
      return r;
    },
    /** A program's key: its rights come with its kind, bound to `client`. */
    mintClientKey: async (
      userId: string,
      label: string,
      client: ClientKeySpec,
      expires: Date,
    ): Promise<MintKeyResponse> => {
      const r = await api.post<MintKeyResponse>(`/users/${userId}/keys`, {
        label,
        scopes: [],
        expires_at: expires.toISOString(),
        client,
      });
      invalUser(userId);
      return r;
    },
    /** `null` for never. A change takes the confirmation back. */
    setClientKeyPurge: async (userId: string, keyId: string, hours: number | null) => {
      await api.put<void>(`/users/${userId}/keys/${keyId}/purge`, { delete_after_hours: hours });
      invalUser(userId);
    },
    /** Confirms exactly `hours`: refused once somebody has changed them. */
    confirmClientKeyPurge: async (userId: string, keyId: string, hours: number) => {
      await api.post<void>(`/users/${userId}/keys/${keyId}/purge/confirm`, { delete_after_hours: hours });
      invalUser(userId);
    },
    // Edit a key's granted scopes IN PLACE — the secret is untouched, so the
    // token keeps working. Takes effect immediately (cache purge).
    setKeyScopes: async (userId: string, keyId: string, scopes: string[]) => {
      await api.patch<void>(`/users/${userId}/keys/${keyId}/acls`, { scopes });
      invalUser(userId);
    },
    revokeKey: async (userId: string, keyId: string) => {
      await api.del<void>(`/users/${userId}/keys/${keyId}`);
      invalUser(userId);
    },
    // Each key is revoked on its own: the reply carries one outcome per key,
    // so a refused key is reported instead of silently left active.
    revokeKeys: async (
      userId: string,
      ids: string[],
    ): Promise<RevokeKeysResponse> => {
      try {
        return await api.post<RevokeKeysResponse>(
          `/users/${userId}/keys/revoke`,
          { ids },
        );
      } finally {
        invalUser(userId);
      }
    },
    setDispatchPolicy: async (
      userId: string,
      rules: DispatchPolicyRules,
    ): Promise<DispatchPolicy> => {
      const r = await api.put<DispatchPolicy>(
        `/admin/users/${userId}/dispatch-policy`,
        rules,
      );
      invalUser(userId);
      return r;
    },
    clearDispatchPolicy: async (userId: string) => {
      await api.del<void>(`/admin/users/${userId}/dispatch-policy`);
      invalUser(userId);
    },
  };
}
