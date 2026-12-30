import { createQuery, keepPreviousData } from "@tanstack/svelte-query";
import { endpoints } from "./endpoints";
import { qk } from "./keys";
import { setUsageProbes } from "#lib/usageProbes.svelte.ts";
import { setHarnesses } from "#lib/harnesses.svelte.ts";
import { hasFeature, setCapabilities } from "#lib/features.svelte.ts";
import { setMyScopes } from "#lib/components/organisms/access/myScopes.svelte.ts";

export const useMe = () =>
  createQuery(() => ({
    queryKey: qk.me,
    queryFn: async () => {
      const me = await endpoints.me();
      setMyScopes(me.scopes);
      return me;
    },
    staleTime: 5 * 60_000,
  }));

/** Whether the instance has a speech service, and its effective models. */
export const useVoiceConfig = (ready: () => boolean = () => true) =>
  createQuery(() => ({
    queryKey: qk.voiceConfig,
    queryFn: endpoints.voiceConfig,
    enabled: ready() && hasFeature("voice"),
    staleTime: 5 * 60_000,
  }));

/** The running calls the caller may see: their own, and any with `sessions`. */
export const useVoiceCalls = (ready: () => boolean, sessions: () => string[]) =>
  createQuery(() => {
    const ids = sessions().toSorted();
    return {
      queryKey: [...qk.voiceCalls, ...ids],
      queryFn: async () => {
        const asked = ids.length ? ids.map((id) => endpoints.voiceCalls(id)) : [endpoints.voiceCalls()];
        const calls = (await Promise.all(asked)).flatMap((r) => r.calls);
        return calls.filter((c, i) => calls.findIndex((o) => o.conversation === c.conversation) === i);
      },
      enabled: ready() && hasFeature("voice"),
      placeholderData: keepPreviousData,
      refetchOnWindowFocus: "always" as const,
      retry: false,
    };
  });

/** Server capability flags. Long stale time — capabilities only
 * change on install/uninstall, which is rare and owner-driven. */
export const useCapabilities = () =>
  createQuery(() => ({
    queryKey: qk.capabilities,
    queryFn: async () => {
      const caps = await endpoints.capabilities();
      setCapabilities(caps);
      return caps;
    },
    staleTime: 5 * 60_000,
  }));

/** The settings catalog. Embedded server data — effectively
 * immutable per server version, so cache it for the whole session. */
export const useSettingsCatalog = (family: () => string = () => "anthropic") =>
  createQuery(() => ({
    queryKey: qk.settingsCatalog(family()),
    queryFn: () => endpoints.settingsCatalog(family()),
    staleTime: Infinity,
  }));

export const useVersion = () =>
  createQuery(() => ({
    queryKey: qk.version,
    queryFn: endpoints.version,
    staleTime: 60_000,
  }));

/** Release notes for `version`, as collected by the server's update probe. */
export const useChangelog = (version: () => string) =>
  createQuery(() => ({
    queryKey: qk.changelog(version()),
    queryFn: endpoints.changelog,
    enabled: hasFeature("self_update"),
    staleTime: 60_000,
  }));

/** The in-flight self-update hook run; polls until it reports a terminal phase. */
export const useSelfUpdateRun = (enabled: () => boolean) =>
  createQuery(() => ({
    queryKey: qk.selfUpdateRun,
    queryFn: endpoints.selfUpdateStatus,
    enabled: enabled() && hasFeature("self_update"),
    refetchInterval: (query) => (query.state.data?.done ? false : 3_000),
  }));

/** The quota-probe registry. Constant per server version, so cache it for the
 *  whole session. The closed tables are `#lib/domainTables.ts`, not this. */
export const useUsageProbes = () =>
  createQuery(() => ({
    queryKey: qk.usageProbes,
    queryFn: async () => {
      const probes = await endpoints.usageProbes();
      setUsageProbes(probes);
      return probes;
    },
    staleTime: Infinity,
  }));

/** The harness table. Constant per server version; the shipped copy answers
 *  until this lands, then the served rows take over. */
export const useHarnesses = () =>
  createQuery(() => ({
    queryKey: qk.harnesses,
    queryFn: async () => {
      const rows = await endpoints.harnesses();
      setHarnesses(rows);
      return rows;
    },
    staleTime: Infinity,
  }));

/** Which harnesses `machineId` runs. Short stale time: an admin toggle on
 *  another tab should reach the spawn picker within a minute. */
export const useMachineAdapters = (machineId: () => string) =>
  createQuery(() => ({
    queryKey: qk.machineAdapters(machineId()),
    queryFn: () => endpoints.machineAdapters(machineId()),
    enabled: !!machineId() && hasFeature("machine_spawn"),
    staleTime: 60_000,
  }));
