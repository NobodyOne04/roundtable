//! The writer lock lives in the checkout (ADR 0012): `<git dir>/roundtable/` holds
//! `writer.lock` (an exclusive lock held for one writable turn) and `writer.json` (the crash
//! marker). Both are shared by every roundtable on the checkout, whatever its data folder,
//! and move with the checkout when it is renamed. Outside git (ADR 0044) the same two files
//! live in `<data_root>/locks/<path hash>/`: shared only within one data folder.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Where roundtable runs, as far as editing is concerned.
#[derive(Debug)]
pub enum Checkout {
    /// A git checkout: its root (for thread metadata) and its lock.
    Git { root: PathBuf, lock: CheckoutLock },
    /// Not a git repository (ADR 0044): the launch folder (canonical) is the checkout, its
    /// lock in the data folder.
    Folder { root: PathBuf, lock: CheckoutLock },
}

/// Finds the checkout around `cwd`. `Err` means it can't be named reliably, and edits must
/// stay locked: no git, a broken worktree, a root that doesn't contain `cwd`, or a
/// `GIT_DIR`/`GIT_WORK_TREE` override that could give one checkout two lock folders.
/// `data_root` holds a plain folder's lock; pass it canonical, so one folder gets one lock.
pub fn resolve(cwd: &Path, data_root: &Path) -> Result<Checkout, String> {
    for var in ["GIT_DIR", "GIT_WORK_TREE"] {
        if std::env::var_os(var).is_some() {
            return Err(format!("{var} is set; unset it to let the writer edit"));
        }
    }
    let root = match git_path(cwd, "--show-toplevel")? {
        Some(root) => root,
        None => {
            let root = cwd
                .canonicalize()
                .map_err(|e| format!("naming {}: {e}", cwd.display()))?;
            no_git_above(&root, |p| fs::symlink_metadata(p).map(drop))?;
            let lock = folder_lock(&root, data_root);
            return Ok(Checkout::Folder { root, lock });
        }
    };
    let git_dir = git_path(cwd, "--absolute-git-dir")?
        .ok_or_else(|| "git found a worktree but no git dir".to_string())?;
    match (root.canonicalize(), cwd.canonicalize()) {
        (Ok(r), Ok(c)) if c.starts_with(&r) => Ok(Checkout::Git {
            root,
            lock: CheckoutLock {
                dir: git_dir.join("roundtable"),
                in_data: false,
            },
        }),
        _ => Err(format!(
            "git names {} as the checkout, which doesn't contain {}",
            root.display(),
            cwd.display()
        )),
    }
}

/// Git says "no repository", but a `.git` here or above (even a dangling link) is a damaged or
/// hidden one (`GIT_CEILING_DIRECTORIES`): a writer in it would miss that checkout's lock
/// (ADR 0044). One that can't be checked may be there, so it locks edits too.
fn no_git_above(root: &Path, stat: impl Fn(&Path) -> io::Result<()>) -> Result<(), String> {
    for folder in root.ancestors() {
        match stat(&folder.join(".git")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Ok(()) => {
                return Err(format!(
                    "{} has a .git that git can't read",
                    folder.display()
                ));
            }
            Err(e) => return Err(format!("looking for a .git in {}: {e}", folder.display())),
        }
    }
    Ok(())
}

/// The lock of a plain folder (ADR 0044); `root` canonical.
pub fn folder_lock(root: &Path, data_root: &Path) -> CheckoutLock {
    use std::os::unix::ffi::OsStrExt;
    CheckoutLock {
        dir: data_root
            .join("locks")
            .join(fingerprint(root.as_os_str().as_bytes())),
        in_data: true,
    }
}

/// One path from `git rev-parse <flag>`, asked for alone so a path holding a newline can't
/// be split; only git's final line terminator is stripped. `None`: not a git repository.
fn git_path(cwd: &Path, flag: &str) -> Result<Option<PathBuf>, String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", flag])
        .current_dir(cwd)
        // English messages, so "not a git repository" is recognised whatever the locale.
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Exactly git's "no repository here or above" (also when it stops at a mount
        // point); a broken worktree says "not a git repository: <gitdir>" and must not count.
        if stderr.contains("not a git repository (or any of the parent directories)")
            || stderr.contains("not a git repository (or any parent up to mount point")
        {
            return Ok(None);
        }
        return Err(stderr.trim().to_string());
    }
    let mut bytes = output.stdout;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    use std::os::unix::ffi::OsStringExt;
    Ok(Some(PathBuf::from(std::ffi::OsString::from_vec(bytes))))
}

/// What a crash marker records, to show the user who left it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub pid: u32,
    pub started_ms: u64,
    pub thread: String,
    pub data_root: PathBuf,
}

/// The state of the crash marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkerState {
    Absent,
    /// `text` is for showing; `key` fingerprints the raw bytes, so `/quiet` removes exactly
    /// the marker the user saw, even if two markers would display alike.
    Present {
        text: String,
        key: String,
    },
    /// The file exists but can't be read: it can't be identified, so `/quiet` can't confirm it.
    Unreadable(String),
}

/// Why a writable turn may not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Another roundtable holds the lock: it is editing this checkout right now.
    Busy,
    /// An earlier writer never finished; edits stay locked until `/quiet`.
    Unfinished(MarkerState),
    Failed(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Busy => write!(f, "another roundtable is editing this checkout"),
            Refusal::Unfinished(_) => write!(f, "an earlier writer never finished; see /quiet"),
            Refusal::Failed(why) => write!(f, "the writer lock failed: {why}"),
        }
    }
}

/// The outcome of `/quiet`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cleared {
    /// Removed; the marker it removed, parsed when readable.
    Removed(Option<Marker>),
    /// The marker is not the one the user confirmed: confirm this one instead.
    Changed(MarkerState),
    /// A writer holds the lock right now: nothing to clear.
    Busy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutLock {
    dir: PathBuf,
    /// A plain folder's lock (ADR 0044): creating it may create `locks/` too.
    in_data: bool,
}

impl CheckoutLock {
    #[cfg(test)]
    pub fn at(dir: PathBuf) -> Self {
        Self {
            dir,
            in_data: false,
        }
    }

    fn marker_path(&self) -> PathBuf {
        self.dir.join("writer.json")
    }

    /// Creates the folder (owner-only) and makes its entry durable. The parent (and for a
    /// plain folder's lock, the data folder holding `locks/` and the folder holding that,
    /// both perhaps new on a first run) is synced every time: an existing folder proves
    /// nothing if its creator died before syncing.
    fn ensure_dir(&self) -> io::Result<()> {
        crate::transcript::private_dir(&self.dir)?;
        let depth = if self.in_data { 3 } else { 1 };
        for dir in self.dir.ancestors().skip(1).take(depth) {
            sync_dir(dir)?;
        }
        Ok(())
    }

    fn try_lock(&self) -> io::Result<Option<Held>> {
        self.ensure_dir()?;
        let file = OpenOptions::new()
            .mode(0o600)
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("writer.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Held(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    pub fn marker(&self) -> MarkerState {
        match fs::read(self.marker_path()) {
            Ok(bytes) => MarkerState::Present {
                text: String::from_utf8_lossy(&bytes).into_owned(),
                key: fingerprint(&bytes),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => MarkerState::Absent,
            Err(e) => MarkerState::Unreadable(e.to_string()),
        }
    }

    /// At startup: a marker while nobody holds the lock means a writer crashed.
    pub fn crashed(&self) -> Option<MarkerState> {
        if self.marker() == MarkerState::Absent {
            return None;
        }
        match self.try_lock() {
            // Someone holds it: a live writer, not a crash; its turn will clear it.
            Ok(None) => None,
            // Read again under the lock: a writer that finished in between left nothing.
            Ok(Some(_released_on_drop)) => match self.marker() {
                MarkerState::Absent => None,
                state => Some(state),
            },
            Err(e) => Some(MarkerState::Unreadable(format!("writer.lock: {e}"))),
        }
    }

    /// Takes the lock and writes a durable marker, in that order (ADR 0012). Call before
    /// the turn's delivery is recorded as sent.
    pub fn begin(&self, marker: &Marker) -> Result<WriterGuard, Refusal> {
        let fail = |e: io::Error| Refusal::Failed(e.to_string());
        let lock = self.try_lock().map_err(fail)?.ok_or(Refusal::Busy)?;
        match self.marker() {
            MarkerState::Absent => {}
            state => return Err(Refusal::Unfinished(state)),
        }
        let bytes =
            serde_json::to_vec_pretty(marker).map_err(|e| Refusal::Failed(e.to_string()))?;
        crate::transcript::write_atomic(&self.marker_path(), &bytes).map_err(fail)?;
        sync_dir(&self.dir).map_err(fail)?;
        Ok(WriterGuard {
            lock: self.clone(),
            _file: lock,
        })
    }

    /// `/quiet`: removes the marker the user saw, only if it is still exactly that one and
    /// no writer holds the lock, and syncs before reporting success.
    /// `confirmed` is the `key` of the marker the user saw.
    pub fn clear(&self, confirmed: &str) -> io::Result<Cleared> {
        let Some(_held) = self.try_lock()? else {
            return Ok(Cleared::Busy);
        };
        let text = match self.marker() {
            MarkerState::Absent => return Ok(Cleared::Removed(None)),
            MarkerState::Present { text, key } if key == confirmed => text,
            other => return Ok(Cleared::Changed(other)),
        };
        match fs::remove_file(self.marker_path()) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        sync_dir(&self.dir)?;
        Ok(Cleared::Removed(serde_json::from_str(&text).ok()))
    }
}

/// Held for one writable turn: the lock and the marker. `finish` clears both; dropping it
/// without `finish` (a crash, a timeout at quit) leaves the marker, which is the point.
#[derive(Debug)]
pub struct WriterGuard {
    lock: CheckoutLock,
    _file: Held,
}

/// The lock file while it is locked. Dropping it unlocks explicitly before closing: `flock`
/// belongs to the open file description, and a process this one is spawning holds a copy of
/// every descriptor until it execs, so a plain close could leave the lock held a moment longer
/// and a writer starting right after would be refused as busy.
#[derive(Debug)]
struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        // Best effort: the close that follows releases it anyway once no copy is left.
        let _ = self.0.unlock();
    }
}

impl WriterGuard {
    /// After the CLI is reaped and its reply recorded: remove the marker durably, then let
    /// the lock go.
    pub fn finish(self) -> io::Result<()> {
        fs::remove_file(self.lock.marker_path())?;
        sync_dir(&self.lock.dir)
    }
}

fn fingerprint(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Lets tests and callers build a marker for this process.
pub fn marker_for(thread: &str, data_root: &Path) -> Marker {
    Marker {
        pid: std::process::id(),
        started_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64),
        thread: thread.into(),
        data_root: data_root.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock() -> (tempfile::TempDir, CheckoutLock) {
        let dir = tempfile::tempdir().unwrap();
        let lock = CheckoutLock::at(dir.path().join("roundtable"));
        (dir, lock)
    }

    #[test]
    fn one_writer_at_a_time_across_instances() {
        let (_d, lock) = lock();
        let guard = lock.begin(&marker_for("T1", Path::new("/data"))).unwrap();
        // A second instance (another handle, maybe another data root) is refused.
        let other = CheckoutLock::at(lock.dir.clone());
        assert_eq!(
            other
                .begin(&marker_for("T2", Path::new("/other")))
                .unwrap_err(),
            Refusal::Busy
        );
        assert_eq!(other.crashed(), None, "a live writer is not a crash");
        guard.finish().unwrap();
        assert_eq!(lock.marker(), MarkerState::Absent);
        other.begin(&marker_for("T2", Path::new("/other"))).unwrap();
    }

    #[test]
    fn the_lock_is_released_even_while_a_copy_of_its_file_is_open() {
        let (_d, lock) = lock();
        let guard = lock.begin(&marker_for("T1", Path::new("/data"))).unwrap();
        // What a process being spawned holds until it execs: another descriptor for the
        // same open file. Closing ours alone would not release an `flock`.
        let copy = guard._file.0.try_clone().unwrap();
        guard.finish().unwrap();
        assert!(
            lock.try_lock().unwrap().is_some(),
            "released though the copy is open"
        );
        drop(copy);
    }

    #[test]
    fn a_dropped_guard_is_a_crash_until_quiet() {
        let (_d, lock) = lock();
        drop(lock.begin(&marker_for("T1", Path::new("/data"))).unwrap());
        let Some(MarkerState::Present { key: shown, .. }) = lock.crashed() else {
            panic!("crash not seen")
        };
        assert!(matches!(
            lock.begin(&marker_for("T2", Path::new("/data"))),
            Err(Refusal::Unfinished(_))
        ));
        assert!(
            matches!(lock.clear("something else").unwrap(), Cleared::Changed(MarkerState::Present { key, .. }) if key == shown),
            "only the marker the user saw is removed"
        );
        assert!(
            matches!(lock.clear(&shown).unwrap(), Cleared::Removed(Some(m)) if m.thread == "T1")
        );
        assert_eq!(lock.crashed(), None);
        lock.begin(&marker_for("T3", Path::new("/data"))).unwrap();
    }

    #[test]
    fn markers_that_display_alike_are_still_different() {
        let (_d, lock) = lock();
        fs::create_dir_all(&lock.dir).unwrap();
        // Two invalid-UTF-8 markers both display as the replacement character.
        fs::write(lock.marker_path(), [0xff]).unwrap();
        let MarkerState::Present { key: first, .. } = lock.marker() else {
            panic!()
        };
        fs::write(lock.marker_path(), [0xfe]).unwrap();
        assert!(matches!(lock.clear(&first).unwrap(), Cleared::Changed(_)));
        assert!(matches!(lock.marker(), MarkerState::Present { .. }));
    }

    #[test]
    fn quiet_does_nothing_while_a_writer_runs() {
        let (_d, lock) = lock();
        let _guard = lock.begin(&marker_for("T1", Path::new("/data"))).unwrap();
        let shown = match lock.marker() {
            MarkerState::Present { key, .. } => key,
            other => panic!("{other:?}"),
        };
        let other = CheckoutLock::at(lock.dir.clone());
        assert_eq!(other.clear(&shown).unwrap(), Cleared::Busy);
        assert!(matches!(lock.marker(), MarkerState::Present { .. }));
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()
            .unwrap();
        assert!(ok.success());
    }

    #[test]
    fn resolves_the_git_checkout_and_its_lock_folder() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo ");
        fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, &["init", "-q"]);
        match resolve(&repo.join("src"), Path::new("/data")).unwrap() {
            Checkout::Git { root, lock } => {
                assert_eq!(root.canonicalize().unwrap(), repo.canonicalize().unwrap());
                assert!(lock.dir.ends_with(".git/roundtable"), "{:?}", lock.dir);
            }
            other => panic!("{other:?}"),
        }
        let outside = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let Checkout::Folder { root, lock } = resolve(outside.path(), data.path()).unwrap() else {
            panic!("a plain folder is a checkout")
        };
        assert_eq!(root, outside.path().canonicalize().unwrap());
        assert!(lock.dir.starts_with(data.path().join("locks")));
        // Reached another way (a trailing `.`), the same folder gets the same lock.
        let Checkout::Folder { lock: again, .. } =
            resolve(&outside.path().join("."), data.path()).unwrap()
        else {
            panic!()
        };
        assert_eq!(again, lock);
        let guard = lock.begin(&marker_for("T1", data.path())).unwrap();
        assert_eq!(
            again.begin(&marker_for("T2", data.path())).unwrap_err(),
            Refusal::Busy,
            "one writer per plain folder"
        );
        guard.finish().unwrap();
        let other = tempfile::tempdir().unwrap();
        let Checkout::Folder {
            lock: elsewhere, ..
        } = resolve(other.path(), data.path()).unwrap()
        else {
            panic!()
        };
        assert_ne!(elsewhere, lock, "another folder, another lock");

        let damaged = dir.path().join("damaged");
        fs::create_dir_all(damaged.join(".git")).unwrap();
        assert!(
            resolve(&damaged, data.path()).is_err(),
            "a .git git can't read is not a plain folder"
        );
        let dangling = dir.path().join("dangling");
        fs::create_dir(&dangling).unwrap();
        std::os::unix::fs::symlink("/nonexistent/.git", dangling.join(".git")).unwrap();
        assert!(
            resolve(&dangling, data.path()).is_err(),
            "a dangling .git link is not a plain folder"
        );

        let broken = dir.path().join("broken");
        fs::create_dir(&broken).unwrap();
        fs::write(broken.join(".git"), "gitdir: /nonexistent/worktrees/x\n").unwrap();
        assert!(
            resolve(&broken, Path::new("/data")).is_err(),
            "a broken worktree is not outside"
        );
    }

    #[test]
    fn only_a_missing_git_entry_counts_as_no_repository() {
        let root = Path::new("/a/b");
        let above = |kind: io::ErrorKind| {
            no_git_above(root, |p| {
                Err(if p == Path::new("/a/.git") {
                    kind.into()
                } else {
                    io::ErrorKind::NotFound.into()
                })
            })
        };
        assert!(above(io::ErrorKind::NotFound).is_ok());
        let err = above(io::ErrorKind::PermissionDenied).unwrap_err();
        assert!(err.contains("looking for a .git in /a:"), "{err}");
    }

    #[test]
    fn the_lock_moves_with_a_renamed_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("a");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        let Checkout::Git { lock, .. } = resolve(&repo, Path::new("/data")).unwrap() else {
            panic!()
        };
        drop(lock.begin(&marker_for("T1", Path::new("/data"))).unwrap());
        let renamed = dir.path().join("b");
        fs::rename(&repo, &renamed).unwrap();
        let Checkout::Git { lock, .. } = resolve(&renamed, Path::new("/data")).unwrap() else {
            panic!()
        };
        assert!(
            matches!(lock.crashed(), Some(MarkerState::Present { .. })),
            "the crash is still found after the rename"
        );
    }
}
