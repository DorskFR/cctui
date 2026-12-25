//! The one-line prompt at the bottom of the conversation: `/` searches the
//! transcript, `:` runs a command. Both edit one buffer, so only one can be open.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::action::Effect;
use super::conversation::place;
use super::state::{App, View};
use super::transcript_filter::Filter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Search,
    Command,
}

impl Mode {
    pub const fn sigil(self) -> &'static str {
        match self {
            Self::Search => "/",
            Self::Command => ":",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdLine {
    pub open: Option<Mode>,
    pub input: String,
}

impl CmdLine {
    #[must_use]
    pub const fn mode(&self) -> Option<Mode> {
        self.open
    }
}

/// The committed search: the query, its terms and the entries that matched.
///
/// `hits` holds entry indices into the store, so it is found anew whenever the
/// transcript or the filter has moved: see [`refresh_hits`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Find {
    pub query: String,
    pub terms: Vec<String>,
    pub hits: Vec<usize>,
    /// Which hit `n`/`N` last landed on.
    pub at: Option<usize>,
    /// Where in the transcript that hit is, whatever came in above it since.
    landed: Option<(i64, bool)>,
}

impl Find {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        !self.terms.is_empty()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The next `n` starts from the first hit again.
    pub const fn forget_place(&mut self) {
        self.at = None;
        self.landed = None;
    }

    /// `3/12` for the status line.
    #[must_use]
    pub fn position(&self) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        if self.hits.is_empty() {
            return Some("no matches".to_owned());
        }
        let at = self.at.map_or(0, |a| a + 1);
        Some(format!("{at}/{}", self.hits.len()))
    }
}

/// A line matches when every term is in it: the server AND-matches terms, and a
/// two-word query that lit up lines containing either word would be useless.
#[must_use]
pub fn line_matches(text: &str, terms: &[String]) -> bool {
    if terms.is_empty() {
        return false;
    }
    let hay = text.to_lowercase();
    terms.iter().all(|t| hay.contains(&t.to_lowercase()))
}

/// Entry indices that match, skipping what the filter is hiding: a hit the
/// reader cannot see is not a hit.
#[must_use]
pub fn hits_in(app: &App, session_id: &str, terms: &[String]) -> Vec<usize> {
    if terms.is_empty() {
        return Vec::new();
    }
    let Some(store) = app.conversations.get(session_id) else { return Vec::new() };
    store
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            app.filter.visible(&entry.line) && line_matches(&entry.line.text, terms)
        })
        .map(|(index, _)| index)
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub enum CmdAction {
    Open(Mode),
    /// Open with a verb already typed, so a key can stand for a command.
    OpenPrefilled(Mode, &'static str),
    /// `Tab`: complete the last word as a filesystem path.
    CompletePath,
    Key(KeyEvent),
    Commit,
    Cancel,
    NextHit,
    PrevHit,
    /// `f`: step the quick filter.
    CycleFilter,
    /// `F`: the per-category menu.
    ToggleFilterMenu,
    FilterMenuNext,
    FilterMenuPrev,
    FilterMenuToggle,
    FilterShowAll,
    FilterReset,
}

pub fn reduce(app: &mut App, action: CmdAction) -> Vec<Effect> {
    match action {
        CmdAction::OpenPrefilled(mode, prefix) => {
            if app.view() != View::Conversation {
                return Vec::new();
            }
            app.cmdline.open = Some(mode);
            prefix.clone_into(&mut app.cmdline.input);
            Vec::new()
        }
        CmdAction::CompletePath => {
            complete_path(app);
            Vec::new()
        }
        CmdAction::Open(mode) => {
            if app.view() != View::Conversation {
                return Vec::new();
            }
            app.cmdline.open = Some(mode);
            app.cmdline.input.clear();
            Vec::new()
        }
        CmdAction::Key(key) => {
            edit(&mut app.cmdline, key);
            narrow(app);
            Vec::new()
        }
        CmdAction::Cancel => {
            let was = app.cmdline.open.take();
            app.cmdline.input.clear();
            // Abandoning a search drops its highlight; abandoning a command
            // leaves the transcript alone.
            if was == Some(Mode::Search) {
                app.find.clear();
            }
            Vec::new()
        }
        CmdAction::Commit => commit(app),
        CmdAction::NextHit => {
            step(app, 1);
            Vec::new()
        }
        CmdAction::PrevHit => {
            step(app, -1);
            Vec::new()
        }
        CmdAction::CycleFilter => {
            app.filter.cycle();
            after_filter_change(app)
        }
        CmdAction::ToggleFilterMenu => {
            if app.filter_menu.take().is_some() || app.view() != View::Conversation {
                return Vec::new();
            }
            app.filter_menu = Some(0);
            Vec::new()
        }
        CmdAction::FilterMenuNext => {
            move_menu(app, 1);
            Vec::new()
        }
        CmdAction::FilterMenuPrev => {
            move_menu(app, -1);
            Vec::new()
        }
        CmdAction::FilterMenuToggle => {
            let Some(at) = app.filter_menu else { return Vec::new() };
            let Some(category) = super::transcript_filter::CATEGORIES.get(at).copied() else {
                return Vec::new();
            };
            app.filter.toggle(category);
            after_filter_change(app)
        }
        CmdAction::FilterShowAll => {
            app.filter.show_all();
            after_filter_change(app)
        }
        CmdAction::FilterReset => {
            app.filter.reset();
            after_filter_change(app)
        }
    }
}

fn move_menu(app: &mut App, delta: i32) {
    let len = super::transcript_filter::CATEGORIES.len();
    let at = app.filter_menu.unwrap_or(0);
    app.filter_menu = Some(cctui_clientcore::mention::move_selection(at, delta, len));
}

/// A filter change moves which rows exist, so the render cache and the hit list
/// both have to be rebuilt, and the new filter is written back to disk.
fn after_filter_change(app: &mut App) -> Vec<Effect> {
    app.filter.quick.as_str().clone_into(&mut app.ui.transcript_quick);
    app.ui.transcript_hidden = app.filter.hidden_names().into_iter().collect();
    if let Some(session_id) = app.selected_session_id() {
        let terms = app.find.terms.clone();
        app.find.hits = hits_in(app, &session_id, &terms);
        app.find.at = None;
        clamp_cursor(app, &session_id);
    }
    vec![Effect::SaveUiState(app.ui.clone())]
}

/// The focused line may have just been filtered away; step to one still shown.
fn clamp_cursor(app: &mut App, session_id: &str) {
    let Some(cursor) = app.line_cursor else { return };
    let Some(store) = app.conversations.get(session_id) else { return };
    let visible: Vec<usize> = store
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, e)| app.filter.visible(&e.line))
        .map(|(i, _)| i)
        .collect();
    if visible.contains(&cursor) {
        return;
    }
    app.line_cursor =
        visible.iter().copied().find(|i| *i > cursor).or_else(|| visible.last().copied());
}

/// Puts a paste into the open prompt; `false` when there is none. The prompt is
/// one line, so control characters come out as one space between what they part.
pub fn paste(app: &mut App, text: &str) -> bool {
    if app.cmdline.open.is_none() {
        return false;
    }
    let parts: Vec<&str> = text.split(char::is_control).filter(|part| !part.is_empty()).collect();
    app.cmdline.input.push_str(&parts.join(" "));
    narrow(app);
    true
}

/// Searching narrows as it is typed; a command only runs on Enter.
fn narrow(app: &mut App) {
    if app.cmdline.open == Some(Mode::Search) {
        let query = app.cmdline.input.clone();
        set_query(app, &query);
    }
}

/// Whether a letter is meant as text. Control and Alt together are how some
/// terminals report `AltGr`; either alone makes the key a shortcut.
fn is_text(modifiers: KeyModifiers) -> bool {
    let both = KeyModifiers::CONTROL | KeyModifiers::ALT;
    let held = modifiers & both;
    held.is_empty() || held == both
}

fn edit(cmdline: &mut CmdLine, key: KeyEvent) {
    match key.code {
        KeyCode::Char(c) if is_text(key.modifiers) => cmdline.input.push(c),
        KeyCode::Backspace => {
            cmdline.input.pop();
        }
        _ => {}
    }
}

fn set_query(app: &mut App, query: &str) {
    query.clone_into(&mut app.find.query);
    app.find.terms = cctui_clientcore::search::tokenize_query(query);
    let Some(session_id) = app.selected_session_id() else { return };
    let terms = app.find.terms.clone();
    app.find.hits = hits_in(app, &session_id, &terms);
    app.find.forget_place();
}

/// Finds the hits of the transcript as it is now: rows may have come in above
/// or below, or another conversation may be open. The place among them is that
/// of the line `n` last landed on, or of the hit before it when it is none now,
/// so the next `n` goes on from there wherever the cursor went to read.
pub fn refresh_hits(app: &mut App) {
    let Some(session_id) = app.selected_session_id() else { return };
    let hits = hits_in(app, &session_id, &app.find.terms);
    let Some(store) = app.conversations.get(&session_id) else {
        app.find.hits.clear();
        app.find.forget_place();
        return;
    };
    let entries = store.entries();
    app.find.at = app.find.landed.and_then(|landed| {
        // Rows without a `seq` share a place: the cursor tells them apart.
        let on_cursor = app
            .line_cursor
            .filter(|at| entries.get(*at).is_some_and(|entry| place(entry) == landed))
            .and_then(|at| hits.binary_search(&at).ok());
        on_cursor
            .or_else(|| hits.partition_point(|hit| place(&entries[*hit]) <= landed).checked_sub(1))
    });
    app.find.hits = hits;
}

fn commit(app: &mut App) -> Vec<Effect> {
    let Some(mode) = app.cmdline.open.take() else { return Vec::new() };
    let input = std::mem::take(&mut app.cmdline.input);
    match mode {
        Mode::Search => {
            set_query(app, &input);
            if app.find.terms.is_empty() {
                app.find.clear();
                return Vec::new();
            }
            // Land on the first hit so Enter is never a no-op.
            step(app, 1);
            Vec::new()
        }
        Mode::Command => super::command::run(app, &input),
    }
}

/// Moves to the next or previous hit and focuses it, so line-select's own scroll
/// and highlight carry the viewport there.
///
/// Decision 7 scopes search to the current view: a diagnose panel or terminal
/// pane over the transcript must not have `n` move a cursor nobody can see.
fn step(app: &mut App, delta: i32) {
    if !app.find.is_active() || app.view() != View::Conversation {
        return;
    }
    refresh_hits(app);
    if app.find.hits.is_empty() {
        return;
    }
    let len = app.find.hits.len();
    let next = match app.find.at {
        None if delta < 0 => len - 1,
        None => 0,
        Some(at) if delta < 0 => (at + len - 1) % len,
        Some(at) => (at + 1) % len,
    };
    let hit = app.find.hits[next];
    app.find.at = Some(next);
    app.find.landed = app
        .selected_session_id()
        .and_then(|id| app.conversations.get(&id)?.entries().get(hit).map(place));
    app.line_cursor = Some(hit);
    app.follow_tail = false;
}

/// The filter the TUI starts with: whatever the last run left behind.
#[must_use]
pub fn restore(ui: &crate::config::uistate::UiState) -> Filter {
    let hidden: Vec<String> = ui.transcript_hidden.iter().cloned().collect();
    if ui.transcript_quick.is_empty() && hidden.is_empty() {
        return Filter::default();
    }
    Filter::from_persisted(&ui.transcript_quick, &hidden)
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::{CmdAction, Mode, line_matches, reduce};
    use crate::app::state::{App, ConversationLine, LineKind, View};
    use crate::app::transcript_filter::Category;
    use crate::app::{Action, conversation};
    use crate::testsupport::session;

    fn app() -> App {
        let mut app = App::new();
        app.sessions = vec![session("s-a", "alpha", "active", "working")];
        app.update_aggregates();
        conversation::open(&mut app, "s-a".to_owned());
        for (seq, kind, text) in [
            (1_i64, LineKind::User, "refactor the parser"),
            (2, LineKind::Thinking { redacted: false }, "two parsers to weigh"),
            (3, LineKind::Tool { category: crate::app::ToolCategory::Read }, "src/parser.rs"),
            (4, LineKind::Result { error: false }, "120 lines"),
            (5, LineKind::Assistant, "the parser is done"),
        ] {
            app.conversation_mut("s-a").push_live(Some(seq), ConversationLine::new(kind, text, 0));
        }
        app
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn type_in(app: &mut App, text: &str) {
        for c in text.chars() {
            reduce(app, CmdAction::Key(key(c)));
        }
    }

    #[test]
    fn every_term_has_to_be_present_for_a_line_to_match() {
        let terms = vec!["parse".to_owned(), "done".to_owned()];
        assert!(line_matches("the parser is done", &terms));
        assert!(!line_matches("the parser is running", &terms));
        assert!(!line_matches("anything", &[]), "an empty query matches nothing");
        assert!(line_matches("PARSER", &["parser".to_owned()]), "matching is case-insensitive");
    }

    #[test]
    fn a_search_narrows_as_it_is_typed_and_lands_on_the_first_hit() {
        let mut app = app();
        reduce(&mut app, CmdAction::Open(Mode::Search));
        assert_eq!(app.cmdline.mode(), Some(Mode::Search));

        type_in(&mut app, "parser");
        assert_eq!(app.find.hits, [0, 1, 2, 4]);
        assert_eq!(app.find.at, None, "typing highlights but does not jump");

        reduce(&mut app, CmdAction::Commit);
        assert!(app.cmdline.open.is_none(), "committing closes the prompt");
        assert_eq!(app.find.at, Some(0));
        assert_eq!(app.line_cursor, Some(0), "the hit is focused so the view scrolls to it");
        assert_eq!(app.find.position().as_deref(), Some("1/4"));
    }

    #[test]
    fn the_hit_keys_wrap_in_both_directions() {
        let mut app = app();
        reduce(&mut app, CmdAction::Open(Mode::Search));
        type_in(&mut app, "parser");
        reduce(&mut app, CmdAction::Commit);

        reduce(&mut app, CmdAction::NextHit);
        assert_eq!(app.line_cursor, Some(1));
        reduce(&mut app, CmdAction::PrevHit);
        assert_eq!(app.line_cursor, Some(0));
        reduce(&mut app, CmdAction::PrevHit);
        assert_eq!(app.line_cursor, Some(4), "stepping back from the first wraps to the last");
        reduce(&mut app, CmdAction::NextHit);
        assert_eq!(app.line_cursor, Some(0));
    }

    #[test]
    fn backspace_edits_the_query_and_escape_drops_the_search() {
        let mut app = app();
        reduce(&mut app, CmdAction::Open(Mode::Search));
        type_in(&mut app, "parserx");
        assert!(app.find.hits.is_empty());
        assert_eq!(app.find.position().as_deref(), Some("no matches"));

        reduce(&mut app, CmdAction::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)));
        assert_eq!(app.cmdline.input, "parser");
        assert_eq!(app.find.hits, [0, 1, 2, 4]);

        reduce(&mut app, CmdAction::Cancel);
        assert!(app.cmdline.open.is_none());
        assert!(!app.find.is_active(), "the highlight goes with the prompt");
    }

    #[test]
    fn a_quoted_phrase_stays_one_term() {
        let mut app = app();
        reduce(&mut app, CmdAction::Open(Mode::Search));
        type_in(&mut app, "\"the parser\"");
        assert_eq!(app.find.terms, ["the parser"]);
        assert_eq!(app.find.hits, [0, 4], "the two lines carrying the phrase, not the words apart");
    }

    #[test]
    fn the_hit_keys_are_inert_outside_the_conversation() {
        let mut app = app();
        reduce(&mut app, CmdAction::Open(Mode::Search));
        type_in(&mut app, "parser");
        reduce(&mut app, CmdAction::Commit);
        let landed = app.line_cursor;

        app.router.push(View::Diagnose);
        reduce(&mut app, CmdAction::NextHit);
        assert_eq!(app.line_cursor, landed, "a panel over the transcript swallows n");
        reduce(&mut app, CmdAction::Open(Mode::Search));
        assert!(app.cmdline.open.is_none(), "and it cannot open the prompt either");
    }

    #[test]
    fn stepping_hits_with_no_search_does_nothing() {
        let mut app = app();
        reduce(&mut app, CmdAction::NextHit);
        assert!(app.line_cursor.is_none());
        assert!(app.find.position().is_none());
    }

    #[test]
    fn the_next_hit_follows_the_last_one_when_rows_come_in_while_reading() {
        for (seq, next) in [(6, 2), (0, 3)] {
            for cursor in [Some(3), None] {
                let mut app = app();
                reduce(&mut app, CmdAction::Open(Mode::Search));
                type_in(&mut app, "parser");
                reduce(&mut app, CmdAction::Commit);
                reduce(&mut app, CmdAction::NextHit);
                assert_eq!(app.line_cursor, Some(1));

                app.line_cursor = cursor;
                let more = ConversationLine::new(LineKind::Assistant, "one more parser", 0);
                conversation::stream(&mut app, "s-a", Some(seq), more);
                reduce(&mut app, CmdAction::NextHit);
                assert_eq!(app.line_cursor, Some(next), "row {seq}, cursor {cursor:?}");
            }
        }
    }

    #[test]
    fn another_conversation_with_hits_in_the_same_rows_starts_at_its_first() {
        let mut app = app();
        for id in ["s-b", "s-c"] {
            app.sessions.push(session(id, id, "active", "working"));
            for seq in 1..4 {
                let row = ConversationLine::new(LineKind::Assistant, "a needle", 0);
                app.conversation_mut(id).push_live(Some(seq), row);
            }
        }
        app.update_aggregates();
        conversation::open(&mut app, "s-b".to_owned());
        reduce(&mut app, CmdAction::Open(Mode::Search));
        type_in(&mut app, "needle");
        reduce(&mut app, CmdAction::Commit);
        reduce(&mut app, CmdAction::NextHit);
        assert_eq!(app.find.position().as_deref(), Some("2/3"));

        conversation::open(&mut app, "s-c".to_owned());
        assert_eq!(app.find.position().as_deref(), Some("0/3"));
        reduce(&mut app, CmdAction::NextHit);
        assert_eq!(app.line_cursor, Some(0));
    }

    #[test]
    fn a_filtered_away_line_is_not_a_hit() {
        let mut app = app();
        reduce(&mut app, CmdAction::Open(Mode::Search));
        type_in(&mut app, "parser");
        reduce(&mut app, CmdAction::Commit);
        assert_eq!(app.find.hits, [0, 1, 2, 4]);

        app.filter.toggle(Category::Thinking);
        let effects = super::after_filter_change(&mut app);
        assert!(!effects.is_empty(), "the filter is persisted");
        assert_eq!(app.find.hits, [0, 2, 4], "the hidden thinking line drops out");
    }

    #[test]
    fn the_quick_filter_cycles_and_persists() {
        let mut app = app();
        assert_eq!(reduce(&mut app, CmdAction::CycleFilter).len(), 1);
        assert_eq!(app.filter.quick.as_str(), "assistant");
        assert_eq!(app.ui.transcript_quick, "assistant");
        let restored = super::restore(&app.ui);
        assert_eq!(restored, app.filter);
    }

    #[test]
    fn the_menu_wraps_and_toggles_the_focused_category() {
        let mut app = app();
        reduce(&mut app, CmdAction::ToggleFilterMenu);
        assert_eq!(app.filter_menu, Some(0));
        reduce(&mut app, CmdAction::FilterMenuPrev);
        assert_eq!(
            app.filter_menu,
            Some(crate::app::transcript_filter::CATEGORIES.len() - 1),
            "stepping back from the top wraps"
        );
        reduce(&mut app, CmdAction::FilterMenuNext);
        assert_eq!(app.filter_menu, Some(0));

        reduce(&mut app, CmdAction::FilterMenuToggle);
        assert!(!app.filter.shows(Category::Assistant));
        reduce(&mut app, CmdAction::ToggleFilterMenu);
        assert!(app.filter_menu.is_none(), "the same key closes it");
    }

    #[test]
    fn hiding_the_focused_line_moves_the_cursor_to_one_still_shown() {
        let mut app = app();
        app.line_cursor = Some(1);
        app.filter.toggle(Category::Thinking);
        super::after_filter_change(&mut app);
        assert_eq!(app.line_cursor, Some(2), "the next visible line takes the focus");
    }

    #[test]
    fn the_prompt_only_opens_over_the_conversation() {
        let mut app = App::new();
        app.sessions = vec![session("s-a", "alpha", "active", "working")];
        assert_eq!(app.view(), View::SessionList);
        reduce(&mut app, CmdAction::Open(Mode::Search));
        assert!(app.cmdline.open.is_none());
        reduce(&mut app, CmdAction::ToggleFilterMenu);
        assert!(app.filter_menu.is_none());
    }

    #[test]
    fn show_all_and_reset_are_both_reachable_and_persisted() {
        let mut app = app();
        reduce(&mut app, CmdAction::FilterShowAll);
        assert!(app.filter.shows(Category::Mcp));
        assert!(app.ui.transcript_hidden.is_empty());

        reduce(&mut app, CmdAction::FilterReset);
        assert!(!app.filter.shows(Category::Mcp));
        assert_eq!(app.filter, crate::app::transcript_filter::Filter::default());
    }

    #[test]
    fn the_search_action_reaches_the_reducer_through_the_action_enum() {
        let mut app = app();
        crate::app::reduce(&mut app, Action::CmdLine(CmdAction::Open(Mode::Search)));
        assert_eq!(app.cmdline.mode(), Some(Mode::Search));
    }
}

/// Complete the path `attach` is being given, in place. A directory keeps its
/// trailing slash so the next `Tab` descends into it; an ambiguous prefix grows
/// to the longest common one and stops.
///
/// A name may hold blanks, so everything after the verb is tried as one path
/// first, and then what starts at each later word that can only be a path.
fn complete_path(app: &mut App) {
    if app.cmdline.open != Some(Mode::Command) {
        return;
    }
    let input = app.cmdline.input.as_str();
    let Some(verb) = input.split_whitespace().next().filter(|v| matches!(*v, "attach" | "a"))
    else {
        return;
    };
    let given = input.trim_start()[verb.len()..].trim_start();
    if given.is_empty() && !input.ends_with(char::is_whitespace) {
        return;
    }
    let first = input.len() - given.len();
    let later = given
        .char_indices()
        .filter(|(at, c)| matches!(*c, '/' | '~') && given[..*at].ends_with(char::is_whitespace))
        .map(|(at, _)| first + at);
    let completed = std::iter::once(first)
        .chain(later)
        .find_map(|at| completion(&input[at..]).map(|path| format!("{}{path}", &input[..at])));
    if let Some(completed) = completed {
        app.cmdline.input = completed;
    }
}

/// `path` grown as far as the names on disk agree; `None` when none begins so.
fn completion(path: &str) -> Option<String> {
    let expanded = expand_home(path);
    let (dir, prefix) = expanded
        .rfind('/')
        .map_or(("./", expanded.as_str()), |i| (&expanded[..=i], &expanded[i + 1..]));
    let mut matches: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !name.starts_with(prefix) {
                return None;
            }
            // A link to a directory is one. Only a link is followed: asking every
            // name of a slow disk would hold up the screen.
            let dir = entry
                .file_type()
                .is_ok_and(|kind| kind.is_dir() || (kind.is_symlink() && entry.path().is_dir()));
            Some(if dir { format!("{name}/") } else { name })
        })
        .collect();
    if matches.is_empty() {
        return None;
    }
    matches.sort();
    Some(format!("{dir}{}", longest_common_prefix(&matches)))
}

/// `~` and `~/x` resolve against `$HOME`; anything else is returned as given,
/// `~bob/x` too: that is the home of someone else.
#[must_use]
pub fn expand_home(path: &str) -> String {
    let Some(rest) = path.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with('/'))
    else {
        return path.to_owned();
    };
    let Some(home) = std::env::var_os("HOME") else { return path.to_owned() };
    let home = home.to_string_lossy().into_owned();
    if rest.is_empty() { home } else { format!("{home}{rest}") }
}

fn longest_common_prefix(names: &[String]) -> String {
    let Some(first) = names.first() else { return String::new() };
    let mut end = first.len();
    for name in &names[1..] {
        end = end.min(
            first
                .char_indices()
                .zip(name.chars())
                .take_while(|((_, a), b)| a == b)
                .last()
                .map_or(0, |((i, a), _)| i + a.len_utf8()),
        );
    }
    first[..end].to_owned()
}

#[cfg(test)]
mod path_completion_tests {
    use super::{CmdAction, Mode, expand_home, reduce};
    use crate::app::state::{App, View};
    use crate::testsupport::session;

    fn app() -> App {
        let mut app = App::new();
        app.sessions = vec![session("s-a", "alpha", "active", "working")];
        app.update_aggregates();
        app.router.push(View::Conversation);
        app
    }

    #[test]
    fn a_home_relative_path_expands() {
        let home = std::env::var("HOME").expect("HOME");
        assert_eq!(expand_home("~/x.txt"), format!("{home}/x.txt"));
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home("/abs/x"), "/abs/x");
        assert_eq!(expand_home("rel/x"), "rel/x");
    }

    #[test]
    fn ctrl_o_opens_the_command_line_with_the_verb_already_typed() {
        let mut app = app();
        reduce(&mut app, CmdAction::OpenPrefilled(Mode::Command, "attach "));
        assert_eq!(app.cmdline.open, Some(Mode::Command));
        assert_eq!(app.cmdline.input, "attach ");
    }

    #[test]
    fn tab_completes_the_last_word_against_the_real_directory() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::write(dir.path().join("alpha.txt"), b"x").expect("write");
        std::fs::write(dir.path().join("alphabet.txt"), b"x").expect("write");
        std::fs::write(dir.path().join("beta.txt"), b"x").expect("write");

        let mut app = app();
        reduce(&mut app, CmdAction::OpenPrefilled(Mode::Command, "attach "));
        app.cmdline.input = format!("attach {}/al", dir.path().display());
        reduce(&mut app, CmdAction::CompletePath);
        assert_eq!(app.cmdline.input, format!("attach {}/alpha", dir.path().display()));

        app.cmdline.input = format!("attach {}/b", dir.path().display());
        reduce(&mut app, CmdAction::CompletePath);
        assert_eq!(app.cmdline.input, format!("attach {}/beta.txt", dir.path().display()));
    }

    #[test]
    fn completion_leaves_the_verb_and_earlier_words_alone() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::write(dir.path().join("only.md"), b"x").expect("write");
        let mut app = app();
        reduce(&mut app, CmdAction::OpenPrefilled(Mode::Command, "attach "));
        app.cmdline.input = format!("attach notes {}/on", dir.path().display());
        reduce(&mut app, CmdAction::CompletePath);
        assert_eq!(app.cmdline.input, format!("attach notes {}/only.md", dir.path().display()));
    }

    #[test]
    fn completion_does_nothing_in_search_mode() {
        let mut app = app();
        reduce(&mut app, CmdAction::Open(Mode::Search));
        app.cmdline.input = "/tm".to_owned();
        reduce(&mut app, CmdAction::CompletePath);
        assert_eq!(app.cmdline.input, "/tm", "search is not a path");
    }
}
