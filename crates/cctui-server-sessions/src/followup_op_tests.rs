use super::{Collected, Found, UNCARRIED, fit_attachments, followup_name};
use crate::uploads::UploadCaps;

#[test]
fn a_followup_name_bumps_the_counter_of_a_user_set_name() {
    assert_eq!(followup_name(Some("triage"), true).as_deref(), Some("triage 2"));
    assert_eq!(followup_name(Some("triage 2"), true).as_deref(), Some("triage 3"));
    assert_eq!(followup_name(Some("triage 999"), true).as_deref(), Some("triage 1000"));
    assert_eq!(followup_name(Some("triage 1000"), true).as_deref(), Some("triage 1000 2"));
    assert_eq!(followup_name(Some("v 02"), true).as_deref(), Some("v 02 2"));
    assert_eq!(followup_name(Some("triage"), false), None);
    assert_eq!(followup_name(Some("  "), true), None);
    assert_eq!(followup_name(None, true), None);
}

fn found(name: &str, size: usize) -> Found {
    Found { name: name.to_owned(), bytes: vec![b'x'; size], content_type: None, stored: None }
}

fn collected(found: Vec<Found>) -> Collected {
    Collected { text: "[a.png] look".to_owned(), found, ..Collected::default() }
}

fn names(carry: &super::Carry) -> Vec<&str> {
    carry.files.iter().map(|f| f.name.as_str()).collect()
}

#[test]
fn carried_files_fit_the_count_cap_beside_the_brief_in_order() {
    let caps = UploadCaps { max_files: 3, max_file_bytes: 100, max_total_bytes: 1000 };
    let all = || vec![found("a.png", 1), found("b.png", 1), found("c.png", 1)];

    let carry = fit_attachments(collected(all()), caps, Some(10));

    assert_eq!(names(&carry), ["a.png", "b.png"], "the brief takes a slot");
    assert_eq!(carry.raw.len(), 2);
    assert_eq!(carry.instruction, format!("[a.png] look\n\n{UNCARRIED}\n- c.png"));
    let carry = fit_attachments(collected(all()), caps, None);
    assert_eq!(names(&carry), ["a.png", "b.png", "c.png"]);
    assert_eq!(carry.instruction, "[a.png] look");
}

#[test]
fn carried_files_fit_the_byte_caps_and_later_small_ones_still_go() {
    let caps = UploadCaps { max_files: 10, max_file_bytes: 50, max_total_bytes: 100 };
    let files =
        vec![found("big.bin", 60), found("a.txt", 40), found("b.txt", 40), found("c.txt", 5)];

    let carry = fit_attachments(collected(files), caps, Some(30));

    assert_eq!(names(&carry), ["a.txt", "c.txt"]);
    assert_eq!(
        carry.instruction,
        format!("[a.png] look\n\n{UNCARRIED}\n- big.bin\n- b.txt"),
        "over the per-file cap, then over the total left after the brief"
    );
}

#[test]
fn missing_files_and_over_cap_ones_share_the_uncarried_list() {
    let caps = UploadCaps { max_files: 1, max_file_bytes: 50, max_total_bytes: 100 };
    let mut gathered = collected(vec![found("a.txt", 1)]);
    gathered.lost.push("gone.txt".to_owned());
    gathered.kept.push("/srv/notes.md".to_owned());

    let carry = fit_attachments(gathered, caps, Some(1));

    assert!(carry.files.is_empty());
    assert_eq!(
        carry.instruction,
        format!(
            "[a.png] look\n\nAttached file:\n- /srv/notes.md\n\n{UNCARRIED}\n- gone.txt\n- a.txt"
        )
    );
}
