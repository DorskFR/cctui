//! Which transcripts grew, so that an answer is read when it is written and not at the next poll.
//!
//! Only a hint: what it misses, the poll reads. Linux only; elsewhere nothing is covered.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
use rustix::fs::inotify;

#[derive(Default)]
pub(super) struct FileWatch {
    #[cfg(target_os = "linux")]
    queue: Option<tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>>,
    watched: HashMap<String, (PathBuf, i32)>,
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn register(
    queue: std::os::fd::OwnedFd,
) -> std::io::Result<tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>> {
    // SAFETY: the `AsyncFd` owns the queue, and nothing here takes it out or closes it.
    Ok(unsafe { tokio::io::unix::AsyncFd::register(queue) }?)
}

impl FileWatch {
    /// Needs a runtime. Without a queue, as past the limit of a user's, nothing is covered.
    pub(super) fn open() -> Self {
        #[cfg(target_os = "linux")]
        {
            let flags = inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC;
            let queue = inotify::init(flags)
                .map_err(std::io::Error::from)
                .and_then(register)
                .inspect_err(|err| tracing::warn!(%err, "transcripts are polled, not watched"))
                .ok();
            Self { queue, watched: HashMap::new() }
        }
        #[cfg(not(target_os = "linux"))]
        Self::default()
    }

    /// Whether a line written for `short` is told by [`Self::grown`].
    pub(super) fn covers(&self, short: &str) -> bool {
        self.watched.contains_key(short)
    }

    /// Watch exactly these files. One that is not there yet is tried again next time.
    #[cfg(target_os = "linux")]
    pub(super) fn follow<'a>(&mut self, files: impl Iterator<Item = (&'a String, &'a Path)>) {
        let Some(queue) = &self.queue else { return };
        let mut before = std::mem::take(&mut self.watched);
        for (short, path) in files {
            if let Some((short, seen)) = before.remove_entry(short) {
                if seen.0 == path {
                    self.watched.insert(short, seen);
                    continue;
                }
                before.insert(short, seen);
            }
            if let Ok(id) = inotify::add_watch(queue, path, inotify::WatchFlags::MODIFY) {
                self.watched.insert(short.clone(), (path.to_owned(), id));
            }
        }
        for (_, id) in before.into_values() {
            // One file has one id, however many sessions it was asked for.
            if !self.watched.values().any(|(_, kept)| *kept == id) {
                let _ = inotify::remove_watch(queue, id);
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[allow(clippy::unused_self)]
    pub(super) fn follow<'a>(&mut self, _: impl Iterator<Item = (&'a String, &'a Path)>) {}

    /// The sessions whose file was written to; never ready without a queue.
    #[cfg(target_os = "linux")]
    pub(super) async fn grown(&mut self) -> HashSet<String> {
        let Some(queue) = &self.queue else { return std::future::pending().await };
        loop {
            let Ok(mut ready) = queue.readable().await else {
                return std::future::pending().await;
            };
            let mut buffer = [std::mem::MaybeUninit::uninit(); 4096];
            let mut events = inotify::Reader::new(queue.get_ref(), &mut buffer);
            let (mut wrote, mut gone, mut all) = (HashSet::new(), HashSet::new(), false);
            while let Ok(event) = events.next() {
                let what = event.events();
                all |= what.contains(inotify::ReadFlags::QUEUE_OVERFLOW);
                if what.contains(inotify::ReadFlags::IGNORED) {
                    gone.insert(event.wd());
                } else {
                    wrote.insert(event.wd());
                }
            }
            ready.clear_ready();
            let grown: HashSet<String> = self
                .watched
                .iter()
                .filter(|(_, (_, id))| all || wrote.contains(id))
                .map(|(short, _)| short.clone())
                .collect();
            // The file was removed: the next `follow` looks for a new one.
            self.watched.retain(|_, (_, id)| !gone.contains(id));
            if !grown.is_empty() {
                return grown;
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[allow(clippy::unused_self)]
    pub(super) async fn grown(&mut self) -> HashSet<String> {
        std::future::pending().await
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::io::Write as _;
    use std::time::Duration;

    use super::*;

    fn append(path: &Path) {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        file.write_all(b"{}\n").unwrap();
    }

    async fn grown(watch: &mut FileWatch) -> Vec<String> {
        let told = tokio::time::timeout(Duration::from_millis(200), watch.grown()).await;
        let mut told: Vec<String> = told.unwrap_or_default().into_iter().collect();
        told.sort();
        told
    }

    #[tokio::test]
    async fn only_a_followed_file_that_grew_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let [one, two, late] = ["one", "two", "late"].map(|name| dir.path().join(name));
        let names = ["one", "two", "late"].map(str::to_owned);
        append(&one);
        append(&two);
        let mut watch = FileWatch::open();
        let all = || names.iter().zip([one.as_path(), &two, &late]);
        watch.follow(all());
        assert_eq!(["one", "two", "late"].map(|n| watch.covers(n)), [true, true, false]);
        assert!(grown(&mut watch).await.is_empty(), "nothing was written since");

        append(&two);
        append(&two);
        assert_eq!(grown(&mut watch).await, ["two"]);
        append(&late);
        watch.follow(all());
        append(&late);
        append(&one);
        assert_eq!(grown(&mut watch).await, ["late", "one"]);

        watch.follow(all().take(1));
        append(&two);
        assert!(grown(&mut watch).await.is_empty(), "no longer followed");
        assert!(!watch.covers("two"));

        std::fs::remove_file(&one).unwrap();
        let _ = grown(&mut watch).await;
        assert!(!watch.covers("one"), "a removed file is polled again");
        append(&one);
        watch.follow(all().take(1));
        append(&one);
        assert_eq!(grown(&mut watch).await, ["one"]);
    }

    #[tokio::test]
    async fn a_session_that_moves_to_another_file_is_followed_there() {
        let dir = tempfile::tempdir().unwrap();
        let [old, new] = ["old", "new"].map(|name| dir.path().join(name));
        append(&old);
        append(&new);
        let short = "s".to_owned();
        let mut watch = FileWatch::open();
        watch.follow(std::iter::once((&short, old.as_path())));
        watch.follow(std::iter::once((&short, new.as_path())));
        append(&old);
        assert!(grown(&mut watch).await.is_empty());
        append(&new);
        assert_eq!(grown(&mut watch).await, ["s"]);
    }
}
