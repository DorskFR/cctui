//! What follows from a server feature being off: its keys are unbound, its tab
//! and commands are gone, and no request leaves for a route that is not mounted.

use cctui_proto::features::Feature;

use crate::app::action::Effect;
use crate::app::command::Command;
use crate::app::slice::Slice;
use crate::config::keymap::ActionId;

/// The feature behind a key, `None` for the core. The cheat sheet and the
/// footer read the keymap, so unbinding hides it there too.
pub const fn of_key(id: ActionId) -> Option<Feature> {
    use ActionId as A;
    Some(match id {
        A::SpawnOpen
        | A::SpawnNextField
        | A::SpawnPrevField
        | A::SpawnSubmit
        | A::SpawnCancel
        | A::SpawnDirNext
        | A::SpawnDirPrev
        | A::SpawnDirAccept
        | A::SpawnRefreshModels
        | A::Fork
        | A::Resume
        | A::OpenMachines
        | A::MachinesNext
        | A::MachinesPrev
        | A::MachinesRefresh
        | A::MachinesSpawn
        | A::MachinesClose => Feature::MachineSpawn,
        A::AttachFile
        | A::PasteImage
        | A::FocusAttachments
        | A::AttachmentNext
        | A::AttachmentPrev
        | A::RemoveAttachment => Feature::Uploads,
        A::OpenLinkedFile => Feature::Files,
        A::TerminalOpen | A::TerminalClose | A::TerminalScrollDown | A::TerminalScrollUp => {
            Feature::Terminal
        }
        A::ToggleAutoApprove | A::PermissionAllowAlways => Feature::AutoApprove,
        A::ContextOpen
        | A::ContextClose
        | A::ContextNext
        | A::ContextPrev
        | A::ContextTab
        | A::ContextRefresh
        | A::ContextApprove
        | A::ContextReject
        | A::ContextDelete
        | A::ContextAttach => Feature::Context,
        A::TogglePin
        | A::PinToggle
        | A::PinsOpen
        | A::PinsClose
        | A::PinsSelectNext
        | A::PinsSelectPrev
        | A::PinsJump
        | A::PinsUnpin
        | A::OpenLabels
        | A::OpenLabelFilter
        | A::LabelsClose
        | A::LabelsNext
        | A::LabelsPrev
        | A::LabelsToggle
        | A::LabelsCreate
        | A::LabelsEdit
        | A::LabelsDelete
        | A::LabelsCommit
        | A::LabelsCancel
        | A::LabelFilterToggle
        | A::LabelFilterClear => Feature::Organising,
        _ => return None,
    })
}

pub const fn of_slice(slice: Slice) -> Option<Feature> {
    match slice {
        Slice::Machines => Some(Feature::MachineSpawn),
        Slice::Sessions | Slice::Overview => None,
    }
}

pub const fn of_command(command: &Command) -> Option<Feature> {
    match command {
        Command::Attach { .. } => Some(Feature::Uploads),
        Command::Fork | Command::Resume => Some(Feature::MachineSpawn),
        Command::Detach => Some(Feature::ChildSessions),
        Command::Harness(_) => None,
    }
}

/// The feature the request behind an effect belongs to. Total, so a new effect
/// has to say.
pub const fn of_effect(effect: &Effect) -> Option<Feature> {
    match effect {
        Effect::Fork { .. }
        | Effect::Resume { .. }
        | Effect::SpawnSession { .. }
        | Effect::FetchMachines
        | Effect::FetchRecentDirs
        | Effect::FetchSpawnMemory
        | Effect::PutSpawnMemory { .. } => Some(Feature::MachineSpawn),
        Effect::UploadAttachments { .. } => Some(Feature::Uploads),
        Effect::OpenLinkedFile { .. }
        | Effect::FetchGitInfo { .. }
        | Effect::FetchMachineDirs { .. } => Some(Feature::Files),
        Effect::LoadDraftIndex
        | Effect::LoadDrafts { .. }
        | Effect::SaveDraft { .. }
        | Effect::SaveDraftNow { .. }
        | Effect::DiscardDraft { .. } => Some(Feature::Drafts),
        Effect::WatchTerminal { .. } => Some(Feature::Terminal),
        Effect::SetAutoApprove { .. } => Some(Feature::AutoApprove),
        Effect::DetachSession { .. } => Some(Feature::ChildSessions),
        Effect::SearchValues { .. } => Some(Feature::TranscriptSearch),
        Effect::Context(_) => Some(Feature::Context),
        Effect::LoadPins { .. }
        | Effect::PinMessage { .. }
        | Effect::UnpinMessage { .. }
        | Effect::PinSessions { .. }
        | Effect::FetchLabels
        | Effect::CreateLabel { .. }
        | Effect::UpdateLabel { .. }
        | Effect::DeleteLabel { .. }
        | Effect::AttachLabel { .. }
        | Effect::DetachLabel { .. } => Some(Feature::Organising),
        Effect::RefreshSessions
        | Effect::FetchIdentity
        | Effect::FetchPendingPermissions
        | Effect::LoadConversationPage { .. }
        | Effect::MarkSeen { .. }
        | Effect::Copy { .. }
        | Effect::FetchGuardStep { .. }
        | Effect::Subscribe { .. }
        | Effect::Unsubscribe { .. }
        | Effect::SendMessage { .. }
        | Effect::Interrupt { .. }
        | Effect::ArchiveSessions { .. }
        | Effect::RenameSession { .. }
        | Effect::KillSession { .. }
        | Effect::FetchHarnessModels { .. }
        | Effect::RefreshCodexModels { .. }
        | Effect::SetModel { .. }
        | Effect::RespondPermission { .. }
        | Effect::ReadAttachment { .. }
        | Effect::ReadSpawnFile { .. }
        | Effect::Barrier(_)
        | Effect::ReadClipboardImage
        | Effect::FetchSessionImage { .. }
        | Effect::OpenInOsViewer { .. }
        | Effect::FetchDiagnose { .. }
        | Effect::FetchAccountSwitch { .. }
        | Effect::SwitchSessionAccount { .. }
        | Effect::Notifications(_)
        | Effect::FetchSessionStats
        | Effect::FetchSession { .. }
        | Effect::SaveUiState(_)
        | Effect::SaveSettings { .. }
        | Effect::SearchSessions { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use cctui_proto::api::routes::by_id;
    use cctui_proto::features::{Feature, FeatureSet};

    use super::{of_effect, of_key};
    use crate::app::action::Effect;
    use crate::app::state::App;
    use crate::app::{Action, command, reduce};
    use crate::config::chord::Chord;
    use crate::config::keymap::{CONTEXTS, Context, Keymap};
    use crate::testsupport::session;

    fn app(features: FeatureSet) -> App {
        let mut app = App::new();
        app.sessions = vec![session("s-a", "alpha", "active", "working")];
        app.update_aggregates();
        app.use_features(features);
        app
    }

    fn id() -> String {
        "s-a".to_owned()
    }

    #[test]
    fn an_effect_belongs_to_the_feature_of_its_route() {
        for (effect, route) in [
            (Effect::Resume { session_id: id() }, "post_sessions_by_id_resume"),
            (Effect::FetchMachines, "get_machines_resources"),
            (Effect::FetchRecentDirs, "get_sessions_recent_dirs"),
            (Effect::FetchSpawnMemory, "get_spawn_memory"),
            (Effect::LoadDraftIndex, "get_drafts"),
            (Effect::DiscardDraft { key: id() }, "delete_drafts_by_*key"),
            (
                Effect::SetAutoApprove { session_id: id(), enabled: true },
                "post_sessions_by_id_auto_approve",
            ),
            (Effect::DetachSession { session_id: id() }, "post_sessions_by_id_detach"),
            (Effect::SearchValues { field: id(), q: id() }, "get_sessions_search_values"),
            (Effect::LoadPins { session_id: id() }, "get_sessions_by_id_pins"),
            (Effect::PinSessions { ids: vec![], pinned: true }, "post_sessions_pin"),
            (Effect::FetchLabels, "get_labels"),
            (Effect::RefreshSessions, "get_sessions"),
            (Effect::FetchSessionStats, "get_sessions_stats"),
            (Effect::FetchDiagnose { session_id: id() }, "get_sessions_by_id_diagnose"),
            (Effect::Interrupt { session_id: id() }, "post_sessions_by_id_interrupt"),
        ] {
            let route = by_id(route).unwrap_or_else(|| panic!("no route {route}"));
            assert_eq!(of_effect(&effect), route.feature, "{}", route.id);
        }
    }

    #[test]
    fn no_key_of_an_off_feature_stays_bound_and_the_core_keeps_its_own() {
        let full = Keymap::default();
        let bound: Vec<_> = CONTEXTS
            .iter()
            .flat_map(|c| full.entries(*c).into_iter().map(|(action, chords)| (*c, action, chords)))
            .collect();
        for feature in Feature::ALL {
            let app = app(FeatureSet::all().without(feature));
            for (context, action, before) in &bound {
                let after = app.config.keys.chords_for(*context, *action);
                if of_key(*action) == Some(feature) {
                    assert!(after.is_empty(), "{action} without {feature}");
                } else {
                    assert_eq!(*before, after, "{action} without {feature}");
                }
            }
        }
        let without = app(FeatureSet::all().without(Feature::Files)).config.keys;
        let after_g = |keys: &Keymap, second: &str| {
            let (lead, second) = (Chord::parse("g").unwrap(), Chord::parse(second).unwrap());
            keys.lookup_sequence(Context::Conversation, lead, second)
        };
        assert!(after_g(&full, "f").is_some());
        assert_eq!(after_g(&without, "f"), None, "two-key bindings go too");
        assert!(after_g(&without, "i").is_some());
    }

    #[test]
    fn a_command_of_an_off_feature_says_so() {
        let mut app = app(FeatureSet::all().without(Feature::ChildSessions));
        assert!(command::run(&mut app, "detach").is_empty());
        let said = app.toasts.latest().expect("a toast").text.clone();
        assert!(said.contains("turned off"), "{said}");
    }

    #[test]
    fn without_machines_there_is_no_tab_for_them() {
        let mut app = app(FeatureSet::none());
        let _ = reduce(&mut app, Action::Slice(crate::app::slice::SliceAction::Switch(3)));
        assert_eq!(app.slice, crate::app::slice::Slice::Sessions);
        let bar: String = crate::widgets::tabs::tab_spans(&app, 80, 0)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(!bar.contains("Machines"), "{bar}");
    }

    #[test]
    fn a_large_paste_is_text_where_files_cannot_be_uploaded() {
        let mut app = app(FeatureSet::all().without(Feature::Uploads));
        let big = "x".repeat(crate::app::attach::PASTE_THRESHOLD_BYTES + 1);
        let paste = crate::app::attach::AttachAction::LargePaste(big.clone());
        let _ = reduce(&mut app, Action::Attach(paste));
        assert_eq!(app.message_input.lines().join(""), big);
        assert!(app.attachments.items("s-a").is_empty());
    }
}
