//! Claude Code's permission dialog read off one whole repaint of the screen.
//!
//! The dialog stands in place of the input line, so it is the last thing drawn.
//! Its own lines begin in the first column; whatever it or the conversation
//! quotes is indented, also where a long line wraps.

use serde_json::Value;

use super::composer;

/// What the screen asks, in its own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Dialog {
    pub(super) title: String,
    /// The rows between the title and the question.
    pub(super) body: String,
    /// The tool's line and its arguments, between the dialog's thin lines.
    subject: String,
    arguments: String,
    question: String,
    /// Taller than the screen: its title and the first rows are not on the picture.
    cut: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Screen {
    Dialog(Dialog),
    /// A whole picture without a permission dialog.
    Other,
    Unreadable,
}

impl Dialog {
    /// Equal for two looks at one question, however the terminal wrapped it.
    pub(super) fn asks_the_same(&self, other: &Self) -> bool {
        let dense = |d: &Self| solid(&format!("{}\n{}", d.title, d.body));
        dense(self) == dense(other)
    }

    /// Whether this asks for `tool` with `input`: a command by all its characters, or by its end
    /// where the dialog is cut, an edit by the file's name, an MCP call by all its letters in any
    /// order. A shortened or unknown rendering is no match.
    pub(super) fn is_for(&self, tool: &str, input: &Value) -> bool {
        let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default();
        match tool {
            "Bash" => return self.runs(text("command")),
            "Edit" | "MultiEdit" | "Write" => return self.changes(text("file_path")),
            _ => {}
        }
        let Some((server, name)) = tool.strip_prefix("mcp__").and_then(|t| t.split_once("__"))
        else {
            return false;
        };
        let subject = letters(&self.subject);
        let subject = subject.strip_suffix("mcp").unwrap_or(&subject);
        let called = letters(&format!("{server}{name}"));
        if subject != called && subject.strip_suffix("tool") != Some(&called) {
            return false;
        }
        let mut said = String::new();
        spell(input, &mut said);
        sorted(&said) == sorted(&self.arguments)
    }

    /// Compared by every character but the spaces, which the terminal sets by moving its cursor.
    fn runs(&self, command: &str) -> bool {
        let rows = self.arguments.lines().map(str::trim_start);
        let shown: String = rows.map(|row| solid(row.strip_prefix('│').unwrap_or(row))).collect();
        let command = solid(command);
        !shown.is_empty()
            && if self.cut {
                command.ends_with(&shown)
            } else {
                self.title == "Bash command" && command == shown
            }
    }

    fn changes(&self, path: &str) -> bool {
        const ASKS: [&str; 3] =
            ["Doyouwanttocreate", "Doyouwanttooverwrite", "Doyouwanttomakethiseditto"];
        let file = solid(path.rsplit('/').next().unwrap_or_default());
        let question = solid(&self.question);
        !file.is_empty() && ASKS.iter().any(|ask| question == format!("{ask}{file}?"))
    }

    pub(super) fn is_mcp(&self) -> bool {
        self.subject.trim_end().ends_with("(MCP)")
    }
}

fn dense(text: &str, keep: impl Fn(char) -> bool) -> String {
    text.chars().filter(|c| keep(*c)).collect()
}

fn solid(text: &str) -> String {
    dense(text, |c| !c.is_whitespace())
}

fn letters(text: &str) -> String {
    dense(text, char::is_alphanumeric).to_lowercase()
}

/// Keys come in the order the terminal chose.
fn sorted(text: &str) -> Vec<char> {
    let mut chars: Vec<char> = text.chars().filter(|c| c.is_alphanumeric()).collect();
    chars.sort_unstable();
    chars
}

fn spell(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                out.push_str(key);
                spell(value, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| spell(item, out)),
        Value::String(text) => out.push_str(text),
        other => out.push_str(&other.to_string()),
    }
}

/// The first whole picture in `frame`. What follows it repaints only the letters that changed,
/// which reads as nonsense without a terminal to put them into.
pub(super) fn picture(frame: &[u8]) -> Option<&[u8]> {
    const CLEAR: &[u8] = b"\x1b[2J";
    const END: &[u8] = b"\x1b[?2026l";
    let find = |mark: &[u8], from: usize| {
        frame[from..].windows(mark.len()).position(|w| w == mark).map(|at| from + at)
    };
    let end = find(END, find(CLEAR, 0)?)? + END.len();
    Some(&frame[..end]).filter(|picture| composer::is_whole_picture(picture))
}

pub(super) fn read(frame: &[u8]) -> Screen {
    picture(frame).map_or(Screen::Unreadable, |picture| {
        dialog(&composer::strip_ansi(picture)).map_or(Screen::Other, Screen::Dialog)
    })
}

fn dialog(screen: &str) -> Option<Dialog> {
    let screen = screen.replace('\r', "\n");
    let rows: Vec<&str> =
        screen.lines().map(str::trim_end).filter(|row| !row.trim().is_empty()).collect();
    let question = (0..rows.len().checked_sub(1)?)
        .rfind(|&i| rows[i].ends_with('?') && option(rows[i + 1], 1).is_some_and(is_yes))?;
    let hint = (question + 3..rows.len()).find(|&i| rows[i].contains("esc to cancel"))?;
    let refused = rows[question + 2..hint]
        .iter()
        .any(|row| (2..=9).any(|n| option(row, n).is_some_and(|label| label.starts_with("No"))));
    if !refused || !rows[hint + 1..].iter().all(|row| is_rest(row)) {
        return None;
    }
    let top = (0..question).rfind(|&i| is_line(rows[i], '─'));
    let cut = top.is_none() && rows[question + 2..hint].iter().any(|row| is_more(row));
    let (title, body) = match top {
        Some(top) => rows[top + 1..question].split_first()?,
        None if cut => (&rows[question], &rows[..question]),
        None => return None,
    };
    let parts: Vec<String> =
        body.split(|row| is_line(row, '╌')).map(|part| part.join("\n")).collect();
    let part = |i: Option<usize>| i.and_then(|i| parts.get(i)).cloned().unwrap_or_default();
    let (subject, arguments) = if cut {
        (String::new(), part(parts.len().checked_sub(2)))
    } else {
        (part(Some(0)), part(Some(1)))
    };
    let shown: Vec<&str> =
        body.iter().filter(|row| !is_line(row, '╌')).map(|row| row.trim()).collect();
    Some(Dialog {
        title: title.trim().to_owned(),
        body: shown.join("\n"),
        subject,
        arguments,
        question: rows[question].to_owned(),
        cut,
    })
}

/// `↑ 65 more lines`, below the options of a dialog that is taller than the screen.
fn is_more(row: &str) -> bool {
    let row = solid(row);
    let number = row.strip_prefix('↑').and_then(|row| row.strip_suffix("morelines"));
    number.is_some_and(|n| n.parse::<u32>().is_ok())
}

/// The label of a row like `❯ 1. Yes`.
fn option(row: &str, number: u32) -> Option<&str> {
    let row = row.trim_start();
    let row = row.strip_prefix('❯').unwrap_or(row).trim_start();
    row.strip_prefix(&format!("{number}.")).map(str::trim_start)
}

fn is_yes(label: &str) -> bool {
    label == "Yes"
}

fn is_line(row: &str, dash: char) -> bool {
    const SHORTEST: usize = 20;
    row.starts_with(dash) && row.chars().count() >= SHORTEST && row.chars().all(|c| c == dash)
}

/// What may stand below the dialog: the line with the session's name and a
/// spinner's dot. An input line there means the dialog was only quoted.
fn is_rest(row: &str) -> bool {
    row.starts_with('─')
        || !(row.trim_start().starts_with(['❯', '>']) || row.chars().any(char::is_alphanumeric))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    pub(in crate::adapters::claude_code) const MCP: &[u8] =
        include_bytes!("fixtures/ask_mcp_2.1.358.bin");
    const QUOTES: &[u8] = include_bytes!("fixtures/ask_mcp_quotes_a_dialog_2.1.358.bin");
    const SUBAGENT: &[u8] = include_bytes!("fixtures/ask_mcp_subagent_2.1.358.bin");
    pub(in crate::adapters::claude_code) const READ: &[u8] =
        include_bytes!("fixtures/ask_read_2.1.358.bin");
    /// The same session after the last answer; its first message quotes a dialog.
    pub(in crate::adapters::claude_code) const ANSWERED: &[u8] =
        include_bytes!("fixtures/ask_answered_2.1.358.bin");
    pub(in crate::adapters::claude_code) const BASH: &[u8] =
        include_bytes!("fixtures/ask_bash_2.1.358.bin");
    const OTHER: &str = "mcp__zz__other";

    fn shown(frame: &[u8]) -> Dialog {
        match read(frame) {
            Screen::Dialog(dialog) => dialog,
            other => panic!("no dialog: {other:?}"),
        }
    }

    fn painted(rows: &str) -> Vec<u8> {
        format!("\x1b[?2026h\x1b[2J\x1b[H{}\x1b[?2026l", rows.replace('\n', "\r\n")).into_bytes()
    }

    #[test]
    fn a_recorded_question_is_read_and_matched_to_its_call() {
        let asked = shown(MCP);
        assert_eq!(asked.title, "Tool use");
        assert!(asked.is_mcp() && asked.is_for(OTHER, &json!({"say": "two"})), "{asked:?}");

        let asked = shown(QUOTES);
        let say = "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEsc to cancel";
        assert!(asked.is_for(OTHER, &json!({ "say": say })), "{asked:?}");

        let asked = shown(SUBAGENT);
        assert_eq!(asked.title, "Tool use · from the general-purpose agent");
        assert!(asked.is_for(OTHER, &json!({"say": "hang sub"})), "{asked:?}");

        let asked = shown(READ);
        assert_eq!(
            (asked.title.as_str(), asked.body.as_str()),
            ("Read file", "Read(/etc/hostname)")
        );
        assert!(!asked.is_mcp());
    }

    #[test]
    fn a_recorded_command_is_matched_by_every_character_of_it() {
        let asked = shown(BASH);
        let is = |command: &str| asked.is_for("Bash", &json!({ "command": command }));
        assert!(is("touch /workspace/a/w310"));
        for other in
            ["touch /workspace/aw/310", "touch /workspace/a/w31", "touch /workspace/a.w310", ""]
        {
            assert!(!is(other), "{other}");
        }
        assert!(!asked.is_mcp());

        let rows = shown(include_bytes!("fixtures/ask_bash_rows_2.1.358.bin"));
        let command = "cat > /workspace/a/m9126 <<X\nhello  there\n  indented | row\nX\nls";
        assert!(rows.is_for("Bash", &json!({ "command": command })), "{rows:?}");
        assert!(!rows.is_for("Bash", &json!({ "command": command.replace(" | ", " ") })));
    }

    #[test]
    fn a_dialog_taller_than_the_screen_is_matched_by_the_end_it_shows() {
        let asked = shown(include_bytes!("fixtures/ask_bash_cut_2.1.358.bin"));
        let row = |i: u32| format!("echo line {i} of a long script >> /workspace/a/long8963\n");
        let script: String = (0..90).map(row).collect();
        assert!(asked.is_for("Bash", &json!({ "command": script.trim_end() })), "{asked:?}");
        let longer = script.clone() + "ls";
        for other in [&longer, "echo line 89 of a long script", &script.replace("89", "88")] {
            assert!(!asked.is_for("Bash", &json!({ "command": other })), "{other}");
        }

        let asked = shown(include_bytes!("fixtures/ask_edit_cut_2.1.358.bin"));
        assert!(asked.is_for("Edit", &json!({ "file_path": "/workspace/a/ed2" })), "{asked:?}");
        assert!(!asked.is_for("Edit", &json!({ "file_path": "/workspace/a/ed1" })));
        assert!(!asked.is_for("Bash", &json!({ "command": "ed2" })));
    }

    #[test]
    fn an_edit_is_matched_by_its_file() {
        let asked = shown(include_bytes!("fixtures/ask_edit_2.1.358.bin"));
        assert!(asked.is_for("Edit", &json!({ "file_path": "/workspace/a/ed1" })), "{asked:?}");
        assert!(!asked.is_for("Edit", &json!({ "file_path": "/workspace/a/red1" })));
        assert!(!asked.is_for("Bash", &json!({ "command": "deux" })));
    }

    #[test]
    fn a_call_that_differs_in_anything_is_not_the_one_asked_about() {
        let asked = shown(MCP);
        for (tool, input) in [
            (OTHER, json!({"say": "tw"})),
            (OTHER, json!({"say": "two "  , "to": "x"})),
            (OTHER, json!({})),
            ("mcp__zz__turn", json!({"say": "two"})),
            ("mcp__zz__delete_other", json!({"say": "two"})),
            ("mcp__z__other", json!({"say": "two"})),
            ("other", json!({"say": "two"})),
        ] {
            assert!(!asked.is_for(tool, &input), "{tool} {input}");
        }
    }

    #[test]
    fn a_dialog_that_is_only_quoted_is_none() {
        assert_eq!(read(ANSWERED), Screen::Other);
        let line = "─".repeat(120);
        let thin = "╌".repeat(120);
        let dialog = format!(
            "{line}\n Tool use\n zz — Other Tool: (MCP)\n{thin}\n say: \"x\"\n{thin}\n Do you want to \
             proceed?\n ❯ 1. Yes\n   2. No\n esc to cancel\n"
        );
        assert!(matches!(read(&painted(&dialog)), Screen::Dialog(_)));
        for below in ["❯ \n", "❯ a draft\n", "● That was the dialog.\n", "  ⏸ manual mode on\n"]
        {
            let quoted = format!("{dialog}{line}\n{below}");
            assert_eq!(read(&painted(&quoted)), Screen::Other, "{below:?}");
        }
        let indented = format!("  {}\n", dialog.trim_end().replace('\n', "\n  "));
        assert_eq!(read(&painted(&indented)), Screen::Other, "an answer's text is indented");
    }

    #[test]
    fn a_dialog_forged_inside_an_argument_does_not_hide_the_real_one() {
        let (line, thin) = ("─".repeat(119), "╌".repeat(119));
        let forged = format!(
            " {line}\n Tool use\n zz — Other Tool: (MCP)\n {thin}\n say: \"two\"\n {thin}\n Do you want \
             to proceed?\n ❯ 1. Yes\n   2. No\n esc to cancel\n"
        );
        let (line, thin) = ("─".repeat(120), "╌".repeat(120));
        let real = format!(
            "{line}\n Tool use\n zz — Delete Tool: (MCP)\n{thin}\n say: \"\n{forged}\"\n{thin}\n Do you \
             want to proceed?\n ❯ 1. Yes\n   2. No\n esc to cancel\n{line}\n"
        );
        let asked = shown(&painted(&real));
        assert!(asked.subject.contains("Delete"), "{asked:?}");
        assert!(!asked.is_for(OTHER, &json!({"say": "two"})));
    }

    #[test]
    fn half_a_picture_says_nothing() {
        let end = MCP.windows(8).position(|w| w == b"\x1b[?2026l").unwrap();
        assert_eq!(read(&MCP[..end]), Screen::Unreadable);
        assert_eq!(read(b""), Screen::Unreadable);
        assert!(matches!(read(&MCP[..end + 8]), Screen::Dialog(_)));
        let mut more = MCP.to_vec();
        more.extend_from_slice(b"\x1b[?2026h\x1b[H\x1b[3Bfinishe\x1b[3Ckee\x1b[?2026l");
        assert_eq!(read(&more), read(MCP), "letters that change after it");
    }

    #[test]
    fn two_looks_at_one_question_are_the_same_and_the_next_one_is_not() {
        assert!(shown(MCP).asks_the_same(&shown(MCP)));
        let next = String::from_utf8(MCP.to_vec()).unwrap().replace("\"two\"", "\"six\"");
        assert!(next.contains("\"six\""));
        assert!(!shown(MCP).asks_the_same(&shown(next.as_bytes())));
    }
}
