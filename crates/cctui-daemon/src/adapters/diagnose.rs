//! The part of a [`SessionDiagnose`] report every harness but claude fills in
//! the same way: the claude-only facts are `missing`.

use cctui_proto::diagnose::{DiagnoseFact, EffectiveState, GatewayStatus, SessionDiagnose};

pub(super) struct HarnessReport<'a> {
    pub adapter: &'a str,
    /// Producing subsystem of the effective state.
    pub source: &'a str,
    /// Source and reason of the facts that do not apply.
    pub not_applicable: (&'a str, &'a str),
    pub verdict: &'a str,
    pub state: &'a str,
    pub server_configured: bool,
}

impl HarnessReport<'_> {
    /// The report without its adapter section, which the caller sets.
    pub(super) fn build(&self, local_id: &str, now_ms: i64) -> SessionDiagnose {
        let state = EffectiveState {
            verdict: self.verdict.to_owned(),
            tempo: None,
            state: Some(self.state.to_owned()),
            detail: None,
            activity: None,
        };
        let gateway = GatewayStatus { server_configured: self.server_configured };
        SessionDiagnose {
            local_id: local_id.to_owned(),
            short: None,
            generated_at_ms: now_ms,
            adapter: self.adapter.to_owned(),
            effective_state: DiagnoseFact::fresh(state, self.source, now_ms),
            last_hook_event: self.missing(),
            attach: self.missing(),
            pty_output: self.missing(),
            claude_socket: self.missing(),
            transcript: self.missing(),
            prompts: self.missing(),
            permission_mode: self.missing(),
            dispatch: self.missing(),
            gateway: DiagnoseFact::fresh(gateway, "daemon-config", now_ms),
            codex: None,
            opencode: None,
            acp: None,
        }
    }

    fn missing<T>(&self) -> DiagnoseFact<T> {
        let (source, reason) = self.not_applicable;
        DiagnoseFact::missing(source, reason)
    }
}
