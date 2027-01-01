//! A session is deleted for good in one place, the database function
//! `purge_session`, which refuses for any but a client key's. Server code only
//! throws away drafts and queued starts, which never ran.

mod source;

use source::{crates_dir, is_test_path, production_lines, rust_sources};

const NEVER_RAN: &str =
    r"^ where id = \$1 and status (= '(draft|queued)'|in \('draft', 'queued'\))$";

#[test]
fn no_server_code_deletes_a_session_that_ran() {
    let mut files = Vec::new();
    rust_sources(&crates_dir(), &mut files);
    let deletes =
        regex::Regex::new(r#"(?i)delete\s+from\s+(?:only\s+)?(?:public\.)?sessions\b([^"]*)"#)
            .unwrap();
    let never_ran = regex::Regex::new(&format!("(?i){NEVER_RAN}")).unwrap();
    let (mut found, mut drafts) = (Vec::new(), 0);
    for path in files.iter().filter(|p| !is_test_path(p)) {
        let source = production_lines(&std::fs::read_to_string(path).unwrap()).join(" ");
        for delete in deletes.captures_iter(&source) {
            if never_ran.is_match(&delete[1]) {
                drafts += 1;
            } else {
                found.push(format!("{}: {}", path.display(), &delete[0]));
            }
        }
    }
    assert!(drafts > 3, "only {drafts} found: the scan is blind");
    assert_eq!(found, Vec::<String>::new());
}
