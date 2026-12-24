//! Every binding of the built-in table: that its key can arrive, reaches it and no other action,
//! and can be written, removed and read back.

use super::*;
use ActionId as A;
use std::collections::HashSet;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Where an unclaimed key is a command of the view below, and which views those are.
fn inherits(context: Context) -> &'static [Context] {
    let on = |list: &[Context]| list.contains(&context);
    if on(&[Context::Permission, Context::Sidebar]) {
        &[Context::Conversation, Context::Global]
    } else if on(&[
        Context::SessionList,
        Context::Conversation,
        Context::FileViewer,
        Context::Help,
        Context::Overview,
        Context::Machines,
    ]) {
        &[Context::Global]
    } else {
        &[]
    }
}

/// Every single-chord binding, and every sequence, as `(context, text, action)`.
fn bound(map: &Keymap) -> Vec<(Context, String, ActionId)> {
    let single = map.bindings.iter().map(|((c, chord), a)| (*c, chord.to_string(), *a));
    let double = map.sequences.iter().map(|((c, x, y), a)| (*c, format!("{x} {y}"), *a));
    single.chain(double).collect()
}

/// In one place no key has two actions, no key both acts and leads a sequence (it would never act),
/// and no key is one a terminal sends as another: `ctrl+m` is Enter, `ctrl+i` is Tab. What only
/// some terminals send is never an action's only key.
#[test]
fn every_built_in_key_reaches_its_action() {
    let mut problems = Vec::new();
    let map = Keymap::new(&mut problems);
    assert!(problems.is_empty(), "{problems:?}");
    let mut taken = HashMap::new();
    for spec in DEFAULT_BINDINGS.iter().flat_map(|group| group.iter()) {
        if spec.keys.trim().contains(' ') && !spec.keys.contains(',') {
            let before = taken.insert((spec.context, spec.keys.to_owned()), spec.action);
            assert!(before.is_none_or(|a| a == spec.action), "{} twice", spec.keys);
        }
    }
    let all = bound(&map);
    for (context, text, action) in &all {
        for unsent in ["ctrl+i", "ctrl+m", "ctrl+["] {
            assert!(!text.split(' ').any(|t| t == unsent), "{context}: {text} never arrives");
        }
        let certain = all.iter().any(|(c, t, a)| (c, a) == (context, action) && t != "shift+enter");
        assert!(certain, "{action} in {context} has only {text}");
        for view in CONTEXTS.iter().filter(|c| *c == context || inherits(**c).contains(context)) {
            let chords: Vec<Chord> = text.split(' ').map(|t| Chord::parse(t).unwrap()).collect();
            let covered = *view != *context;
            match chords[..] {
                [chord] => {
                    // A view may claim the key for itself, as an action or as a lead.
                    let own = map.lookup(*view, chord) != Some(*action);
                    assert!(covered || !own, "{text} in {view}");
                    assert!(own || covered || !map.is_prefix(*view, chord), "{text} in {view}");
                }
                [lead, second] => {
                    assert!(map.is_prefix(*view, lead), "{text} in {view}");
                    assert_eq!(map.lookup_sequence(*view, lead, second), Some(*action));
                    assert_eq!(map.lookup_sequence(*view, second, lead).is_some(), lead == second);
                }
                _ => panic!("{text}"),
            }
        }
    }
    searched(all.len());
}

/// Each binding, removed and written again the way the table names it, gives the same table, and
/// removed it is gone; so for sequences. Names of places and actions are unique and read back.
#[test]
fn every_binding_survives_writing_and_reading() {
    let map = Keymap::default();
    let all = bound(&map);
    for (context, text, action) in &all {
        let mut changed = map.clone();
        changed.set(*context, text, "none").unwrap();
        assert_eq!(bound(&changed).len(), all.len() - 1, "{text} in {context}");
        changed.set(*context, text, action.as_str()).unwrap();
        assert_eq!(changed, map, "{text} in {context}");
        assert!(changed.set(*context, text, "no-such-action").is_err());
    }
    let names: HashSet<&str> = CONTEXTS.iter().map(|c| c.as_str()).collect();
    assert_eq!(names.len(), CONTEXTS.len());
    assert!(CONTEXTS.iter().all(|c| Context::parse(c.as_str()) == Some(*c)));
    let names: HashSet<&str> = ACTION_IDS.iter().map(|a| a.as_str()).collect();
    assert_eq!(names.len(), ACTION_IDS.len());
    assert!(ACTION_IDS.iter().all(|a| ActionId::parse(a.as_str()) == Some(*a)));
    assert_eq!((Context::parse("nowhere"), ActionId::parse("none")), (None, None));
    let mut changed = map.clone();
    for refused in ["", "hyper+x", "g hyper+x", "g f x", "x, nosuchkey"] {
        assert!(changed.set(Context::Global, refused, "quit").is_err(), "{refused:?}");
    }
    assert_eq!(changed, map, "a refused entry changes nothing");
    searched(all.len() + CONTEXTS.len() + ACTION_IDS.len() + 5);
}

/// A key means what its own view says, else what the view below says, else nothing. A place is
/// named as redefining a key when it binds it to another action. Every chord of the table in
/// every place.
#[test]
fn a_key_means_what_the_nearest_view_says() {
    let map = Keymap::default();
    let chords: HashSet<Chord> = map.bindings.keys().map(|(_, chord)| *chord).collect();
    let mut cases = 0;
    for chord in &chords {
        let own = |c: Context| map.bindings.get(&(c, *chord)).copied();
        for context in CONTEXTS {
            cases += 1;
            let below = inherits(*context).iter().find_map(|c| own(*c));
            assert_eq!(map.lookup(*context, *chord), own(*context).or(below), "{chord} {context}");
        }
        if let Some(action) = own(Context::Global) {
            let named = map.shadowed_in(*chord, action);
            let want: Vec<_> =
                CONTEXTS.iter().filter(|c| own(**c).is_some_and(|a| a != action)).collect();
            assert_eq!(named.iter().collect::<Vec<_>>(), want, "{chord}");
        }
    }
    searched(cases);
}

/// The sheet lists every key of every place once, characters before named keys.
#[test]
fn the_sheet_lists_every_key_once() {
    let map = Keymap::default();
    let mut listed = Vec::new();
    for context in CONTEXTS {
        for (action, chords) in map.entries(*context) {
            let named = |c: &Chord| !matches!(c.code, crossterm::event::KeyCode::Char(_));
            assert!(chords.windows(2).all(|w| named(&w[0]) <= named(&w[1])), "{chords:?}");
            listed.extend(chords.iter().map(|c| (*context, c.to_string(), action)));
        }
        for action in ACTION_IDS {
            let labels = map.sequence_labels(*context, *action);
            listed.extend(labels.into_iter().map(|l| (*context, l, *action)));
        }
    }
    let mut all = bound(&map);
    let key = |b: &(Context, String, ActionId)| (b.0.as_str(), b.1.clone());
    all.sort_by_key(key);
    listed.sort_by_key(key);
    assert_eq!(listed, all);
    searched(all.len());
}

const HINTS: &[(Context, &[(&str, A)])] = &[
    (
        Context::Diagnose,
        &[
            ("j", A::DiagnoseScrollDown),
            ("k", A::DiagnoseScrollUp),
            ("r", A::DiagnoseRefresh),
            ("y", A::DiagnoseCopyId),
            ("D", A::Diagnose),
            ("i", A::Info),
            ("esc", A::DiagnoseClose),
        ],
    ),
    (Context::FileViewer, &[("esc", A::FileViewerClose), ("o", A::FileViewerOsOpen)]),
    (
        Context::FilterMenu,
        &[
            ("space", A::FilterMenuToggle),
            ("a", A::FilterShowAll),
            ("r", A::FilterReset),
            ("F", A::FilterMenu),
        ],
    ),
    (Context::Sections, &[("space", A::SectionsToggle), ("esc", A::ListSections)]),
    (
        Context::History,
        &[
            ("up", A::HistorySelectPrev),
            ("down", A::HistorySelectNext),
            ("enter", A::HistoryRecall),
            ("esc", A::HistoryClose),
        ],
    ),
    (
        Context::Macros,
        &[
            ("up", A::MacrosSelectPrev),
            ("down", A::MacrosSelectNext),
            ("enter", A::MacrosInsert),
            ("esc", A::MacrosClose),
        ],
    ),
    (
        Context::Pins,
        &[
            ("up", A::PinsSelectPrev),
            ("down", A::PinsSelectNext),
            ("enter", A::PinsJump),
            ("m", A::PinsUnpin),
            ("d", A::PinsUnpin),
            ("esc", A::PinsClose),
        ],
    ),
    (
        Context::Notifications,
        &[
            ("up", A::NotificationsPrev),
            ("down", A::NotificationsNext),
            ("1", A::NotificationsAct),
            ("9", A::NotificationsAct),
            ("d", A::NotificationsDismiss),
            ("R", A::NotificationsReadAll),
            ("esc", A::NotificationsClose),
        ],
    ),
    (
        Context::LabelPicker,
        &[
            ("space", A::LabelsToggle),
            ("ctrl+c", A::LabelsCreate),
            ("ctrl+e", A::LabelsEdit),
            ("ctrl+d", A::LabelsDelete),
            ("enter", A::LabelsCommit),
            ("esc", A::LabelsClose),
        ],
    ),
    (
        Context::LabelFilter,
        &[("space", A::LabelFilterToggle), ("a", A::LabelFilterClear), ("esc", A::LabelsClose)],
    ),
    (
        Context::Ask,
        &[
            ("up", A::AskPrevOption),
            ("down", A::AskNextOption),
            ("1", A::AskPickIndex),
            ("9", A::AskPickIndex),
            ("space", A::AskToggleOption),
            ("o", A::AskEditOther),
            ("tab", A::AskNextQuestion),
            ("enter", A::AskSubmit),
            ("esc", A::PromptDefer),
        ],
    ),
    (Context::AskText, &[("enter", A::PromptTextCommit), ("esc", A::PromptTextCancel)]),
    (Context::Plan, &[("j", A::PlanScrollDown), ("k", A::PlanScrollUp), ("esc", A::PromptDefer)]),
    (Context::PlanText, &[("enter", A::PromptTextCommit), ("esc", A::PromptTextCancel)]),
    (
        Context::Spawn,
        &[("ctrl+s", A::SpawnSubmit), ("tab", A::SpawnNextField), ("esc", A::SpawnCancel)],
    ),
    (
        Context::Terminal,
        &[("esc", A::TerminalClose), ("j", A::TerminalScrollDown), ("k", A::TerminalScrollUp)],
    ),
    (
        Context::AccountSwitch,
        &[
            ("enter", A::AccountSwitchCommit),
            ("tab", A::AccountSwitchBinding),
            ("esc", A::AccountSwitchClose),
        ],
    ),
    (
        Context::Catalogue,
        &[("enter", A::ContextAttach), ("tab", A::ContextTab), ("esc", A::ContextClose)],
    ),
    (Context::HarnessMode, &[("enter", A::HarnessModeCommit), ("esc", A::HarnessModeClose)]),
    (Context::ModelPicker, &[("enter", A::PickerApply), ("esc", A::PickerClose)]),
    (Context::Machines, &[("enter", A::MachinesSpawn), ("esc", A::MachinesClose)]),
    (Context::Help, &[("j", A::ScrollDown), ("k", A::ScrollUp)]),
    (
        Context::SessionList,
        &[
            ("space", A::SelectToggle),
            ("V", A::SelectRange),
            ("*", A::SelectAll),
            ("x", A::Archive),
            ("esc", A::SelectClear),
            ("l", A::OpenLabels),
            ("ctrl+g", A::JumpToAttention),
        ],
    ),
    (Context::Conversation, &[("v", A::LineCursor), ("m", A::PinToggle)]),
];

/// The keys the views print next to their overlays do what the print says.
#[test]
fn every_printed_hint_names_a_key_that_works() {
    let map = Keymap::default();
    let mut cases = 0;
    for (context, keys) in HINTS {
        for (text, action) in *keys {
            cases += 1;
            let chord = Chord::parse(text).unwrap();
            assert_eq!(map.lookup(*context, chord), Some(*action), "{text} in {context}");
            assert!(!map.is_prefix(*context, chord), "{text} in {context}");
        }
    }
    searched(cases);
}

fn pressed(code: crossterm::event::KeyCode, mods: crossterm::event::KeyModifiers) -> Chord {
    Chord::from_event(crossterm::event::KeyEvent::new(code, mods))
}

/// The top of a conversation can be reached though `g` also starts `g f`.
#[test]
fn the_top_of_a_conversation_has_a_key_that_is_not_held_back() {
    let map = Keymap::default();
    let here = |(c, _, a): &(Context, String, ActionId)| {
        *c == Context::Conversation && *a == ActionId::ScrollToTop
    };
    let keys: Vec<String> = bound(&map).into_iter().filter(here).map(|b| b.1).collect();
    let held = |text: &String| {
        !text.contains(' ') && map.is_prefix(Context::Conversation, Chord::parse(text).unwrap())
    };
    assert!(!keys.is_empty() && !keys.iter().any(held), "{keys:?}");
}

/// Loading more results is not on the key a terminal sends as Enter.
#[test]
fn more_results_has_a_key_that_arrives() {
    let map = Keymap::default();
    let chords = map.chords_for(Context::ListSearch, ActionId::ListSearchMore);
    assert!(!chords.is_empty() && !chords.contains(&Chord::parse("ctrl+m").unwrap()));
}

/// `Shift+Tab`, as a terminal reports it, goes back a field.
#[test]
fn shift_tab_goes_back_a_field() {
    use crossterm::event::{KeyCode, KeyModifiers};
    let chord = pressed(KeyCode::BackTab, KeyModifiers::SHIFT);
    let map = Keymap::default();
    assert_eq!(map.lookup(Context::Spawn, chord), Some(ActionId::SpawnPrevField));
    assert_eq!(map.lookup(Context::Ask, chord), Some(ActionId::AskPrevQuestion));
}
