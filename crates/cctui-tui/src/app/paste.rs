//! A bracketed paste goes where typing would go.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::action::Effect;
use super::labels::PickerMode;
use super::state::App;
use crate::config::keymap::Context;

/// Puts a paste into the text field that has the keyboard. `None` when there is
/// none, and the paste is for the message.
pub fn into_field(app: &mut App, text: &str) -> Option<Vec<Effect>> {
    let context = crate::keys::context_for(
        app.view(),
        app.input_active,
        app.prompt_focus(),
        app.key_overlay(),
    );
    match context {
        Context::CmdLine => super::cmdline::paste(app, &one_line(text)),
        Context::ListSearch => super::list_search::paste(app, &one_line(text)),
        Context::Spawn => return Some(app.spawn.as_mut().map_or_else(Vec::new, |f| f.paste(text))),
        // Its other modes answer to letters: a pasted `y` must not delete.
        Context::LabelPicker if !names_or_filters(app) => {}
        Context::Rename
        | Context::LabelPicker
        | Context::History
        | Context::Macros
        | Context::AskText
        | Context::PlanText => return Some(typed(app, context, &one_line(text))),
        _ => return None,
    }
    Some(Vec::new())
}

fn names_or_filters(app: &App) -> bool {
    app.labels.picker.as_ref().is_some_and(|p| {
        matches!(p.mode, PickerMode::Browse | PickerMode::Create { .. } | PickerMode::Rename { .. })
    })
}

fn typed(app: &mut App, context: Context, line: &str) -> Vec<Effect> {
    let mut effects = Vec::new();
    for c in line.chars() {
        let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        if let Some(action) = crate::keys::unbound(context, key) {
            effects.extend(super::reduce::reduce_action(app, action));
        }
    }
    effects
}

/// Control characters come out as one space between what they part.
pub fn one_line(text: &str) -> String {
    let parts: Vec<&str> = text.split(char::is_control).filter(|part| !part.is_empty()).collect();
    parts.join(" ")
}

/// The path in what a terminal hands over for a dragged file: quoted, or with
/// a backslash before what the shell would take apart. `None` when nothing
/// needs taking off.
pub fn unquoted(path: &str) -> Option<String> {
    let mut out = String::with_capacity(path.len());
    let mut quote = None;
    let mut chars = path.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(open), c) if c == open => quote = None,
            (None, '\\') => out.push(chars.next()?),
            (Some('"'), '\\') => match chars.next()? {
                escaped @ ('"' | '\\' | '$' | '`') => out.push(escaped),
                other => out.extend(['\\', other]),
            },
            (_, c) => out.push(c),
        }
    }
    (quote.is_none() && out != path).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::unquoted;
    use crate::app::attach::{AttachAction, PASTE_THRESHOLD_BYTES};
    use crate::app::labels::{LabelAction, PickerMode};
    use crate::app::list_search::ListSearchAction;
    use crate::app::row_actions::RowAction;
    use crate::app::spawn::SpawnAction;
    use crate::app::state::App;
    use crate::app::{Action, reduce};
    use crate::testsupport::app_with_sessions;

    fn message(app: &App) -> String {
        app.message_input.lines().join("\n")
    }

    fn paste(app: &mut App, text: &str) {
        reduce(app, Action::PasteText(text.to_owned()));
    }

    #[test]
    fn a_paste_lands_in_the_list_search_and_not_in_the_message() {
        let mut app = app_with_sessions();
        reduce(&mut app, Action::ListSearch(ListSearchAction::Open));
        paste(&mut app, "wipe\nthe disk\n");
        assert_eq!(app.list_search.query, "wipe the disk");
        assert_eq!((message(&app).as_str(), app.input_active), ("", false));
    }

    #[test]
    fn a_long_paste_stays_with_the_field_too() {
        let mut app = app_with_sessions();
        reduce(&mut app, Action::ListSearch(ListSearchAction::Open));
        let long = "x".repeat(PASTE_THRESHOLD_BYTES);
        reduce(&mut app, Action::Attach(AttachAction::LargePaste(long.clone())));
        assert_eq!(app.list_search.query, long);
        assert!(!app.input_active);
    }

    #[test]
    fn a_paste_lands_in_the_name_of_a_session() {
        let mut app = app_with_sessions();
        reduce(&mut app, Action::RowAction(RowAction::RenameStart));
        app.row_actions.rename.as_mut().expect("a rename").input.clear();
        paste(&mut app, "nightly run");
        assert_eq!(app.row_actions.rename.as_ref().expect("a rename").input, "nightly run");
        assert_eq!(message(&app), "");
    }

    #[test]
    fn a_pasted_y_deletes_no_label() {
        let mut app = app_with_sessions();
        reduce(&mut app, Action::Labels(LabelAction::OpenPicker));
        let picker = app.labels.picker.as_mut().expect("the picker");
        picker.mode = PickerMode::ConfirmDelete { id: "l-1".to_owned(), name: "bug".to_owned() };
        let effects = reduce(&mut app, Action::PasteText("y".to_owned()));
        assert!(effects.is_empty());
        let mode = &app.labels.picker.as_ref().expect("still open").mode;
        assert!(matches!(mode, PickerMode::ConfirmDelete { .. }));
        assert_eq!(message(&app), "");
    }

    #[test]
    fn a_paste_in_the_new_session_form_fills_the_row_with_the_focus() {
        use crate::app::spawn::core_section::{Row, rows_for};
        let mut app = app_with_sessions();
        reduce(&mut app, Action::Spawn(SpawnAction::Open));
        for (row, want) in [(Row::Dir, "/srv/a b"), (Row::Prompt, "/srv/a\nb")] {
            let form = app.spawn.as_mut().expect("the form");
            form.fields.working_dir.clear();
            form.fields.prompt.clear();
            let at = rows_for(&form.fields.adapter_id).iter().position(|r| *r == row);
            form.focus.section = form.core_index().expect("the core section");
            form.focus.row = at.expect("the row");
            paste(&mut app, "/srv/a\r\nb");
            let fields = &app.spawn.as_ref().expect("the form").fields;
            let got = if row == Row::Dir { &fields.working_dir } else { &fields.prompt };
            assert_eq!(got, want);
        }
        assert_eq!(message(&app), "");
    }

    #[test]
    fn without_a_field_a_paste_is_for_the_message() {
        let mut app = app_with_sessions();
        paste(&mut app, "two\nlines");
        assert_eq!(message(&app), "two\nlines");
    }

    #[test]
    fn a_dragged_path_loses_what_the_terminal_put_around_it() {
        for (given, want) in [
            ("'/tmp/a b.png'", Some("/tmp/a b.png")),
            (r"/tmp/a\ b.png", Some("/tmp/a b.png")),
            (r"'/tmp/it'\''s.png'", Some("/tmp/it's.png")),
            (r#""/tmp/a \"b\".png""#, Some(r#"/tmp/a "b".png"#)),
            ("/tmp/a b.png", None),
            ("'/tmp/open", None),
            (r"/tmp/end\", None),
        ] {
            assert_eq!(unquoted(given).as_deref(), want, "{given}");
        }
    }
}
