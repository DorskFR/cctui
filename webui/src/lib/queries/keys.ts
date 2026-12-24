/** Machine kinds the server manages itself — the per-user `dispatch` machine
 * and one-shot `ephemeral` worker pods. They are never spawn targets and are
 * hidden from the "new machines" list in the UI. */
export const SYSTEM_MACHINE_KINDS = new Set(["dispatch", "ephemeral"]);

/** Flags join the key only when set, so the default key keeps its shape. */
export type SessionSearchKey = {
  q: string;
  archived: boolean;
  showHidden?: true;
  excludeDispatched?: true;
  startedBy?: "mine" | "scheduled";
};

/** Centralised query keys so invalidation stays consistent. */
export const qk = {
  version: ["version"] as const,
  capabilities: ["capabilities"] as const,
  sessions: (archived: boolean, showHidden = false) =>
    showHidden
      ? (["sessions", { archived, showHidden: true }] as const)
      : (["sessions", { archived }] as const),
  sessionSearch: (
    q: string,
    archived: boolean,
    showHidden = false,
    excludeDispatched = false,
    startedBy: "all" | "mine" | "scheduled" = "all",
  ) => {
    const key: SessionSearchKey = { q, archived };
    if (showHidden) key.showHidden = true;
    if (excludeDispatched) key.excludeDispatched = true;
    if (startedBy !== "all") key.startedBy = startedBy;
    return ["sessions", "search", key] as const;
  },
  sessionStats: ["session-stats"] as const,
  tokenStats: ["token-stats"] as const,
  usageAnalytics: (days: number) => ["usage-analytics", { days }] as const,
  // NOT under ['sessions'] on purpose: list invalidations (`['sessions']`,
  // bumped ~every 2s while streaming) must NOT refetch the conversation —
  // a refetched history that overlaps the live ws events produced duplicate
  // messages. Live updates come through the ws listener, not refetch.
  conversation: (id: string) => ["conversation", id] as const,
  sessionAttachments: (id: string) => ["session-attachments", id] as const,
  conversationHead: (id: string) => ["conversation-head", id] as const,
  messagePins: (id: string) => ["message-pins", id] as const,
  users: ["users"] as const,
  machines: (userId: string) => ["users", userId, "machines"] as const,
  tokens: (userId: string) => ["users", userId, "tokens"] as const,
  userPasskeys: (userId: string) => ["users", userId, "passkeys"] as const,
  userAcls: (userId: string) => ["users", userId, "acls"] as const,
  userKeys: (userId: string) => ["users", userId, "keys"] as const,
  userDispatchPolicy: (userId: string) =>
    ["users", userId, "dispatch-policy"] as const,
  labels: ["labels"] as const,
  bookmarks: (q: string) => ["bookmarks", { q }] as const,
  accountShares: (accountId: string) => ["accounts", accountId, "shares"] as const,
  resourceShares: (resourceType: string, id: string) =>
    ["resource-shares", resourceType, id] as const,
  settingsCatalog: (family = "anthropic") =>
    ["settings-catalog", family] as const,
  machineResources: ["machine-resources"] as const,
  gitInfo: (machineId: string, path: string) =>
    ["machines", machineId, "gitinfo", path] as const,
  sessionsAll: ["sessions"] as const,
  conversationAll: ["conversation"] as const,
  me: ["me"] as const,
  hiddenOwners: ["hidden-owners"] as const,
  adminStorage: ["admin-storage"] as const,
  notificationSettings: ["notification-settings"] as const,
  notificationEndpoints: ["notification-endpoints"] as const,
  voiceConfig: ["voice-config"] as const,
  accounts: ["accounts"] as const,
  providerStatus: ["provider-status"] as const,
  redirects: ["redirects"] as const,
  toolPolicy: (accountId: string) => ["tool-policy", accountId] as const,
  hookPolicy: (sessionId: string) => ["hook-policy", sessionId] as const,
  serviceTokens: (accountId: string) => ["service-tokens", accountId] as const,
  accountPools: ["account-pools"] as const,
  accountPoolsUsage: ["account-pools-usage"] as const,
  sessionRebinds: (sessionId: string) => ["session-rebinds", sessionId] as const,
  usageHistory: (accountId: string | null, windowKey: string, from: string) =>
    ["account-usage-history", accountId, windowKey, from] as const,
  usageLedger: (from: string) => ["account-usage-ledger", from] as const,
  usageCloses: (from: string) => ["account-usage-closes", from] as const,
  user: (userId: string) => ["users", userId] as const,
  bookmarksAll: ["bookmarks"] as const,
  plugins: ["plugins"] as const,
  adminPlugins: ["admin", "plugins"] as const,
  adminPluginCatalog: ["admin", "plugins", "catalog"] as const,
  adminPluginSettings: (id: string) => ["admin", "plugins", id, "settings"] as const,
  cacheLoss: (days: number) => ["cache-loss", { days }] as const,
  sessionDiagnose: (id: string) => ["session-diagnose", id] as const,
  sessionLangfuse: (id: string) => ["session-langfuse", id] as const,
  sessionThreadAll: (id: string) => ["session-thread", id] as const,
  sessionThread: (id: string, next: string | null, forks: string) =>
    ["session-thread", id, next, forks] as const,
  recentDirs: (machineId: string) => ["recent-dirs", machineId] as const,
  machineDirs: (machineId: string, path: string) =>
    ["machine-dirs", machineId, path] as const,
  codexModels: ["codex-models"] as const,
  codexModelsFor: (machineId: string) => ["codex-models", machineId] as const,
  codexModelsMerged: ["codex-models", "merged"] as const,
  harnessModelsAll: ["harness-models"] as const,
  harnessModels: (harness: string, machineId: string, model: string) =>
    ["harness-models", harness, machineId, model] as const,
  usageProbes: ["usage-probes"] as const,
  harnesses: ["harnesses"] as const,
  machineAdapters: (machineId: string) => ["machine-adapters", machineId] as const,
  sessionBindings: (sessionId: string) => ["session-bindings", sessionId] as const,
  dispatchers: ["dispatchers"] as const,
  userDispatchers: ["user-dispatchers"] as const,
  machinesAll: ["machines", "all"] as const,
  changelog: (version: string) => ["version", "changelog", version] as const,
  selfUpdateRun: ["version", "self-update-run"] as const,
  eventsAll: ["events"] as const,
  events: (query: Record<string, string>) => ["events", "feed", query] as const,
  sessionEvents: (sessionId: string) => ["events", "session", sessionId] as const,
  machineEvents: (machineId: string) => ["events", "machine", machineId] as const,
  context: ["context"] as const,
  contextEveryone: ["context", "everyone"] as const,
  contextResolve: (coords: Record<string, string>) =>
    ["context", "resolve", coords] as const,
  contextRevisions: (id: string) => ["context", "revisions", id] as const,
  contextGroups: ["context", "groups"] as const,
  sessionContext: (sessionId: string) => ["session-context", sessionId] as const,
  webhooks: ["webhooks"] as const,
  activity: ["activity", "log"] as const,
};
