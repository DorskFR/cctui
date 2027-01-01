use std::collections::BTreeMap;
use std::os::unix::fs::symlink;

use super::*;

const ID: &str = "0b7e1c5e-1111-4222-8333-444455556666";
/// The same id with more behind it, and one that differs in the last letter.
const NEXT: [&str; 2] =
    ["0b7e1c5e-1111-4222-8333-4444555566667", "0b7e1c5e-1111-4222-8333-444455556667"];
const TURN: &str = "{\"type\":\"user\",\"message\":{\"content\":\"hello\"}}\n";
const QUIET: Duration = Duration::from_hours(24);

struct Machine {
    tmp: tempfile::TempDir,
    roots: Roots,
}

fn machine() -> Machine {
    let tmp = tempfile::tempdir().unwrap();
    let at = |name: &str| tmp.path().join(name);
    let roots = Roots {
        claude: at("claude"),
        outputs: at("out"),
        projects: at("projects"),
        uploads: at("up"),
        fetched: at("fetched"),
        ledger: at("state/purged"),
    };
    let m = Machine { tmp, roots };
    for id in [ID, NEXT[0], NEXT[1]] {
        m.write(&format!("projects/-w/{id}.jsonl"), TURN);
        m.write(&format!("projects/-w/{id}/subagents/agent-1.jsonl"), "{}\n");
        m.write(&format!("projects/-w/{id}/tool-results/a.txt"), "12345");
        m.write(&format!("up/{id}/screen.png"), "png");
    }
    m.write(&format!("projects/-w/{ID}.jsonl.bak"), "not ours");
    m.write(&format!("projects/-w-other/{ID}.jsonl"), "another folder");
    m
}

fn order(id: &str) -> PurgeOrder {
    PurgeOrder {
        local_id: id.to_owned(),
        command_id: uuid::Uuid::new_v4(),
        working_dir: "/w/".to_owned(),
        quiet: QUIET,
        seen_bytes: TURN.len() as u64,
        expires_at: chrono::Utc::now(),
    }
}

/// Two days after everything was written.
fn later() -> SystemTime {
    SystemTime::now() + QUIET * 2
}

impl Machine {
    fn write(&self, path: &str, body: &str) {
        let path = self.tmp.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn path(&self, path: &str) -> PathBuf {
        self.tmp.path().join(path)
    }

    /// Every file below the machine but the ledger, with its content.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                    walk(&path, out);
                } else {
                    let body = std::fs::read(&path).unwrap_or_default();
                    out.insert(path, body);
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(self.tmp.path(), &mut out);
        out.remove(&self.roots.ledger);
        out
    }

    fn purge(&self, order: &PurgeOrder) -> PurgeOutcome {
        match look(&self.roots, order, later()) {
            Ok(Look::There) => delete(&self.roots, order),
            Ok(Look::Gone(outcome)) => outcome,
            Err(why) => PurgeOutcome::Kept { why },
        }
    }

    /// Kept for `why`, and not a byte is different.
    fn keeps(&self, order: &PurgeOrder, why: PurgeKept) {
        let before = self.files();
        assert_eq!(self.purge(order), PurgeOutcome::Kept { why });
        assert_eq!(self.files(), before);
    }
}

#[test]
fn it_deletes_what_carries_exactly_this_id_and_says_the_same_again() {
    let m = machine();
    let mut left = m.files();
    left.retain(|path, _| {
        let path = path.strip_prefix(m.tmp.path()).unwrap().to_str().unwrap();
        path != format!("projects/-w/{ID}.jsonl")
            && !path.starts_with(&format!("projects/-w/{ID}/"))
            && !path.starts_with(&format!("up/{ID}/"))
    });
    let bytes = TURN.len() as u64 + 3 + 5 + 3;
    let done = PurgeOutcome::Done { files: 4, bytes };
    assert_eq!(m.purge(&order(ID)), done);
    assert_eq!(m.files(), left, "its neighbours, and those whose name begins with its id, stay");
    assert!(
        !m.path(&format!("projects/-w/{ID}")).exists() && !m.path(&format!("up/{ID}")).exists()
    );
    assert_eq!(m.purge(&order(ID)), done, "a repeat");
    assert_eq!(m.files(), left);
}

#[test]
fn a_deletion_that_was_cut_short_is_finished_with_the_first_counts() {
    let m = machine();
    let found = find(&paths(&m.roots, &order(ID)).unwrap()).unwrap();
    record(&m.roots.ledger, ID, &found).unwrap();
    std::fs::remove_dir_all(m.path(&format!("up/{ID}"))).unwrap();
    let whole = PurgeOutcome::Done { files: found.files, bytes: found.bytes };
    assert_eq!(m.purge(&order(ID)), whole);
    assert!(!m.path(&format!("projects/-w/{ID}.jsonl")).exists());
}

#[test]
fn an_id_or_a_folder_that_could_name_another_path_is_refused() {
    let m = machine();
    for id in [
        "",
        ".",
        "..",
        "*",
        "../-w/0b7e1c5e-1111-4222-8333-444455556666",
        "/etc/passwd",
        "0b7e1c5e",
        "0b7e1c5e111142228333444455556666",
        "0B7E1C5E-1111-4222-8333-444455556666",
        "{0b7e1c5e-1111-4222-8333-444455556666}",
        "0b7e1c5e-1111-4222-8333-444455556666/..",
        "0b7e1c5e-1111-4222-8333-444455556666\0",
    ] {
        m.keeps(&order(id), PurgeKept::BadId);
    }
    for dir in ["", "/", "w", "..", "../w", "/w\0", "~"] {
        m.keeps(&PurgeOrder { working_dir: dir.to_owned(), ..order(ID) }, PurgeKept::BadId);
    }
    let up = PurgeOrder { working_dir: "/../w".to_owned(), ..order(ID) };
    m.keeps(&up, PurgeKept::NotFound);
}

#[test]
fn a_link_anywhere_below_a_root_keeps_the_session() {
    let outside = |m: &Machine| {
        m.write("outside/private.txt", "somebody's");
        m.path("outside")
    };
    let transcript = format!("projects/-w/{ID}.jsonl");
    let folder = format!("projects/-w/{ID}");
    let uploads = format!("up/{ID}");

    let m = machine();
    let target = outside(&m).join("private.txt");
    std::fs::remove_file(m.path(&transcript)).unwrap();
    symlink(target, m.path(&transcript)).unwrap();
    m.keeps(&order(ID), PurgeKept::Link);

    for dir in [&folder, &uploads] {
        let m = machine();
        std::fs::remove_dir_all(m.path(dir)).unwrap();
        symlink(outside(&m), m.path(dir)).unwrap();
        m.keeps(&order(ID), PurgeKept::Link);

        let m = machine();
        symlink(outside(&m), m.path(dir).join("inside")).unwrap();
        m.keeps(&order(ID), PurgeKept::Link);
    }

    let m = machine();
    std::fs::rename(m.path("projects/-w"), m.path("moved")).unwrap();
    symlink(m.path("moved"), m.path("projects/-w")).unwrap();
    m.keeps(&order(ID), PurgeKept::Link);
}

/// The order comes from the look; what changed since is looked at again.
#[test]
fn a_link_put_there_after_the_look_is_not_followed() {
    let m = machine();
    assert_eq!(look(&m.roots, &order(ID), later()), Ok(Look::There));
    m.write("outside/private.txt", "somebody's");
    let folder = m.path(&format!("projects/-w/{ID}"));
    std::fs::remove_dir_all(&folder).unwrap();
    symlink(m.path("outside"), &folder).unwrap();
    let before = m.files();
    assert_eq!(delete(&m.roots, &order(ID)), PurgeOutcome::Kept { why: PurgeKept::Link });
    assert_eq!(m.files(), before);
}

#[test]
fn files_touched_lately_keep_the_session_whichever_they_are() {
    for file in [
        format!("projects/-w/{ID}.jsonl"),
        format!("projects/-w/{ID}/subagents/agent-1.jsonl"),
        format!("up/{ID}/screen.png"),
    ] {
        let m = machine();
        let touched = later() - QUIET + Duration::from_mins(1);
        std::fs::File::options()
            .write(true)
            .open(m.path(&file))
            .unwrap()
            .set_modified(touched)
            .unwrap();
        m.keeps(&order(ID), PurgeKept::Busy);
    }
    let m = machine();
    assert_eq!(look(&m.roots, &order(ID), SystemTime::now()), Err(PurgeKept::Busy));
    let back = SystemTime::now() - Duration::from_hours(9);
    assert_eq!(look(&m.roots, &order(ID), back), Err(PurgeKept::Busy), "a clock put back");
}

#[test]
fn an_open_session_is_as_quiet_as_its_last_line_says() {
    let ago = |hours: u64| {
        let at =
            chrono::DateTime::<chrono::Utc>::from(SystemTime::now() - Duration::from_hours(hours));
        format!("{{\"type\":\"user\",\"timestamp\":\"{}\"}}\n", at.to_rfc3339())
    };
    let undated = "{\"type\":\"last-prompt\"}\n{\"type\":\"mode\"}\n";
    let looks = |body: &str, age: Duration| {
        let m = machine();
        let transcript = format!("projects/-w/{ID}.jsonl");
        m.write(&transcript, body);
        for dir in [format!("projects/-w/{ID}"), format!("up/{ID}")] {
            std::fs::remove_dir_all(m.path(&dir)).unwrap();
        }
        let file = std::fs::File::options().write(true).open(m.path(&transcript)).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
        let order = PurgeOrder { seen_bytes: body.len() as u64, ..order(ID) };
        look(&m.roots, &order, SystemTime::now())
    };
    let now = Duration::ZERO;
    assert_eq!(looks(&ago(25), now), Ok(Look::There), "touched, nothing written");
    assert_eq!(looks(&format!("{}{undated}", ago(25)), now), Ok(Look::There));
    let long = QUIET * 2;
    assert_eq!(looks(&ago(23), long), Err(PurgeKept::Busy), "its line is younger than the file");
    for unclear in [
        format!("{}{}", ago(25), TURN),
        format!("{}{undated}{{\"type\":\"something-new\"}}\n", ago(25)),
        format!("{}{{\"type\":\"us", ago(25)),
        format!("{}no json\n", ago(25)),
        "{\"type\":\"user\",\"timestamp\":\"yesterday\"}\n".to_owned(),
        undated.to_owned(),
        String::new(),
    ] {
        assert_eq!(looks(&unclear, now), Err(PurgeKept::Busy), "{unclear}");
        assert!(looks(&unclear, long) != Err(PurgeKept::Busy), "then the file's time counts");
    }
}

#[test]
fn a_conversation_the_server_has_not_read_keeps_the_session() {
    let transcript = format!("projects/-w/{ID}.jsonl");
    for more in [
        "{\"type\":\"user\",\"message\":{\"content\":\"typed in the terminal\"}}\n",
        "{\"type\":\"assistant\"}\n",
        "{\"type\":\"attachment\"}\n",
        "{\"type\":\"queue-operation\"}\n",
        "{\"type\":\"something-new\"}\n",
        "{\"no\":\"type\"}\n",
        "{\"type\":\"us",
    ] {
        let m = machine();
        m.write(&transcript, &format!("{TURN}{more}"));
        m.keeps(&order(ID), PurgeKept::Unread);
    }
    let m = machine();
    m.keeps(&PurgeOrder { seen_bytes: 0, ..order(ID) }, PurgeKept::Unread);
    let more_than_there_is = PurgeOrder { seen_bytes: 9999, ..order(ID) };
    m.keeps(&more_than_there_is, PurgeKept::Unread);

    let m = machine();
    m.write(
        &transcript,
        &format!("{TURN}{{\"type\":\"last-prompt\"}}\n{{\"type\":\"cost-state\"}}\n"),
    );
    assert!(matches!(m.purge(&order(ID)), PurgeOutcome::Done { .. }), "what the CLI adds itself");
}

#[test]
fn a_transcript_that_is_not_where_it_should_be_keeps_the_session() {
    let m = machine();
    let elsewhere = PurgeOrder { working_dir: "/elsewhere".to_owned(), ..order(ID) };
    m.keeps(&elsewhere, PurgeKept::NotFound);
    std::fs::remove_dir_all(m.path(&format!("up/{ID}"))).unwrap();
    m.keeps(&elsewhere, PurgeKept::NotFound);
    std::fs::remove_file(m.path(&format!("projects/-w/{ID}.jsonl"))).unwrap();
    m.keeps(&order(ID), PurgeKept::NotFound);
}

#[test]
fn a_job_of_another_conversation_is_left_alone() {
    let m = machine();
    let jobs = m.path("jobs");
    assert_eq!(own_job(&jobs, "0b7e1c5e", ID), Ok(()), "no job left");
    let job = |state: serde_json::Value| {
        m.write("jobs/0b7e1c5e/state.json", &state.to_string());
        own_job(&jobs, "0b7e1c5e", ID)
    };
    assert_eq!(job(serde_json::json!({ "sessionId": ID, "resumeSessionId": ID })), Ok(()));
    let other = NEXT[1];
    assert_eq!(job(serde_json::json!({ "sessionId": other })), Err(PurgeKept::ForeignJob));
    let moved = serde_json::json!({ "sessionId": ID, "resumeSessionId": other });
    assert_eq!(job(moved), Err(PurgeKept::OtherId));
    assert_eq!(job(serde_json::json!({})), Err(PurgeKept::ForeignJob), "it does not say whose");
    m.write("jobs/0b7e1c5e/state.json", "{ half");
    assert_eq!(own_job(&jobs, "0b7e1c5e", ID), Err(PurgeKept::ForeignJob), "unreadable");
}

#[test]
fn nothing_else_the_cli_kept_of_it_stays_and_nothing_of_another_goes() {
    let m = machine();
    for id in [ID, NEXT[0], NEXT[1]] {
        for name in BY_ID {
            m.write(&format!("claude/{name}/{id}/x"), "zebra");
        }
        m.write(&format!("out/-w/{id}/tasks/a.output"), "zebra");
    }
    let target = m.path(&format!("projects/-w/{}/subagents/agent-1.jsonl", NEXT[1]));
    symlink(&target, m.path(&format!("out/-w/{ID}/tasks/b.output"))).unwrap();
    assert!(matches!(m.purge(&order(ID)), PurgeOutcome::Done { files: 9, .. }));
    let left: Vec<String> = m.files().keys().map(|p| p.display().to_string()).collect();
    assert!(!left.iter().any(|p| p.contains(&format!("/{ID}/"))), "{left:?}");
    for id in NEXT {
        assert_eq!(left.iter().filter(|p| p.contains(&format!("/{id}/"))).count(), 7, "{id}");
    }
    assert!(target.is_file(), "the link goes, not what it names");
}

#[test]
fn the_history_loses_its_words_and_nothing_else() {
    let m = machine();
    let entry = |id: &str, said: &str| {
        let pasted = serde_json::json!({ "1": { "content": said } });
        serde_json::json!({ "display": said, "pastedContents": pasted, "timestamp": 7,
            "project": "/w", "sessionId": id })
        .to_string()
    };
    let quotes_it = entry(NEXT[1], &format!("look at {ID}"));
    let lines = [
        entry(ID, "zebra \u{e9}\n one"),
        "not json zebra".to_owned(),
        entry(NEXT[0], "stays"),
        quotes_it,
        entry(ID, "zebra two"),
    ];
    // Another session is writing its line right now.
    let body = format!("{}\n{}", lines.join("\n"), "{\"display\":\"hal");
    m.write("claude/history.jsonl", &body);
    assert!(matches!(m.purge(&order(ID)), PurgeOutcome::Done { files: 4, .. }));

    let after = std::fs::read_to_string(m.path("claude/history.jsonl")).unwrap();
    assert_eq!(after.len(), body.len());
    let (was, is): (Vec<_>, Vec<_>) = (body.split('\n').collect(), after.split('\n').collect());
    assert_eq!(
        was.iter().map(|l| l.len()).collect::<Vec<_>>(),
        is.iter().map(|l| l.len()).collect::<Vec<_>>()
    );
    for i in [1, 2, 3, 5] {
        assert_eq!(is[i], was[i]);
    }
    for i in [0, 4] {
        let entry: serde_json::Value = serde_json::from_str(is[i]).unwrap();
        assert_eq!(entry["display"], "");
        assert_eq!(entry["pastedContents"], serde_json::json!({}));
        assert_eq!((&entry["timestamp"], &entry["sessionId"]), (&7.into(), &ID.into()));
    }
    let meta = |m: &Machine| std::fs::metadata(m.path("claude/history.jsonl")).unwrap();
    let before = meta(&m).modified().unwrap();
    assert_eq!(blank_history(&m.path("claude/history.jsonl"), ID).unwrap(), 0, "done once");
    assert_eq!(meta(&m).modified().unwrap(), before);
}

#[test]
fn a_deletion_whose_time_ran_out_while_it_waited_is_not_begun() {
    let m = machine();
    let (mut order, at) = (order(ID), later());
    order.expires_at = at.into();
    assert_eq!(look_again(&m.roots, &order, at), Ok(Look::There));
    let after = at + Duration::from_secs(1);
    assert_eq!(look_again(&m.roots, &order, after), Err(PurgeKept::Late));
}

#[test]
fn a_history_that_changed_since_it_was_read_is_left_as_it_is() {
    let m = machine();
    let (first, second) = ("{\"a\":\"one\"}", "{\"b\":\"two\"}");
    let path = m.path("claude/history.jsonl");
    let blank = [b' '; 11];
    // The CLI cut the file: the line moved up, or is not there any more.
    for now in [format!("{second}\n"), format!("{second}\n{first}\n{second}\n"), String::new()] {
        m.write("claude/history.jsonl", &now);
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        for at in [0, 24] {
            assert!(overwrite(&file, at, first.as_bytes(), &blank).is_err(), "{now:?} at {at}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), now);
    }
    m.write("claude/history.jsonl", &format!("{first}\n{second}\n"));
    let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
    overwrite(&file, 0, first.as_bytes(), &blank).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("           \n{second}\n"));
}
