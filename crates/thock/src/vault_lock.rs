//! Which Thock on this computer acts for a vault's folder (spec
//! `thock/specs/v65-vault-owner.md` §9.5). The one that holds the lock does
//! everything that syncs the vault; any other only edits its files.
//!
//! The lock is the system's own, on a file in `.thock/sync/`. The system lets
//! go of it when the process ends, however it ends, so one that crashed blocks
//! nobody. It is taken on the real disk and not through the project's `Fs`,
//! which has no locks.

use anyhow::{Context as _, Result};
use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use crate::vault::VAULT_MARKER_DIR;

/// The locked file. What it says is who took the lock last.
pub const LOCK_FILE: &str = ".thock/sync/lock";

/// What kind of Thock holds a vault, or held it last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    Window,
    /// Thock without a screen.
    Service,
}

impl Holder {
    fn name(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Service => "service",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::Window, Self::Service]
            .into_iter()
            .find(|holder| holder.name() == name.trim())
    }
}

/// Held for as long as this lives.
#[derive(Debug)]
pub struct VaultLock {
    file: File,
}

#[derive(Debug)]
pub enum Taken {
    Lock(VaultLock),
    /// Another process has it.
    HeldBy(Holder),
    /// Nobody has it, but a service had it last and may only be restarting.
    LeftByService,
}

impl VaultLock {
    /// Takes the lock of the vault in `root` without waiting for it.
    /// `after_service` is whether to take it when a service had it last.
    pub fn take(root: &Path, holder: Holder, after_service: bool) -> Result<Taken> {
        let path = root.join(LOCK_FILE);
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)
                .with_context(|| format!("making {}", folder.display()))?;
        }
        loop {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .with_context(|| format!("opening {}", path.display()))?;
            let locked = file.try_lock();
            let mut name = String::new();
            file.read_to_string(&mut name)
                .with_context(|| format!("reading {}", path.display()))?;
            let last = Holder::from_name(&name);
            match locked {
                Ok(()) => {}
                // It has not said who it is when it took the lock just now.
                Err(TryLockError::WouldBlock) => {
                    return Ok(Taken::HeldBy(last.unwrap_or(Holder::Window)));
                }
                Err(TryLockError::Error(error)) => {
                    return Err(error).with_context(|| format!("locking {}", path.display()));
                }
            }
            // The file was deleted or replaced before it was locked, so
            // someone else could lock the one that is there now.
            if !is_at(&file, &path) {
                continue;
            }
            if last == Some(Holder::Service) && !after_service {
                return Ok(Taken::LeftByService);
            }
            if last != Some(holder) {
                file.set_len(0)?;
                file.rewind()?;
                file.write_all(holder.name().as_bytes())?;
            }
            return Ok(Taken::Lock(Self { file }));
        }
    }

    /// Whether the locked file is still the one in `root`. Another process can
    /// lock the one that took its place.
    pub fn is_in_place(&self, root: &Path) -> bool {
        is_at(&self.file, &root.join(LOCK_FILE))
    }

    /// Who holds the vault in `root` right now, without taking it.
    pub fn held_by(root: &Path) -> Option<Holder> {
        let mut file = File::open(root.join(LOCK_FILE)).ok()?;
        match file.try_lock_shared() {
            Err(TryLockError::WouldBlock) => {
                let mut name = String::new();
                file.read_to_string(&mut name).ok()?;
                Some(Holder::from_name(&name).unwrap_or(Holder::Window))
            }
            _ => None,
        }
    }
}

#[cfg(unix)]
fn is_at(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let identity = |metadata: std::fs::Metadata| (metadata.dev(), metadata.ino());
    match (file.metadata(), std::fs::metadata(path)) {
        (Ok(file), Ok(there)) => identity(file) == identity(there),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_at(_file: &File, path: &Path) -> bool {
    path.exists()
}

/// Whether a lock can be asked for: the folder is on the disk and a vault, or
/// about to be one.
pub(crate) fn is_vault_folder(root: &Path) -> bool {
    root.join(VAULT_MARKER_DIR).is_dir()
}

/// Whether anyone ever took this vault's lock.
pub(crate) fn was_ever_taken(root: &Path) -> bool {
    root.join(LOCK_FILE).is_file()
}

/// A lock every window of this process shares.
#[derive(Debug)]
pub(crate) enum TakenHere {
    Lock(Arc<VaultLock>),
    HeldBy(Holder),
    LeftByService,
}

/// [`VaultLock::take`], once for all of this process. Blocks on the disk.
pub(crate) fn take_here(root: &Path, holder: Holder, after_service: bool) -> Result<TakenHere> {
    // The system's lock belongs to the open file, so a second window that
    // opened it for itself would be refused like another process.
    static HERE: LazyLock<Mutex<HashMap<PathBuf, Weak<VaultLock>>>> = LazyLock::new(Mutex::default);

    let folder =
        std::fs::canonicalize(root).with_context(|| format!("looking for {}", root.display()))?;
    let mut here = HERE.lock().unwrap_or_else(PoisonError::into_inner);
    // A folder that was deleted and made again is another vault.
    if let Some(lock) = here.get(&folder).and_then(Weak::upgrade)
        && is_at(&lock.file, &folder.join(LOCK_FILE))
    {
        return Ok(TakenHere::Lock(lock));
    }
    Ok(match VaultLock::take(&folder, holder, after_service)? {
        Taken::Lock(lock) => {
            let lock = Arc::new(lock);
            here.retain(|_, lock| lock.strong_count() > 0);
            here.insert(folder, Arc::downgrade(&lock));
            TakenHere::Lock(lock)
        }
        Taken::HeldBy(holder) => TakenHere::HeldBy(holder),
        Taken::LeftByService => TakenHere::LeftByService,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join(".thock")).unwrap();
        folder
    }

    #[test]
    fn a_second_holder_is_refused_until_the_first_is_gone() {
        let vault = vault();
        let take = |holder| VaultLock::take(vault.path(), holder, true).unwrap();
        let Taken::Lock(first) = take(Holder::Service) else {
            panic!("a free lock was refused");
        };
        assert!(matches!(
            take(Holder::Window),
            Taken::HeldBy(Holder::Service)
        ));
        assert_eq!(VaultLock::held_by(vault.path()), Some(Holder::Service));
        drop(first);
        assert_eq!(VaultLock::held_by(vault.path()), None);
        let Taken::Lock(_second) = take(Holder::Window) else {
            panic!("the lock is still held");
        };
        assert!(matches!(
            take(Holder::Service),
            Taken::HeldBy(Holder::Window)
        ));
    }

    /// The lock belongs to the process and not to the file: what a crashed one
    /// left behind is only a name.
    #[test]
    fn a_file_left_by_a_dead_process_blocks_nobody() {
        let vault = vault();
        std::fs::create_dir(vault.path().join(".thock/sync")).unwrap();
        std::fs::write(vault.path().join(LOCK_FILE), "window").unwrap();
        let taken = VaultLock::take(vault.path(), Holder::Window, false).unwrap();
        assert!(matches!(taken, Taken::Lock(_)));
    }

    #[test]
    fn a_window_does_not_follow_a_service_at_once() {
        let vault = vault();
        let take = |holder, after| VaultLock::take(vault.path(), holder, after).unwrap();
        drop(take(Holder::Service, false));
        assert!(matches!(take(Holder::Window, false), Taken::LeftByService));
        // Asking took nothing, and a service is never kept from its own vault.
        assert!(matches!(take(Holder::Window, true), Taken::Lock(_)));
        let Taken::Lock(service) = take(Holder::Service, true) else {
            panic!("the service was refused");
        };
        drop(service);
        assert!(matches!(take(Holder::Service, true), Taken::Lock(_)));
    }

    #[test]
    fn the_windows_of_one_process_share_a_lock() {
        let vault = vault();
        let take = || take_here(vault.path(), Holder::Window, false).unwrap();
        let (TakenHere::Lock(first), TakenHere::Lock(second)) = (take(), take()) else {
            panic!("a window of this process was refused");
        };
        drop(first);
        let elsewhere = || VaultLock::take(vault.path(), Holder::Window, false).unwrap();
        assert!(matches!(elsewhere(), Taken::HeldBy(Holder::Window)));
        drop(second);
        assert!(matches!(elsewhere(), Taken::Lock(_)));
    }

    #[cfg(unix)]
    #[test]
    fn a_lock_on_a_deleted_file_does_not_count() {
        let vault = vault();
        let take = || VaultLock::take(vault.path(), Holder::Window, false).unwrap();
        let Taken::Lock(old) = take() else {
            panic!("a free lock was refused");
        };
        let TakenHere::HeldBy(_) = take_here(vault.path(), Holder::Window, false).unwrap() else {
            panic!("the lock is held");
        };
        let path = vault.path().join(LOCK_FILE);
        std::fs::remove_file(&path).unwrap();
        let TakenHere::Lock(here) = take_here(vault.path(), Holder::Window, false).unwrap() else {
            panic!("the new file is free");
        };
        std::fs::remove_file(&path).unwrap();
        let TakenHere::Lock(again) = take_here(vault.path(), Holder::Window, false).unwrap() else {
            panic!("the new file is free");
        };
        assert!(!Arc::ptr_eq(&here, &again));
        std::fs::remove_file(&path).unwrap();
        assert!(!is_at(&old.file, &path));
        assert!(matches!(take(), Taken::Lock(_)));
    }
}
