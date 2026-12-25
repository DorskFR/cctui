use std::path::Path;

use super::{
    AdapterEvent, Driver, ENDED_SUBAGENTS_TOLD_AGAIN, EndReason, PathBuf,
    SUBAGENT_CALL_TICKS_TO_END, SUBAGENT_IDLE_TICKS_TO_END, SUBAGENT_STALL_TICKS_TO_END,
    SessionMeta, SubagentState, json, transcript,
};

/// How many polls without a new line end a subagent with this transcript.
fn quiet_ticks_to_end(path: &Path) -> u32 {
    match transcript::last_step(path) {
        transcript::LastStep::Finished => SUBAGENT_IDLE_TICKS_TO_END,
        transcript::LastStep::Calling => SUBAGENT_CALL_TICKS_TO_END,
        transcript::LastStep::Other => SUBAGENT_STALL_TICKS_TO_END,
    }
}

impl Driver {
    /// The `meta.extra` a newly discovered subagent is announced with. The
    /// `.meta.json` sidecar supplies the agent type and the exact parent
    /// `Task` tool call; Workflow-tool agents add run context so the UI can
    /// group them under a named "Workflow: <name> (<runId>)" node. A
    /// workflow agent with no sidecar keeps the `workflow-subagent` default.
    pub(super) fn subagent_extra(
        agent_id: &str,
        workflow: Option<&transcript::WorkflowContext>,
        meta: Option<&transcript::SubagentMeta>,
    ) -> serde_json::Value {
        let mut extra = json!({ "subagent": true, "agent_id": agent_id });
        let obj = extra.as_object_mut().expect("json object literal");
        if let Some(wf) = workflow {
            obj.insert("workflow_run_id".into(), json!(wf.run_id));
            if let Some(name) = &wf.name {
                obj.insert("workflow_name".into(), json!(name));
            }
        }
        let agent_type = meta
            .and_then(|m| m.agent_type.clone())
            .or_else(|| workflow.is_some().then(|| "workflow-subagent".to_owned()));
        if let Some(agent_type) = agent_type {
            obj.insert("agent_type".into(), json!(agent_type));
        }
        if let Some(m) = meta {
            if let Some(tool_use_id) = &m.tool_use_id {
                obj.insert("tool_use_id".into(), json!(tool_use_id));
            }
            if let Some(parent_agent_id) = &m.parent_agent_id {
                obj.insert("parent_agent_id".into(), json!(parent_agent_id));
            }
            if let Some(depth) = m.spawn_depth {
                obj.insert("spawn_depth".into(), json!(depth));
            }
        }
        extra
    }

    /// Carry the sidecar's `description` on the ordinary session-name path, so
    /// it persists like any other name and a sidecarless subagent keeps the
    /// 6-char-id fallback.
    pub(super) fn subagent_name_status(agent_id: &str, name: String) -> AdapterEvent {
        crate::adapters::StatusFields { name: Some(name), ..Default::default() }.event(agent_id)
    }

    /// Discover and tail Task-tool subagents for every live parent session.
    /// Each subagent transcript lives at
    /// `<encoded-cwd>/<parent-session-id>/subagents/agent-<agentId>.jsonl`
    /// and reuses the standard transcript parser. Subagents are observe-only
    /// (no worker `short` → no command dispatch); lifecycle end is inferred
    /// from transcript quiescence.
    pub(super) async fn scan_subagents(&mut self, dirty_offsets: &mut bool) {
        // Snapshot parent locations to avoid borrowing `self` across the
        // `emit`/offset mutations below.
        let parents: Vec<(String, PathBuf, String)> = self
            .transcript_locations
            .values()
            .map(|loc| (loc.offset_key.clone(), loc.path.clone(), loc.cwd.clone()))
            .collect();

        for (parent_id, parent_path, cwd) in parents {
            let dir = transcript::subagents_dir(&parent_path);
            for entry in transcript::discover_subagents(&dir) {
                let transcript::SubagentEntry { agent_id, path, workflow, meta } = entry;
                // Offsets start empty in a new process: go on at the server's mark.
                self.resume_offset(&agent_id, &path);
                if self.ended_subagents.contains(&agent_id) {
                    // Ended, but its transcript grew since: it was still
                    // working (or got resumed). Re-announce it rather than
                    // leave a live subagent shown as finished.
                    let len = std::fs::metadata(&path).map_or(0, |m| m.len());
                    if len <= self.offsets.get(&agent_id) {
                        continue;
                    }
                    tracing::info!(%agent_id, "subagent transcript grew after its end; reviving");
                    self.ended_subagents.remove(&agent_id);
                }
                let known = self.subagents.get_mut(&agent_id);
                let known = known.map(|st| std::mem::take(&mut st.reannounce));
                if known.is_none() && self.was_over(&agent_id, &path) {
                    // The end is sent again: the server may have missed it.
                    self.end_subagent(agent_id).await;
                    continue;
                }
                if known.is_none() {
                    self.subagents.insert(
                        agent_id.clone(),
                        SubagentState {
                            parent_local_id: parent_id.clone(),
                            path: path.clone(),
                            idle_ticks: 0,
                            reannounce: false,
                        },
                    );
                }
                if known != Some(false) {
                    self.emit(AdapterEvent::SessionStarted {
                        local_id: agent_id.clone(),
                        meta: SessionMeta {
                            working_dir: Some(cwd.clone()),
                            parent_local_id: Some(parent_id.clone()),
                            extra: Self::subagent_extra(
                                &agent_id,
                                workflow.as_ref(),
                                meta.as_ref(),
                            ),
                        },
                    })
                    .await;
                    if let Some(name) = meta.as_ref().and_then(|m| m.description.clone()) {
                        self.emit(Self::subagent_name_status(&agent_id, name)).await;
                    }
                }

                let off = self.offsets.get(&agent_id);
                match transcript::tail_bounded(&path, &agent_id, off, super::LIVE_TAIL_BUDGET) {
                    Ok((events, new_off)) => {
                        let grew = new_off != off;
                        if grew {
                            self.offsets.set(agent_id.clone(), new_off);
                            self.server_marks.insert(agent_id.clone(), new_off);
                            *dirty_offsets = true;
                        }
                        for evt in events {
                            self.emit(evt).await;
                        }
                        if grew {
                            self.emit(AdapterEvent::TranscriptMark {
                                local_id: agent_id.clone(),
                                offset: new_off,
                            })
                            .await;
                        }
                        if let Some(st) = self.subagents.get_mut(&agent_id) {
                            st.idle_ticks = if grew { 0 } else { st.idle_ticks + 1 };
                        }
                    }
                    Err(err) => {
                        tracing::debug!(%err, path = %path.display(), "subagent tail failed");
                    }
                }
            }
        }

        // Quiescence-based end, the sooner the more the last entry looks like one.
        let done: Vec<String> = self
            .subagents
            .iter()
            .filter(|(_, st)| {
                st.idle_ticks >= SUBAGENT_IDLE_TICKS_TO_END
                    && st.idle_ticks >= quiet_ticks_to_end(&st.path)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for agent_id in done {
            self.end_subagent(agent_id).await;
        }
    }

    /// Whether a subagent this process sees for the first time was over before
    /// it started: read to its end, and silent for as long as the end of one
    /// that is watched takes. Announcing it would show it as running again.
    fn was_over(&self, agent_id: &str, path: &Path) -> bool {
        let Ok(meta) = std::fs::metadata(path) else { return false };
        if meta.len() > self.offsets.get(agent_id) {
            return false;
        }
        let Some(silent) = meta.modified().ok().and_then(|at| at.elapsed().ok()) else {
            return false;
        };
        let poll = self.cfg.poll_interval;
        silent >= poll * SUBAGENT_IDLE_TICKS_TO_END && silent >= poll * quiet_ticks_to_end(path)
    }

    pub(super) async fn tell_ends_again(&self) {
        for agent_id in &self.last_ended_subagents {
            if self.ended_subagents.contains(agent_id) {
                self.tell_end(agent_id.clone()).await;
            }
        }
    }

    async fn tell_end(&self, local_id: String) {
        self.emit(AdapterEvent::SessionEnded { local_id, reason: EndReason::Completed }).await;
    }

    async fn end_subagent(&mut self, agent_id: String) {
        self.subagents.remove(&agent_id);
        self.ended_subagents.insert(agent_id.clone());
        self.last_ended_subagents.retain(|id| *id != agent_id);
        if self.last_ended_subagents.len() >= ENDED_SUBAGENTS_TOLD_AGAIN {
            self.last_ended_subagents.pop_front();
        }
        self.last_ended_subagents.push_back(agent_id.clone());
        self.tell_end(agent_id).await;
    }

    /// End any still-tracked subagents whose parent has left the roster — a
    /// backstop for the quiescence heuristic so children never outlive their
    /// parent.
    pub(super) async fn end_subagents_of(&mut self, parent_local_id: &str) {
        let orphans: Vec<String> = self
            .subagents
            .iter()
            .filter(|(_, st)| st.parent_local_id == parent_local_id)
            .map(|(id, _)| id.clone())
            .collect();
        for agent_id in orphans {
            self.end_subagent(agent_id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    #[tokio::test]
    async fn subagent_discovered_as_nested_session() {
        let (mut d, mut rx) = driver();
        // Pre-create the subagent transcript so the first poll finds it.
        write_subagent(
            &d,
            "abcd1234",
            "a8412884de5cc5396",
            &[
                r#"{"type":"assistant","isSidechain":true,"agentId":"a8412884de5cc5396","message":{"content":[{"type":"text","text":"sub work"}]}}"#,
            ],
        );
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;

        let mut started_parent = false;
        let mut started_child = false;
        let mut child_text = false;
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::SessionStarted { local_id, meta } => {
                    if local_id == "a8412884de5cc5396" {
                        started_child = true;
                        assert_eq!(
                            meta.parent_local_id.as_deref(),
                            Some("abcd1234-uuid"),
                            "subagent must link to its parent session id"
                        );
                        assert_eq!(meta.working_dir.as_deref(), Some("/tmp"));
                    } else {
                        started_parent = true;
                    }
                }
                AdapterEvent::Message { local_id, .. } if local_id == "a8412884de5cc5396" => {
                    child_text = true;
                }
                _ => {}
            }
        }
        assert!(started_parent, "parent SessionStarted expected");
        assert!(started_child, "subagent SessionStarted expected");
        assert!(child_text, "subagent transcript should stream through");
    }

    #[tokio::test]
    async fn a_new_process_goes_on_at_the_servers_mark_of_a_subagent() {
        let agent = "a8412884de5cc5396";
        let line = |text: &str| {
            format!(
                r#"{{"type":"assistant","isSidechain":true,"agentId":"{agent}","message":{{"content":[{{"type":"text","text":"{text}"}}]}}}}"#
            )
        };
        let (mut d, mut rx) = driver();
        let (old, new) = (line("stored"), line("not stored yet"));
        write_subagent(&d, "abcd1234", agent, &[&old, &new]);
        let mark = u64::try_from(old.len() + 1).unwrap();
        d.apply_resume_marks(vec![(agent.to_owned(), mark)]).await;

        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;

        assert_eq!(drain_messages(&mut rx), ["not stored yet"]);
    }

    #[tokio::test]
    async fn workflow_subagent_carries_workflow_meta() {
        // a Workflow-tool agent under subagents/workflows/<runId>/ is
        // discovered and its SessionStarted meta.extra carries workflow context.
        use std::io::Write;
        let (mut d, mut rx) = driver();
        let sess = "abcd1234-uuid";
        let parent_path = transcript::transcript_path(&d.cfg.projects_root, "/tmp", sess);
        let run_dir = transcript::subagents_dir(&parent_path).join("workflows").join("wf_test123");
        std::fs::create_dir_all(&run_dir).unwrap();
        let mut f = std::fs::File::create(run_dir.join("agent-wfa.jsonl")).unwrap();
        f.write_all(br#"{"type":"assistant","isSidechain":true,"agentId":"wfa","message":{"content":[{"type":"text","text":"wf work"}]}}"#).unwrap();
        f.write_all(b"\n").unwrap();
        std::fs::write(
            run_dir.join("agent-wfa.meta.json"),
            br#"{"agentType":"workflow-subagent"}"#,
        )
        .unwrap();
        // Run-state with name (sibling: <session>/workflows/<runId>.json).
        let wf_state = parent_path.with_extension("").join("workflows");
        std::fs::create_dir_all(&wf_state).unwrap();
        std::fs::write(wf_state.join("wf_test123.json"), br#"{"name":"deep-research"}"#).unwrap();

        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;

        let mut extra = None;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::SessionStarted { local_id, meta } = evt
                && local_id == "wfa"
            {
                extra = Some(meta.extra);
            }
        }
        let extra = extra.expect("workflow subagent SessionStarted expected");
        assert_eq!(extra.get("subagent").and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(extra.get("workflow_run_id").and_then(|v| v.as_str()), Some("wf_test123"));
        assert_eq!(extra.get("workflow_name").and_then(|v| v.as_str()), Some("deep-research"));
        assert_eq!(extra.get("agent_type").and_then(|v| v.as_str()), Some("workflow-subagent"));
    }

    #[test]
    fn subagent_extra_carries_every_sidecar_field() {
        let meta = transcript::SubagentMeta {
            agent_type: Some("general-purpose".to_owned()),
            description: Some("Global competitors research".to_owned()),
            tool_use_id: Some("toolu_018vjjY9mx2Dfmjwv1mQs6nX".to_owned()),
            parent_agent_id: Some("af547156cb073af1e".to_owned()),
            spawn_depth: Some(2),
        };
        let extra = Driver::subagent_extra("a1e5bd", None, Some(&meta));
        assert_eq!(extra.get("subagent").and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(extra.get("agent_id").and_then(|v| v.as_str()), Some("a1e5bd"));
        assert_eq!(extra.get("agent_type").and_then(|v| v.as_str()), Some("general-purpose"));
        assert_eq!(
            extra.get("tool_use_id").and_then(|v| v.as_str()),
            Some("toolu_018vjjY9mx2Dfmjwv1mQs6nX")
        );
        assert_eq!(
            extra.get("parent_agent_id").and_then(|v| v.as_str()),
            Some("af547156cb073af1e")
        );
        assert_eq!(extra.get("spawn_depth").and_then(serde_json::Value::as_u64), Some(2));
        // `description` rides the Status name, never `extra`.
        assert_eq!(extra.get("description"), None);
        assert_eq!(extra.get("workflow_run_id"), None);
    }

    #[test]
    fn subagent_extra_without_a_sidecar_is_the_bare_marks() {
        let extra = Driver::subagent_extra("f00dca", None, None);
        assert_eq!(extra.get("subagent").and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(extra.get("agent_id").and_then(|v| v.as_str()), Some("f00dca"));
        for absent in ["agent_type", "tool_use_id", "parent_agent_id", "spawn_depth"] {
            assert_eq!(extra.get(absent), None, "{absent} must be absent");
        }
    }

    #[test]
    fn subagent_extra_defaults_the_type_for_a_sidecarless_workflow_agent() {
        let wf = transcript::WorkflowContext {
            run_id: "wf_test123".to_owned(),
            name: Some("deep-research".to_owned()),
        };
        let extra = Driver::subagent_extra("wfa", Some(&wf), None);
        assert_eq!(extra.get("workflow_run_id").and_then(|v| v.as_str()), Some("wf_test123"));
        assert_eq!(extra.get("workflow_name").and_then(|v| v.as_str()), Some("deep-research"));
        assert_eq!(extra.get("agent_type").and_then(|v| v.as_str()), Some("workflow-subagent"));

        // A sidecar on a workflow agent wins over that default.
        let meta = transcript::SubagentMeta {
            agent_type: Some("Explore".to_owned()),
            ..transcript::SubagentMeta::default()
        };
        let typed = Driver::subagent_extra("wfa", Some(&wf), Some(&meta));
        assert_eq!(typed.get("agent_type").and_then(|v| v.as_str()), Some("Explore"));

        // An unnamed run omits the name rather than emitting null.
        let anon = transcript::WorkflowContext { run_id: "wf_x".to_owned(), name: None };
        assert_eq!(Driver::subagent_extra("wfa", Some(&anon), None).get("workflow_name"), None);
    }

    #[test]
    fn subagent_name_status_sets_only_the_name() {
        let evt = Driver::subagent_name_status("a1e5bd", "Global competitors research".to_owned());
        let AdapterEvent::Status { local_id, name, tempo, state, activity, model, effort, .. } =
            evt
        else {
            panic!("expected a Status event");
        };
        assert_eq!(local_id, "a1e5bd");
        assert_eq!(name.as_deref(), Some("Global competitors research"));
        // Nothing else may be asserted by the rename — a Status carrying a
        // tempo or state here would move the subagent between buckets.
        assert!(tempo.is_none() && state.is_none() && activity.is_none());
        assert!(model.is_none() && effort.is_none());
    }

    #[tokio::test]
    async fn flat_task_subagent_is_named_from_its_sidecar() {
        // The sidecar name rides the ordinary Status path.
        let (mut d, mut rx) = driver();
        write_subagent(
            &d,
            "abcd1234",
            "a1e5bd0f2c3d4e5f6",
            &[
                r#"{"type":"assistant","isSidechain":true,"agentId":"a1e5bd0f2c3d4e5f6","message":{"content":[{"type":"text","text":"sub work"}]}}"#,
            ],
        );
        let parent_path =
            transcript::transcript_path(&d.cfg.projects_root, "/tmp", "abcd1234-uuid");
        std::fs::write(
            transcript::subagents_dir(&parent_path).join("agent-a1e5bd0f2c3d4e5f6.meta.json"),
            br#"{"agentType":"general-purpose","description":"Global competitors research",
                 "toolUseId":"toolu_018vjjY9mx2Dfmjwv1mQs6nX","spawnDepth":1}"#,
        )
        .unwrap();
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;

        let mut extra = None;
        let mut name = None;
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::SessionStarted { local_id, meta }
                    if local_id == "a1e5bd0f2c3d4e5f6" =>
                {
                    extra = Some(meta.extra);
                }
                AdapterEvent::Status { local_id, name: n, .. }
                    if local_id == "a1e5bd0f2c3d4e5f6" =>
                {
                    name = n;
                }
                _ => {}
            }
        }
        assert_eq!(name.as_deref(), Some("Global competitors research"));
        let extra = extra.expect("task subagent SessionStarted expected");
        assert_eq!(extra.get("subagent").and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(extra.get("agent_type").and_then(|v| v.as_str()), Some("general-purpose"));
        assert_eq!(
            extra.get("tool_use_id").and_then(|v| v.as_str()),
            Some("toolu_018vjjY9mx2Dfmjwv1mQs6nX")
        );
        assert_eq!(extra.get("spawn_depth").and_then(serde_json::Value::as_u64), Some(1));
        // No workflow run: this is the flat Task layout.
        assert_eq!(extra.get("workflow_run_id"), None);
    }

    #[tokio::test]
    async fn a_sidecarless_subagent_is_announced_unnamed() {
        // No sidecar means no name and no agent_type; the UI shows the 6-char id.
        let (mut d, mut rx) = driver();
        write_subagent(
            &d,
            "abcd1234",
            "f00dcafe12345678a",
            &[
                r#"{"type":"assistant","isSidechain":true,"agentId":"f00dcafe12345678a","message":{"content":[{"type":"text","text":"anon"}]}}"#,
            ],
        );
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;

        let mut extra = None;
        let mut named = false;
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AdapterEvent::SessionStarted { local_id, meta }
                    if local_id == "f00dcafe12345678a" =>
                {
                    extra = Some(meta.extra);
                }
                AdapterEvent::Status { local_id, name, .. } if local_id == "f00dcafe12345678a" => {
                    named |= name.is_some();
                }
                _ => {}
            }
        }
        let extra = extra.expect("subagent SessionStarted expected");
        assert!(!named, "a sidecarless subagent must not be given a name");
        assert_eq!(extra.get("subagent").and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(extra.get("agent_type"), None);
        assert_eq!(extra.get("tool_use_id"), None);
    }

    #[tokio::test]
    async fn subagent_announced_once_then_ends_on_quiescence() {
        let (mut d, mut rx) = driver();
        write_subagent(
            &d,
            "abcd1234",
            "deadbeefcafe00001",
            &[
                r#"{"type":"assistant","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"hi"}]}}"#,
            ],
        );
        // First poll: discover + announce.
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        // Drain.
        while rx.try_recv().is_ok() {}

        // Subsequent idle polls must NOT re-announce, and after the idle
        // threshold the subagent ends exactly once.
        let mut started_again = 0;
        let mut ended = 0;
        for _ in 0..(SUBAGENT_IDLE_TICKS_TO_END + 2) {
            d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
            while let Ok(evt) = rx.try_recv() {
                match evt {
                    AdapterEvent::SessionStarted { local_id, .. }
                        if local_id == "deadbeefcafe00001" =>
                    {
                        started_again += 1;
                    }
                    AdapterEvent::SessionEnded { local_id, .. }
                        if local_id == "deadbeefcafe00001" =>
                    {
                        ended += 1;
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(started_again, 0, "quiescent subagent must not be re-announced");
        assert_eq!(ended, 1, "subagent should end exactly once on quiescence");
    }

    #[tokio::test]
    async fn subagent_ends_when_parent_leaves_roster() {
        let (mut d, mut rx) = driver();
        write_subagent(
            &d,
            "abcd1234",
            "facefeed00001111a",
            &[r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#],
        );
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        while rx.try_recv().is_ok() {}
        // Parent disappears → its subagent must end too.
        d.apply_snapshot(vec![]).await;
        let mut child_ended = false;
        while let Ok(evt) = rx.try_recv() {
            if matches!(&evt, AdapterEvent::SessionEnded { local_id, .. } if local_id == "facefeed00001111a")
            {
                child_ended = true;
            }
        }
        assert!(child_ended, "subagent should end when its parent leaves the roster");
    }

    /// Count `SessionStarted` / `SessionEnded` for `agent` over `polls` idle
    /// snapshots of parent `abcd1234`.
    async fn lifecycle_over(
        d: &mut Driver,
        rx: &mut tokio::sync::mpsc::Receiver<AdapterEvent>,
        agent: &str,
        polls: u32,
    ) -> (u32, u32) {
        let (mut started, mut ended) = (0, 0);
        for _ in 0..polls {
            d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
            while let Ok(evt) = rx.try_recv() {
                match evt {
                    AdapterEvent::SessionStarted { local_id, .. } if local_id == agent => {
                        started += 1;
                    }
                    AdapterEvent::SessionEnded { local_id, .. } if local_id == agent => ended += 1,
                    _ => {}
                }
            }
        }
        (started, ended)
    }

    /// A subagent blocked in a long tool call writes nothing until the call
    /// returns. Its transcript closes on the pending `tool_use`, so it must not
    /// be ended after the short quiescence window.
    #[tokio::test]
    async fn subagent_in_a_long_tool_call_is_not_ended() {
        let (mut d, mut rx) = driver();
        let agent = "a0c0ffee000000001";
        write_subagent(
            &d,
            "abcd1234",
            agent,
            &[
                r#"{"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"bun test"}}]}}"#,
            ],
        );
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        while rx.try_recv().is_ok() {}
        let (_, ended) =
            lifecycle_over(&mut d, &mut rx, agent, SUBAGENT_STALL_TICKS_TO_END + 1).await;
        assert_eq!(ended, 0, "a subagent waiting on its tool call is still working");
    }

    /// The stall backstop still ends a subagent that stopped mid-turn for good.
    #[tokio::test]
    async fn subagent_stalled_mid_turn_ends_on_the_backstop() {
        let (mut d, mut rx) = driver();
        let agent = "a0c0ffee000000002";
        write_subagent(
            &d,
            "abcd1234",
            agent,
            &[
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}]}}"#,
            ],
        );
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        while rx.try_recv().is_ok() {}
        let (_, ended) =
            lifecycle_over(&mut d, &mut rx, agent, SUBAGENT_STALL_TICKS_TO_END + 1).await;
        assert_eq!(ended, 1, "the stall backstop ends a dead subagent exactly once");
    }

    /// An ended subagent whose transcript grows again is re-announced instead of
    /// staying shown as finished while it works.
    #[tokio::test]
    async fn ended_subagent_is_revived_when_its_transcript_grows() {
        let (mut d, mut rx) = driver();
        let agent = "a0c0ffee000000003";
        let done = r#"{"type":"assistant","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"done?"}]}}"#;
        write_subagent(&d, "abcd1234", agent, &[done]);
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        while rx.try_recv().is_ok() {}
        let (_, ended) =
            lifecycle_over(&mut d, &mut rx, agent, SUBAGENT_IDLE_TICKS_TO_END + 2).await;
        assert_eq!(ended, 1);
        d.reannounce_live().await;
        let told_again = lifecycle_over(&mut d, &mut rx, agent, 1).await;
        assert_eq!(told_again, (0, 1), "the connection may have been dead at its end");

        write_subagent(
            &d,
            "abcd1234",
            agent,
            &[
                done,
                r#"{"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","id":"toolu_2","name":"Bash","input":{"command":"ls"}}]}}"#,
            ],
        );
        let (started, ended) = lifecycle_over(&mut d, &mut rx, agent, 3).await;
        assert_eq!(started, 1, "a grown transcript re-announces the subagent once");
        assert_eq!(ended, 0);
        d.reannounce_live().await;
        assert_eq!(lifecycle_over(&mut d, &mut rx, agent, 1).await, (1, 0), "it works again");
    }

    /// After a restart the daemon knows no subagent. One that was over by then
    /// is not announced as running again; one that may still work is.
    #[tokio::test]
    async fn a_restart_does_not_revive_a_finished_subagent() {
        let done = r#"{"type":"assistant","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}}"#;
        let calling = r#"{"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]}}"#;
        let answered = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}]}}"#;
        let agent = "a0c0ffee000000005";
        let (soon, stalled) = (120, 3600);
        for (line, silent_secs, read, want) in [
            (done, soon, true, (0, 1)),
            (done, 0, true, (1, 0)),
            (done, soon, false, (1, 0)),
            (calling, soon, true, (1, 0)),
            (calling, stalled, true, (1, 0)),
            (calling, 7 * stalled, true, (0, 1)),
            (answered, stalled, true, (0, 1)),
        ] {
            let (mut d, mut rx) = driver();
            d.cfg.poll_interval = std::time::Duration::from_secs(2);
            write_subagent(&d, "abcd1234", agent, &[line]);
            let parent = transcript::transcript_path(&d.cfg.projects_root, "/tmp", "abcd1234-uuid");
            let path = transcript::subagents_dir(&parent).join(format!("agent-{agent}.jsonl"));
            let file = std::fs::File::options().append(true).open(&path).unwrap();
            let silent = std::time::Duration::from_secs(silent_secs);
            file.set_modified(std::time::SystemTime::now() - silent).unwrap();
            if read {
                d.offsets.set(agent.to_owned(), file.metadata().unwrap().len());
            }
            let got = lifecycle_over(&mut d, &mut rx, agent, 3).await;
            assert_eq!(got, want, "silent for {silent_secs} s, read: {read}, last line {line}");
        }
    }

    /// The server ends the row of a subagent when the daemon stays away too
    /// long; only its registration takes that back.
    #[tokio::test]
    async fn a_new_connection_hears_of_a_working_subagent_again() {
        let (mut d, mut rx) = driver();
        let agent = "a0c0ffee000000006";
        write_subagent(
            &d,
            "abcd1234",
            agent,
            &[
                r#"{"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]}}"#,
            ],
        );
        assert_eq!(lifecycle_over(&mut d, &mut rx, agent, 2).await, (1, 0));
        d.reannounce_live().await;
        assert_eq!(lifecycle_over(&mut d, &mut rx, agent, 3).await, (1, 0), "once, not each poll");
    }

    /// A subagent with a backlog larger than one poll's budget catches up over
    /// several polls, and each partial read counts as growth, not quiescence.
    #[tokio::test]
    async fn a_large_subagent_backlog_drains_over_several_polls() {
        let (mut d, mut rx) = driver();
        let agent = "a0c0ffee000000004";
        // ~16 KiB lines: ~16 per 256 KiB poll, well inside the test channel.
        let pad = "y".repeat(16 * 1024);
        let line = format!(
            r#"{{"type":"assistant","message":{{"stop_reason":"tool_use","content":[{{"type":"text","text":"{pad}"}}]}}}}"#
        );
        let lines: Vec<&str> = std::iter::repeat_n(line.as_str(), 60).collect();
        write_subagent(&d, "abcd1234", agent, &lines);
        let mut texts = 0;
        let mut polls_with_text = 0;
        for _ in 0..10 {
            d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
            let mut this_poll = 0;
            while let Ok(evt) = rx.try_recv() {
                if matches!(&evt, AdapterEvent::Message { local_id, .. } if local_id == agent) {
                    this_poll += 1;
                }
                assert!(
                    !matches!(&evt, AdapterEvent::SessionEnded { local_id, .. } if local_id == agent),
                    "a draining subagent is not quiescent"
                );
            }
            texts += this_poll;
            if this_poll > 0 {
                polls_with_text += 1;
            }
        }
        assert_eq!(texts, 60, "every line is delivered");
        assert!(polls_with_text >= 3, "~960 KiB at 256 KiB per poll: {polls_with_text} polls");
    }
}
