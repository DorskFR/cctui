use super::*;
use crate::app::{Action, reduce};
use crate::testsupport::session;

/// The list as three sessions make it, each absent or in one of two groups, which also decide the
/// order.
fn list(code: usize) -> Vec<SessionListItem> {
    let groups = [None, Some("blocked"), Some("working")];
    ["a", "b", "c"]
        .into_iter()
        .enumerate()
        .filter_map(|(at, id)| {
            Some(session(id, id, "active", groups[code / 3_usize.pow(at as u32) % 3]?))
        })
        .collect()
}

fn on_screen(app: &App) -> Vec<String> {
    app.flattened_sessions().iter().map(|s| s.id.clone()).collect()
}

/// The cursor stays on its session when a new list comes, wherever that session now stands; when
/// it is gone, on the row where it was, or the last one. A key that moves it goes one row or to an
/// end, never outside. So the next key acts on the session one was looking at. Bound: every two
/// lists of up to three sessions in two groups, with the cursor on every row.
#[test]
fn the_cursor_stays_on_its_session() {
    let mut cases = 0;
    let mut app = App::new();
    for before in 0..27 {
        for after in 0..27 {
            for row in 0..list(before).len().max(1) {
                cases += 1;
                reduce(&mut app, Action::SessionsLoaded(list(before)));
                reduce(&mut app, Action::SelectIndex(row));
                let was = app.selected_session_id();
                assert_eq!(was.as_ref(), on_screen(&app).get(row), "{before} row {row}");
                reduce(&mut app, Action::SessionsLoaded(list(after)));
                let now = on_screen(&app);
                let last = now.len().saturating_sub(1);
                let same = now.iter().position(|id| Some(id) == was.as_ref());
                let want = same.unwrap_or_else(|| row.min(last));
                assert_eq!(app.selected_index, want, "{was:?} of {before} in {now:?}");
                for (key, to) in [
                    (Action::SelectNext, (want + 1).min(last)),
                    (Action::SelectPrev, (want + 1).min(last).saturating_sub(1)),
                    (Action::SelectLast, last),
                    (Action::SelectFirst, 0),
                ] {
                    // One after the other: down, back up, to the end, to the start.
                    reduce(&mut app, key);
                    assert_eq!(app.selected_index, to, "after {want} in {now:?}");
                }
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
