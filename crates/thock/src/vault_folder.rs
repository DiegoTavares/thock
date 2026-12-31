//! Looking at the files of a vault that is kept on several computers (spec
//! `thock/specs/v65-vault-owner.md` §7.5), the same way on each of them: which
//! files there are, what they hold, and whether one may be written at a path
//! another computer named. Symbolic links are never followed.
//!
//! "I can't tell" is an answer of its own here. A file that is taken to be gone
//! gets deleted on the other computers.

use anyhow::{Result, ensure};
use fs::{Fs, MTime};
use futures::StreamExt as _;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use thock_sync_core::travels;

use crate::sync_write::hash_file;

/// What is at a path of the vault.
pub(crate) enum Found {
    File {
        hash: String,
        size: u64,
        mtime: MTime,
    },
    Missing,
    /// Something that doesn't travel, or can't be read now.
    Unknown,
}

/// [`Found`], without what the file holds.
pub(crate) enum Place {
    File { mtime: MTime, size: u64 },
    Missing,
    Unknown,
}

pub(crate) struct Listing {
    pub files: HashMap<String, (MTime, u64)>,
    /// Folders and links whose files are not listed, without being gone.
    pub unlisted: Vec<String>,
    /// What is there and doesn't travel, but for the app's own records.
    pub left_out: Vec<String>,
}

impl Listing {
    /// Whether the listing says nothing about `path`.
    pub fn is_unlisted(&self, path: &str) -> bool {
        self.unlisted
            .iter()
            .any(|unlisted| is_within(path, unlisted))
    }
}

/// Why no file may be written at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Blocked {
    /// The name or the folder never holds a file of the vault.
    NotAPath,
    LeadsOut,
    IsAFolder,
    UnderAFile,
}

pub(crate) struct VaultFolder {
    pub fs: Arc<dyn Fs>,
    pub root: PathBuf,
}

impl VaultFolder {
    pub fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    pub async fn look(&self, path: &str) -> Found {
        match self.try_look(path).await {
            Ok(found) => found,
            Err(error) => {
                log::warn!("Thock: {path} couldn't be read: {error:#}");
                Found::Unknown
            }
        }
    }

    pub async fn try_look(&self, path: &str) -> Result<Found> {
        let mtime = match self.stat(path).await? {
            Place::File { mtime, .. } => mtime,
            Place::Missing => return Ok(Found::Missing),
            Place::Unknown => return Ok(Found::Unknown),
        };
        let file = self.path(path);
        match hash_file(&self.fs, &file).await {
            Ok((hash, size)) => Ok(Found::File { hash, size, mtime }),
            Err(_) if self.fs.metadata(&file).await?.is_none() => Ok(Found::Missing),
            Err(error) => Err(error),
        }
    }

    /// What is at `path`, without reading it.
    pub async fn stat(&self, path: &str) -> Result<Place> {
        self.stat_spelled(path, false).await
    }

    /// The same for a path that [`Self::list`] has just found, and so is
    /// spelled as on disk.
    pub async fn stat_listed(&self, path: &str) -> Result<Place> {
        self.stat_spelled(path, true).await
    }

    async fn stat_spelled(&self, path: &str, is_listed: bool) -> Result<Place> {
        let mut place = self.root.clone();
        let mut segments = path.split('/').peekable();
        while let Some(segment) = segments.next() {
            place.push(segment);
            let is_file = segments.peek().is_none();
            match self.fs.metadata(&place).await? {
                Some(metadata) if metadata.is_symlink => return Ok(Place::Unknown),
                Some(metadata) if metadata.is_dir && !is_file => {}
                Some(metadata) if metadata.is_fifo => return Ok(Place::Unknown),
                Some(metadata) if is_file && !metadata.is_dir => {
                    if !is_listed && !self.has_this_spelling(path).await? {
                        break;
                    }
                    return Ok(Place::File {
                        mtime: metadata.mtime,
                        size: metadata.len,
                    });
                }
                _ => break,
            }
        }
        self.check_is_there().await?;
        Ok(Place::Missing)
    }

    /// Whether the path is spelled as on disk. Where `Note.md` and `note.md`
    /// are one file, a rename between them arrives from another computer as one
    /// file made and one deleted, and the deletion must not take the only file.
    async fn has_this_spelling(&self, path: &str) -> Result<bool> {
        if self.fs.is_path_case_sensitive(&self.root) {
            return Ok(true);
        }
        let mut folder = self.root.clone();
        for segment in path.split('/') {
            let mut entries = self.fs.read_dir(&folder).await?;
            let mut is_there = false;
            while let Some(entry) = entries.next().await {
                if entry?.file_name().is_some_and(|name| name == segment) {
                    is_there = true;
                    break;
                }
            }
            if !is_there {
                return Ok(false);
            }
            folder.push(segment);
        }
        Ok(true)
    }

    /// Fails when the vault's folder isn't there. One whose disk went away
    /// looks like a folder with every file gone.
    pub async fn check_is_there(&self) -> Result<()> {
        ensure!(
            self.fs.is_dir(&self.path(".thock")).await,
            "the vault's folder isn't there"
        );
        Ok(())
    }

    /// Every file under `start` that travels.
    pub async fn list(&self, start: &str) -> Result<Listing> {
        let mut listing = Listing {
            files: HashMap::new(),
            unlisted: Vec::new(),
            left_out: Vec::new(),
        };
        let mut folders = vec![start.to_string()];
        while let Some(folder) = folders.pop() {
            let mut entries = match self.fs.read_dir(&self.path(&folder)).await {
                Ok(entries) => entries,
                Err(error) if folder.is_empty() => return Err(error),
                Err(error) => {
                    log::warn!("Thock: {folder} couldn't be listed: {error:#}");
                    listing.unlisted.push(folder);
                    continue;
                }
            };
            while let Some(entry) = entries.next().await {
                let Some(name) = entry
                    .as_ref()
                    .ok()
                    .and_then(|entry| entry.file_name()?.to_str())
                else {
                    // Without its name nothing can be said about it, so
                    // nothing in the folder is taken to be gone.
                    listing.unlisted.push(folder.clone());
                    continue;
                };
                let path = if folder.is_empty() {
                    name.to_string()
                } else {
                    format!("{folder}/{name}")
                };
                if !travels(&path) {
                    // What is directly in `.thock` is the app's own, but for a
                    // name the app never makes.
                    let is_the_apps = folder == ".thock" && name.is_ascii();
                    if !is_the_apps && !name.starts_with(".tmp") {
                        listing.left_out.push(path);
                    }
                    continue;
                }
                match self.fs.metadata(&self.path(&path)).await {
                    Ok(Some(metadata)) if metadata.is_symlink || metadata.is_fifo => {
                        listing.unlisted.push(path)
                    }
                    Ok(Some(metadata)) if metadata.is_dir => folders.push(path),
                    Ok(Some(metadata)) => {
                        listing.files.insert(path, (metadata.mtime, metadata.len));
                    }
                    Ok(None) => {}
                    Err(_) => listing.unlisted.push(path),
                }
            }
        }
        Ok(listing)
    }

    /// Why no file may be written at `path`, if that is so. The path comes
    /// from another computer.
    pub async fn blocked(&self, path: &str) -> Result<Option<Blocked>> {
        if !travels(path) {
            return Ok(Some(Blocked::NotAPath));
        }
        let mut place = self.root.clone();
        let mut segments = path.split('/').peekable();
        while let Some(segment) = segments.next() {
            place.push(segment);
            let is_file = segments.peek().is_none();
            return Ok(Some(match self.fs.metadata(&place).await? {
                None => return Ok(None),
                Some(metadata) if metadata.is_symlink => Blocked::LeadsOut,
                Some(metadata) if is_file && metadata.is_dir => Blocked::IsAFolder,
                Some(metadata) if !is_file && !metadata.is_dir => Blocked::UnderAFile,
                Some(_) => continue,
            }));
        }
        Ok(None)
    }
}

/// Whether `path` is `folder` or in it. Everything is in the empty path.
pub(crate) fn is_within(path: &str, folder: &str) -> bool {
    path == folder
        || folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The folder `root` leads to, for telling two ways to one vault from two
/// vaults.
pub(crate) async fn real_folder(fs: &Arc<dyn Fs>, root: &Path) -> PathBuf {
    fs.canonicalize(root)
        .await
        .unwrap_or_else(|_| root.to_path_buf())
}
