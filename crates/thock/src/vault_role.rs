//! Which part this computer plays for a vault (spec
//! `thock/specs/v65-vault-owner.md` §9.1). The jobs that must run on one
//! computer only ask here before they start, and start or stop when the
//! answer changes.
//!
//! The answer is what `.thock/sync/state.json` says, never a guess: until the
//! file has been read there is no answer, and no such job runs. The same goes
//! for which Thock on this computer acts for the folder, when several have it
//! open (`vault_lock.rs`).

use anyhow::{Context as _, Result, anyhow, ensure};
use fs::Fs;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global, SharedString, Task};
use project::Project;
use serde::Deserialize;
use settings::SettingsStore;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use ui::IconName;
use workspace::Workspace;

use crate::calendar_service::{ManualSyncFinished, show_sync_toast};
use crate::computer_service::COMPUTERS_FILE;
use crate::handover::OFFER_FILE;
use crate::vault::{VAULT_CONFIG_FILE, VAULT_MARKER_DIR};
use crate::vault_lock::{self, Holder, TakenHere, VaultLock};
use crate::vault_sync::STATE_FILE;
use crate::{computer_service, editor_sync::taking, headless};

/// There while the folder is a copy, for when `state.json` can't say so. A vault
/// of this computer's own never has it.
pub(crate) const COPY_FILE: &str = ".thock/sync/copy";

const READ_AGAIN: Duration = Duration::from_secs(5);
/// How often a lock that another Thock holds is asked for again.
const LOCK_AGAIN: Duration = Duration::from_secs(5);
/// How long after the lock's file changed it is looked at. A vault that is
/// being deleted must not get a new one.
const LOCK_SETTLE: Duration = Duration::from_secs(1);
/// How long a service may be gone before a window that was opened meanwhile
/// does its work. Restarting takes it a few seconds.
const SERVICE_GRACE: Duration = Duration::from_secs(60);

/// Where the owner's jobs run while another process holds the vault, for
/// "Runs on …".
const ANOTHER_THOCK: &str = "another Thock on this computer";

const MOVING: &str = "This vault is moving to another computer";
const ANOTHER_IS_MOVING: &str =
    "A vault is moving from here to another computer, and the sign-ins go with it";

/// The part this computer plays for a vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultRole {
    /// No other computer edits the vault.
    Solo,
    /// Other computers edit copies of this one's vault.
    Owner,
    /// The vault here is a copy; `owner` is the owner's name.
    Editor { owner: SharedString },
    /// Another Thock on this computer acts for the vault, and this one only
    /// edits its files (§9.5).
    Viewer,
}

/// The fields of `state.json` that say this vault is a copy. An editing
/// computer writes `"role": "editor"` and `"owner_name"`; the desk's own
/// record of what it published has neither.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RoleOnDisk {
    role: Option<String>,
    owner_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Copy {
    No,
    Of(SharedString),
}

/// Which process acts for the vault's folder.
#[derive(Debug, Clone)]
enum Lock {
    /// Not looked at yet.
    NotKnownYet,
    /// Nobody asks for a lock on this folder.
    NotNeeded,
    /// This process. It never lets go before the vault is closed, unless the
    /// file was deleted and another process locked the next one.
    Here(Arc<VaultLock>),
    Elsewhere,
}

/// Reads the role of one project's vault and tells whoever observes it.
pub struct RoleStore {
    project: Entity<Project>,
    root: Option<PathBuf>,
    /// `None` until `state.json` has been read.
    copy: Option<Copy>,
    is_handing_over: bool,
    /// `state.json` can't be used, so nobody knows whose vault this is.
    is_unreadable: bool,
    lock: Lock,
    load: Option<Task<()>>,
    lock_again: Option<Task<()>>,
    keep_lock: Option<Task<()>>,
    _subscriptions: Vec<gpui::Subscription>,
}

#[derive(Default)]
struct GlobalRoles(HashMap<EntityId, Entity<RoleStore>>);

impl Global for GlobalRoles {}

/// Must come before every service that asks for the role.
pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        let project = workspace.project().clone();
        if !project.read(cx).is_local() {
            return;
        }
        attach(&project, cx);
        let project_id = project.entity_id();
        cx.on_release(move |_, cx| {
            cx.default_global::<GlobalRoles>().0.remove(&project_id);
        })
        .detach();
    })
    .detach();
}

pub(crate) fn attach(project: &Entity<Project>, cx: &mut App) {
    let store = cx.new(|cx| {
        let subscriptions = vec![
            cx.subscribe(project, |this: &mut RoleStore, _, event, cx| match event {
                project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_) => {
                    this.find_vault(cx)
                }
                project::Event::WorktreeUpdatedEntries(_, changes) => {
                    let config = format!("{VAULT_MARKER_DIR}/{VAULT_CONFIG_FILE}");
                    // The folder has just become a vault, the first computer is
                    // connected, or another process has taken the lock.
                    let reasons = [config.as_str(), COMPUTERS_FILE, vault_lock::LOCK_FILE];
                    if changes
                        .iter()
                        .any(|(path, _, _)| reasons.contains(&path.as_unix_str()))
                    {
                        this.look_for_a_lock(cx);
                    }
                    if changes
                        .iter()
                        .any(|(path, _, _)| path.as_unix_str() == vault_lock::LOCK_FILE)
                    {
                        this.keep_the_lock(cx);
                    }
                }
                _ => {}
            }),
            // The switch may have been turned on.
            cx.observe_global::<SettingsStore>(|this, cx| this.look_for_a_lock(cx)),
        ];
        let mut store = RoleStore {
            project: project.clone(),
            root: None,
            copy: None,
            is_handing_over: false,
            is_unreadable: false,
            lock: Lock::NotKnownYet,
            load: None,
            lock_again: None,
            keep_lock: None,
            _subscriptions: subscriptions,
        };
        store.find_vault(cx);
        store
    });
    cx.default_global::<GlobalRoles>()
        .0
        .insert(project.entity_id(), store);
}

#[cfg(test)]
pub(crate) fn detach_for_test(project_id: EntityId, cx: &mut App) {
    cx.default_global::<GlobalRoles>().0.remove(&project_id);
}

fn store(project: &Entity<Project>, cx: &App) -> Option<Entity<RoleStore>> {
    cx.try_global::<GlobalRoles>()?
        .0
        .get(&project.entity_id())
        .cloned()
}

/// The part this computer plays for the project's vault, or `None` while that
/// is still being read.
pub fn vault_role(project: &Entity<Project>, cx: &App) -> Option<VaultRole> {
    let copy = match store(project, cx) {
        Some(store) => {
            let store = store.read(cx);
            match store.lock {
                Lock::NotKnownYet => return None,
                Lock::Elsewhere => return Some(VaultRole::Viewer),
                Lock::NotNeeded | Lock::Here(_) => store.copy.clone()?,
            }
        }
        None => Copy::No,
    };
    if let Copy::Of(owner) = copy {
        return Some(VaultRole::Editor { owner });
    }
    let has_computers = computer_service::is_switched_on(cx)
        && computer_service::service_for_project(project, cx)
            .is_some_and(|service| !service.read(cx).computers().is_empty());
    Some(if has_computers {
        VaultRole::Owner
    } else {
        VaultRole::Solo
    })
}

/// Reads the role again. Call it once `state.json` has been written by
/// joining, a handover or giving up the copy, and wait for it: the owner's
/// jobs have been told to start or stop when it returns.
pub fn reload(project: &Entity<Project>, cx: &mut App) -> Task<()> {
    let Some(store) = store(project, cx) else {
        return Task::ready(());
    };
    store.update(cx, |store, cx| store.read_role(cx));
    let load = store.update(cx, |store, _| store.load.take());
    load.unwrap_or_else(|| Task::ready(()))
}

/// Why one of the owner's jobs must not run on this computer now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotHere {
    /// The role is still being read.
    NotKnownYet,
    /// The owner, with this name, runs it.
    RunsOn(SharedString),
    /// Another Thock on this computer acts for this vault, whatever its role.
    AnotherThock,
    /// This computer owns the vault, but has offered it to another one, so
    /// nothing may be done for it that only one computer may do (§11.1).
    HandingOver,
}

impl NotHere {
    /// Where the job runs, for [`runs_on`].
    pub fn place(self) -> Option<SharedString> {
        match self {
            Self::NotKnownYet | Self::HandingOver => None,
            Self::RunsOn(owner) => Some(owner),
            Self::AnotherThock => Some(ANOTHER_THOCK.into()),
        }
    }
}

/// `None` when the owner's jobs may run on this computer. Reads no other
/// service, so any of them may ask while it is being updated.
pub fn not_here(project: &Entity<Project>, cx: &App) -> Option<NotHere> {
    let store = store(project, cx)?.read(cx);
    match store.lock {
        Lock::NotKnownYet => return Some(NotHere::NotKnownYet),
        Lock::Elsewhere => return Some(NotHere::AnotherThock),
        Lock::NotNeeded | Lock::Here(_) => {}
    }
    match store.copy.clone() {
        Some(Copy::No) if store.is_handing_over => Some(NotHere::HandingOver),
        Some(Copy::No) => None,
        Some(Copy::Of(owner)) => Some(NotHere::RunsOn(owner)),
        None => Some(NotHere::NotKnownYet),
    }
}

/// Whether the owner's jobs may run on this computer.
pub fn runs_here(project: &Entity<Project>, cx: &App) -> bool {
    not_here(project, cx).is_none()
}

/// Whether this process keeps the owner's record of the vault, which it does
/// until another computer has accepted the vault.
pub(crate) fn has_the_record(project: &Entity<Project>, cx: &App) -> bool {
    matches!(not_here(project, cx), None | Some(NotHere::HandingOver))
}

/// The open projects with the same vault as `project`, itself included: several
/// windows of this Thock can show one.
pub(crate) fn with_the_same_vault(project: &Entity<Project>, cx: &App) -> Vec<Entity<Project>> {
    let Some(this) = store(project, cx) else {
        return vec![project.clone()];
    };
    let this = this.read(cx);
    let stores = cx.try_global::<GlobalRoles>().into_iter();
    stores
        .flat_map(|stores| stores.0.values())
        .map(|store| store.read(cx))
        .filter(|store| store.has_the_vault_of(this))
        .map(|store| store.project.clone())
        .collect()
}

/// Stops the owner's jobs in every window with the vault while it is handed
/// over, or lets them go on.
pub(crate) fn set_handing_over(project: &Entity<Project>, is_handing_over: bool, cx: &mut App) {
    for project in with_the_same_vault(project, cx) {
        let Some(store) = store(&project, cx) else {
            continue;
        };
        store.update(cx, |store, cx| {
            if store.is_handing_over != is_handing_over {
                store.is_handing_over = is_handing_over;
                cx.notify();
            }
        });
    }
}

/// Another computer has a part in the vault, so only one Thock on this one may
/// act for it from now on.
pub(crate) fn is_shared_now(project: &Entity<Project>, cx: &mut App) {
    if let Some(store) = store(project, cx) {
        store.update(cx, |store, cx| store.look_for_a_lock(cx));
    }
}

/// Whether the vault is a copy of another computer's, whichever process on
/// this one keeps it in step.
pub(crate) fn is_copy(project: &Entity<Project>, cx: &App) -> bool {
    store(project, cx).is_some_and(|store| matches!(store.read(cx).copy, Some(Copy::Of(_))))
}

/// The owner's name if the vault is a copy, whichever process keeps it in step.
/// The outer `None` means that this is still being read.
pub(crate) fn copied_from(project: &Entity<Project>, cx: &App) -> Option<Option<SharedString>> {
    match store(project, cx) {
        Some(store) => match store.read(cx).copy.clone()? {
            Copy::No => Some(None),
            Copy::Of(owner) => Some(Some(owner)),
        },
        None => Some(None),
    }
}

/// Whether nothing is done for the vault because its `state.json` is damaged.
pub(crate) fn is_unreadable(project: &Entity<Project>, cx: &App) -> bool {
    store(project, cx).is_some_and(|store| store.read(cx).is_unreadable)
}

/// Whether another Thock on this computer acts for the vault.
pub(crate) fn is_viewer(project: &Entity<Project>, cx: &App) -> bool {
    not_here(project, cx) == Some(NotHere::AnotherThock)
}

/// The one line an owner's job shows where it doesn't run.
pub fn runs_on(owner: &str) -> String {
    format!("Runs on {owner}")
}

/// Calls `changed` whenever this computer's part may have changed.
pub fn observe<T: 'static>(
    project: &Entity<Project>,
    cx: &mut Context<T>,
    changed: impl Fn(&mut T, &mut Context<T>) + 'static,
) {
    if let Some(store) = store(project, cx) {
        cx.observe(&store, move |this, _, cx| changed(this, cx))
            .detach();
    }
}

/// For an action that works one of the owner's jobs: on another computer it
/// says where the job runs and returns `true`, and the action does nothing.
pub(crate) fn says_not_here(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    let Some(message) = why_not_here(workspace.project(), cx) else {
        return false;
    };
    let event = ManualSyncFinished {
        message,
        icon: IconName::Info,
    };
    show_sync_toast(workspace, &event, cx);
    true
}

/// The sentence for a person who asks for one of the owner's jobs where it
/// doesn't run, `None` where it does.
pub(crate) fn why_not_here(project: &Entity<Project>, cx: &App) -> Option<SharedString> {
    let not_here = not_here(project, cx)?;
    let is_handing_over = not_here == NotHere::HandingOver;
    Some(match not_here.place() {
        Some(place) => runs_on(&place).into(),
        None if is_handing_over => MOVING.into(),
        None => "This vault is still opening. Try again in a moment".into(),
    })
}

/// Whether a vault that is open in this Thock is being handed over, whichever
/// window shows it.
pub(crate) fn is_any_moving(cx: &App) -> bool {
    let stores = cx.try_global::<GlobalRoles>().into_iter();
    stores
        .flat_map(|stores| stores.0.values())
        .any(|store| store.read(cx).is_handing_over)
}

/// Why no sign-in of this computer may be removed now. Its vaults share them,
/// and an offer that has left names those that go with it: without one of them
/// it can't be made again, nor taken back.
pub(crate) fn why_sign_ins_stay(project: &Entity<Project>, cx: &App) -> Option<SharedString> {
    if not_here(project, cx) == Some(NotHere::HandingOver) {
        return Some(MOVING.into());
    }
    is_any_moving(cx).then(|| ANOTHER_IS_MOVING.into())
}

/// For an action that removes a sign-in: while a vault is being handed over it
/// says so and returns `true`, and the action does nothing.
pub(crate) fn says_sign_ins_stay(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    let Some(message) = why_sign_ins_stay(workspace.project(), cx) else {
        return false;
    };
    let event = ManualSyncFinished {
        message,
        icon: IconName::Info,
    };
    show_sync_toast(workspace, &event, cx);
    true
}

/// The last look before a sign-in is deleted, however long ago that was begun.
pub(crate) fn ensure_none_is_moving(cx: &AsyncApp) -> Result<()> {
    ensure!(!cx.update(|cx| is_any_moving(cx)), ANOTHER_IS_MOVING);
    Ok(())
}

impl RoleStore {
    fn has_the_vault_of(&self, other: &Self) -> bool {
        match (&self.lock, &other.lock) {
            // One that was opened through a link has another path.
            (Lock::Here(lock), Lock::Here(other)) => Arc::ptr_eq(lock, other),
            _ => self.root.is_some() && self.root == other.root,
        }
    }

    /// Whether another window is handing the vault over.
    fn is_moved_elsewhere(&self, cx: &Context<Self>) -> bool {
        let stores = cx.try_global::<GlobalRoles>().into_iter();
        stores
            .flat_map(|stores| stores.0.values())
            .filter(|store| **store != cx.entity())
            .map(|store| store.read(cx))
            .any(|store| store.is_handing_over && store.has_the_vault_of(self))
    }

    fn find_vault(&mut self, cx: &mut Context<Self>) {
        let root = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
        if root.is_none() || root != self.root {
            self.root = root;
            self.copy = None;
            self.is_handing_over = false;
            self.is_unreadable = false;
            self.lock = Lock::NotKnownYet;
            self.lock_again = None;
            self.keep_lock = None;
            self.read_role(cx);
        }
    }

    fn read_role(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.load = None;
            self.lock = Lock::NotNeeded;
            self.set(Copy::No, cx);
            return;
        };
        let fs = self.project.read(cx).fs().clone();
        let is_locked = matches!(self.lock, Lock::Here(_) | Lock::Elsewhere);
        let need = lock_need(cx);
        let holder = headless::holder(cx);
        self.load = Some(cx.spawn(async move |this, cx| {
            // Before the role is known, so that nothing starts here that
            // another process is already doing.
            if !is_locked {
                let lock = cx
                    .background_spawn({
                        let root = root.clone();
                        async move { first_lock(&root, need, holder) }
                    })
                    .await;
                let is_there = this.update(cx, |this, cx| this.set_lock(lock, cx)).is_ok();
                if !is_there {
                    return;
                }
            }
            loop {
                let copy = match state_text(&fs, &root)
                    .await
                    .and_then(|text| role_from(text.as_deref()))
                {
                    Ok(Read::Copy(copy)) => Ok(copy),
                    Ok(Read::Damaged) if fs.is_file(&root.join(COPY_FILE)).await => {
                        Err(anyhow!("it is damaged, and this vault was a copy"))
                    }
                    // The desk's record of what it published, which vault sync
                    // rebuilds.
                    Ok(Read::Damaged) => Ok(Copy::No),
                    Err(error) => Err(error),
                };
                match copy {
                    Ok(copy) => {
                        // An offer that was made still stands after a restart.
                        let is_offered = fs.is_file(&root.join(OFFER_FILE)).await;
                        this.update(cx, |this, cx| {
                            this.is_unreadable = false;
                            this.is_handing_over |= is_offered || this.is_moved_elsewhere(cx);
                            this.set(copy, cx)
                        })
                        .ok();
                        return;
                    }
                    Err(error) => {
                        log::error!("Thock: {STATE_FILE} couldn't be read: {error:#}");
                        let is_there = this.update(cx, |this, cx| {
                            if !std::mem::replace(&mut this.is_unreadable, true) {
                                cx.notify();
                            }
                        });
                        if is_there.is_err() {
                            return;
                        }
                        cx.background_executor().timer(READ_AGAIN).await;
                    }
                }
            }
        }));
    }

    /// Asks for the lock when there was no reason to before.
    fn look_for_a_lock(&mut self, cx: &mut Context<Self>) {
        if matches!(self.lock, Lock::NotNeeded)
            && self.root.is_some()
            && lock_need(cx) != LockNeed::IfTaken
        {
            self.read_role(cx);
        }
    }

    /// Takes the lock again when its file was deleted or replaced. The one this
    /// process has then keeps nobody out.
    fn keep_the_lock(&mut self, cx: &mut Context<Self>) {
        let (Lock::Here(lock), Some(root)) = (self.lock.clone(), self.root.clone()) else {
            return;
        };
        let holder = headless::holder(cx);
        self.keep_lock = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOCK_SETTLE).await;
            let taken = cx
                .background_spawn(async move {
                    if lock.is_in_place(&root) || !vault_lock::is_vault_folder(&root) {
                        return Ok(None);
                    }
                    let after_service = holder == Holder::Service;
                    vault_lock::take_here(&root, holder, after_service).map(Some)
                })
                .await;
            match taken {
                Ok(None) => {}
                Ok(Some(taken)) => {
                    this.update(cx, |this, cx| this.set_lock(FirstLock::Taken(taken), cx))
                        .ok();
                }
                Err(error) => log::warn!("Thock: {error:#}"),
            }
        }));
    }

    fn set_lock(&mut self, first: FirstLock, cx: &mut Context<Self>) {
        let is_service_there = match first {
            FirstLock::NotNeeded => {
                self.lock = Lock::NotNeeded;
                return;
            }
            FirstLock::Taken(TakenHere::Lock(lock)) => {
                self.lock = Lock::Here(lock);
                return;
            }
            FirstLock::Taken(TakenHere::HeldBy(holder)) => holder == Holder::Service,
            FirstLock::Taken(TakenHere::LeftByService) => false,
        };
        log::info!("Thock: another Thock on this computer acts for this vault");
        self.lock = Lock::Elsewhere;
        cx.notify();
        if is_service_there && !headless::is_headless(cx) {
            return;
        }
        self.wait_for_lock(cx);
    }

    /// Takes over when the process that holds the vault ends. A window leaves
    /// the vault to a service it has seen: the service comes back, and must
    /// not find a window in its place, which can't read the service's keys.
    fn wait_for_lock(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let holder = headless::holder(cx);
        self.lock_again = Some(cx.spawn(async move |this, cx| {
            let mut waited = Duration::ZERO;
            loop {
                cx.background_executor().timer(LOCK_AGAIN).await;
                waited += LOCK_AGAIN;
                let taken = cx
                    .background_spawn({
                        let root = root.clone();
                        let after_service = holder == Holder::Service || waited >= SERVICE_GRACE;
                        async move { vault_lock::take_here(&root, holder, after_service) }
                    })
                    .await;
                match taken {
                    Ok(TakenHere::Lock(lock)) => {
                        this.update(cx, |this, cx| {
                            log::info!("Thock: this Thock acts for the vault from now on");
                            this.lock = Lock::Here(lock);
                            // The other process may have changed it.
                            this.copy = None;
                            this.read_role(cx);
                        })
                        .ok();
                        return;
                    }
                    Ok(TakenHere::HeldBy(Holder::Service)) if holder == Holder::Window => return,
                    Ok(_) => {}
                    Err(error) => log::warn!("Thock: {error:#}"),
                }
            }
        }));
    }

    fn set(&mut self, copy: Copy, cx: &mut Context<Self>) {
        if copy != Copy::No {
            self.is_handing_over = false;
        }
        if self.copy.as_ref() != Some(&copy) {
            self.copy = Some(copy);
            cx.notify();
        }
    }
}

/// Which vaults this process takes the lock of. One that was ever locked is
/// always among them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockNeed {
    IfTaken,
    /// One that another computer has a part in. With a single computer and a
    /// phone nothing is new (V65 G9).
    IfShared,
    Always,
}

fn lock_need(cx: &App) -> LockNeed {
    if headless::is_headless(cx) {
        LockNeed::Always
    } else if computer_service::is_switched_on(cx) {
        LockNeed::IfShared
    } else {
        LockNeed::IfTaken
    }
}

/// Whether another computer edits the vault, owns it, or is being given it.
/// Blocks on the disk. What can't be read counts as shared.
fn is_shared(root: &Path) -> bool {
    let read = |path: &str| match std::fs::read_to_string(root.join(path)) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(String::new()),
    };
    let has_computers = read(COMPUTERS_FILE).is_some_and(|text| {
        computer_service::ComputersConfig::parse(&text)
            .map_or(true, |computers| !computers.computers.is_empty())
    });
    has_computers
        || read(STATE_FILE).is_some_and(|state| is_a_copy(&state))
        || root.join(OFFER_FILE).exists()
}

enum FirstLock {
    NotNeeded,
    Taken(TakenHere),
}

/// Asks for the lock of a vault that is being opened. A vault that was never
/// locked, in an app that has no reason to, is left as it is. Where locks don't
/// work the vault opens as if there were none.
fn first_lock(root: &Path, need: LockNeed, holder: Holder) -> FirstLock {
    let is_needed = || match need {
        LockNeed::Always => true,
        LockNeed::IfShared => is_shared(root) || vault_lock::was_ever_taken(root),
        LockNeed::IfTaken => vault_lock::was_ever_taken(root),
    };
    if !vault_lock::is_vault_folder(root) || !is_needed() {
        return FirstLock::NotNeeded;
    }
    match vault_lock::take_here(root, holder, holder == Holder::Service) {
        Ok(taken) => FirstLock::Taken(taken),
        Err(error) => {
            log::warn!("Thock: this vault can't be locked for one Thock at a time: {error:#}");
            FirstLock::NotNeeded
        }
    }
}

/// Whether the text of `state.json` is an editing computer's.
pub(crate) fn is_a_copy(state: &str) -> bool {
    !matches!(
        role_from(Some(state)),
        Ok(Read::Copy(Copy::No) | Read::Damaged)
    )
}

/// The text of `state.json` in `root`, if it is there. What isn't text in it is
/// replaced: the names of files are in it, and a file that was cut short inside
/// a letter is damaged like any other, not one that can't be read now.
pub(crate) async fn state_text(fs: &Arc<dyn Fs>, root: &Path) -> Result<Option<String>> {
    let path = root.join(STATE_FILE);
    if !fs.is_file(&path).await {
        return Ok(None);
    }
    let bytes = fs.load_bytes(&path).await?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Whether the vault in `root` is a copy, or was one before its `state.json` was
/// damaged.
pub(crate) async fn is_copy_on_disk(fs: &Arc<dyn Fs>, root: &Path) -> Result<bool> {
    let text = state_text(fs, root).await?;
    Ok(match role_from(text.as_deref()) {
        Ok(Read::Copy(copy)) => copy != Copy::No,
        Ok(Read::Damaged) => fs.is_file(&root.join(COPY_FILE)).await,
        Err(_) => true,
    })
}

/// Comes before the `state.json` that makes the vault in `root` a copy.
pub(crate) async fn mark_as_copy(fs: &Arc<dyn Fs>, root: &Path) -> Result<()> {
    let text = "This folder is a copy of a vault that another computer owns.\n".to_string();
    fs.atomic_write_durably(root.join(COPY_FILE), text)
        .await
        .with_context(|| format!("writing {COPY_FILE}"))
}

/// Comes after the `state.json` that makes the vault in `root` this computer's
/// own.
pub(crate) async fn unmark_as_copy(fs: &Arc<dyn Fs>, root: &Path) -> Result<()> {
    let mark = root.join(COPY_FILE);
    if !fs.is_file(&mark).await {
        return Ok(());
    }
    taking::remove_file(fs, &mark).await?;
    fs.sync_to_disk(&mark).await
}

#[derive(Debug, PartialEq, Eq)]
enum Read {
    Copy(Copy),
    /// It says nothing at all, not even that this is a copy.
    Damaged,
}

/// What the text of `state.json` says. A vault is only ever its own when
/// nothing hints at the opposite: two computers doing the owner's jobs would
/// cost more than one doing none.
fn role_from(text: Option<&str>) -> Result<Read> {
    let Some(text) = text else {
        return Ok(Read::Copy(Copy::No));
    };
    let on_disk = match serde_json::from_str::<RoleOnDisk>(text) {
        Ok(on_disk) => on_disk,
        Err(error) if text.contains("\"role\"") => return Err(error.into()),
        Err(_) => return Ok(Read::Damaged),
    };
    if matches!(on_disk.role.as_deref(), None | Some("solo" | "owner")) {
        return Ok(Read::Copy(Copy::No));
    }
    let owner = on_disk
        .owner_name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "another computer".to_string());
    Ok(Read::Copy(Copy::Of(owner.into())))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::computer_service::ComputerService;
    use crate::computer_service::tests::{MemoryKeychain, switch};
    use fs::FakeFs;
    use gpui::TestAppContext;
    use http_client::FakeHttpClient;
    use settings::SettingsStore;
    use std::sync::Arc;
    use zed_credentials_provider::ZedCredentialsProvider;

    pub(crate) const EDITOR_STATE: &str = r#"{ "role": "editor", "owner_name": "home-server" }"#;

    pub(crate) fn editor() -> VaultRole {
        VaultRole::Editor {
            owner: "home-server".into(),
        }
    }

    pub(crate) fn all_roles() -> [VaultRole; 3] {
        [VaultRole::Solo, VaultRole::Owner, editor()]
    }

    pub(crate) struct RoleVault {
        pub fs: Arc<FakeFs>,
        pub project: Entity<Project>,
        pub root: PathBuf,
        _folder: tempfile::TempDir,
        /// What another process holds.
        _elsewhere: Option<vault_lock::Taken>,
    }

    impl RoleVault {
        pub fn vault(&self) -> crate::vault::Vault {
            match crate::vault::Vault::detect(&self.root) {
                crate::vault::VaultStatus::Valid(vault) => vault,
                _ => panic!("not a vault"),
            }
        }
    }

    /// A vault for which this computer plays `role`, signed in to everything.
    /// The files are on the real disk too, where the services read their
    /// settings from.
    pub(crate) async fn vault_as(
        role: &VaultRole,
        files: &[(&str, &str)],
        cx: &mut TestAppContext,
    ) -> RoleVault {
        cx.executor().allow_parking();
        let keychain = Arc::new(MemoryKeychain::default());
        cx.update(|cx| {
            if !cx.has_global::<SettingsStore>() {
                let settings = SettingsStore::test(cx);
                cx.set_global(settings);
            }
            cx.set_global(ZedCredentialsProvider(keychain));
            cx.set_http_client(FakeHttpClient::with_404_response());
            switch(true, cx);
        });
        let key = hex::encode([7u8; 32]);
        for (url, secret) in [
            ("https://plus.thethock.com/credential", "tpk_test"),
            (crate::vault_sync::KEYCHAIN_URL, key.as_str()),
            (crate::google_auth::KEYCHAIN_URL, "a refresh token"),
            (crate::readwise_service::KEYCHAIN_URL, "a token"),
        ] {
            let secret = secret.to_string();
            let write = cx.update(|cx| {
                let provider = zed_credentials_provider::global(cx);
                cx.spawn(async move |cx| {
                    provider
                        .write_credentials(url, "me@example.com", secret.as_bytes(), cx)
                        .await
                })
            });
            write.await.unwrap();
        }

        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let fs = FakeFs::new(cx.executor());
        let mut files = files.to_vec();
        match role {
            VaultRole::Solo => {}
            VaultRole::Owner => files.push((
                crate::computer_service::COMPUTERS_FILE,
                "[[computer]]\nname = \"work-laptop\"\nsecret_sha256 = \"00\"\n",
            )),
            VaultRole::Editor { .. } => files.push((STATE_FILE, EDITOR_STATE)),
            VaultRole::Viewer => {}
        }
        for (path, text) in files {
            let path = root.join(path);
            let parent = path.parent().unwrap();
            std::fs::create_dir_all(parent).unwrap();
            std::fs::write(&path, text).unwrap();
            fs.create_dir(parent).await.unwrap();
            fs.write(&path, text.as_bytes()).await.unwrap();
        }
        let elsewhere = (*role == VaultRole::Viewer)
            .then(|| VaultLock::take(&root, Holder::Service, true).unwrap());
        let project = Project::test(fs.clone(), [root.as_path()], cx).await;
        cx.update(|cx| {
            attach(&project, cx);
            ComputerService::attach_for_test(&root, &project, cx);
        });
        RoleVault {
            fs,
            project,
            root,
            _folder: folder,
            _elsewhere: elsewhere,
        }
    }

    /// Writes `state.json` as joining does, and says so.
    pub(crate) async fn become_editor(vault: &RoleVault, cx: &mut TestAppContext) {
        let path = vault.root.join(STATE_FILE);
        vault.fs.create_dir(path.parent().unwrap()).await.unwrap();
        vault
            .fs
            .write(&path, EDITOR_STATE.as_bytes())
            .await
            .unwrap();
        cx.update(|cx| reload(&vault.project, cx)).await;
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_role_is_what_the_vault_says(cx: &mut TestAppContext) {
        for role in all_roles() {
            let vault = vault_as(&role, &[(".thock/config.toml", "schema = 1\n")], cx).await;
            // Nothing is guessed while the file is being read.
            cx.update(|cx| {
                assert_eq!(vault_role(&vault.project, cx), None);
                assert!(!runs_here(&vault.project, cx));
            });
            cx.run_until_parked();
            cx.update(|cx| {
                assert_eq!(vault_role(&vault.project, cx), Some(role.clone()));
                assert_eq!(
                    runs_here(&vault.project, cx),
                    !matches!(role, VaultRole::Editor { .. })
                );
            });
            become_editor(&vault, cx).await;
            cx.update(|cx| assert_eq!(vault_role(&vault.project, cx), Some(editor())));
        }
    }

    /// An editing computer lets nobody in and makes no link.
    #[gpui::test]
    async fn a_vault_is_locked_once_another_computer_has_a_part_in_it(cx: &mut TestAppContext) {
        let vault = vault_as(
            &VaultRole::Solo,
            &[(".thock/config.toml", "schema = 1\n")],
            cx,
        )
        .await;
        let lock = vault.root.join(vault_lock::LOCK_FILE);
        cx.update(|cx| {
            ComputerService::attach_for_test(&vault.root, &vault.project, cx);
            super::attach(&vault.project, cx);
        });
        let role = |cx: &TestAppContext| cx.read(|cx| vault_role(&vault.project, cx));
        crate::computer_link::tests::wait_until(cx, "the role is known", || role(cx).is_some())
            .await;
        cx.run_until_parked();
        assert_eq!(role(cx), Some(VaultRole::Solo));
        assert!(!lock.exists());

        let computers = "[[computer]]\nname = \"work-laptop\"\nsecret_sha256 = \"00\"\n";
        let path = vault.root.join(COMPUTERS_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, computers).unwrap();
        vault.fs.create_dir(path.parent().unwrap()).await.unwrap();
        vault.fs.write(&path, computers.as_bytes()).await.unwrap();
        crate::computer_link::tests::wait_until(cx, "it is locked", || lock.exists()).await;
        assert_eq!(role(cx), Some(VaultRole::Owner));
    }

    #[gpui::test]
    async fn an_editing_computer_does_not_listen(cx: &mut TestAppContext) {
        let files = [
            (".thock/config.toml", "schema = 1\n"),
            (
                crate::computer_service::COMPUTERS_FILE,
                "[[computer]]\nname = \"other\"\nsecret_sha256 = \"00\"\n",
            ),
        ];
        let vault = vault_as(&editor(), &files, cx).await;
        cx.run_until_parked();
        let service = cx
            .update(|cx| computer_service::service_for_project(&vault.project, cx))
            .unwrap();
        service.read_with(cx, |service, cx| {
            assert!(!service.is_owner(cx));
            assert_eq!(
                *service.listener_state(),
                crate::computer_service::ListenerState::Closed
            );
        });
        let error = service
            .update(cx, |service, cx| service.begin_link(cx))
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("home-server"), "{error:#}");
        let record = vault.root.join(crate::owner_sync::INDEX_FILE);
        assert!(!vault.fs.is_file(&record).await);
    }

    #[test]
    fn what_state_json_says() {
        let solo = Read::Copy(Copy::No);
        let editor = Read::Copy(Copy::Of("home-server".into()));
        assert_eq!(role_from(None).unwrap(), solo);
        assert_eq!(role_from(Some("")).unwrap(), Read::Damaged);
        assert_eq!(role_from(Some(r#"{"schema":1,"files":{}}"#)).unwrap(), solo);
        assert_eq!(role_from(Some(r#"{"role":"owner"}"#)).unwrap(), solo);
        assert_eq!(role_from(Some(EDITOR_STATE)).unwrap(), editor);
        assert!(matches!(
            role_from(Some(r#"{"role":"editor"}"#)).unwrap(),
            Read::Copy(Copy::Of(_))
        ));
        // Cut short: neither guess is safe.
        assert!(role_from(Some(r#"{"role":"edi"#)).is_err());
        assert!(!is_a_copy(""));
    }

    /// What a power failure can leave of the file. Taken for a vault of its
    /// own, a copy would do the owner's jobs beside the owner.
    #[gpui::test]
    async fn a_copy_that_lost_its_record_does_nothing(cx: &mut TestAppContext) {
        let config = (".thock/config.toml", "schema = 1\n");
        let received = (".thock/sync/partial/a", "");
        let marked = (COPY_FILE, "");
        let record = (crate::owner_sync::INDEX_FILE, "{}");
        let solo = Some(VaultRole::Solo);
        for (damaged, others, expected) in [
            ("", vec![], solo.clone()),
            ("\0\0\0", vec![], solo.clone()),
            // Files are received in other ways too.
            ("", vec![received], solo.clone()),
            ("", vec![marked], None),
            ("\0\0\0", vec![marked], None),
            // Those of a former owner, which nobody deletes.
            ("", vec![marked, received, record], None),
            (r#"{"schema":1}"#, vec![marked], solo.clone()),
        ] {
            let mut files = vec![config, (STATE_FILE, damaged)];
            files.extend(others);
            let vault = vault_as(&VaultRole::Solo, &files, cx).await;
            cx.run_until_parked();
            cx.update(|cx| {
                assert_eq!(vault_role(&vault.project, cx), expected, "{files:?}");
                assert_eq!(runs_here(&vault.project, cx), expected.is_some());
                assert_eq!(is_unreadable(&vault.project, cx), expected.is_none());
            });
        }
    }

    /// The names of files are in it, in any language.
    #[gpui::test]
    async fn a_record_cut_inside_a_letter_is_damaged_like_any_other(cx: &mut TestAppContext) {
        let whole = "{\"schema\":1,\"files\":{\"di\u{e1}rio.md\"";
        let cut = &whole.as_bytes()[..whole.find('\u{e1}').unwrap() + 1];
        assert!(std::str::from_utf8(cut).is_err());
        let config = (".thock/config.toml", "schema = 1\n");
        for (others, expected) in [
            (vec![config], Some(VaultRole::Solo)),
            (vec![config, (COPY_FILE, "")], None),
        ] {
            let vault = vault_as(&VaultRole::Solo, &others, cx).await;
            let path = vault.root.join(STATE_FILE);
            vault.fs.create_dir(path.parent().unwrap()).await.unwrap();
            vault.fs.write(&path, cut).await.unwrap();
            // It is asked for again until it can be read.
            cx.update(|cx| reload(&vault.project, cx)).detach();
            cx.run_until_parked();
            cx.update(|cx| {
                assert_eq!(vault_role(&vault.project, cx), expected);
                assert_eq!(runs_here(&vault.project, cx), expected.is_some());
                assert_eq!(is_unreadable(&vault.project, cx), expected.is_none());
            });
        }
    }

    /// Whoever deletes the file must not let a second Thock act beside the
    /// first.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_lock_that_was_deleted_is_taken_again(cx: &mut TestAppContext) {
        let files = [(".thock/config.toml", "schema = 1\n")];
        let vault = vault_as(&VaultRole::Owner, &files, cx).await;
        let role = |cx: &TestAppContext| cx.read(|cx| vault_role(&vault.project, cx));
        // The change is noticed first, and looked into after that.
        let settle = |cx: &TestAppContext| {
            for _ in 0..4 {
                cx.run_until_parked();
                cx.executor().advance_clock(LOCK_SETTLE);
            }
        };
        use crate::computer_link::tests::wait_until;
        wait_until(cx, "it is the owner", || role(cx) == Some(VaultRole::Owner)).await;
        let path = vault.root.join(vault_lock::LOCK_FILE);
        vault.fs.write(&path, b"window").await.unwrap();
        let elsewhere = || VaultLock::take(&vault.root, Holder::Window, true).unwrap();
        assert!(matches!(elsewhere(), vault_lock::Taken::HeldBy(_)));
        settle(cx);

        std::fs::remove_file(&path).unwrap();
        vault
            .fs
            .remove_file(&path, Default::default())
            .await
            .unwrap();
        settle(cx);
        wait_until(cx, "the lock is back", || path.exists()).await;
        cx.run_until_parked();
        assert!(matches!(elsewhere(), vault_lock::Taken::HeldBy(_)));
        assert_eq!(role(cx), Some(VaultRole::Owner));

        // Another process was faster.
        std::fs::remove_file(&path).unwrap();
        let vault_lock::Taken::Lock(_other) = elsewhere() else {
            panic!("the new file is free");
        };
        vault.fs.write(&path, b"window").await.unwrap();
        settle(cx);
        wait_until(cx, "this one steps back", || {
            role(cx) == Some(VaultRole::Viewer)
        })
        .await;
        assert!(!cx.read(|cx| runs_here(&vault.project, cx)));
    }
}
