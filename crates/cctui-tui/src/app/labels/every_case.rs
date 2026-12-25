//! Every short run of keys in the label picker, every stored colour and every filter.

use super::*;
use crate::app::router::Router;
use crate::app::{Action, View, reduce};
use crate::testsupport::session;
use cctui_clientcore::labels::{LABEL_HUES, stored_hue};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn label(id: &str, name: &str, color: &str) -> Label {
    Label { id: id.to_owned(), name: name.to_owned(), color: color.to_owned() }
}

fn catalogue() -> Vec<Label> {
    vec![label("w", "wave", "210"), label("i", "infra", ""), label("a", "Wax", "45")]
}

fn app(labels: Vec<Label>) -> App {
    let mut app = App::new();
    app.sessions = vec![session("s", "alpha", "active", "working")];
    app.update_aggregates();
    let _ = act(&mut app, LabelAction::Loaded(labels));
    app
}

fn act(app: &mut App, action: LabelAction) -> Vec<Effect> {
    reduce(app, Action::Labels(action))
}

fn press(code: KeyCode) -> LabelAction {
    LabelAction::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// Whatever is pressed, the cursor stays on a shown label, and an effect comes only from the mode
/// that announces it: a toggle from browsing, a new name from its field, never blank, a colour
/// from the hue step, a delete from its question. Every run of 4 of these keys.
#[test]
fn an_effect_comes_only_from_the_step_that_announces_it() {
    let steps: [fn() -> LabelAction; 11] = [
        || press(KeyCode::Char('w')),
        || press(KeyCode::Backspace),
        || press(KeyCode::Right),
        || press(KeyCode::Char('y')),
        || LabelAction::ToggleOrSpace,
        || LabelAction::SelectNext,
        || LabelAction::StartCreate,
        || LabelAction::StartRename,
        || LabelAction::StartDelete,
        || LabelAction::Commit,
        || LabelAction::CloseOrCancel,
    ];
    let n = steps.len();
    let mut fresh = app(catalogue());
    for code in 0..n.pow(4) {
        fresh.labels.picker = None;
        fresh.router = Router::new(View::SessionList);
        let _ = act(&mut fresh, LabelAction::OpenPicker);
        for i in 0..4 {
            let Some(before) = fresh.labels.picker.clone() else { break };
            let shown = fresh.labels.matching(&before.filter).len();
            assert!(before.selected < shown.max(1), "run {code}, step {i}");
            let under = selected_label(&fresh).cloned();
            let effects = act(&mut fresh, steps[code / n.pow(i) % n]());
            for effect in effects {
                let announced = match (&effect, &before.mode) {
                    (Effect::AttachLabel { label_id, .. }, PickerMode::Browse) => {
                        under.as_ref().is_some_and(|l| l.id == *label_id)
                    }
                    (
                        Effect::UpdateLabel { name: Some(name), color: None, .. },
                        PickerMode::Rename { name: typed, .. },
                    ) => !name.is_empty() && typed.trim() == name,
                    (
                        Effect::UpdateLabel { id, name: None, color: Some(_) },
                        PickerMode::Hue { id: of, .. },
                    ) => id == of && !id.is_empty(),
                    (Effect::CreateLabel { name, .. }, PickerMode::Hue { id, .. }) => {
                        !name.is_empty() && id.is_empty()
                    }
                    (Effect::DeleteLabel { id }, PickerMode::ConfirmDelete { id: of, .. }) => {
                        id == of
                    }
                    _ => false,
                };
                assert!(announced, "run {code}, step {i}, in {:?}", before.mode);
            }
        }
    }
    searched(n.pow(4));
}

/// Renaming a label and accepting the hue step as it stands leaves its colour alone, whatever it
/// is: none, a preset, or one from elsewhere. Moved, the colour is the preset it stands on, in a
/// ring of the presets and Auto.
#[test]
fn renaming_keeps_the_colour_that_was_there() {
    let mut cases = 0;
    let mut colours = vec![String::new(), "45".to_owned(), "359".to_owned(), "x".to_owned()];
    colours.extend(LABEL_HUES.iter().map(u32::to_string));
    for color in &colours {
        for moves in -14_i32..=14 {
            cases += 1;
            let mut app = app(vec![label("w", "wave", color)]);
            for step in [LabelAction::OpenPicker, LabelAction::StartRename, LabelAction::Commit] {
                let _ = act(&mut app, step);
            }
            let start = hue_index(color);
            for _ in 0..moves.abs() {
                let code = if moves > 0 { KeyCode::Right } else { KeyCode::Char('h') };
                let _ = act(&mut app, press(code));
            }
            let effects = act(&mut app, LabelAction::Commit);
            let [Effect::UpdateLabel { color: Some(got), .. }] = &effects[..] else {
                panic!("no colour for {color:?}")
            };
            let at = (i32::try_from(start).unwrap() + moves).rem_euclid(13);
            let preset = LABEL_HUES.get(usize::try_from(at).unwrap()).copied();
            let want = if moves % 13 == 0 { stored_hue(color) } else { preset };
            assert_eq!(stored_hue(got), want, "{color:?} moved {moves}");
        }
    }
    searched(cases);
}

/// A name is found by letters of it in order, in any case. Every name of up to 4 and query of up
/// to 3 of three letters.
#[test]
fn a_query_finds_its_letters_in_order() {
    let words = |max: usize| {
        let mut all = vec![String::new()];
        let mut longest = all.clone();
        for _ in 0..max {
            longest =
                longest.iter().flat_map(|w| ["a", "B", "-"].map(|c| format!("{w}{c}"))).collect();
            all.extend_from_slice(&longest);
        }
        all
    };
    let (names, queries) = (words(4), words(3));
    for name in &names {
        let picked = |bits: usize| {
            let kept = name.chars().enumerate().filter(|(i, _)| bits >> i & 1 == 1);
            kept.map(|(_, c)| c).collect::<String>()
        };
        for query in &queries {
            let want = (0..16).any(|bits| picked(bits) == *query);
            assert_eq!(fuzzy_matches(name, query), want, "{query:?} in {name:?}");
            assert_eq!(fuzzy_matches(&name.to_uppercase(), &query.to_lowercase()), want);
        }
    }
    searched(names.len() * queries.len());
}

/// The filter of the last run holds again once the labels are here, less the ones that are gone,
/// and is saved like that. It passes a session with any of its labels, and all when it is empty.
/// Every filter of three labels on every session and catalogue of them.
#[test]
fn a_filter_outlives_a_restart() {
    let some_of = |bits: usize| {
        let all = catalogue().into_iter().enumerate();
        all.filter(|(i, _)| bits >> i & 1 == 1).map(|(_, l)| l).collect::<Vec<_>>()
    };
    let ids = |labels: &[Label]| labels.iter().map(|l| l.id.clone()).collect::<BTreeSet<_>>();
    let mut app = app(Vec::new());
    for (saved, known) in (0..64).map(|code| (code % 8, code / 8)) {
        app.labels = Labels::default();
        app.ui.label_filter = ids(&some_of(saved));
        let _ = act(&mut app, LabelAction::Loaded(some_of(known)));
        assert_eq!(app.labels.filter, ids(&some_of(saved & known)), "{saved:b} of {known:b}");
        assert_eq!(app.ui.label_filter, app.labels.filter);
        assert_eq!(app.labels.filter_text().is_none(), saved & known == 0);
        for carried in 0..8 {
            let mut s = session("s", "alpha", "active", "working");
            s.labels = some_of(carried);
            let want = saved & known == 0 || saved & known & carried != 0;
            assert_eq!(app.labels.passes(&s), want, "{saved:b} {known:b} {carried:b}");
        }
    }
    searched(512);
}

/// A reload keeps the cursor on the label it was on, wherever that moves; gone, the cursor stays
/// inside the list.
#[test]
fn a_reload_does_not_move_the_cursor_to_another_label() {
    let mut cases = 0;
    for down in 0..3 {
        for gone in 0..4 {
            cases += 1;
            let mut app = app(catalogue());
            let _ = act(&mut app, LabelAction::OpenPicker);
            for _ in 0..down {
                let _ = act(&mut app, LabelAction::SelectNext);
            }
            let held = selected_label(&app).unwrap().id.clone();
            let mut labels = catalogue();
            labels.push(label("0", "0 first", ""));
            let removed = (gone < 3).then(|| labels.remove(gone).id);
            let _ = act(&mut app, LabelAction::Loaded(labels));
            let now = selected_label(&app).expect("inside the list");
            assert!(removed == Some(held.clone()) || now.id == held, "{held} became {}", now.id);
        }
    }
    searched(cases);
}
