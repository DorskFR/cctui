//! The `:` command line's verbs, parsed away from the reducer so the grammar is
//! testable on its own.

use std::path::PathBuf;

use super::action::Effect;
use super::state::App;
use super::toast::Level;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Attach {
        path: PathBuf,
    },
    /// A whole-session fork: every dial inherited from the parent.
    Fork,
    /// Resume an ended session.
    Resume,
    /// Give a child session its own place in the list.
    Detach,
    /// `None` opens the picker; a named mode is applied outright.
    Harness(Option<super::harness_mode::HarnessMode>),
}

/// `attach <path>`, `fork`, `resume` or `harness [bg|oneshot|sdk]`, without the
/// leading colon.
pub fn parse(input: &str) -> Result<Command, String> {
    let mut words = input.split_whitespace();
    let verb = words.next().ok_or_else(|| "type a command".to_owned())?;
    match verb {
        "attach" | "a" => {
            // As typed, not word by word: a name may hold two blanks in a row.
            let path = input.trim_start()[verb.len()..].trim();
            if path.is_empty() {
                return Err("usage: :attach <path>".to_owned());
            }
            Ok(Command::Attach { path: PathBuf::from(path) })
        }
        // `:fork` takes no options yet; refusing them beats silently dropping them.
        "fork" => {
            if words.next().is_some() {
                return Err("usage: :fork".to_owned());
            }
            Ok(Command::Fork)
        }
        "resume" => {
            if words.next().is_some() {
                return Err("usage: :resume".to_owned());
            }
            Ok(Command::Resume)
        }
        "detach" => {
            if words.next().is_some() {
                return Err("usage: :detach".to_owned());
            }
            Ok(Command::Detach)
        }
        // Session-independent: the harness mode is a user setting, so unlike
        // the others this one works with nothing selected.
        "harness" | "h" => {
            let Some(word) = words.next() else { return Ok(Command::Harness(None)) };
            if words.next().is_some() {
                return Err("usage: :harness [bg|oneshot|sdk]".to_owned());
            }
            let mode = super::harness_mode::MODES
                .into_iter()
                .find(|m| m.as_str() == word)
                .ok_or_else(|| format!("`{word}` is not bg, oneshot or sdk"))?;
            Ok(Command::Harness(Some(mode)))
        }
        other => Err(format!("`{other}` is not a command")),
    }
}

pub fn run(app: &mut App, input: &str) -> Vec<Effect> {
    let command = match parse(input) {
        Ok(command) => command,
        Err(problem) => {
            app.toast(Level::Warn, problem);
            return Vec::new();
        }
    };
    if !app.features.allows(crate::features::of_command(&command)) {
        app.toast(Level::Warn, "this server has that turned off");
        return Vec::new();
    }
    match command {
        Command::Fork => return super::controls::fork_now(app),
        Command::Resume => {
            return super::controls::reduce_controls(app, super::controls::ControlsAction::Resume);
        }
        _ => {}
    }
    if let Command::Harness(mode) = command {
        let action = mode.map_or(super::harness_mode::HarnessModeAction::Open, |m| {
            super::harness_mode::HarnessModeAction::Set(m)
        });
        return super::harness_mode::reduce_harness_mode(app, action);
    }
    let Some(session) = app.selected_session().cloned() else { return Vec::new() };
    match command {
        Command::Fork | Command::Resume | Command::Harness(_) => Vec::new(),
        Command::Detach if super::session_list::nests_under_parent(&session) => {
            vec![Effect::DetachSession { session_id: session.id }]
        }
        Command::Detach => {
            app.toast(Level::Warn, "only a child session can be detached");
            Vec::new()
        }
        Command::Attach { path } => {
            let path = super::cmdline::expand_home(&path.to_string_lossy());
            vec![Effect::ReadAttachment { session_id: session.id, path }]
        }
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod attach_tests {
    use super::run;
    use crate::app::action::Effect;
    use crate::app::state::App;
    use crate::testsupport::session;

    fn app() -> App {
        let mut app = App::new();
        app.sessions = vec![session("s-a", "alpha", "active", "working")];
        app.update_aggregates();
        app
    }

    #[test]
    fn running_attach_asks_for_the_file_with_home_expanded() {
        let home = std::env::var("HOME").expect("HOME");
        let mut app = app();
        match run(&mut app, "attach ~/x.txt").as_slice() {
            [Effect::ReadAttachment { session_id, path }] => {
                assert_eq!(session_id, "s-a");
                assert_eq!(*path, format!("{home}/x.txt"));
            }
            other => panic!("expected one read effect, got {}", other.len()),
        }
    }
}
