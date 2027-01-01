use super::first_context::NotBegun;
use super::settings::{
    LaunchPolicy, ensure_hook_settings, keep_spec_flags, resume_mode, with_daemon_path,
};
use super::{
    AdapterEvent, Arc, Context, DeferredDispatch, DispatchDoneTracker, Driver, Duration, EndReason,
    ForkParents, HookPosture, JobIds, LaunchArgs, LaunchEnv, Path, PathBuf, SpawnWatchdog,
    StateJson, agent_relay_config, build_session_context, dispatch_done, json, launch, mpsc,
    resolve_launch_env_for, socket, transcript,
};
use tracing::Instrument as _;

/// What a (re)launch needs once it leaves the driver loop.
#[derive(Clone)]
pub(super) struct Launcher {
    pub(super) server: Option<crate::client::ServerClient>,
    pub(super) machine_key: Option<String>,
    pub(super) events: mpsc::Sender<AdapterEvent>,
    pub(super) jobs_root: PathBuf,
    pub(super) projects_root: PathBuf,
    pub(super) hook_socket_path: PathBuf,
    pub(super) delivered: Arc<super::delivered::Delivered>,
    pub(super) fork_parent_by_short: ForkParents,
    pub(super) pulls: super::reseed::PullClock,
}

impl Launcher {
    /// Resume-on-reply: if `short` has no live worker, revive it
    /// before a reply is delivered. The claude control socket cannot wake an
    /// exited job itself — `attach`/`reply` both return ENOJOB; the picker's
    /// "enter to resume" is client-side. What does work (probed against
    /// claude v2.1.162) is a `dispatch` that reuses the dead job's identity:
    /// same `short`, the `resumeSessionId` from its on-disk `state.json`, and
    /// `--resume <id>` as the launch argv — the daemon spawns a fresh worker
    /// bound to the saved conversation, original transcript re-pinned.
    ///
    /// No-op (one cheap `has` round-trip) when the worker is alive.
    pub(super) async fn resume_if_hibernated(
        &self,
        sock: &std::path::Path,
        short: &str,
        local_id: &str,
        env: &std::collections::BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        self.resume_worker(sock, short, local_id, Some(local_id), None, env).await
    }

    /// The single source of gateway-routing env for every worker (re)launch:
    /// pull it from the server's durable `sessions.account_id` binding
    /// so routing survives a daemon / claude-daemon restart and session-id
    /// rotation, instead of trusting whatever env the triggering command carried.
    ///
    /// `hint` is that carried env (spawn `spec.env`, reply/resume push) — used as
    /// a fallback only when the authoritative pull is unavailable (older server,
    /// transient network) so a rollout or blip degrades to the prior push
    /// behavior rather than failing.
    ///
    /// Fail-closed: when the server reports the session IS account-bound but the
    /// resolved env is empty (account gone / unmintable), refuse the launch — a
    /// worker started without the gateway credential would silently route to the
    /// default upstream and 401. Returning `Err` aborts the dispatch loudly
    /// instead of producing another silent auth drop.
    pub(super) async fn resolve_launch_env(
        &self,
        local_id: &str,
        hint: &std::collections::BTreeMap<String, String>,
    ) -> anyhow::Result<LaunchEnv> {
        match resolve_launch_env_for(
            self.server.as_ref(),
            self.machine_key.as_ref(),
            local_id,
            hint,
        )
        .await
        {
            Ok(mut launch) => {
                with_daemon_path(
                    &mut launch.env,
                    &crate::childenv::child_path(),
                    launch.settings.as_ref(),
                );
                if launch.pulled {
                    self.pulls.note(local_id);
                }
                Ok(launch)
            }
            // Surface the fail-closed refusal as a visible failure state before
            // aborting, so the UI shows the account problem rather than the launch
            // silently dying.
            Err(e) => {
                let detail = if crate::adapters::gateway_env::is_timeout(&e) {
                    format!("launch refused: the server did not answer in time. ({e})")
                } else if e.is::<super::DenyRulesUnread>() {
                    format!("launch refused: {e}")
                } else {
                    format!(
                        "account-bound session refused: the server returned no gateway \
                         credential (account missing/unmintable). The worker was NOT \
                         launched on ambient credentials — reconnect the account in cctui. \
                         ({e})"
                    )
                };
                let _ = self
                    .events
                    .send(AdapterEvent::SessionEnded {
                        local_id: local_id.to_owned(),
                        reason: EndReason::Crashed { detail },
                    })
                    .await;
                Err(e)
            }
        }
    }

    /// Revive an exited worker bound to its saved conversation. Prefers the
    /// on-disk `state.json` (so `/clear`/`/compact`'s rotated `resumeSessionId`
    /// is honored); when it's gone — e.g. an archived session whose
    /// `claude rm` deleted the job metadata but left the transcript — falls back
    /// to the caller-supplied `(session_id, cwd)` from the server's DB row.
    /// No-op (one cheap `has` round-trip) when the worker is alive.
    pub(super) async fn resume_worker(
        &self,
        sock: &std::path::Path,
        short: &str,
        local_id: &str,
        fallback_session_id: Option<&str>,
        fallback_cwd: Option<&str>,
        env: &std::collections::BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let alive = |resp: &serde_json::Value| {
            resp.get("alive").and_then(serde_json::Value::as_bool).unwrap_or(false)
        };
        let has = socket::one_shot(sock, &json!({"proto":1,"op":"has","short":short})).await?;
        if alive(&has) {
            return Ok(());
        }
        // The roster still names the start of the worker that ended.
        let _ = socket::take_known_empty(short, None);

        // Re-derive the gateway env + per-account settings from the server's
        // durable binding, falling back to the pushed `env` hint if the pull is
        // unavailable — a cold-resume must never relaunch the worker with empty
        // env (it would 401). Fail-closed inside `resolve_launch_env`.
        let launch = self.resolve_launch_env(local_id, env).await?;

        // Re-apply the managed hook settings on cold resume so the revived worker
        // keeps its ask/permission/Stop hooks AND picks up the (possibly
        // refreshed) per-account settings the env pull re-served. Cold resume
        // has no `spec`: the policy comes from the server's record and the whip
        // posture from the sealed copy, never from the agent-writable settings.
        let seal_key = self.machine_key.as_deref();
        let posture = HookPosture::recover(short, seal_key, &launch)
            .with_context(|| format!("refusing to resume {short} without its hook policy"))?;
        let mode = resume_mode(short, seal_key, posture.whip, &launch)
            .with_context(|| format!("refusing to resume {short} without its permission mode"))?;
        // The server has one name for `auto` and `acceptEdits`.
        let reported = launch
            .permission_mode
            .map(cctui_proto::adapter::PermissionMode::claude_flag)
            .filter(|before| (*before, mode.as_deref()) != ("auto", Some("acceptEdits")));
        let env = launch.env;
        let st = StateJson::read(&self.jobs_root, short);
        // The relay is keyed by the cctui session id the server bound the
        // capability to, never a rotated `resumeSessionId`.
        let mcp_config =
            agent_relay_config(short, local_id, launch.spawn_capability.as_ref(), &launch.lent);
        let relay_session = mcp_config.is_some().then_some(local_id);
        // The conversation brings its model back, but neither a variant of it nor the effort.
        let not_begun = self.not_begun(short, local_id).filter(|_| st.is_none());
        let begins = not_begun.as_ref();
        let model = st.as_ref().and_then(|s| s.model.clone());
        let model = model.or_else(|| begins.and_then(|b| b.model.clone())).or_else(|| {
            super::settings::launched_variant(short, seal_key, launch.model.as_deref())
        });
        let effort = st
            .as_ref()
            .and_then(|s| s.effort.clone())
            .or_else(|| begins.and_then(|b| b.effort.clone()))
            .or_else(|| launch.effort.clone())
            .or_else(|| super::settings::launched_effort(short, seal_key));
        // Carry the gateway env + the session's model/effort (from `state.json`)
        // into the managed `--settings` file so a spare-claimed resume
        // keeps its routing env and model/effort — the settings file survives the
        // spare-claim, the dispatch `env` and a `--model` CLI arg do not.
        let settings_arg = ensure_hook_settings(
            &self.hook_socket_path,
            posture.whip,
            short,
            launch.settings.as_ref(),
            &env,
            model.as_deref(),
            effort.as_deref(),
            launch.whip_phrases.as_ref(),
            relay_session,
            LaunchPolicy { policy: posture.policy.as_ref(), seal_key, mode: mode.as_deref() },
        )?
        .to_string_lossy()
        .into_owned();

        // `/clear`/`/compact` rotate the live conversation into the id recorded
        // in `resumeSessionId`; resuming the stale spawn id would fork the
        // conversation back at the pre-reset state. When state.json is
        // gone, fall back to the id kept while it ran, then to the id/cwd the
        // server passed from its DB row.
        let session_id = st
            .as_ref()
            .and_then(|s| s.resume_session_id.clone().or_else(|| s.session_id.clone()))
            .or_else(|| super::conversation::kept_for(short, local_id, seal_key))
            .or_else(|| fallback_session_id.map(str::to_owned))
            .ok_or_else(|| {
                anyhow::anyhow!("no session id on disk or from caller to resume {short}")
            })?;
        let cwd = st
            .as_ref()
            .and_then(|s| s.cwd.clone())
            .or_else(|| begins.map(|b| b.cwd.clone()))
            .or_else(|| fallback_cwd.map(str::to_owned))
            .or_else(|| super::super::transcript::launch_cwd(&self.projects_root, local_id))
            .ok_or_else(|| anyhow::anyhow!("no cwd on disk or from caller to resume {short}"))?;

        // NB: resume deliberately does NOT pass `--model`/`--effort`.
        // Asserting `--model` on a `--resume` forces the claude
        // daemon down its spare-claim/cold relaunch, which does NOT reapply
        // cctui's dispatch gateway env (background workers don't inherit gateway
        // vars) — so the revived worker came up with no `ANTHROPIC_BASE_URL`/
        // token and 401ed/ConnectionRefused. The resumed session already carries
        // its model/effort in the transcript; only `spawn` seeds them as flags.
        let launch = LaunchArgs {
            settings_path: Some(settings_arg),
            plugin_dirs: launch.plugin_dirs,
            mcp_config,
            permission_flag: mode.clone(),
            ..begins.map_or_else(|| resume_launch(&session_id), |b| begin_launch(&session_id, b))
        };
        let ids = JobIds::existing(short, session_id);
        // `state.json` already exists for this short; the daemon keeps its
        // identity fields, so the seed is just protocol filler.
        let seed = begins.map_or_else(
            || json!({ "intent": st.as_ref().and_then(|s| s.intent.clone()).unwrap_or_default() }),
            |begins| seed_of(begins.name.as_deref(), None),
        );
        let req = launch::dispatch_request(&ids, &cwd, &launch, None, &env, &seed);
        let session_id = ids.session_id;
        super::super::canary::arm(local_id, short, &session_id, relay_session);
        let resp: serde_json::Value = socket::call(sock, &req)
            .await
            .with_context(|| format!("resume dispatch for hibernated session {short}"))?;
        tracing::info!(?resp, %short, %session_id, "resumed hibernated session via dispatch");
        if let Some(text) = reported
            .zip(mode.as_deref())
            .and_then(|(before, now)| super::settings::stricter_again(before, now))
            && super::settings::say_mode(short)
        {
            let payload = super::settings::mode_marker(&text);
            let _ = self.events.send(crate::adapters::message(local_id, payload)).await;
        }
        if served_by_spare(&resp) {
            super::super::canary::mark_spare(&session_id);
        }

        comes_alive(sock, short).await
    }

    fn not_begun(&self, short: &str, local_id: &str) -> Option<NotBegun> {
        let begun = transcript::newest_transcript_for_session(&self.projects_root, local_id);
        super::first_context::kept(short).filter(|_| begun.is_none())
    }
}

/// Wait (bounded) for the revived worker to report alive, then give the
/// PTY a moment to finish booting so the reply isn't swallowed by a
/// half-started claude. The next poll tick re-adds the short to the
/// roster and the `AttachManager`'s persistent attach keeps it awake.
async fn comes_alive(sock: &Path, short: &str) -> anyhow::Result<()> {
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Ok(resp) = socket::one_shot(sock, &json!({"proto":1,"op":"has","short":short})).await
            && resp.get("alive").and_then(serde_json::Value::as_bool).unwrap_or(false)
        {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            return Ok(());
        }
    }
    anyhow::bail!("resumed session {short} did not come alive within 10s");
}

/// Whether the claude daemon served a dispatch from a pre-warmed spare.
fn served_by_spare(resp: &serde_json::Value) -> bool {
    resp.get("via").and_then(serde_json::Value::as_str) == Some("spare")
}

impl Driver {
    pub(super) async fn resolve_launch_env(
        &self,
        local_id: &str,
        hint: &std::collections::BTreeMap<String, String>,
    ) -> anyhow::Result<LaunchEnv> {
        self.launcher().resolve_launch_env(local_id, hint).await
    }

    pub(super) async fn resume_worker(
        &self,
        sock: &std::path::Path,
        short: &str,
        local_id: &str,
        fallback_session_id: Option<&str>,
        fallback_cwd: Option<&str>,
        env: &std::collections::BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let launcher = self.launcher();
        launcher.resume_worker(sock, short, local_id, fallback_session_id, fallback_cwd, env).await
    }

    /// Dispatched-worker bring-up.
    ///
    /// A kube/docker worker pod is a peer machine whose daemon must *start* the
    /// dispatched session itself. The server pre-mints the session id + gateway
    /// token and tells the enrolled dispatcher to spawn the pod, but — unlike a
    /// desktop machine — it sends no WS `Spawn` command, because every
    /// dispatched pod registers under the single shared `dispatch` machine row
    /// and can't be addressed individually. So when the dispatcher-injected env
    /// (`SESSION_ID` + `TASK_PAYLOAD_JSON`) is present, we self-issue the exact
    /// control-socket `dispatch` a server-driven spawn would, reusing
    /// [`Self::prepare_spawn`] and forcing the pre-minted `session_id` so the
    /// gateway token resolves and the registered id matches the dispatch.
    ///
    /// Best-effort: any failure logs and lets the daemon keep observing — it
    /// never aborts `run`. A normal machine daemon lacks these env vars and is
    /// unaffected.
    // Linear startup-dispatch pipeline (read env → build spec → force session_id
    // → spawn) with best-effort bail-out logging at each step; complexity is the
    // env-validation branches, not nesting. Kept whole to preserve the dispatch flow.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn maybe_dispatch_on_start(&self) {
        let session_id = match std::env::var("SESSION_ID") {
            Ok(s) if !s.is_empty() => s,
            _ => return,
        };
        let payload_raw = match std::env::var("TASK_PAYLOAD_JSON") {
            Ok(s) if !s.is_empty() => s,
            _ => return,
        };
        let payload: serde_json::Value = match serde_json::from_str(&payload_raw) {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(%err, "dispatch-on-start: TASK_PAYLOAD_JSON is not valid JSON");
                return;
            }
        };
        if already_dispatched(&self.cfg.jobs_root, &session_id) {
            tracing::info!(
                session_id = %session_id,
                "dispatch-on-start: session already dispatched, not re-issuing the prompt"
            );
            return;
        }
        note_dispatched(&self.cfg.jobs_root, &session_id);
        let adapter = match crate::dispatch::DispatchAdapter::from_payload(&payload) {
            Ok(adapter) => adapter,
            Err(err) => {
                tracing::error!(%err, "dispatch-on-start: refusing the payload");
                crate::dispatch::write_failure(&payload, "dispatch", &err.to_string());
                return;
            }
        };
        let workdir = std::env::var("CCTUI_DISPATCH_WORKDIR").ok();
        let span = crate::adapter_runtime::boot_spawn_span(
            adapter.id(),
            &session_id,
            workdir.as_deref(),
            &payload,
        );
        if adapter.is_one_shot() {
            tracing::info!(session_id = %session_id, adapter = adapter.id(), "dispatch-on-start: launching one-shot dispatch");
            tokio::spawn(async move {
                let ran =
                    crate::dispatch::run_one_shot(adapter, &payload).instrument(span.clone()).await;
                crate::adapter_runtime::record_spawn_outcome(&span, ran.as_ref().err());
                if let Err(err) = ran {
                    tracing::error!(%err, adapter = adapter.id(), "dispatch-on-start: one-shot dispatch failed");
                    crate::dispatch::write_failure(
                        &payload,
                        &format!("{}-dispatch", adapter.id()),
                        &err.to_string(),
                    );
                }
            });
            return;
        }
        let spec = match Self::build_dispatch_spec(&payload) {
            Ok(spec) => spec,
            Err(err) => {
                tracing::error!(%err, "dispatch-on-start: could not build session spec");
                return;
            }
        };
        let sock = match self.ensure_socket().await {
            Ok(s) => s,
            Err(err) => {
                tracing::error!(%err, "dispatch-on-start: claude daemon socket unavailable");
                return;
            }
        };
        tracing::info!(session_id = %session_id, "dispatch-on-start: launching dispatched session");
        let flow = format!("{}-dispatch", adapter.id());
        let dispatched = self
            .dispatch_started_session(&sock, &spec, &session_id, |err| {
                crate::dispatch::write_failure(&payload, &flow, &format!("{err:#}"));
            })
            .instrument(span.clone())
            .await;
        crate::adapter_runtime::record_spawn_outcome(&span, dispatched.as_ref().err());
        if let Err(err) = dispatched {
            tracing::error!(%err, session_id = %session_id, "dispatch-on-start: spawn failed");
        } else {
            tracing::info!(session_id = %session_id, "dispatch-on-start: session dispatched");
            // Arm the turn-complete watcher for this — and only
            // this — session, so the pod entrypoint gets a done-signal when
            // the session settles idle after its work.
            let settle = dispatch_done::settle_from_env(
                std::env::var("CCTUI_DISPATCH_DONE_SETTLE_SECS").ok().as_deref(),
            );
            if let Ok(mut guard) = self.dispatch_done.lock() {
                *guard = Some(DispatchDoneTracker::new(&session_id, &self.cfg.jobs_root, settle));
            }
            self.arm_stuck_turn(&session_id);
        }
    }

    /// Prepare and send a dispatched pod's own session. A launch refused before
    /// anything reaches the claude daemon goes to `refused`, so the pod fails
    /// on the reason instead of waiting out its boot deadline.
    pub(super) async fn dispatch_started_session(
        &self,
        sock: &std::path::Path,
        spec: &cctui_proto::adapter::SessionSpec,
        session_id: &str,
        refused: impl FnOnce(&anyhow::Error),
    ) -> anyhow::Result<()> {
        let dispatch =
            self.prepare_spawn(sock, spec, Some(session_id)).await.inspect_err(refused)?;
        dispatch.send().await
    }

    /// Build a [`SessionSpec`](cctui_proto::adapter::SessionSpec) from the
    /// dispatcher's `TASK_PAYLOAD_JSON` (`prompt_file`/`prompt`, `model`,
    /// `effort`, `repo`, `env`). Working dir is `CCTUI_DISPATCH_WORKDIR`
    /// (default `/workspace`). Dispatched workers run headless, so the
    /// permission posture is `Yolo` (bypass — the pod is already sandboxed by
    /// landlock + seccomp + the guard-proxy).
    pub(super) fn build_dispatch_spec(
        payload: &serde_json::Value,
    ) -> anyhow::Result<cctui_proto::adapter::SessionSpec> {
        let prompt = Self::resolve_dispatch_prompt(payload)?;
        let workdir =
            std::env::var("CCTUI_DISPATCH_WORKDIR").unwrap_or_else(|_| "/workspace".to_owned());
        let env: std::collections::BTreeMap<String, String> = payload
            .get("env")
            .and_then(serde_json::Value::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let name = payload
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| std::env::var("TASK_NAME").ok().filter(|s| !s.is_empty()));
        Ok(cctui_proto::adapter::SessionSpec {
            adapter_id: cctui_proto::adapter::AdapterId("claude-code".to_owned()),
            working_dir: Some(workdir),
            prompt: Some(prompt),
            name,
            permission_mode: Some(cctui_proto::adapter::PermissionMode::Yolo),
            effort: payload
                .get("effort")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned),
            model: payload.get("model").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
            service_tier: None,
            env,
            bootstrap: serde_json::Value::Null,
            parent_local_id: None,
            hook_policy: cctui_proto::hook_policy::from_dispatch_payload(payload),
        })
    }

    /// Resolve the dispatched prompt: an inline `prompt`, else a `prompt_file`
    /// searched across `CCTUI_DISPATCH_PROMPT_DIRS` (default
    /// `/opt/context/prompts:/prompts`). An absolute `prompt_file` is read as-is.
    pub(super) fn resolve_dispatch_prompt(payload: &serde_json::Value) -> anyhow::Result<String> {
        crate::dispatch_codex::resolve_dispatch_prompt(payload)
    }

    /// Spawn a fresh claude session via the `dispatch` op on the `claude
    /// daemon` control socket — the same primitive claude's own `FleetView`
    /// uses (`source:"fleet"`). The new session surfaces in the next `list`
    /// poll and goes through the normal observe path; there is no separate
    /// ACK beyond the dispatch reply.
    ///
    /// The payload shape is the daemon's private, proto-gated dispatch
    /// record; `{op,cwd,prompt}` is rejected as `malformed request`. We mint
    /// the session id / short / nonce client-side exactly as claude does and
    /// hand the worker its launch argv.
    pub(super) async fn prepare_spawn(
        &self,
        sock: &std::path::Path,
        spec: &cctui_proto::adapter::SessionSpec,
        forced_session_id: Option<&str>,
    ) -> anyhow::Result<DeferredDispatch> {
        Box::pin(self.plan_spawn(sock, spec, forced_session_id)?.build()).await
    }

    /// The in-memory half of a spawn; the server pull, plugin mirroring and
    /// file writes wait for [`LaunchPlan::build`], off the loop.
    pub(super) fn plan_spawn(
        &self,
        sock: &std::path::Path,
        spec: &cctui_proto::adapter::SessionSpec,
        forced_session_id: Option<&str>,
    ) -> anyhow::Result<LaunchPlan> {
        let cwd = require_dir(spec.working_dir.as_deref(), "spawn")?.to_owned();
        let ids = launch::job_ids(forced_session_id);
        self.remember_launch_posture(&ids.short, spec);
        // A `CctuiAgent` child links to its caller through the same stash the
        // fork path uses: roster discovery emits the `SessionStarted` and has no
        // other way to know the spawn had a parent. Relation "subagent", not
        // "fork" — the webui nests subagents but renders forks as siblings.
        if let Some(parent) = spec.parent_local_id.as_deref()
            && let Ok(mut map) = self.fork_parent_by_short.lock()
        {
            map.insert(ids.short.clone(), (parent.to_owned(), "subagent"));
        }
        Ok(LaunchPlan {
            sock: sock.to_path_buf(),
            spec: spec.clone(),
            ids,
            cwd,
            launcher: self.launcher(),
            fork: None,
        })
    }

    /// Stash the launch model/effort and posture keyed by `short`: the Status
    /// emit falls back to them while `state.json` is still being written (or is
    /// transiently gone across a `/clear`), and the diagnose report reads them.
    pub(super) fn remember_launch_posture(
        &self,
        short: &str,
        spec: &cctui_proto::adapter::SessionSpec,
    ) {
        let model = spec.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
        let effort = spec.effort.as_deref().map(str::trim).filter(|e| !e.is_empty());
        if (model.is_some() || effort.is_some())
            && let Ok(mut map) = self.spawn_model_effort.lock()
        {
            map.insert(short.to_owned(), (model.map(str::to_owned), effort.map(str::to_owned)));
        }
        if let Some(mode) = spec.permission_mode
            && let Ok(mut map) = self.spawn_permission_mode.lock()
        {
            map.insert(short.to_owned(), super::super::diagnose::permission_label(mode).to_owned());
        }
        if spec.permission_mode == Some(cctui_proto::adapter::PermissionMode::Auto)
            && let Ok(mut watch) = self.auto_mode_watch.lock()
        {
            watch.arm(short);
        }
    }

    /// Fork an existing conversation into a brand-new claude session.
    ///
    /// Mirrors [`Self::prepare_spawn`] — mints a fresh `short`/`sessionId`/`nonce`
    /// and dispatches a new worker via the control socket — but prepends
    /// `--resume <parent-session-id> --fork-session` to the launch argv so claude
    /// copies the parent's history into the new session id, leaving the parent
    /// intact. `--model`/`--effort` from `spec` ride on top (this is the
    /// supported "switch model mid-conversation" path).
    ///
    /// The parent session id is resolved to the id claude should resume from:
    /// the parent's on-disk `resumeSessionId` when present (so a `/clear`ed or
    /// `/compact`ed parent forks from the live conversation, not the stale spawn
    /// id), else the parent's `sessionId`, else the `parent_local_id`
    /// itself (covers reopening an archived parent whose `state.json` was removed
    /// by `claude rm` but whose transcript still resumes).
    #[cfg(test)]
    pub(super) async fn prepare_fork(
        &self,
        sock: &std::path::Path,
        parent_local_id: &str,
        spec: &cctui_proto::adapter::SessionSpec,
        forced_session_id: Option<&str>,
        extract: Option<&cctui_proto::adapter::ForkExtract>,
    ) -> anyhow::Result<DeferredDispatch> {
        let plan = self.plan_fork(sock, parent_local_id, spec, forced_session_id, extract)?;
        Box::pin(plan.build()).await
    }

    pub(super) fn plan_fork(
        &self,
        sock: &std::path::Path,
        parent_local_id: &str,
        spec: &cctui_proto::adapter::SessionSpec,
        forced_session_id: Option<&str>,
        extract: Option<&cctui_proto::adapter::ForkExtract>,
    ) -> anyhow::Result<LaunchPlan> {
        let cwd = require_dir(spec.working_dir.as_deref(), "fork")?.to_owned();
        let resume_id = self
            .resolve_short_for_removal(parent_local_id)
            .ok()
            .and_then(|short| StateJson::read(&self.cfg.jobs_root, &short))
            .and_then(|st| st.resume_session_id.or(st.session_id))
            .unwrap_or_else(|| parent_local_id.to_owned());
        let ids = launch::job_ids(forced_session_id);
        self.remember_launch_posture(&ids.short, spec);
        Ok(LaunchPlan {
            sock: sock.to_path_buf(),
            spec: spec.clone(),
            ids,
            cwd,
            launcher: self.launcher(),
            fork: Some(ForkFrom {
                parent_local_id: parent_local_id.to_owned(),
                resume_id,
                extract: extract.cloned(),
            }),
        })
    }
}

pub(super) struct LaunchPlan {
    sock: PathBuf,
    spec: cctui_proto::adapter::SessionSpec,
    ids: JobIds,
    cwd: String,
    launcher: Launcher,
    fork: Option<ForkFrom>,
}

struct ForkFrom {
    parent_local_id: String,
    resume_id: String,
    extract: Option<cctui_proto::adapter::ForkExtract>,
}

impl LaunchPlan {
    pub(super) async fn build(self) -> anyhow::Result<DeferredDispatch> {
        let Self { sock, spec, ids, cwd, launcher, fork } = self;
        match fork {
            None => launcher.finish_spawn(sock, &spec, ids, &cwd).await,
            Some(from) => launcher.finish_fork(sock, &spec, ids, &cwd, from).await,
        }
    }

    /// [`Self::build`] and [`DeferredDispatch::send`] on their own task,
    /// reporting the outcome as the `CommandResult` for `command_id`.
    pub(super) fn run_detached(
        self,
        events: mpsc::Sender<AdapterEvent>,
        command_id: Option<uuid::Uuid>,
    ) {
        detach(events, command_id, self.launch());
    }

    async fn launch(self) -> anyhow::Result<()> {
        Box::pin(self.build()).await?.send().await
    }
}

fn detach<F>(events: mpsc::Sender<AdapterEvent>, command_id: Option<uuid::Uuid>, work: F)
where
    F: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    tokio::spawn(
        async move {
            let res = work.await;
            if let Err(err) = &res {
                tracing::warn!(%err, "command dispatch failed");
            }
            Driver::report_command(&events, command_id, res).await;
        }
        .instrument(tracing::Span::current()),
    );
}

impl Launcher {
    async fn finish_spawn(
        &self,
        sock: PathBuf,
        spec: &cctui_proto::adapter::SessionSpec,
        ids: JobIds,
        cwd: &str,
    ) -> anyhow::Result<DeferredDispatch> {
        let (short, session_id) = (ids.short.as_str(), ids.session_id.as_str());
        // Resolved before the managed settings file so the account settings are
        // merged under the managed hooks. Fail-closed: account-bound but
        // unmintable aborts rather than launching a worker that will 401.
        let launch_env = self.resolve_launch_env(session_id, &spec.env).await?;
        let mut launch = spawn_launch(spec, session_id);
        let model = (spec.model.as_deref(), spec.effort.as_deref());
        self.apply_launch_env(&mut launch, spec, &ids, &launch_env, model)?;
        let agent_tool = launch.mcp_config.is_some();
        // A staging failure is fatal: silently dropping an attachment the user
        // expects the worker to read would be worse.
        let staged = crate::adapters::uploads::stage_bootstrap(session_id, &spec.bootstrap)
            .inspect_err(|_| {
                crate::configsweep::remove_session_files(short);
            })?;
        let session_context = build_session_context(
            spec,
            cwd,
            &staged,
            launch_env.spawn_capability.as_ref().filter(|_| agent_tool),
            crate::preamble::merge(
                crate::preamble::context_block(Some(session_id), &launch_env.context),
                crate::preamble::context_tool_line(agent_tool, crate::serverfeatures::current()),
            )
            .as_deref(),
        );
        let prompt = match spec.prompt.as_deref().map(str::trim) {
            Some(b) if !b.is_empty() => Some(format!("{session_context}\n\n{b}")),
            // Files without a word are something to look at.
            _ if !staged.is_empty() => Some(session_context),
            _ => {
                let session = NotBegun {
                    context: session_context,
                    cwd: cwd.to_owned(),
                    name: spec.name.clone(),
                    model: spec.model.clone(),
                    effort: spec.effort.clone(),
                };
                match super::first_context::keep(short, &session) {
                    Ok(()) => None,
                    Err(err) => {
                        tracing::warn!(%short, %err, "session context not kept for the first message");
                        Some(session.context)
                    }
                }
            }
        };
        if let Some(prompt) = &prompt {
            self.delivered.note(session_id, prompt);
        }
        let req = launch::dispatch_request(
            &ids,
            cwd,
            &launch,
            prompt.as_deref(),
            &launch_env.env,
            &dispatch_seed(spec),
        );
        let gate = self.launch_gate(session_id, short, spec.model.as_deref());
        super::super::canary::arm(session_id, short, session_id, agent_tool.then_some(session_id));
        Ok(DeferredDispatch {
            sock,
            req,
            short: ids.short,
            what: format!("spawn in {cwd}"),
            session_id: ids.session_id,
            gate,
            watchdog: Some(self.watchdog()),
        })
    }

    /// Point `launch` at what the launch env grants: plugins, the agent relay and
    /// the managed settings file, whose first turn is held only when there is a
    /// relay to wait for.
    fn apply_launch_env(
        &self,
        launch: &mut LaunchArgs,
        spec: &cctui_proto::adapter::SessionSpec,
        ids: &JobIds,
        launch_env: &LaunchEnv,
        (model, effort): (Option<&str>, Option<&str>),
    ) -> anyhow::Result<()> {
        let (short, session_id) = (ids.short.as_str(), ids.session_id.as_str());
        launch.plugin_dirs.clone_from(&launch_env.plugin_dirs);
        launch.mcp_config = agent_relay_config(
            short,
            session_id,
            launch_env.spawn_capability.as_ref(),
            &launch_env.lent,
        );
        let settings = ensure_hook_settings(
            &self.hook_socket_path,
            spec.permission_mode.is_some_and(cctui_proto::adapter::PermissionMode::is_whip),
            short,
            launch_env.settings.as_ref(),
            &launch_env.env,
            model,
            effort,
            launch_env.whip_phrases.as_ref(),
            launch.mcp_config.is_some().then_some(session_id),
            LaunchPolicy {
                policy: spec.hook_policy.as_ref(),
                seal_key: self.machine_key.as_deref(),
                mode: spec.permission_mode.map(cctui_proto::adapter::PermissionMode::claude_flag),
            },
        )?;
        keep_spec_flags(short, spec, self.machine_key.as_deref());
        launch.settings_path = Some(settings.to_string_lossy().into_owned());
        Ok(())
    }

    fn watchdog(&self) -> SpawnWatchdog {
        SpawnWatchdog::new(self.jobs_root.clone())
            .with_server(self.server.as_ref().map(|s| s.base_url().to_owned()))
    }

    /// The limits gate for a launch, or `None` when no server is configured to
    /// ask — an unattached daemon launches unconditionally.
    fn launch_gate(
        &self,
        session_id: &str,
        short: &str,
        model: Option<&str>,
    ) -> Option<crate::preflight::Preflight> {
        let (server, machine_key) = (self.server.as_ref()?, self.machine_key.as_ref()?);
        Some(
            crate::preflight::Preflight::new(self.events.clone(), model.map(str::to_owned))
                .with_limits(Some(server), Some(machine_key.as_str()))
                .with_session(session_id)
                .with_card(short),
        )
    }

    /// Write a sliced copy of the parent transcript as the child's own
    /// `<child>.jsonl` for a subset fork. Reads the parent JSONL,
    /// keeps only the lines the `extract` selects, and writes the repaired
    /// slice to the child's path under the SAME encoded cwd. Writes are strictly
    /// to the new child file — the parent transcript is never touched.
    fn materialize_fork_slice(
        &self,
        cwd: &str,
        parent_session_id: &str,
        child_session_id: &str,
        extract: &cctui_proto::adapter::ForkExtract,
    ) -> anyhow::Result<()> {
        let parent_path = transcript::transcript_path(&self.projects_root, cwd, parent_session_id);
        let raw = std::fs::read_to_string(&parent_path).with_context(|| {
            format!("fork slice: read parent transcript {}", parent_path.display())
        })?;
        let lines: Vec<serde_json::Value> = raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()
            .with_context(|| format!("fork slice: parse {}", parent_path.display()))?;
        let kept = super::super::fork_slice::slice_transcript(&lines, extract, child_session_id)?;
        let child_path = transcript::transcript_path(&self.projects_root, cwd, child_session_id);
        if let Some(dir) = child_path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("fork slice: create child dir {}", dir.display()))?;
        }
        let body: String = kept.iter().map(|l| format!("{l}\n")).collect::<Vec<_>>().concat();
        std::fs::write(&child_path, body).with_context(|| {
            format!("fork slice: write child transcript {}", child_path.display())
        })?;
        tracing::info!(
            parent = %parent_path.display(),
            child = %child_path.display(),
            kept = kept.len(),
            mode = ?extract.mode,
            "materialized subset fork transcript"
        );
        Ok(())
    }

    async fn finish_fork(
        &self,
        sock: PathBuf,
        spec: &cctui_proto::adapter::SessionSpec,
        ids: JobIds,
        cwd: &str,
        from: ForkFrom,
    ) -> anyhow::Result<DeferredDispatch> {
        let ForkFrom { parent_local_id, resume_id, extract } = from;
        let (short, session_id) = (ids.short.as_str(), ids.session_id.as_str());
        if let Some(extract) = &extract {
            self.materialize_fork_slice(cwd, &resume_id, session_id, extract)?;
        }
        let mut launch = fork_launch(spec, &resume_id, session_id, extract.is_some());
        // The server binds the child before dispatch. Pull its own credential;
        // the pushed env covers a transient pull failure without reusing the
        // parent's token or confusing guard variables with authentication.
        let launch_env = self.resolve_launch_env(session_id, &spec.env).await?;
        // A fork's model and effort ride on its argv, never in the settings file.
        self.apply_launch_env(&mut launch, spec, &ids, &launch_env, (None, None))?;
        let prompt = spec.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty());
        if let Some(prompt) = prompt {
            self.delivered.note(session_id, prompt);
        }
        // Before dispatching: the roster-discovery emit can race in on the very
        // next poll and must find the link.
        if let Ok(mut map) = self.fork_parent_by_short.lock() {
            map.insert(short.to_owned(), (parent_local_id.clone(), "fork"));
        }
        let req = launch::dispatch_request(
            &ids,
            cwd,
            &launch,
            prompt,
            &launch_env.env,
            &dispatch_seed(spec),
        );
        super::super::canary::arm(
            session_id,
            short,
            session_id,
            launch.mcp_config.is_some().then_some(session_id),
        );
        tracing::info!(%cwd, %session_id, %parent_local_id, %resume_id, "fork prepared for control socket");
        let gate = self.launch_gate(session_id, short, spec.model.as_deref());
        Ok(DeferredDispatch {
            sock,
            req,
            short: ids.short,
            what: format!("fork of {parent_local_id} in {cwd}"),
            session_id: ids.session_id,
            gate,
            watchdog: Some(self.watchdog()),
        })
    }
}

impl DeferredDispatch {
    /// Send the dispatch, await the daemon's reply, then wait for the worker to
    /// actually start. An `ok:false` reply or a silent daemon (see
    /// [`socket::ONE_SHOT_TIMEOUT`]) is an error, and the worker's managed
    /// config files are swept so nothing dangles. A worker that never appears
    /// is an error carrying the claude-daemon log tail; its config files are
    /// kept, since the worker may still come up late.
    pub async fn send(self) -> anyhow::Result<()> {
        if let Some(gate) = &self.gate {
            let span = crate::adapter_runtime::child_span!("daemon.preflight", "Preflight::run");
            gate.run().instrument(span).await;
        }
        let resp: serde_json::Value = socket::call(&self.sock, &self.req)
            .await
            .inspect_err(|_| crate::configsweep::remove_session_files(&self.short))
            .with_context(|| format!("dispatch {}", self.what))?;
        tracing::info!(?resp, session_id = %self.session_id, "{} dispatched via control socket", self.what);
        if served_by_spare(&resp) {
            super::super::canary::mark_spare(&self.session_id);
        }
        if let Some(watchdog) = &self.watchdog {
            let span = crate::adapter_runtime::child_span!(
                "claude.spawn_confirm",
                "SpawnWatchdog::confirm"
            );
            if let Err(stall) = watchdog.confirm(&self.sock, &self.short).instrument(span).await {
                tracing::warn!(session_id = %self.session_id, short = %self.short, "{stall}");
                anyhow::bail!("{}: {stall}", self.what);
            }
            tracing::info!(session_id = %self.session_id, short = %self.short, "worker started");
        }
        Ok(())
    }

    /// [`send`](Self::send) on its own task, reporting the outcome as the
    /// `CommandResult` for `command_id`.
    #[cfg(test)]
    pub(super) fn run_detached(
        self,
        events: mpsc::Sender<AdapterEvent>,
        command_id: Option<uuid::Uuid>,
    ) {
        detach(events, command_id, self.send());
    }
}

pub(super) fn dispatch_marker_path(jobs_root: &Path, session_id: &str) -> PathBuf {
    jobs_root.join(".cctui-dispatched").join(session_id)
}

/// Whether `session_id` was already dispatched. `SESSION_ID`/`TASK_PAYLOAD_JSON`
/// survive the self-update execve, so without this the whole dispatch prompt is
/// re-sent every five minutes. The `state.json` signal backs up the marker if
/// its directory is wiped; the id is matched in full because an 8-hex job prefix
/// is shared, and a false positive would suppress a first dispatch.
pub(super) fn already_dispatched(jobs_root: &Path, session_id: &str) -> bool {
    if dispatch_marker_path(jobs_root, session_id).exists() {
        return true;
    }
    if session_id.len() < 8 {
        return false;
    }
    StateJson::read(jobs_root, &session_id[..8]).is_some_and(|st| {
        st.session_id.as_deref() == Some(session_id)
            || st.resume_session_id.as_deref() == Some(session_id)
    })
}

/// Record the dispatch before it is issued, not after: a crash between the
/// spawn and its acknowledgement must not buy a second full-context turn.
pub(super) fn note_dispatched(jobs_root: &Path, session_id: &str) {
    let path = dispatch_marker_path(jobs_root, session_id);
    let created = path.parent().map_or(Ok(()), std::fs::create_dir_all);
    if let Err(err) = created.and_then(|()| std::fs::write(&path, b"")) {
        tracing::warn!(%err, path = %path.display(), "dispatch-on-start: cannot write marker");
    }
}

pub(super) fn require_dir<'a>(cwd: Option<&'a str>, what: &str) -> anyhow::Result<&'a str> {
    let cwd = cwd.ok_or_else(|| anyhow::anyhow!("{what}: working_dir required"))?;
    if !std::path::Path::new(cwd).is_dir() {
        anyhow::bail!("{what}: working_dir does not exist or is not a directory: {cwd}");
    }
    Ok(cwd)
}

/// The daemon seeds `name`/`intent` into `state.json` from this; the staged
/// upload paths live in the launch prompt, not the display intent.
pub(super) fn dispatch_seed(spec: &cctui_proto::adapter::SessionSpec) -> serde_json::Value {
    seed_of(spec.name.as_deref(), spec.prompt.as_deref())
}

fn seed_of(name: Option<&str>, prompt: Option<&str>) -> serde_json::Value {
    let mut seed = serde_json::Map::new();
    seed.insert("intent".to_owned(), json!(prompt.or(name).unwrap_or_default()));
    if let Some(name) = name {
        seed.insert("name".to_owned(), json!(name));
        seed.insert("nameSource".to_owned(), json!("user"));
    }
    serde_json::Value::Object(seed)
}

/// `--session-id <id> --agent claude [--name] [--permission-mode]`, mirroring
/// claude's own fleet dispatch. Model/effort ride the managed `--settings`
/// file instead: the claude daemon applies it to a spare-claimed worker,
/// whereas a `--model` CLI arg forces the cold relaunch that drops the
/// dispatch gateway env.
pub(super) fn spawn_launch(
    spec: &cctui_proto::adapter::SessionSpec,
    session_id: &str,
) -> LaunchArgs {
    LaunchArgs {
        session_id: Some(session_id.to_owned()),
        model: None,
        effort: None,
        ..LaunchArgs::for_dispatch(spec)
    }
}

/// A subset fork's child transcript is a standalone slice, so it resumes
/// itself WITHOUT `--fork-session` (that flag branches off the parent's live
/// history). `--model`/`--effort` ride along: this is the supported "switch
/// model mid-conversation" path.
pub(super) fn fork_launch(
    spec: &cctui_proto::adapter::SessionSpec,
    resume_id: &str,
    session_id: &str,
    sliced: bool,
) -> LaunchArgs {
    LaunchArgs {
        session_id: Some(session_id.to_owned()),
        resume_from: Some(if sliced { session_id } else { resume_id }.to_owned()),
        fork: !sliced,
        ..LaunchArgs::for_dispatch(spec)
    }
}

/// A session without a message yet has nothing to resume: its worker starts as the first one did.
fn begin_launch(session_id: &str, session: &NotBegun) -> LaunchArgs {
    LaunchArgs {
        session_id: Some(session_id.to_owned()),
        name: session.name.clone(),
        ..LaunchArgs::default()
    }
}

pub(super) fn resume_launch(session_id: &str) -> LaunchArgs {
    LaunchArgs { resume_from: Some(session_id.to_owned()), ..LaunchArgs::default() }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    #[tokio::test]
    async fn a_detached_dispatch_to_a_dead_daemon_reports_a_failed_command_result() {
        let (tx, mut rx) = mpsc::channel(4);
        let command_id = uuid::Uuid::new_v4();
        deferred(std::env::temp_dir().join(format!("absent-{}.sock", uuid::Uuid::new_v4())))
            .run_detached(tx, Some(command_id));
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("a dead daemon must not hang the command")
            .expect("an outcome");
        match ev {
            AdapterEvent::CommandResult { command_id: got, ok, error } => {
                assert_eq!(got, command_id);
                assert!(!ok);
                assert!(error.is_some_and(|e| e.contains("spawn in /tmp")));
            }
            other => panic!("expected a CommandResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_detached_dispatch_reports_ok_once_the_daemon_answers() {
        let sock = crate::scratch::scratch("cctui-dd").join("d.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (r, mut w) = stream.into_split();
            let mut line = String::new();
            tokio::io::AsyncBufReadExt::read_line(&mut tokio::io::BufReader::new(r), &mut line)
                .await
                .unwrap();
            tokio::io::AsyncWriteExt::write_all(&mut w, b"{\"ok\":true}\n").await.unwrap();
        });
        let (tx, mut rx) = mpsc::channel(4);
        let command_id = uuid::Uuid::new_v4();
        deferred(sock).run_detached(tx, Some(command_id));
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("an outcome within the bound")
            .expect("an outcome");
        assert!(matches!(ev, AdapterEvent::CommandResult { ok: true, .. }), "{ev:?}");
    }

    /// A claude daemon that accepts every `dispatch` and answers `list` with
    /// `listed` — so the worker either shows up in the roster or never does.
    fn fake_daemon(listed: Vec<String>) -> PathBuf {
        let sock = crate::scratch::scratch("cctui-wd").join("d.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                let jobs: Vec<_> = listed.iter().map(|short| json!({ "short": short })).collect();
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut line = String::new();
                    let mut reader = tokio::io::BufReader::new(r);
                    tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line).await.unwrap();
                    let reply = if line.contains("\"list\"") {
                        json!({ "ok": true, "op": "list", "jobs": jobs })
                    } else {
                        json!({ "ok": true })
                    };
                    let reply = format!("{reply}\n");
                    tokio::io::AsyncWriteExt::write_all(&mut w, reply.as_bytes()).await.unwrap();
                });
            }
        });
        sock
    }

    fn watched(sock: PathBuf, log: &Path) -> DeferredDispatch {
        let mut dispatch = deferred(sock);
        let jobs_root =
            std::env::temp_dir().join(format!("cctui-wd-jobs-{}", uuid::Uuid::new_v4()));
        dispatch.watchdog = Some(
            SpawnWatchdog::new(jobs_root)
                .with_bounds(Duration::from_millis(300), Duration::from_millis(20))
                .with_logs(vec![log.to_path_buf()]),
        );
        dispatch
    }

    async fn command_result(rx: &mut mpsc::Receiver<AdapterEvent>) -> (bool, Option<String>) {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("an outcome within the bound")
            .expect("an outcome");
        match ev {
            AdapterEvent::CommandResult { ok, error, .. } => (ok, error),
            other => panic!("expected a CommandResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_accepted_dispatch_whose_worker_never_starts_fails_with_the_log_tail() {
        let log = crate::scratch::scratch("cctui-wd").join("daemon.log");
        std::fs::write(&log, "supervisor up\nError: spawn claude ENOENT\n").unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        watched(fake_daemon(Vec::new()), &log).run_detached(tx, Some(uuid::Uuid::new_v4()));
        let (ok, error) = command_result(&mut rx).await;
        assert!(!ok, "a dispatch the daemon merely accepted must not be reported launched");
        let error = error.expect("a failure detail");
        assert!(error.contains("spawn in /tmp"), "{error}");
        assert!(error.contains("never started"), "{error}");
        assert!(error.contains("Error: spawn claude ENOENT"), "{error}");
    }

    #[tokio::test]
    async fn an_accepted_dispatch_is_launched_once_the_worker_is_in_the_roster() {
        let log = crate::scratch::scratch("cctui-wd").join("daemon.log");
        let (tx, mut rx) = mpsc::channel(4);
        let short = "abcd1234".to_owned();
        let mut dispatch = watched(fake_daemon(vec![short.clone()]), &log);
        dispatch.short = short;
        dispatch.run_detached(tx, Some(uuid::Uuid::new_v4()));
        let (ok, error) = command_result(&mut rx).await;
        assert!(ok, "{error:?}");
    }

    #[test]
    fn a_dispatch_spec_carries_the_payload_hook_policy() {
        let policy = cctui_proto::hook_policy::HookPolicy {
            rules: vec![cctui_proto::hook_policy::no_direct_harness_rule()],
        };
        let payload = serde_json::json!({ "prompt": "go", "hook_policy": &policy });
        assert_eq!(Driver::build_dispatch_spec(&payload).expect("spec").hook_policy, Some(policy));
        let bare = serde_json::json!({ "prompt": "go" });
        assert_eq!(Driver::build_dispatch_spec(&bare).expect("spec").hook_policy, None);
    }

    #[test]
    fn dispatch_spec_built_from_payload_with_inline_prompt() {
        // the dispatcher injects prompt/model/effort/env inside
        // TASK_PAYLOAD_JSON; the daemon turns it into a headless SessionSpec.
        let payload = serde_json::json!({
            "prompt": "do the thing",
            "model": "opus",
            "effort": "low",
            "repo": "acme",
            "name": "triage-PROJ",
            "env": { "ANTHROPIC_BASE_URL": "https://x/gateway/anthropic", "ANTHROPIC_AUTH_TOKEN": "cctui_s_x" },
        });
        let spec = Driver::build_dispatch_spec(&payload).expect("spec");
        assert_eq!(spec.prompt.as_deref(), Some("do the thing"));
        assert_eq!(spec.model.as_deref(), Some("opus"));
        assert_eq!(spec.effort.as_deref(), Some("low"));
        assert_eq!(spec.name.as_deref(), Some("triage-PROJ"));
        assert_eq!(spec.adapter_id.0, "claude-code");
        assert!(matches!(spec.permission_mode, Some(cctui_proto::adapter::PermissionMode::Yolo)));
        assert_eq!(spec.env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str), Some("cctui_s_x"));
    }

    #[test]
    fn dispatch_prompt_reads_absolute_file() {
        let dir = std::env::temp_dir().join(format!("cctui-disp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("p.md");
        std::fs::write(&f, "PROMPT BODY").unwrap();
        let payload = serde_json::json!({ "prompt_file": f.to_str().unwrap() });
        assert_eq!(Driver::resolve_dispatch_prompt(&payload).unwrap(), "PROMPT BODY");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dispatch_prompt_errors_when_neither_present() {
        let payload = serde_json::json!({ "model": "opus" });
        assert!(Driver::resolve_dispatch_prompt(&payload).is_err());
    }

    #[test]
    fn a_dispatched_session_is_not_dispatched_again_after_a_reexec() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let session = "6e189420-f9a4-493f-b3d9-e0a80ac254c1";

        assert!(!already_dispatched(root, session), "a fresh pod must dispatch once");
        note_dispatched(root, session);
        assert!(already_dispatched(root, session), "the self-update re-exec must not re-dispatch");
        assert!(!already_dispatched(root, "11111111-2222-3333-4444-555555555555"));
    }

    #[test]
    fn a_live_job_for_the_session_counts_as_dispatched_without_a_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let session = "6e189420-f9a4-493f-b3d9-e0a80ac254c1";
        let job = root.join(&session[..8]);
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(job.join("state.json"), format!(r#"{{"sessionId":"{session}"}}"#)).unwrap();

        assert!(already_dispatched(root, session));

        let other = r#"{"sessionId":"6e189420-dead-dead-dead-deaddeaddead"}"#;
        std::fs::write(job.join("state.json"), other).unwrap();
        assert!(
            !already_dispatched(root, session),
            "a job merely sharing the 8-hex prefix must not suppress the first dispatch"
        );
    }

    #[test]
    fn the_dispatch_marker_is_not_mistaken_for_a_job_dir() {
        let tmp = tempfile::tempdir().unwrap();
        note_dispatched(tmp.path(), "6e189420-f9a4-493f-b3d9-e0a80ac254c1");
        let dir = dispatch_marker_path(tmp.path(), "x").parent().unwrap().to_owned();
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        assert!(crate::configsweep::short_of(&name).is_none(), "must not scan as a job short");
    }

    #[test]
    fn control_launch_argv_snapshot_spawn() {
        let spec = launch_argv_spec();
        let (args, respawn) =
            dispatched_argv(spawn_launch(&spec, "child"), true, Some("ctx\n\ngo"));
        assert_eq!(
            args,
            [
                "--session-id",
                "child",
                "--agent",
                "claude",
                "--name",
                "task",
                "--permission-mode",
                "auto",
                "--mcp-config",
                "/cfg/mcp.json",
                "--settings",
                "/cfg/settings.json",
                "--",
                "ctx\n\ngo",
            ]
        );
        assert_eq!(
            respawn,
            [
                "--agent",
                "claude",
                "--mcp-config",
                "/cfg/mcp.json",
                "--settings",
                "/cfg/settings.json"
            ]
        );
    }

    #[test]
    fn control_launch_argv_snapshot_fork() {
        let spec = launch_argv_spec();
        let (args, respawn) =
            dispatched_argv(fork_launch(&spec, "parent", "child", false), true, Some("go"));
        assert_eq!(
            args,
            [
                "--resume",
                "parent",
                "--fork-session",
                "--session-id",
                "child",
                "--agent",
                "claude",
                "--name",
                "task",
                "--permission-mode",
                "auto",
                "--effort",
                "high",
                "--model",
                "opus",
                "--mcp-config",
                "/cfg/mcp.json",
                "--settings",
                "/cfg/settings.json",
                "--",
                "go",
            ]
        );
        let fork_respawn = [
            "--agent",
            "claude",
            "--effort",
            "high",
            "--model",
            "opus",
            "--mcp-config",
            "/cfg/mcp.json",
            "--settings",
            "/cfg/settings.json",
        ];
        assert_eq!(respawn, fork_respawn);
    }

    #[test]
    fn control_launch_argv_snapshot_sliced_fork() {
        let spec = launch_argv_spec();
        let fork_respawn = [
            "--agent",
            "claude",
            "--effort",
            "high",
            "--model",
            "opus",
            "--mcp-config",
            "/cfg/mcp.json",
            "--settings",
            "/cfg/settings.json",
        ];
        let (args, respawn) =
            dispatched_argv(fork_launch(&spec, "parent", "child", true), true, None);
        assert_eq!(
            args,
            [
                "--resume",
                "child",
                "--session-id",
                "child",
                "--agent",
                "claude",
                "--name",
                "task",
                "--permission-mode",
                "auto",
                "--effort",
                "high",
                "--model",
                "opus",
                "--mcp-config",
                "/cfg/mcp.json",
                "--settings",
                "/cfg/settings.json",
            ]
        );
        assert_eq!(respawn, fork_respawn);
    }

    #[test]
    fn control_launch_argv_snapshot_resume() {
        let (args, respawn) = dispatched_argv(resume_launch("child"), false, None);
        assert_eq!(
            args,
            ["--resume", "child", "--agent", "claude", "--settings", "/cfg/settings.json"]
        );
        assert_eq!(respawn, ["--agent", "claude", "--settings", "/cfg/settings.json"]);
    }

    #[test]
    fn dispatch_seed_names_the_session_when_given() {
        let spec = launch_argv_spec();
        assert_eq!(
            dispatch_seed(&spec),
            json!({"intent": "go", "name": "task", "nameSource": "user"})
        );
        let unnamed = cctui_proto::adapter::SessionSpec { name: None, prompt: None, ..spec };
        assert_eq!(dispatch_seed(&unnamed), json!({"intent": ""}));
    }
}
