//! What the two drivers that own their `claude` children share: the launch
//! environment, and the ask/permission hook listener the `--settings` file of
//! every child points at.

use std::collections::BTreeMap;

use cctui_proto::adapter::{AdapterEvent, SessionSpec};
use cctui_proto::api::SessionContextItem;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::HookBus;
use super::control::DriverConfig;
use crate::adapter_runtime::AdapterCtx;
use crate::adapters::StatusFields;

/// Both drivers deref to this. Hooks resolve through the session map, which is
/// an identity mapping here: a session is keyed by its full session id.
pub(super) struct Hooked {
    /// Names the driver in logs.
    mode: &'static str,
    pub(super) cfg: DriverConfig,
    pub(super) events: mpsc::Sender<AdapterEvent>,
    pub(super) shutdown: CancellationToken,
    server: Option<crate::client::ServerClient>,
    pub(super) machine_key: Option<String>,
    /// Its hook log stays unread: only the bg driver serves diagnose.
    bus: HookBus,
}

pub(super) fn short_of(session_id: &str) -> &str {
    &session_id[..8.min(session_id.len())]
}

pub(super) fn spawn_dir(spec: &SessionSpec) -> anyhow::Result<String> {
    let cwd =
        spec.working_dir.clone().ok_or_else(|| anyhow::anyhow!("spawn: working_dir required"))?;
    if !std::path::Path::new(&cwd).is_dir() {
        anyhow::bail!("spawn: working_dir does not exist or is not a directory: {cwd}");
    }
    Ok(cwd)
}

/// The first turn of a spawn: its prompt behind the session's context, with the
/// files it came with staged and listed. A fork starts from a copy of its
/// parent's conversation, which holds the context already. A command stays one,
/// so nothing goes ahead of it, and a spawn without a message opens no turn.
pub(super) fn first_turn(
    session_id: &str,
    spec: &SessionSpec,
    context: &[SessionContextItem],
    fork: bool,
) -> anyhow::Result<Option<String>> {
    let staged = crate::adapters::uploads::stage_bootstrap(session_id, &spec.bootstrap)?;
    let files: Vec<&str> = staged.iter().map(String::as_str).collect();
    let body = crate::adapters::uploads::with_file_list(
        spec.prompt.as_deref().unwrap_or_default(),
        &files,
    );
    let command = spec.prompt.as_deref().is_some_and(|p| p.trim_start().starts_with('/'));
    let preamble = if fork || command || body.is_none() {
        None
    } else {
        crate::preamble::for_launch(Some(session_id), context, false)
    };
    Ok(crate::preamble::merge(preamble, body))
}

/// Emitted when a turn is over and the session stays resumable, the way a bg
/// worker idles awaiting input.
pub(super) fn idle_status(local_id: &str) -> AdapterEvent {
    StatusFields {
        tempo: Some("idle".to_owned()),
        state: Some("done".to_owned()),
        ..StatusFields::default()
    }
    .event(local_id)
}

impl Hooked {
    pub(super) fn new(mode: &'static str, ctx: &AdapterCtx) -> Self {
        Self {
            mode,
            cfg: DriverConfig::from_value(&ctx.config),
            events: ctx.events.clone(),
            shutdown: ctx.shutdown.clone(),
            server: ctx.server.clone(),
            machine_key: ctx.machine_key.clone(),
            bus: HookBus::new(ctx.events.clone()),
        }
    }

    /// Bind the ask/permission hook socket and serve it on a sibling task that
    /// exits on the shared shutdown token.
    pub(super) fn spawn_hook_listener(&self) -> anyhow::Result<()> {
        let mode = self.mode;
        let listener = crate::runtime::bind_private_socket(&self.cfg.hook_socket_path)
            .inspect_err(
                |err| tracing::error!(%err, "claude-code {mode} ask-hook socket unavailable"),
            )?;
        let (bus, shutdown) = (self.bus.clone(), self.shutdown.clone());
        tokio::spawn(async move {
            if let Err(err) = super::run_hook_listener(listener, bus, shutdown).await {
                tracing::warn!(%err, "claude-code {mode} ask-hook listener exited");
            }
        });
        Ok(())
    }

    /// Pull the session's gateway-routing env from the server,
    /// merging the carried `hint`. Fail-closed when account-bound but
    /// unmintable; best-effort hint when no server is configured.
    pub(super) async fn resolve_launch_env(
        &self,
        local_id: &str,
        hint: &BTreeMap<String, String>,
    ) -> anyhow::Result<super::control::LaunchEnv> {
        let mut launch = super::control::resolve_launch_env_for(
            self.server.as_ref(),
            self.machine_key.as_ref(),
            local_id,
            hint,
        )
        .await?;
        super::control::with_daemon_path(
            &mut launch.env,
            &crate::childenv::child_path(),
            launch.settings.as_ref(),
        );
        Ok(launch)
    }

    /// The only carrier is the `PreToolUse` hook long-polling in the listener;
    /// there is no PTY keystroke fallback.
    pub(super) fn answer_permission(&self, local_id: String, request_id: String, allow: bool) {
        let mode = self.mode;
        let key = (local_id, request_id);
        let hook = self.bus.pending_perm_hooks.lock().ok().and_then(|mut m| m.remove(&key));
        let (local_id, request_id) = key;
        let Some(tx) = hook else {
            tracing::warn!(%local_id, %request_id, "{mode}: no pending permission hook to answer");
            return;
        };
        if tx.send(allow).is_ok() {
            tracing::info!(%local_id, %request_id, allow, "{mode} answered permission via hook");
        } else {
            tracing::debug!(%local_id, %request_id, "{mode} perm hook receiver gone");
        }
    }

    pub(super) fn register(&self, session_id: &str) {
        if let Ok(mut m) = self.bus.session_map.lock() {
            m.insert(session_id.to_owned(), session_id.to_owned());
        }
    }

    pub(super) fn forget(&self, session_id: &str) {
        if let Ok(mut m) = self.bus.session_map.lock() {
            m.remove(session_id);
        }
    }

    pub(super) async fn emit(&self, evt: AdapterEvent) {
        let _ = self.events.send(evt).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_turn_carries_the_rules_and_the_attached_files() {
        let session = format!("first-turn-{}", uuid::Uuid::new_v4());
        let spec: SessionSpec = serde_json::from_value(serde_json::json!({
            "adapter_id": "claude-code",
            "working_dir": "/w",
            "prompt": "go",
            "bootstrap": { "uploads": [{ "name": "notes.txt", "content_b64": "aGk=" }] },
        }))
        .unwrap();
        let rule = SessionContextItem {
            kind: "rule".to_owned(),
            name: "house".to_owned(),
            title: "House".to_owned(),
            body: "be terse".to_owned(),
            version: 1,
        };

        let turn = first_turn(&session, &spec, std::slice::from_ref(&rule), false)
            .unwrap()
            .expect("a first turn");
        assert!(turn.starts_with("<cctui-session-context>"), "{turn}");
        assert!(turn.contains("### House\nbe terse"), "{turn}");
        assert!(turn.contains("\n\ngo\n\nAttached files:\n- "), "{turn}");
        assert!(turn.ends_with("/notes.txt"), "{turn}");

        let fork = first_turn(&session, &spec, std::slice::from_ref(&rule), true).unwrap().unwrap();
        assert!(fork.starts_with("go\n\nAttached files:\n- "), "{fork}");
        for (prompt, sent) in [(Some("/review 12"), Some("/review 12")), (None, None)] {
            let spec = SessionSpec {
                prompt: prompt.map(str::to_owned),
                bootstrap: serde_json::Value::Null,
                ..spec.clone()
            };
            let turn = first_turn(&session, &spec, std::slice::from_ref(&rule), false).unwrap();
            assert_eq!(turn.as_deref(), sent);
        }
        crate::adapters::uploads::remove_session_dir(&session);
    }
}
