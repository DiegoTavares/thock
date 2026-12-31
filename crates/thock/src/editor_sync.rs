//! A computer that edits a copy of a vault kept on another one (spec
//! `thock/specs/v65-vault-owner.md` §6.2, §8.1, §8.7): the loop that sends what
//! changed here and takes what changed on the owner.
//!
//! What to send and what may be replaced is decided by
//! [`thock_sync_core::EditingComputer`] alone. One task per vault asks it, one
//! event after the other, and carries out the answers; everything slow happens
//! beside it and comes back as an event. A file here is only ever changed in
//! [`Loop::replace`].

mod receiving;
pub(crate) mod taking;

pub use receiving::{Receiving, receive};

use anyhow::{Context as _, Result, bail, ensure};
use chrono::{DateTime, Utc};
use fs::{Fs, MTime, RemoveOptions};
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, FutureExt as _};
use futures::lock::Mutex as AsyncMutex;
use futures::{StreamExt as _, select_biased};
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, EntityId, EventEmitter,
    Global, SharedString, Task, WeakEntity,
};
use project::Project;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use thock_sync_core::{EditingComputer, EditorAction, EditorNotice, LocalFile, Stamp, travels};
use ui::IconName;
use util::ResultExt as _;

use crate::agent_credential;
use crate::calendar_service::ManualSyncFinished;
use crate::computer_link::{
    ComputerInvite, EditorSide, Follow, HandoverMessage, LARGE_FILE, Link, LinkError, LinkEvent,
    LinkHandler, Message, Moved, Offer, OwnerContact, PARTIAL_FOLDER, Paired, PartialStore,
    ReceivedFile, RefusalCode, Secret, Standing, TransferError, Welcome, ask_to_be_forgotten,
    follow_owner, pair_with_owner, wait_for_owner,
};
use crate::computer_service::moving::Answering;
use crate::computer_service::{self, ComputerService};
use crate::handover::{Point, passes};
use crate::headless;
use crate::owner_sync::{OfferedIndex, Restored, recorded_vault_id, start_record};
use crate::sync_write::{FileChange, FileChangeOutcome, change_file, has_unsaved_text, hash_file};
use crate::vault_folder::{Blocked, Place, VaultFolder, is_within, real_folder};
use crate::vault_lock::{self, Holder, TakenHere, VaultLock};
use crate::vault_role::{self, NotHere};
use crate::vault_secrets::{self, KeptSecret};
use crate::vault_sync::STATE_FILE;

/// What makes a folder a vault.
const CONFIG: &str = ".thock/config.toml";

const KEYCHAIN_PREFIX: &str = "https://thethock.com/computer-copy/";

/// How long the vault's files must rest before what changed is looked at, and
/// the longest that is put off by files that never rest.
const EVENTS_SETTLE: Duration = Duration::from_millis(200);
const EVENTS_LIMIT: Duration = Duration::from_secs(1);
const COMPARE_EVERY: Duration = Duration::from_secs(60);
const TRY_AGAIN: Duration = Duration::from_secs(5);
/// How soon a keychain that couldn't be read is read again. A Mac may ask the
/// person each time.
const READ_KEY_AGAIN: Duration = Duration::from_secs(60);
/// What only spares work after a restart is written a moment later.
const SAVE_DELAY: Duration = Duration::from_secs(1);
/// Reading a file above this takes long enough to keep others waiting, so it
/// is hashed beside the loop.
const LONG_READ: u64 = 16 * 1024 * 1024;
/// The most events taken in one go. A row can carry 256 KB.
const EVENTS_AT_ONCE: usize = 100;
/// Files of up to 1 MB asked for at once. Larger ones come one at a time.
const SMALL_FETCHES: usize = 8;
/// How often one file is decided again because it moved while it was replaced.
const DECISIONS: usize = 5;
const STOP_DEADLINE: Duration = Duration::from_secs(5);
/// How often the network is looked at.
const NETWORK_EVERY: Duration = Duration::from_secs(5);

// --- state.json ---

/// `state.json` of an editing computer (§6.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CopyState {
    schema: u32,
    /// These two are what `vault_role.rs` reads.
    role: String,
    owner_name: String,
    vault_id: String,
    /// The last epoch the owner named.
    epoch: u64,
    /// The name the owner lists this computer under.
    name: String,
    contact: OwnerContact,
    /// Which keychain entry holds the device secret.
    secret_entry: String,
    #[serde(default)]
    computer: EditingComputer,
    #[serde(default)]
    last_connected: Option<DateTime<Utc>>,
    /// Since when each changed file waits to be on the owner.
    #[serde(default)]
    waiting: BTreeMap<String, DateTime<Utc>>,
    /// The second versions made of changes from here, by path, so that each is
    /// told of once.
    #[serde(default)]
    second_versions: BTreeMap<String, DateTime<Utc>>,
    /// Set from finding out that the owner's files were restored or rebuilt
    /// until this computer is back in step: the second versions made of it.
    #[serde(default)]
    restoring: Option<BTreeSet<String>>,
    #[serde(default)]
    restored: Option<Restored>,
    /// The owner calls this computer, which waits to be handed the vault
    /// (§11.1). `contact` has no address then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_called: bool,
    /// Set when this computer owned the vault before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    former: Option<Former>,
}

/// What a former owner still has to do (§11.1 stages 5 to 7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Former {
    /// The new owner's.
    pub epoch: u64,
    /// The owner's part of the keychain is still to be deleted.
    pub has_secrets: bool,
    /// The entries of it that the new owner got.
    pub secrets: Vec<String>,
    /// The new owner has not confirmed that the history has arrived.
    pub has_history: bool,
}

const SCHEMA: u32 = 1;
const EDITOR_ROLE: &str = "editor";

impl CopyState {
    /// Fails when the text is not an editing computer's.
    fn parse(text: &str) -> Result<Self> {
        let state: Self = serde_json::from_str(text)?;
        ensure!(state.role == EDITOR_ROLE, "this vault isn't a copy");
        Ok(state)
    }

    async fn load(fs: &Arc<dyn Fs>, root: &Path) -> Result<Self> {
        let text = fs.load(&root.join(STATE_FILE)).await?;
        Self::parse(&text).with_context(|| format!("reading {STATE_FILE}"))
    }
}

/// The `state.json` that makes a former owner an editing computer of the new
/// one (§11.1 stage 5). The bases are what was offered, never the files as they
/// are now, so everything saved or deleted since is sent.
pub(crate) fn former_owner_state(
    index: OfferedIndex,
    contact: OwnerContact,
    name: String,
    secret_entry: String,
    handed_secrets: Vec<String>,
) -> Result<String> {
    let state = CopyState {
        schema: SCHEMA,
        role: EDITOR_ROLE.to_string(),
        owner_name: contact.name.clone(),
        vault_id: index.vault_id,
        epoch: index.epoch,
        name,
        contact,
        secret_entry,
        computer: EditingComputer::from_offered_index(index.files, index.position),
        last_connected: Some(Utc::now()),
        waiting: BTreeMap::new(),
        second_versions: BTreeMap::new(),
        restoring: None,
        restored: None,
        is_called: false,
        former: Some(Former {
            epoch: index.epoch,
            has_secrets: true,
            secrets: handed_secrets,
            has_history: true,
        }),
    };
    Ok(serde_json::to_string(&state)?)
}

fn secret_url(entry: &str) -> String {
    format!("{KEYCHAIN_PREFIX}{entry}")
}

/// The secret of the copy whose `state.json` says `state`.
pub(crate) fn kept_secret(state: &str) -> Result<KeptSecret> {
    let state = CopyState::parse(state).with_context(|| format!("reading {STATE_FILE}"))?;
    Ok(kept_secret_in(&state.secret_entry))
}

pub(crate) fn kept_secret_in(entry: &str) -> KeptSecret {
    KeptSecret::new(
        "this computer's key to the vault's owner",
        secret_url(entry),
    )
}

/// Keeps `secret` as this computer's key to its owner and returns the name of
/// the entry.
pub(crate) async fn keep_secret(name: &str, secret: &Secret, cx: &AsyncApp) -> Result<String> {
    let entry = hex::encode(rand::random::<[u8; 16]>());
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    provider
        .write_credentials(&secret_url(&entry), name, secret.as_str().as_bytes(), cx)
        .await
        .context("keeping this computer's key")?;
    Ok(entry)
}

pub(crate) async fn read_secret(entry: &str, cx: &AsyncApp) -> Result<Option<Secret>> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let stored = provider.read_credentials(&secret_url(entry), cx).await?;
    stored
        .map(|(_, secret)| Ok(Secret::from_text(String::from_utf8(secret)?)))
        .transpose()
}

pub(crate) async fn delete_secret(entry: &str, cx: &AsyncApp) -> Result<()> {
    vault_secrets::delete(&secret_url(entry), cx).await
}

/// Writes `state.json`, one write at a time, and none after it was closed.
struct Saver {
    folder: VaultFolder,
    is_closed: AsyncMutex<bool>,
}

impl Saver {
    /// Has the files at `to_flush` on the disk first. An editor's save isn't yet
    /// when its change is sent, and after a power cut the older text would
    /// differ from the base that comes of it, and pass for a new edit.
    ///
    /// Goes on when nobody waits for it any more, so that a write is never cut
    /// off behind the back of whoever closes this.
    async fn save(
        self: &Arc<Self>,
        state: CopyState,
        to_flush: BTreeSet<String>,
        executor: &BackgroundExecutor,
    ) -> Result<()> {
        let saver = self.clone();
        let (done, saved) = oneshot::channel();
        executor
            .spawn(async move {
                let is_closed = saver.is_closed.lock().await;
                let result = if *is_closed {
                    Err(anyhow::anyhow!("this copy was given up"))
                } else {
                    saver.write(&state, &to_flush).await
                };
                done.send(result).ok();
            })
            .detach();
        saved.await?
    }

    async fn write(&self, state: &CopyState, to_flush: &BTreeSet<String>) -> Result<()> {
        let VaultFolder { fs, .. } = &self.folder;
        for path in to_flush {
            fs.sync_to_disk(&self.folder.path(path))
                .await
                .with_context(|| format!("flushing {path}"))?;
        }
        // Cut short by a power failure it would no longer say that this is a
        // copy, or of what.
        let text = serde_json::to_string(state)?;
        fs.atomic_write_durably(self.folder.path(STATE_FILE), text)
            .await
    }

    async fn close(&self) {
        *self.is_closed.lock().await = true;
    }
}

// --- which vaults are copies ---

enum Open {
    Reading,
    Yes(WeakEntity<EditorSync>),
    /// Its record can't be used, for this reason.
    No(SharedString),
    /// The vault is moving here, and this keeps it from being finished.
    Moving(SharedString),
}

#[derive(Default)]
struct GlobalCopies {
    /// The real folder behind each root a project names. `None` while it is
    /// being looked up.
    folders: HashMap<PathBuf, Option<PathBuf>>,
    /// By the real folder: two windows on one copy must not keep two records
    /// of it.
    by_vault: HashMap<PathBuf, Open>,
    by_project: HashMap<EntityId, Entity<EditorSync>>,
}

impl Global for GlobalCopies {}

/// Keeps the project's vault in step with its owner while it is a copy.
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
    cx.default_global::<GlobalCopies>()
        .by_project
        .remove(&project_id);
}

/// The copy in the project's folder, if it is one and is kept in step.
pub fn for_project(project: &Entity<Project>, cx: &App) -> Option<Entity<EditorSync>> {
    cx.try_global::<GlobalCopies>()?
        .by_project
        .get(&project.entity_id())
        .cloned()
}

/// Why the copy in the project's folder is not kept in step at all.
pub fn problem_of_project(project: &Entity<Project>, cx: &App) -> Option<SharedString> {
    let copies = cx.try_global::<GlobalCopies>()?;
    let root = root_of(project, cx)?;
    let folder = copies.folders.get(&root)?.as_ref()?;
    match copies.by_vault.get(folder)? {
        Open::No(problem) | Open::Moving(problem) => Some(problem.clone()),
        _ => None,
    }
}

/// As in a new process.
#[cfg(test)]
pub(crate) fn forget_all_for_test(cx: &mut App) {
    cx.set_global(GlobalCopies::default());
}

/// Why the vault in the project's folder, which is moving here, can't be this
/// computer's yet.
pub fn problem_of_taking(project: &Entity<Project>, cx: &App) -> Option<SharedString> {
    if let Some(copy) = for_project(project, cx) {
        let copy = copy.read(cx);
        return copy.problem.clone().filter(|_| copy.is_moving_here);
    }
    let copies = cx.try_global::<GlobalCopies>()?;
    let folder = copies.folders.get(&root_of(project, cx)?)?.as_ref()?;
    match copies.by_vault.get(folder)? {
        Open::Moving(problem) => Some(problem.clone()),
        _ => None,
    }
}

fn root_of(project: &Entity<Project>, cx: &App) -> Option<PathBuf> {
    let worktree = project.read(cx).visible_worktrees(cx).next()?;
    Some(worktree.read(cx).abs_path().to_path_buf())
}

fn match_service(project: &Entity<Project>, service: &Entity<ComputerService>, cx: &mut App) {
    let project_id = project.entity_id();
    let is_copy = matches!(vault_role::not_here(project, cx), Some(NotHere::RunsOn(_)));
    let root = service
        .read(cx)
        .root()
        .filter(|_| computer_service::is_switched_on(cx) && is_copy)
        .map(Path::to_path_buf);
    let Some(root) = root else {
        if for_project(project, cx).is_some() {
            detach(project_id, cx);
            service.update(cx, |service, _| service.set_follow(None));
        }
        // An owner that had given the vault away before must not send the
        // others back to where it was then.
        service.update(cx, |service, cx| service.set_moved(None, cx));
        return;
    };
    let fs = project.read(cx).fs().clone();
    let copies = cx.default_global::<GlobalCopies>();
    let folder = match copies.folders.get(&root) {
        Some(Some(folder)) => folder.clone(),
        Some(None) => return,
        None => {
            copies.folders.insert(root.clone(), None);
            cx.spawn(async move |cx| {
                let folder = real_folder(&fs, &root).await;
                cx.update(|cx| {
                    let copies = cx.default_global::<GlobalCopies>();
                    copies.folders.insert(root, Some(folder));
                    match_all(cx);
                });
            })
            .detach();
            return;
        }
    };
    let editor = match copies.by_vault.get(&folder) {
        Some(Open::Reading | Open::No(_) | Open::Moving(_)) => return,
        Some(Open::Yes(editor)) => editor.upgrade(),
        None => None,
    };
    let Some(editor) = editor else {
        copies.by_vault.insert(folder.clone(), Open::Reading);
        let service = service.downgrade();
        cx.spawn(async move |cx| {
            // An owner that was cut short while it took the vault or gave it
            // away finishes that first.
            if taking::resume(&fs, &root, cx).await {
                begin_again(&folder, cx).await;
                return;
            }
            if let Some(service) = service.upgrade() {
                // Stepping down may have been finished just now.
                service
                    .update(cx, |service, cx| service.reload_config(cx))
                    .await;
            }
            let state = CopyState::load(&fs, &root).await;
            if state.is_err()
                && vault_role::is_copy_on_disk(&fs, &root)
                    .await
                    .is_ok_and(|is_copy| !is_copy)
            {
                // This computer has just become the owner, and this was begun
                // before its new role was read.
                cx.update(|cx| cx.default_global::<GlobalCopies>().by_vault.remove(&folder));
                for project in projects_in(&folder, cx).await {
                    cx.update(|cx| vault_role::reload(&project, cx)).await;
                }
                return;
            }
            cx.update(|cx| {
                // Held until a project has it.
                let mut _editor = None;
                let open = match state {
                    Ok(state) => {
                        let editor = cx.new(|cx| EditorSync::new(state, root, fs, cx));
                        let open = Open::Yes(editor.downgrade());
                        _editor = Some(editor);
                        open
                    }
                    Err(error) => {
                        log::error!("Thock: this copy can't be kept in step: {error:#}");
                        Open::No("The record of this copy can't be read".into())
                    }
                };
                cx.default_global::<GlobalCopies>()
                    .by_vault
                    .insert(folder, open);
                for service in match_all(cx) {
                    service.update(cx, |_, cx| cx.notify());
                }
            });
        })
        .detach();
        return;
    };
    let follow = editor.read(cx).follow.as_ref().map(Arc::downgrade);
    let moved = editor.read(cx).moved();
    service.update(cx, |service, cx| {
        service.set_follow(follow);
        service.set_moved(moved, cx);
    });
    if for_project(project, cx).as_ref() == Some(&editor) {
        return;
    }
    editor.update(cx, |editor, cx| editor.add_project(project, cx));
    // Whoever shows the computers looks at the service.
    let shown_by = service.downgrade();
    cx.observe(&editor, move |_, cx| {
        shown_by.update(cx, |_, cx| cx.notify()).ok();
    })
    .detach();
    let shown_by = service.downgrade();
    cx.subscribe(&editor, move |_, event: &ManualSyncFinished, cx| {
        shown_by.update(cx, |_, cx| cx.emit(event.clone())).ok();
    })
    .detach();
    cx.default_global::<GlobalCopies>()
        .by_project
        .insert(project_id, editor);
}

/// Several windows can wait for the same answer about a folder.
fn match_all(cx: &mut App) -> Vec<Entity<ComputerService>> {
    let mut services = Vec::new();
    for project in computer_service::projects(cx) {
        if let Some(service) = computer_service::service_for_project(&project, cx) {
            match_service(&project, &service, cx);
            services.push(service);
        }
    }
    services
}

/// The open projects whose vault is in `folder`.
async fn projects_in(folder: &Path, cx: &mut AsyncApp) -> Vec<Entity<Project>> {
    let mut projects = Vec::new();
    for project in cx.update(|cx| computer_service::projects(cx)) {
        let root = cx.update(|cx| Some((project.read(cx).fs().clone(), root_of(&project, cx)?)));
        if let Some((fs, root)) = root
            && real_folder(&fs, &root).await == folder
        {
            projects.push(project);
        }
    }
    projects
}

/// Forgets what is known about the vault in `folder` and starts over from what
/// its `state.json` says now.
pub(crate) async fn begin_again(folder: &Path, cx: &mut AsyncApp) {
    let projects = projects_in(folder, cx).await;
    cx.update(|cx| {
        for project in &projects {
            detach(project.entity_id(), cx);
        }
        cx.default_global::<GlobalCopies>().by_vault.remove(folder);
    });
    for project in &projects {
        cx.update(|cx| vault_role::reload(project, cx)).await;
        if let Some(service) = cx.update(|cx| computer_service::service_for_project(project, cx)) {
            service
                .update(cx, |service, cx| service.reload_config(cx))
                .await;
        }
    }
    cx.update(|cx| {
        for project in &projects {
            if let Some(service) = computer_service::service_for_project(project, cx) {
                match_service(project, &service, cx);
                service.update(cx, |_, cx| cx.notify());
            }
        }
    });
}

// --- looking at the files ---

#[derive(Debug, Clone, PartialEq)]
struct Seen {
    mtime: MTime,
    size: u64,
    hash: String,
}

struct Eyes {
    folder: VaultFolder,
    executor: BackgroundExecutor,
    /// What each file held when it was last read.
    seen: Mutex<HashMap<String, Seen>>,
    /// The files being read beside the loop.
    reading: Mutex<HashSet<String>>,
    events: mpsc::UnboundedSender<Event>,
}

/// Every file of the vault, as [`EditingComputer::compare_all`] wants them.
struct Whole {
    files: BTreeMap<String, LocalFile>,
    /// What is in the folder and never goes to another computer, or can't be
    /// read.
    left_out: Vec<String>,
}

fn unreadable() -> LocalFile {
    LocalFile {
        unreadable: true,
        ..LocalFile::default()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Eyes {
    /// The file at `path` now. One that was read before and has the same time
    /// and size is not read again when `trusting`. A long file that has to be
    /// read is not known until an event says so, unless it is `waited_for`.
    async fn look(self: &Arc<Self>, path: &str, trusting: bool, waited_for: bool) -> LocalFile {
        let place = self.folder.stat(path).await;
        self.look_at(path, place, trusting, waited_for).await
    }

    /// [`Self::look`] for a file at a known place.
    async fn look_at(
        self: &Arc<Self>,
        path: &str,
        place: Result<Place>,
        trusting: bool,
        waited_for: bool,
    ) -> LocalFile {
        match self.try_look_at(path, place, trusting, waited_for).await {
            Ok(local) => local,
            Err(error) => {
                log::warn!("Thock: {path} couldn't be read: {error:#}");
                unreadable()
            }
        }
    }

    async fn try_look_at(
        self: &Arc<Self>,
        path: &str,
        place: Result<Place>,
        trusting: bool,
        waited_for: bool,
    ) -> Result<LocalFile> {
        let (mtime, size) = match place? {
            Place::Unknown => return Ok(unreadable()),
            Place::Missing => {
                lock(&self.seen).remove(path);
                return Ok(LocalFile::default());
            }
            Place::File { mtime, size } => (mtime, size),
        };
        let is_long = size > LONG_READ;
        if trusting || is_long {
            let seen = lock(&self.seen).get(path).cloned();
            if let Some(seen) = seen
                && (seen.mtime, seen.size) == (mtime, size)
            {
                return Ok(LocalFile {
                    hash: Some(seen.hash),
                    ..LocalFile::default()
                });
            }
        }
        if is_long && !waited_for {
            if lock(&self.reading).insert(path.to_string()) {
                let eyes = self.clone();
                let path = path.to_string();
                self.executor
                    .spawn(async move {
                        let read = eyes.read(&path, mtime).await;
                        lock(&eyes.reading).remove(&path);
                        if read.log_err().is_some() {
                            let look = Event::Look(BTreeSet::from([path]));
                            eyes.events.unbounded_send(look).ok();
                        }
                    })
                    .detach();
            }
            return Ok(unreadable());
        }
        Ok(LocalFile {
            hash: Some(self.read(path, mtime).await?),
            ..LocalFile::default()
        })
    }

    /// Reads a file whose time was `mtime` before.
    async fn read(&self, path: &str, mtime: MTime) -> Result<String> {
        let (hash, size) = hash_file(&self.folder.fs, &self.folder.path(path)).await?;
        let seen = Seen {
            mtime,
            size,
            hash: hash.clone(),
        };
        lock(&self.seen).insert(path.to_string(), seen);
        Ok(hash)
    }

    /// Every file of the vault. Of the paths that are `known` and not found, it
    /// is made certain that no file is there.
    async fn look_at_all(self: &Arc<Self>, known: Vec<String>, waited_for: bool) -> Result<Whole> {
        self.folder.check_is_there().await?;
        let listing = self.folder.list("").await?;
        let mut files = BTreeMap::new();
        for path in listing.files.keys() {
            // Checking the spelling of each would list every folder on the way
            // to it again, for every file, where the disk ignores case.
            let place = self.folder.stat_listed(path).await;
            let local = self.look_at(path, place, true, waited_for).await;
            files.insert(path.clone(), local);
        }
        for path in known {
            if files.contains_key(&path) {
                continue;
            }
            let local = if listing.is_unlisted(&path) {
                unreadable()
            } else {
                self.look(&path, true, waited_for).await
            };
            if local != LocalFile::default() {
                files.insert(path, local);
            }
        }
        // Gone while it was looked at, it would have seemed ever emptier.
        self.folder.check_is_there().await?;
        let mut left_out = listing.left_out;
        left_out.extend(listing.unlisted);
        left_out.sort();
        Ok(Whole { files, left_out })
    }

    /// The paths to look at after an event about `path`: itself, or every file
    /// in the folder there. Those that were in it are among `known`.
    async fn expand(&self, path: &str) -> Vec<String> {
        let mut paths = vec![path.to_string()];
        if let Ok(Some(metadata)) = self.folder.fs.metadata(&self.folder.path(path)).await
            && metadata.is_dir
            && !metadata.is_symlink
            && let Ok(listing) = self.folder.list(path).await
        {
            paths.extend(listing.files.into_keys());
        }
        paths
    }

    /// Why the owner's file can't be put at `path`, if that is so. An empty
    /// folder in its place is removed: the owner has a file there, so it has
    /// no such folder.
    async fn make_way(&self, path: &str) -> Result<Option<&'static str>> {
        let mut blocked = self.folder.blocked(path).await?;
        if blocked == Some(Blocked::IsAFolder) {
            let options = RemoveOptions {
                recursive: false,
                ignore_if_not_exists: true,
            };
            let place = self.folder.path(path);
            if self.folder.fs.remove_dir(&place, options).await.is_ok() {
                blocked = self.folder.blocked(path).await?;
            }
        }
        Ok(blocked.map(|blocked| match blocked {
            Blocked::NotAPath => "This computer can't have a file with this name.",
            Blocked::LeadsOut => "There is a link in its place on this computer.",
            Blocked::IsAFolder => "There is a folder with this name on this computer.",
            Blocked::UnderAFile => "There is a file here where its folder would be.",
        }))
    }
}

// --- the copy ---

enum Event {
    /// These may have changed here; the empty path is the whole vault.
    Look(BTreeSet<String>),
    Standing(oneshot::Sender<Standing>),
    Connected(u64, Welcome, Link),
    Link(u64, LinkEvent),
    Ended(u64),
    NotConnected(LinkError),
    Contact(OwnerContact),
    /// The vault is somewhere else now. Answered once that is written down.
    Moved(Moved, oneshot::Sender<()>),
    /// The new owner has the history.
    HistorySent,
    Fetched {
        connection: u64,
        path: String,
        hash: String,
        result: Result<ReceivedFile, TransferError>,
    },
    Stop(oneshot::Sender<()>),
}

/// Notes and the app's own files come before everything else (§7.5).
fn is_note(path: &str) -> bool {
    path.ends_with(".md") || is_within(path, ".thock")
}

/// Content of the owner's that is here, but not yet in its place.
enum Content {
    Bytes(Vec<u8>),
    File(ReceivedFile),
}

type Contents = HashMap<String, (String, Content)>;

struct Connection {
    number: u64,
    link: Link,
    /// Every row of the catching up has arrived.
    has_every_row: bool,
    /// And has been acted on, so changes go both ways.
    is_caught_up: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Wanted {
    hash: String,
    size: Option<u64>,
}

/// What the status shows of a copy (§9.3).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CopyStatus {
    pub owner: SharedString,
    /// The owner can be reached and both are in step but for what is counted
    /// below.
    pub is_connected: bool,
    /// No try to reach the owner has failed since it was last connected.
    pub is_looking: bool,
    pub last_connected: Option<DateTime<Utc>>,
    /// The owner's port, when its addresses are known and it doesn't answer
    /// there.
    pub silent_port: Option<u16>,
    /// Why there is no connection, when the owner was found and said no.
    pub refusal: Option<SharedString>,
    /// Something here keeps the copy from being kept in step.
    pub problem: Option<SharedString>,
    /// Changed files that are not on the owner yet.
    pub waiting: usize,
    pub oldest_waiting: Option<DateTime<Utc>>,
    /// Files of the owner on their way here.
    pub arriving: usize,
    /// Changes the owner refused, with its sentence.
    pub refused: Vec<(String, SharedString)>,
    /// Files of the owner that can't be put in their place here.
    pub not_placed: Vec<(String, SharedString)>,
    pub restored: Option<Restored>,
}

/// A vault this computer keeps a copy of.
pub struct EditorSync {
    eyes: Arc<Eyes>,
    state: CopyState,
    projects: Vec<WeakEntity<Project>>,
    changed_paths: mpsc::UnboundedSender<String>,
    connection: Option<Connection>,
    not_connected: Option<LinkError>,
    problem: Option<SharedString>,
    follow: Option<Arc<Follow>>,
    /// The path of each change sent and not answered, by its id.
    sent: HashMap<String, String>,
    /// The hash and size each file has on the owner, as rows said.
    sizes: HashMap<String, (String, u64)>,
    wanted: BTreeMap<String, Wanted>,
    /// The hash asked for.
    fetching: BTreeMap<String, String>,
    unreadable: BTreeSet<String>,
    not_placed: BTreeMap<String, SharedString>,
    must_save: bool,
    save_soon: bool,
    /// The files whose changes were recorded as sent since the state was last
    /// saved.
    to_flush: BTreeSet<String>,
    is_stopping: bool,
    /// What arrived of the vault that is handed to this computer.
    offered_secrets: Vec<taking::OfferedSecret>,
    offer: Option<Offer>,
    /// The vault is moving to this computer, and `problem` keeps it from being
    /// finished.
    is_moving_here: bool,
    /// Files outside the vault's own that the owner may get, by their hashes.
    handed: Arc<Mutex<HashMap<String, PathBuf>>>,
    saver: Arc<Saver>,
    /// The last thing done with this computer's agent credential. The next one
    /// waits for it, so that they happen in the order they arrived.
    agent_task: Task<()>,
    loop_task: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<ManualSyncFinished> for EditorSync {}

fn new_stamp() -> Stamp {
    Stamp {
        id: hex::encode(rand::random::<[u8; 16]>()),
        made_at: Utc::now(),
    }
}

/// What the rules want done, sorted by when it is done.
#[derive(Default)]
struct Answers {
    /// Sent once the state that remembers them is saved.
    sends: Vec<EditorAction>,
    replacements: Vec<EditorAction>,
}

impl EditorSync {
    fn new(state: CopyState, root: PathBuf, fs: Arc<dyn Fs>, cx: &mut Context<Self>) -> Self {
        cx.on_app_quit(|this, cx| this.save_the_rest(cx)).detach();
        cx.on_release(|this, cx| this.save_the_rest(cx).detach())
            .detach();
        let (events, received) = mpsc::unbounded();
        let (changed_paths, changed) = mpsc::unbounded();
        let executor = cx.background_executor().clone();
        let handed = Arc::default();
        let eyes = Arc::new(Eyes {
            folder: VaultFolder {
                fs: fs.clone(),
                root: root.clone(),
            },
            executor: executor.clone(),
            seen: Mutex::default(),
            reading: Mutex::default(),
            events: events.clone(),
        });
        let saver = Arc::new(Saver {
            folder: VaultFolder { fs, root },
            is_closed: AsyncMutex::new(false),
        });
        let loop_task = cx.spawn({
            let eyes = eyes.clone();
            async move |this, cx| {
                Loop {
                    this,
                    eyes,
                    received,
                }
                .run(cx)
                .await
                .unwrap_or_else(|error| log::debug!("Thock: a copy was closed: {error:#}"));
            }
        });
        let tasks = vec![
            cx.background_spawn(quiet_events(changed, events, executor)),
            cx.spawn(async move |this, cx| {
                if let Err(error) = Self::start_following(&this, cx).await {
                    log::warn!("Thock: this copy can't reach its owner: {error:#}");
                }
            }),
            cx.spawn(async move |this, cx| watch_network(this, cx).await),
        ];
        Self {
            eyes,
            state,
            projects: Vec::new(),
            changed_paths,
            connection: None,
            not_connected: None,
            problem: None,
            follow: None,
            sent: HashMap::new(),
            sizes: HashMap::new(),
            wanted: BTreeMap::new(),
            fetching: BTreeMap::new(),
            unreadable: BTreeSet::new(),
            not_placed: BTreeMap::new(),
            must_save: false,
            save_soon: false,
            to_flush: BTreeSet::new(),
            is_stopping: false,
            offered_secrets: Vec::new(),
            offer: None,
            is_moving_here: false,
            handed,
            saver,
            agent_task: Task::ready(()),
            loop_task: Some(loop_task),
            _tasks: tasks,
        }
    }

    async fn start_following(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (entry, owner) = this.read_with(cx, |this, _| {
            (
                this.state.secret_entry.clone(),
                this.state.owner_name.clone(),
            )
        })?;
        let secret = loop {
            match read_secret(&entry, cx).await {
                Ok(secret) => break secret,
                // It may be unlocked later.
                Err(error) => {
                    log::warn!("Thock: this copy's key couldn't be read: {error:#}");
                    this.update(cx, |this, cx| {
                        this.problem = Some("The keychain couldn't be read".into());
                        cx.notify();
                    })?;
                }
            }
            cx.background_executor().timer(READ_KEY_AGAIN).await;
        };
        let answering = Self::start_answering(this, cx).await?;
        this.update(cx, |this, cx| {
            let Some(secret) = secret else {
                this.problem = Some(
                    format!("The key for {owner} is missing. Connect again with a new link").into(),
                );
                cx.notify();
                return Ok(());
            };
            if this.is_stopping {
                return Ok(());
            }
            let folder = &this.eyes.folder;
            let store = PartialStore::new(folder.fs.clone(), &folder.root, "This computer");
            let side = Side {
                events: this.eyes.events.clone(),
                executor: cx.background_executor().clone(),
                connections: Mutex::new(0),
                handed: this.handed.clone(),
            };
            let (contact, executor) =
                (this.state.contact.clone(), cx.background_executor().clone());
            let follow = match answering {
                Some(answering) => wait_for_owner(
                    contact,
                    secret,
                    answering.listener,
                    answering.bind,
                    &answering.identity,
                    store,
                    Arc::new(side),
                    executor,
                )?,
                None => follow_owner(contact, secret, store, Arc::new(side), executor),
            };
            this.problem = None;
            this.follow = Some(Arc::new(follow));
            cx.notify();
            Ok(())
        })?
    }

    /// Listens for the calls of the owner, on a computer that waits for them.
    async fn start_answering(
        this: &WeakEntity<Self>,
        cx: &mut AsyncApp,
    ) -> Result<Option<Answering>> {
        loop {
            let (is_called, fs, root) = this.read_with(cx, |this, _| {
                let folder = &this.eyes.folder;
                let is_called = this.state.is_called && !this.is_stopping;
                (is_called, folder.fs.clone(), folder.root.clone())
            })?;
            if !is_called {
                return Ok(None);
            }
            match Answering::again(&fs, &root, cx).await {
                Ok(answering) => return Ok(Some(answering)),
                Err(error) => {
                    log::warn!("Thock: the vault's owner can't call here: {error:#}");
                    this.update(cx, |this, cx| {
                        this.problem = Some(format!("The owner can't call here: {error:#}").into());
                        cx.notify();
                    })?;
                }
            }
            cx.background_executor().timer(TRY_AGAIN).await;
        }
    }

    /// Writes down what was put off, when the vault is closed: without its new
    /// base, a file edited before the next start would look like an edit made on
    /// two computers.
    fn save_the_rest(&mut self, cx: &App) -> Task<()> {
        if self.is_stopping || !(self.save_soon || self.must_save) {
            return Task::ready(());
        }
        self.save_soon = false;
        self.must_save = false;
        let (state, saver) = (self.state.clone(), self.saver.clone());
        let to_flush = std::mem::take(&mut self.to_flush);
        let executor = cx.background_executor().clone();
        cx.background_spawn(async move {
            saver.save(state, to_flush, &executor).await.log_err();
        })
    }

    fn add_project(&mut self, project: &Entity<Project>, cx: &mut Context<Self>) {
        self.projects.retain(|known| known.upgrade().is_some());
        if self.projects.contains(&project.downgrade()) {
            return;
        }
        self.projects.push(project.downgrade());
        self.changed_paths.unbounded_send(String::new()).ok();
        cx.subscribe(project, |this, project, event, cx| {
            let project::Event::WorktreeUpdatedEntries(id, changes) = event else {
                return;
            };
            let is_vault = project
                .read(cx)
                .worktree_for_id(*id, cx)
                .is_some_and(|worktree| *worktree.read(cx).abs_path() == *this.eyes.folder.root);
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

    fn projects(&self) -> Vec<Entity<Project>> {
        self.projects
            .iter()
            .filter_map(WeakEntity::upgrade)
            .collect()
    }

    fn is_unsaved(&self, path: &str, cx: &App) -> bool {
        let file = self.eyes.folder.path(path);
        self.projects()
            .iter()
            .any(|project| has_unsaved_text(project, &file, cx))
    }

    /// The project whose editor has unsaved text for the file, or has it open,
    /// or any: the one that is asked before the file is changed.
    fn project_with(&self, path: &str, cx: &App) -> Option<Entity<Project>> {
        let file = self.eyes.folder.path(path);
        let projects = self.projects();
        projects
            .iter()
            .find(|project| has_unsaved_text(project, &file, cx))
            .or_else(|| {
                projects
                    .iter()
                    .find(|project| crate::sync_write::open_buffer(project, &file, cx).is_some())
            })
            .or_else(|| projects.first())
            .cloned()
    }

    fn known_paths(&self) -> Vec<String> {
        let paths = self.state.computer.paths().iter();
        paths
            .filter(|(_, state)| state.base().is_some() || state.sent().is_some())
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// The link, once changes go both ways on it.
    fn open_link(&self) -> Option<&Link> {
        self.connection
            .as_ref()
            .filter(|connection| connection.is_caught_up && connection.link.is_open())
            .map(|connection| &connection.link)
    }

    /// Ends the connection as the end of the process does.
    #[cfg(test)]
    pub(crate) fn hang_up_for_test(&self) {
        if let Some(connection) = &self.connection {
            connection.link.abort();
        }
    }

    // --- asking the rules ---

    /// Tells the rules what is at each path now and sorts their answers.
    fn ask(&mut self, looked: Vec<(String, LocalFile)>, cx: &mut Context<Self>) -> Answers {
        let mut answers = Answers::default();
        for (path, mut local) in looked {
            local.unsaved = self.is_unsaved(&path, cx);
            let actions = self.state.computer.local_changed(&path, &local, new_stamp);
            self.note(&path, &local);
            self.sort(actions, &mut answers, cx);
        }
        self.save_soon = true;
        cx.notify();
        answers
    }

    fn sort(&mut self, actions: Vec<EditorAction>, answers: &mut Answers, cx: &mut Context<Self>) {
        for action in actions {
            match &action {
                EditorAction::SendPut(put) => {
                    self.sent.insert(put.id.clone(), put.path.clone());
                    self.flush_before_saving(&put.path);
                    self.must_save = true;
                    answers.sends.push(action);
                }
                EditorAction::SendDelete(delete) => {
                    self.sent.insert(delete.id.clone(), delete.path.clone());
                    self.flush_before_saving(&delete.path);
                    self.must_save = true;
                    answers.sends.push(action);
                }
                EditorAction::ReplaceFile { .. } | EditorAction::DeleteLocalFile { .. } => {
                    answers.replacements.push(action)
                }
                EditorAction::Notify(notice) => self.tell(notice, cx),
            }
        }
    }

    /// A file that can't be read now was flushed when its change was sent the
    /// first time. It must not keep the record from being written.
    fn flush_before_saving(&mut self, path: &str) {
        if !self.unreadable.contains(path) {
            self.to_flush.insert(path.to_string());
        }
    }

    /// Keeps count of what waits to be on the owner.
    fn note(&mut self, path: &str, local: &LocalFile) {
        if local.unreadable {
            self.unreadable.insert(path.to_string());
            return;
        }
        self.unreadable.remove(path);
        let is_waiting = self.state.computer.paths().get(path).is_some_and(|state| {
            state.sent().is_some()
                || (state.refused().is_none() && local.hash.as_deref() != state.base())
        });
        if !is_waiting {
            self.state.waiting.remove(path);
        } else if !self.state.waiting.contains_key(path) {
            self.state.waiting.insert(path.to_string(), Utc::now());
        }
        if local.hash.is_none() {
            // The person has dealt with it. One that is still on its way here
            // has no base yet.
            let is_dealt_with = self
                .state
                .computer
                .paths()
                .get(path)
                .is_some_and(|state| state.base().is_some() || state.aside().is_none());
            if is_dealt_with {
                self.state.second_versions.remove(path);
            }
        }
    }

    fn tell(&mut self, notice: &EditorNotice, cx: &mut Context<Self>) {
        match notice {
            // The status lists it.
            EditorNotice::CouldNotBeSent { path, sentence } => {
                log::warn!("Thock: {path} could not be sent: {sentence}");
            }
            EditorNotice::KeptBoth {
                path,
                second_version,
            } => {
                let second_version = second_version.clone().unwrap_or_else(|| path.clone());
                if let Some(made) = &mut self.state.restoring {
                    made.insert(second_version);
                    return;
                }
                let made_before = self
                    .state
                    .second_versions
                    .insert(second_version, Utc::now())
                    .is_some();
                // It repeats with every save until the typing stops. A folder
                // that was joined with files of its own can make many at once,
                // which the status counts.
                if !made_before && !self.state.computer.is_reconciling() {
                    let owner = &self.state.owner_name;
                    let note = Path::new(path)
                        .file_stem()
                        .map_or_else(|| path.clone(), |stem| stem.to_string_lossy().into_owned());
                    self.say(
                        format!("{owner} also changed {note}; your version is beside it"),
                        cx,
                    );
                }
            }
        }
    }

    fn say(&self, message: String, cx: &mut Context<Self>) {
        cx.emit(ManualSyncFinished {
            message: message.into(),
            icon: IconName::Info,
        });
    }

    // --- the Thock Agent ---

    /// Keeps what the owner lets this computer use the Thock Agent with, and
    /// says so, after which the owner no longer has it.
    pub(crate) fn keep_agent_credential(
        &mut self,
        id: String,
        credential: Secret,
        cx: &mut Context<Self>,
    ) {
        let Some(link) = self.connection.as_ref().map(|open| open.link.clone()) else {
            return;
        };
        let vault_id = self.state.vault_id.clone();
        let earlier = std::mem::replace(&mut self.agent_task, Task::ready(()));
        self.agent_task = cx.spawn(async move |this, cx| {
            earlier.await;
            let kept = agent_credential::write_own(&vault_id, &credential, cx).await;
            match kept {
                Ok(()) => {
                    link.send(Message::HaveAgentCredential { id });
                    cx.update(agent_credential::changed);
                }
                Err(error) => {
                    log::error!("Thock: couldn't keep the agent credential: {error:#}");
                    this.update(cx, |this, cx| {
                        let owner = &this.state.owner_name;
                        let message = format!(
                            "{owner} lets this computer use the Thock Agent, but that couldn't \
                             be saved here: {error:#}"
                        );
                        this.say(message, cx);
                    })
                    .ok();
                }
            }
        });
    }

    fn drop_agent_credential(&mut self, cx: &mut Context<Self>) {
        let vault_id = self.state.vault_id.clone();
        let earlier = std::mem::replace(&mut self.agent_task, Task::ready(()));
        self.agent_task = cx.spawn(async move |_, cx| {
            earlier.await;
            agent_credential::give_up(&vault_id, cx).await;
        });
    }

    // --- the connection ---

    fn connected(&mut self, number: u64, welcome: Welcome, link: Link, cx: &mut Context<Self>) {
        self.disconnected();
        let computer = &mut self.state.computer;
        // Without a place there was nothing to lose: this computer only just
        // joined, or a reconciling was cut short.
        let was_in_step = !computer.position().check.is_empty();
        computer.connection_opened(welcome.continues);
        if !welcome.continues && was_in_step {
            log::warn!("Thock: the owner's record doesn't go on from where this copy was");
            self.state.restoring.get_or_insert_default();
        }
        self.state.epoch = welcome.epoch;
        self.state.last_connected = Some(Utc::now());
        self.not_connected = None;
        self.connection = Some(Connection {
            number,
            link,
            has_every_row: false,
            is_caught_up: false,
        });
        self.must_save = true;
        cx.notify();
    }

    fn disconnected(&mut self) {
        if self.connection.take().is_none() {
            return;
        }
        self.state.computer.connection_dropped();
        self.state.last_connected = Some(Utc::now());
        self.save_soon = true;
        self.offered_secrets.clear();
        self.offer = None;
        self.sent.clear();
        self.wanted.clear();
        self.fetching.clear();
    }

    fn want(&mut self, path: String, hash: String) {
        if self.open_link().is_none() || self.fetching.contains_key(&path) {
            // It is wanted again when that one is here, or at the next
            // comparison.
            return;
        }
        let size = self
            .sizes
            .get(&path)
            .filter(|(known, _)| *known == hash)
            .map(|(_, size)| *size);
        self.wanted.insert(path, Wanted { hash, size });
    }

    /// The next file to ask for: notes before everything else, smallest first
    /// (§7.5).
    fn next_wanted(&self) -> Option<(String, Wanted)> {
        fn rank(path: &str, wanted: &Wanted) -> (u8, u64) {
            let kind = match path {
                CONFIG => 1,
                _ if is_note(path) => 0,
                _ => 2,
            };
            (kind, wanted.size.unwrap_or(u64::MAX))
        }
        let (path, wanted) = self
            .wanted
            .iter()
            .min_by_key(|(path, wanted)| rank(path, wanted))?;
        let is_large = |path: &str, hash: &str| {
            self.sizes
                .get(path)
                .is_none_or(|(known, size)| known != hash || *size > LARGE_FILE)
        };
        if rank(path, wanted).0 > 0 && self.fetching.keys().any(|path| is_note(path)) {
            return None;
        }
        let large = self
            .fetching
            .iter()
            .filter(|(path, hash)| is_large(path, hash))
            .count();
        let has_room = if is_large(path, &wanted.hash) {
            large == 0
        } else {
            self.fetching.len() - large < SMALL_FETCHES
        };
        has_room.then(|| (path.clone(), wanted.clone()))
    }

    /// Whether a new copy must wait for its settings. With them the folder is a
    /// vault, and the app makes today's note in it, which must not get ahead of
    /// the owner's.
    fn is_too_early_for(&self, path: &str, expected: Option<&str>) -> bool {
        path == CONFIG
            && expected.is_none()
            && self
                .wanted
                .keys()
                .chain(self.fetching.keys())
                .any(|path| path != CONFIG && is_note(path))
    }

    /// Lets everything that looks for a vault when a folder is opened look
    /// again.
    fn became_a_vault(&self, cx: &mut Context<Self>) {
        for project in self.projects() {
            let worktree = project.read(cx).visible_worktrees(cx).next();
            if let Some(id) = worktree.map(|worktree| worktree.read(cx).id()) {
                project.update(cx, |_, cx| cx.emit(project::Event::WorktreeAdded(id)));
            }
        }
    }

    fn start_fetches(&mut self, cx: &mut Context<Self>) {
        while let Some((path, wanted)) = self.next_wanted() {
            self.wanted.remove(&path);
            let Some(connection) = &self.connection else {
                return;
            };
            let number = connection.number;
            let fetch = connection
                .link
                .fetch(path.clone(), wanted.hash.clone(), wanted.size);
            self.fetching.insert(path.clone(), wanted.hash.clone());
            let events = self.eyes.events.clone();
            cx.background_spawn(async move {
                let fetched = Event::Fetched {
                    connection: number,
                    path,
                    hash: wanted.hash,
                    result: fetch.await,
                };
                // Fails only when the vault was closed.
                events.unbounded_send(fetched).ok();
            })
            .detach();
        }
    }

    /// Sends what the rules said to send. What is lost on the way is sent
    /// again after the next catching up, because the state remembers it.
    fn send(&self, sends: Vec<EditorAction>) {
        let Some(link) = self.open_link() else {
            return;
        };
        for action in sends {
            match action {
                EditorAction::SendPut(change) => {
                    let seen = lock(&self.eyes.seen).get(&change.path).cloned();
                    // When the file has moved on its size doesn't matter, as
                    // long as it isn't none: the owner may ask for the content,
                    // and hears that it is gone.
                    let size = seen
                        .filter(|seen| seen.hash == change.content_hash)
                        .map_or(1, |seen| seen.size);
                    let file = self.eyes.folder.path(&change.path);
                    link.put(change, size, file);
                }
                EditorAction::SendDelete(change) => link.delete(change),
                _ => {}
            }
        }
    }

    /// Tries to reach the owner now instead of after the pause.
    fn nudge(&self) {
        if self.connection.is_none()
            && let Some(follow) = &self.follow
        {
            follow.nudge();
        }
    }

    // --- status ---

    pub fn status(&self, now: DateTime<Utc>) -> CopyStatus {
        let paths = self.state.computer.paths();
        CopyStatus {
            owner: self.state.owner_name.clone().into(),
            is_connected: self.open_link().is_some(),
            is_looking: match &self.not_connected {
                None => true,
                Some(LinkError::Refused(refusal)) => refusal.code == RefusalCode::NotReady,
                Some(_) => false,
            },
            last_connected: self.state.last_connected,
            silent_port: match &self.not_connected {
                Some(LinkError::NoAnswer { port, .. }) => Some(*port),
                _ => None,
            },
            refusal: match &self.not_connected {
                Some(LinkError::Refused(refusal)) if refusal.code != RefusalCode::NotReady => {
                    Some(refusal.sentence.clone().into())
                }
                Some(error @ LinkError::NotTheOwner(_)) => Some(error.to_string().into()),
                _ => None,
            },
            problem: self.problem.clone(),
            waiting: self.state.waiting.len(),
            oldest_waiting: self.state.waiting.values().min().copied(),
            arriving: self.wanted.len() + self.fetching.len(),
            refused: paths
                .iter()
                .filter_map(|(path, state)| {
                    let refused = state.refused()?;
                    Some((path.clone(), refused.sentence.clone().into()))
                })
                .collect(),
            not_placed: self
                .not_placed
                .iter()
                .map(|(path, sentence)| (path.clone(), sentence.clone()))
                .collect(),
            restored: self
                .state
                .restored
                .clone()
                .filter(|restored| restored.is_recent(now)),
        }
    }

    /// The files of which the owner's newest version isn't here.
    pub fn never_arrived(&self) -> Vec<String> {
        self.state.computer.not_here_yet()
    }

    /// The last epoch the owner named.
    pub fn epoch(&self) -> u64 {
        self.state.epoch
    }

    /// Whether this computer waits for its owner to call.
    pub(crate) fn is_called(&self) -> bool {
        self.state.is_called
    }

    pub(crate) fn former(&self) -> Option<&Former> {
        self.state.former.as_ref()
    }

    /// The connection, once everything went both ways on it and nothing waits.
    pub(crate) fn settled_link(&self) -> Option<Link> {
        let is_settled = self.state.waiting.is_empty()
            && self.wanted.is_empty()
            && self.fetching.is_empty()
            && !self.state.computer.is_reconciling();
        self.open_link().filter(|_| is_settled).cloned()
    }

    /// Lets the owner get `files`, by their hashes, beside those of the vault.
    pub(crate) fn hand_out(&self, files: HashMap<String, PathBuf>) {
        *lock(&self.handed) = files;
    }

    /// Where a former owner sends the computers it used to have.
    pub(crate) fn moved(&self) -> Option<Moved> {
        Some(Moved {
            epoch: self.state.former.as_ref()?.epoch,
            owner: self.state.contact.clone(),
        })
    }

    /// The owner's name.
    pub fn owner(&self) -> &str {
        &self.state.owner_name
    }

    pub fn folder(&self) -> &Path {
        &self.eyes.folder.root
    }
}

/// Passes on the paths that changed once the vault's files rest.
async fn quiet_events(
    mut changed: mpsc::UnboundedReceiver<String>,
    events: mpsc::UnboundedSender<Event>,
    executor: BackgroundExecutor,
) {
    while let Some(first) = changed.next().await {
        let mut paths = BTreeSet::from([first]);
        let started = executor.now();
        while executor.now().saturating_duration_since(started) < EVENTS_LIMIT {
            select_biased! {
                path = changed.next() => match path {
                    Some(path) => {
                        paths.insert(path);
                    }
                    None => return,
                },
                _ = executor.timer(EVENTS_SETTLE).fuse() => break,
            }
        }
        if events.unbounded_send(Event::Look(paths)).is_err() {
            return;
        }
    }
}

/// Notices that this computer is on another network, or was asleep.
struct Network {
    route: Option<IpAddr>,
    at: SystemTime,
}

impl Network {
    fn has_changed(&mut self, route: Option<IpAddr>, at: SystemTime) -> bool {
        let slept = at
            .duration_since(self.at)
            .is_ok_and(|passed| passed > 3 * NETWORK_EVERY);
        let moved = route.is_some() && route != self.route;
        self.at = at;
        self.route = route;
        moved || slept
    }
}

/// The address this computer would reach another network from. Nothing is sent.
fn route() -> Option<IpAddr> {
    if cfg!(test) {
        return None;
    }
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("10.255.255.255:1").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

async fn watch_network(this: WeakEntity<EditorSync>, cx: &mut AsyncApp) {
    let look = || cx.background_spawn(async { (route(), SystemTime::now()) });
    let (route, at) = look().await;
    let mut network = Network { route, at };
    loop {
        cx.background_executor().timer(NETWORK_EVERY).await;
        let (route, at) = look().await;
        if !network.has_changed(route, at) {
            continue;
        }
        let told = this.read_with(cx, |this, _| match &this.connection {
            // It hangs on an address this computer may no longer have, and
            // that would only be noticed after a minute of silence.
            Some(connection) => connection.link.abort(),
            None => this.nudge(),
        });
        if told.is_err() {
            return;
        }
    }
}

/// Hands what the connection brings to the loop.
struct Side {
    events: mpsc::UnboundedSender<Event>,
    executor: BackgroundExecutor,
    connections: Mutex<u64>,
    handed: Arc<Mutex<HashMap<String, PathBuf>>>,
}

struct Ear {
    connection: u64,
    handed: Arc<Mutex<HashMap<String, PathBuf>>>,
    events: mpsc::UnboundedSender<Event>,
}

// Sending fails only when the vault was closed, which also ends the connection.
impl EditorSide for Side {
    fn standing(&self) -> BoxFuture<'static, Result<Standing>> {
        let (sender, standing) = oneshot::channel();
        self.events.unbounded_send(Event::Standing(sender)).ok();
        async move { Ok(standing.await?) }.boxed()
    }

    fn connected(&self, welcome: Welcome, link: Link) -> Arc<dyn LinkHandler> {
        let connection = {
            let mut connections = lock(&self.connections);
            *connections += 1;
            *connections
        };
        let events = self.events.clone();
        let ended = link.ended();
        events
            .unbounded_send(Event::Connected(connection, welcome, link))
            .ok();
        self.executor
            .spawn({
                let events = events.clone();
                async move {
                    ended.await;
                    events.unbounded_send(Event::Ended(connection)).ok();
                }
            })
            .detach();
        Arc::new(Ear {
            connection,
            handed: self.handed.clone(),
            events,
        })
    }

    fn not_connected(&self, error: LinkError, _next_try: Duration) {
        self.events.unbounded_send(Event::NotConnected(error)).ok();
    }

    fn contact_changed(&self, contact: OwnerContact) {
        self.events.unbounded_send(Event::Contact(contact)).ok();
    }

    fn moved(&self, moved: Moved) -> BoxFuture<'static, Result<()>> {
        let (sender, saved) = oneshot::channel();
        self.events.unbounded_send(Event::Moved(moved, sender)).ok();
        async move { Ok(saved.await?) }.boxed()
    }
}

impl LinkHandler for Ear {
    fn open_content(&self, _path: String, hash: String) -> BoxFuture<'static, Option<PathBuf>> {
        let file = lock(&self.handed).get(&hash).cloned();
        futures::future::ready(file).boxed()
    }

    fn event(&self, event: LinkEvent) {
        self.events
            .unbounded_send(Event::Link(self.connection, event))
            .ok();
    }
}

// --- the loop ---

struct Loop {
    this: WeakEntity<EditorSync>,
    eyes: Arc<Eyes>,
    received: mpsc::UnboundedReceiver<Event>,
}

/// What the events of one round lead to.
#[derive(Default)]
struct Round {
    paths: BTreeSet<String>,
    contents: Contents,
    is_whole: bool,
    /// The owner's name changed, which the role repeats.
    is_renamed: bool,
    /// Told once the state is saved.
    moved: Vec<oneshot::Sender<()>>,
}

impl Loop {
    /// Ends when it is told to stop or the copy is gone, which is an error.
    async fn run(mut self, cx: &mut AsyncApp) -> Result<()> {
        let mut compare_at = cx.background_executor().now();
        let mut save_at: Option<Instant> = None;
        loop {
            let now = cx.background_executor().now();
            let wake_at = save_at.map_or(compare_at, |save_at| save_at.min(compare_at));
            let mut events = Vec::new();
            select_biased! {
                event = self.received.next() => match event {
                    Some(event) => events.push(event),
                    None => return Ok(()),
                },
                _ = cx
                    .background_executor()
                    .timer(wake_at.saturating_duration_since(now))
                    .fuse() => {}
            }
            while events.len() < EVENTS_AT_ONCE
                && let Ok(event) = self.received.try_recv()
            {
                events.push(event);
            }

            let mut round = Round {
                is_whole: compare_at <= cx.background_executor().now(),
                ..Round::default()
            };
            for event in events {
                if let Event::Stop(stopped) = event {
                    stopped.send(()).ok();
                    return Ok(());
                }
                self.take(event, &mut round, cx)?;
            }
            if round.is_whole || self.this.read_with(cx, |this, _| this.can_catch_up())? {
                let pause = match self.compare(false, &mut round.contents, cx).await {
                    Ok(()) => COMPARE_EVERY,
                    Err(error) => {
                        // Nothing is concluded from files that can't be seen.
                        log::warn!("Thock: this copy couldn't be read: {error:#}");
                        TRY_AGAIN
                    }
                };
                self.this.update(cx, |this, cx| {
                    this.problem = (pause == TRY_AGAIN)
                        .then(|| "The vault's folder couldn't be read".into())
                        .or_else(|| this.problem.take_if(|_| this.follow.is_none()));
                    cx.notify();
                })?;
                compare_at = cx.background_executor().now() + pause;
            }
            self.settle(round.paths, &mut round.contents, cx).await?;
            if self.this.read_with(cx, |this, _| this.can_finish())? {
                self.compare(true, &mut round.contents, cx).await.log_err();
            }
            self.give_back(round.contents, cx).await?;
            self.this.update(cx, |this, cx| this.start_fetches(cx))?;
            self.save_if_needed(cx).await?;
            for saved in round.moved {
                // The connection it was heard on may be gone.
                saved.send(()).ok();
            }
            if round.is_renamed {
                let projects = self.this.read_with(cx, |this, _| this.projects())?;
                for project in projects {
                    cx.update(|cx| vault_role::reload(&project, cx)).await;
                }
            }

            let offer = self.this.update(cx, |this, _| {
                let is_in_step =
                    this.open_link().is_some() && !this.state.computer.is_reconciling();
                this.offer.take_if(|_| is_in_step)
            })?;
            if let Some(offer) = offer
                && taking::take(&self, offer, cx).await?
            {
                return Ok(());
            }

            let now = cx.background_executor().now();
            let is_unsaved = self.this.read_with(cx, |this, _| this.save_soon)?;
            save_at = match save_at {
                _ if !is_unsaved => None,
                Some(at) if at <= now => {
                    self.save(cx).await?;
                    None
                }
                Some(at) => Some(at),
                None => Some(now + SAVE_DELAY),
            };
        }
    }

    /// Tells the rules of one event. Whatever that allows is found out when the
    /// paths of the round are asked about.
    fn take(&self, event: Event, round: &mut Round, cx: &mut AsyncApp) -> Result<()> {
        self.this.update(cx, |this, cx| match event {
            Event::Look(paths) => {
                for path in paths {
                    if path.is_empty() {
                        round.is_whole = true;
                        continue;
                    }
                    // What was in a folder that is gone.
                    let known = this.state.computer.paths();
                    round.paths.extend(
                        known
                            .range(format!("{path}/")..)
                            .map(|(other, _)| other)
                            .take_while(|other| is_within(other, &path))
                            .cloned(),
                    );
                    round.paths.insert(path);
                }
                this.nudge();
            }
            Event::Standing(answer) => {
                let standing = Standing {
                    vault_id: this.state.vault_id.clone(),
                    epoch: this.state.epoch,
                    position: this.state.computer.position(),
                };
                answer.send(standing).ok();
            }
            Event::Connected(number, welcome, link) => this.connected(number, welcome, link, cx),
            Event::Link(number, event) => {
                let connection = this.connection.as_ref();
                if connection.is_some_and(|connection| connection.number == number) {
                    this.heard(event, round, cx);
                }
            }
            Event::Ended(number) => {
                let connection = this.connection.as_ref();
                if connection.is_some_and(|connection| connection.number == number) {
                    this.disconnected();
                    cx.notify();
                }
            }
            Event::NotConnected(error) => {
                this.disconnected();
                if matches!(&error, LinkError::Refused(refusal)
                    if refusal.code == RefusalCode::UnknownComputer)
                {
                    // The owner ends the credential of a computer it takes off
                    // its list, and can't tell it so any more.
                    this.drop_agent_credential(cx);
                }
                // A connection that was lost says nothing about the next try.
                if !matches!(error, LinkError::Lost(_)) {
                    this.not_connected = Some(error);
                }
                cx.notify();
            }
            Event::Contact(contact) => {
                round.is_renamed |= this.state.owner_name != contact.name;
                this.state.owner_name = contact.name.clone();
                this.state.contact = contact;
                this.must_save = true;
                cx.notify();
            }
            Event::Moved(moved, saved) => {
                round.is_renamed = true;
                round.moved.push(saved);
                this.state.owner_name = moved.owner.name.clone();
                this.state.contact = moved.owner;
                this.state.epoch = moved.epoch;
                this.must_save = true;
                cx.notify();
            }
            Event::HistorySent => {
                if let Some(former) = &mut this.state.former {
                    former.has_history = false;
                }
                this.must_save = true;
                cx.notify();
            }
            Event::Fetched {
                connection,
                path,
                hash,
                result,
            } => {
                if this
                    .connection
                    .as_ref()
                    .is_some_and(|open| open.number == connection)
                {
                    this.fetching.remove(&path);
                }
                match result {
                    Ok(file) => {
                        round
                            .contents
                            .insert(path.clone(), (hash, Content::File(file)));
                        round.paths.insert(path);
                    }
                    Err(TransferError::NoRoom(sentence)) => {
                        this.not_placed.insert(path, sentence.into());
                    }
                    // It is wanted again after the next catching up, with the
                    // row of its new content, or at the next comparison.
                    Err(error) => {
                        log::debug!("Thock: {path} didn't arrive: {error}");
                        // That row may have come already, while this was still
                        // on its way.
                        if this
                            .sizes
                            .get(&path)
                            .is_some_and(|(newest, _)| *newest != hash)
                        {
                            round.paths.insert(path);
                        }
                    }
                }
                cx.notify();
            }
            Event::Stop(_) => {}
        })
    }

    /// Compares every file with what the owner is known to have, which is also
    /// how a catching up ends, and reconciling when `is_finishing`.
    async fn compare(
        &self,
        is_finishing: bool,
        contents: &mut Contents,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let known = self.this.read_with(cx, |this, _| this.known_paths())?;
        let eyes = self.eyes.clone();
        let whole = cx
            .background_spawn(async move { eyes.look_at_all(known, false).await })
            .await?;
        let answers = self
            .this
            .update(cx, |this, cx| this.ask_all(whole.files, is_finishing, cx))?;
        self.carry_out(answers, contents, cx).await
    }

    /// Asks about every path as its file is now, and does what the rules say.
    async fn settle(
        &self,
        paths: BTreeSet<String>,
        contents: &mut Contents,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let eyes = self.eyes.clone();
        let looked = cx
            .background_spawn(async move {
                let mut all = BTreeSet::new();
                for path in paths {
                    all.extend(eyes.expand(&path).await);
                }
                let mut looked = Vec::new();
                for path in all {
                    let local = eyes.look(&path, false, false).await;
                    looked.push((path, local));
                }
                looked
            })
            .await;
        let answers = self.this.update(cx, |this, cx| this.ask(looked, cx))?;
        self.carry_out(answers, contents, cx).await
    }

    async fn carry_out(
        &self,
        answers: Answers,
        contents: &mut Contents,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        self.save_if_needed(cx).await?;
        self.this
            .read_with(cx, |this, _| this.send(answers.sends))?;
        let mut replacements = answers.replacements;
        replacements.sort_by_key(
            |action| matches!(action, EditorAction::ReplaceFile { path, .. } if path == CONFIG),
        );
        for action in replacements {
            let path = match &action {
                EditorAction::ReplaceFile { path, .. }
                | EditorAction::DeleteLocalFile { path, .. } => path.clone(),
                _ => continue,
            };
            let content = contents.remove(&path);
            match self.replace(action, content, cx).await {
                Ok(Some(content)) => {
                    contents.insert(path, content);
                }
                Ok(None) => {}
                Err(error) => {
                    log::error!("Thock: the owner's {path} couldn't be put in place: {error:#}");
                    let sentence = "It couldn't be written on this computer.";
                    self.this.update(cx, |this, cx| {
                        this.not_placed.insert(path, sentence.into());
                        cx.notify();
                    })?;
                }
            }
        }
        Ok(())
    }

    /// Replaces or deletes one file here. The only place that does.
    ///
    /// The rules allow it for a file whose content the owner holds, which is
    /// `expected`; [`change_file`] makes certain that it still is that content,
    /// with nothing unsaved in an editor, in the same step in which it changes
    /// the file. When it is not, the rules are asked again about what is there
    /// now. Returns the content when it was not used.
    async fn replace(
        &self,
        mut action: EditorAction,
        mut content: Option<(String, Content)>,
        cx: &mut AsyncApp,
    ) -> Result<Option<(String, Content)>> {
        for _ in 0..DECISIONS {
            let (path, expected, hash, change) = match action {
                EditorAction::ReplaceFile {
                    path,
                    expected,
                    hash,
                } => {
                    let is_too_early = self.this.read_with(cx, |this, _| {
                        this.is_too_early_for(&path, expected.as_deref())
                    })?;
                    let change = match &content {
                        _ if is_too_early => {
                            self.this.update(cx, |this, _| this.want(path, hash))?;
                            return Ok(content);
                        }
                        Some((held, Content::Bytes(bytes))) if *held == hash => {
                            FileChange::Write(bytes.clone())
                        }
                        Some((held, Content::File(file))) if *held == hash => {
                            FileChange::MoveIn(file.path().to_path_buf())
                        }
                        _ => {
                            self.this.update(cx, |this, _| this.want(path, hash))?;
                            return Ok(content);
                        }
                    };
                    if let Some(sentence) = self.eyes.make_way(&path).await? {
                        self.this.update(cx, |this, cx| {
                            this.not_placed.insert(path, sentence.into());
                            cx.notify();
                        })?;
                        return Ok(content);
                    }
                    (path, expected, Some(hash), change)
                }
                EditorAction::DeleteLocalFile { path, expected } => {
                    (path, Some(expected), None, FileChange::Delete)
                }
                _ => return Ok(content),
            };
            ensure!(travels(&path), "a path that never travels");
            let project = self
                .this
                .read_with(cx, |this, cx| this.project_with(&path, cx))?
                .context("the vault was closed")?;
            // The time of a received file stays with it when it is moved, so
            // it need not be read again to know what it holds.
            let received = match &change {
                FileChange::MoveIn(staged) => self.eyes.folder.fs.metadata(staged).await?,
                _ => None,
            };
            let file = self.eyes.folder.path(&path);
            match change_file(&project, &file, expected.as_deref(), change, cx).await? {
                FileChangeOutcome::Done => {
                    content = None;
                    if let (Some(received), Some(hash)) = (received, &hash) {
                        let seen = Seen {
                            mtime: received.mtime,
                            size: received.len,
                            hash: hash.clone(),
                        };
                        lock(&self.eyes.seen).insert(path.clone(), seen);
                    }
                    self.this.update(cx, |this, cx| {
                        this.state.computer.taken(&path, hash.as_deref());
                        this.not_placed.remove(&path);
                        this.save_soon = true;
                        if path == CONFIG && expected.is_none() {
                            this.became_a_vault(cx);
                        }
                    })?;
                }
                // It is asked about again when the text is saved.
                FileChangeOutcome::Busy => return Ok(content),
                FileChangeOutcome::Unexpected => {}
            }
            // Something may have come in the meantime: a newer row, or a change
            // of the file.
            let eyes = self.eyes.clone();
            let looked = cx.background_spawn(async move {
                let local = eyes.look(&path, false, false).await;
                (path, local)
            });
            let looked = looked.await;
            let answers = self
                .this
                .update(cx, |this, cx| this.ask(vec![looked], cx))?;
            self.save_if_needed(cx).await?;
            self.this
                .read_with(cx, |this, _| this.send(answers.sends))?;
            match answers.replacements.into_iter().next() {
                Some(next) => action = next,
                None => return Ok(content),
            }
        }
        Ok(content)
    }

    /// Keeps received files that are still wanted, for when they can be put in
    /// place, and removes the others.
    async fn give_back(&self, contents: Contents, cx: &mut AsyncApp) -> Result<()> {
        for (path, (hash, content)) in contents {
            let Content::File(file) = content else {
                continue;
            };
            let is_wanted = self.this.read_with(cx, |this, _| {
                let state = this.state.computer.paths().get(&path);
                state
                    .and_then(|state| state.aside())
                    .is_some_and(|row| row.hash.as_ref() == Some(&hash))
            })?;
            if !is_wanted {
                file.discard(&self.eyes.folder.fs).await;
            }
        }
        Ok(())
    }

    async fn save_if_needed(&self, cx: &mut AsyncApp) -> Result<()> {
        if self.this.read_with(cx, |this, _| this.must_save)? {
            self.save(cx).await?;
        }
        Ok(())
    }

    /// Writes the state down. Nothing the state should remember is done before
    /// that has worked, so this doesn't return until it has.
    async fn save(&self, cx: &mut AsyncApp) -> Result<()> {
        let mut has_failed = false;
        loop {
            let (state, to_flush, saver) = self.this.update(cx, |this, _| {
                this.must_save = false;
                this.save_soon = false;
                let to_flush = std::mem::take(&mut this.to_flush);
                (this.state.clone(), to_flush, this.saver.clone())
            })?;
            let saved = saver.save(state, to_flush.clone(), cx.background_executor());
            let Err(error) = saved.await else {
                if has_failed {
                    self.this.update(cx, |this, cx| {
                        this.problem = None;
                        cx.notify();
                    })?;
                }
                return Ok(());
            };
            has_failed = true;
            log::error!("Thock: {STATE_FILE} couldn't be written: {error:#}");
            self.this.update(cx, |this, cx| {
                this.must_save = true;
                this.to_flush.extend(to_flush);
                this.problem = Some("The record of this copy couldn't be written".into());
                cx.notify();
            })?;
            cx.background_executor().timer(TRY_AGAIN).await;
            if self.this.read_with(cx, |this, _| this.is_stopping)? {
                bail!("this copy was given up");
            }
        }
    }
}

impl EditorSync {
    /// What the owner said. The paths it is about are asked about afterwards,
    /// with their files as they are then.
    fn heard(&mut self, event: LinkEvent, round: &mut Round, cx: &mut Context<Self>) {
        let is_caught_up = self
            .connection
            .as_ref()
            .is_some_and(|connection| connection.is_caught_up);
        let computer = &mut self.state.computer;
        match event {
            LinkEvent::Row {
                row,
                size,
                check,
                content,
            } => {
                let path = row.path.clone();
                self.wanted.remove(&path);
                if let Some(hash) = &row.hash {
                    self.sizes.insert(path.clone(), (hash.clone(), size));
                    if let Some(content) = content {
                        let content = (hash.clone(), Content::Bytes(content));
                        round.contents.insert(path.clone(), content);
                    }
                }
                computer.row_arrived(row, check, &unreadable(), new_stamp);
                if is_caught_up && travels(&path) {
                    round.paths.insert(path);
                }
                self.must_save = true;
            }
            LinkEvent::CaughtUp { .. } => {
                if let Some(connection) = &mut self.connection {
                    connection.has_every_row = true;
                }
            }
            LinkEvent::Result(result) => {
                let Some(path) = self.sent.remove(&result.id) else {
                    return;
                };
                let is_busy = result.outcome == thock_sync_core::ChangeOutcome::Busy;
                let actions = computer.result_arrived(&path, result, &unreadable(), new_stamp);
                for action in &actions {
                    if let EditorAction::Notify(notice) = action {
                        self.tell(notice, cx);
                    }
                }
                // Asked at once, a busy owner would only be busy again.
                if !is_busy {
                    round.paths.insert(path);
                }
                self.must_save = true;
            }
            LinkEvent::ContentGone { id } => {
                let Some(path) = self.sent.remove(&id) else {
                    return;
                };
                computer.content_gone(&path, &id, &unreadable(), new_stamp);
                round.paths.insert(path);
                self.must_save = true;
            }
            LinkEvent::AgentCredential { id, credential } => {
                self.keep_agent_credential(id, credential, cx)
            }
            LinkEvent::AgentCredentialEnded => self.drop_agent_credential(cx),
            LinkEvent::Handover(message) => self.heard_of_handover(message, cx),
            LinkEvent::Reconciled { .. } | LinkEvent::HaveAgentCredential { .. } => {}
        }
    }

    /// Whether every row has arrived and none was acted on.
    fn can_catch_up(&self) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|connection| connection.has_every_row && !connection.is_caught_up)
    }

    /// Whether reconciling waits for nothing that can still come.
    fn can_finish(&self) -> bool {
        self.state.computer.is_reconciling()
            && self.open_link().is_some()
            && self
                .state
                .computer
                .reconciling_waits_for()
                .into_iter()
                .all(|path| self.unreadable.contains(path))
    }

    /// [`Self::ask`], about every file at once.
    fn ask_all(
        &mut self,
        mut files: BTreeMap<String, LocalFile>,
        is_finishing: bool,
        cx: &mut Context<Self>,
    ) -> Answers {
        for (path, local) in &mut files {
            local.unsaved = self.is_unsaved(path, cx);
        }
        self.not_placed.clear();
        let catches_up = self.can_catch_up();
        let computer = &mut self.state.computer;
        let actions = if is_finishing {
            let Some(actions) = computer.finish_reconciling(&files, new_stamp) else {
                return Answers::default();
            };
            self.reconciled(cx);
            actions
        } else if catches_up {
            if let Some(connection) = &mut self.connection {
                connection.is_caught_up = true;
            }
            self.must_save = true;
            computer.caught_up(&files, new_stamp)
        } else {
            computer.compare_all(&files, new_stamp)
        };
        let paths: Vec<String> = self.state.computer.paths().keys().cloned().collect();
        for path in paths {
            let local = files.get(&path).cloned().unwrap_or_default();
            self.note(&path, &local);
        }
        let mut answers = Answers::default();
        self.sort(actions, &mut answers, cx);
        self.save_soon = true;
        cx.notify();
        answers
    }

    fn reconciled(&mut self, cx: &mut Context<Self>) {
        self.must_save = true;
        let Some(made) = self.state.restoring.take() else {
            return;
        };
        let now = Utc::now();
        let restored = Restored {
            at: now,
            second_versions: made.len() as u64,
        };
        if let Some(link) = self.open_link() {
            link.send(Message::Reconciled {
                second_versions: restored.second_versions,
            });
        }
        for path in made {
            self.state.second_versions.insert(path, now);
        }
        self.say(restored.on_a_copy(&self.state.owner_name), cx);
        self.state.restored = Some(restored);
    }
}

// --- joining ---

/// A vault this computer has just begun to keep a copy of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Joined {
    pub folder: PathBuf,
    pub owner: String,
}

/// How often an owner that is still reading its vault is asked again.
const NOT_READY_TRIES: usize = 20;
const NOT_READY_PAUSE: Duration = Duration::from_secs(1);

/// `thock::JoinVault`: uses `invite` to make `folder` a copy of its owner's
/// vault. Nothing in the folder is changed: in one that already holds this
/// vault, every file that differs is sent to the owner once the vault is open.
/// Opening it is the caller's to do.
pub fn join(
    invite: ComputerInvite,
    folder: PathBuf,
    own_name: String,
    fs: Arc<dyn Fs>,
    cx: &mut App,
) -> Task<Result<Joined>> {
    cx.spawn(async move |cx| {
        ensure!(
            cx.update(|cx| computer_service::is_switched_on(cx)),
            "Other computers are switched off in the settings."
        );
        // A Thock that is at work in the folder would write over the new state.
        let holder = cx.update(|cx| headless::holder(cx));
        let _lock = cx
            .background_spawn({
                let folder = folder.clone();
                async move { hold_for_joining(&folder, holder) }
            })
            .await?;
        ensure_not_moving_here(&fs, &folder).await?;
        // Everything that can be wrong with the folder is found out before the
        // link is used up.
        let held = held_vault(&fs, &folder).await?;
        let executor = cx.background_executor().clone();
        let mut tries = NOT_READY_TRIES;
        let paired = loop {
            match pair_with_owner(&invite, &own_name, &executor).await {
                Err(LinkError::Refused(refusal))
                    if refusal.code == RefusalCode::NotReady && tries > 0 =>
                {
                    tries -= 1;
                    executor.timer(NOT_READY_PAUSE).await;
                }
                paired => break paired?,
            }
        };
        let joined = Joined {
            folder: folder.clone(),
            owner: paired.contact.name.clone(),
        };
        let (contact, secret, vault_id) = (
            paired.contact.clone(),
            paired.secret.clone(),
            paired.vault_id.clone(),
        );
        let made = async {
            if held.is_some_and(|held| held != paired.vault_id) {
                bail!(
                    "This folder holds another vault than the one on {}. Choose an empty one.",
                    paired.contact.name
                );
            }
            make_copy(&fs, &folder, paired, false, cx).await
        };
        if let Err(error) = made.await {
            // Its owner must not go on listing a computer that has no copy.
            ask_to_be_forgotten(&contact, &secret, vault_id, &executor)
                .await
                .log_err();
            return Err(error);
        }
        Ok(joined)
    })
}

/// Holds a folder that is a vault already. Nobody can hold one that isn't.
fn hold_for_joining(folder: &Path, holder: Holder) -> Result<Option<Arc<VaultLock>>> {
    if !vault_lock::is_vault_folder(folder) {
        return Ok(None);
    }
    match vault_lock::take_here(folder, holder, true) {
        Ok(TakenHere::Lock(lock)) => Ok(Some(lock)),
        Ok(TakenHere::HeldBy(_) | TakenHere::LeftByService) => {
            bail!("Another Thock on this computer has this folder open. Close it first.")
        }
        // Where locks don't work the vault opens without one as well.
        Err(error) => {
            log::warn!("Thock: {error:#}");
            Ok(None)
        }
    }
}

/// The id of the vault in `folder`, or `None` when the folder is empty or
/// missing. Fails for a folder that can't become a copy.
async fn held_vault(fs: &Arc<dyn Fs>, folder: &Path) -> Result<Option<String>> {
    ensure!(
        folder.is_absolute() && folder.parent().is_some(),
        "Choose a folder for the vault."
    );
    for outer in folder.ancestors().skip(1) {
        ensure!(
            !fs.is_file(&outer.join(".thock/config.toml")).await,
            "This folder is inside another vault. Choose one outside it."
        );
    }
    let Some(metadata) = fs.metadata(folder).await? else {
        return Ok(None);
    };
    ensure!(metadata.is_dir, "This is a file. Choose a folder.");
    if let Some(state) = vault_role::state_text(fs, folder).await?
        && let Ok(state) = CopyState::parse(&state)
    {
        return Ok(Some(state.vault_id));
    }
    // A computer that was the vault's owner itself.
    match recorded_vault_id(fs, folder).await? {
        Some(vault_id) => Ok(Some(vault_id)),
        None if is_as_good_as_empty(fs, folder).await? => Ok(None),
        None => bail!(
            "This folder already has something in it that isn't a copy of this vault. Choose an \
             empty one."
        ),
    }
}

/// Whether there is no file in `folder` but what the Finder leaves in every
/// folder it has shown. A joining that failed can leave empty folders.
async fn is_as_good_as_empty(fs: &Arc<dyn Fs>, folder: &Path) -> Result<bool> {
    let mut entries = fs.read_dir(folder).await?;
    while let Some(entry) = entries.next().await {
        let entry = entry?;
        let is_nothing = entry.file_name().is_some_and(|name| name == ".DS_Store");
        if !is_nothing && entry != folder.join(".thock") {
            return Ok(false);
        }
    }
    let app_folder = folder.join(".thock");
    if !fs.is_dir(&app_folder).await {
        return Ok(true);
    }
    let lock = folder.join(vault_lock::LOCK_FILE);
    // Of a joining that was cut short.
    let mark = folder.join(vault_role::COPY_FILE);
    let mut folders = vec![app_folder];
    while let Some(folder) = folders.pop() {
        let mut entries = fs.read_dir(&folder).await?;
        while let Some(entry) = entries.next().await {
            let entry = entry?;
            if entry == lock || entry == mark {
                continue;
            }
            match fs.metadata(&entry).await? {
                Some(metadata) if metadata.is_dir && !metadata.is_symlink => folders.push(entry),
                _ => return Ok(false),
            }
        }
    }
    Ok(true)
}

/// Writes what makes `folder` a copy, and starts keeping it in step where it is
/// already open.
async fn make_copy(
    fs: &Arc<dyn Fs>,
    folder: &Path,
    paired: Paired,
    is_called: bool,
    cx: &mut AsyncApp,
) -> Result<()> {
    let state_file = folder.join(STATE_FILE);
    if let Some(sync_folder) = state_file.parent() {
        fs.create_dir(sync_folder)
            .await
            .context("making the vault's folder")?;
    }
    let real = real_folder(fs, folder).await;
    // One that is open must not write its record over the new one.
    if let Some(editor) = cx.update(|cx| open_copy(&real, cx)) {
        editor.update(cx, |editor, cx| editor.stop(cx)).await;
    }
    if let Err(error) = ensure_not_moving_here(fs, folder).await {
        begin_again(&real, cx).await;
        return Err(error);
    }
    let before = vault_role::state_text(fs, folder).await?;
    let before = before.and_then(|before| CopyState::parse(&before).ok());
    let old_entry = before.as_ref().map(|before| before.secret_entry.clone());
    let kept = keep_secret(&paired.name, &paired.secret, cx).await;
    let new_entry = kept.as_ref().ok().cloned();
    let made = match kept {
        Ok(secret_entry) => {
            let state = CopyState {
                schema: SCHEMA,
                role: EDITOR_ROLE.to_string(),
                owner_name: paired.contact.name.clone(),
                vault_id: paired.vault_id,
                epoch: before.as_ref().map_or(0, |before| before.epoch),
                name: paired.name,
                contact: paired.contact,
                secret_entry,
                last_connected: Some(Utc::now()),
                // The bases stay, so what was changed in this folder is known.
                computer: before
                    .as_ref()
                    .map(|before| before.computer.clone())
                    .unwrap_or_default(),
                waiting: before
                    .as_ref()
                    .map(|before| before.waiting.clone())
                    .unwrap_or_default(),
                second_versions: before
                    .as_ref()
                    .map(|before| before.second_versions.clone())
                    .unwrap_or_default(),
                restoring: before.as_ref().and_then(|before| before.restoring.clone()),
                restored: before.and_then(|before| before.restored),
                is_called,
                former: None,
            };
            let written = async {
                let text = serde_json::to_string(&state)?;
                vault_role::mark_as_copy(fs, folder).await?;
                fs.atomic_write_durably(state_file, text)
                    .await
                    .with_context(|| format!("writing {STATE_FILE}"))
            };
            written.await
        }
        Err(error) => Err(error),
    };
    if made.is_err()
        && !vault_role::is_copy_on_disk(fs, folder)
            .await
            .unwrap_or(true)
    {
        vault_role::unmark_as_copy(fs, folder).await.log_err();
    }
    let useless_entry = match &made {
        Ok(()) => old_entry,
        Err(_) => new_entry,
    };
    if let Some(entry) = useless_entry {
        delete_secret(&entry, cx).await.log_err();
    }
    begin_again(&real, cx).await;
    made
}

fn open_copy(folder: &Path, cx: &App) -> Option<Entity<EditorSync>> {
    match cx.try_global::<GlobalCopies>()?.by_vault.get(folder)? {
        Open::Yes(editor) => editor.upgrade(),
        _ => None,
    }
}

// --- giving the copy up ---

/// What became of a copy that was removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    pub owner: String,
    /// The owner no longer lists this computer. When it could not be reached,
    /// it still does.
    pub is_forgotten: bool,
    /// What this computer used the Thock Agent with no longer works, or there
    /// was no such thing.
    pub is_agent_ended: bool,
}

impl EditorSync {
    /// Ends the loop between two events, and the connection. Nothing of the
    /// copy is written afterwards.
    fn stop(&mut self, cx: &mut Context<Self>) -> Task<()> {
        self.is_stopping = true;
        self.follow = None;
        let (stopped, has_stopped) = oneshot::channel();
        self.eyes.events.unbounded_send(Event::Stop(stopped)).ok();
        let loop_task = self.loop_task.take();
        let agent_task = std::mem::replace(&mut self.agent_task, Task::ready(()));
        let saver = self.saver.clone();
        cx.notify();
        cx.spawn(async move |_, cx| {
            select_biased! {
                // Dropped when the loop had already ended.
                _ = has_stopped.fuse() => {}
                _ = cx.background_executor().timer(STOP_DEADLINE).fuse() => {}
            }
            drop(loop_task);
            agent_task.await;
            saver.close().await;
        })
    }

    /// Everything in the vault's folder that the owner doesn't have, by path:
    /// changed files, unsaved text, and what never goes to another computer.
    pub fn only_here(&self, cx: &mut Context<Self>) -> Task<Result<Vec<String>>> {
        let known = self.known_paths();
        let eyes = self.eyes.clone();
        cx.spawn(async move |this, cx| {
            let whole = cx
                .background_spawn(async move { eyes.look_at_all(known, true).await })
                .await?;
            this.read_with(cx, |this, cx| {
                let paths = this.state.computer.paths();
                let mut only_here: BTreeSet<String> = whole.left_out.into_iter().collect();
                for (path, local) in &whole.files {
                    let state = paths.get(path);
                    let is_on_owner = local.hash.is_some()
                        && !local.unreadable
                        && state.is_some_and(|state| {
                            (state.is_confirmed() && state.base() == local.hash.as_deref())
                                // It equals what a row that waits says.
                                || state.aside().is_some_and(|row| row.hash == local.hash)
                        });
                    if !is_on_owner {
                        only_here.insert(path.clone());
                    }
                }
                for (path, state) in paths {
                    let is_deleted_here = state.base().is_some() && !whole.files.contains_key(path);
                    if state.sent().is_some() || (is_deleted_here && state.aside().is_none()) {
                        only_here.insert(path.clone());
                    }
                }
                for project in this.projects() {
                    for buffer in project.read(cx).opened_buffers(cx) {
                        let buffer = buffer.read(cx);
                        if !buffer.is_dirty() {
                            continue;
                        }
                        let path = project::File::from_dyn(buffer.file())
                            .map(|file| language::LocalFile::abs_path(file, cx));
                        let path = path.as_deref().and_then(|path| {
                            path.strip_prefix(&this.eyes.folder.root).ok()?.to_str()
                        });
                        if let Some(path) = path {
                            only_here.insert(path.to_string());
                        }
                    }
                }
                only_here.into_iter().collect()
            })
        })
    }

    /// `thock::RemoveThisCopy`: deletes the copy, folder and all, after telling
    /// the owner to forget this computer if it can be reached. `confirmed` is
    /// what [`Self::only_here`] said when the person agreed to lose it; when
    /// there is more by now, nothing is done.
    pub fn remove(
        editor: &Entity<Self>,
        confirmed: Vec<String>,
        cx: &mut App,
    ) -> Task<Result<Removed>> {
        let editor = editor.clone();
        cx.spawn(async move |cx| {
            let (fs, root) = editor.read_with(cx, |editor, _| {
                let folder = &editor.eyes.folder;
                (folder.fs.clone(), folder.root.clone())
            });
            ensure_not_moving_here(&fs, &root).await?;
            editor.read_with(cx, |editor, _| {
                let is_sending = editor.former().is_some_and(|former| former.has_history);
                ensure!(
                    !is_sending,
                    "This vault's history is still being sent to {}. Remove this copy when that \
                     is done.",
                    editor.state.owner_name
                );
                Ok(())
            })?;
            let vault_id = editor.read_with(cx, |editor, _| editor.state.vault_id.clone());
            check_is_removable(&fs, &root, &vault_id).await?;
            let folder = real_folder(&fs, &root).await;

            let is_agreed = async {
                let only_here = editor.update(cx, |editor, cx| editor.only_here(cx)).await?;
                let unconfirmed: Vec<&String> = only_here
                    .iter()
                    .filter(|path| !confirmed.contains(path))
                    .collect();
                ensure!(
                    unconfirmed.is_empty(),
                    "More has changed here since: {}.",
                    list_of(&unconfirmed)
                );
                anyhow::Ok(())
            };
            is_agreed.await?;

            editor.update(cx, |editor, cx| editor.stop(cx)).await;
            // From here on nothing takes the owner's changes any more. What the
            // person did in the meantime still counts.
            let again = async {
                ensure_not_moving_here(&fs, &root).await?;
                let only_here = editor.update(cx, |editor, cx| editor.only_here(cx)).await?;
                let is_agreed = only_here.iter().all(|path| confirmed.contains(path));
                ensure!(is_agreed, "Something has changed here since. Look again.");
                anyhow::Ok(())
            };
            if let Err(error) = again.await {
                begin_again(&folder, cx).await;
                return Err(error);
            }

            let state = editor.read_with(cx, |editor, _| editor.state.clone());
            let secret = read_secret(&state.secret_entry, cx)
                .await
                .log_err()
                .flatten();
            let executor = cx.background_executor().clone();
            let is_forgotten = match &secret {
                Some(secret) => {
                    let vault_id = state.vault_id.clone();
                    ask_to_be_forgotten(&state.contact, secret, vault_id, &executor)
                        .await
                        .log_err()
                        .is_some()
                }
                None => false,
            };
            passes(Point::Forgotten, cx).await;

            // Closed before it is deleted, so that nothing that watches the
            // vault writes into its folder again.
            close_in_projects(&folder, cx).await;
            check_is_removable(&fs, &root, &vault_id).await?;
            // Telling the owner took a while, in which another program may have
            // saved something here.
            let only_here = editor.update(cx, |editor, cx| editor.only_here(cx)).await?;
            let unconfirmed: Vec<&String> = only_here
                .iter()
                .filter(|path| !confirmed.contains(path))
                .collect();
            // The keys stay with the folder: opened again, the copy goes on where
            // its owner has not heard of this.
            ensure!(
                unconfirmed.is_empty(),
                "{} changed just now, so the folder was left as it is. {}",
                list_of(&unconfirmed),
                if is_forgotten {
                    format!("This computer no longer follows {}.", state.owner_name)
                } else {
                    "Open it again to go on with this copy.".to_string()
                }
            );
            let is_agent_ended = agent_credential::give_up(&state.vault_id, cx).await;
            // The owner's, from a move that was begun here and given up.
            taking::delete_pending(&state.vault_id, cx)
                .await
                .context("deleting the owner's keys")?;
            delete_secret(&state.secret_entry, cx)
                .await
                .context("deleting this computer's key")?;
            delete_copy(&fs, &root, &executor).await?;
            Ok(Removed {
                owner: state.owner_name,
                is_forgotten,
                is_agent_ended,
            })
        })
    }

    /// `thock::KeepAsOwnVault`: the copy follows nobody from now on, keeps every
    /// file and the vault's id, and this computer can be its owner (§11.3).
    pub fn keep_as_own(editor: &Entity<Self>, cx: &mut App) -> Task<Result<()>> {
        let editor = editor.clone();
        cx.spawn(async move |cx| {
            let (fs, root) = editor.read_with(cx, |editor, _| editor.this_folder());
            ensure_not_moving_here(&fs, &root).await?;
            editor.update(cx, |editor, cx| editor.stop(cx)).await;
            let state = editor.read_with(cx, |editor, _| editor.state.clone());
            let folder = real_folder(&fs, &root).await;
            let kept = async {
                ensure_not_moving_here(&fs, &root).await?;
                // The record of the vault's id comes first: while `state.json`
                // still says that this is a copy, nothing reads it.
                start_record(&fs, &root, state.vault_id.clone(), state.epoch + 1).await?;
                // An offer from before would be made again.
                taking::remove_file(&fs, &root.join(crate::handover::OFFER_FILE)).await?;
                crate::bridge_service::forget_local_agents(&fs, &root).await?;
                let state = "{\"schema\":1}\n".to_string();
                fs.atomic_write_durably(root.join(STATE_FILE), state)
                    .await
                    .with_context(|| format!("writing {STATE_FILE}"))
            };
            let kept = kept.await;
            if kept.is_ok() {
                vault_role::unmark_as_copy(&fs, &root).await.log_err();
                taking::delete_pending(&state.vault_id, cx).await.log_err();
                delete_secret(&state.secret_entry, cx).await.log_err();
                let options = RemoveOptions {
                    recursive: true,
                    ignore_if_not_exists: true,
                };
                fs.remove_dir(&root.join(PARTIAL_FOLDER), options)
                    .await
                    .log_err();
            }
            begin_again(&folder, cx).await;
            kept
        })
    }
}

/// Once this computer has begun to take the vault over, only it may have the
/// owner's keys, and what it still needs is in the folder.
async fn ensure_not_moving_here(fs: &Arc<dyn Fs>, root: &Path) -> Result<()> {
    ensure!(
        !fs.is_file(&root.join(taking::TAKING_FILE)).await,
        "This vault is moving to this computer. Wait until that is done. If the status says that \
         it can't be: {}.",
        taking::WAY_OUT
    );
    Ok(())
}

/// The first few of `paths`, for a sentence.
pub(crate) fn list_of(paths: &[&String]) -> String {
    const NAMED: usize = 5;
    let mut text = paths
        .iter()
        .take(NAMED)
        .map(|path| path.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > NAMED {
        text.push_str(&format!(" and {} more", paths.len() - NAMED));
    }
    text
}

/// Whether the folder at `root` may be deleted: it is a copy of the vault
/// `vault_id` by its own record, read now, and no link that leads elsewhere.
async fn check_is_removable(fs: &Arc<dyn Fs>, root: &Path, vault_id: &str) -> Result<()> {
    let metadata = fs
        .metadata(root)
        .await?
        .context("the vault's folder isn't there")?;
    ensure!(
        !metadata.is_symlink,
        "This vault was opened through a link. Open its real folder to remove it."
    );
    ensure!(
        metadata.is_dir && root.parent().is_some() && root != util::paths::home_dir().as_path(),
        "This folder can't be removed."
    );
    for folder in [".thock", ".thock/sync"] {
        let metadata = fs.metadata(&root.join(folder)).await?;
        ensure!(
            metadata.is_some_and(|metadata| metadata.is_dir && !metadata.is_symlink),
            "This folder doesn't look like a copy of a vault, so nothing was deleted."
        );
    }
    let state = CopyState::load(fs, root)
        .await
        .context("This folder doesn't say that it is a copy, so nothing was deleted")?;
    ensure!(
        state.vault_id == vault_id,
        "This folder holds another vault now, so nothing was deleted."
    );
    Ok(())
}

/// Takes the vault out of every window that shows it.
async fn close_in_projects(folder: &Path, cx: &mut AsyncApp) {
    for project in projects_in(folder, cx).await {
        project.update(cx, |project, cx| {
            let worktree = project.visible_worktrees(cx).next();
            if let Some(worktree) = worktree {
                let id = worktree.read(cx).id();
                project.remove_worktree(id, cx);
            }
        });
    }
    cx.update(|cx| {
        cx.default_global::<GlobalCopies>().by_vault.remove(folder);
    });
}

/// How often the folder is deleted again when something was still being written
/// into it.
const DELETE_TRIES: usize = 3;
const DELETE_PAUSE: Duration = Duration::from_millis(500);

/// Deletes the folder of a copy. Links in it are removed, never followed. What
/// says that it is a copy goes last, so that a deletion that was cut short can
/// be done again.
async fn delete_copy(fs: &Arc<dyn Fs>, root: &Path, executor: &BackgroundExecutor) -> Result<()> {
    let mut tries = DELETE_TRIES;
    loop {
        let deleted = async {
            delete_inside(fs, root, ".thock").await?;
            delete_inside(fs, &root.join(".thock"), "sync").await?;
            delete_inside(fs, &root.join(".thock/sync"), "state.json").await?;
            let options = RemoveOptions {
                recursive: true,
                ignore_if_not_exists: true,
            };
            fs.remove_dir(root, options).await
        };
        match deleted.await {
            Ok(()) => return Ok(()),
            Err(error) if tries == 1 => {
                return Err(error.context("Not everything could be deleted"));
            }
            Err(_) => {
                tries -= 1;
                executor.timer(DELETE_PAUSE).await;
            }
        }
    }
}

/// Deletes everything in `folder` but `kept`.
async fn delete_inside(fs: &Arc<dyn Fs>, folder: &Path, kept: &str) -> Result<()> {
    let mut entries = fs.read_dir(folder).await?;
    while let Some(entry) = entries.next().await {
        let entry = entry?;
        if entry.file_name().is_some_and(|name| name == kept) {
            continue;
        }
        let Some(metadata) = fs.metadata(&entry).await? else {
            continue;
        };
        let is_folder = metadata.is_dir && !metadata.is_symlink;
        let options = RemoveOptions {
            recursive: is_folder,
            ignore_if_not_exists: true,
        };
        if is_folder {
            fs.remove_dir(&entry, options).await?;
        } else {
            fs.remove_file(&entry, options).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
