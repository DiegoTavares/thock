//! Taking over the history that a vault's former owner kept (spec
//! `thock/specs/v65-vault-owner.md` §11.1 stage 6). It is copied file by file
//! into a folder beside this computer's own, and then takes its place.

use anyhow::{Context as _, Result, ensure};
use fs::{Fs, RemoveOptions, RenameOptions};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::sync_write::hash_file;

const HISTORY: &str = ".thock/history";
const INCOMING: &str = ".thock/history-incoming";
const SINCE_JOINING: &str = ".thock/history-since-joining";
/// In [`INCOMING`] once every file is there. It takes the place of the history
/// from then on, whatever happens.
const COMPLETE: &str = "complete";
/// Settings and programs to run are never taken from another computer.
const CONFIG: &str = "config";
const DEFAULT_CONFIG: &str =
    "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n";

/// One file of a history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HistoryFile {
    /// In the folder of the history.
    pub path: String,
    pub hash: String,
    pub size: u64,
}

/// Whether a file of a history goes to another computer, and may come from one.
fn may_move(path: &str) -> bool {
    let is_plain = path.split('/').all(|segment| {
        !segment.is_empty()
            && !segment.starts_with('.')
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    });
    let is_wanted = match path.split_once('/') {
        None => matches!(path, "HEAD" | "packed-refs"),
        Some(("objects", rest)) => {
            // `objects/info` can name other folders of the disk to read from.
            !rest.starts_with("info/") && !rest.contains("tmp_")
        }
        Some((folder, _)) => matches!(folder, "refs" | "logs"),
    };
    is_plain && is_wanted && !path.ends_with(".lock")
}

/// Every file of the history of the vault in `root`, with where it is. Empty
/// when there is no history.
pub(crate) async fn list(fs: &Arc<dyn Fs>, root: &Path) -> Result<Vec<(HistoryFile, PathBuf)>> {
    let folder = root.join(HISTORY);
    let mut files = Vec::new();
    if !fs.is_file(&folder.join("HEAD")).await {
        return Ok(files);
    }
    let mut folders = vec![(folder, String::new())];
    while let Some((folder, prefix)) = folders.pop() {
        let mut entries = fs.read_dir(&folder).await?;
        while let Some(entry) = entries.next().await {
            let entry = entry?;
            let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let path = format!("{prefix}{name}");
            match fs.metadata(&entry).await? {
                Some(metadata) if metadata.is_symlink => {}
                Some(metadata) if metadata.is_dir => {
                    folders.push((entry, format!("{path}/")));
                }
                Some(_) if may_move(&path) => {
                    let (hash, size) = hash_file(fs, &entry).await?;
                    files.push((HistoryFile { path, hash, size }, entry));
                }
                _ => {}
            }
        }
    }
    files.sort_by(|(one, _), (other, _)| one.path.cmp(&other.path));
    Ok(files)
}

/// Where each of `files` goes while it arrives. Fails when one of them has no
/// place in a history: the list comes from another computer.
pub(crate) fn places(root: &Path, files: &[HistoryFile]) -> Result<Vec<PathBuf>> {
    let mut seen = HashSet::new();
    files
        .iter()
        .map(|file| {
            // Some disks take names that differ only in case for one.
            ensure!(
                may_move(&file.path) && seen.insert(file.path.to_lowercase()),
                "the history has a file that doesn't belong in one"
            );
            Ok(root.join(INCOMING).join(&file.path))
        })
        .collect()
}

/// Says that every file is in its place, after which [`adopt`] puts the history
/// in place. `places` are all there may be.
pub(crate) async fn complete(fs: &Arc<dyn Fs>, root: &Path, places: &[PathBuf]) -> Result<()> {
    let incoming = root.join(INCOMING);
    let places: HashSet<&PathBuf> = places.iter().collect();
    let mut folders = vec![incoming.clone()];
    while let Some(folder) = folders.pop() {
        let mut entries = fs.read_dir(&folder).await?;
        while let Some(entry) = entries.next().await {
            let entry = entry?;
            match fs.metadata(&entry).await? {
                Some(metadata) if metadata.is_dir && !metadata.is_symlink => folders.push(entry),
                // Of an earlier try. The history has moved on since.
                _ if !places.contains(&entry) => {
                    let options = RemoveOptions {
                        recursive: false,
                        ignore_if_not_exists: true,
                    };
                    fs.remove_file(&entry, options).await?;
                }
                _ => {}
            }
        }
    }
    for folder in ["objects", "refs"] {
        fs.create_dir(&incoming.join(folder)).await?;
    }
    let own_config = root.join(HISTORY).join(CONFIG);
    let config = if fs.is_file(&own_config).await {
        fs.load(&own_config).await?
    } else {
        DEFAULT_CONFIG.to_string()
    };
    fs.atomic_write(incoming.join(CONFIG), config).await?;
    fs.atomic_write(incoming.join(COMPLETE), String::new())
        .await
        .context("finishing the history")
}

/// Puts a complete incoming history in place of this computer's own, which goes
/// aside. Does nothing when there is none, and goes on where it was cut short.
/// Nothing may use the history meanwhile.
pub(crate) async fn adopt(fs: &Arc<dyn Fs>, root: &Path) -> Result<()> {
    static ONE_AT_A_TIME: futures::lock::Mutex<()> = futures::lock::Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().await;
    let (history, incoming) = (root.join(HISTORY), root.join(INCOMING));
    if fs.is_file(&incoming.join(COMPLETE)).await {
        if fs.is_dir(&history).await {
            let mut aside = root.join(SINCE_JOINING);
            let mut number = 1;
            while fs.metadata(&aside).await?.is_some() {
                number += 1;
                aside = root.join(SINCE_JOINING).join(number.to_string());
            }
            fs.rename(&history, &aside, RenameOptions::default())
                .await
                .context("putting this computer's own history aside")?;
        }
        fs.rename(&incoming, &history, RenameOptions::default())
            .await
            .context("putting the history in place")?;
    }
    let marker = history.join(COMPLETE);
    if fs.is_file(&marker).await {
        fs.remove_file(&marker, RemoveOptions::default()).await?;
    }
    Ok(())
}
