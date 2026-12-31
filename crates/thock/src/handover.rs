//! Moving a vault to another computer, on the side that gives it away (spec
//! `thock/specs/v65-vault-owner.md` §11.1). The side that takes it is in
//! `editor_sync/taking.rs`.
//!
//! [`OFFER_FILE`] is written before anything of the owner's part is sent, and
//! from then on there is no way back but the other computer's word that it did
//! not take the vault: this one offers the same again, across restarts, until
//! it hears that or learns that the other is the owner. It does none of the
//! owner's jobs in the meantime. `state.json` is what makes it an editing
//! computer.

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use fs::Fs;
use futures::channel::{mpsc, oneshot};
use futures::{FutureExt as _, StreamExt as _, select_biased};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EntityId, EventEmitter, Global, SharedString,
    Task, TaskExt as _, WeakEntity,
};
use project::Project;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use thock_sync_core::content_hash;
use ui::IconName;
use util::ResultExt as _;

use crate::calendar_service::ManualSyncFinished;
use crate::computer_link::{
    ComputerInvite, HandoverMessage, Hello, Link, Message, Offer, OfferedFile, OwnerContact,
    PROTOCOL, Secret, TakerStanding, introduce,
};
use crate::computer_service::{self, ComputerEntry, ComputerService, ComputersConfig, moving};
use crate::editor_sync::{self, taking};
use crate::history::moved_history::{self, HistoryFile};
use crate::owner_sync::{self, OfferedIndex};
use crate::plus::{self, PlusError};
use crate::vault_role::{self, NotHere};
use crate::vault_secrets::KeptSecret;
use crate::vault_sync::{self, STATE_FILE, VaultSyncService};
use crate::{agent_credential, google_auth, headless, history, readwise_service};

/// There from offering the vault until it is known what became of the offer.
pub(crate) const OFFER_FILE: &str = ".thock/sync/handover.json";
/// What was offered. Kept until the new owner has everything that is here.
pub(crate) const OFFER_FOLDER: &str = ".thock/sync/handover";
const HISTORY_LIST: &str = ".thock/sync/handover-history.json";

// The files of an offer.
pub(crate) const INDEX: &str = "index.json";
pub(crate) const CHANGES: &str = "changes.log";
pub(crate) const APPLIED: &str = "applied.jsonl";
pub(crate) const COMPUTERS: &str = "computers.toml";
/// How far the phone's sync is, for a person with Plus.
pub(crate) const PLUS_STATE: &str = "plus.json";
pub(crate) const OFFERED: [&str; 5] = [INDEX, CHANGES, APPLIED, COMPUTERS, PLUS_STATE];
/// Not offered: what the new owner makes its `state.json` of.
pub(crate) const OWNER_STATE: &str = "state.json";

const ASK_AGAIN: Duration = Duration::from_secs(1);
/// A Thock that doesn't know the question ignores it. One that does can be
/// comparing a large vault first.
const ANSWER_TIME: Duration = Duration::from_secs(60);
/// How long the other computer has to get the last changes once this one has
/// stopped its jobs.
const LAST_CHANGES: Duration = Duration::from_secs(5 * 60);
const CALL_AGAIN: Duration = Duration::from_secs(3);
/// How often in a row the other computer may turn out to lack something after
/// it said that it has everything.
const MOST_DECLINES: usize = 10;
/// The most between two calls to a computer that the vault is offered to and
/// that can be off for days.
const CALL_SELDOM: Duration = Duration::from_secs(60);
const SEND_AGAIN: Duration = Duration::from_secs(60);
/// A history is many small files.
const HISTORY_FETCHES: usize = 8;
const MAX_HISTORY_LIST: u64 = 256 * 1024 * 1024;

/// The moments between two writes, where tests end one of the computers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Point {
    // On the former owner.
    FilesSent,
    Stopped,
    OfferWritten,
    OfferSent,
    Answered,
    RoleGivenUp,
    // On the new one.
    PendingKept,
    KeysAsked,
    HistoryArriving,
    HistoryArrived,
    TakingWritten,
    Rotated,
    KeysKept,
    RoleTaken,
    Untidied,
    // On a computer that removes its copy.
    Forgotten,
}

#[cfg(test)]
pub(crate) struct HaltAt {
    pub point: Point,
    pub is_reached: std::rc::Rc<std::cell::Cell<bool>>,
    /// Set by a test that lets it go on after all.
    pub goes_on: bool,
}

#[cfg(test)]
impl Global for HaltAt {}

pub(crate) async fn passes(_point: Point, _cx: &AsyncApp) {
    #[cfg(test)]
    {
        let halted = |cx: &AsyncApp| {
            cx.update(|cx| {
                let halt = cx
                    .try_global::<HaltAt>()
                    .filter(|halt| halt.point == _point)?;
                halt.is_reached.set(true);
                Some(halt.goes_on)
            })
        };
        let mut goes_on = halted(_cx).unwrap_or(true);
        while !goes_on {
            _cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            match halted(_cx) {
                Some(now) => goes_on = now,
                // The app was ended meanwhile.
                None => futures::future::pending().await,
            }
        }
    }
}

/// The entries of the keychain that are an owner's: the vault key, the Plus
/// credential and the connectors' sign-ins.
pub(crate) fn own_urls() -> Vec<String> {
    [
        vault_sync::kept_secret(),
        plus::kept_secret(),
        readwise_service::kept_secret(),
    ]
    .into_iter()
    .chain(google_auth::kept_secrets())
    .map(|secret| secret.url)
    .collect()
}

/// Whether another computer may put something under this name in the keychain.
pub(crate) fn is_movable(url: &str) -> bool {
    moving::is_called_url(url) || own_urls().iter().any(|own| own == url)
}

/// [`OFFER_FILE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OpenOffer {
    id: String,
    /// The computer it is made to, as it is listed here.
    to: String,
    /// Where that computer will be found as the owner.
    contact: OwnerContact,
    vault_id: String,
    /// The new owner's.
    epoch: u64,
    /// The last change that is offered.
    head: u64,
    check: String,
    /// What this computer is called there, and its key to it.
    name: String,
    secret_entry: String,
    /// The entries of the keychain that are offered with it.
    secrets: Vec<String>,
}

/// The new key to the other computer that is only named in the offer until this
/// one has stepped down. `offer` is the text of [`OFFER_FILE`].
pub(crate) fn kept_secret(offer: &str) -> Result<KeptSecret> {
    let offer: OpenOffer =
        serde_json::from_str(offer).with_context(|| format!("reading {OFFER_FILE}"))?;
    Ok(editor_sync::kept_secret_in(&offer.secret_entry))
}

/// Where a vault goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A computer that waits to be handed a vault.
    Waiting(ComputerInvite),
    /// One that edits a copy, by its name.
    Computer(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Files,
    Stop,
    Offer,
    Accept,
    StepDown,
}

impl Stage {
    pub const ALL: [Self; 5] = [
        Self::Files,
        Self::Stop,
        Self::Offer,
        Self::Accept,
        Self::StepDown,
    ];

    /// What happens in it, for the person.
    pub fn title(self, to: &str) -> String {
        match self {
            Self::Files => format!("Send every file to {to}"),
            Self::Stop => "Take what the phone sent and stop syncing here".to_string(),
            Self::Offer => "Hand over the vault's keys".to_string(),
            Self::Accept => format!("{to} becomes the owner"),
            Self::StepDown => "Keep an editable copy here".to_string(),
        }
    }
}

/// How a handover goes, for whoever shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Moving {
        to: SharedString,
        stage: Stage,
        detail: Option<SharedString>,
    },
    Moved {
        to: SharedString,
    },
    /// Nothing has changed: this computer still owns the vault.
    Failed(SharedString),
}

/// Moves the vault of one project.
pub struct Handover {
    project: WeakEntity<Project>,
    service: WeakEntity<ComputerService>,
    status: Option<Status>,
    task: Option<Task<()>>,
    /// The move was begun here and not taken up from [`OFFER_FILE`]. Other
    /// windows with the vault wait for what comes of it.
    leads: bool,
    heard: mpsc::UnboundedSender<(String, HandoverMessage)>,
    /// The answers the task waits for.
    answers: Option<mpsc::UnboundedSender<(String, HandoverMessage)>>,
    /// The vault this last looked after, as its owner.
    tidied: Option<PathBuf>,
    /// Whether this former owner had computers to tell where the vault is.
    had_others: bool,
    /// On a former owner.
    sending_history: Option<(PathBuf, Task<()>)>,
    /// On the new one.
    receiving_history: Option<Task<()>>,
    /// Held while a history arrives and is put in place.
    history_turn: Arc<futures::lock::Mutex<()>>,
    _hearing: Task<()>,
    _service: gpui::Subscription,
}

impl EventEmitter<Status> for Handover {}

#[derive(Default)]
struct GlobalHandovers(HashMap<EntityId, Entity<Handover>>);

impl Global for GlobalHandovers {}

pub(crate) fn attach(project: &Entity<Project>, service: &Entity<ComputerService>, cx: &mut App) {
    let handover = cx.new(|cx| Handover::new(project, service, cx));
    cx.default_global::<GlobalHandovers>()
        .0
        .insert(project.entity_id(), handover);
}

pub(crate) fn detach(project_id: EntityId, cx: &mut App) {
    cx.default_global::<GlobalHandovers>().0.remove(&project_id);
}

pub fn for_project(project: &Entity<Project>, cx: &App) -> Option<Entity<Handover>> {
    cx.try_global::<GlobalHandovers>()?
        .0
        .get(&project.entity_id())
        .cloned()
}

/// The offers after which this computer has stepped down since Thock was
/// started. Two windows on one vault can both be waiting for the same answer.
#[derive(Clone, Default)]
struct SteppedDown(Rc<futures::lock::Mutex<HashSet<String>>>);

impl Global for SteppedDown {}

/// What the stages work on.
#[derive(Clone)]
struct Vault {
    project: Entity<Project>,
    service: Entity<ComputerService>,
    fs: Arc<dyn Fs>,
    root: PathBuf,
}

/// The offer was not taken. With a sentence, there is no use in making it again.
struct Declined(Option<String>);

impl Handover {
    fn new(
        project: &Entity<Project>,
        service: &Entity<ComputerService>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (heard, mut messages) = mpsc::unbounded();
        let hearing = cx.spawn(async move |this, cx| {
            while let Some((name, message)) = messages.next().await {
                if this
                    .update(cx, |this, cx| this.heard(name, message, cx))
                    .is_err()
                {
                    return;
                }
            }
        });
        let subscription = cx.observe(service, |this, _, cx| this.look(cx));
        cx.on_release(|this, cx| this.stop_sending_history(cx))
            .detach();
        let this = Self {
            project: project.downgrade(),
            service: service.downgrade(),
            status: None,
            task: None,
            leads: false,
            heard,
            answers: None,
            tidied: None,
            had_others: false,
            sending_history: None,
            receiving_history: None,
            history_turn: Arc::default(),
            _hearing: hearing,
            _service: subscription,
        };
        service.update(cx, |_, cx| cx.notify());
        this
    }

    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }

    pub fn is_moving(&self) -> bool {
        self.task.is_some()
    }

    fn vault(&self, cx: &App) -> Option<Vault> {
        let project = self.project.upgrade()?;
        let service = self.service.upgrade()?;
        Some(Vault {
            root: service.read(cx).root()?.to_path_buf(),
            fs: project.read(cx).fs().clone(),
            project,
            service,
        })
    }

    /// Does what is left to do of an earlier handover, whenever something
    /// about the vault's computers has changed.
    fn look(&mut self, cx: &mut Context<Self>) {
        let Some(vault) = self.vault(cx) else {
            return;
        };
        let heard = self.heard.clone();
        // It is being updated when it tells of its change.
        cx.defer({
            let service = vault.service.clone();
            move |cx| service.update(cx, |service, _| service.set_movers(Some(heard)))
        });
        if !computer_service::is_switched_on(cx) {
            return;
        }
        match vault_role::not_here(&vault.project, cx) {
            Some(NotHere::HandingOver) if self.task.is_none() => self.go_on(vault, cx),
            None | Some(NotHere::HandingOver) => {
                self.stop_sending_history(cx);
                if self.tidied.as_ref() != Some(&vault.root) {
                    self.tidied = Some(vault.root.clone());
                    cx.spawn(async move |_, cx| taking::tidy(&vault.fs, &vault.root, cx).await)
                        .detach();
                }
            }
            Some(NotHere::RunsOn(_)) => {
                self.tidied = None;
                self.receiving_history = None;
                self.look_after_copy(vault, cx);
            }
            _ => {}
        }
    }

    fn heard(&mut self, name: String, message: HandoverMessage, cx: &mut Context<Self>) {
        match message {
            HandoverMessage::History { hash, size } => {
                if let Some(vault) = self.vault(cx) {
                    let turn = self.history_turn.clone();
                    self.receiving_history = Some(cx.spawn(async move |_, cx| {
                        while let Err(error) =
                            receive_history(&vault, &name, &hash, size, &turn, cx).await
                        {
                            log::warn!("Thock: the vault's history didn't arrive: {error:#}");
                            cx.background_executor().timer(SEND_AGAIN).await;
                            // It is offered again on the next connection.
                            if link_to(&vault, &name, cx).is_none() {
                                return;
                            }
                        }
                    }));
                }
            }
            message => {
                if let Some(answers) = &self.answers {
                    // The task that waited has ended.
                    answers.unbounded_send((name, message)).ok();
                }
            }
        }
    }

    // --- the former owner's rest ---

    fn stop_sending_history(&mut self, cx: &mut App) {
        if let Some((root, task)) = self.sending_history.take() {
            drop(task);
            history::resume(&root, cx);
        }
    }

    fn look_after_copy(&mut self, vault: Vault, cx: &mut Context<Self>) {
        let Some(editor) = editor_sync::for_project(&vault.project, cx) else {
            return;
        };
        let Some(former) = editor.read(cx).former().cloned() else {
            return;
        };
        let has_others = !vault.service.read(cx).computers().is_empty();
        // Only then, and not whenever there are none: this computer has a key
        // again when the vault is about to come back.
        if std::mem::replace(&mut self.had_others, has_others) && !has_others {
            cx.defer({
                let service = vault.service.clone();
                move |cx| {
                    let forgotten = service.update(cx, |service, cx| service.forget_identity(cx));
                    forgotten.detach_and_log_err(cx);
                }
            });
        }
        if former.has_history && self.sending_history.is_none() {
            let root = vault.root.clone();
            let task = cx.spawn(async move |this, cx| {
                while let Err(error) = send_history(&vault, cx).await {
                    log::warn!("Thock: the vault's history couldn't be sent: {error:#}");
                    cx.update(|cx| history::resume(&vault.root, cx));
                    cx.background_executor().timer(SEND_AGAIN).await;
                }
                this.update(cx, |this, cx| this.stop_sending_history(cx))
                    .ok();
            });
            self.sending_history = Some((root, task));
        }
    }

    // --- moving ---

    fn set_stage(
        &mut self,
        to: &str,
        stage: Stage,
        detail: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let status = Status::Moving {
            to: to.to_string().into(),
            stage,
            detail: detail.map(Into::into),
        };
        if self.status.as_ref() != Some(&status) {
            self.set_status(status, cx);
        }
    }

    fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status = Some(status.clone());
        cx.emit(status);
        cx.notify();
    }

    /// `thock::MoveVaultTo`. With `keeps_agent` this computer goes on using the
    /// Thock Agent, for which it must be connected to Plus.
    pub fn begin(
        &mut self,
        target: Target,
        keeps_agent: bool,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(self.task.is_none(), "This vault is already moving.");
        ensure!(
            computer_service::is_switched_on(cx),
            "Other computers are switched off in the settings."
        );
        let vault = self.vault(cx).context("This workspace isn't a vault.")?;
        match vault_role::not_here(&vault.project, cx) {
            None => {}
            Some(NotHere::RunsOn(owner)) => {
                bail!("This vault is a copy. Move it on {owner}, which owns it.")
            }
            Some(NotHere::AnotherThock) => {
                bail!("Another Thock on this computer acts for this vault. Move it there.")
            }
            Some(NotHere::HandingOver) => bail!("This vault is already moving."),
            Some(NotHere::NotKnownYet) => bail!("This vault is still opening."),
        }
        let computers = vault
            .service
            .read(cx)
            .config()
            .map(|config| config.computers)
            .unwrap_or_default();
        if let Some(sender) = computers.iter().find(|computer| computer.has_history) {
            bail!(
                "{} is still sending this vault's history here. Move the vault when that is done.",
                sender.name
            );
        }
        let to = match &target {
            Target::Waiting(invite) => invite.name.clone(),
            Target::Computer(name) => {
                ensure!(
                    computers.iter().any(|computer| computer.name == *name),
                    "{name} doesn't edit this vault."
                );
                name.clone()
            }
        };
        self.set_stage(&to, Stage::Files, None, cx);
        self.leads = true;
        self.run(vault.clone(), to, cx, async move |this, cx| {
            hand_over(&this, &vault, target, keeps_agent, cx).await
        });
        Ok(())
    }

    /// Takes up an offer that was open when Thock was closed.
    fn go_on(&mut self, vault: Vault, cx: &mut Context<Self>) {
        self.run(vault.clone(), String::new(), cx, async move |this, cx| {
            let offer = loop {
                if cx.update(|cx| is_led_elsewhere(&vault, cx)) {
                    cx.background_executor().timer(ASK_AGAIN).await;
                    continue;
                }
                let copied_from = cx.update(|cx| vault_role::copied_from(&vault.project, cx));
                if let Some(Some(owner)) = copied_from {
                    return Ok(owner.to_string());
                }
                match read_offer(&vault.fs, &vault.root).await {
                    Ok(offer) => break offer,
                    Err(error) => {
                        // Without it this computer can't know whether it is
                        // still the owner, so it must not act as one.
                        log::error!("Thock: {error:#}");
                        cx.background_executor().timer(CALL_AGAIN).await;
                    }
                }
            };
            let Some(offer) = offer else {
                return Err(anyhow!("The move was given up."));
            };
            this.update(cx, |this, cx| {
                this.set_stage(&offer.to, Stage::Accept, None, cx)
            })?;
            let to = offer.to.clone();
            let vault_id = offer.vault_id.clone();
            if let Err(Declined(sentence)) = make_offer(&this, &vault, offer, cx).await? {
                agent_credential::give_up(&vault_id, cx).await;
                bail!(sentence.unwrap_or_else(|| {
                    format!("{to} didn't have every file yet. Move the vault again.")
                }));
            }
            Ok(to)
        });
    }

    fn run(
        &mut self,
        vault: Vault,
        to: String,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(WeakEntity<Self>, &mut AsyncApp) -> Result<String> + 'static,
    ) {
        let (answers, _) = mpsc::unbounded();
        self.answers = Some(answers);
        self.task = Some(cx.spawn(async move |this, cx| {
            let moved = work(this.clone(), cx).await;
            if let Err(error) = &moved {
                log::warn!("Thock: the vault wasn't moved to {to}: {error:#}");
                // An offer that is still open can still be taken.
                if !vault.fs.is_file(&vault.root.join(OFFER_FILE)).await {
                    cx.update(|cx| {
                        if !is_led_elsewhere(&vault, cx) {
                            vault_role::set_handing_over(&vault.project, false, cx);
                        }
                    });
                }
            }
            let (message, icon) = match &moved {
                Ok(to) => (
                    format!("{to} owns this vault now. This computer keeps an editable copy"),
                    IconName::Check,
                ),
                Err(error) => (
                    format!("The vault wasn't moved: {error:#}"),
                    IconName::Warning,
                ),
            };
            vault.service.update(cx, |_, cx| {
                cx.emit(ManualSyncFinished {
                    message: message.into(),
                    icon,
                })
            });
            this.update(cx, |this, cx| {
                this.answers = None;
                this.task = None;
                this.leads = false;
                this.set_status(
                    match moved {
                        Ok(to) => Status::Moved { to: to.into() },
                        Err(error) => Status::Failed(format!("{error:#}").into()),
                    },
                    cx,
                );
            })
            .ok();
        }));
    }

    /// Whether [`Self::cancel`] still can.
    pub fn can_cancel(&self) -> bool {
        self.task.is_some()
            && matches!(&self.status, Some(Status::Moving { stage, .. }) if *stage < Stage::Offer)
    }

    /// Gives up moving the vault, before it was offered.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.can_cancel() {
            return;
        }
        self.task = None;
        self.leads = false;
        self.answers = None;
        self.status = None;
        if let Some(project) = self.project.upgrade() {
            vault_role::set_handing_over(&project, false, cx);
        }
        cx.notify();
    }

    fn listen(&mut self) -> mpsc::UnboundedReceiver<(String, HandoverMessage)> {
        let (answers, received) = mpsc::unbounded();
        self.answers = Some(answers);
        received
    }
}

/// Whether another window of this Thock moves the vault.
fn is_led_elsewhere(vault: &Vault, cx: &App) -> bool {
    vault_role::with_the_same_vault(&vault.project, cx)
        .iter()
        .filter(|project| **project != vault.project)
        .filter_map(|project| for_project(project, cx))
        .any(|handover| handover.read(cx).leads)
}

/// What this computer has for Plus.
struct PlusKeys {
    credential: Option<String>,
    /// The entries of the keychain that must be offered.
    urls: Vec<String>,
}

/// Fails when what must be there can't be read. The keychain of a Mac says that
/// it has nothing when its question is dismissed, and a service doesn't have
/// what a window keeps. The vault would move without its keys.
async fn read_plus_keys(vault: &Vault, cx: &mut AsyncApp) -> Result<PlusKeys> {
    const UNREADABLE: &str = "The keys of Thock Plus can't be read, so the vault stays here. Allow \
                              Thock to use the keychain, then move the vault again.";
    let had_keys = cx.update(|cx| {
        vault_sync::service_for_project(&vault.project, cx)
            .is_some_and(|phone| phone.read(cx).has_keys())
    });
    let credential = plus::read_credential(cx).await?;
    if credential.is_none() {
        ensure!(!had_keys, "{UNREADABLE}");
        ensure!(
            !cx.update(|cx| headless::is_headless(cx))
                || !vault_sync::has_published(&vault.fs, &vault.root).await,
            "This Thock has no Thock Plus connection, but the vault has a copy for your phone. \
             Run thock service copy-keys first."
        );
        return Ok(PlusKeys {
            credential: None,
            urls: Vec::new(),
        });
    }
    let mut urls = vec![plus::kept_secret().url];
    let vault_key = vault_sync::kept_secret().url;
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    if provider.read_credentials(&vault_key, cx).await?.is_some() {
        urls.push(vault_key);
    } else {
        ensure!(!had_keys, "{UNREADABLE}");
    }
    Ok(PlusKeys { credential, urls })
}

/// Stages 1 to 5. Until the offer is written down, an error leaves everything
/// as it was. Returns the new owner's name.
async fn hand_over(
    this: &WeakEntity<Handover>,
    vault: &Vault,
    target: Target,
    keeps_agent: bool,
    cx: &mut AsyncApp,
) -> Result<String> {
    ensure_no_other_move(this, vault, cx).await?;
    // Before anything reaches the other computer.
    read_plus_keys(vault, cx).await?;
    let to = match target {
        Target::Waiting(invite) => {
            vault
                .service
                .update(cx, |service, cx| service.call_waiting(invite, cx))
                .await?
        }
        Target::Computer(name) => name,
    };
    this.update(cx, |this, cx| this.set_stage(&to, Stage::Files, None, cx))?;
    let standing = wait_until_ready(this, vault, &to, Stage::Files, cx).await?;
    let plus_keys = read_plus_keys(vault, cx).await?;
    let has_plus = plus_keys.credential.is_some();
    let check_plus = |standing: &TakerStanding| {
        ensure!(
            !(standing.has_plus && has_plus),
            "{to} is connected to Thock Plus for another vault. Disconnect it there first."
        );
        Ok(())
    };
    check_plus(&standing)?;
    passes(Point::FilesSent, cx).await;

    this.update(cx, |this, cx| this.set_stage(&to, Stage::Stop, None, cx))?;
    let is_connected = match &plus_keys.credential {
        Some(credential) => is_accepted(credential, cx).await?,
        None => false,
    };
    let phone = cx.update(|cx| vault_sync::service_for_project(&vault.project, cx));
    // Without a connection the phone's changes stay on the server.
    if let Some(phone) = phone.as_ref().filter(|_| is_connected) {
        VaultSyncService::drain_for_handover(phone, cx)
            .await
            .context("Your phone's changes couldn't be taken, so the vault stays here")?;
    }
    history::checkpoint_for_handover(&vault.project, cx).await;
    cx.update(|cx| vault_role::set_handing_over(&vault.project, true, cx));
    // Another window's can be in the middle of a pass.
    let phones: Vec<_> = cx.update(|cx| {
        vault_role::with_the_same_vault(&vault.project, cx)
            .iter()
            .filter_map(|project| vault_sync::service_for_project(project, cx))
            .collect()
    });
    for phone in phones {
        while phone.read_with(cx, |phone, _| phone.is_working()) {
            cx.background_executor().timer(ASK_AGAIN).await;
        }
    }

    passes(Point::Stopped, cx).await;

    let mut agent = None;
    let mut has_agent = !(keeps_agent && is_connected);
    let mut declines = 0;
    loop {
        // What the phone sent last is on its way there.
        let too_long = cx.background_executor().timer(LAST_CHANGES);
        let standing = select_biased! {
            ready = wait_until_ready(this, vault, &to, Stage::Stop, cx).fuse() => ready?,
            _ = too_long.fuse() => {
                bail!("{to} didn't get the last changes in time, so the vault stays here")
            }
        };
        check_plus(&standing)?;
        this.update(cx, |this, cx| this.set_stage(&to, Stage::Offer, None, cx))?;
        let vault_id = owner(vault, cx)?.read_with(cx, |owner, _| owner.vault_id());
        if !has_agent {
            // One from a handover that was given up is of no use to anyone.
            agent_credential::give_up(&vault_id, cx).await;
            let name = vault
                .service
                .read_with(cx, |service, _| service.name().to_string());
            agent = Some(
                agent_credential::make_for_this_computer(&vault_id, &name, cx)
                    .await
                    .context("This computer couldn't be allowed the Thock Agent")?,
            );
            has_agent = true;
        }
        let made = write_offer(
            vault,
            &to,
            &standing.owner,
            keeps_agent && has_plus,
            agent.clone(),
            &plus_keys.urls,
            cx,
        )
        .await;
        let declined = match made {
            Ok(offer) => match {
                passes(Point::OfferWritten, cx).await;
                make_offer(this, vault, offer, cx).await?
            } {
                Ok(()) => return Ok(to),
                Err(Declined(None)) if declines + 1 < MOST_DECLINES => {
                    declines += 1;
                    this.update(cx, |this, cx| this.set_stage(&to, Stage::Stop, None, cx))?;
                    continue;
                }
                Err(Declined(None)) => anyhow!(
                    "{to} never had every file as it is here, however often it was asked. Look \
                     at the status there, then move the vault again."
                ),
                Err(Declined(Some(sentence))) => {
                    anyhow!("{to} didn't take the vault: {sentence}")
                }
            },
            Err(error) => error,
        };
        if agent.is_some() {
            agent_credential::give_up(&vault_id, cx).await;
        }
        return Err(declined);
    }
}

/// Two offers of one vault could both be taken. Another window may have made
/// one.
async fn ensure_no_other_move(
    this: &WeakEntity<Handover>,
    vault: &Vault,
    cx: &mut AsyncApp,
) -> Result<()> {
    let folder = crate::vault_folder::real_folder(&vault.fs, &vault.root).await;
    let others: Vec<Vault> = cx.update(|cx| {
        cx.default_global::<GlobalHandovers>()
            .0
            .values()
            .filter(|other| other.downgrade() != *this)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .filter(|other| other.read(cx).is_moving())
            .filter_map(|other| other.read(cx).vault(cx))
            .collect()
    });
    for other in others {
        ensure!(
            crate::vault_folder::real_folder(&other.fs, &other.root).await != folder,
            "This vault is already moving."
        );
    }
    ensure!(
        !vault.fs.is_file(&vault.root.join(OFFER_FILE)).await,
        "This vault is already moving."
    );
    Ok(())
}

/// Whether the server takes `credential`. It may not since an earlier move that
/// was declined after all: the other computer has the one that took its place,
/// and says so if it hasn't.
///
/// Fails on an older server, which would leave the old credential working.
/// Nothing changes on one that knows how to replace it.
pub(crate) async fn is_accepted(credential: &str, cx: &mut AsyncApp) -> Result<bool> {
    let http = cx.update(|cx| cx.http_client());
    let base_url = cx.background_spawn(async { plus::backend_url() }).await;
    let asked = plus::rotate_credential(&http, &base_url, credential, credential);
    let answer = select_biased! {
        answer = asked.fuse() => answer,
        _ = cx.background_executor().timer(ANSWER_TIME).fuse() => {
            Err(anyhow!("it took too long to answer"))
        }
    };
    let Err(error) = answer else {
        return Ok(true);
    };
    match error.downcast_ref::<PlusError>() {
        Some(PlusError::Unauthorized(_)) => Ok(false),
        Some(PlusError::Rejected { status: 404, .. }) => {
            bail!("Thock Plus can't move a vault yet. Nothing has changed. Try again another day.")
        }
        _ => Err(error.context("Thock Plus can't be asked now, so the vault stays here")),
    }
}

fn owner(vault: &Vault, cx: &mut AsyncApp) -> Result<Entity<owner_sync::OwnerSync>> {
    cx.update(|cx| owner_sync::for_project(&vault.project, cx))
        .context("the vault is still being read")
}

fn link_to(vault: &Vault, to: &str, cx: &mut AsyncApp) -> Option<Link> {
    vault
        .service
        .read_with(cx, |service, _| service.link_to(to))
}

/// Asks `to` how it stands until it has every file and nothing of its own that
/// isn't here.
async fn wait_until_ready(
    this: &WeakEntity<Handover>,
    vault: &Vault,
    to: &str,
    stage: Stage,
    cx: &mut AsyncApp,
) -> Result<TakerStanding> {
    let mut answers = this.update(cx, |this, _| this.listen())?;
    loop {
        let Some(link) = link_to(vault, to, cx) else {
            ensure!(
                vault.service.read_with(cx, |service, _| {
                    let computers = service.computers();
                    computers.iter().any(|computer| computer.name == to)
                }),
                "{to} was disconnected, so the vault stays here"
            );
            this.update(cx, |this, cx| {
                let detail = format!("Waiting for {to} to connect");
                this.set_stage(to, stage, Some(detail), cx)
            })?;
            cx.background_executor().timer(ASK_AGAIN).await;
            continue;
        };
        link.send(Message::Handover(HandoverMessage::Ask));
        let answer = async {
            loop {
                match answers.next().await {
                    Some((name, HandoverMessage::Standing(standing))) if name == to => {
                        return Some(standing);
                    }
                    Some(_) => {}
                    None => return None,
                }
            }
        };
        let standing = select_biased! {
            standing = answer.fuse() => standing.context("the move was given up")?,
            _ = link.ended().fuse() => continue,
            _ = cx.background_executor().timer(ANSWER_TIME).fuse() => {
                bail!("{to} doesn't know how to take a vault. Update Thock there first.")
            }
        };
        if let Some(problem) = standing.problem {
            bail!("{to} can't own this vault. {problem}");
        }
        if standing.waiting == 0 && standing.missing == 0 {
            ensure!(
                standing.owner.is_usable(),
                "{to} has no address that other computers can reach"
            );
            return Ok(standing);
        }
        this.update(cx, |this, cx| {
            let count = standing.waiting + standing.missing;
            let detail = match count {
                1 => "1 file to go".to_string(),
                count => format!("{count} files to go"),
            };
            this.set_stage(to, stage, Some(detail), cx)
        })?;
        cx.background_executor().timer(ASK_AGAIN).await;
    }
}

/// Stage 3, up to where it is on disk: from the last write on, the vault is on
/// offer.
async fn write_offer(
    vault: &Vault,
    to: &str,
    contact: &OwnerContact,
    may_use_agent: bool,
    agent: Option<String>,
    needed_secrets: &[String],
    cx: &mut AsyncApp,
) -> Result<OpenOffer> {
    let snapshot = owner(vault, cx)?
        .update(cx, |owner, cx| owner.snapshot(cx))
        .await?;
    let index = OfferedIndex::parse(&snapshot.index)?;
    let mut config = vault
        .service
        .read_with(cx, |service, _| service.config())
        .context("the vault was closed")?;
    let secret = Secret::new_device_secret();
    let own_name = vault
        .service
        .read_with(cx, |service, _| service.name().to_string());
    // The new owner has no use for a credential of its own for the Thock Agent.
    config.remove_computers(|computer| computer.name == to);
    let name = computer_service::unique_name(&own_name, &config.computers);
    config.computers.push(ComputerEntry {
        name: name.clone(),
        secret_sha256: secret.sha256(),
        connected_at: computer_service::timestamp(),
        // Without a credential the new owner makes one.
        may_use_agent,
        has_agent_credential: agent.is_some(),
        agent_credential_id: agent,
        has_history: true,
        ..Default::default()
    });
    let config = ComputersConfig {
        // These are how this computer is reached.
        identity: None,
        addresses: Vec::new(),
        ..config
    };
    let secrets = secrets_to_offer(&config, cx).await?;
    ensure!(
        needed_secrets.iter().all(|url| secrets.contains(url)),
        "The keys of Thock Plus can't be read any more"
    );
    let state = vault.root.join(STATE_FILE);
    let has_plus = secrets.contains(&plus::kept_secret().url);
    let plus_state = if has_plus && vault.fs.is_file(&state).await {
        Some(vault.fs.load(&state).await?)
    } else {
        None
    };

    let folder = vault.root.join(OFFER_FOLDER);
    taking::remove_folder(&vault.fs, &folder).await?;
    vault.fs.create_dir(&folder).await?;
    let files = [
        (INDEX, Some(snapshot.index)),
        (CHANGES, Some(snapshot.changes)),
        (
            APPLIED,
            Some(String::from_utf8_lossy(&snapshot.applied).into_owned()),
        ),
        (COMPUTERS, Some(toml::to_string_pretty(&config)?)),
        (PLUS_STATE, plus_state),
    ];
    for (name, text) in files {
        if let Some(text) = text {
            vault
                .fs
                .atomic_write_durably(folder.join(name), text)
                .await?;
        }
    }
    let secret_entry = editor_sync::keep_secret(&name, &secret, cx).await?;
    let offer = OpenOffer {
        id: hex::encode(rand::random::<[u8; 16]>()),
        to: to.to_string(),
        contact: contact.clone(),
        vault_id: snapshot.vault_id,
        epoch: snapshot.epoch,
        head: index.position.number,
        check: index.position.check,
        name,
        secret_entry,
        secrets,
    };
    // Without it after a power cut, this computer would take itself for the
    // owner although the other one may have accepted.
    let written = vault
        .fs
        .atomic_write_durably(
            vault.root.join(OFFER_FILE),
            serde_json::to_string_pretty(&offer)?,
        )
        .await;
    if let Err(error) = written {
        close_offer(vault, &offer, cx).await?;
        return Err(error.context("The offer couldn't be written down"));
    }
    Ok(offer)
}

/// The entries of the keychain that go to the new owner, whose list of
/// computers is `config`.
async fn secrets_to_offer(config: &ComputersConfig, cx: &AsyncApp) -> Result<Vec<String>> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let called = config.computers.iter().filter_map(|computer| {
        let called = computer.call.as_ref()?;
        Some(called.kept_secret().url)
    });
    let mut secrets = Vec::new();
    for url in own_urls().into_iter().chain(called) {
        if provider.read_credentials(&url, cx).await?.is_some() {
            secrets.push(url);
        }
    }
    // Left from a connection to Plus that was ended. It opens nothing, and
    // would write over the key of a vault there.
    if !secrets.contains(&plus::kept_secret().url) {
        let vault_key = vault_sync::kept_secret().url;
        secrets.retain(|url| *url != vault_key);
    }
    Ok(secrets)
}

async fn read_offer(fs: &Arc<dyn Fs>, root: &Path) -> Result<Option<OpenOffer>> {
    let path = root.join(OFFER_FILE);
    if !fs.is_file(&path).await {
        return Ok(None);
    }
    let offer = serde_json::from_str(&fs.load(&path).await?)
        .with_context(|| format!("reading {OFFER_FILE}"))?;
    Ok(Some(offer))
}

/// The computer that the vault in `root` is offered to, as it is listed here.
pub(crate) async fn offered_to(fs: &Arc<dyn Fs>, root: &Path) -> Result<Option<String>> {
    Ok(read_offer(fs, root).await?.map(|offer| offer.to))
}

/// Forgets an offer that nobody took.
async fn close_offer(vault: &Vault, offer: &OpenOffer, cx: &mut AsyncApp) -> Result<()> {
    taking::remove_file(&vault.fs, &vault.root.join(OFFER_FILE)).await?;
    taking::remove_folder(&vault.fs, &vault.root.join(OFFER_FOLDER))
        .await
        .log_err();
    editor_sync::delete_secret(&offer.secret_entry, cx)
        .await
        .log_err();
    Ok(())
}

/// Offers the vault until the other computer has taken it, after which this one
/// has stepped down, or says that it hasn't.
async fn make_offer(
    this: &WeakEntity<Handover>,
    vault: &Vault,
    offer: OpenOffer,
    cx: &mut AsyncApp,
) -> Result<std::result::Result<(), Declined>> {
    let mut answers = this.update(cx, |this, cx| {
        this.set_stage(&offer.to, Stage::Accept, None, cx);
        this.listen()
    })?;
    // Which of the times it was made is answered: a `declined` that was still
    // on its way says nothing about the offer that was made after it.
    let mut last_made: Option<String> = None;
    let mut send_pause = CALL_AGAIN;
    let mut pause = ASK_AGAIN;
    let mut next_call = cx.background_executor().now();
    let contact = loop {
        let link = link_to(vault, &offer.to, cx);
        if link.is_none() && !is_still_open(vault, &offer, cx).await? {
            return Ok(Ok(()));
        }
        if link.is_some() {
            pause = ASK_AGAIN;
            next_call = cx.background_executor().now();
            let time = hex::encode(rand::random::<[u8; 4]>());
            last_made = Some(format!("{}-{time}", offer.id));
        }
        let answered = async {
            while let Some((name, message)) = answers.next().await {
                if name != offer.to {
                    continue;
                }
                match message {
                    HandoverMessage::Accepted { id, owner }
                        if id.starts_with(&offer.id)
                            && owner.is_usable()
                            && owner.fingerprint == offer.contact.fingerprint =>
                    {
                        return Ok(owner);
                    }
                    HandoverMessage::Declined { id, sentence }
                        if last_made.as_ref() == Some(&id) =>
                    {
                        return Err(Declined(sentence));
                    }
                    _ => {}
                }
            }
            futures::future::pending().await
        };
        let answer = if let (Some(link), Some(id)) = (link, &last_made) {
            match send_offer(vault, id, &offer, &link, cx).await {
                Ok(()) => {
                    send_pause = CALL_AGAIN;
                    this.update(cx, |this, cx| {
                        this.set_stage(&offer.to, Stage::Accept, None, cx)
                    })?;
                    passes(Point::OfferSent, cx).await;
                    select_biased! {
                        answer = answered.fuse() => Some(answer),
                        _ = link.ended().fuse() => None,
                    }
                }
                Err(error) => {
                    log::warn!("Thock: the vault can't be offered now: {error:#}");
                    this.update(cx, |this, cx| {
                        let detail = format!("Tried again soon: {error:#}");
                        this.set_stage(&offer.to, Stage::Accept, Some(detail), cx)
                    })?;
                    cx.background_executor().timer(send_pause).await;
                    // A Mac may ask for a password each time.
                    send_pause = (send_pause * 2).min(SEND_AGAIN);
                    None
                }
            }
        } else {
            let is_time = cx.background_executor().now() >= next_call;
            let is_owner = async { is_time && owns_the_vault(&offer, cx).await };
            let answer = select_biased! {
                answer = answered.fuse() => Some(answer),
                is_owner = is_owner.fuse() => is_owner.then(|| Ok(offer.contact.clone())),
            };
            if is_time {
                next_call = cx.background_executor().now() + pause;
                pause = (pause * 2).min(CALL_SELDOM);
            }
            answer
        };
        match answer {
            Some(Ok(contact)) => break contact,
            Some(Err(declined)) => {
                close_offer(vault, &offer, cx).await?;
                return Ok(Err(declined));
            }
            None => cx.background_executor().timer(ASK_AGAIN).await,
        }
    };
    passes(Point::Answered, cx).await;
    this.update(cx, |this, cx| {
        this.set_stage(&offer.to, Stage::StepDown, None, cx)
    })?;
    while let Err(error) = step_down(vault, &offer, &contact, cx).await {
        log::error!("Thock: this computer can't become an editing one yet: {error:#}");
        cx.background_executor().timer(CALL_AGAIN).await;
    }
    Ok(Ok(()))
}

/// Whether `offer` still waits for its answer: `false` when this computer has
/// stepped down after it, and an error when it was given up.
async fn is_still_open(vault: &Vault, offer: &OpenOffer, cx: &mut AsyncApp) -> Result<bool> {
    let stepped_down = cx.update(|cx| cx.default_global::<SteppedDown>().clone());
    if stepped_down.0.lock().await.contains(&offer.id) {
        return Ok(false);
    }
    let open = read_offer(&vault.fs, &vault.root).await?;
    ensure!(
        open.is_some_and(|open| open.id == offer.id),
        "The move was given up."
    );
    Ok(true)
}

async fn send_offer(
    vault: &Vault,
    id: &str,
    offer: &OpenOffer,
    link: &Link,
    cx: &mut AsyncApp,
) -> Result<()> {
    let folder = vault.root.join(OFFER_FOLDER);
    let mut files = Vec::new();
    let mut handed = HashMap::new();
    for name in OFFERED {
        let path = folder.join(name);
        if !vault.fs.is_file(&path).await {
            continue;
        }
        let content = vault.fs.load_bytes(&path).await?;
        let hash = content_hash(&content);
        handed.insert(hash.clone(), path);
        files.push(OfferedFile {
            name: name.to_string(),
            hash,
            size: content.len() as u64,
        });
    }
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let mut secrets = Vec::new();
    for url in &offer.secrets {
        let Some((username, secret)) = provider.read_credentials(url, cx).await? else {
            bail!(
                "The vault's keys can't be read. Open the vault the way it was opened before, or \
                 allow Thock to use the keychain"
            );
        };
        secrets.push(HandoverMessage::Secret {
            id: id.to_string(),
            url: url.clone(),
            username,
            secret: Secret::from_text(String::from_utf8(secret)?),
        });
    }
    owner(vault, cx)?.read_with(cx, |owner, _| owner.hand_out(handed));
    let count = secrets.len();
    for secret in secrets {
        link.send(Message::Handover(secret));
    }
    link.send(Message::Handover(HandoverMessage::Offer(Offer {
        id: id.to_string(),
        epoch: offer.epoch,
        fingerprint: offer.contact.fingerprint.clone(),
        files,
        secrets: count,
    })));
    Ok(())
}

/// Whether the computer the vault was offered to answers as its owner. Only the
/// one with the key it named then is asked, and no other can say so.
async fn owns_the_vault(offer: &OpenOffer, cx: &AsyncApp) -> bool {
    let Ok(Some(secret)) = editor_sync::read_secret(&offer.secret_entry, cx).await else {
        return false;
    };
    let hello = Message::Hello(Hello {
        protocol: PROTOCOL,
        secret,
        vault_id: offer.vault_id.clone(),
        epoch: offer.epoch.saturating_sub(1),
        have_through: offer.head,
        check: offer.check.clone(),
    });
    let answer = introduce(&offer.contact, &hello, cx.background_executor()).await;
    matches!(answer, Ok((_, Message::Welcome(welcome), _)) if welcome.epoch >= offer.epoch)
}

/// Stage 5. It can be done again from the start until `state.json` is written,
/// and the rest of it is done at the next start when it is cut short. From then
/// on `state.json` belongs to the copy, whose bases have moved on from the
/// offer's.
async fn step_down(
    vault: &Vault,
    offer: &OpenOffer,
    contact: &OwnerContact,
    cx: &mut AsyncApp,
) -> Result<()> {
    let stepped_down = cx.update(|cx| cx.default_global::<SteppedDown>().clone());
    let mut stepped_down = stepped_down.0.lock().await;
    if stepped_down.contains(&offer.id) {
        return Ok(());
    }
    let state_file = vault.root.join(STATE_FILE);
    // There is none before the first upload to the Plus server.
    let state = vault_role::state_text(&vault.fs, &vault.root).await?;
    let is_copy = state.is_some_and(|state| vault_role::is_a_copy(&state));
    if !is_copy {
        let index = vault
            .fs
            .load(&vault.root.join(OFFER_FOLDER).join(INDEX))
            .await?;
        let state = editor_sync::former_owner_state(
            OfferedIndex::parse(&index)?,
            contact.clone(),
            offer.name.clone(),
            offer.secret_entry.clone(),
            offer.secrets.clone(),
        )?;
        taking::forget_finished(&vault.fs, &vault.root, cx).await?;
        vault_role::mark_as_copy(&vault.fs, &vault.root).await?;
        vault.fs.atomic_write_durably(state_file, state).await?;
    }
    passes(Point::RoleGivenUp, cx).await;
    // What fails here is tried again when the copy is opened.
    taking::finish_stepping_down(&vault.fs, &vault.root, cx)
        .await
        .log_err();
    let folder = crate::vault_folder::real_folder(&vault.fs, &vault.root).await;
    editor_sync::begin_again(&folder, cx).await;
    stepped_down.insert(offer.id.clone());
    Ok(())
}

// --- the history (stage 6) ---

/// Offers the history to the new owner until it has all of it, or fails when
/// the connection is lost. Nothing is added to it meanwhile, which may not last
/// until that computer is on again.
async fn send_history(vault: &Vault, cx: &mut AsyncApp) -> Result<()> {
    let still_has_it = |cx: &mut AsyncApp| {
        cx.update(|cx| {
            let editor = editor_sync::for_project(&vault.project, cx)?;
            editor.read(cx).former()?.has_history.then_some(editor)
        })
    };
    // What the new owner lacks of the notes comes first.
    loop {
        let Some(editor) = still_has_it(cx) else {
            return Ok(());
        };
        if editor.read_with(cx, |editor, _| editor.settled_link().is_some()) {
            break;
        }
        cx.background_executor().timer(ASK_AGAIN).await;
    }
    // The first full round with the new owner is over.
    taking::remove_folder(&vault.fs, &vault.root.join(OFFER_FOLDER))
        .await
        .log_err();

    history::pause(&vault.root, cx).await;
    let (fs, root) = (vault.fs.clone(), vault.root.clone());
    let files = cx
        .background_spawn(async move { moved_history::list(&fs, &root).await })
        .await?;
    let list: Vec<&HistoryFile> = files.iter().map(|(file, _)| file).collect();
    let list = serde_json::to_string(&list)?;
    let (hash, size) = (content_hash(list.as_bytes()), list.len() as u64);
    let list_file = vault.root.join(HISTORY_LIST);
    vault.fs.atomic_write(list_file.clone(), list).await?;
    let mut handed: HashMap<String, PathBuf> = files
        .into_iter()
        .map(|(file, path)| (file.hash, path))
        .collect();
    handed.insert(hash.clone(), list_file.clone());

    while let Some(editor) = still_has_it(cx) {
        let link = editor.read_with(cx, |editor, _| {
            editor.hand_out(handed.clone());
            editor.settled_link()
        });
        let link = link.context("the connection was lost")?;
        link.send(Message::Handover(HandoverMessage::History {
            hash: hash.clone(),
            size,
        }));
        // The files are asked for by hash, whatever else goes on.
        while link.is_open() && still_has_it(cx).is_some() {
            cx.background_executor().timer(ASK_AGAIN).await;
        }
    }
    if let Some(editor) = cx.update(|cx| editor_sync::for_project(&vault.project, cx)) {
        editor.read_with(cx, |editor, _| editor.hand_out(HashMap::new()));
    }
    taking::remove_file(&vault.fs, &list_file).await
}

/// Gets the history that `from` kept while it owned the vault and puts it in
/// place of the one that began when this computer joined.
async fn receive_history(
    vault: &Vault,
    from: &str,
    hash: &str,
    size: u64,
    turn: &Arc<futures::lock::Mutex<()>>,
    cx: &mut AsyncApp,
) -> Result<()> {
    // One that is being put in place is finished first.
    let turn = turn.clone().lock_owned().await;
    let link = link_to(vault, from, cx).context("the connection was lost")?;
    let is_expected = vault.service.read_with(cx, |service, _| {
        let mut computers = service
            .config()
            .into_iter()
            .flat_map(|config| config.computers);
        computers.any(|computer| computer.name == from && computer.has_history)
    });
    if !is_expected {
        link.send(Message::Handover(HandoverMessage::HistoryKept));
        return Ok(());
    }
    ensure!(
        size <= MAX_HISTORY_LIST,
        "the list of its files is too long"
    );
    let (fs, root) = (&vault.fs, &vault.root);
    let list = link
        .fetch(HISTORY_LIST.to_string(), hash.to_string(), Some(size))
        .await?;
    let files = fs.load(list.path()).await;
    list.discard(fs).await;
    let files: Vec<HistoryFile> = serde_json::from_str(&files?)?;
    let places = moved_history::places(root, &files)?;
    if !files.is_empty() {
        let fetches = files.iter().zip(&places).map(|(file, place)| {
            let (link, fs) = (link.clone(), fs.clone());
            let (file, place) = (file.clone(), place.clone());
            cx.background_spawn(async move { fetch_into(&fs, &link, &file, &place).await })
        });
        let mut fetches = futures::stream::iter(fetches).buffer_unordered(HISTORY_FETCHES);
        while let Some(fetched) = fetches.next().await {
            fetched?;
            passes(Point::HistoryArriving, cx).await;
        }
        moved_history::complete(fs, root, &places).await?;
    }
    // By itself: when the connection is lost and the history is offered again,
    // this must not be left with the history paused.
    let (done, is_done) = oneshot::channel();
    cx.spawn({
        let (vault, from) = (vault.clone(), from.to_string());
        async move |cx| {
            done.send(put_in_place(&vault, from, &link, cx).await).ok();
            drop(turn);
        }
    })
    .detach();
    is_done.await?
}

async fn put_in_place(vault: &Vault, from: String, link: &Link, cx: &mut AsyncApp) -> Result<()> {
    // Before it is put in place, which is done at the next start if not now:
    // it must not be asked for twice, or the older one would go aside.
    vault
        .service
        .update(cx, |service, cx| {
            service.change_config(
                move |config| {
                    for computer in &mut config.computers {
                        computer.has_history &= computer.name != from;
                    }
                },
                cx,
            )
        })
        .await?;
    link.send(Message::Handover(HandoverMessage::HistoryKept));
    history::pause(&vault.root, cx).await;
    passes(Point::HistoryArrived, cx).await;
    let adopted = moved_history::adopt(&vault.fs, &vault.root).await;
    // Opening it again takes a restore point on top.
    cx.update(|cx| history::resume(&vault.root, cx));
    adopted
}

async fn fetch_into(fs: &Arc<dyn Fs>, link: &Link, file: &HistoryFile, place: &Path) -> Result<()> {
    if fs.is_file(place).await
        && crate::sync_write::hash_file(fs, place).await? == (file.hash.clone(), file.size)
    {
        return Ok(());
    }
    let received = link
        .fetch(file.path.clone(), file.hash.clone(), Some(file.size))
        .await?;
    if let Some(folder) = place.parent() {
        fs.create_dir(folder).await?;
    }
    let options = fs::RenameOptions {
        overwrite: true,
        ..Default::default()
    };
    fs.rename(received.path(), place, options).await
}

/// The computers that still have the history of a time before this one owned
/// the vault.
pub fn histories_to_come(service: &ComputerService) -> BTreeSet<String> {
    let computers = service
        .config()
        .into_iter()
        .flat_map(|config| config.computers);
    computers
        .filter(|computer| computer.has_history)
        .map(|computer| computer.name)
        .collect()
}

#[cfg(test)]
pub(crate) mod tests;
