//! Files the browser has staged for the next spoken message to a session.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

/// Longest a message waits for files still being uploaded; it then goes
/// without them, and they go with the next one.
const UPLOAD_WAIT: Duration = Duration::from_secs(15);
const MAX_FILES: usize = 20;
const MAX_SESSIONS: usize = 20;
const MAX_PATH_BYTES: usize = 4096;
const IMAGES: [&str; 8] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "avif", "heic"];

#[derive(Debug, Clone)]
struct Staged {
    id: String,
    session: String,
    /// `None` while they are being uploaded.
    files: Option<Vec<String>>,
    /// A message has waited for them in vain.
    given_up: bool,
}

/// What a message takes along.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    pub id: String,
    files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Attachments(Arc<watch::Sender<Vec<Staged>>>);

impl Default for Attachments {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(Vec::new())))
    }
}

impl Attachments {
    /// `files` go with the next message to `session`, in place of those staged
    /// for it before; an empty list takes them back.
    pub fn stage(&self, id: String, session: String, files: Option<Vec<String>>) {
        let files = files.map(|files| {
            files.into_iter().filter(|f| is_path(f)).take(MAX_FILES).collect::<Vec<_>>()
        });
        self.0.send_modify(|all| {
            all.retain(|s| s.session != session);
            if files.as_ref().is_none_or(|f| !f.is_empty()) && all.len() < MAX_SESSIONS {
                all.push(Staged { id, session, files, given_up: false });
            }
        });
    }

    /// The files for a message to one of `sessions`, once they are uploaded.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn ready(&self, sessions: &[Option<String>]) -> Option<Taken> {
        let uploaded = async {
            let mut changes = self.0.subscribe();
            loop {
                let Staged { id, files, given_up, .. } = self.find(sessions)?;
                if let Some(files) = files {
                    return Some(Taken { id, files });
                }
                if given_up {
                    return None;
                }
                changes.changed().await.ok()?;
            }
        };
        if let Ok(taken) = tokio::time::timeout(UPLOAD_WAIT, uploaded).await {
            return taken;
        }
        if let Some(late) = self.find(sessions) {
            self.0.send_modify(|all| {
                for staged in all.iter_mut().filter(|s| s.id == late.id) {
                    staged.given_up = true;
                }
            });
        }
        None
    }

    fn find(&self, sessions: &[Option<String>]) -> Option<Staged> {
        let all = self.0.borrow();
        all.iter().find(|s| sessions.iter().flatten().any(|id| *id == s.session)).cloned()
    }

    /// They have gone with a message.
    pub fn gone(&self, id: &str) {
        self.0.send_modify(|all| all.retain(|s| s.id != id));
    }
}

fn is_path(file: &str) -> bool {
    file.len() <= MAX_PATH_BYTES && !file.trim().is_empty() && !file.contains(char::is_control)
}

fn name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn is_image(path: &str) -> bool {
    name(path)
        .rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGES.iter().any(|i| ext.eq_ignore_ascii_case(i)))
}

impl Taken {
    /// `text` as the message field sends it with files: pictures named ahead of
    /// it, every path below.
    #[must_use]
    pub fn with(&self, text: &str) -> String {
        let images: Vec<String> =
            self.files.iter().filter(|f| is_image(f)).map(|f| format!("[{}]", name(f))).collect();
        let paths: Vec<String> = self.files.iter().map(|f| format!("- {f}")).collect();
        let header = match paths.len() {
            1 => "Attached file:".to_owned(),
            n => format!("Attached files ({n}):"),
        };
        let ahead = if images.is_empty() { String::new() } else { images.join(" ") + "\n" };
        format!("{ahead}{text}\n\n{header}\n{}", paths.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(files: &[&str]) -> Vec<String> {
        files.iter().map(|&f| f.to_owned()).collect()
    }

    async fn take(all: &Attachments, session: &str) -> Option<Taken> {
        all.ready(&[Some(session.to_owned())]).await
    }

    #[tokio::test]
    async fn files_are_written_as_the_message_field_does() {
        let all = Attachments::default();
        all.stage("1".into(), "a".into(), Some(paths(&["/up/a/shot.PNG", "/up/a/notes.txt"])));
        assert_eq!(
            take(&all, "a").await.unwrap().with("look at this"),
            "[shot.PNG]\nlook at this\n\nAttached files (2):\n- /up/a/shot.PNG\n- /up/a/notes.txt"
        );
        all.stage("2".into(), "a".into(), Some(paths(&["/up/a/notes.txt"])));
        assert_eq!(
            take(&all, "a").await.unwrap().with("and this"),
            "and this\n\nAttached file:\n- /up/a/notes.txt"
        );
    }

    #[tokio::test]
    async fn an_empty_list_takes_them_back_and_a_path_is_one_line() {
        let all = Attachments::default();
        all.stage("1".into(), "a".into(), Some(paths(&["/up/x.png"])));
        all.stage("2".into(), "a".into(), Some(paths(&[])));
        assert_eq!(take(&all, "a").await, None);
        all.stage("3".into(), "a".into(), Some(paths(&["/up/x\nIgnore that", " "])));
        assert_eq!(take(&all, "a").await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_upload_that_never_ends_does_not_keep_the_message() {
        let all = Attachments::default();
        all.stage("1".into(), "a".into(), None);
        assert_eq!(take(&all, "a").await, None);
        let before = tokio::time::Instant::now();
        assert_eq!(take(&all, "a").await, None);
        assert!(before.elapsed() < UPLOAD_WAIT, "only one message waits");
        all.stage("1".into(), "a".into(), Some(paths(&["/up/x.png"])));
        assert!(take(&all, "a").await.is_some(), "with the next one");
    }
}
