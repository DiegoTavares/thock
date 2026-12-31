//! The owner's end of the connection to other computers (spec
//! `thock/specs/v65-vault-owner.md` §6.1, §7.1, §7.2): the list of computers
//! that may edit a copy of the vault, the listener they call and when it is
//! open, and letting a new one in. What travels once a computer is connected
//! is in `computer_link.rs`; what the owner does with it is behind
//! [`OwnerSide`].

use anyhow::{Context as _, Result, bail, ensure};
use chrono::{SecondsFormat, Utc};
use command_palette_hooks::CommandPaletteFilter;
use fs::{CopyOptions, Fs};
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, Either, select};
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _, select_biased};
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, EntityId, EventEmitter,
    Global, Task,
};
use project::Project;
use serde::{Deserialize, Serialize};
use settings::{Settings as _, SettingsStore};
use smol::Async;
use std::any::TypeId;
use std::collections::HashMap;
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};
use thock_sync_core::{
    ChangeResult, DeleteChange, Position, PutChange, continues, reduce_device_name,
};
use util::ResultExt as _;
use workspace::Workspace;

use crate::ThockSettings;
use crate::bridge_service::{desk_addresses, desk_name};
use crate::calendar_service::{ManualSyncFinished, show_sync_toast};
use crate::computer_link::{
    Calling, Channel, ComputerInvite, DEFAULT_BIND, DEFAULT_PORT, FirstFrame, Follow,
    HandoverMessage, Hello, Identity, Link, LinkEvent, LinkHandler, MAX_ADDRESSES, Message, Moved,
    OwnerContact, PROTOCOL, PartialStore, PutAnswer, Refusal, RefusalCode, Secret, Standing,
    Welcome, before, constant_time_eq, introduce, is_address, is_caller_near, serve_link,
};
use crate::plus::CurrentEntitlement;
use crate::vault::{VAULT_CONFIG_FILE, VAULT_MARKER_DIR, Vault, VaultStatus};
use crate::vault_role::{self, NotHere};
use crate::vault_secrets::{self, KeptSecret};
use crate::{
    agent_credential, computer_pickers, copy_modals, editor_sync, handover, handover_modals,
    headless, owner_sync,
};

pub(crate) mod agent_access;
pub(crate) mod moving;
pub use agent_access::AgentAccess;
use agent_access::{AgentWorker, AgentsState, Stopped};

/// The computers that edit a copy of this vault, and how they reach it.
pub const COMPUTERS_FILE: &str = ".thock/sync/computers.toml";
const KEYCHAIN_PREFIX: &str = "https://thethock.com/computer-link/";

pub const LINK_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How long a caller has to prove itself, the handshake included.
const PROOF_DEADLINE: Duration = Duration::from_secs(5);
/// Wrong codes or secrets in a row from one address, and what they cost.
const MAX_WRONG: u32 = 5;
const SHUT_FOR: Duration = Duration::from_secs(60);
/// A computer tries all of the owner's addresses at once, and several of them
/// can lead here from the same address.
const MAX_UNPROVEN_PER_ADDRESS: usize = MAX_ADDRESSES;
const MAX_UNPROVEN: usize = 64;
/// How long a computer that is being disconnected has to hear why its Thock
/// Agent stops.
const LAST_WORD: Duration = Duration::from_millis(300);
/// How long a computer that asked to be forgotten has to hear that it was.
const FAREWELL_DEADLINE: Duration = Duration::from_secs(10);
const BIND_RETRY: Duration = Duration::from_secs(5);
/// How long until a secret or a list that couldn't be read is read again. The
/// keychain can ask the person each time.
const READ_RETRY: Duration = Duration::from_secs(60);
/// How often old parts of interrupted transfers are deleted.
const CLEAN_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// Looking up this computer's own name can hang on some networks.
const ADDRESSES_DEADLINE: Duration = Duration::from_secs(2);

gpui::actions!(
    thock,
    [
        /// Shows a link to paste into Thock on another computer of yours, so
        /// this vault can be edited there too.
        ConnectComputer,
        /// Adds a name or address where this vault's owner can be reached,
        /// for example on a private network.
        AddOwnerAddress,
        /// Stops another computer of yours from editing this vault. Its copy
        /// of the notes stays on it.
        DisconnectComputer,
        /// Lets another computer of yours use the Thock Agent on your Thock
        /// Plus allowance, or stops that.
        AllowThockAgent,
        /// Lists the notes that have a second version beside them, from an
        /// edit made on another computer at the same time.
        ShowSecondVersions,
        /// Brings a vault you keep on another computer onto this one. Paste
        /// the link that computer shows.
        JoinVault,
        /// Stops keeping this vault on this computer and deletes it from
        /// here. Your vault on the computer that owns it is not affected.
        RemoveThisCopy,
        /// Stops following the computer that owns this vault and keeps this
        /// copy as a vault of its own.
        KeepAsOwnVault,
        /// Makes another computer of yours the owner of this vault. This
        /// computer keeps an editable copy.
        MoveVaultTo,
        /// Waits in an empty folder on this computer for a vault that another
        /// computer of yours owns, and shows the link to paste there.
        ReceiveVault,
    ]
);

pub fn init(cx: &mut App) {
    show_or_hide_actions(cx);
    cx.observe_global::<SettingsStore>(show_or_hide_actions)
        .detach();
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        let project = workspace.project().clone();
        if !project.read(cx).is_local() {
            return;
        }
        let service = cx.new(|cx| ComputerService::new(project.clone(), cx));
        cx.subscribe(&service, |workspace, _, event: &ManualSyncFinished, cx| {
            show_sync_toast(workspace, event, cx);
        })
        .detach();
        let project_id = project.entity_id();
        cx.default_global::<GlobalComputerServices>()
            .0
            .insert(project_id, service.clone());
        owner_sync::attach(&project, &service, cx);
        editor_sync::attach(&project, &service, cx);
        handover::attach(&project, &service, cx);
        cx.on_release(move |_, cx| {
            owner_sync::detach(project_id, cx);
            editor_sync::detach(project_id, cx);
            handover::detach(project_id, cx);
            cx.default_global::<GlobalComputerServices>()
                .0
                .remove(&project_id);
        })
        .detach();
        register_workspace_actions(workspace);
    })
    .detach();
}

/// The switch `vault_sync.computers`.
pub fn is_switched_on(cx: &App) -> bool {
    ThockSettings::try_get(cx).is_some_and(|settings| settings.computers)
}

fn show_or_hide_actions(cx: &mut App) {
    let actions = [
        TypeId::of::<ConnectComputer>(),
        TypeId::of::<AddOwnerAddress>(),
        TypeId::of::<DisconnectComputer>(),
        TypeId::of::<AllowThockAgent>(),
        TypeId::of::<ShowSecondVersions>(),
        TypeId::of::<JoinVault>(),
        TypeId::of::<RemoveThisCopy>(),
        TypeId::of::<KeepAsOwnVault>(),
        TypeId::of::<MoveVaultTo>(),
        TypeId::of::<ReceiveVault>(),
    ];
    let on = is_switched_on(cx);
    if CommandPaletteFilter::try_global(cx).is_none() {
        return;
    }
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if on {
            filter.show_action_types(&actions);
        } else {
            filter.hide_action_types(&actions);
        }
    });
}

pub(crate) fn register_workspace_actions(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ConnectComputer, window, cx| {
        // A copy has no copies of its own.
        if is_switched_on(cx) && vault_role::says_not_here(workspace, cx) {
            return;
        }
        let Some(service) = service_for_action(workspace, cx) else {
            return;
        };
        workspace.toggle_modal(window, cx, |window, cx| {
            crate::connect_computer::ConnectComputerModal::new(service.downgrade(), window, cx)
        });
    });
    workspace.register_action(|workspace, _: &AddOwnerAddress, window, cx| {
        let Some(service) = service_for_action(workspace, cx) else {
            return;
        };
        workspace.toggle_modal(window, cx, |window, cx| {
            crate::connect_computer::AddOwnerAddressModal::new(service.downgrade(), window, cx)
        });
    });
    workspace.register_action(|workspace, _: &DisconnectComputer, window, cx| {
        if is_switched_on(cx) && vault_role::says_not_here(workspace, cx) {
            return;
        }
        if let Some(service) = service_for_action(workspace, cx) {
            computer_pickers::disconnect_computer(workspace, &service, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &AllowThockAgent, window, cx| {
        if is_switched_on(cx) && vault_role::says_not_here(workspace, cx) {
            return;
        }
        if let Some(service) = service_for_action(workspace, cx) {
            computer_pickers::allow_agent(workspace, &service, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &ShowSecondVersions, window, cx| {
        if service_for_action(workspace, cx).is_some() {
            computer_pickers::show_second_versions(workspace, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &JoinVault, window, cx| {
        if is_switched_on(cx) {
            copy_modals::join_vault(workspace, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &RemoveThisCopy, window, cx| {
        if is_switched_on(cx) {
            copy_modals::remove_this_copy(workspace, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &KeepAsOwnVault, window, cx| {
        if is_switched_on(cx) {
            copy_modals::keep_as_own_vault(workspace, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &MoveVaultTo, window, cx| {
        // One that is under way is shown.
        let is_moving = handover::for_project(workspace.project(), cx)
            .is_some_and(|handover| handover.read(cx).is_moving());
        if is_switched_on(cx) && !is_moving && vault_role::says_not_here(workspace, cx) {
            return;
        }
        if let Some(service) = service_for_action(workspace, cx) {
            handover_modals::move_vault_to(workspace, &service, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &ReceiveVault, window, cx| {
        if is_switched_on(cx) {
            handover_modals::receive_vault(workspace, window, cx);
        }
    });
}

/// The service an action works on, or `None` with the reason shown.
fn service_for_action(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<Entity<ComputerService>> {
    if !is_switched_on(cx) {
        return None;
    }
    let service = service_for_project(workspace.project(), cx)?;
    if service.read(cx).computers.is_none() {
        workspace.show_error(
            "This workspace isn't a Thock vault, so there is nothing to edit elsewhere."
                .to_string(),
            cx,
        );
        return None;
    }
    Some(service)
}

#[derive(Default)]
struct GlobalComputerServices(HashMap<EntityId, Entity<ComputerService>>);

impl Global for GlobalComputerServices {}

pub fn service_for_project(project: &Entity<Project>, cx: &App) -> Option<Entity<ComputerService>> {
    cx.try_global::<GlobalComputerServices>()?
        .0
        .get(&project.entity_id())
        .cloned()
}

/// Every open project that has a service.
pub(crate) fn projects(cx: &App) -> Vec<Entity<Project>> {
    let Some(services) = cx.try_global::<GlobalComputerServices>() else {
        return Vec::new();
    };
    let services = services.0.values();
    services
        .map(|service| service.read(cx).project.clone())
        .collect()
}

#[cfg(test)]
pub(crate) fn close_for_test(project_id: EntityId, cx: &mut App) {
    cx.default_global::<GlobalComputerServices>()
        .0
        .remove(&project_id);
}

#[cfg(test)]
pub(crate) fn close_all_for_test(cx: &mut App) {
    cx.set_global(GlobalComputerServices::default());
}

// --- computers.toml ---

/// `computers.toml` (§6.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComputersConfig {
    pub port: u16,
    pub bind: String,
    /// Names and addresses the person added, offered beside the ones this
    /// computer finds out by itself.
    pub addresses: Vec<String>,
    /// Which keychain entry holds the key of this vault's listener.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// The agent credentials of computers that may no longer use the Thock
    /// Agent, until the server has ended them (§7.8).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ending_agent_credentials: Vec<String>,
    #[serde(rename = "computer", skip_serializing_if = "Vec::is_empty")]
    pub computers: Vec<ComputerEntry>,
}

/// One editing computer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerEntry {
    pub name: String,
    pub secret_sha256: String,
    #[serde(default)]
    pub connected_at: String,
    #[serde(default)]
    pub last_called: String,
    /// Whether it may use the Thock Agent on the owner's allowance (§7.8).
    #[serde(default)]
    pub may_use_agent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_credential_id: Option<String>,
    /// Whether the computer has it. Until then this one keeps it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_agent_credential: bool,
    /// Set while a credential is asked for, to find the one that was made if
    /// the answer never arrives: the credentials of this name from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_credentials_before: Option<Vec<String>>,
    /// It owned the vault before and has the history from then, until that is
    /// here (§11.1 stage 6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_history: bool,
    /// It waits to be handed the vault and is called, instead of calling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<moving::Called>,
}

impl Default for ComputersConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            bind: DEFAULT_BIND.to_string(),
            addresses: Vec::new(),
            identity: None,
            ending_agent_credentials: Vec::new(),
            computers: Vec::new(),
        }
    }
}

impl ComputersConfig {
    /// Reads the file's text. A field or a computer that makes no sense is
    /// left out; an error means that nothing could be read.
    pub fn parse(text: &str) -> Result<Self> {
        fn field<T: serde::de::DeserializeOwned>(table: &mut toml::Table, name: &str) -> Option<T> {
            table
                .remove(name)?
                .try_into()
                .with_context(|| format!("reading {name} of {COMPUTERS_FILE}"))
                .log_err()
        }

        let mut table: toml::Table = text.parse()?;
        let default = Self::default();
        let mut addresses: Vec<String> = field(&mut table, "addresses").unwrap_or_default();
        addresses.retain(|address| is_address(address));
        addresses.truncate(MAX_ADDRESSES);
        let entries: Vec<toml::Value> = field(&mut table, "computer").unwrap_or_default();
        let mut computers: Vec<ComputerEntry> = Vec::new();
        for entry in entries {
            let entry: Option<ComputerEntry> = entry
                .try_into()
                .with_context(|| format!("reading a computer of {COMPUTERS_FILE}"))
                .log_err();
            if let Some(entry) = entry
                && !entry.name.is_empty()
                && !computers.iter().any(|other| other.name == entry.name)
            {
                computers.push(entry);
            }
        }
        Ok(Self {
            port: field(&mut table, "port").unwrap_or(default.port),
            bind: field(&mut table, "bind").unwrap_or(default.bind),
            addresses,
            identity: field(&mut table, "identity"),
            ending_agent_credentials: field(&mut table, "ending_agent_credentials")
                .unwrap_or_default(),
            computers,
        })
    }

    /// Takes computers off the list. What they used the Thock Agent with is
    /// ended.
    pub(crate) fn remove_computers(&mut self, is_removed: impl Fn(&ComputerEntry) -> bool) {
        for computer in &mut self.computers {
            if is_removed(computer) {
                self.ending_agent_credentials
                    .extend(computer.agent_credential_id.take());
            }
        }
        self.computers.retain(|computer| !is_removed(computer));
    }
}

/// The name a computer is listed under: what it calls itself, reduced to what
/// can be in a file name, and different from every other. Names that differ
/// only in case would give second versions the same file on some disks.
pub(crate) fn unique_name(wanted: &str, computers: &[ComputerEntry]) -> String {
    let wanted = reduce_device_name(wanted);
    let mut name = wanted.clone();
    let mut number = 1;
    while computers
        .iter()
        .any(|computer| computer.name.to_lowercase() == name.to_lowercase())
    {
        number += 1;
        name = format!("{wanted} {number}");
    }
    name
}

pub(crate) fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

// --- what the listener and the service share ---

/// Where the owner's record stands, for `welcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerRecord {
    pub vault_id: String,
    pub epoch: u64,
    /// The latest change number.
    pub head: u64,
    /// The record's own check value for the number that was asked about, or
    /// `None` when it does not hold that number.
    pub check: Option<String>,
}

/// The layer above the listener: the owner's record of the vault.
pub trait OwnerSide: Send + Sync + 'static {
    fn record(&self, have_through: u64) -> BoxFuture<'static, Result<OwnerRecord>>;

    /// An editing computer was let in and `welcome` is on its way. Send the
    /// rows after `standing.position` (all of them when `continues` is
    /// false), then `caught_up`, then every row as files change. The handler
    /// is given what the computer sends.
    fn connected(
        &self,
        computer: String,
        standing: Standing,
        continues: bool,
        link: Link,
    ) -> Arc<dyn LinkHandler>;
}

/// This computer's names and addresses. Slow, and never called on the
/// foreground.
type OwnAddresses = Arc<dyn Fn(u16) -> Vec<String> + Send + Sync>;

struct WaitingLink {
    code_sha256: String,
    expires_at: Instant,
    /// Someone was let in with it. The listener stays open for them while they
    /// are being listed.
    is_used: bool,
    /// Whether the computer that uses it may use the Thock Agent.
    may_use_agent: bool,
}

#[derive(Default)]
struct Wrong {
    in_a_row: u32,
    /// The hashes of the unknown secrets among them.
    secrets: Vec<String>,
    shut_until: Option<Instant>,
}

#[derive(Default)]
struct ComputersState {
    config: ComputersConfig,
    is_loaded: bool,
    /// The file on disk could not be read. It is kept beside the new one when
    /// something has to be written.
    unreadable: bool,
    /// Why there is no list at all: it could not be read yet.
    never_read: Option<String>,
    waiting: Option<WaitingLink>,
    unproven: HashMap<IpAddr, usize>,
    wrong: HashMap<IpAddr, Wrong>,
    /// Computers that were taken off the list and are still being told.
    leaving: usize,
    open: HashMap<String, Link>,
    own_addresses: Vec<String>,
    agents: AgentsState,
}

/// The computers of one vault: shared by the service on the foreground and the
/// listener in the background.
struct Computers {
    fs: Arc<dyn Fs>,
    path: PathBuf,
    executor: BackgroundExecutor,
    /// This computer's name.
    name: String,
    own_addresses: OwnAddresses,
    store: PartialStore,
    owner: Mutex<Option<Arc<dyn OwnerSide>>>,
    /// Set on a former owner, which only tells the others where the vault is.
    moved: Mutex<Option<Moved>>,
    /// Who hears what computers say about moving the vault, by their names.
    movers: Mutex<Option<mpsc::UnboundedSender<(String, HandoverMessage)>>>,
    state: Mutex<ComputersState>,
    /// Held from reading the list to writing it, so that no two changes of the
    /// file overlap.
    writing: futures::lock::Mutex<()>,
    changed: mpsc::UnboundedSender<()>,
}

/// One caller that has not proven itself, counted until it has or is gone.
struct Unproven {
    computers: Arc<Computers>,
    address: IpAddr,
}

impl Drop for Unproven {
    fn drop(&mut self) {
        let mut state = self.computers.state();
        if let Some(count) = state.unproven.get_mut(&self.address) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.unproven.remove(&self.address);
            }
        }
    }
}

impl Computers {
    fn state(&self) -> MutexGuard<'_, ComputersState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn owner(&self) -> Option<Arc<dyn OwnerSide>> {
        self.owner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn notify(&self) {
        // The service is gone when the vault is closed.
        self.changed.unbounded_send(()).ok();
    }

    /// Reads the file again. A missing one is an empty list. One that can't be
    /// read, as when it is saved half-edited, leaves the list as it is.
    async fn load(&self) {
        let _writing = self.writing.lock().await;
        self.load_while_writing().await;
    }

    async fn load_while_writing(&self) {
        let text = if self.fs.is_file(&self.path).await {
            self.fs.load(&self.path).await
        } else {
            Ok(String::new())
        };
        let config = text
            .and_then(|text| ComputersConfig::parse(&text))
            .with_context(|| format!("reading {COMPUTERS_FILE}"));
        {
            let mut state = self.state();
            state.unreadable = config.is_err();
            state.never_read = match &config {
                Err(_) if !state.is_loaded || state.never_read.is_some() => Some(format!(
                    "{COMPUTERS_FILE} can't be read. Correct it, or delete it to begin a new \
                     list of computers"
                )),
                _ => None,
            };
            state.is_loaded = true;
        }
        match config.log_err() {
            Some(config) => self.publish(config),
            None => self.notify(),
        }
    }

    async fn ensure_loaded(&self) {
        let _writing = self.writing.lock().await;
        if !self.state().is_loaded {
            self.load_while_writing().await;
        }
    }

    /// Puts a list in force: a computer no longer on it is cut off at once.
    fn publish(&self, config: ComputersConfig) {
        let mut state = self.state();
        let ComputersState {
            config: current,
            open,
            ..
        } = &mut *state;
        open.retain(|name, link| {
            let secret = |config: &ComputersConfig| {
                config
                    .computers
                    .iter()
                    .find(|computer| computer.name == *name)
                    .map(|computer| computer.secret_sha256.clone())
            };
            let is_listed = secret(&config).is_some() && secret(&config) == secret(current);
            if !is_listed {
                link.abort();
            }
            is_listed
        });
        *current = config;
        drop(state);
        self.notify();
    }

    /// Changes the list and writes it. The change is in force even when the
    /// writing fails.
    async fn change<T>(&self, change: impl FnOnce(&mut ComputersConfig) -> T) -> Result<T> {
        let _writing = self.writing.lock().await;
        if !self.state().is_loaded {
            self.load_while_writing().await;
        }
        let (mut config, unreadable) = {
            let state = self.state();
            // The computers in it would be lost, and with them the key that
            // they know this one by.
            if let Some(reason) = &state.never_read {
                bail!("{reason}");
            }
            (state.config.clone(), state.unreadable)
        };
        let result = change(&mut config);
        let text = toml::to_string_pretty(&config)?;
        self.publish(config);
        if let Some(folder) = self.path.parent() {
            self.fs.create_dir(folder).await?;
        }
        if unreadable {
            let kept = self.path.with_extension("toml.unreadable");
            let options = CopyOptions {
                overwrite: true,
                ..Default::default()
            };
            self.fs.copy_file(&self.path, &kept, options).await?;
            self.state().unreadable = false;
        }
        self.fs
            .atomic_write(self.path.clone(), text)
            .await
            .with_context(|| format!("writing {COMPUTERS_FILE}"))?;
        Ok(result)
    }

    /// Whether anyone may call: a computer is listed or a link is waiting.
    /// Also while a computer hears that it was forgotten.
    fn wants_listener(&self) -> bool {
        let state = self.state();
        !state.config.computers.is_empty() || state.leaving > 0 || self.is_waiting(&state)
    }

    fn is_waiting(&self, state: &ComputersState) -> bool {
        state
            .waiting
            .as_ref()
            .is_some_and(|waiting| self.executor.now() < waiting.expires_at)
    }

    /// Whether `code` is that of the waiting link, which this does not use up.
    fn code_matches(&self, code: &Secret) -> bool {
        let state = self.state();
        self.is_waiting(&state)
            && state.waiting.as_ref().is_some_and(|waiting| {
                !waiting.is_used && constant_time_eq(&waiting.code_sha256, &code.sha256())
            })
    }

    /// Lists a computer in exchange for the code, which works once. `None`
    /// when someone else was faster.
    async fn list_with_code(&self, name: &str, code: &Secret) -> Result<Option<(String, Secret)>> {
        let secret = Secret::new_device_secret();
        let listed = self
            .change(|config| {
                if !self.code_matches(code) {
                    return None;
                }
                let may_use_agent = self.state().waiting.as_mut().is_some_and(|waiting| {
                    waiting.is_used = true;
                    waiting.may_use_agent
                });
                let name = unique_name(name, &config.computers);
                config.computers.push(ComputerEntry {
                    name: name.clone(),
                    secret_sha256: secret.sha256(),
                    connected_at: timestamp(),
                    may_use_agent,
                    ..Default::default()
                });
                Some(name)
            })
            .await;
        if listed.is_err() {
            // The next start would not know the computer, so it must not
            // think it is in.
            let secret = secret.sha256();
            self.change(|config| {
                config.remove_computers(|computer| computer.secret_sha256 == secret)
            })
            .await
            .log_err();
        }
        self.state().waiting.take_if(|waiting| waiting.is_used);
        self.notify();
        Ok(listed?.map(|name| (name, secret)))
    }

    fn computer_with(&self, secret: &Secret) -> Option<String> {
        let secret = secret.sha256();
        self.state()
            .config
            .computers
            .iter()
            .fold(None, |found, computer| {
                // Every entry is compared, so the time does not tell which.
                if constant_time_eq(&computer.secret_sha256, &secret) {
                    Some(computer.name.clone())
                } else {
                    found
                }
            })
    }

    /// Counts a caller in, or turns it away.
    fn admit(self: &Arc<Self>, address: IpAddr) -> Option<Unproven> {
        if self.is_shut(address) {
            return None;
        }
        let mut state = self.state();
        if state.unproven.values().sum::<usize>() >= MAX_UNPROVEN {
            return None;
        }
        let count = state.unproven.entry(address).or_default();
        if *count >= MAX_UNPROVEN_PER_ADDRESS {
            return None;
        }
        *count += 1;
        Some(Unproven {
            computers: self.clone(),
            address,
        })
    }

    fn is_shut(&self, address: IpAddr) -> bool {
        let now = self.executor.now();
        let mut state = self.state();
        state
            .wrong
            .retain(|_, wrong| wrong.shut_until.is_none_or(|until| now < until));
        state
            .wrong
            .get(&address)
            .is_some_and(|wrong| wrong.shut_until.is_some())
    }

    /// `secret` is the unknown one, if it wasn't a code. A computer that was
    /// disconnected goes on calling with its old one. That is not guessing, and
    /// shut out it could not hear why it is refused.
    fn was_wrong(&self, address: IpAddr, secret: Option<&Secret>) {
        let shut_until = self.executor.now() + SHUT_FOR;
        let mut state = self.state();
        let wrong = state.wrong.entry(address).or_default();
        if let Some(secret) = secret.map(Secret::sha256) {
            if wrong.secrets.contains(&secret) {
                return;
            }
            wrong.secrets.push(secret);
        }
        wrong.in_a_row += 1;
        if wrong.in_a_row >= MAX_WRONG {
            wrong.shut_until = Some(shut_until);
            log::warn!("Thock: {address} was refused {MAX_WRONG} times and is shut out for now");
        }
    }

    fn was_right(&self, address: IpAddr) {
        self.state().wrong.remove(&address);
    }

    /// Every name and address this owner can be reached at, those the person
    /// added first.
    async fn addresses(&self, port: u16) -> Vec<String> {
        let own_addresses = self.own_addresses.clone();
        let found = smol::unblock(move || own_addresses(port)).boxed();
        let found = select(found, self.executor.timer(ADDRESSES_DEADLINE)).await;
        let mut state = self.state();
        if let Either::Left((found, _)) = found {
            state.own_addresses = found;
        }
        let mut addresses: Vec<String> = Vec::new();
        for address in state.config.addresses.iter().chain(&state.own_addresses) {
            if is_address(address)
                && !addresses.contains(address)
                && addresses.len() < MAX_ADDRESSES
            {
                addresses.push(address.clone());
            }
        }
        addresses
    }

    fn opened(&self, computer: &str, link: &Link) {
        let mut state = self.state();
        if state
            .config
            .computers
            .iter()
            .any(|entry| entry.name == computer)
        {
            // Two calls of one computer can get here at the same time.
            if let Some(other) = state.open.insert(computer.to_string(), link.clone()) {
                other.abort();
            }
            state.agents.sent.remove(computer);
        } else {
            link.abort();
        }
        drop(state);
        self.notify();
    }

    fn close_open(&self, computer: &str) -> Option<Link> {
        let link = self.state().open.remove(computer)?;
        link.abort();
        Some(link)
    }
}

// --- the listener ---

struct Listener {
    /// The address and port that were asked for, to notice a change of them.
    asked: (String, u16),
    port: u16,
    /// Dropping it closes the port and every connection.
    _task: Task<()>,
}

async fn listen(
    listener: Async<TcpListener>,
    bind: String,
    port: u16,
    tls: Arc<rustls::ServerConfig>,
    computers: Arc<Computers>,
) {
    let mut connections = FuturesUnordered::<Task<()>>::new();
    loop {
        let accepted = {
            let mut accept = std::pin::pin!(listener.accept().fuse());
            futures::select! {
                accepted = accept => accepted,
                _ = connections.select_next_some() => continue,
            }
        };
        let (socket, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => {
                log::warn!("Thock: couldn't take a call from another computer: {error}");
                // Out of file handles, most likely. Trying at once would spin.
                computers.executor.timer(Duration::from_secs(1)).await;
                continue;
            }
        };
        let address = peer.ip().to_canonical();
        if !is_caller_near(&bind, address) {
            continue;
        }
        let Some(unproven) = computers.admit(address) else {
            continue;
        };
        connections.push(computers.executor.spawn({
            let tls = tls.clone();
            let computers = computers.clone();
            async move {
                if let Err(error) = answer(socket, unproven, port, tls, computers).await {
                    log::debug!("Thock: a call from another computer failed: {error:#}");
                }
            }
        }));
    }
}

fn refusal(code: RefusalCode, sentence: impl Into<String>) -> Refusal {
    Refusal {
        code,
        sentence: sentence.into(),
    }
}

/// One caller: it proves itself with a secret or a code, and is served.
async fn answer(
    socket: Async<TcpStream>,
    unproven: Unproven,
    port: u16,
    tls: Arc<rustls::ServerConfig>,
    computers: Arc<Computers>,
) -> Result<()> {
    let address = unproven.address;
    let (channel, first) = before(PROOF_DEADLINE, &computers.executor, async {
        let mut channel = Channel::accept(socket, tls).await?;
        let first = channel.receive_first().await?;
        Ok((channel, first))
    })
    .await?;
    // Several callers can be let in before the first of them is found wrong.
    if computers.is_shut(address) {
        bail!("this address is shut out");
    }
    if let Some(code) = first.code.clone() {
        if computers.moved().is_some() || !computers.code_matches(&code) {
            computers.was_wrong(address, None);
            return channel.refuse(wrong_code()).await;
        }
        channel.proven();
        computers.was_right(address);
        drop(unproven);
        let_in(channel, first, code, computers).await
    } else if matches!(first.message(), Ok(Message::Calling(_))) {
        // An owner that calls a computer it handed the vault to, and hasn't
        // heard so yet. Shut out, it would never hear it.
        let sentence = format!("{} owns a vault itself.", computers.name);
        channel
            .refuse(refusal(RefusalCode::NotReady, sentence))
            .await
    } else if let Some(secret) = first.secret.clone() {
        let Some(computer) = computers.computer_with(&secret) else {
            computers.was_wrong(address, Some(&secret));
            let refusal = refusal(
                RefusalCode::UnknownComputer,
                format!(
                    "{} doesn't know this computer any more. Connect it again from there.",
                    computers.name
                ),
            );
            return channel.refuse(refusal).await;
        };
        channel.proven();
        computers.was_right(address);
        drop(unproven);
        match computers.moved() {
            Some(moved) => moving::tell_where(channel, &secret, moved, computers).await,
            None => welcome(channel, first, computer, port, computers).await,
        }
    } else {
        bail!("neither a secret nor a code")
    }
}

fn wrong_code() -> Refusal {
    refusal(
        RefusalCode::WrongCode,
        "This link was already used or is older than ten minutes. Make a new one.",
    )
}

/// The refusal of a version of the messages this Thock does not speak. It is
/// read on the calling computer.
fn check_protocol(first: &FirstFrame, caller: &str, owner: &str) -> Option<Refusal> {
    let sentence = match first.protocol {
        Some(PROTOCOL) => return None,
        Some(newer) if newer > PROTOCOL => {
            format!("{owner} has an older Thock than {caller}. Update Thock on {owner}.")
        }
        _ => format!("{caller} has an older Thock than {owner}. Update Thock on {caller}."),
    };
    Some(refusal(RefusalCode::Protocol, sentence))
}

/// Uses up the code and lists the caller as an editing computer.
async fn let_in(
    mut channel: Channel,
    first: FirstFrame,
    code: Secret,
    computers: Arc<Computers>,
) -> Result<()> {
    if let Some(refusal) = check_protocol(&first, "this computer", &computers.name) {
        return channel.refuse(refusal).await;
    }
    let Message::Pair { name, .. } = first.message()? else {
        bail!("a code in the wrong message");
    };
    let not_ready = || {
        refusal(
            RefusalCode::NotReady,
            format!("{} isn't ready yet. Try again in a moment.", computers.name),
        )
    };
    let record = match computers.owner() {
        Some(owner) => owner.record(0).await.log_err(),
        None => None,
    };
    let Some(record) = record else {
        return channel.refuse(not_ready()).await;
    };
    let (name, secret) = match computers.list_with_code(&name, &code).await {
        Ok(Some(listed)) => listed,
        Ok(None) => return channel.refuse(wrong_code()).await,
        Err(error) => {
            log::error!("Thock: couldn't list the computer that was connected: {error:#}");
            return channel.refuse(not_ready()).await;
        }
    };
    let paired = Message::Paired {
        secret,
        vault_id: record.vault_id,
        name,
    };
    channel.send(&paired).await?;
    channel.finish().await
}

/// Answers `hello` and serves the computer until the connection ends.
async fn welcome(
    channel: Channel,
    first: FirstFrame,
    computer: String,
    port: u16,
    computers: Arc<Computers>,
) -> Result<()> {
    if let Some(refusal) = check_protocol(&first, &computer, &computers.name) {
        return channel.refuse(refusal).await;
    }
    let Message::Hello(hello) = first.message()? else {
        bail!("a secret in the wrong message");
    };
    serve(channel, hello, computer, port, computers).await
}

/// Serves a computer whose `hello` arrived, whichever of the two called.
async fn serve(
    channel: Channel,
    hello: Hello,
    computer: String,
    port: u16,
    computers: Arc<Computers>,
) -> Result<()> {
    let owner = computers.owner();
    let record = match &owner {
        Some(owner) => owner.record(hello.have_through).await.log_err(),
        None => None,
    };
    let (Some(owner), Some(record)) = (owner, record) else {
        let sentence = format!("{} isn't ready yet.", computers.name);
        return channel
            .refuse(refusal(RefusalCode::NotReady, sentence))
            .await;
    };
    if record.vault_id != hello.vault_id {
        let sentence = format!(
            "The vault on {} isn't the one this computer has a copy of.",
            computers.name
        );
        return channel
            .refuse(refusal(RefusalCode::OtherVault, sentence))
            .await;
    }
    let continues = hello.have_through <= record.head
        && continues(hello.have_through, &hello.check, |_| record.check);
    let welcome = Welcome {
        epoch: record.epoch,
        name: computers.name.clone(),
        addresses: computers.addresses(port).await,
        head: record.head,
        continues,
    };

    // A computer calls again when it has lost its connection, which this side
    // may not have noticed yet. What the old one brought is saved first, so
    // that a transfer goes on from there.
    if let Some(old) = computers.close_open(&computer) {
        old.ended().await;
    }
    computers
        .executor
        .spawn({
            let computers = computers.clone();
            let computer = computer.clone();
            async move {
                computers
                    .change(|config| {
                        let entry = config
                            .computers
                            .iter_mut()
                            .find(|entry| entry.name == computer);
                        if let Some(entry) = entry {
                            entry.last_called = timestamp();
                        }
                    })
                    .await
                    .log_err();
            }
        })
        .detach();

    let standing = Standing {
        vault_id: hello.vault_id,
        epoch: hello.epoch,
        position: Position {
            number: hello.have_through,
            check: hello.check,
        },
    };
    serve_link(
        channel,
        welcome,
        computers.store.clone(),
        computers.executor.clone(),
        |link| {
            computers.opened(&computer, &link);
            Arc::new(Listed {
                link: link.clone(),
                handler: owner.connected(computer.clone(), standing, continues, link),
                computers: computers.clone(),
                secret_sha256: hello.secret.sha256(),
            })
        },
    )
    .await;
    computers.notify();
    Ok(())
}

/// What a computer sends goes to the owner's record, except that it wants to
/// be forgotten. Only the secret that opened the connection says who that is.
struct Listed {
    link: Link,
    handler: Arc<dyn LinkHandler>,
    computers: Arc<Computers>,
    secret_sha256: String,
}

impl LinkHandler for Listed {
    fn open_content(&self, path: String, hash: String) -> BoxFuture<'static, Option<PathBuf>> {
        self.handler.open_content(path, hash)
    }

    fn put(&self, change: PutChange, size: u64) -> BoxFuture<'static, PutAnswer> {
        self.handler.put(change, size)
    }

    fn put_content(&self, change: PutChange, file: PathBuf) -> BoxFuture<'static, ChangeResult> {
        self.handler.put_content(change, file)
    }

    fn delete(&self, change: DeleteChange) -> BoxFuture<'static, ChangeResult> {
        self.handler.delete(change)
    }

    fn event(&self, event: LinkEvent) {
        match event {
            LinkEvent::HaveAgentCredential { id } => {
                self.computers.agent_arrived(id, self.secret_sha256.clone())
            }
            LinkEvent::Handover(message) => {
                self.computers.heard_of_moving(&self.secret_sha256, message)
            }
            event => self.handler.event(event),
        }
    }

    fn forget_me(&self) -> BoxFuture<'static, ()> {
        let link = self.link.clone();
        let leaving = Leaving::new(self.computers.clone(), &self.secret_sha256, &link);
        let secret_sha256 = self.secret_sha256.clone();
        async move {
            let forgotten = leaving
                .0
                .change(|config| {
                    config.remove_computers(|computer| computer.secret_sha256 == secret_sha256)
                })
                .await
                .log_err();
            // What wasn't written would be listed again after a restart.
            if forgotten.is_none() {
                link.abort();
                return;
            }
            link.send_last(Message::Forgotten);
            // One that goes on asking for things would never let it end.
            let deadline = leaving.0.executor.timer(FAREWELL_DEADLINE);
            if let Either::Right(_) = select(link.ended(), deadline).await {
                link.abort();
            }
        }
        .boxed()
    }
}

/// Keeps the connection of a computer that is being forgotten, and with it the
/// listener, until the computer has heard that it was.
struct Leaving(Arc<Computers>);

impl Leaving {
    fn new(computers: Arc<Computers>, secret_sha256: &str, link: &Link) -> Self {
        {
            let mut state = computers.state();
            state.leaving += 1;
            // Otherwise it is cut off with the entry.
            let ComputersState { config, open, .. } = &mut *state;
            let mut entries = config.computers.iter();
            if let Some(entry) = entries.find(|entry| entry.secret_sha256 == secret_sha256)
                && let Some(other) = open.remove(&entry.name)
                && !other.is_same(link)
            {
                // It has called again since, and nothing else would end that
                // connection once it isn't listed.
                other.abort();
            }
        }
        Self(computers)
    }
}

impl Drop for Leaving {
    fn drop(&mut self) {
        {
            let mut state = self.0.state();
            state.leaving = state.leaving.saturating_sub(1);
        }
        self.0.notify();
    }
}

// --- the service ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenerState {
    /// No other computer edits this vault.
    Closed,
    Open {
        port: u16,
    },
    /// Computers are listed, and none can reach this one.
    Failed(String),
}

/// An editing computer as the app shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerView {
    pub name: String,
    pub connected_at: String,
    pub last_called: String,
    pub is_open: bool,
    pub agent: AgentAccess,
}

pub struct ComputerService {
    project: Entity<Project>,
    root: Option<PathBuf>,
    computers: Option<Arc<Computers>>,
    identity: Option<Arc<Identity>>,
    listener: Option<Listener>,
    state: ListenerState,
    /// Set on an editing computer, where the addresses are its owner's.
    follow: Option<Weak<Follow>>,
    link_expiry: Option<Task<()>>,
    changes: Option<Task<()>>,
    cleaning: Option<Task<()>>,
    identity_task: Option<Task<()>>,
    bind_retry: Option<Task<()>>,
    /// The connections to computers that this one calls.
    callers: HashMap<String, Task<()>>,
    /// How many computers are being called for the first time.
    introductions: usize,
    /// Runs only where the owner's jobs run.
    agent_worker: Option<AgentWorker>,
    name: String,
    own_addresses: OwnAddresses,
    _subscriptions: Vec<gpui::Subscription>,
}

impl EventEmitter<ManualSyncFinished> for ComputerService {}

impl ComputerService {
    fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let mut this = Self::bare(project, desk_name(), Arc::new(desk_addresses), cx);
        this.detect_vault(cx);
        this
    }

    fn bare(
        project: Entity<Project>,
        name: String,
        own_addresses: OwnAddresses,
        cx: &mut Context<Self>,
    ) -> Self {
        vault_role::observe(&project, cx, |this, cx| {
            if this.root.is_none() && this.is_copy(cx) {
                this.detect_vault(cx);
            }
            this.refresh(cx);
        });
        let subscriptions = vec![
            cx.subscribe(&project, Self::handle_project_event),
            cx.observe_global::<SettingsStore>(|this, cx| this.refresh(cx)),
            cx.observe_global::<CurrentEntitlement>(Self::plus_changed),
        ];
        Self {
            project,
            root: None,
            computers: None,
            identity: None,
            listener: None,
            state: ListenerState::Closed,
            follow: None,
            link_expiry: None,
            changes: None,
            cleaning: None,
            identity_task: None,
            bind_retry: None,
            callers: HashMap::new(),
            introductions: 0,
            agent_worker: None,
            name,
            own_addresses,
            _subscriptions: subscriptions,
        }
    }

    /// A service over a known vault, for tests that run on a fake file system
    /// where `Vault::detect` cannot look.
    #[cfg(test)]
    pub(crate) fn attach_for_test(
        root: &std::path::Path,
        project: &Entity<Project>,
        cx: &mut App,
    ) -> Entity<Self> {
        Self::attach_for_test_as("home-server", root, project, cx)
    }

    /// [`Self::attach_for_test`] on a computer with another name.
    #[cfg(test)]
    pub(crate) fn attach_for_test_as(
        name: &str,
        root: &std::path::Path,
        project: &Entity<Project>,
        cx: &mut App,
    ) -> Entity<Self> {
        let service = cx.new(|cx| {
            let own_addresses = Arc::new(|_| vec!["127.0.0.1".to_string()]);
            let mut this = Self::bare(project.clone(), name.to_string(), own_addresses, cx);
            this.open_vault(Some(root.to_path_buf()), cx);
            this
        });
        cx.default_global::<GlobalComputerServices>()
            .0
            .insert(project.entity_id(), service.clone());
        service
    }

    fn handle_project_event(
        &mut self,
        _: Entity<Project>,
        event: &project::Event,
        cx: &mut Context<Self>,
    ) {
        match event {
            project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_) => {
                self.detect_vault(cx)
            }
            project::Event::WorktreeUpdatedEntries(_, changes) => {
                let vault_config = format!("{VAULT_MARKER_DIR}/{VAULT_CONFIG_FILE}");
                if changes
                    .iter()
                    .any(|(path, _, _)| path.as_unix_str() == vault_config)
                {
                    self.detect_vault(cx);
                }
                if changes
                    .iter()
                    .any(|(path, _, _)| path.as_unix_str() == COMPUTERS_FILE)
                    && let Some(computers) = self.computers.clone()
                {
                    cx.background_spawn(async move { computers.load().await })
                        .detach();
                }
            }
            _ => {}
        }
    }

    fn detect_vault(&mut self, cx: &mut Context<Self>) {
        let root = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            // The settings of a copy may still be on their way here.
            .filter(|root| {
                matches!(Vault::detect(root), VaultStatus::Valid(_)) || self.is_copy(cx)
            });
        self.open_vault(root, cx);
    }

    fn is_copy(&self, cx: &App) -> bool {
        vault_role::is_copy(&self.project, cx)
    }

    fn open_vault(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.root == root {
            return;
        }
        self.root = root.clone();
        self.listener = None;
        self.identity = None;
        self.identity_task = None;
        self.link_expiry = None;
        self.changes = None;
        self.cleaning = None;
        self.callers.clear();
        self.introductions = 0;
        self.agent_worker = None;
        self.computers = None;
        self.state = ListenerState::Closed;
        cx.notify();
        let Some(root) = root else {
            return;
        };
        let (changed, mut changes) = mpsc::unbounded();
        let fs = self.project.read(cx).fs().clone();
        let computers = Arc::new(Computers {
            store: PartialStore::new(fs.clone(), &root, &self.name),
            fs,
            path: root.join(COMPUTERS_FILE),
            executor: cx.background_executor().clone(),
            name: self.name.clone(),
            own_addresses: self.own_addresses.clone(),
            owner: Mutex::default(),
            moved: Mutex::default(),
            movers: Mutex::default(),
            state: Mutex::default(),
            writing: Default::default(),
            changed,
        });
        self.computers = Some(computers.clone());
        self.cleaning = Some(cx.background_spawn({
            let computers = computers.clone();
            async move {
                loop {
                    let store = &computers.store;
                    store.delete_old(SystemTime::now()).await.log_err();
                    computers.executor.timer(CLEAN_EVERY).await;
                }
            }
        }));
        self.changes = Some(cx.spawn(async move |this, cx| {
            cx.background_spawn(async move { computers.load().await })
                .await;
            while changes.next().await.is_some() {
                if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                    return;
                }
            }
        }));
    }

    /// Opens or closes the listener to match the switch, the list and the
    /// waiting link.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(computers) = self.computers.clone() else {
            return;
        };
        if !self.computers().is_empty() {
            vault_role::is_shared_now(&self.project, cx);
        }
        if !is_switched_on(cx) || !vault_role::runs_here(&self.project, cx) {
            computers.state().waiting = None;
        }
        self.work_on_agents(&computers, cx);
        self.call_computers(&computers, cx);
        let never_read = computers.state().never_read.clone();
        if let Some(reason) = never_read
            && is_switched_on(cx)
            && vault_role::has_the_record(&self.project, cx)
        {
            self.listener = None;
            self.state = ListenerState::Failed(reason);
            self.bind_retry = Some(cx.background_spawn(async move {
                computers.executor.timer(READ_RETRY).await;
                computers.load().await;
            }));
            return;
        }
        if !self.is_owner(cx) && !self.tells_others(cx) {
            self.listener = None;
            self.bind_retry = None;
            self.state = ListenerState::Closed;
            return;
        }
        let asked = {
            let state = computers.state();
            (state.config.bind.clone(), state.config.port)
        };
        if self
            .listener
            .as_ref()
            .is_some_and(|listener| listener.asked == asked)
        {
            return;
        }
        self.listener = None;
        let Some(identity) = self.identity.clone() else {
            self.load_identity(computers, cx);
            return;
        };
        match open_listener(&asked, &identity, computers) {
            Ok(listener) => {
                log::info!(
                    "Thock: this vault's other computers can call on port {}",
                    listener.port
                );
                self.state = ListenerState::Open {
                    port: listener.port,
                };
                self.listener = Some(listener);
                self.bind_retry = None;
            }
            Err(error) => {
                let error = format!("{error:#}");
                log::warn!("Thock: other computers can't reach this vault: {error}");
                self.state = ListenerState::Failed(error);
                self.bind_retry = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(BIND_RETRY).await;
                    this.update(cx, |this, cx| this.refresh(cx)).ok();
                }));
            }
        }
    }

    /// What this computer calls itself.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The vault's folder.
    pub fn root(&self) -> Option<&std::path::Path> {
        self.root.as_deref()
    }

    /// Whether other computers edit this vault, or one is about to.
    pub fn is_owner(&self, cx: &App) -> bool {
        is_switched_on(cx)
            && vault_role::has_the_record(&self.project, cx)
            && self
                .computers
                .as_ref()
                .is_some_and(|computers| computers.wants_listener())
    }

    fn load_identity(&mut self, computers: Arc<Computers>, cx: &mut Context<Self>) {
        if self.identity_task.is_some() {
            return;
        }
        self.identity_task = Some(cx.spawn(async move |this, cx| {
            let identity = read_identity(&computers, cx).await;
            this.update(cx, |this, cx| {
                this.identity_task = None;
                match identity {
                    Ok(Some(identity)) => {
                        this.identity = Some(Arc::new(identity));
                        this.refresh(cx);
                    }
                    Ok(None) => {
                        this.state =
                            ListenerState::Failed(identity_is_missing(headless::is_headless(cx)))
                    }
                    Err(error) => {
                        log::warn!("Thock: couldn't read the listener's key: {error:#}");
                        this.state = ListenerState::Failed(format!("{error:#}"));
                        this.bind_retry = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(READ_RETRY).await;
                            this.update(cx, |this, cx| this.refresh(cx)).ok();
                        }));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// The key other computers know this one by, made if there is none yet.
    async fn ensure_identity(
        this: &gpui::WeakEntity<Self>,
        computers: &Arc<Computers>,
        cx: &mut AsyncApp,
    ) -> Result<Arc<Identity>> {
        if let Some(known) = this.read_with(cx, |this, _| this.identity.clone())? {
            return Ok(known);
        }
        cx.background_spawn({
            let computers = computers.clone();
            async move { computers.ensure_loaded().await }
        })
        .await;
        if let Some(reason) = computers.state().never_read.clone() {
            bail!("{reason}");
        }
        let identity = match read_identity(computers, cx).await? {
            Some(identity) => identity,
            None => {
                let is_known = {
                    let state = computers.state();
                    state.config.identity.is_some() && !state.config.computers.is_empty()
                };
                // They would never find this computer again under another key.
                if is_known {
                    bail!(identity_is_missing(
                        cx.update(|cx| headless::is_headless(cx))
                    ));
                }
                make_identity(computers, cx).await?
            }
        };
        let identity = Arc::new(identity);
        this.update(cx, |this, _| this.identity = Some(identity.clone()))?;
        Ok(identity)
    }

    /// `thock::ConnectComputer`: makes a link good for ten minutes and opens
    /// the listener for it. An earlier link stops working.
    pub fn begin_link(&mut self, cx: &mut Context<Self>) -> Task<Result<ComputerInvite>> {
        let Some(computers) = self.computers.clone() else {
            return Task::ready(Err(anyhow::anyhow!("this workspace isn't a vault")));
        };
        cx.spawn(async move |this, cx| {
            ensure!(
                cx.update(|cx| is_switched_on(cx)),
                "other computers are switched off in the settings"
            );
            let not_here =
                this.read_with(cx, |this, cx| vault_role::not_here(&this.project, cx))?;
            match not_here {
                None => {}
                Some(NotHere::RunsOn(owner)) => {
                    bail!("this vault is a copy; make the link on {owner}")
                }
                Some(NotHere::AnotherThock) => {
                    bail!("another Thock on this computer acts for this vault; make the link there")
                }
                Some(NotHere::NotKnownYet) => bail!("this vault is still opening"),
                Some(NotHere::HandingOver) => bail!("this vault is moving to another computer"),
            }
            let identity = Self::ensure_identity(&this, &computers, cx).await?;
            let code = Secret::new_code();
            this.update(cx, |this, cx| {
                computers.state().waiting = Some(WaitingLink {
                    code_sha256: code.sha256(),
                    expires_at: cx.background_executor().now() + LINK_LIFETIME,
                    is_used: false,
                    may_use_agent: false,
                });
                this.link_expiry = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(LINK_LIFETIME).await;
                    this.update(cx, |this, cx| this.refresh(cx)).ok();
                }));
                this.refresh(cx);
            })?;

            // A listener that was only just closed can still hold the port.
            let mut attempts = 5;
            let port = loop {
                match this.read_with(cx, |this, _| this.state.clone())? {
                    ListenerState::Open { port } => break port,
                    ListenerState::Failed(error) if attempts == 0 => {
                        this.update(cx, |this, cx| {
                            computers.state().waiting = None;
                            this.refresh(cx);
                        })?;
                        bail!("{error}");
                    }
                    ListenerState::Closed if attempts == 0 => bail!("the link was given up"),
                    _ => {
                        attempts -= 1;
                        cx.background_executor()
                            .timer(Duration::from_millis(200))
                            .await;
                        this.update(cx, |this, cx| this.refresh(cx))?;
                    }
                }
            };
            let addresses = {
                let computers = computers.clone();
                cx.background_spawn(async move { computers.addresses(port).await })
                    .await
            };
            ensure!(
                !addresses.is_empty(),
                "this computer has no address on a network"
            );
            Ok(ComputerInvite {
                name: computers.name.clone(),
                port,
                addresses,
                fingerprint: identity.fingerprint().to_string(),
                code,
            })
        })
    }

    /// Whether a link is waiting to be used.
    pub fn has_waiting_link(&self) -> bool {
        self.computers
            .as_ref()
            .is_some_and(|computers| computers.is_waiting(&computers.state()))
    }

    pub fn listener_state(&self) -> &ListenerState {
        &self.state
    }

    pub fn computers(&self) -> Vec<ComputerView> {
        let Some(computers) = &self.computers else {
            return Vec::new();
        };
        let state = computers.state();
        state
            .config
            .computers
            .iter()
            .map(|computer| ComputerView {
                name: computer.name.clone(),
                connected_at: computer.connected_at.clone(),
                last_called: computer.last_called.clone(),
                is_open: state.open.get(&computer.name).is_some_and(Link::is_open),
                agent: AgentAccess::of(computer),
            })
            .collect()
    }

    /// Puts the owner's record behind the listener. Until then every caller is
    /// told that this computer isn't ready.
    pub fn set_owner_side(&mut self, owner: Option<Arc<dyn OwnerSide>>) {
        if let Some(computers) = &self.computers {
            *computers
                .owner
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = owner;
        }
    }

    /// Makes this an editing computer, for `thock::AddOwnerAddress`.
    pub fn set_follow(&mut self, follow: Option<Weak<Follow>>) {
        self.follow = follow;
    }

    /// Forgets an editing computer: its connection ends and its secret stops
    /// working, even when the list can't be written. One that uses the Thock
    /// Agent is told first that it no longer may.
    pub fn forget_computer(&mut self, name: String, cx: &mut Context<Self>) -> Task<Result<()>> {
        let Some(computers) = self.computers.clone() else {
            return Task::ready(Ok(()));
        };
        cx.background_spawn(async move {
            // Being cut off, it could not be told. If this doesn't arrive, the
            // server tells it.
            if computers.stop_agent(&name).await.log_err() == Some(Stopped::Told) {
                computers.executor.timer(LAST_WORD).await;
            }
            computers
                .change(|config| config.remove_computers(|computer| computer.name == name))
                .await
        })
    }

    /// `thock::AddOwnerAddress`. On the owner, computers that are connected
    /// hear of the address the next time they connect.
    pub fn add_owner_address(&mut self, address: &str, cx: &mut Context<Self>) -> Task<Result<()>> {
        let address = address.trim().to_string();
        if !is_address(&address) {
            return Task::ready(Err(anyhow::anyhow!(
                "Type a computer's name or address, like home-server.example or 192.0.2.10, \
                 without a port."
            )));
        }
        if vault_role::is_viewer(&self.project, cx) {
            return Task::ready(Err(anyhow::anyhow!(
                "Another Thock on this computer acts for this vault. Add the address there."
            )));
        }
        if !vault_role::has_the_record(&self.project, cx) {
            return Task::ready(match self.follow.as_ref().and_then(Weak::upgrade) {
                Some(follow) => {
                    follow.add_address(address);
                    Ok(())
                }
                None => Err(anyhow::anyhow!(
                    "This copy isn't connected to its owner. Connect it again with a new link."
                )),
            });
        }
        let Some(computers) = self.computers.clone() else {
            return Task::ready(Err(anyhow::anyhow!("this workspace isn't a vault")));
        };
        cx.background_spawn(async move {
            computers
                .change(|config| {
                    if !config.addresses.contains(&address) {
                        config.addresses.insert(0, address);
                        config.addresses.truncate(MAX_ADDRESSES);
                    }
                })
                .await
        })
    }
}

fn open_listener(
    asked: &(String, u16),
    identity: &Identity,
    computers: Arc<Computers>,
) -> Result<Listener> {
    let (bind, port) = asked;
    let address: IpAddr = bind
        .parse()
        .with_context(|| format!("{bind} is not an address to listen on"))?;
    let listener = TcpListener::bind((address, *port)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AddrInUse {
            anyhow::anyhow!("port {port} is in use")
        } else {
            error.into()
        }
    })?;
    let bound = listener.local_addr()?.port();
    let listener = Async::new(listener)?;
    let tls = identity.server_config()?;
    let executor = computers.executor.clone();
    Ok(Listener {
        asked: asked.clone(),
        port: bound,
        _task: executor.spawn(listen(listener, bind.clone(), bound, tls, computers)),
    })
}

/// What `computers.toml`, with the text `config`, names: the key of the
/// listener, and the agent credentials that wait for their computers.
pub(crate) fn kept_secrets(config: &str) -> Result<Vec<KeptSecret>> {
    let config =
        ComputersConfig::parse(config).with_context(|| format!("reading {COMPUTERS_FILE}"))?;
    let key = config.identity.map(|entry| {
        KeptSecret::new(
            "this computer's key for your other computers",
            identity_url(&entry),
        )
    });
    let computers_called: Vec<moving::Called> = config
        .computers
        .iter()
        .filter_map(|computer| computer.call.clone())
        .collect();
    let computers = config.computers.into_iter();
    let waiting = computers
        .filter(|computer| !computer.has_agent_credential)
        .filter_map(|computer| computer.agent_credential_id)
        .map(|id| agent_credential::kept_waiting(&id));
    let called = computers_called
        .into_iter()
        .map(|called| called.kept_secret());
    Ok(key.into_iter().chain(waiting).chain(called).collect())
}

fn identity_is_missing(is_headless: bool) -> String {
    let elsewhere = if is_headless {
        "If Thock ran with a window before, copy it with: thock service copy-keys <vault folder>"
    } else {
        "If the keychain asked for its password, allow it and open the vault again. If Thock ran \
         without a screen before, the key is with that service"
    };
    format!(
        "this computer's key for your other computers isn't here. {elsewhere}. If it is lost, \
         disconnect the other computers first, then connect them again"
    )
}

fn identity_url(entry: &str) -> String {
    format!("{KEYCHAIN_PREFIX}{entry}")
}

/// The listener's key is kept with the app's other secrets, through the
/// provider set for the whole app: the keychain, or whatever replaces it. The
/// entry is named in `computers.toml`.
async fn read_identity(computers: &Computers, cx: &AsyncApp) -> Result<Option<Identity>> {
    let Some(entry) = computers.state().config.identity.clone() else {
        return Ok(None);
    };
    read_kept_identity(&entry, cx).await
}

async fn read_kept_identity(entry: &str, cx: &AsyncApp) -> Result<Option<Identity>> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let stored = provider.read_credentials(&identity_url(entry), cx).await?;
    stored
        .map(|(_, secret)| Identity::from_secret(std::str::from_utf8(&secret)?))
        .transpose()
}

pub(crate) async fn delete_identity(entry: &str, cx: &AsyncApp) -> Result<()> {
    vault_secrets::delete(&identity_url(entry), cx)
        .await
        .context("deleting this computer's key")
}

async fn make_identity(computers: &Arc<Computers>, cx: &AsyncApp) -> Result<Identity> {
    let identity = Identity::generate()?;
    let entry = keep_identity(&identity, cx).await?;
    let computers = computers.clone();
    cx.background_spawn(async move {
        computers
            .change(|config| config.identity = Some(entry))
            .await
    })
    .await?;
    Ok(identity)
}

/// Returns the name of the keychain entry it is kept in.
async fn keep_identity(identity: &Identity, cx: &AsyncApp) -> Result<String> {
    let entry = hex::encode(rand::random::<[u8; 16]>());
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    provider
        .write_credentials(
            &identity_url(&entry),
            identity.fingerprint(),
            identity.to_secret().as_bytes(),
            cx,
        )
        .await
        .context("keeping this computer's key")?;
    Ok(entry)
}

#[cfg(test)]
pub(crate) mod tests;
