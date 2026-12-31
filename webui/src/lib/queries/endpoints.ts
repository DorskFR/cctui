import { api } from "../api";
import { path } from "@bindings/routes";
import type { PluginInfo } from "../plugins/types";
import type { AdminPluginInfo } from "@bindings/AdminPluginInfo";
import type { PluginEnableRequest } from "@bindings/PluginEnableRequest";
import type { PluginInstallRequest } from "@bindings/PluginInstallRequest";
import type { PluginCatalogInstallRequest } from "@bindings/PluginCatalogInstallRequest";
import type { CatalogPluginInfo } from "@bindings/CatalogPluginInfo";
import type { PluginInstanceSettings } from "@bindings/PluginInstanceSettings";
import type { PluginInstanceSettingsRequest } from "@bindings/PluginInstanceSettingsRequest";
import type { PluginProxySecret } from "@bindings/PluginProxySecret";
import type { SessionListResponse } from "@bindings/SessionListResponse";
import type { HiddenOwnerKind } from "@bindings/HiddenOwnerKind";
import type { HiddenOwners } from "@bindings/HiddenOwners";
import type { LentApp } from "@bindings/LentApp";
import type { ToolPolicy } from "@bindings/ToolPolicy";
import type { DispatchPolicy } from "@bindings/DispatchPolicy";
import type { MintServiceTokenRequest } from "@bindings/MintServiceTokenRequest";
import type { MintServiceTokenResponse } from "@bindings/MintServiceTokenResponse";
import type { ServiceTokenRow } from "@bindings/ServiceTokenRow";
import type { PoolUsageView } from "@bindings/PoolUsageView";
import type { SessionStats } from "@bindings/SessionStats";
import type { TokenUsageWindows } from "@bindings/TokenUsageWindows";
import type { UsageAnalytics } from "@bindings/UsageAnalytics";
import type { SessionListItem } from "@bindings/SessionListItem";
import type { AgentEvent } from "@bindings/AgentEvent";
import type { MessagePin } from "@bindings/MessagePin";
import type { AnswerUserActionRequest } from "@bindings/AnswerUserActionRequest";
import type { UserActionAnswered } from "@bindings/UserActionAnswered";
import type { UserActionList } from "@bindings/UserActionList";
import type { UserActionStatus } from "@bindings/UserActionStatus";
import type { NotificationList } from "@bindings/NotificationList";
import type { NotificationTransition } from "@bindings/NotificationTransition";
import type { NotificationActRequest } from "@bindings/NotificationActRequest";
import type { NotificationSettings } from "@bindings/NotificationSettings";
import type { NotificationEndpoint } from "@bindings/NotificationEndpoint";
import type { CreateNotificationEndpoint } from "@bindings/CreateNotificationEndpoint";
import type { NotificationTestSent } from "@bindings/NotificationTestSent";
import type { ConversationSearchResponse } from "@bindings/ConversationSearchResponse";
import type { SpawnRequest } from "@bindings/SpawnRequest";
import type { ContextItem } from "@bindings/ContextItem";
import type { SavedContextItem } from "@bindings/SavedContextItem";
import type { ContextItemSpec } from "@bindings/ContextItemSpec";
import type { ContextRevision } from "@bindings/ContextRevision";
import type { MachineGroup } from "@bindings/MachineGroup";
import type { MachineGroupSpec } from "@bindings/MachineGroupSpec";
import type { UpdateContextItemRequest } from "@bindings/UpdateContextItemRequest";
import type { SettlePendingRequest } from "@bindings/SettlePendingRequest";
import type { BulkContextUpdate } from "@bindings/BulkContextUpdate";
import type { BulkContextResponse } from "@bindings/BulkContextResponse";
import type { ResolvedContextResponse } from "@bindings/ResolvedContextResponse";
import type { SessionContextResponse } from "@bindings/SessionContextResponse";
import type { AttachContextRequest } from "@bindings/AttachContextRequest";
import type { AttachContextResponse } from "@bindings/AttachContextResponse";
import type { SessionProfile } from "@bindings/SessionProfile";
import type { CreateProfileRequest } from "@bindings/CreateProfileRequest";
import type { UpdateProfileRequest } from "@bindings/UpdateProfileRequest";
import type { ReorderProfilesRequest } from "@bindings/ReorderProfilesRequest";
import type { SpawnResponse } from "@bindings/SpawnResponse";
import type { ForkRequest } from "@bindings/ForkRequest";
import type { ForkResponse } from "@bindings/ForkResponse";
import type { BriefResponse } from "@bindings/BriefResponse";
import type { SessionThreadResponse } from "@bindings/SessionThreadResponse";
import type { AutoFollowupOverride } from "@bindings/AutoFollowupOverride";
import type { FollowupRequest } from "@bindings/FollowupRequest";
import type { FollowupResponse } from "@bindings/FollowupResponse";
import type { ThreadConversationPage } from "@bindings/ThreadConversationPage";
import type { StageFilesResponse } from "@bindings/StageFilesResponse";
import type { DispatchRequest } from "@bindings/DispatchRequest";
import type { DispatchResponse } from "@bindings/DispatchResponse";
import type { UserRow } from "@bindings/UserRow";
import type { MachineRow } from "@bindings/MachineRow";
import type { MachineResourcesRow } from "@bindings/MachineResourcesRow";
import type { UserTokenRow } from "@bindings/UserTokenRow";
import type { UserAclsResponse } from "@bindings/UserAclsResponse";
import type { ApiKeyRow } from "@bindings/ApiKeyRow";
import type { ClientKeyPurge } from "@bindings/ClientKeyPurge";
import type { DeviceAuthDecision } from "@bindings/DeviceAuthDecision";
import type { DeviceAuthRequestInfo } from "@bindings/DeviceAuthRequestInfo";
import type { PasskeyAssertion } from "@bindings/PasskeyAssertion";
import type { PasskeyAutoPromptRequest } from "@bindings/PasskeyAutoPromptRequest";
import type { PasskeyChallenge } from "@bindings/PasskeyChallenge";
import type { PasskeyListResponse } from "@bindings/PasskeyListResponse";
import type { PasskeyRegisterFinish } from "@bindings/PasskeyRegisterFinish";
import type { PasskeyRow } from "@bindings/PasskeyRow";
import type { PasskeyTestResult } from "@bindings/PasskeyTestResult";
import type { VersionInfo } from "@bindings/VersionInfo";
import type { VoiceCallEnd } from "@bindings/VoiceCallEnd";
import type { VoiceCalls } from "@bindings/VoiceCalls";
import type { VoiceConfigInfo } from "@bindings/VoiceConfigInfo";
import type { VoiceVoices } from "@bindings/VoiceVoices";
import type { GitInfo } from "@bindings/GitInfo";
import type { InstanceInfo } from "@bindings/InstanceInfo";
import type { ChangelogResponse } from "@bindings/ChangelogResponse";
import type { SelfUpdateResponse } from "@bindings/SelfUpdateResponse";
import type { SelfUpdateRun } from "@bindings/SelfUpdateRun";
import type { SelfUpdateTarget } from "@bindings/SelfUpdateTarget";
import type { SelfUpdateTargetInfo } from "@bindings/SelfUpdateTargetInfo";
import type { SelfUpdateTargetRequest } from "@bindings/SelfUpdateTargetRequest";
import type { SpawnDefaults } from "@bindings/SpawnDefaults";
import type { SpawnDefaultsInfo } from "@bindings/SpawnDefaultsInfo";
import type { UploadCaps } from "@bindings/UploadCaps";
import type { UploadCapsInfo } from "@bindings/UploadCapsInfo";
import type { UploadCapsRequest } from "@bindings/UploadCapsRequest";
import type { UpstreamHostsInfo } from "@bindings/UpstreamHostsInfo";
import type { UpstreamHostsRequest } from "@bindings/UpstreamHostsRequest";
import type { SpeechCatalog } from "@bindings/SpeechCatalog";
import type { SpeechSettingsInfo } from "@bindings/SpeechSettingsInfo";
import type { SpeechSettingsRequest } from "@bindings/SpeechSettingsRequest";
import type { HarnessAutoupdateInfo } from "@bindings/HarnessAutoupdateInfo";
import type { HarnessPolicyRequest } from "@bindings/HarnessPolicyRequest";
import type { HarnessRestartRequest } from "@bindings/HarnessRestartRequest";
import type { HarnessUpdatePolicy } from "@bindings/HarnessUpdatePolicy";
import type { InstanceUpdateRequest } from "@bindings/InstanceUpdateRequest";
import type { MeResponse } from "@bindings/MeResponse";
import type { CapabilitiesResponse } from "@bindings/CapabilitiesResponse";
import type { LangfuseSessionUsage } from "@bindings/LangfuseSessionUsage";
import type { HarnessModels } from "@bindings/HarnessModels";
import type { HarnessDescriptor } from "@bindings/HarnessDescriptor";
import type { MachineAdapterInfo } from "@bindings/MachineAdapterInfo";
import type { SetMachineAdapterRequest } from "@bindings/SetMachineAdapterRequest";
import type { UsageProbeInfo } from "@bindings/UsageProbeInfo";
import type { LabelListResponse } from "@bindings/LabelListResponse";
import type { RescrubRequest } from "@bindings/RescrubRequest";
import type { PrivacyScanJob } from "@bindings/PrivacyScanJob";
import type { SettingsCatalogResponse } from "@bindings/SettingsCatalogResponse";
import type { SessionDiagnoseResponse } from "@bindings/SessionDiagnoseResponse";
import type { EventPage } from "@bindings/EventPage";
import type { AccountRedirect } from "@bindings/AccountRedirect";
import type { AccountPoolView } from "@bindings/AccountPoolView";
import type { CreatePoolRequest } from "@bindings/CreatePoolRequest";
import type { UpdatePoolRequest } from "@bindings/UpdatePoolRequest";
import type { SessionRebind } from "@bindings/SessionRebind";
import type { PutRedirectRequest } from "@bindings/PutRedirectRequest";
import type { Bookmark } from "@bindings/Bookmark";
import type { CreateBookmark } from "@bindings/CreateBookmark";
import type { UpdateBookmark } from "@bindings/UpdateBookmark";
import { SYSTEM_MACHINE_KINDS } from "./keys";
import type { InboxEvent } from "./inbox";
import type { LaunchPreset } from "@bindings/LaunchPreset";
import type { LaunchPresetRequest } from "@bindings/LaunchPresetRequest";
import type { PresetRun } from "@bindings/PresetRun";
import { fileId } from "#lib/attachments.ts";
import { stageGroups, uploads, withFiles } from "#lib/uploads.svelte.ts";
import type { RepeatDraftRequest } from "@bindings/RepeatDraftRequest";
import type { Webhook } from "@bindings/Webhook";
import type { WebhookRequest } from "@bindings/WebhookRequest";
import type { WebhookSecret } from "@bindings/WebhookSecret";
import type { WebhookDelivery } from "@bindings/WebhookDelivery";
import type {
  AccountProvider,
  AccountUsage,
  LimitResetResponse,
  CreateAccount,
  CreateProvider,
  GrantShare,
  OAuthAccount,
  OAuthFinish,
  OAuthStartResponse,
  ResourceShareInfo,
  SessionAttachment,
  SessionBinding,
  UpdateAccount,
  UpdateProvider,
} from "./types";
import type {
  EnrollDispatcherResponse,
  RenameDispatcher,
  UserDispatcher,
} from "./dispatchers";

const SEARCH_TIMEOUT_MS = 20_000;

/** A search the caller never aborts still gives up after a while, so the UI
 *  shows an error instead of an endless spinner. */
function withSearchTimeout(signal?: AbortSignal): AbortSignal | undefined {
  if (typeof AbortSignal.timeout !== "function") return signal;
  const timeout = AbortSignal.timeout(SEARCH_TIMEOUT_MS);
  if (!signal) return timeout;
  return typeof AbortSignal.any === "function"
    ? AbortSignal.any([signal, timeout])
    : signal;
}

/** Raw typed fetchers — also usable outside of components. */

/** `users` of the stats routes; none selected is everyone the caller may see. */
export const usersParam = (users: readonly string[]): string | undefined =>
  users.length ? users.join(",") : undefined;

export function spawnForm(body: SpawnRequest): FormData {
  const form = new FormData();
  form.append("request", JSON.stringify(body));
  return form;
}

/** What a send that broke off had put on the machine already, by session and file. */
const onMachine = new Map<string, string>();

async function stageInGroups(sessionId: string, files: File[]): Promise<StageFilesResponse> {
  const key = (f: File) => `${sessionId} ${fileId(f)}`;
  uploads.begin(files);
  for (const group of stageGroups(files.filter((f) => !onMachine.has(key(f))))) {
    const { paths } = await withFiles(group, (form) =>
      api.postForm<StageFilesResponse>(`/sessions/${sessionId}/files`, form),
    );
    group.forEach((f, i) => {
      onMachine.set(key(f), paths[i]);
    });
  }
  const paths = files.map((f) => onMachine.get(key(f)) ?? "");
  for (const f of files) onMachine.delete(key(f));
  uploads.release(files);
  return { paths };
}

export const endpoints = {
  version: () => api.get<VersionInfo>(path("get_version")),
  /** Probe upstream for a newer release now rather than waiting out the
   *  server's 6h background interval; answers the same shape as `/version`. */
  refreshVersion: () => api.post<VersionInfo>("/version/refresh"),
  /** Server-wide deployment name (admin). Empty clears it; read back on `/version`. */
  updateInstance: (name: string | null) =>
    api.put<InstanceInfo>("/admin/instance", { name } satisfies InstanceUpdateRequest),
  /** Release notes of every upstream release newer than this server, as the
   *  background probe last saw them (no network call from the browser). */
  changelog: () => api.get<ChangelogResponse>("/version/changelog"),
  /** Deploy the newer release on the configured self-update machine (admin):
   *  the machine's own update hook when it has one, a YOLO agent otherwise —
   *  the answer's `mode` says which. `409` when up to date, unconfigured, or
   *  one is already running. */
  selfUpdate: () => api.post<SelfUpdateResponse>("/version/self-update"),
  /** The most recent update-hook run, or `null` on a deployment that has never
   *  run one. Polled while an update is in flight. */
  selfUpdateStatus: () => api.get<SelfUpdateRun | null>("/version/self-update"),
  /** Machine + directory the self-update agent runs on (admin). */
  selfUpdateTarget: () => api.get<SelfUpdateTargetInfo>("/admin/instance/self-update"),
  /** Set (or clear with `null`) the self-update target (admin). */
  setSelfUpdateTarget: (target: SelfUpdateTarget | null) =>
    api.put<SelfUpdateTargetInfo>("/admin/instance/self-update", {
      target,
    } satisfies SelfUpdateTargetRequest),
  spawnDefaults: () => api.get<SpawnDefaultsInfo>("/admin/instance/spawn-defaults"),
  /** `null` fields fall back to env, then the built-in default (admin). */
  setSpawnDefaults: (settings: SpawnDefaults) =>
    api.put<SpawnDefaultsInfo>("/admin/instance/spawn-defaults", settings),
  /** Effective per-upload caps plus the boot-time ceiling (admin). */
  uploadCaps: () => api.get<UploadCapsInfo>("/admin/instance/upload-caps"),
  /** `null` restores the built-in caps (admin). */
  setUploadCaps: (caps: UploadCaps | null) =>
    api.put<UploadCapsInfo>("/admin/instance/upload-caps", {
      caps,
    } satisfies UploadCapsRequest),
  upstreamHosts: () => api.get<UpstreamHostsInfo>("/admin/instance/upstream-hosts"),
  /** `null` resets the list to the env seed (admin). */
  setUpstreamHosts: (hosts: string[] | null) =>
    api.put<UpstreamHostsInfo>("/admin/instance/upstream-hosts", {
      hosts,
    } satisfies UpstreamHostsRequest),
  speechSettings: () => api.get<SpeechSettingsInfo>("/admin/instance/speech"),
  /** `api_key` replaces the stored key, `clear_key` drops it; neither keeps it (admin). */
  setSpeechSettings: (req: SpeechSettingsRequest) =>
    api.put<SpeechSettingsInfo>("/admin/instance/speech", req),
  /** The service's models and the voices of `ttsModel`, default the saved one (admin). */
  speechCatalog: (ttsModel?: string) =>
    api.get<SpeechCatalog>(
      `/admin/instance/speech/catalog${ttsModel ? `?tts_model=${encodeURIComponent(ttsModel)}` : ""}`,
    ),
  /** Health check plus a short synthesized sample (admin). */
  testSpeech: () => api.postBlob("/admin/instance/speech/test"),
  /** Harness auto-update: instance default plus every machine's override and report (admin). */
  harnessAutoupdate: () => api.get<HarnessAutoupdateInfo>("/admin/harness-autoupdate"),
  /** Set (or clear with `null`) the instance-wide harness auto-update default (admin). */
  setHarnessAutoupdate: (policy: HarnessUpdatePolicy | null) =>
    api.put<HarnessAutoupdateInfo>("/admin/harness-autoupdate", {
      policy,
    } satisfies HarnessPolicyRequest),
  /** Set (or clear with `null`, inheriting the default) one machine's override (admin). */
  setMachineHarnessAutoupdate: (machineId: string, policy: HarnessUpdatePolicy | null) =>
    api.put<HarnessAutoupdateInfo>(`/admin/harness-autoupdate/${encodeURIComponent(machineId)}`, {
      policy,
    } satisfies HarnessPolicyRequest),
  /** Restart one harness's long-lived process on a machine once it has no live worker (admin). */
  restartHarness: (machineId: string, harness: string) =>
    api.post<void>(`/admin/harness-autoupdate/${encodeURIComponent(machineId)}/restart`, {
      harness,
    } satisfies HarnessRestartRequest),
  /** Which optional integrations this server has, and whether each is live.
   *  Drives capability-gated UI: the lazy `/github` route + nav. */
  capabilities: () => api.get<CapabilitiesResponse>(path("get_capabilities")),
  voiceConfig: () => api.get<VoiceConfigInfo>("/voice/config"),
  /** The caller's running call, and those others hold with `session`. */
  voiceCalls: (session?: string) =>
    api.get<VoiceCalls>(`/voice/calls${session ? `?session=${encodeURIComponent(session)}` : ""}`),
  endVoiceCall: (body: VoiceCallEnd) => api.post<void>("/voice/calls/end", body),
  voiceVoices: () => api.get<VoiceVoices>("/voice/voices"),
  /** Who the stored bearer token resolves to. */
  me: () => api.get<MeResponse>(path("get_me")),
  /** What a device login identified by its short code is asking for. */
  deviceAuthInfo: (userCode: string) =>
    api.get<DeviceAuthRequestInfo>(path("get_auth_device_by_user_code", { user_code: userCode })),
  /** Approve or deny a device login; approving grants it the caller's scopes. */
  deviceAuthDecide: (userCode: string, approve: boolean) =>
    api.post<void>(path("post_auth_device_by_user_code_decision", { user_code: userCode }), {
      approve,
    } satisfies DeviceAuthDecision),
  /** Passkeys enrolled on the caller's account. */
  passkeys: () => api.get<PasskeyListResponse>("/passkeys"),
  /** Begin enrolling a passkey; the options go to kagi's `createPasskey`. */
  passkeyRegisterStart: () => api.post<PasskeyChallenge>("/passkeys/register/start"),
  /** Store the credential the authenticator just produced. */
  passkeyRegisterFinish: (body: PasskeyRegisterFinish) =>
    api.post<PasskeyRow>("/passkeys/register/finish", body),
  /** Begin a "does my key answer?" check; mints nothing. */
  passkeyTestStart: () => api.post<PasskeyChallenge>("/passkeys/test/start"),
  passkeyTestFinish: (body: PasskeyAssertion) =>
    api.post<PasskeyTestResult>("/passkeys/test/finish", body),
  revokePasskey: (id: string) => api.del<void>(`/passkeys/${id}`),
  /** Server-wide (admin): read the passkey ceremony as soon as the login
   *  screen opens, instead of waiting for a click. */
  setPasskeyAutoPrompt: (auto_prompt: boolean) =>
    api.put<void>("/admin/passkeys/auto-prompt", {
      auto_prompt,
    } satisfies PasskeyAutoPromptRequest),
  sessions: (archived: boolean, showHidden = false) =>
    api.get<SessionListResponse>("/sessions", {
      include_archived: archived || undefined,
      show_hidden: showHidden || undefined,
    }),
  hiddenOwners: () => api.get<HiddenOwners>(path("get_me_hidden_owners")),
  lending: () => api.get<LentApp[]>(path("get_lending")),
  lend: (id: string, app: string) =>
    api.put<void>(path("put_sessions_by_id_lending_by_app", { id, app })),
  takeBack: (id: string, app: string) =>
    api.del<void>(path("delete_sessions_by_id_lending_by_app", { id, app })),
  hideOwner: (kind: HiddenOwnerKind, targetId: string) =>
    api.put<void>(
      path("put_me_hidden_owners_by_kind_by_target", { kind, target_id: targetId }),
    ),
  unhideOwner: (kind: HiddenOwnerKind, targetId: string) =>
    api.del<void>(
      path("delete_me_hidden_owners_by_kind_by_target", { kind, target_id: targetId }),
    ),
  /** Aggregate session counts for the Overview — correct past the list's
   * 25-row display cap (the list-derived counts are not). */
  sessionStats: (timezone = "UTC", users: readonly string[] = []) =>
    api.get<SessionStats>("/sessions/stats", { timezone, users: usersParam(users) }),
  /** Every label known to the server — feeds the picker + filter. */
  labels: () => api.get<LabelListResponse>("/labels"),
  /** Saved messages, newest first. `q` filters over title/body/note. */
  bookmarks: (q?: string, limit?: number, before?: string) =>
    api.get<Bookmark[]>(path("get_bookmarks"), {
      q: q && q.trim() !== "" ? q : undefined,
      limit,
      before,
    }),
  createBookmark: (body: CreateBookmark) =>
    api.post<Bookmark>(path("post_bookmarks"), body),
  updateBookmark: (id: string, body: UpdateBookmark) =>
    api.patch<Bookmark>(path("patch_bookmarks_by_id", { id }), body),
  deleteBookmark: (id: string) =>
    api.del<void>(path("delete_bookmarks_by_id", { id })),
  inboxLaneEvents: (lane: string) =>
    api.get<InboxEvent[]>(path("get_inbox_events"), { lane }),
  presets: () => api.get<LaunchPreset[]>(path("get_presets")),
  createPreset: (body: LaunchPresetRequest) =>
    api.post<LaunchPreset>(path("post_presets"), body),
  updatePreset: (id: string, body: LaunchPresetRequest) =>
    api.put<LaunchPreset>(path("put_presets_by_id", { id }), body),
  deletePreset: (id: string) =>
    api.del<void>(path("delete_presets_by_id", { id })),
  /** Replace the files every run of the preset gets; none clears them. */
  setPresetFiles: (id: string, files: File[]) => {
    const to = path("put_presets_by_id_attachments", { id });
    return withFiles(files, (form) => api.putForm<LaunchPreset>(to, form));
  },
  /** Turn a draft into a repeating schedule; the draft row is removed. */
  scheduleDraftRepeat: (sessionId: string, body: RepeatDraftRequest) =>
    api.post<LaunchPreset>(path("post_sessions_by_id_schedule_repeat", { id: sessionId }), body),
  runPreset: (id: string) =>
    api.post<PresetRun>(path("post_presets_by_id_run", { id }), {}),
  webhooks: () => api.get<Webhook[]>(path("get_webhooks")),
  createWebhook: (body: WebhookRequest) =>
    api.post<WebhookSecret>(path("post_webhooks"), body),
  updateWebhook: (id: string, body: WebhookRequest) =>
    api.put<Webhook>(path("put_webhooks_by_id", { id }), body),
  deleteWebhook: (id: string) =>
    api.del<void>(path("delete_webhooks_by_id", { id })),
  rotateWebhookSecret: (id: string) =>
    api.post<WebhookSecret>(path("post_webhooks_by_id_secret", { id }), {}),
  webhookDeliveries: (id: string) =>
    api.get<WebhookDelivery[]>(path("get_webhooks_by_id_deliveries", { id })),
  cancelInboxEvent: (id: string) =>
    api.del<void>(path("delete_inbox_events_by_id", { id })),
  retryInboxEvent: (id: string) =>
    api.post<void>(path("post_inbox_events_by_id_retry", { id }), {}),
  /** Runtime plugins found in the server's plugins dir, with the caller's
   * enabled flag. */
  plugins: () => api.get<PluginInfo[]>("/plugins"),
  /** Every plugin with its source and instance toggle (admin). */
  adminPlugins: () => api.get<AdminPluginInfo[]>("/admin/plugins"),
  /** Install or upgrade a plugin from an https archive URL (admin). */
  installPluginFromUrl: (url: string) =>
    api.post<AdminPluginInfo>("/admin/plugins", { url } satisfies PluginInstallRequest),
  /** The published plugin catalog, annotated with what is installed (admin). */
  adminPluginCatalog: () => api.get<CatalogPluginInfo[]>("/admin/plugins/catalog"),
  /** Install or upgrade a published plugin; the server resolves its URL and
   * sha256 from its own catalog (admin). */
  installPluginFromCatalog: (catalog: string) =>
    api.post<AdminPluginInfo>("/admin/plugins", { catalog } satisfies PluginCatalogInstallRequest),
  /** Install or upgrade a plugin from an uploaded `.tar.gz` (admin). */
  installPluginUpload: (file: File) => {
    const form = new FormData();
    form.append("file", file, file.name);
    return api.postForm<AdminPluginInfo>("/admin/plugins", form);
  },
  setPluginInstanceEnabled: (id: string, enabled: boolean) =>
    api.patch<AdminPluginInfo>(`/admin/plugins/${encodeURIComponent(id)}`, {
      enabled,
    } satisfies PluginEnableRequest),
  uninstallPlugin: (id: string) => api.del<void>(`/admin/plugins/${encodeURIComponent(id)}`),
  /** A plugin's instance-level settings: declarations, non-secret values and
   * which secrets are set (admin). */
  pluginInstanceSettings: (id: string) =>
    api.get<PluginInstanceSettings>(`/admin/plugins/${encodeURIComponent(id)}/settings`),
  /** Patch instance-level settings: an empty value clears a key, omitted keys
   * keep theirs (admin). */
  savePluginInstanceSettings: (id: string, values: Record<string, string>) =>
    api.put<PluginInstanceSettings>(`/admin/plugins/${encodeURIComponent(id)}/settings`, {
      values,
    } satisfies PluginInstanceSettingsRequest),
  /** Rotate the backend-proxy secret; the response is the only time it is
   * readable (admin). */
  rotatePluginProxySecret: (id: string) =>
    api.post<PluginProxySecret>(`/admin/plugins/${encodeURIComponent(id)}/proxy-secret`, {}),
  /** The caller's reusable context items (memory notes, prompt templates). */
  /** `everyone`: every user's items (admin). */
  contextItems: (everyone = false) =>
    api.get<ContextItem[]>(everyone ? "/context?owners=all" : "/context"),
  createContextItem: (body: ContextItemSpec) =>
    api.post<SavedContextItem>("/context", body),
  updateContextItem: (id: string, body: UpdateContextItemRequest) =>
    api.patch<SavedContextItem>(`/context/${id}`, body),
  deleteContextItem: (id: string) => api.del<void>(`/context/${id}`),
  /** One match edit over many items; each answers for itself. */
  bulkUpdateContext: (body: BulkContextUpdate) =>
    api.patch<BulkContextResponse>("/context", body),
  /** The rules a spawn into these coordinates gets, and the memories it
   * pre-checks. Empty values are left out of the query. */
  resolveContext: (q: Record<string, string>) =>
    api.get<ResolvedContextResponse>(
      `/context/resolve?${new URLSearchParams(
        Object.entries(q).filter(([, v]) => !!v),
      ).toString()}`,
    ),
  contextRevisions: (id: string) =>
    api.get<ContextRevision[]>(`/context/${encodeURIComponent(id)}/revisions`),
  machineGroups: () => api.get<MachineGroup[]>("/context/groups"),
  createMachineGroup: (body: MachineGroupSpec) =>
    api.post<MachineGroup>("/context/groups", body),
  updateMachineGroup: (id: string, body: MachineGroupSpec) =>
    api.patch<MachineGroup>(`/context/groups/${encodeURIComponent(id)}`, body),
  deleteMachineGroup: (id: string) =>
    api.del<void>(`/context/groups/${encodeURIComponent(id)}`),
  approveContextPending: (id: string, seen: SettlePendingRequest = {}) =>
    api.post<SavedContextItem>(`/context/${id}/pending/approve`, seen),
  rejectContextPending: (id: string, seen: SettlePendingRequest = {}) =>
    api.post<SavedContextItem>(`/context/${id}/pending/reject`, seen),
  sessionContext: (sessionId: string) =>
    api.get<SessionContextResponse>(
      `/sessions/${encodeURIComponent(sessionId)}/context`,
    ),
  attachSessionContext: (sessionId: string, body: AttachContextRequest) =>
    api.post<AttachContextResponse>(
      `/sessions/${encodeURIComponent(sessionId)}/context`,
      body,
    ),

  /** The caller's spawn profiles, oldest first. */
  profiles: () => api.get<SessionProfile[]>(path("get_profiles")),
  createProfile: (body: CreateProfileRequest) =>
    api.post<SessionProfile>(path("post_profiles"), body),
  updateProfile: (id: string, body: UpdateProfileRequest) =>
    api.patch<SessionProfile>(path("patch_profiles_by_id", { id }), body),
  deleteProfile: (id: string) =>
    api.del<void>(path("delete_profiles_by_id", { id })),
  reorderProfiles: (body: ReorderProfilesRequest) =>
    api.put<SessionProfile[]>(path("put_profiles_order"), body),
  /** Token totals across rolling windows for the Overview. `tzOffset` is
   * `Date.getTimezoneOffset()` — only used to anchor "today" to local midnight. */
  tokenStats: (tzOffset: number, users: readonly string[] = []) =>
    api.get<TokenUsageWindows>("/sessions/stats/tokens", {
      tz_offset: tzOffset,
      users: usersParam(users),
    }),
  /** Overview usage analytics: tokens-over-time buckets, per-model
   * breakdown, and an hour-of-week activity heatmap. `days` sets the range +
   * bucket granularity; `tzOffset` anchors buckets/heatmap to local time. */
  usageAnalytics: (days: number, tzOffset: number, users: readonly string[] = []) =>
    api.get<UsageAnalytics>("/sessions/stats/usage", {
      days,
      tz_offset: tzOffset,
      users: usersParam(users),
    }),
  // Full-transcript substring search. `includeArchived` sets scope
  // (live-only vs all); an empty `q` with `includeArchived` browses the
  // archive. Offset-paginated.
  searchSessions: (
    q: string,
    includeArchived: boolean,
    limit: number,
    offset: number,
    cursor: string | null,
    signal?: AbortSignal,
    showHidden?: boolean,
    excludeDispatched?: boolean,
    startedBy?: "mine" | "scheduled",
  ) =>
    api.get<SessionListResponse>(
      "/sessions/search",
      {
        q: q || undefined,
        include_archived: includeArchived || undefined,
        show_hidden: showHidden || undefined,
        exclude_dispatched: excludeDispatched || undefined,
        started_by: startedBy,
        limit,
        offset: cursor ? undefined : offset,
        cursor: cursor ?? undefined,
      },
      withSearchTimeout(signal),
    ),
  searchFieldValues: (field: string, q: string, context?: string) =>
    api.get<string[]>("/sessions/search/values", {
      field,
      q: q || undefined,
      context: context || undefined,
    }),
  session: (id: string) => api.get<SessionListItem>(`/sessions/${id}`),
  /** Mark this session's messages seen for the caller — clears its
   *  unread badge on the next `/sessions` refetch. */
  markSeen: (id: string) => api.post<void>(`/sessions/${id}/seen`),
  conversation: (
    id: string,
    opts?: {
      limit?: number;
      before?: number;
      after?: number;
      /** `asc` takes the OLDEST `limit` events; default `desc` (newest). The
       *  response is oldest-first either way. */
      order?: "asc" | "desc";
    },
  ) =>
    api.get<AgentEvent[]>(`/sessions/${id}/conversation`, {
      limit: opts?.limit,
      before: opts?.before,
      after: opts?.after,
      order: opts?.order,
    }),
  /** The follow-up line ending at `id`, root first, newest page first: pass
   *  `next_cursor` back as `cursor` for the entries before it. */
  threadConversation: (id: string, opts?: { limit?: number; cursor?: string }) =>
    api.get<ThreadConversationPage>(`/sessions/${id}/conversation`, {
      thread: 1,
      limit: opts?.limit,
      cursor: opts?.cursor,
    }),
  /** Follow `id` up server-side: collect, spawn, archive once registered.
   *  The same `idempotency_key` again answers the same op. */
  followup: (id: string, body: FollowupRequest) =>
    api.post<FollowupResponse>(`/sessions/${id}/followup`, body),
  /** Both fields null clears this session's override. */
  putSessionVoice: (id: string, body: import("@bindings/VoiceOverride").VoiceOverride) =>
    api.put<SessionListItem>(path("put_sessions_by_id_voice", { id }), body),
  setAutoFollowup: (id: string, body: AutoFollowupOverride) =>
    api.put<SessionListItem>(`/sessions/${id}/auto-followup`, body),
  /** Find-in-conversation hit list for ONE session, oldest → newest. The
   *  server is the source of truth for the total: the DOM only holds the
   *  currently paged window. */
  conversationSearch: (
    id: string,
    q: string,
    limit?: number,
    signal?: AbortSignal,
  ) =>
    api.get<ConversationSearchResponse>(
      `/sessions/${id}/search`,
      { q, limit },
      withSearchTimeout(signal),
    ),
  messagePins: (id: string) =>
    api.get<MessagePin[]>(`/sessions/${id}/pins`),
  pinMessage: (id: string, seq: number, messageId?: string | null) =>
    api.post<MessagePin>(`/sessions/${id}/pins`, {
      seq,
      message_id: messageId ?? null,
    }),
  unpinMessage: (id: string, seq: number) =>
    api.del<void>(`/sessions/${id}/pins/${seq}`),
  /** What the agent is waiting on from the user. The WS only pushes changes, so
   *  an opening pane reads the list once here. */
  userActions: (id: string) =>
    api.get<UserActionList>(`/sessions/${id}/user-actions`),
  /** Stored at once, delivered to the agent a few seconds later. */
  answerUserAction: (id: string, actionId: string, answer: AnswerUserActionRequest) =>
    api.post<UserActionAnswered>(`/sessions/${id}/user-actions/${actionId}/answer`, answer),
  takeBackAnswer: (id: string, actionId: string) =>
    api.del<UserActionAnswered>(`/sessions/${id}/user-actions/${actionId}/answer`),
  tickUserAction: (id: string, actionId: string, status: UserActionStatus) =>
    api.post<UserActionList>(`/sessions/${id}/user-actions/${actionId}/tick`, {
      status,
    }),
  notifications: (q: { state?: "open" | "all"; limit?: number; before?: string } = {}) =>
    api.get<NotificationList>(path("get_notifications"), q),
  readNotification: (id: string) =>
    api.post<NotificationTransition>(path("post_notifications_by_id_read", { id })),
  actNotification: (id: string, body: NotificationActRequest) =>
    api.post<NotificationTransition>(path("post_notifications_by_id_act", { id }), body),
  dismissNotification: (id: string, confirm = false) =>
    api.post<NotificationTransition>(
      path("post_notifications_by_id_dismiss", { id }) + (confirm ? "?confirm=true" : ""),
    ),
  notificationSettings: () =>
    api.get<NotificationSettings>(path("get_notifications_settings")),
  notificationEndpoints: () =>
    api.get<NotificationEndpoint[]>(path("get_notifications_endpoints")),
  createNotificationEndpoint: (body: CreateNotificationEndpoint) =>
    api.post<NotificationEndpoint>(path("post_notifications_endpoints"), body),
  deleteNotificationEndpoint: (id: string) =>
    api.del<void>(path("delete_notifications_endpoints_by_id", { id })),
  testNotificationEndpoint: (id: string) =>
    api.post<NotificationTestSent>(path("post_notifications_endpoints_by_id_test", { id })),
  /** One-call session diagnose: everything the daemon knows about
   *  the session — each fact dated + sourced, plus the arbitration verdict —
   *  merged with the server-side gateway/account binding facts. */
  sessionDiagnose: (id: string) =>
    api.get<SessionDiagnoseResponse>(`/sessions/${id}/diagnose`),
  /** Per-session Langfuse cost/usage rollup, proxied server-side so
   *  the project keys never reach the browser. */
  sessionLangfuse: (id: string) =>
    api.get<LangfuseSessionUsage>(`/sessions/${id}/langfuse`),
  /** The session's gateway tool-guard bypass, and whether the caller may lift it. */
  toolGuard: (id: string) =>
    api.get<import("@bindings/ToolGuardState").ToolGuardState>(
      path("get_sessions_by_id_tool_guard", { id }),
    ),
  putToolGuard: (id: string, bypass: boolean) =>
    api.put<import("@bindings/ToolGuardState").ToolGuardState>(
      path("put_sessions_by_id_tool_guard", { id }),
      { bypass } satisfies import("@bindings/ToolGuardRequest").ToolGuardRequest,
    ),
  /** What this session may have differently, and the safety settings it may not. */
  sessionSettings: (id: string) =>
    api.get<import("@bindings/SessionSettings").SessionSettings>(
      path("get_sessions_by_id_settings", { id }),
    ),
  putSessionSettings: (
    id: string,
    body: import("@bindings/SessionSettingsRequest").SessionSettingsRequest,
  ) =>
    api.put<import("@bindings/SessionSettings").SessionSettings>(
      path("put_sessions_by_id_settings", { id }),
      body,
    ),
  events: (query: Record<string, string>) => api.get<EventPage>("/events", query),
  sessionEvents: (id: string, query: Record<string, string> = {}) =>
    api.get<EventPage>(`/sessions/${encodeURIComponent(id)}/events`, query),
  machineEvents: (machineId: string, query: Record<string, string> = {}) =>
    api.get<EventPage>(`/machines/${encodeURIComponent(machineId)}/events`, query),
  recentDirs: (machineId: string) =>
    api.get<string[]>("/sessions/recent-dirs", {
      machine_id: machineId || undefined,
    }),
  /** Sub-directories of `path` on a machine, for the working-dir
   *  autocomplete in the spawn dialog. */
  machineDirs: (machineId: string, path: string) =>
    api.get<{ dirs: string[] }>(`/machines/${machineId}/fs/dirs`, { path }),
  /** Branch / detached HEAD of `path` on a machine (spawn dialog badge). */
  machineGitInfo: (machineId: string, path: string) =>
    api.get<GitInfo>(`/machines/${machineId}/fs/gitinfo`, { path }),
  /** Model + effort options for a harness picker, derived server-side. */
  harnessModels: (harness: string, machineId?: string, model?: string) =>
    api.get<HarnessModels>(`/models/${harness}`, {
      ...(machineId ? { machine_id: machineId } : {}),
      ...(model ? { model } : {}),
    }),
  /** The harness table: ids, families, capabilities and permission modes. */
  harnesses: () => api.get<HarnessDescriptor[]>("/harnesses"),
  /** Which harnesses one machine runs, with its enable/config pins. */
  machineAdapters: (machineId: string) =>
    api.get<MachineAdapterInfo[]>(`/machines/${encodeURIComponent(machineId)}/adapters`),
  /** Enable, disable or configure one harness on a machine (admin). */
  setMachineAdapter: (machineId: string, adapter: string, body: SetMachineAdapterRequest) =>
    api.put<MachineAdapterInfo[]>(
      `/machines/${encodeURIComponent(machineId)}/adapters/${encodeURIComponent(adapter)}`,
      body,
    ),
  /** Drop a machine's pin for one harness, back to the table default (admin). */
  resetMachineAdapter: (machineId: string, adapter: string) =>
    api.del<MachineAdapterInfo[]>(
      `/machines/${encodeURIComponent(machineId)}/adapters/${encodeURIComponent(adapter)}`,
    ),
  /** The quota-probe registry, for the account usage-probe picker. */
  usageProbes: () => api.get<UsageProbeInfo[]>("/meta/usage-probes"),
  /** Ask the machine's daemon to re-run codex `model/list`; the fresh
   *  catalog lands asynchronously. */
  refreshCodexModels: (machineId: string) =>
    api.post<void>(`/machines/${machineId}/codex-models/refresh`),
  users: () => api.get<UserRow[]>("/admin/users"),
  machines: (userId: string) =>
    api.get<MachineRow[]>(`/admin/users/${userId}/machines`),
  tokens: (userId: string) =>
    api.get<UserTokenRow[]>(`/admin/users/${userId}/tokens`),
  userPasskeys: (userId: string) =>
    api.get<PasskeyListResponse>(`/admin/users/${userId}/passkeys`),
  /** A user's scope ceiling. Self or admin. */
  userAcls: (userId: string) =>
    api.get<UserAclsResponse>(`/users/${userId}/acls`),
  /** A user's api_keys with their granted scopes. Self or admin. */
  userKeys: (userId: string) => api.get<ApiKeyRow[]>(`/users/${userId}/keys`),
  clientKeyPurge: (userId: string, keyId: string) =>
    api.get<ClientKeyPurge>(`/users/${userId}/keys/${keyId}/purge`),
  /** A user's dispatch policy, `null` when it dispatches unrestricted. Admin. */
  userDispatchPolicy: (userId: string) =>
    api.get<DispatchPolicy | null>(`/admin/users/${userId}/dispatch-policy`),
  /** Spawn on a machine. Always `multipart/form-data`: the JSON
   *  `SpawnRequest` rides in the `request` part, small files as file parts;
   *  large ones went up before and are named in it. */
  spawn: async (body: SpawnRequest, files: File[] = []) => {
    const started = await withFiles(
      files,
      (form) => api.postForm<SpawnResponse>("/sessions/spawn", form),
      () => spawnForm(body),
    );
    if (!body.save_draft) uploads.release(files);
    return started;
  },
  /** Stage mid-chat attachments for a running session. Same
   *  multipart shape + caps as spawn; resolves to the staged absolute paths
   *  on the session's machine, which the composer appends under the reply. */
  sessionAttachments: (sessionId: string) =>
    api.get<SessionAttachment[]>(`/sessions/${sessionId}/attachments`),
  stageFiles: (sessionId: string, files: File[]) => {
    return stageInGroups(sessionId, files);
  },
  /** Fork a conversation into a new session, optionally changing model/effort.
   *  Returns a `command_id` to await on the ws like spawn. */
  fork: (sessionId: string, body: ForkRequest) =>
    api.post<ForkResponse>(`/sessions/${sessionId}/fork`, body),
  sessionThread: (sessionId: string) =>
    api.get<SessionThreadResponse>(path("get_sessions_by_id_thread", { id: sessionId })),
  brief: (sessionId: string, maxBytes?: number, opts: { chain?: boolean } = {}) => {
    const q = new URLSearchParams();
    if (maxBytes) q.set("max_bytes", String(maxBytes));
    if (opts.chain) q.set("chain", "1");
    const qs = q.toString();
    return api.get<BriefResponse>(`/sessions/${sessionId}/brief${qs ? `?${qs}` : ""}`);
  },
  resume: (sessionId: string) =>
    api.post<SpawnResponse | undefined>(`/sessions/${sessionId}/resume`, {}),
  /** Rebind one of a session's per-family gateway bindings.
   *  Pure server-side rebind: the worker keeps running and its next upstream
   *  call in the target credential's family lands on `account` (a name or id);
   *  the other family's binding is untouched. 409 when the session carries no
   *  binding in that family. */
  switchAccount: (sessionId: string, account: string) =>
    api.post<void>(`/sessions/${sessionId}/switch-account`, { account }),
  sessionBindings: (sessionId: string) =>
    api.get<SessionBinding[]>(`/sessions/${sessionId}/bindings`),
  /** Launch a draft session: `env` wins over the draft's sealed env per name,
   *  account gateway tokens minted server-side at dispatch. The draft row is
   *  removed and a live session is born from the daemon. */
  launchDraft: (sessionId: string, env: Record<string, string> = {}) =>
    api.post<SpawnResponse>(`/sessions/${sessionId}/launch`, { env }),
  /** Queue a draft to launch at `launchAt` (RFC3339, at most 30 days out),
   *  replacing any schedule already on it. */
  scheduleDraftLaunch: (sessionId: string, launchAt: string) =>
    api.post<void>(`/sessions/${sessionId}/schedule-launch`, { launch_at: launchAt }),
  /** Drop a draft's queued launch, keeping the draft. */
  cancelDraftLaunch: (sessionId: string) =>
    api.post<void>(`/sessions/${sessionId}/cancel-launch`, {}),
  /** Discard (delete) a draft session row. */
  discardDraft: (sessionId: string) =>
    api.post<void>(`/sessions/${sessionId}/discard`, {}),
  /** Cancel a spawn queued for an offline machine. */
  cancelQueuedSpawn: (sessionId: string) =>
    api.post<void>(`/sessions/${sessionId}/discard`, {}),
  /** Replace a draft's stored spawn payload in place (edit / autosave). */
  updateDraft: (sessionId: string, body: SpawnRequest) =>
    api.put<SpawnResponse>(`/sessions/${sessionId}/draft`, body),
  /** Replace a draft's stored files with `files` (none clears them); the
   *  launch stages them like a direct spawn's uploads. */
  setDraftAttachments: (sessionId: string, files: File[]) => {
    return withFiles(files, (form) =>
      api.putForm<SessionAttachment[]>(`/sessions/${sessionId}/draft-attachments`, form),
    );
  },
  dispatch: (body: DispatchRequest) =>
    api.post<DispatchResponse>("/sessions/dispatch", body),
  /** Configured dispatcher ids (e.g. `["claude-worker"]`); empty when none. */
  dispatchers: () => api.get<string[]>("/sessions/dispatchers"),
  /** The caller's enrolled dispatchers with liveness. */
  userDispatchers: () => api.get<UserDispatcher[]>("/dispatchers"),
  /** Enroll a dispatcher; the key is returned ONCE and never echoed again. */
  enrollDispatcher: (body: {
    name: string;
    kind?: string;
    account?: string;
    provider?: string;
    pool?: string;
  }) =>
    api.post<EnrollDispatcherResponse>("/dispatcher/enroll", body),
  updateDispatcher: (id: string, body: RenameDispatcher) =>
    api.patch<UserDispatcher>(`/dispatchers/${id}`, body),
  deleteDispatcher: (id: string) => api.del<void>(`/dispatchers/${id}`),
  /** The caller's own OAuth accounts. Tokens never returned. */
  accounts: () => api.get<OAuthAccount[]>("/accounts"),
  /** Live launch-time redirect rules (all users' under the admin token). */
  redirects: () => api.get<AccountRedirect[]>("/redirects"),
  putRedirect: (accountId: string, body: PutRedirectRequest) =>
    api.put<AccountRedirect>(`/accounts/${accountId}/redirect`, body),
  deleteRedirect: (id: string) => api.del<void>(`/redirects/${id}`),
  toolPolicy: (accountId: string) =>
    api.get<ToolPolicy>(`/accounts/${accountId}/tool-policy`),
  putToolPolicy: (accountId: string, body: ToolPolicy) =>
    api.put<ToolPolicy>(`/accounts/${accountId}/tool-policy`, body),
  serviceTokens: (accountId: string) =>
    api.get<ServiceTokenRow[]>(path("get_accounts_by_id_service_tokens", { id: accountId })),
  mintServiceToken: (accountId: string, body: MintServiceTokenRequest) =>
    api.post<MintServiceTokenResponse>(
      path("post_accounts_by_id_service_tokens", { id: accountId }),
      body,
    ),
  revokeServiceToken: (accountId: string, tokenId: string) =>
    api.del<void>(
      path("delete_accounts_by_id_service_tokens_by_token", { id: accountId, token_id: tokenId }),
    ),
  /** The caller's account pools with their membership. */
  accountPools: () => api.get<AccountPoolView[]>("/account-pools"),
  /** Every pool's usage, aggregated per provider family (level, pace, wall). */
  accountPoolsUsage: () => api.get<PoolUsageView[]>("/account-pools/usage"),
  createAccountPool: (body: CreatePoolRequest) =>
    api.post<AccountPoolView>("/account-pools", body),
  updateAccountPool: (id: string, body: UpdatePoolRequest) =>
    api.patch<AccountPoolView>(`/account-pools/${id}`, body),
  deleteAccountPool: (id: string) => api.del<void>(`/account-pools/${id}`),
  /** Every mid-run account move this session made, newest first. */
  sessionRebinds: (id: string) =>
    api.get<SessionRebind[]>(`/sessions/${encodeURIComponent(id)}/rebinds`),
  /** The per-account settings catalog: exposable settings keys, the
   *  curated env allowlist, and the quiet-defaults preset — served from the
   *  server's embedded catalog so the editor can never drift from what the
   *  server validates on write. */
  settingsCatalog: (family = "anthropic") =>
    api.get<SettingsCatalogResponse>(
      `/accounts/settings-catalog?family=${encodeURIComponent(family)}`,
    ),
  /** Start a privacy scan over already-stored transcripts. `dry_run` reports
   *  counts and writes nothing; a real pass is irreversible. Returns the job;
   *  progress arrives through `privacyScanJob`. */
  startRescrub: (req: RescrubRequest) =>
    api.post<PrivacyScanJob>("/settings/rescrub", req),
  /** The caller's most recent scan, so reopening the page re-attaches to a job
   *  still running on some replica. */
  privacyScanJob: () => api.get<PrivacyScanJob | null>("/settings/rescrub"),
  cancelRescrub: () =>
    api.post<PrivacyScanJob | null>("/settings/rescrub/cancel"),
  createAccount: (body: CreateAccount) =>
    api.post<OAuthAccount>("/accounts", body),
  updateAccount: (id: string, body: UpdateAccount) =>
    api.patch<OAuthAccount>(`/accounts/${id}`, body),
  /** Edit one provider credential under an account. */
  updateProvider: (accountId: string, providerId: string, body: UpdateProvider) =>
    api.patch<AccountProvider>(`/accounts/${accountId}/providers/${providerId}`, body),
  /** Attach a provider credential to an existing account: the
   *  pasted-token / compatible-endpoint path. 409 on a family collision. */
  addProvider: (accountId: string, body: CreateProvider) =>
    api.post<AccountProvider>(`/accounts/${accountId}/providers`, body),
  /** Remove one provider credential; the identity + other providers stay. */
  deleteProvider: (accountId: string, providerId: string) =>
    api.del<void>(`/accounts/${accountId}/providers/${providerId}`),
  /** Re-parent a provider onto another account of the same owner. */
  moveProvider: (accountId: string, providerId: string, targetAccountId: string) =>
    api.post<AccountProvider>(`/accounts/${accountId}/providers/${providerId}/move`, {
      target_account_id: targetAccountId,
    }),
  deleteAccount: (id: string) => api.del<void>(`/accounts/${id}`),
  /** Current subscription usage for an account. Free + tokenless;
   *  the server slow-refreshes a cache so polling never spams upstream. */
  accountUsage: (id: string) => api.get<AccountUsage>(`/accounts/${id}/usage`),
  accountLimitReset: (id: string, creditId?: string | null) =>
    api.post<LimitResetResponse>(`/accounts/${id}/limit-reset`, { credit_id: creditId ?? null }),
  /** Generic resource sharing. `resourceType` is the DB kind
   *  (`account` | `machine` | `dispatcher` | `context_pack`); owner-scoped. */
  resourceShares: (resourceType: string, id: string) =>
    api.get<ResourceShareInfo[]>(`/${resourceType}/${id}/shares`),
  grantResourceShare: (resourceType: string, id: string, body: GrantShare) =>
    api.post<ResourceShareInfo>(`/${resourceType}/${id}/shares`, body),
  revokeResourceShare: (resourceType: string, id: string, userId: string) =>
    api.del<void>(`/${resourceType}/${id}/shares/${userId}`),
  oauthStart: (provider: string, userId?: string, accountId?: string) =>
    api.post<OAuthStartResponse>("/accounts/oauth/start", {
      provider,
      user_id: userId,
      // Attach target: finish lands the credential as a provider
      // under this existing account instead of creating a new identity.
      account_id: accountId,
    }),
  oauthFinish: (body: OAuthFinish) =>
    api.post<OAuthAccount>("/accounts/oauth/finish", body),
  /** The caller's daemon machines (every user's for an admin) with their
   *  last host CPU / memory / disk snapshot — Settings › Resource monitoring
   *  and the header gauge. */
  machineResources: () =>
    api.get<MachineResourcesRow[]>("/machines/resources"),
  /** Every spawnable machine across all active users — for the spawn picker.
   * Excludes server-managed machines (`ephemeral` worker pods and the per-user
   * `dispatch` machine): those aren't somewhere you'd start an interactive
   * session, only real enrolled daemons are. */
  allMachines: async (): Promise<MachineRow[]> => {
    const users = (await api.get<UserRow[]>("/admin/users")).filter(
      (u) => !u.revoked_at,
    );
    const lists = await Promise.all(
      users.map((u) => api.get<MachineRow[]>(`/admin/users/${u.id}/machines`)),
    );
    return lists
      .flat()
      .filter((m) => !m.revoked_at && !SYSTEM_MACHINE_KINDS.has(m.kind));
  },
};
