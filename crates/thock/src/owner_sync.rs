//! The owner's record of the vault and what it does with the changes its other
//! computers send (spec `thock/specs/v65-vault-owner.md` §6.1, §8).
//!
//! `index.json` says what every file is and under which change number;
//! `changes.log` holds one line per change number and is written first, so the
//! index can always be brought up to date from it. Whoever holds the [`Turn`]
//! is the only one changing vault files for sync: the phone's writes, a
//! computer's changes and the owner's jobs take it one after the other.

use anyhow::{Context as _, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use fs::{Fs, MTime};
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, FutureExt as _};
use futures::lock::{Mutex as AsyncMutex, OwnedMutexGuard};
use futures::{StreamExt as _, select_biased};
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, EntityId, EventEmitter,
    Global, Task, WeakEntity,
};
use project::Project;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use thock_sync_core::{
    AppliedLog, AppliedRecord, ChangeOutcome, ChangeResult, DeleteChange, DeleteDecision, Position,
    PutChange, PutDecision, Row, SmallWriteRecord, Write, already_here, check_value, content_hash,
    decide_delete, decide_put, only_the_owner_writes, replay, second_version_names,
    small_write_between, travels,
};
use ui::IconName;
use util::ResultExt as _;

use crate::calendar_service::ManualSyncFinished;
use crate::computer_link::{Link, LinkEvent, LinkHandler, Message, PutAnswer, Standing};
use crate::computer_service::{self, ComputerService, OwnerRecord, OwnerSide};
use crate::history;
use crate::sync_write::{
    APPLIED_LOG_FILE, AppliedLogFile, FileChange, FileChangeOutcome, TYPING_PAUSE_CHECKS,
    change_file, has_unsaved_text, open_buffer, save_after_pause,
};
use crate::vault_folder::{self, Blocked, Found, VaultFolder, is_within};

pub const INDEX_FILE: &str = ".thock/sync/index.json";
pub const CHANGES_FILE: &str = ".thock/sync/changes.log";

/// How long the lines of `changes.log` are kept, and longer when a computer
/// has not come that far.
const CHANGES_DAYS: i64 = 90;
/// File events come in bursts.
const EVENTS_SETTLE: Duration = Duration::from_millis(200);
const INDEX_SAVE_DELAY: Duration = Duration::from_secs(2);
/// Some files give no event, such as those the project is told to leave out.
const LOOK_AGAIN: Duration = Duration::from_secs(5 * 60);
const LOAD_AGAIN: Duration = Duration::from_secs(30);
/// A computer that was quiet for this long starts a new restore point (§8.2).
const QUIET: Duration = Duration::from_secs(5 * 60);
/// Above this, content is not read into memory to be merged.
const TEXT_LIMIT: u64 = 8 * 1024 * 1024;
/// How often one change is decided again because the file moved under it.
const DECISIONS: usize = 20;

// --- which vaults have an owner's record ---

#[derive(Default)]
struct GlobalOwners {
    /// The real folder behind each root a project names. `None` while it is
    /// being looked up.
    folders: HashMap<PathBuf, Option<PathBuf>>,
    /// By the real folder, so that two projects on one vault share a record.
    by_vault: HashMap<PathBuf, WeakEntity<OwnerSync>>,
    by_project: HashMap<EntityId, Entity<OwnerSync>>,
}

impl Global for GlobalOwners {}

/// Keeps the owner's record behind `service` while other computers edit the
/// project's vault.
pub(crate) fn attach(project: &Entity<Project>, service: &Entity<ComputerService>, cx: &mut App) {
    let project = project.downgrade();
    cx.observe(service, {
        let project = project.clone();
        move |service, cx| {
            if let Some(project) = project.upgrade() {
                match_service(&project, &service, cx);
            }
        }
    })
    .detach();
    if let Some(project) = project.upgrade() {
        match_service(&project, service, cx);
    }
}

pub(crate) fn detach(project_id: EntityId, cx: &mut App) {
    cx.default_global::<GlobalOwners>()
        .by_project
        .remove(&project_id);
}

fn match_service(project: &Entity<Project>, service: &Entity<ComputerService>, cx: &mut App) {
    let project_id = project.entity_id();
    let root = service
        .read(cx)
        .root()
        .filter(|_| service.read(cx).is_owner(cx))
        .map(Path::to_path_buf);
    let current = for_project(project, cx);
    let Some(root) = root else {
        if current.is_some() {
            detach(project_id, cx);
            service.update(cx, |service, _| service.set_owner_side(None));
        }
        return;
    };
    let listed: Vec<String> = service
        .read(cx)
        .computers()
        .into_iter()
        .map(|computer| computer.name)
        .collect();
    let Some(folder) = real_folder(&root, project, cx) else {
        return;
    };
    let known = cx
        .default_global::<GlobalOwners>()
        .by_vault
        .get(&folder)
        .and_then(WeakEntity::upgrade);
    if let Some(current) = current
        && known.as_ref() == Some(&current)
    {
        current.read(cx).core.shared().listed = listed;
        return;
    }
    let owner = match known {
        Some(owner) => owner,
        None => {
            let fs = project.read(cx).fs().clone();
            let owner = cx.new(|cx| OwnerSync::new(root, fs, cx));
            cx.default_global::<GlobalOwners>()
                .by_vault
                .insert(folder, owner.downgrade());
            owner
        }
    };
    owner.update(cx, |owner, cx| {
        owner.core.shared().listed = listed;
        owner.add_project(project, cx);
    });
    let side = Side(owner.read(cx).core.clone());
    service.update(cx, |service, _| {
        service.set_owner_side(Some(Arc::new(side)))
    });
    // Whoever shows the computers looks at the service.
    let shown_by = service.downgrade();
    cx.observe(&owner, move |_, cx| {
        shown_by.update(cx, |_, cx| cx.notify()).ok();
    })
    .detach();
    let shown_by = service.downgrade();
    cx.subscribe(&owner, move |_, event: &ManualSyncFinished, cx| {
        shown_by.update(cx, |_, cx| cx.emit(event.clone())).ok();
    })
    .detach();
    cx.default_global::<GlobalOwners>()
        .by_project
        .insert(project_id, owner);
}

/// The folder `root` leads to. `None` until that is known; every service is
/// matched again then.
fn real_folder(root: &Path, project: &Entity<Project>, cx: &mut App) -> Option<PathBuf> {
    let folders = &mut cx.default_global::<GlobalOwners>().folders;
    if let Some(folder) = folders.get(root) {
        return folder.clone();
    }
    folders.insert(root.to_path_buf(), None);
    let fs = project.read(cx).fs().clone();
    let root = root.to_path_buf();
    cx.spawn(async move |cx| {
        let folder = vault_folder::real_folder(&fs, &root).await;
        cx.update(|cx| {
            cx.default_global::<GlobalOwners>()
                .folders
                .insert(root, Some(folder));
            // Several windows can wait for the same answer.
            for project in computer_service::projects(cx) {
                if let Some(service) = computer_service::service_for_project(&project, cx) {
                    match_service(&project, &service, cx);
                }
            }
        });
    })
    .detach();
    None
}

/// The owner's record of the project's vault, when other computers edit it.
pub fn for_project(project: &Entity<Project>, cx: &App) -> Option<Entity<OwnerSync>> {
    cx.try_global::<GlobalOwners>()?
        .by_project
        .get(&project.entity_id())
        .cloned()
}

// --- the record ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IndexRow {
    /// Missing for a deleted file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
    size: u64,
    number: u64,
    check: String,
}

/// `index.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Index {
    vault_id: String,
    epoch: u64,
    head: u64,
    /// The check value of `head`.
    check: String,
    files: BTreeMap<String, IndexRow>,
    /// How far each computer had come when it last called.
    #[serde(default)]
    positions: BTreeMap<String, u64>,
}

/// The first line of `changes.log`. It repeats the vault's id, without which
/// a lost index would make every computer a stranger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ChangesHeader {
    vault_id: String,
    epoch: u64,
    /// The number the lines start after, and its check value.
    after: u64,
    check: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ChangeLine {
    number: u64,
    check: String,
    at: DateTime<Utc>,
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
    size: u64,
}

struct Changes {
    header: ChangesHeader,
    lines: Vec<ChangeLine>,
    /// Something in the file could not be used, so it must be written anew
    /// before anything is added to it.
    is_damaged: bool,
}

impl Changes {
    /// Reads the lines that follow each other and carry the right check
    /// values, from the start on.
    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let header: ChangesHeader = serde_json::from_str(lines.next()?).ok()?;
        let mut changes = Self {
            header,
            lines: Vec::new(),
            is_damaged: !text.ends_with('\n'),
        };
        for line in lines {
            let (number, check) = changes.last();
            let next = number.checked_add(1);
            let Ok(line) = serde_json::from_str::<ChangeLine>(line) else {
                changes.is_damaged = true;
                break;
            };
            if Some(line.number) != next
                || line.check != check_value(check, &line.path, line.hash.as_deref(), line.number)
            {
                changes.is_damaged = true;
                break;
            }
            changes.lines.push(line);
        }
        Some(changes)
    }

    fn last(&self) -> (u64, &str) {
        self.lines
            .last()
            .map(|line| (line.number, line.check.as_str()))
            .unwrap_or((self.header.after, &self.header.check))
    }

    fn check_of(&self, number: u64) -> Option<&str> {
        if number == self.header.after {
            return Some(&self.header.check);
        }
        let position = number.checked_sub(self.header.after)?.checked_sub(1)?;
        self.lines
            .get(usize::try_from(position).ok()?)
            .map(|line| line.check.as_str())
    }

    fn to_text(&self) -> Result<String> {
        let mut text = serde_json::to_string(&self.header)?;
        text.push('\n');
        for line in &self.lines {
            text.push_str(&serde_json::to_string(line)?);
            text.push('\n');
        }
        Ok(text)
    }

    /// Drops the lines made before `cutoff` with a number up to `through`.
    fn drop_old(&mut self, cutoff: DateTime<Utc>, through: u64) -> bool {
        let count = self
            .lines
            .iter()
            .take_while(|line| line.at < cutoff && line.number <= through)
            .count();
        let Some(last) = self.lines.drain(..count).next_back() else {
            return false;
        };
        self.header.after = last.number;
        self.header.check = last.check;
        true
    }
}

fn random_text() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

/// Puts what is left of the two files together. The last value is whether the
/// log has to be written anew.
fn restore(index: Option<Index>, changes: Option<Changes>) -> (Index, Changes, bool) {
    let fresh_log = |index: &Index| Changes {
        header: ChangesHeader {
            vault_id: index.vault_id.clone(),
            epoch: index.epoch,
            after: index.head,
            check: index.check.clone(),
        },
        lines: Vec::new(),
        is_damaged: false,
    };
    let Some(mut index) = index else {
        // The numbers go on, and the random check value tells every computer
        // that the record it followed is gone (§7.6).
        let index = Index {
            vault_id: changes
                .as_ref()
                .map_or_else(random_text, |changes| changes.header.vault_id.clone()),
            epoch: changes.as_ref().map_or(1, |changes| changes.header.epoch),
            head: changes.as_ref().map_or(0, |changes| changes.last().0),
            check: random_text(),
            ..Default::default()
        };
        let changes = fresh_log(&index);
        return (index, changes, true);
    };
    let changes = changes.filter(|changes| {
        changes.header.vault_id == index.vault_id
            && changes.header.epoch == index.epoch
            && changes.check_of(index.head) == Some(index.check.as_str())
    });
    let Some(mut changes) = changes else {
        let changes = fresh_log(&index);
        return (index, changes, true);
    };
    for line in &changes.lines {
        if line.number <= index.head {
            continue;
        }
        index.files.insert(
            line.path.clone(),
            IndexRow {
                hash: line.hash.clone(),
                size: line.size,
                number: line.number,
                check: line.check.clone(),
            },
        );
    }
    let (head, check) = changes.last();
    index.head = head;
    index.check = check.to_string();
    let is_damaged = std::mem::take(&mut changes.is_damaged);
    (index, changes, is_damaged)
}

// --- what the foreground and the connections share ---

#[derive(Default)]
struct Shared {
    /// The files were read and compared with the folder.
    is_ready: bool,
    index: Index,
    changes: Option<Changes>,
    links: Vec<Link>,
    listed: Vec<String>,
    /// Why the last try of another computer to change a file failed, and when
    /// that was, by path.
    failed_changes: BTreeMap<String, (Instant, String)>,
    /// Why the files couldn't be read or written down, until that goes well.
    record_failure: Option<String>,
    /// The files that `record_failure` is about.
    unrecorded: BTreeSet<String>,
    /// Files outside the vault's own that are handed over, by their hashes.
    handed: HashMap<String, PathBuf>,
}

/// What only the holder of the turn uses.
#[derive(Default)]
struct Files {
    applied: Option<AppliedLogFile>,
    /// Time and size of each file when it was last hashed.
    seen: HashMap<String, (MTime, u64)>,
    /// An addition to `changes.log` failed and may have left half a line.
    rewrite_changes: bool,
}

struct Core {
    folder: VaultFolder,
    executor: BackgroundExecutor,
    shared: Mutex<Shared>,
    files: Arc<AsyncMutex<Files>>,
    requests: mpsc::UnboundedSender<Request>,
    save_index: mpsc::UnboundedSender<()>,
    /// Has whoever shows the owner's state look again.
    show: mpsc::UnboundedSender<()>,
}

struct Request {
    computer: String,
    asked: Asked,
}

enum Asked {
    Put(PutChange, oneshot::Sender<PutAnswer>),
    PutContent(PutChange, PathBuf, oneshot::Sender<ChangeResult>),
    Delete(DeleteChange, oneshot::Sender<ChangeResult>),
    /// The computer finished reconciling, with this many second versions.
    Reconciled(u64),
}

impl Core {
    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn path(&self, path: &str) -> PathBuf {
        self.folder.path(path)
    }

    /// Keeps why the change of the file at `path` failed, or forgets it when
    /// the change was answered.
    fn change_went(&self, path: &str, failure: Option<String>) {
        let mut shared = self.shared();
        let before = match failure {
            Some(failure) => {
                let failure = (self.executor.now(), failure);
                shared.failed_changes.insert(path.to_string(), failure)
            }
            None => shared.failed_changes.remove(path),
        };
        let is_same = before.map(|(_, sentence)| sentence).as_ref()
            == shared
                .failed_changes
                .get(path)
                .map(|(_, sentence)| sentence);
        drop(shared);
        if !is_same {
            self.show.unbounded_send(()).ok();
        }
    }

    /// A computer tries again every minute. One that no longer does has dropped
    /// the change or is gone.
    fn forget_old_failures(&self) {
        let now = self.executor.now();
        let mut shared = self.shared();
        let count = shared.failed_changes.len();
        shared
            .failed_changes
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < LOOK_AGAIN);
        let is_changed = shared.failed_changes.len() != count;
        drop(shared);
        if is_changed {
            self.show.unbounded_send(()).ok();
        }
    }

    /// Keeps why `paths` couldn't be recorded, until each of them was.
    fn record_went(&self, paths: &[String], outcome: &Result<()>) {
        let failure = outcome.as_ref().err().map(|error| {
            format!(
                "The vault's files couldn't be read or recorded for the other computers: {error:#}"
            )
        });
        let mut shared = self.shared();
        if failure.is_some() {
            shared.unrecorded.extend(paths.iter().cloned());
        } else {
            for path in paths {
                shared.unrecorded.remove(path);
            }
            // That one file was recorded says nothing about the others.
            if !shared.unrecorded.is_empty() {
                return;
            }
        }
        if failure == shared.record_failure {
            return;
        }
        shared.record_failure = failure;
        drop(shared);
        self.show.unbounded_send(()).ok();
    }

    /// The paths whose file may differ from the record.
    async fn differences(&self, seen: &HashMap<String, (MTime, u64)>) -> Result<Vec<String>> {
        self.folder.check_is_there().await?;
        let listing = self.folder.list("").await?;
        let mut paths: Vec<String> = listing
            .files
            .iter()
            .filter(|(path, stamp)| seen.get(*path) != Some(*stamp))
            .map(|(path, _)| path.clone())
            .collect();
        let shared = self.shared();
        for (path, row) in &shared.index.files {
            if row.hash.is_some() && !listing.files.contains_key(path) && !listing.is_unlisted(path)
            {
                paths.push(path.clone());
            }
        }
        paths.sort();
        Ok(paths)
    }

    /// The paths to look at after an event about `path`: itself, or every
    /// file that is or was in the folder there.
    async fn expand(&self, path: &str) -> Vec<String> {
        let mut paths = vec![path.to_string()];
        if let Ok(Some(metadata)) = self.folder.fs.metadata(&self.path(path)).await
            && metadata.is_dir
            && !metadata.is_symlink
            && let Ok(listing) = self.folder.list(path).await
        {
            paths.extend(listing.files.into_keys());
        }
        let shared = self.shared();
        paths.extend(
            shared
                .index
                .files
                .range(format!("{path}/")..)
                .map(|(other, _)| other)
                .take_while(|other| is_within(other, path))
                .cloned(),
        );
        paths
    }

    async fn write_index(&self) -> Result<()> {
        let text = {
            let shared = self.shared();
            if shared.changes.is_none() {
                return Ok(());
            }
            serde_json::to_string(&shared.index)?
        };
        self.folder
            .fs
            .atomic_write(self.path(INDEX_FILE), text)
            .await
    }

    async fn write_changes(&self) -> Result<()> {
        let text = match &self.shared().changes {
            Some(changes) => changes.to_text()?,
            None => return Ok(()),
        };
        self.folder
            .fs
            .atomic_write_durably(self.path(CHANGES_FILE), text)
            .await
    }

    async fn read(&self, path: &str) -> Result<Option<String>> {
        let path = self.path(path);
        if !self.folder.fs.is_file(&path).await {
            return Ok(None);
        }
        let bytes = self.folder.fs.load_bytes(&path).await?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// Reads the record and gives every file that changed since a new number.
    async fn load(self: &Arc<Self>, files: &mut Files) -> Result<()> {
        self.folder
            .fs
            .create_dir(&self.path(".thock/sync"))
            .await
            .context("making the sync folder")?;
        let index = self.read(INDEX_FILE).await?.and_then(|text| {
            serde_json::from_str::<Index>(&text)
                .with_context(|| format!("{INDEX_FILE} can't be used and is made again"))
                .log_err()
        });
        let changes = self
            .read(CHANGES_FILE)
            .await?
            .and_then(|text| Changes::parse(&text));
        let (index, changes, rewrite) = restore(index, changes);
        {
            let mut shared = self.shared();
            shared.index = index;
            shared.changes = Some(changes);
        }
        if rewrite {
            self.write_changes().await?;
        }
        files.rewrite_changes = false;
        files.seen.clear();
        files.applied = Some(AppliedLogFile::load(&self.folder.fs, &self.folder.root).await?);
        let paths = self.differences(&files.seen).await?;
        self.record(files, paths).await?;
        self.write_index().await?;
        self.shared().is_ready = true;
        Ok(())
    }

    /// Gives each of `paths` that no longer is what the record says a new
    /// number, and tells every connected computer.
    async fn record(self: &Arc<Self>, files: &mut Files, paths: Vec<String>) -> Result<()> {
        let recorded = self.try_record(files, paths.clone()).await;
        if recorded.is_err() {
            // The next look at the folder must not skip what was left out.
            for path in &paths {
                files.seen.remove(path);
            }
        }
        self.record_went(&paths, &recorded);
        recorded
    }

    /// Whether a file is something else than the record says.
    fn differs(&self, path: &str, state: &Found) -> bool {
        let hash = match state {
            Found::File { hash, .. } => Some(hash),
            Found::Missing => None,
            Found::Unknown => return false,
        };
        let shared = self.shared();
        shared
            .index
            .files
            .get(path)
            .and_then(|row| row.hash.as_ref())
            != hash
    }

    async fn try_record(self: &Arc<Self>, files: &mut Files, paths: Vec<String>) -> Result<()> {
        let paths: BTreeSet<String> = paths.into_iter().filter(|path| travels(path)).collect();
        if paths.is_empty() {
            return Ok(());
        }
        // The first record is of files that were there before, and flushing each
        // would take long in a large vault.
        let is_first = {
            let shared = self.shared();
            !shared.is_ready && shared.index.files.is_empty()
        };
        let core = self.clone();
        let found = self
            .executor
            .spawn(async move {
                let mut found = Vec::new();
                for path in paths {
                    let state = core.folder.look(&path).await;
                    // An editor's save isn't on the disk yet. After a power cut
                    // the older text would differ from the record, and pass for
                    // a new edit.
                    if !is_first && core.differs(&path, &state) {
                        let place = core.path(&path);
                        let flushed = core.folder.fs.sync_to_disk(&place).await;
                        flushed.with_context(|| format!("flushing {path}"))?;
                    }
                    found.push((path, state));
                }
                anyhow::Ok(found)
            })
            .await?;

        let at = Utc::now();
        let mut lines = Vec::new();
        {
            let shared = self.shared();
            let (mut head, mut check) = (shared.index.head, shared.index.check.clone());
            for (path, state) in found {
                let (hash, size) = match state {
                    Found::File { hash, size, mtime } => {
                        files.seen.insert(path.clone(), (mtime, size));
                        (Some(hash), size)
                    }
                    Found::Missing => {
                        files.seen.remove(&path);
                        (None, 0)
                    }
                    Found::Unknown => continue,
                };
                let known = shared.index.files.get(&path);
                if known.and_then(|row| row.hash.as_ref()) == hash.as_ref() {
                    continue;
                }
                head = head
                    .checked_add(1)
                    .context("the record has no numbers left")?;
                check = check_value(&check, &path, hash.as_deref(), head);
                lines.push(ChangeLine {
                    number: head,
                    check: check.clone(),
                    at,
                    path,
                    hash,
                    size,
                });
            }
        }
        if lines.is_empty() {
            return Ok(());
        }

        if files.rewrite_changes {
            self.write_changes().await?;
            files.rewrite_changes = false;
        }
        let mut text = String::new();
        for line in &lines {
            text.push_str(&serde_json::to_string(line)?);
            text.push('\n');
        }
        let added = self
            .folder
            .fs
            .append_durably(&self.path(CHANGES_FILE), text.as_bytes())
            .await
            .with_context(|| format!("writing {CHANGES_FILE}"));
        files.rewrite_changes = added.is_err();
        added?;

        let mut shared = self.shared();
        shared.links.retain(Link::is_open);
        for line in lines {
            let row = Row {
                path: line.path.clone(),
                hash: line.hash.clone(),
                number: line.number,
            };
            for link in &shared.links {
                link.send_row(
                    row.clone(),
                    line.size,
                    line.check.clone(),
                    Some(self.path(&line.path)),
                );
            }
            shared.index.head = line.number;
            shared.index.check = line.check.clone();
            shared.index.files.insert(
                line.path.clone(),
                IndexRow {
                    hash: line.hash.clone(),
                    size: line.size,
                    number: line.number,
                    check: line.check.clone(),
                },
            );
            if let Some(changes) = &mut shared.changes {
                changes.lines.push(line);
            }
        }
        drop(shared);
        self.save_index.unbounded_send(()).ok();
        Ok(())
    }

    /// The daily tidying of the two logs.
    async fn drop_old(&self, files: &mut Files, now: DateTime<Utc>) -> Result<()> {
        if let Some(applied) = &mut files.applied {
            applied.drop_old(now).await?;
        }
        let is_changed = {
            let mut shared = self.shared();
            let Shared {
                index,
                changes,
                listed,
                ..
            } = &mut *shared;
            index.positions.retain(|name, _| listed.contains(name));
            // A computer that has not said how far it is may need every line.
            let through = listed
                .iter()
                .map(|name| index.positions.get(name).copied().unwrap_or(0))
                .min()
                .unwrap_or(0);
            changes.as_mut().is_some_and(|changes| {
                changes.drop_old(now - TimeDelta::days(CHANGES_DAYS), through)
            })
        };
        if is_changed {
            self.write_changes().await?;
        }
        Ok(())
    }

    /// The file's row, for a result.
    fn row(&self, path: &str) -> Option<Row> {
        let shared = self.shared();
        let row = shared.index.files.get(path)?;
        Some(Row {
            path: path.to_string(),
            hash: row.hash.clone(),
            number: row.number,
        })
    }

    fn result(&self, id: &str, path: &str, outcome: ChangeOutcome) -> ChangeResult {
        ChangeResult {
            id: id.to_string(),
            outcome,
            second_version: None,
            number: self.row(path).map_or(0, |row| row.number),
            sentence: None,
            row: None,
        }
    }

    /// Why no file may be written at `path`, if that is so. The path comes
    /// from another computer.
    async fn refusal(&self, path: &str) -> Result<Option<String>> {
        Ok(self.folder.blocked(path).await?.map(|blocked| {
            match blocked {
                Blocked::NotAPath => {
                    "The vault can't have a file with this name or in this folder."
                }
                Blocked::LeadsOut => "This leads out of the vault on the computer that owns it.",
                Blocked::IsAFolder => "The vault has a folder with this name.",
                Blocked::UnderAFile => "The vault has a file where this one's folder would be.",
            }
            .to_string()
        }))
    }

    /// Why another computer may not change or delete the file at `path`, if
    /// that is so.
    async fn change_refusal(&self, path: &str) -> Result<Option<String>> {
        if only_the_owner_writes(path) {
            let sentence = "Only the computer that owns the vault changes this file.";
            return Ok(Some(sentence.to_string()));
        }
        self.refusal(path).await
    }

    /// The hashes a decision about `change` can ask for, as they are now.
    async fn hashes_for(
        &self,
        change: &PutChange,
        sender: &str,
        log: &AppliedLog,
    ) -> HashMap<String, Option<String>> {
        let mut hashes = HashMap::new();
        let recorded: Vec<String> = log
            .second_version_paths(&change.path)
            .into_iter()
            .map(str::to_string)
            .collect();
        for path in recorded {
            let hash = self.hash_or_unknown(&path).await;
            hashes.insert(path, hash);
        }
        for name in second_version_names(&change.path, sender, change.made_at) {
            let hash = self.hash_or_unknown(&name).await;
            let is_usable = hash
                .as_deref()
                .is_none_or(|hash| hash == change.content_hash);
            hashes.insert(name, hash);
            if is_usable {
                break;
            }
        }
        hashes
    }

    /// `None` only when nothing is there.
    async fn hash_or_unknown(&self, path: &str) -> Option<String> {
        match self.folder.look(path).await {
            Found::File { hash, .. } => Some(hash),
            Found::Missing => match self.folder.fs.metadata(&self.path(path)).await {
                Ok(None) => None,
                _ => Some("not a file".to_string()),
            },
            Found::Unknown => Some("unknown".to_string()),
        }
    }
}

// --- the connections ---

struct Side(Arc<Core>);

impl OwnerSide for Side {
    fn record(&self, have_through: u64) -> BoxFuture<'static, Result<OwnerRecord>> {
        let shared = self.0.shared();
        let record = if shared.is_ready {
            Ok(OwnerRecord {
                vault_id: shared.index.vault_id.clone(),
                epoch: shared.index.epoch,
                head: shared.index.head,
                check: shared
                    .changes
                    .as_ref()
                    .and_then(|changes| changes.check_of(have_through))
                    .map(str::to_string),
            })
        } else {
            Err(anyhow::anyhow!("the vault is still being read"))
        };
        futures::future::ready(record).boxed()
    }

    fn connected(
        &self,
        computer: String,
        standing: Standing,
        continues: bool,
        link: Link,
    ) -> Arc<dyn LinkHandler> {
        let core = self.0.clone();
        {
            // Rows of later changes wait for this lock, so they follow
            // `caught_up` and none is missed.
            let mut shared = core.shared();
            let mut rows: Vec<(&String, &IndexRow)> = shared
                .index
                .files
                .iter()
                .filter(|(_, row)| !continues || row.number > standing.position.number)
                .collect();
            rows.sort_by_key(|(_, row)| row.number);
            for (path, row) in rows {
                let message = Row {
                    path: path.clone(),
                    hash: row.hash.clone(),
                    number: row.number,
                };
                link.send_row(message, row.size, row.check.clone(), None);
            }
            link.send(Message::CaughtUp {
                number: shared.index.head,
            });
            if continues {
                shared
                    .index
                    .positions
                    .insert(computer.clone(), standing.position.number);
            } else {
                shared.index.positions.remove(&computer);
            }
            shared.links.retain(Link::is_open);
            shared.links.push(link);
        }
        core.save_index.unbounded_send(()).ok();
        Arc::new(Handler { core, computer })
    }
}

/// Hands what one computer sends to the foreground, where the notes' editors
/// are.
struct Handler {
    core: Arc<Core>,
    computer: String,
}

impl Handler {
    fn ask<T: Send + 'static>(
        &self,
        asked: impl FnOnce(oneshot::Sender<T>) -> Asked,
        otherwise: T,
    ) -> BoxFuture<'static, T> {
        let (sender, answer) = oneshot::channel();
        let request = Request {
            computer: self.computer.clone(),
            asked: asked(sender),
        };
        let sent = self.core.requests.unbounded_send(request);
        async move {
            match sent {
                Ok(()) => answer.await.unwrap_or(otherwise),
                Err(_) => otherwise,
            }
        }
        .boxed()
    }
}

/// The vault was closed. The computer sends the change again later.
fn not_now(id: &str) -> ChangeResult {
    ChangeResult {
        id: id.to_string(),
        outcome: ChangeOutcome::Busy,
        second_version: None,
        number: 0,
        sentence: None,
        row: None,
    }
}

impl LinkHandler for Handler {
    fn open_content(&self, path: String, hash: String) -> BoxFuture<'static, Option<PathBuf>> {
        let shared = self.core.shared();
        if let Some(file) = shared.handed.get(&hash).cloned() {
            return futures::future::ready(Some(file)).boxed();
        }
        let has_it = |row: &IndexRow| row.hash.as_deref() == Some(hash.as_str());
        let path = if shared.index.files.get(&path).is_some_and(has_it) {
            Some(path)
        } else {
            shared
                .index
                .files
                .iter()
                .find(|(_, row)| has_it(row))
                .map(|(path, _)| path.clone())
        };
        drop(shared);
        let core = self.core.clone();
        async move {
            let path = path?;
            // A folder may have become a link since the file was recorded.
            match core.refusal(&path).await {
                Ok(None) => Some(core.path(&path)),
                _ => None,
            }
        }
        .boxed()
    }

    fn put(&self, change: PutChange, _size: u64) -> BoxFuture<'static, PutAnswer> {
        let otherwise = PutAnswer::Result(not_now(&change.id));
        self.ask(|answer| Asked::Put(change, answer), otherwise)
    }

    fn put_content(&self, change: PutChange, file: PathBuf) -> BoxFuture<'static, ChangeResult> {
        let otherwise = not_now(&change.id);
        self.ask(|answer| Asked::PutContent(change, file, answer), otherwise)
    }

    fn delete(&self, change: DeleteChange) -> BoxFuture<'static, ChangeResult> {
        let otherwise = not_now(&change.id);
        self.ask(|answer| Asked::Delete(change, answer), otherwise)
    }

    fn event(&self, event: LinkEvent) {
        if let LinkEvent::Reconciled { second_versions } = event {
            let request = Request {
                computer: self.computer.clone(),
                asked: Asked::Reconciled(second_versions),
            };
            // Fails only when the vault was closed.
            self.core.requests.unbounded_send(request).ok();
        }
    }
}

// --- the turn ---

/// The right to change files of the vault for sync. One at a time.
pub(crate) struct Turn {
    core: Arc<Core>,
    files: OwnedMutexGuard<Files>,
}

/// Waits for the turn. `None` when no other computer edits the vault, and the
/// caller then does what it always did.
pub(crate) async fn take_turn(project: &Entity<Project>, cx: &mut AsyncApp) -> Option<Turn> {
    let core = cx.update(|cx| Some(for_project(project, cx)?.read(cx).core.clone()))?;
    Turn::take(core).await
}

impl Turn {
    async fn take(core: Arc<Core>) -> Option<Self> {
        let files = core.files.clone().lock_owned().await;
        // The record could not be read. It is tried again, and finds out by
        // itself what changes until then.
        files.applied.as_ref()?;
        Some(Self { core, files })
    }

    fn applied(&self) -> Result<&AppliedLog> {
        let applied = self.files.applied.as_ref();
        Ok(applied.context("the log of changes isn't read")?.log())
    }

    /// Records what is about to be done, before it is.
    pub(crate) async fn append(&mut self, record: AppliedRecord) -> Result<()> {
        let applied = self.files.applied.as_mut();
        applied
            .context("the log of changes isn't read")?
            .append(record)
            .await
    }

    /// Records what the files at `paths` are now and tells every connected
    /// computer.
    pub(crate) async fn record(&mut self, paths: Vec<String>) -> Result<()> {
        self.core.record(&mut self.files, paths).await
    }
}

// --- the owner's jobs ---

/// What became of an edit one of the owner's jobs wanted to make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub(crate) enum FileEdit {
    /// No other computer edits the vault: the job writes as it always did.
    NotShared,
    /// The job had nothing to change.
    Unchanged,
    Written,
    /// The file changed under the edit. Nothing was written.
    Changed,
    /// The note is open with unsaved text: edit the open note instead, which
    /// is then an ordinary edit.
    Unsaved,
}

/// How a job's edit is recorded, so that it can be made again on top of a
/// computer's change that was made without it (§8.4).
pub(crate) enum SmallEdit<'a> {
    /// As the write that makes it, if there is one. With the names the
    /// heading of the section the job keeps can have, if it keeps one.
    InSection(Vec<&'a str>),
    As(&'a Write),
}

/// How often [`edit_file`] is tried when something else keeps changing it.
const EDIT_ATTEMPTS: usize = 5;

/// Makes a job's edit of the file at the absolute `path` in the vault's turn.
/// `edit` gets the text, or `None` when there is no file, and returns the new
/// one, or `None` to leave it alone. It is called again when the file changed
/// meanwhile.
pub(crate) async fn edit_file(
    project: &Entity<Project>,
    path: &Path,
    small: SmallEdit<'_>,
    mut edit: impl FnMut(Option<&str>) -> Option<String>,
    cx: &mut AsyncApp,
) -> Result<FileEdit> {
    for _ in 0..EDIT_ATTEMPTS {
        let outcome = edit_file_once(project, path, &small, &mut edit, cx).await?;
        if outcome != FileEdit::Changed {
            return Ok(outcome);
        }
    }
    anyhow::bail!("{} kept changing", path.display())
}

/// [`edit_file`], once.
pub(crate) async fn edit_file_once(
    project: &Entity<Project>,
    path: &Path,
    small: &SmallEdit<'_>,
    edit: impl FnOnce(Option<&str>) -> Option<String>,
    cx: &mut AsyncApp,
) -> Result<FileEdit> {
    let Some(mut turn) = take_turn(project, cx).await else {
        return Ok(FileEdit::NotShared);
    };
    let Some(note) = relative(&turn.core.folder.root, path) else {
        return Ok(FileEdit::NotShared);
    };
    if cx.update(|cx| has_unsaved_text(project, path, cx)) {
        return Ok(FileEdit::Unsaved);
    }
    let fs = turn.core.folder.fs.clone();
    let before = if fs.is_file(path).await {
        Some(fs.load(path).await?)
    } else {
        None
    };
    let Some(after) = edit(before.as_deref()).filter(|after| before.as_ref() != Some(after)) else {
        return Ok(FileEdit::Unchanged);
    };
    let before_hash = before.as_ref().map(|text| content_hash(text.as_bytes()));
    let write = match small {
        SmallEdit::As(write) => Some((*write).clone()),
        SmallEdit::InSection(names) => before.as_deref().and_then(|before| {
            let names = names.iter().map(|name| Some(*name));
            std::iter::once(None)
                .chain(names)
                .find_map(|name| small_write_between(&note, name, before, &after))
        }),
    };
    if let Some(write) = write {
        turn.append(AppliedRecord::SmallWrite(SmallWriteRecord {
            at: Utc::now(),
            path: note.clone(),
            before: before_hash.clone(),
            after: content_hash(after.as_bytes()),
            write,
        }))
        .await?;
    }
    let change = FileChange::Write(after.into_bytes());
    Ok(
        match change_file(project, path, before_hash.as_deref(), change, cx).await? {
            FileChangeOutcome::Done => {
                turn.record(vec![note]).await.log_err();
                FileEdit::Written
            }
            FileChangeOutcome::Busy => FileEdit::Unsaved,
            FileChangeOutcome::Unexpected => FileEdit::Changed,
        },
    )
}

/// Whether a job should read the note at `path` from the disk and not from an
/// open editor: with other computers its edit is a change of the file, unless
/// the editor holds unsaved text.
pub(crate) fn edits_the_file(project: &Entity<Project>, path: &Path, cx: &App) -> bool {
    for_project(project, cx).is_some() && !has_unsaved_text(project, path, cx)
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let path = path.strip_prefix(root).ok()?;
    let segments: Option<Vec<&str>> = path.iter().map(|segment| segment.to_str()).collect();
    segments
        .map(|segments| segments.join("/"))
        .filter(|path| travels(path))
}

// --- applying ---

impl EventEmitter<ManualSyncFinished> for OwnerSync {}

/// This vault's files on its owner were restored or rebuilt, and an editing
/// computer has been brought back in step since (§8.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restored {
    pub at: DateTime<Utc>,
    pub second_versions: u64,
}

impl Restored {
    /// Whether the status still tells of it.
    pub fn is_recent(&self, now: DateTime<Utc>) -> bool {
        now - self.at < TimeDelta::days(1)
    }

    fn sentence(&self, place: &str) -> String {
        let made = match self.second_versions {
            0 => "No note needed a second version".to_string(),
            1 => "1 note has a second version beside it".to_string(),
            count => format!("{count} notes have a second version beside them"),
        };
        format!("The files on {place} were restored or rebuilt. {made}")
    }

    pub fn on_the_owner(&self) -> String {
        self.sentence("this computer")
    }

    pub fn on_a_copy(&self, owner: &str) -> String {
        self.sentence(owner)
    }
}

/// The record a copy starts with when it becomes a vault of its own (§11.3):
/// the same vault, whose other computers must be connected again.
pub(crate) async fn start_record(
    fs: &Arc<dyn Fs>,
    root: &Path,
    vault_id: String,
    epoch: u64,
) -> Result<()> {
    let options = fs::RemoveOptions {
        recursive: false,
        ignore_if_not_exists: true,
    };
    // One from a time when this computer was the owner tells of other changes.
    fs.remove_file(&root.join(INDEX_FILE), options).await?;
    let mut header = serde_json::to_string(&ChangesHeader {
        vault_id,
        epoch,
        after: 0,
        check: random_text(),
    })?;
    header.push('\n');
    fs.atomic_write_durably(root.join(CHANGES_FILE), header)
        .await
}

/// The id of the vault this computer's record is about, if it has one.
pub(crate) async fn recorded_vault_id(fs: &Arc<dyn Fs>, root: &Path) -> Result<Option<String>> {
    for file in [INDEX_FILE, CHANGES_FILE] {
        let path = root.join(file);
        if !fs.is_file(&path).await {
            continue;
        }
        if let Some(id) = vault_id_in(&fs.load(&path).await?) {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// The vault id in the text of [`INDEX_FILE`] or [`CHANGES_FILE`].
pub(crate) fn vault_id_in(record: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Id {
        vault_id: String,
    }
    // The index is one line, and the first of the log is its header.
    let line = record.lines().next()?;
    serde_json::from_str::<Id>(line).ok().map(|id| id.vault_id)
}

/// The record as the next owner gets it (§11.1 stage 3): this one's, with the
/// next epoch in it.
pub(crate) struct Snapshot {
    pub index: String,
    pub changes: String,
    pub applied: Vec<u8>,
    pub vault_id: String,
    pub epoch: u64,
}

impl Snapshot {
    async fn take(core: Arc<Core>) -> Result<Self> {
        let mut turn = Turn::take(core.clone())
            .await
            .context("the vault is still being read")?;
        let paths = core.differences(&turn.files.seen).await?;
        turn.record(paths).await?;
        let path = core.path(APPLIED_LOG_FILE);
        let applied = if core.folder.fs.is_file(&path).await {
            core.folder.fs.load_bytes(&path).await?
        } else {
            Vec::new()
        };
        let shared = core.shared();
        let epoch = shared.index.epoch + 1;
        let index = Index {
            epoch,
            ..shared.index.clone()
        };
        let changes = shared.changes.as_ref().context("the record isn't read")?;
        let mut changes = Changes {
            header: changes.header.clone(),
            lines: changes.lines.clone(),
            is_damaged: false,
        };
        changes.header.epoch = epoch;
        Ok(Self {
            index: serde_json::to_string(&index)?,
            changes: changes.to_text()?,
            applied,
            vault_id: index.vault_id,
            epoch,
        })
    }
}

/// What an index that was offered says.
pub(crate) struct OfferedIndex {
    pub vault_id: String,
    pub epoch: u64,
    /// The hash of each file, or `None` for one that was deleted.
    pub files: BTreeMap<String, Option<String>>,
    pub position: Position,
}

impl OfferedIndex {
    pub fn parse(index: &str) -> Result<Self> {
        let index: Index = serde_json::from_str(index).context("reading the offered index")?;
        Ok(Self {
            vault_id: index.vault_id,
            epoch: index.epoch,
            position: Position {
                number: index.head,
                check: index.check,
            },
            files: index
                .files
                .into_iter()
                .map(|(path, row)| (path, row.hash))
                .collect(),
        })
    }

    /// Whether `changes` is the log of this index, up to its last change.
    pub fn check_log(&self, changes: &str) -> Result<()> {
        let changes = Changes::parse(changes).context("the offered log can't be read")?;
        ensure!(
            !changes.is_damaged
                && changes.header.vault_id == self.vault_id
                && changes.header.epoch == self.epoch
                && changes.last() == (self.position.number, self.position.check.as_str()),
            "the offered log isn't that of the offered index"
        );
        Ok(())
    }
}

pub struct OwnerSync {
    core: Arc<Core>,
    /// The vault's folder as the project names it.
    opened_as: PathBuf,
    projects: Vec<WeakEntity<Project>>,
    changed_paths: mpsc::UnboundedSender<String>,
    /// The notes with unsaved text that a change waits for.
    waiting_for: BTreeMap<u64, String>,
    waits: u64,
    last_heard: HashMap<String, Instant>,
    restore_point_due: HashSet<String>,
    /// By the computer that found out.
    restored: BTreeMap<String, Restored>,
    #[cfg(test)]
    restore_points: usize,
    _tasks: Vec<Task<()>>,
}

impl OwnerSync {
    fn new(root: PathBuf, fs: Arc<dyn Fs>, cx: &mut Context<Self>) -> Self {
        let (requests, received) = mpsc::unbounded();
        let (save_index, to_save) = mpsc::unbounded();
        let (changed_paths, changed) = mpsc::unbounded();
        let (show, mut to_show) = mpsc::unbounded();
        let core = Arc::new(Core {
            folder: VaultFolder {
                fs,
                root: root.clone(),
            },
            executor: cx.background_executor().clone(),
            shared: Mutex::default(),
            files: Arc::default(),
            requests,
            save_index,
            show,
        });
        // Taken before anyone else can ask for it: nothing is changed until
        // the record is read.
        let first_turn = core.files.try_lock_owned();
        let tasks = vec![
            Self::answer_requests(received, cx),
            cx.background_spawn(keep_index(core.clone(), to_save)),
            cx.background_spawn(follow_folder(core.clone(), first_turn, changed)),
            cx.spawn(async move |this, cx| {
                while let Some(()) = to_show.next().await {
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }),
        ];
        Self {
            core,
            opened_as: root,
            projects: Vec::new(),
            changed_paths,
            waiting_for: BTreeMap::new(),
            waits: 0,
            last_heard: HashMap::new(),
            restore_point_due: HashSet::new(),
            restored: BTreeMap::new(),
            #[cfg(test)]
            restore_points: 0,
            _tasks: tasks,
        }
    }

    fn add_project(&mut self, project: &Entity<Project>, cx: &mut Context<Self>) {
        self.projects.retain(|known| known.upgrade().is_some());
        // Told apart by an empty path, a look at the whole folder.
        self.changed_paths.unbounded_send(String::new()).ok();
        if self.projects.contains(&project.downgrade()) {
            return;
        }
        self.projects.push(project.downgrade());
        cx.subscribe(project, |this, project, event, cx| {
            let project::Event::WorktreeUpdatedEntries(id, changes) = event else {
                return;
            };
            let is_vault = project
                .read(cx)
                .worktree_for_id(*id, cx)
                .is_some_and(|worktree| *worktree.read(cx).abs_path() == *this.opened_as);
            if !is_vault {
                return;
            }
            for (path, _, _) in changes.iter() {
                let path = path.as_unix_str();
                if travels(path) {
                    this.changed_paths.unbounded_send(path.to_string()).ok();
                }
            }
        })
        .detach();
    }

    pub(crate) fn vault_id(&self) -> String {
        self.core.shared().index.vault_id.clone()
    }

    /// The record as it is at this moment, with every file as it is now.
    pub(crate) fn snapshot(&self, cx: &App) -> Task<Result<Snapshot>> {
        cx.background_spawn(Snapshot::take(self.core.clone()))
    }

    /// Lets the other computers get `files`, by their hashes, beside those of
    /// the vault. What was handed out before no longer is.
    pub(crate) fn hand_out(&self, files: HashMap<String, PathBuf>) {
        self.core.shared().handed = files;
    }

    /// How often the vault changed owners or was rebuilt.
    pub fn epoch(&self) -> u64 {
        self.core.shared().index.epoch
    }

    /// What a restored or rebuilt record led to lately (§8.7), over every
    /// computer.
    pub fn restored(&self, now: DateTime<Utc>) -> Option<Restored> {
        let recent = self.restored.values().filter(|one| one.is_recent(now));
        recent.cloned().reduce(|sum, one| Restored {
            at: sum.at.max(one.at),
            second_versions: sum.second_versions.saturating_add(one.second_versions),
        })
    }

    /// The note with unsaved text that another computer's change waits for.
    pub fn waiting_for(&self) -> Option<&str> {
        self.waiting_for.values().next().map(String::as_str)
    }

    /// The sentence about what went wrong last and hasn't gone well since.
    pub fn failure(&self) -> Option<String> {
        let shared = self.core.shared();
        let last_change = shared.failed_changes.values().max_by_key(|(at, _)| *at);
        last_change
            .map(|(_, sentence)| sentence.clone())
            .or_else(|| shared.record_failure.clone())
    }

    /// The project whose editor has the file, or any.
    fn project_with(&self, path: &Path, cx: &App) -> Option<Entity<Project>> {
        let projects: Vec<Entity<Project>> = self
            .projects
            .iter()
            .filter_map(WeakEntity::upgrade)
            .collect();
        projects
            .iter()
            .find(|project| has_unsaved_text(project, path, cx))
            .or_else(|| {
                projects
                    .iter()
                    .find(|project| open_buffer(project, path, cx).is_some())
            })
            .or_else(|| projects.first())
            .cloned()
    }

    fn answer_requests(
        mut received: mpsc::UnboundedReceiver<Request>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while let Some(Request { computer, asked }) = received.next().await {
                let Some(this) = this.upgrade() else {
                    return;
                };
                this.update(cx, |this, cx| this.heard_from(&computer, cx));
                // Each on its own, so that a note being typed in holds up
                // nothing else.
                cx.spawn(async move |cx| answer(this, computer, asked, cx).await)
                    .detach();
            }
        })
    }

    fn heard_from(&mut self, computer: &str, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let last = self.last_heard.insert(computer.to_string(), now);
        if last.is_none_or(|last| now.duration_since(last) >= QUIET) {
            self.restore_point_due.insert(computer.to_string());
        }
    }

    /// Before the first change of a computer that was quiet for a while.
    fn take_restore_point(
        &mut self,
        computer: &str,
        project: &Entity<Project>,
        cx: &mut Context<Self>,
    ) {
        if self.restore_point_due.remove(computer) {
            history::checkpoint_before_ai_write(project, cx);
            #[cfg(test)]
            {
                self.restore_points += 1;
            }
        }
    }
}

/// Writes `index.json` a moment after it changed.
async fn keep_index(core: Arc<Core>, mut to_save: mpsc::UnboundedReceiver<()>) {
    while to_save.next().await.is_some() {
        core.executor.timer(INDEX_SAVE_DELAY).await;
        while let Ok(()) = to_save.try_recv() {}
        core.write_index()
            .await
            .with_context(|| format!("writing {INDEX_FILE}"))
            .log_err();
    }
}

/// Reads the record, then keeps it equal to the folder.
async fn follow_folder(
    core: Arc<Core>,
    first_turn: Option<OwnedMutexGuard<Files>>,
    mut changed: mpsc::UnboundedReceiver<String>,
) {
    let mut turn = first_turn;
    loop {
        let mut files = match turn.take() {
            Some(files) => files,
            None => core.files.clone().lock_owned().await,
        };
        let loaded = core.load(&mut files).await;
        core.record_went(&[], &loaded);
        match loaded {
            Ok(()) => break,
            Err(error) => {
                log::error!("Thock: this vault can't be edited elsewhere yet: {error:#}");
                files.applied = None;
            }
        }
        drop(files);
        core.executor.timer(LOAD_AGAIN).await;
    }

    let mut tidied: Option<DateTime<Utc>> = None;
    // Not put off by events: in a vault that is worked on they never pause.
    let mut look_at = core.executor.now() + LOOK_AGAIN;
    loop {
        core.forget_old_failures();
        let now = Utc::now();
        if tidied.is_none_or(|last| now - last >= TimeDelta::days(1)) {
            tidied = Some(now);
            let mut files = core.files.clone().lock_owned().await;
            core.drop_old(&mut files, now).await.log_err();
        }
        let until_look = look_at.saturating_duration_since(core.executor.now());
        let first = select_biased! {
            path = changed.next() => match path {
                Some(path) => path,
                None => return,
            },
            _ = core.executor.timer(until_look).fuse() => String::new(),
        };
        core.executor.timer(EVENTS_SETTLE).await;
        let mut events = BTreeSet::from([first]);
        while let Ok(path) = changed.try_recv() {
            events.insert(path);
        }
        if core.executor.now() >= look_at {
            events.insert(String::new());
        }
        let mut files = core.files.clone().lock_owned().await;
        let mut paths = Vec::new();
        for path in &events {
            if path.is_empty() {
                match core.differences(&files.seen).await {
                    Ok(differences) => {
                        paths.extend(differences);
                        // One that is gone by now is in no list.
                        paths.extend(core.shared().unrecorded.iter().cloned());
                    }
                    Err(error) => log::warn!("Thock: the vault couldn't be read: {error:#}"),
                }
            } else {
                paths.extend(core.expand(path).await);
            }
        }
        // One that fails again must not hold back the others.
        let (failed_before, paths): (Vec<_>, Vec<_>) = {
            let shared = core.shared();
            let paths = paths.into_iter();
            paths.partition(|path| shared.unrecorded.contains(path))
        };
        for paths in [paths, failed_before] {
            if let Err(error) = core.record(&mut files, paths).await {
                log::error!("Thock: a change couldn't be recorded: {error:#}");
            }
        }
        let pause = match core.shared().unrecorded.is_empty() {
            true => LOOK_AGAIN,
            false => LOAD_AGAIN,
        };
        let next_look = core.executor.now() + pause;
        look_at = match events.contains("") {
            true => next_look,
            false => look_at.min(next_look),
        };
    }
}

async fn answer(owner: Entity<OwnerSync>, computer: String, asked: Asked, cx: &mut AsyncApp) {
    let core = owner.read_with(cx, |owner, _| owner.core.clone());
    // A computer that is gone asks again when it is back.
    match asked {
        Asked::Put(change, answer) => {
            let result = match put(&owner, &computer, &change, cx).await {
                Ok(PutAnswer::SendContent) => PutAnswer::SendContent,
                Ok(PutAnswer::Result(result)) => {
                    PutAnswer::Result(went(&core, &computer, &change.id, &change.path, Ok(result)))
                }
                Err(error) => {
                    PutAnswer::Result(failed(&core, &computer, &change.id, &change.path, error))
                }
            };
            answer.send(result).ok();
        }
        Asked::PutContent(change, file, answer) => {
            let result = put_content(&owner, &computer, &change, &file, cx).await;
            let result = went(&core, &computer, &change.id, &change.path, result);
            answer.send(result).ok();
        }
        Asked::Delete(change, answer) => {
            let result = delete(&owner, &computer, &change, cx).await;
            let result = went(&core, &computer, &change.id, &change.path, result);
            answer.send(result).ok();
        }
        Asked::Reconciled(second_versions) => owner.update(cx, |owner, cx| {
            let restored = Restored {
                at: Utc::now(),
                second_versions,
            };
            cx.emit(ManualSyncFinished {
                message: restored.on_the_owner().into(),
                icon: IconName::Info,
            });
            owner.restored.insert(computer, restored);
            cx.notify();
        }),
    }
}

/// The answer to a change that was carried out or not.
fn went(
    core: &Core,
    computer: &str,
    id: &str,
    path: &str,
    result: Result<ChangeResult>,
) -> ChangeResult {
    match result {
        Ok(result) => {
            if result.outcome != ChangeOutcome::Busy {
                core.change_went(path, None);
            }
            result
        }
        Err(error) => failed(core, computer, id, path, error),
    }
}

fn failed(core: &Core, computer: &str, id: &str, path: &str, error: anyhow::Error) -> ChangeResult {
    let sentence = format!("{path}: a change from {computer} couldn't be made here: {error:#}");
    log::error!("Thock: {sentence}");
    core.change_went(path, Some(sentence.clone()));
    ChangeResult {
        sentence: Some(sentence),
        ..not_now(id)
    }
}

fn refused(id: &str, sentence: String) -> ChangeResult {
    ChangeResult {
        outcome: ChangeOutcome::Refused,
        sentence: Some(sentence),
        ..not_now(id)
    }
}

/// The hash of the file at `path`, recorded first when it changed, so that a
/// result never carries an older row.
async fn current_hash(turn: &mut Turn, path: &str) -> Result<Option<String>> {
    let core = turn.core.clone();
    let found = core.executor.spawn({
        let core = core.clone();
        let path = path.to_string();
        async move { core.folder.try_look(&path).await }
    });
    let hash = match found.await? {
        Found::File { hash, .. } => Some(hash),
        Found::Missing => None,
        Found::Unknown => anyhow::bail!("{path} can't be read"),
    };
    if core.row(path).and_then(|row| row.hash) != hash {
        turn.record(vec![path.to_string()]).await?;
    }
    Ok(hash)
}

async fn hashes_for(
    turn: &Turn,
    change: &PutChange,
    sender: &str,
) -> Result<HashMap<String, Option<String>>> {
    let core = turn.core.clone();
    let log = turn.applied()?.clone();
    let change = change.clone();
    let sender = sender.to_string();
    Ok(turn
        .core
        .executor
        .spawn(async move { core.hashes_for(&change, &sender, &log).await })
        .await)
}

fn hash_in(hashes: &HashMap<String, Option<String>>, path: &str) -> Option<String> {
    // Every name a decision asks about was looked up. Another one must not
    // pass for free.
    hashes
        .get(path)
        .cloned()
        .unwrap_or_else(|| Some("unknown".to_string()))
}

/// `current` is the hash of the file that was decided about.
fn put_result(
    core: &Core,
    change: &PutChange,
    decision: &PutDecision,
    current: Option<&str>,
) -> ChangeResult {
    // The file may have got the older content back before the change was
    // recorded, and then no row says that it isn't what was sent.
    let has_moved_on = matches!(decision, PutDecision::Noop { .. })
        && decision.second_version().is_none()
        && current != Some(change.content_hash.as_str());
    ChangeResult {
        second_version: decision.second_version().map(str::to_string),
        row: has_moved_on.then(|| core.row(&change.path)).flatten(),
        ..core.result(&change.id, &change.path, decision.outcome())
    }
}

/// The header of a `put`: answers it when the content is already here.
async fn put(
    owner: &Entity<OwnerSync>,
    computer: &str,
    change: &PutChange,
    cx: &mut AsyncApp,
) -> Result<PutAnswer> {
    let core = owner.read_with(cx, |owner, _| owner.core.clone());
    if let Some(sentence) = core.change_refusal(&change.path).await? {
        return Ok(PutAnswer::Result(refused(&change.id, sentence)));
    }
    let Some(mut turn) = Turn::take(core.clone()).await else {
        return Ok(PutAnswer::Result(not_now(&change.id)));
    };
    let current = current_hash(&mut turn, &change.path).await?;
    let hashes = hashes_for(&turn, change, computer).await?;
    let log = turn.applied()?;
    let noop = already_here(change, computer, current.as_deref(), log, |path| {
        hash_in(&hashes, path)
    });
    Ok(match noop {
        Some(noop) => PutAnswer::Result(put_result(&core, change, &noop, current.as_deref())),
        None => PutAnswer::SendContent,
    })
}

/// Waits until nobody types in the note at `path`. `false` when the thirty
/// seconds are over.
async fn wait_for_pause(
    owner: &Entity<OwnerSync>,
    path: &str,
    checks_left: &mut usize,
    cx: &mut AsyncApp,
) -> Result<bool> {
    let file = owner.read_with(cx, |owner, _| owner.core.path(path));
    let project = owner.read_with(cx, |owner, cx| owner.project_with(&file, cx));
    let project = project.context("the vault was closed")?;
    if !cx.update(|cx| has_unsaved_text(&project, &file, cx)) {
        return Ok(true);
    }
    let wait = owner.update(cx, |owner, cx| {
        owner.waits += 1;
        owner.waiting_for.insert(owner.waits, path.to_string());
        cx.notify();
        owner.waits
    });
    let is_saved = save_after_pause(&project, &file, checks_left, cx).await;
    owner.update(cx, |owner, cx| {
        owner.waiting_for.remove(&wait);
        cx.notify();
    });
    is_saved
}

async fn put_content(
    owner: &Entity<OwnerSync>,
    computer: &str,
    change: &PutChange,
    file: &Path,
    cx: &mut AsyncApp,
) -> Result<ChangeResult> {
    let core = owner.read_with(cx, |owner, _| owner.core.clone());
    let content = core.executor.spawn({
        let fs = core.folder.fs.clone();
        let file = file.to_path_buf();
        async move {
            let size = fs.metadata(&file).await?.map_or(0, |metadata| metadata.len);
            if size > TEXT_LIMIT {
                return anyhow::Ok(None);
            }
            Ok(String::from_utf8(fs.load_bytes(&file).await?)
                .ok()
                .filter(|text| !text.contains('\0')))
        }
    });
    let content = content.await?;
    let mut checks_left = TYPING_PAUSE_CHECKS;
    let mut wait_for = change.path.clone();
    for _ in 0..DECISIONS {
        if !wait_for_pause(owner, &wait_for, &mut checks_left, cx).await? {
            return Ok(not_now(&change.id));
        }
        wait_for = change.path.clone();
        if let Some(sentence) = core.change_refusal(&change.path).await? {
            return Ok(refused(&change.id, sentence));
        }
        let Some(mut turn) = Turn::take(core.clone()).await else {
            return Ok(not_now(&change.id));
        };
        let note = core.path(&change.path);
        let project = owner.read_with(cx, |owner, cx| owner.project_with(&note, cx));
        let project = project.context("the vault was closed")?;
        // Typed in while this waited for its turn. The unsaved text is part
        // of the note and has to be saved before anything is decided.
        if cx.update(|cx| has_unsaved_text(&project, &note, cx)) {
            continue;
        }
        let current = current_hash(&mut turn, &change.path).await?;
        let hashes = hashes_for(&turn, change, computer).await?;
        let decision = decide_put(
            change,
            computer,
            content.is_some(),
            current.as_deref(),
            turn.applied()?,
            |path| hash_in(&hashes, path),
        );

        let now = Utc::now();
        let move_in = FileChange::MoveIn(file.to_path_buf());
        let (path, expected, file_change, records) = match &decision {
            PutDecision::Noop { .. } => {
                return Ok(put_result(&core, change, &decision, current.as_deref()));
            }
            PutDecision::NoFreeName => {
                let sentence = "This note was changed on two computers, and the second version \
                                couldn't be named: every name for it is taken.";
                return Ok(refused(&change.id, sentence.to_string()));
            }
            PutDecision::Apply | PutDecision::Create => {
                (&change.path, current.clone(), move_in, Vec::new())
            }
            PutDecision::UpdateSecondVersion { path } => {
                (path, change.base_hash.clone(), move_in, Vec::new())
            }
            PutDecision::NewSecondVersion { path } => {
                (path, hash_in(&hashes, path), move_in, Vec::new())
            }
            PutDecision::Replay { writes } => {
                let content = content.as_deref().context("only text is replayed")?;
                let replayed = replay(&change.path, content, writes, now);
                (
                    &change.path,
                    current.clone(),
                    FileChange::Write(replayed.text.into_bytes()),
                    replayed.records,
                )
            }
        };
        owner.update(cx, |owner, cx| {
            owner.take_restore_point(computer, &project, cx)
        });
        for record in decision
            .record(change, computer, now)
            .into_iter()
            .chain(records)
        {
            turn.append(record).await?;
        }
        let place = core.path(path);
        let project = owner
            .read_with(cx, |owner, cx| owner.project_with(&place, cx))
            .unwrap_or(project);
        match change_file(&project, &place, expected.as_deref(), file_change, cx).await? {
            FileChangeOutcome::Done => {
                turn.record(vec![path.clone(), change.path.clone()]).await?;
                return Ok(put_result(&core, change, &decision, current.as_deref()));
            }
            FileChangeOutcome::Busy => wait_for = path.clone(),
            FileChangeOutcome::Unexpected => {}
        }
    }
    Ok(not_now(&change.id))
}

async fn delete(
    owner: &Entity<OwnerSync>,
    computer: &str,
    change: &DeleteChange,
    cx: &mut AsyncApp,
) -> Result<ChangeResult> {
    let core = owner.read_with(cx, |owner, _| owner.core.clone());
    let mut checks_left = TYPING_PAUSE_CHECKS;
    for _ in 0..DECISIONS {
        if let Some(sentence) = core.change_refusal(&change.path).await? {
            return Ok(refused(&change.id, sentence));
        }
        if !wait_for_pause(owner, &change.path, &mut checks_left, cx).await? {
            return Ok(not_now(&change.id));
        }
        let Some(mut turn) = Turn::take(core.clone()).await else {
            return Ok(not_now(&change.id));
        };
        let note = core.path(&change.path);
        let project = owner.read_with(cx, |owner, cx| owner.project_with(&note, cx));
        let project = project.context("the vault was closed")?;
        if cx.update(|cx| has_unsaved_text(&project, &note, cx)) {
            continue;
        }
        let current = current_hash(&mut turn, &change.path).await?;
        let decision = decide_delete(change, computer, current.as_deref(), turn.applied()?);
        let Some(record) = decision.record(change, computer, Utc::now()) else {
            let mut result = core.result(&change.id, &change.path, decision.outcome());
            if decision == DeleteDecision::Keep {
                result.row = core.row(&change.path);
            }
            return Ok(result);
        };
        owner.update(cx, |owner, cx| {
            owner.take_restore_point(computer, &project, cx)
        });
        turn.append(record).await?;
        let expected = Some(change.base_hash.as_str());
        if change_file(&project, &note, expected, FileChange::Delete, cx).await?
            == FileChangeOutcome::Done
        {
            turn.record(vec![change.path.clone()]).await?;
            return Ok(core.result(&change.id, &change.path, decision.outcome()));
        }
    }
    Ok(not_now(&change.id))
}

#[cfg(test)]
pub(crate) mod tests;
