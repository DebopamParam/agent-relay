//! Parsed state files, kept for as long as the file on disk is still the one that was parsed.
//!
//! The window and the tray look at the app home every second or so, and almost always nothing
//! has changed. [`Cache::get`] then costs one `stat`. Any change to the file shows at the very
//! next look, whoever made it: see [`Stamp`]. Only what is shown, and which mode the app home
//! is in, is read this way; whatever checks a permission, spends quota or changes a file reads
//! it afresh.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// A file that changed this recently is read again at every look: a second change within the
/// same tick of the filesystem's clock (2 s on FAT) would leave the same stamp.
const SETTLE: Duration = Duration::from_secs(2);
/// Files kept per cache. An app home has a few profiles; more than this is a test run.
const MOST: usize = 64;

/// Which version of a file this is. Every write by this app renames a new file into place, so
/// on Unix the inode changes; the time of the last status change also gives away an edit in
/// place that kept the length and put the old modification time back.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    created: Option<SystemTime>,
}

impl Stamp {
    fn of(m: &std::fs::Metadata) -> Stamp {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Stamp {
            len: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            unix: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
            #[cfg(not(unix))]
            created: m.created().ok(),
        }
    }

    /// Whether every later change is certain to give another stamp than this one, seen `at`.
    fn settled(&self, at: SystemTime) -> bool {
        let old = |t: SystemTime| at.duration_since(t).is_ok_and(|age| age >= SETTLE);
        #[cfg(unix)]
        let changed = u64::try_from(self.unix.2)
            .ok()
            .and_then(|s| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(s + 1)));
        #[cfg(not(unix))]
        let changed = self.modified;
        self.modified.is_some_and(old) && changed.is_some_and(old)
    }
}

/// What was made of each file, by path; None for one that holds nothing usable.
type Parsed<T> = BTreeMap<PathBuf, (Stamp, Option<Arc<T>>)>;

/// One kind of parsed file.
pub(crate) struct Cache<T>(Mutex<Parsed<T>>);

impl<T> Cache<T> {
    pub const fn new() -> Self {
        Cache(Mutex::new(BTreeMap::new()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Parsed<T>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What `parse` makes of the file as it is now. None: it is not there, cannot be read, or
    /// `parse` refused it.
    pub fn get(&self, path: &Path, parse: impl FnOnce(&[u8]) -> Option<T>) -> Option<Arc<T>> {
        let Ok(now) = std::fs::metadata(path) else {
            self.lock().remove(path);
            return None;
        };
        if let Some((stamp, value)) = self.lock().get(path) {
            if *stamp == Stamp::of(&now) {
                return value.clone();
            }
        }
        // The stamp is taken before the content, from the same open file: a change while it is
        // read leaves the older stamp, which the next look does not find again.
        let at = SystemTime::now();
        let read = std::fs::File::open(path).and_then(|mut f| {
            let stamp = Stamp::of(&f.metadata()?);
            let mut raw = Vec::with_capacity(stamp.len as usize + 1);
            f.read_to_end(&mut raw)?;
            Ok((stamp, raw))
        });
        let Ok((stamp, raw)) = read else {
            self.lock().remove(path);
            return None;
        };
        let value = parse(&raw).map(Arc::new);
        let mut kept = self.lock();
        if stamp.settled(at) {
            if kept.len() >= MOST && !kept.contains_key(path) {
                kept.clear();
            }
            kept.insert(path.to_path_buf(), (stamp, value.clone()));
        } else {
            kept.remove(path);
        }
        value
    }
}

/// Makes a file look as if it was last changed well before now, as far as a test can: waits
/// until its change time is old enough for a cache to keep it.
#[cfg(test)]
pub(crate) fn settle() {
    std::thread::sleep(SETTLE + Duration::from_millis(1100));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn parses_once_and_sees_every_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let cache = Cache::<String>::new();
        let parsed = Cell::new(0);
        let look = || {
            cache
                .get(&path, |raw| {
                    parsed.set(parsed.get() + 1);
                    let text = String::from_utf8(raw.to_vec()).ok()?;
                    (text != "damaged").then_some(text)
                })
                .map(|s| s.to_string())
        };
        assert_eq!(look(), None);
        assert_eq!(parsed.get(), 0, "there is nothing to read");

        // Just written: never trusted, so two quick edits of one size both show.
        for text in ["one", "two", "six"] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(look().as_deref(), Some(text));
        }
        settle();
        assert_eq!(look().as_deref(), Some("six"));
        let before = parsed.get();
        for _ in 0..50 {
            assert_eq!(look().as_deref(), Some("six"));
        }
        assert_eq!(parsed.get(), before, "nothing changed, nothing is read");

        // An edit in place, of the same size, with the old modification time put back.
        let old = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, "ten").unwrap();
        if cfg!(unix) {
            let f = std::fs::File::options().write(true).open(&path).unwrap();
            f.set_modified(old).unwrap();
        }
        assert_eq!(look().as_deref(), Some("ten"));

        // A file that cannot be used is remembered too, and its repair shows at once.
        std::fs::write(&path, "damaged").unwrap();
        settle();
        assert_eq!(look(), None);
        let before = parsed.get();
        assert_eq!(look(), None);
        assert_eq!(parsed.get(), before);
        crate::config::private_write(&path, b"mended!").unwrap();
        assert_eq!(look().as_deref(), Some("mended!"));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(look(), None);
    }

    #[test]
    fn a_time_in_the_future_is_never_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "x").unwrap();
        let stamp = Stamp::of(&std::fs::metadata(&path).unwrap());
        let now = SystemTime::now();
        assert!(!stamp.settled(now));
        assert!(!stamp.settled(now - Duration::from_secs(3600)));
        assert!(stamp.settled(now + Duration::from_secs(5)));
    }
}
