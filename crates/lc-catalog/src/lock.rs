//! One process per library: an exclusive OS lock on `<library>/catalog.lock`, held for as long as
//! the library is open (issue #99).
//!
//! Two processes on the same library (the app and `lightcraft-cli --library`, two app instances,
//! two computers on a shared folder) would each keep their own catalog and `seq` counter, and
//! whichever wrote the last snapshot would silently drop the other's edits. So opening a library
//! takes the lock first, and a second opener gets [`LockError::InUse`] instead.
//!
//! - The lock is the OS's (`flock` on Unix, `LockFileEx` on Windows, via [`std::fs::File::try_lock`]):
//!   it is released when the [`LibraryLock`] is dropped and, after a crash or a kill, by the OS when
//!   the process ends. A `catalog.lock` file left behind is therefore never "stale": only a lock
//!   that's actually held refuses the open.
//! - Who holds it (process id, computer, program, version) is written to `catalog.lock.owner`, for
//!   the error message. Dropping the lock removes only the note it wrote itself, with the bytes it
//!   wrote, and only while the path still leads to the folder it locked (a folder that holds
//!   exactly that note is it, whatever its numbers say: [`OpenedFolder::vouch`]): a note in another
//!   folder (a share mounted over the library's folder), or one another process wrote over ours,
//!   belongs to whoever has that library open. The note holds a value no other lock's note has
//!   ([`LockOwner::token`]). It's a separate file because a Windows lock also blocks reading the
//!   locked file. It's only a hint: it may be missing or left over from a crash.
//! - File systems without lock support (some network shares): the library opens unlocked, with a
//!   warning — refusing it would lock the user out of their own library. Locks over SMB/NFS are
//!   advisory and depend on the server; the owner file is then the only hint.
//! - Browser storage (OPFS) has no file locks: see the web host for its own guard.

use std::fs::{File, OpenOptions, TryLockError};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::opened_folder::OpenedFolder;

/// The lock file in the library directory.
pub const LOCK: &str = "catalog.lock";
/// Who holds the lock (JSON, see [`LockOwner`]).
pub const OWNER: &str = "catalog.lock.owner";

/// Most bytes of an owner note that are read.
const MAX_OWNER_BYTES: u64 = 64 << 10;

/// Who has the library open (as written in [`OWNER`]).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LockOwner {
    pub pid: u32,
    /// Computer name, if known.
    pub host: String,
    /// The program (`LightCraft`, `lightcraft-cli`…) and its version.
    pub program: String,
    pub version: String,
    /// When it opened the library (seconds since 1970).
    pub since: u64,
    /// This lock's alone, also among those one process takes in the same second: the note is what
    /// tells the locked folder from every other ([`OpenedFolder::vouch`]). Not a secret.
    pub token: String,
}

impl LockOwner {
    /// This process, as `program`.
    pub fn this_process(program: &str) -> LockOwner {
        LockOwner {
            pid: std::process::id(),
            host: host_name(),
            program: program.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            since: web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            token: lock_token(),
        }
    }

    /// "LightCraft 0.3.0 (process 123 on studio-mac)".
    pub fn describe(&self) -> String {
        let program = if self.program.is_empty() { "another Local Image window" } else { self.program.as_str() };
        let version = if self.version.is_empty() { String::new() } else { format!(" {}", self.version) };
        let host = if self.host.is_empty() {
            String::new()
        } else if self.host == host_name() {
            " on this computer".to_string()
        } else {
            format!(" on {}", self.host)
        };
        format!("{program}{version} (process {}{host})", self.pid)
    }
}

/// The computer's name, best effort (empty if unknown).
fn host_name() -> String {
    let env = ["COMPUTERNAME", "HOSTNAME"].iter().find_map(|k| std::env::var(k).ok().filter(|h| !h.trim().is_empty()));
    env.or_else(|| std::fs::read_to_string("/etc/hostname").ok()).map(|h| h.trim().to_string()).filter(|h| !h.is_empty()).unwrap_or_default()
}

/// A value no other lock's note has ([`LockOwner::token`]): a count of locks mixed with a random key.
fn lock_token() -> String {
    static LOCKS: AtomicU64 = AtomicU64::new(0);
    let mut h = RandomState::new().build_hasher();
    h.write_u64(LOCKS.fetch_add(1, Ordering::Relaxed));
    format!("{:016x}", h.finish())
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another process has the library open.
    #[error("This library is already open in {}. Close it there first.", .0.as_ref().map(LockOwner::describe).unwrap_or_else(|| "another Local Image window".into()))]
    InUse(Option<LockOwner>),
}

/// The exclusive lock on a library directory; released on drop (and by the OS if the process
/// dies).
#[derive(Debug)]
pub struct LibraryLock {
    dir: PathBuf,
    /// `None` when the file system can't lock (the library is open unlocked).
    _file: Option<File>,
    held: bool,
    /// The folder `dir` named when the lock was taken (`None`: it couldn't be looked at).
    folder: Option<OpenedFolder>,
    /// The owner note as this lock wrote it (`None`: it wrote none).
    note: Option<Vec<u8>>,
}

impl LibraryLock {
    /// Lock `dir` (which must exist) for this process. Fails only when another process holds it.
    pub fn acquire(dir: &Path, program: &str) -> Result<LibraryLock, LockError> {
        let folder = OpenedFolder::at(dir).ok();
        let unlocked = |why: io::Error| {
            log::warn!("library {}: can't lock {LOCK} ({why}); opening it without protection against a second program", dir.display());
            LibraryLock { dir: dir.to_path_buf(), _file: None, held: false, folder: folder.clone(), note: None }
        };
        let file = match OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(LOCK)) {
            Ok(f) => f,
            Err(e) => return Ok(unlocked(e)),
        };
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let note = li_fs::read::file_with_chunk(&dir.join(OWNER), MAX_OWNER_BYTES, 4096);
                let owner = note.ok().and_then(|b| serde_json::from_slice::<LockOwner>(&b).ok());
                return Err(LockError::InUse(owner));
            }
            Err(TryLockError::Error(e)) => return Ok(unlocked(e)),
        }
        let note = serde_json::to_vec_pretty(&LockOwner::this_process(program)).ok().and_then(|json| match write_note(dir, folder.as_ref(), &json) {
            Ok(()) => {
                // from now on the folder that holds this note is the locked one, whatever its numbers say
                if let Some(folder) = &folder {
                    folder.vouch(&json);
                }
                Some(json)
            }
            Err(e) => {
                log::warn!("library {}: can't write {OWNER}: {e}", dir.display());
                None
            }
        });
        Ok(LibraryLock { dir: dir.to_path_buf(), _file: Some(file), held: true, folder, note })
    }

    /// The OS lock is held (`false`: the file system can't lock; opened unprotected).
    pub fn held(&self) -> bool {
        self.held
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The folder the lock was taken in, as `dir` named it then (`None`: it couldn't be looked at).
    pub fn folder(&self) -> Option<&OpenedFolder> {
        self.folder.as_ref()
    }

    /// The owner note as this lock wrote it (`None`: it wrote none).
    pub fn note(&self) -> Option<&[u8]> {
        self.note.as_deref()
    }

    /// Remove the owner note if it is this lock's: the path still leads to the folder the lock was
    /// taken in (or to one that holds this very note), and the note has the bytes this lock wrote.
    fn remove_own_note(&self) {
        let Some(ours) = &self.note else { return };
        if self.folder.as_ref().is_some_and(|f| f.check().is_err()) {
            return;
        }
        let path = self.dir.join(OWNER);
        if crate::opened_folder::holds_exactly(&path, ours) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Write the owner note into `dir`: a new file in place of whatever is at the name (a planted link
/// is removed, never written through), and only while `dir` still leads to the folder the lock
/// file was opened in.
fn write_note(dir: &Path, folder: Option<&OpenedFolder>, json: &[u8]) -> io::Result<()> {
    if let Some(folder) = folder {
        folder.check()?;
    }
    crate::store::create_staging(&dir.join(OWNER))?.write_all(json)
}

impl Drop for LibraryLock {
    /// Remove the owner note, if it is ours, while still holding the lock (so it can't delete the
    /// next holder's), then explicitly unlock and close the file handle.
    ///
    /// `flock` locks are attached to the open file description, so an inherited copy of this
    /// descriptor (e.g. a child process forked while the lock is held) keeps the lock alive until
    /// it execs/closes. An explicit `unlock` here clears the lock on the shared description before
    /// close, so a concurrent drop/re-acquire can't race a forking child.
    fn drop(&mut self) {
        if self.held {
            self.remove_own_note();
            if let Some(file) = &self._file {
                let _ = file.unlock();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A duplicated descriptor shares the open file description, as a child forked while the lock
    /// is held does: dropping the lock releases it even while that copy stays open.
    #[test]
    fn dropping_the_lock_releases_it_while_an_inherited_descriptor_stays_open() {
        let dir = std::env::temp_dir().join(format!("lc-lock-inherited-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
        if !lock.held() {
            // the temp file system can't lock, so there is no flock to release
            drop(lock);
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let inherited = lock._file.as_ref().unwrap().try_clone().unwrap();
        drop(lock);
        let again = LibraryLock::acquire(&dir, "LightCraft");
        assert!(again.as_ref().is_ok_and(LibraryLock::held), "{again:?}");
        drop((again, inherited));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
