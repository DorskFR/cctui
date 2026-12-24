//! The `claude-code` harness mode: which driver the daemon runs.
//!
//! A per-user server setting the web UI writes too, so a write patches the
//! settings blob the server last gave us rather than replacing it. Changing it
//! reconciles every owned daemon live.

use super::action::Effect;
use super::state::{App, View};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HarnessMode {
    #[default]
    Bg,
    Oneshot,
    Sdk,
}

/// In the order the picker offers them, the default first.
pub const MODES: [HarnessMode; 3] = [HarnessMode::Bg, HarnessMode::Oneshot, HarnessMode::Sdk];

impl HarnessMode {
    /// The wire value stored in `user_settings.data.harnessMode`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bg => "bg",
            Self::Oneshot => "oneshot",
            Self::Sdk => "sdk",
        }
    }

    /// One line per mode, from `docs/harness-modes.md`.
    pub const fn blurb(self) -> &'static str {
        match self {
            Self::Bg => {
                "claude daemon drives a background PTY worker. Richest transcript, \
                 and the only mode with a PTY fallback for prompts — but it depends \
                 on state.json and the on-disk JSONL being there to read."
            }
            Self::Oneshot => {
                "A fresh `claude -p --resume` child per turn. No state.json \
                 dependency and events come straight off the frames, but every \
                 turn respawns and an interrupt is a kill."
            }
            Self::Sdk => {
                "One persistent stream-json child. Structured events off stdout, \
                 interrupt leaves the child alive, and the only mode that can set \
                 a model in place instead of forking."
            }
        }
    }

    /// The default is what the server clamps an unknown or missing value to, so
    /// the TUI must agree rather than show a blank.
    pub fn parse(text: &str) -> Self {
        MODES.into_iter().find(|m| m.as_str() == text).unwrap_or_default()
    }

    #[must_use]
    pub fn from_settings(blob: &serde_json::Value) -> Self {
        blob.get("harnessMode")
            .and_then(serde_json::Value::as_str)
            .map_or_else(Self::default, Self::parse)
    }
}

/// The picker's own state; `None` when it is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picker {
    pub focused: usize,
    /// What the server currently has, so the picker can mark it.
    pub current: HarnessMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessModeAction {
    Open,
    Close,
    SelectNext,
    SelectPrev,
    /// Apply the focused row.
    Commit,
    /// Apply a mode named outright, from `:harness <mode>`.
    Set(HarnessMode),
}

pub fn reduce_harness_mode(app: &mut App, action: HarnessModeAction) -> Vec<Effect> {
    match action {
        HarnessModeAction::Open => {
            let current =
                app.settings_blob.as_ref().map_or(HarnessMode::Bg, HarnessMode::from_settings);
            let focused = MODES.iter().position(|m| *m == current).unwrap_or(0);
            app.harness_picker = Some(Picker { focused, current });
            app.router.push(View::HarnessMode);
            Vec::new()
        }
        HarnessModeAction::Close => {
            close(app);
            Vec::new()
        }
        HarnessModeAction::SelectNext => {
            if let Some(picker) = app.harness_picker.as_mut() {
                picker.focused = (picker.focused + 1) % MODES.len();
            }
            Vec::new()
        }
        HarnessModeAction::SelectPrev => {
            if let Some(picker) = app.harness_picker.as_mut() {
                picker.focused = picker.focused.checked_sub(1).unwrap_or(MODES.len() - 1);
            }
            Vec::new()
        }
        HarnessModeAction::Commit => {
            let Some(picker) = app.harness_picker else { return Vec::new() };
            let Some(mode) = MODES.get(picker.focused).copied() else { return Vec::new() };
            close(app);
            set(app, mode)
        }
        HarnessModeAction::Set(mode) => set(app, mode),
    }
}

fn close(app: &mut App) {
    app.harness_picker = None;
    if app.view() == View::HarnessMode {
        app.router.pop();
    }
}

/// Writes the one key it owns. The "already set" shortcut needs a settings row
/// we have actually read: with none, the write goes ahead and the merge decides.
fn set(app: &mut App, mode: HarnessMode) -> Vec<Effect> {
    let known = app.settings_blob.as_ref().map(HarnessMode::from_settings);
    if known == Some(mode) {
        app.toast(super::toast::Level::Info, format!("harness mode is already {}", mode.as_str()));
        return Vec::new();
    }
    app.toast(
        super::toast::Level::Info,
        format!("harness mode {} — every connected daemon reconciles", mode.as_str()),
    );
    vec![super::settings_write::save(serde_json::json!({"harnessMode": mode.as_str()}))]
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{HarnessMode, HarnessModeAction};
    use crate::app::action::Effect;
    use crate::app::state::App;
    use crate::app::{Action, reduce};

    fn dispatch(app: &mut App, action: HarnessModeAction) -> Vec<Effect> {
        reduce(app, Action::HarnessMode(action))
    }

    /// The picker reads the cached row, so showing the new mode before the
    /// server stored it would survive a refused write as a lie.
    #[test]
    fn the_mode_shown_only_moves_once_the_server_confirms() {
        let mut app = App::new();
        app.settings_blob = Some(json!({"harnessMode": "bg", "theme": "dark"}));
        dispatch(&mut app, HarnessModeAction::Set(HarnessMode::Sdk));

        dispatch(&mut app, HarnessModeAction::Open);
        assert_eq!(
            app.harness_picker.expect("open").current,
            HarnessMode::Bg,
            "still bg: nothing was stored yet"
        );
        dispatch(&mut app, HarnessModeAction::Close);

        crate::app::reduce(
            &mut app,
            crate::app::Action::SettingsSaved(Box::new(
                json!({"harnessMode": "sdk", "theme": "dark"}),
            )),
        );
        dispatch(&mut app, HarnessModeAction::Open);
        assert_eq!(app.harness_picker.expect("open").current, HarnessMode::Sdk);
    }
}
