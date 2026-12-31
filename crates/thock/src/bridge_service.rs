//! The Agents Routine's server inside the app (spec `v55-agents-bridge.md`
//! §11): while a vault with the Routine is open, the desk serves the vault's
//! memory over a small local HTTP endpoint that the `thock-bridge` client on
//! the person's other machines speaks to. The contract — routes, tools,
//! filters, lines — is `thock_bridge`; this module binds the port, checks
//! tokens, and implements the tools over the project `Fs`.

use anyhow::{Context as _, Result, anyhow};
use chrono::{DateTime, Local, NaiveDate, Utc};
use fs::Fs;
use futures::channel::{mpsc, oneshot};
use futures::future::{Shared as SharedFuture, select};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global, Task};
use project::Project;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::io::BufReader;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thock_bridge::{
    BridgeConfig, CallMeta, ClientIdentity, HostError, JsonRpcRequest, PairRequest, PairResponse,
    PairedClient, PendingCode, ReadTarget, RecentNote, Route, SearchHit, SearchIndex, SearchQuery,
    TagQuery, TaggedHit, ToolHost, WriteOutcome,
};
use thock_sync_core::{Outcome, Write, apply};
use util::ResultExt as _;
use workspace::Workspace;

use crate::calendar_service::{ManualSyncFinished, show_sync_toast};
use crate::history;
use crate::notes::{NoteKind, expand_template};
use crate::owner_sync::{self, FileEdit, SmallEdit};
pub use crate::routines::AGENTS_ROUTINE_ID;
use crate::sync_write::save_after_pause;
use crate::vault::{VAULT_CONFIG_FILE, VAULT_MARKER_DIR, Vault, VaultStatus};
use crate::vault_role::{self, NotHere};

/// Port and bind address, created on activation (§6.1).
pub const BRIDGE_CONFIG_PATH: &str = ".thock/routines/agents/bridge.toml";
pub const CLIENTS_PATH: &str = ".thock/state/bridge/clients.toml";
pub const PENDING_PATH: &str = ".thock/state/bridge/pending.toml";
pub const SEEN_PATH: &str = ".thock/state/bridge/seen.jsonl";
const PROFILE_PATH: &str = "profile.md";
/// What one authenticated request may carry; a mirrored file is capped
/// lower (§9.6) and an unpaired peer's `/v1/pair` lower still.
const BODY_LIMIT: usize = 2 * 1024 * 1024;
const PAIR_BODY_LIMIT: usize = 1024;
/// A connection's whole budget, and the head's share of it: an absolute
/// deadline, so a peer trickling a byte at a time holds a worker for this
/// long and no longer (R1).
const HEAD_DEADLINE: Duration = Duration::from_secs(10);
const CONNECTION_DEADLINE: Duration = Duration::from_secs(30);
/// An unpaired peer's `/v1/pair` body is a few hundred bytes; it gets this
/// long after its head, not the paired budget.
const PAIR_BODY_DEADLINE: Duration = Duration::from_secs(5);
/// Connections answered at once; the rest get a 503 rather than a queue.
const MAX_WORKERS: usize = 16;
/// Connections one address may hold before its head has arrived, so a
/// trickling peer cannot take the workers a paired client needs.
const MAX_PREAUTH_PER_IP: usize = 2;
/// How long a resume waits for the previous listener's thread to end
/// before saying so (R5).
const STOP_DEADLINE: Duration = Duration::from_secs(5);
/// The client id the bridge's sync-core writes carry.
const WRITE_CLIENT_ID: &str = "thock-bridge";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

gpui::actions!(
    thock,
    [
        /// Shows a pairing code so an agent on another computer can read what
        /// this vault knows and leave notes in it.
        ConnectOtherAgent,
        /// Disconnects one of the computers paired with this vault. It can
        /// pair again any time.
        DisconnectAgent,
        /// Pauses or resumes sharing this vault's memory with your other
        /// agents, without removing the Agents Routine.
        ToggleBridge,
    ]
);

/// Opens a connected computer's details — when it paired, when it last
/// called, which agent — with Disconnect behind a confirmation. The
/// Routines panel's machine rows and the Disconnect agent picker open it.
#[derive(Clone, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
#[action(namespace = thock)]
#[serde(deny_unknown_fields)]
pub struct ShowAgentDetails {
    pub name: String,
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        let project = workspace.project().clone();
        if !project.read(cx).is_local() {
            return;
        }
        let service = cx.new(|cx| BridgeService::new(project.clone(), cx));
        cx.subscribe(&service, |workspace, _, event: &ManualSyncFinished, cx| {
            show_sync_toast(workspace, event, cx);
        })
        .detach();
        let project_id = project.entity_id();
        cx.default_global::<GlobalBridgeServices>()
            .0
            .insert(project_id, service);
        cx.on_release(move |_, cx| {
            cx.default_global::<GlobalBridgeServices>()
                .0
                .remove(&project_id);
        })
        .detach();
        register_workspace_actions(workspace);
    })
    .detach();
}

/// The palette actions, looked up against the workspace's service when they
/// run; split from `init` so a test can register them over a test service.
pub(crate) fn register_workspace_actions(workspace: &mut Workspace) {
    {
        workspace.register_action(|workspace, _: &ConnectOtherAgent, window, cx| {
            if vault_role::says_not_here(workspace, cx) {
                return;
            }
            let Some(service) = service_for_project(workspace.project(), cx) else {
                return;
            };
            if !service.read(cx).is_enabled() {
                workspace.show_error(
                    "Add the Agents Routine first; it is what lets other agents reach this vault."
                        .to_string(),
                    cx,
                );
                return;
            }
            let service = service.downgrade();
            workspace.toggle_modal(window, cx, |window, cx| {
                crate::connect_agent::ConnectAgentModal::new(service, window, cx)
            });
        });
        workspace.register_action(|workspace, _: &DisconnectAgent, window, cx| {
            if vault_role::says_not_here(workspace, cx) {
                return;
            }
            let Some(service) = service_for_project(workspace.project(), cx) else {
                return;
            };
            let clients = service.read(cx).clients();
            if clients.is_empty() {
                workspace.show_error("No agent is connected to this vault.".to_string(), cx);
                return;
            }
            let service = service.downgrade();
            workspace.toggle_modal(window, cx, |window, cx| {
                crate::connect_agent::DisconnectAgentPicker::new(service, clients, window, cx)
            });
        });
        workspace.register_action(|workspace, _: &ToggleBridge, _window, cx| {
            if vault_role::says_not_here(workspace, cx) {
                return;
            }
            if let Some(service) = service_for_project(workspace.project(), cx) {
                service.update(cx, |service, cx| service.toggle(cx));
            }
        });
        workspace.register_action(|workspace, action: &ShowAgentDetails, window, cx| {
            if vault_role::says_not_here(workspace, cx) {
                return;
            }
            let Some(service) = service_for_project(workspace.project(), cx) else {
                return;
            };
            let Some(client) = service
                .read(cx)
                .clients()
                .into_iter()
                .find(|client| client.name == action.name)
            else {
                workspace.show_error(
                    format!("{} isn't connected to this vault.", action.name),
                    cx,
                );
                return;
            };
            let service = service.downgrade();
            workspace.toggle_modal(window, cx, |window, cx| {
                crate::agent_details::AgentDetailsModal::new(service, client, window, cx)
            });
        });
    }
}

#[derive(Default)]
struct GlobalBridgeServices(HashMap<EntityId, Entity<BridgeService>>);

impl Global for GlobalBridgeServices {}

/// The bridge service for `project`, if one is running.
pub fn service_for_project(project: &Entity<Project>, cx: &App) -> Option<Entity<BridgeService>> {
    cx.try_global::<GlobalBridgeServices>()?
        .0
        .get(&project.entity_id())
        .cloned()
}

/// What the Routines panel's status row shows (§11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeState {
    /// The Routine is not installed, or the workspace is not a vault.
    Off,
    /// `thock::ToggleBridge` stopped it; the Routine stays.
    Paused,
    Starting,
    Serving {
        address: String,
        port: u16,
    },
    Failed {
        port: u16,
        error: String,
    },
    /// This vault is a copy, and `owner` is the computer that serves it
    /// (V65 §9.1).
    RunsElsewhere {
        owner: String,
    },
}

impl BridgeState {
    /// The row's words.
    pub fn label(&self, client_count: usize) -> String {
        match self {
            Self::Off => "Off".to_string(),
            Self::Paused => "Paused".to_string(),
            Self::Starting => "Starting…".to_string(),
            Self::Serving { address, port } => {
                let agents = match client_count {
                    0 => "no agents yet".to_string(),
                    1 => "1 agent".to_string(),
                    n => format!("{n} agents"),
                };
                format!("Serving on {address}:{port} · {agents}")
            }
            Self::Failed { port, error } => format!("Not serving: {error} (port {port})"),
            Self::RunsElsewhere { owner } => vault_role::runs_on(owner),
        }
    }
}

/// A paired machine as the panel lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientView {
    pub name: String,
    pub last_seen: String,
    pub paired_at: String,
    /// The harness behind its last call, empty before the first.
    pub last_harness: String,
    /// The desk address it paired against, as it typed it.
    pub paired_via: String,
}

impl ClientView {
    /// `robin · last seen 3 min ago`, or just the name before the first call.
    pub fn label(&self, now: chrono::DateTime<Utc>) -> String {
        match self.last_seen_ago(now) {
            Some(ago) => format!("{} · last seen {ago}", self.name),
            None => self.name.clone(),
        }
    }

    /// `just now`, `3 min ago`, `2 h ago`, `5 days ago`; `None` before the
    /// first call.
    pub fn last_seen_ago(&self, now: chrono::DateTime<Utc>) -> Option<String> {
        let seen = chrono::DateTime::parse_from_rfc3339(&self.last_seen).ok()?;
        let minutes = (now - seen.with_timezone(&Utc)).num_minutes();
        Some(if minutes < 1 {
            "just now".to_string()
        } else if minutes < 60 {
            format!("{minutes} min ago")
        } else if minutes < 60 * 24 {
            format!("{} h ago", minutes / 60)
        } else {
            format!("{} days ago", minutes / (60 * 24))
        })
    }

    /// The day it paired, `2026-11-04`, or the raw value when unreadable.
    pub fn paired_on(&self) -> String {
        chrono::DateTime::parse_from_rfc3339(&self.paired_at)
            .map(|at| {
                at.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .unwrap_or_else(|_| self.paired_at.clone())
    }
}

/// What *Connect an agent* shows (§7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingInvite {
    pub code: String,
    /// The code for an agent on this computer, which the health wall is not
    /// for (V65 §9.7). `None` when the server isn't reachable from here.
    pub local_code: Option<String>,
    /// The desk's addresses as the modal can see them: `.local` name first.
    pub addresses: Vec<String>,
    pub port: u16,
    pub expires_at: String,
}

impl PairingInvite {
    pub fn command(&self, address: &str) -> String {
        format!("thock-bridge pair {address}:{} {}", self.port, self.code)
    }

    /// What pairs an agent on this computer.
    pub fn local_command(&self) -> Option<String> {
        let code = self.local_code.as_ref()?;
        Some(format!("thock-bridge pair 127.0.0.1:{} {code}", self.port))
    }
}

type SharedIndex = Arc<std::sync::RwLock<Option<SearchIndex>>>;

/// Each is built by the first query that needs it.
#[derive(Clone, Default)]
struct Indexes {
    walled: SharedIndex,
    /// For the agents on this computer.
    whole: SharedIndex,
}

/// What the listener thread and the service both read: the paired clients
/// (checked on every request) and the live pairing code.
#[derive(Default)]
struct Shared {
    clients: Vec<PairedClient>,
    pending: Option<PendingCode>,
}

struct Listener {
    shutdown: Arc<AtomicBool>,
    /// Where a connection reaches the accept loop, to wake it for a stop.
    wake: SocketAddr,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Listener {
    /// Asks the accept loop to stop and joins it off the foreground, so a
    /// stop never waits on a request still in flight (H1).
    fn stop(mut self, cx: &App) -> Task<()> {
        self.signal();
        let thread = self.thread.take();
        cx.background_spawn(async move {
            if let Some(thread) = thread
                && thread.join().is_err()
            {
                log::warn!("Thock: the agents bridge listener thread panicked");
            }
        })
    }

    fn signal(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // `accept` blocks; one connection from here lets it see the flag.
        TcpStream::connect_timeout(&self.wake, Duration::from_millis(200)).ok();
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.signal();
        }
    }
}

/// One request the thread has authenticated, for the foreground to answer.
struct Incoming {
    route: Route,
    /// The paired client's name, once the token checked out; `None` on
    /// `/v1/pair`.
    client: Option<String>,
    /// Whether it came from this computer.
    is_loopback: bool,
    harness: String,
    /// The `Host` header: the desk address the machine reached.
    host: String,
    body: Vec<u8>,
}

struct Outgoing {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Outgoing {
    fn json(status: u16, body: String) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.into_bytes(),
        }
    }

    fn error(status: u16, message: &str) -> Self {
        Self::json(status, thock_bridge::response_json(message))
    }

    fn empty(status: u16) -> Self {
        Self {
            status,
            content_type: "text/plain",
            body: Vec::new(),
        }
    }
}

/// Call ids the desk already applied (§9.5), so a drain that lost its
/// reply never writes twice.
#[derive(Default)]
struct SeenCalls {
    loaded: bool,
    entries: HashMap<String, (chrono::DateTime<Utc>, WriteOutcome)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SeenLine {
    id: String,
    at: String,
    outcome: WriteOutcome,
}

impl gpui::EventEmitter<ManualSyncFinished> for BridgeService {}

pub struct BridgeService {
    project: Entity<Project>,
    vault: Option<Vault>,
    enabled: bool,
    paused: bool,
    state: BridgeState,
    config: BridgeConfig,
    shared: Arc<Mutex<Shared>>,
    // Declared before `listener` so an entity drop releases the in-flight
    // replies (and the workers waiting on them) before the accept loop is
    // told to stop.
    receiver_task: Option<Task<()>>,
    listener: Option<Listener>,
    /// The previous listener's join, awaited before the next bind so the
    /// port is free again (a pause followed by a resume).
    stopping: Option<SharedFuture<Task<()>>>,
    /// The one writer of `clients.toml`: each write waits for the previous
    /// and renders the list as it is at that moment, so a stale snapshot
    /// can never put a revoked token back on disk.
    clients_write: Option<SharedFuture<Task<Result<(), String>>>>,
    start_task: Option<Task<()>>,
    /// Shared with the background thread a query runs on; the foreground
    /// only writes them, one entry per file event.
    indexes: Indexes,
    seen: Rc<RefCell<SeenCalls>>,
    /// How many history checkpoints the bridge asked for, so a test can see
    /// that every write that changes a file took one first.
    checkpoints: Rc<std::cell::Cell<usize>>,
    serving_since: String,
    /// The desk's clock for the day a call writes into and reads around.
    now: Arc<dyn Fn() -> DateTime<Local>>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl BridgeService {
    /// The daily-note heading `note_today` appends under.
    pub fn today_heading(&self) -> &str {
        &self.config.today_heading
    }

    pub(crate) fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let project_subscription = cx.subscribe(&project, Self::handle_project_event);
        vault_role::observe(&project, cx, Self::apply_state);
        let mut this = Self::bare(project, vec![project_subscription]);
        this.reload(cx);
        this
    }

    fn bare(project: Entity<Project>, subscriptions: Vec<gpui::Subscription>) -> Self {
        Self {
            project,
            vault: None,
            enabled: false,
            paused: false,
            state: BridgeState::Off,
            config: BridgeConfig::default(),
            shared: Arc::new(Mutex::new(Shared::default())),
            receiver_task: None,
            listener: None,
            stopping: None,
            clients_write: None,
            start_task: None,
            indexes: Indexes::default(),
            seen: Rc::new(RefCell::new(SeenCalls::default())),
            checkpoints: Rc::new(std::cell::Cell::new(0)),
            serving_since: String::new(),
            now: Arc::new(Local::now),
            _subscriptions: subscriptions,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_now_for_test(&mut self, now: Arc<dyn Fn() -> DateTime<Local>>) {
        self.now = now;
    }

    /// A service over a known vault, for tests that run on a fake file
    /// system where `Vault::detect` cannot look.
    #[cfg(test)]
    pub(crate) fn attach_for_test(
        vault: Vault,
        project: &Entity<Project>,
        cx: &mut App,
    ) -> Entity<Self> {
        let service = cx.new(|cx| {
            let project_subscription = cx.subscribe(project, Self::handle_project_event);
            let mut this = Self::bare(project.clone(), vec![project_subscription]);
            this.enabled = routine_enabled(&vault);
            this.vault = Some(vault);
            this.apply_state(cx);
            this
        });
        cx.default_global::<GlobalBridgeServices>()
            .0
            .insert(project.entity_id(), service.clone());
        service
    }

    pub fn state(&self) -> &BridgeState {
        &self.state
    }

    /// Whether the Agents Routine is installed in this vault.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Whether a pairing code is still waiting to be typed somewhere.
    pub fn has_pending_code(&self) -> bool {
        self.shared
            .lock()
            .map(|shared| shared.pending.is_some())
            .unwrap_or(false)
    }

    /// After the service has started: `start` replaces the client list
    /// with the one on disk.
    #[cfg(test)]
    pub(crate) fn add_client_for_test(&mut self, name: &str, token: &str, cx: &mut Context<Self>) {
        cx.notify();
        if let Ok(mut shared) = self.shared.lock() {
            shared.clients.push(PairedClient {
                name: name.to_string(),
                token_sha256: thock_bridge::sha256_hex(token),
                paired_at: "2026-11-04T08:00:00Z".into(),
                last_seen: "2026-11-04T08:00:00Z".into(),
                last_harness: "claude-code".into(),
                paired_via: "palloma.local:7557".into(),
                local: false,
            });
        }
    }

    pub fn clients(&self) -> Vec<ClientView> {
        self.shared
            .lock()
            .map(|shared| {
                shared
                    .clients
                    .iter()
                    .map(|client| ClientView {
                        name: client.name.clone(),
                        last_seen: client.last_seen.clone(),
                        paired_at: client.paired_at.clone(),
                        last_harness: client.last_harness.clone(),
                        paired_via: client.paired_via.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn fs(&self, cx: &App) -> Arc<dyn Fs> {
        self.project.read(cx).fs().clone()
    }

    fn handle_project_event(
        &mut self,
        _: Entity<Project>,
        event: &project::Event,
        cx: &mut Context<Self>,
    ) {
        match event {
            project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_) => {
                self.reload(cx)
            }
            project::Event::WorktreeUpdatedEntries(_, changes) => {
                let vault_config = format!("{VAULT_MARKER_DIR}/{VAULT_CONFIG_FILE}");
                let mut reload = false;
                let mut bridge_config_changed = false;
                for (path, _, change) in changes.iter() {
                    let path = path.as_unix_str();
                    if path == vault_config {
                        reload = true;
                    } else if path == BRIDGE_CONFIG_PATH {
                        bridge_config_changed = true;
                    } else if SearchIndex::unwalled().indexes(path) {
                        self.index_changed(
                            path,
                            matches!(change, project::PathChange::Removed),
                            cx,
                        );
                    }
                }
                if reload {
                    self.reload(cx);
                } else if bridge_config_changed {
                    self.reload_bridge_config(cx);
                }
            }
            _ => {}
        }
    }

    /// `bridge.toml` was edited while serving: a new port or bind address
    /// rebinds, a new daily heading applies in place (the connect-agent
    /// skill promises "the desk rebinds on save").
    fn reload_bridge_config(&mut self, cx: &mut Context<Self>) {
        if self.listener.is_none() {
            self.apply_state(cx);
            return;
        }
        let Some(vault) = self.vault.clone() else {
            return;
        };
        let fs = self.fs(cx);
        cx.spawn(async move |this, cx| {
            let path = vault.root.join(BRIDGE_CONFIG_PATH);
            let config = match fs.load(&path).await {
                Ok(raw) => match BridgeConfig::parse(&raw) {
                    Ok(config) => config,
                    Err(error) => {
                        log::warn!("Thock: {BRIDGE_CONFIG_PATH} is not readable: {error}");
                        return;
                    }
                },
                // Deleted: the next start writes the defaults back.
                Err(_) => BridgeConfig::default(),
            };
            this.update(cx, |service, cx| {
                let rebind =
                    config.port != service.config.port || config.bind != service.config.bind;
                service.config = config;
                if rebind {
                    service.stop(BridgeState::Starting, cx);
                    service.apply_state(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Keeps the search index current from the worktree's events (§9.3).
    /// Nothing happens before a first `search` builds it.
    fn index_changed(&mut self, path: &str, removed: bool, cx: &mut Context<Self>) {
        let is_built = |index: &SharedIndex| index.read().is_ok_and(|index| index.is_some());
        let indexes = [self.indexes.walled.clone(), self.indexes.whole.clone()];
        let indexes: Vec<SharedIndex> = indexes.into_iter().filter(is_built).collect();
        if indexes.is_empty() {
            return;
        }
        if removed {
            for index in indexes {
                if let Ok(mut index) = index.write()
                    && let Some(index) = index.as_mut()
                {
                    index.remove(path);
                }
            }
            return;
        }
        let Some(vault) = self.vault.clone() else {
            return;
        };
        let fs = self.fs(cx);
        let path = path.to_string();
        cx.spawn(async move |_, _| {
            let Some((modified, body)) = read_index_entry(&fs, &vault.root, &path).await else {
                return;
            };
            for index in indexes {
                if let Ok(mut index) = index.write()
                    && let Some(index) = index.as_mut()
                    && index.indexes(&path)
                {
                    index.upsert(&path, modified, body.clone());
                }
            }
        })
        .detach();
    }

    /// Re-resolves the vault and whether the Routine is on; starts or stops
    /// the server to match.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let vault = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .and_then(|root| match Vault::detect(&root) {
                VaultStatus::Valid(vault) => Some(vault),
                _ => None,
            });
        let changed_root = self.vault.as_ref().map(|v| v.root.as_path())
            != vault.as_ref().map(|v| v.root.as_path());
        self.enabled = vault.as_ref().is_some_and(routine_enabled);
        self.vault = vault;
        if changed_root {
            self.stop(BridgeState::Off, cx);
            self.indexes = Indexes::default();
            *self.seen.borrow_mut() = SeenCalls::default();
        }
        self.apply_state(cx);
    }

    fn apply_state(&mut self, cx: &mut Context<Self>) {
        let not_here = vault_role::not_here(&self.project, cx);
        let should_serve =
            self.vault.is_some() && self.enabled && !self.paused && not_here.is_none();
        if !should_serve {
            let state = match not_here.and_then(NotHere::place) {
                Some(owner) if self.enabled => BridgeState::RunsElsewhere {
                    owner: owner.to_string(),
                },
                _ if self.enabled && self.paused => BridgeState::Paused,
                _ => BridgeState::Off,
            };
            self.stop(state, cx);
            cx.notify();
            return;
        }
        if self.listener.is_some() || self.start_task.is_some() {
            return;
        }
        self.start(cx);
    }

    /// The replies go first: dropping `receiver_task` closes every pending
    /// request's channel, so a worker blocked on one answers 503 at once
    /// instead of holding the stop (H1).
    fn stop(&mut self, state: BridgeState, cx: &App) {
        self.receiver_task = None;
        if let Some(listener) = self.listener.take() {
            // Chained behind any earlier stop still joining, and kept here
            // rather than in the start task, so a resume cancelled by the
            // next pause never loses the join (R4).
            let previous = self.stopping.take();
            let join = listener.stop(cx);
            self.stopping = Some(
                cx.background_spawn(async move {
                    if let Some(previous) = previous {
                        previous.await;
                    }
                    join.await;
                })
                .shared(),
            );
        }
        self.start_task = None;
        self.state = state;
    }

    /// `thock::ToggleBridge`.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.paused = !self.paused;
        self.apply_state(cx);
    }

    /// Reads (or writes) `bridge.toml` and the paired clients, then binds.
    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(vault) = self.vault.clone() else {
            return;
        };
        let fs = self.fs(cx);
        let stopping = self.stopping.clone();
        let port = self.config.port;
        self.state = BridgeState::Starting;
        cx.notify();
        self.start_task = Some(cx.spawn(async move |this, cx| {
            if let Some(stopping) = stopping {
                let timeout = cx.background_executor().timer(STOP_DEADLINE);
                if let futures::future::Either::Right(_) =
                    select(stopping, std::pin::pin!(timeout)).await
                {
                    this.update(cx, |service, cx| {
                        service.start_task = None;
                        service.state = BridgeState::Failed {
                            port,
                            error: "the previous listener hasn't stopped yet; try Toggle \
                                    Bridge again"
                                .into(),
                        };
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            }
            let loaded = load_server_files(&fs, &vault.root).await;
            this.update(cx, |service, cx| {
                service.start_task = None;
                match loaded {
                    Ok((config, clients, pending)) => {
                        service.config = config;
                        if let Ok(mut shared) = service.shared.lock() {
                            shared.clients = clients;
                            shared.pending = pending;
                        }
                        service.bind(cx);
                    }
                    Err(error) => {
                        service.state = BridgeState::Failed {
                            port: service.config.port,
                            error: format!("couldn't read its settings: {error:#}"),
                        };
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn bind(&mut self, cx: &mut Context<Self>) {
        let address = format!("{}:{}", self.config.bind, self.config.port);
        let listener = match TcpListener::bind(&address) {
            Ok(listener) => listener,
            Err(error) => {
                let error = if error.kind() == std::io::ErrorKind::AddrInUse {
                    format!("port {} is in use", self.config.port)
                } else {
                    error.to_string()
                };
                log::warn!("Thock: the agents bridge couldn't bind {address}: {error}");
                self.state = BridgeState::Failed {
                    port: self.config.port,
                    error,
                };
                return;
            }
        };
        let bound = match listener.local_addr() {
            Ok(bound) => bound,
            Err(error) => {
                self.state = BridgeState::Failed {
                    port: self.config.port,
                    error: error.to_string(),
                };
                return;
            }
        };
        let port = bound.port();
        let wake = match bound.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => SocketAddr::from(([127, 0, 0, 1], port)),
            IpAddr::V6(ip) if ip.is_unspecified() => {
                SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))
            }
            _ => bound,
        };
        let (sender, mut receiver) = mpsc::unbounded::<(Incoming, oneshot::Sender<Outgoing>)>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("thock-bridge-listener".into())
            .spawn({
                let shutdown = shutdown.clone();
                let shared = self.shared.clone();
                move || listen(listener, shutdown, shared, sender)
            });
        let thread = match thread {
            Ok(thread) => thread,
            Err(error) => {
                self.state = BridgeState::Failed {
                    port,
                    error: format!("couldn't start its thread: {error}"),
                };
                return;
            }
        };
        self.listener = Some(Listener {
            shutdown,
            wake,
            thread: Some(thread),
        });
        self.serving_since = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.state = BridgeState::Serving {
            address: desk_name(),
            port,
        };
        self.receiver_task = Some(cx.spawn(async move |this, cx| {
            while let Some((incoming, reply)) = receiver.next().await {
                let Some(service) = this.upgrade() else {
                    break;
                };
                let outgoing = handle_incoming(service, incoming, cx).await;
                reply.send(outgoing).ok();
            }
        }));
        log::info!("Thock: the agents bridge is serving on port {port}");
    }

    /// `thock::ConnectOtherAgent`: mints a pairing code good for ten minutes.
    pub fn begin_pairing(&mut self, cx: &mut Context<Self>) -> Task<Result<PairingInvite>> {
        let Some(vault) = self.vault.clone() else {
            return Task::ready(Err(anyhow!("this workspace isn't a vault")));
        };
        let port = match &self.state {
            BridgeState::Serving { port, .. } => *port,
            BridgeState::Failed { error, .. } => {
                return Task::ready(Err(anyhow!("the desk isn't serving: {error}")));
            }
            _ => {
                return Task::ready(Err(anyhow!(
                    "the desk isn't serving yet; try again in a moment"
                )));
            }
        };
        let code = thock_bridge::generate_code();
        let is_reachable_here = match self.config.bind.parse::<IpAddr>() {
            Ok(bind) => bind.is_unspecified() || bind == std::net::Ipv4Addr::LOCALHOST,
            Err(_) => false,
        };
        let local_code = is_reachable_here.then(thock_bridge::generate_code);
        let pending = PendingCode {
            code_sha256: thock_bridge::sha256_hex(&code),
            local_code_sha256: local_code
                .as_deref()
                .map(thock_bridge::sha256_hex)
                .unwrap_or_default(),
            expires_at: (Utc::now()
                + chrono::Duration::minutes(thock_bridge::PAIRING_CODE_MINUTES))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        };
        if let Ok(mut shared) = self.shared.lock() {
            shared.pending = Some(pending.clone());
        }
        let fs = self.fs(cx);
        cx.background_spawn(async move {
            write_state_file(&fs, &vault.root, PENDING_PATH, &pending.render()).await?;
            Ok(PairingInvite {
                code,
                local_code,
                addresses: desk_addresses(port),
                port,
                expires_at: pending.expires_at,
            })
        })
    }

    /// Forgets a paired machine; its token stops working at once.
    pub fn disconnect(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.clients.retain(|client| client.name != name);
        }
        self.persist_clients_later(cx);
        cx.notify();
    }

    /// `persist_clients` for a caller with nothing to wait for: the write
    /// runs on the executor whether or not its handle is polled, and
    /// `clients_write` keeps it alive; a failure is logged by the task.
    fn persist_clients_later(&mut self, cx: &App) {
        drop(self.persist_clients(cx));
    }

    /// Queues one write of `clients.toml` behind any write still running.
    /// The list is read under the lock when the write runs, not when it is
    /// asked for.
    fn persist_clients(&mut self, cx: &App) -> SharedFuture<Task<Result<(), String>>> {
        let previous = self.clients_write.take();
        let shared = self.shared.clone();
        let fs = self.fs(cx);
        let root = self
            .vault
            .as_ref()
            .map(|vault| vault.root.clone())
            .unwrap_or_default();
        let write = cx
            .background_spawn(async move {
                if let Some(previous) = previous {
                    previous.await.ok();
                }
                if root.as_os_str().is_empty() {
                    return Err("the vault is closed".to_string());
                }
                let clients = shared
                    .lock()
                    .map(|shared| shared.clients.clone())
                    .map_err(|_| "the client list is poisoned".to_string())?;
                let written = write_state_file(
                    &fs,
                    &root,
                    CLIENTS_PATH,
                    &thock_bridge::render_clients(&clients),
                )
                .await
                .map_err(|error| format!("{error:#}"));
                if let Err(error) = &written {
                    log::error!("Thock: couldn't write {CLIENTS_PATH}: {error}");
                }
                written
            })
            .shared();
        self.clients_write = Some(write.clone());
        write
    }
}

fn routine_enabled(vault: &Vault) -> bool {
    vault
        .config
        .routines
        .installed
        .iter()
        .any(|entry| entry.id == AGENTS_ROUTINE_ID && entry.enabled)
}

/// The machine's short host name, for `via` labels and the pairing command.
pub(crate) fn desk_name() -> String {
    gethostname::gethostname()
        .to_string_lossy()
        .split('.')
        .next()
        .unwrap_or("this-computer")
        .to_string()
}

/// The `.local` name first when mDNS resolves it here (so it most likely
/// does on the other machine too), else the first non-loopback IPv4 the
/// machine would route out through, with the name second as a hint (§7).
/// Resolving blocks: call from a background thread.
pub(crate) fn desk_addresses(port: u16) -> Vec<String> {
    let local_name = local_name(&desk_name());
    let resolves = (local_name.as_str(), port)
        .to_socket_addrs()
        .map(|mut found| found.next().is_some())
        .unwrap_or(false);
    let mut addresses = unchecked_desk_addresses();
    if resolves {
        addresses.retain(|address| *address != local_name);
        addresses.insert(0, local_name);
    }
    addresses
}

/// The same address and name for whoever tries all of them at once, so that
/// their order doesn't matter. Returns at once: a Mac can take many seconds to
/// find out about its own name.
pub(crate) fn unchecked_desk_addresses() -> Vec<String> {
    addresses_of(route_address(), &desk_name())
}

fn addresses_of(route: Option<IpAddr>, name: &str) -> Vec<String> {
    let route = route.map(|address| address.to_string());
    route.into_iter().chain([local_name(name)]).collect()
}

fn local_name(name: &str) -> String {
    format!("{name}.local")
}

/// The IPv4 address this machine would route out through. Nothing is sent.
fn route_address() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("10.255.255.255:1").ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback()).then_some(address)
}

async fn load_server_files(
    fs: &Arc<dyn Fs>,
    root: &Path,
) -> Result<(BridgeConfig, Vec<PairedClient>, Option<PendingCode>)> {
    let config_path = root.join(BRIDGE_CONFIG_PATH);
    let config = if fs.is_file(&config_path).await {
        let raw = fs.load(&config_path).await?;
        BridgeConfig::parse(&raw).with_context(|| format!("reading {BRIDGE_CONFIG_PATH}"))?
    } else {
        let config = BridgeConfig::default();
        write_state_file(fs, root, BRIDGE_CONFIG_PATH, &config.render()).await?;
        config
    };
    let clients_path = root.join(CLIENTS_PATH);
    let clients = if fs.is_file(&clients_path).await {
        thock_bridge::parse_clients(&fs.load(&clients_path).await?)
            .with_context(|| format!("reading {CLIENTS_PATH}"))?
    } else {
        Vec::new()
    };
    let pending_path = root.join(PENDING_PATH);
    let pending = if fs.is_file(&pending_path).await {
        PendingCode::parse(&fs.load(&pending_path).await?)
            .ok()
            .filter(|pending| !pending.is_expired(Utc::now()))
    } else {
        None
    };
    Ok((config, clients, pending))
}

/// Takes the mark of an agent on this computer from every client of the vault in
/// `root`, for when another computer becomes its owner: whoever has it is on the
/// former owner (V65 §9.7). Their tokens go on working. The caller does this
/// before it writes that this computer is the owner, so the server never starts
/// with the marks.
pub(crate) async fn forget_local_agents(fs: &Arc<dyn Fs>, root: &Path) -> Result<()> {
    let path = root.join(CLIENTS_PATH);
    if !fs.is_file(&path).await {
        return Ok(());
    }
    let content = fs.load_bytes(&path).await?;
    let clients = std::str::from_utf8(&content)
        .ok()
        .and_then(|text| thock_bridge::parse_clients(text).ok());
    let Some(mut clients) = clients else {
        // The server doesn't start with such a list either.
        log::warn!("Thock: {CLIENTS_PATH} can't be read, so it was left as it is");
        return Ok(());
    };
    if !clients.iter().any(|client| client.local) {
        return Ok(());
    }
    for client in &mut clients {
        client.local = false;
    }
    fs.atomic_write_durably(path, thock_bridge::render_clients(&clients))
        .await
        .with_context(|| format!("writing {CLIENTS_PATH}"))
}

async fn write_state_file(fs: &Arc<dyn Fs>, root: &Path, relative: &str, text: &str) -> Result<()> {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs.create_dir(parent)
            .await
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    fs.atomic_write(path, text.to_string())
        .await
        .with_context(|| format!("writing {relative}"))
}

/// The accept loop: every connection goes to a worker of its own, so a
/// peer that stalls on its body holds one worker for `SOCKET_TIMEOUT` and
/// never the loop (H2).
fn listen(
    listener: TcpListener,
    shutdown: Arc<AtomicBool>,
    shared: Arc<Mutex<Shared>>,
    sender: mpsc::UnboundedSender<(Incoming, oneshot::Sender<Outgoing>)>,
) {
    let workers = Arc::new(AtomicUsize::new(0));
    let preauth: Arc<Mutex<HashMap<IpAddr, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    loop {
        let (stream, peer) = match listener.accept() {
            Ok(accepted) => accepted,
            Err(error) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                log::warn!("Thock: the agents bridge couldn't accept a connection: {error}");
                continue;
            }
        };
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        if workers.load(Ordering::SeqCst) >= MAX_WORKERS {
            let mut stream = stream;
            thock_bridge::write_response(
                &mut stream,
                503,
                "application/json",
                thock_bridge::response_json("the desk is busy; try again in a moment").as_bytes(),
            )
            .ok();
            continue;
        }
        let peer_ip = peer.ip();
        let too_many = preauth.lock().ok().is_some_and(|mut counts| {
            let count = counts.entry(peer_ip).or_insert(0);
            if *count >= MAX_PREAUTH_PER_IP {
                true
            } else {
                *count += 1;
                false
            }
        });
        if too_many {
            let mut stream = stream;
            thock_bridge::write_response(
                &mut stream,
                503,
                "application/json",
                thock_bridge::response_json("too many connections from this address at once")
                    .as_bytes(),
            )
            .ok();
            continue;
        }
        workers.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new()
            .name("thock-bridge-worker".into())
            .spawn({
                let workers = workers.clone();
                let preauth = preauth.clone();
                let shared = shared.clone();
                let sender = sender.clone();
                move || {
                    // Released once, the first time it is called: after the
                    // token checks out, or when the request is answered.
                    let released = std::cell::Cell::new(false);
                    let release = || {
                        if !released.replace(true) {
                            release_preauth(&preauth, peer_ip);
                        }
                    };
                    handle_connection(stream, &shared, &sender, &release);
                    workers.fetch_sub(1, Ordering::SeqCst);
                }
            });
        if spawned.is_err() {
            workers.fetch_sub(1, Ordering::SeqCst);
            release_preauth(&preauth, peer_ip);
        }
    }
}

fn release_preauth(preauth: &Arc<Mutex<HashMap<IpAddr, usize>>>, ip: IpAddr) {
    if let Ok(mut counts) = preauth.lock()
        && let Some(count) = counts.get_mut(&ip)
    {
        *count = count.saturating_sub(1);
        if *count == 0 {
            counts.remove(&ip);
        }
    }
}

/// One connection, one request: route and authenticate from the head
/// before a byte of body is read, cap the body by who is asking, hand the
/// rest to the foreground, write the reply. `release` frees the peer's
/// pre-auth slot; it is called once the token checks out, else when the
/// request has been answered, so an unpaired peer holds its slot for the
/// whole of its (short) budget.
fn handle_connection(
    mut stream: TcpStream,
    shared: &Arc<Mutex<Shared>>,
    sender: &mpsc::UnboundedSender<(Incoming, oneshot::Sender<Outgoing>)>,
    release: &dyn Fn(),
) {
    let opened = std::time::Instant::now();
    let is_loopback = stream
        .peer_addr()
        .is_ok_and(|peer| peer.ip().to_canonical().is_loopback());
    stream.set_write_timeout(Some(CONNECTION_DEADLINE)).ok();
    let outgoing = {
        let Ok(reading) = stream.try_clone() else {
            release();
            return;
        };
        let mut reader = BufReader::new(thock_bridge::DeadlineStream::new(
            reading,
            opened + HEAD_DEADLINE,
        ));
        match thock_bridge::read_request_head(&mut reader) {
            Ok(head) => answer(
                head,
                &mut reader,
                opened,
                is_loopback,
                shared,
                sender,
                release,
            ),
            Err(status) => Outgoing::error(status, "the desk couldn't read that request"),
        }
    };
    release();
    let written = thock_bridge::write_response(
        &mut stream,
        outgoing.status,
        outgoing.content_type,
        &outgoing.body,
    );
    if let Err(error) = written {
        log::debug!("Thock: couldn't answer an agents bridge request: {error}");
    }
}

fn answer(
    head: thock_bridge::RequestHead,
    reader: &mut BufReader<thock_bridge::DeadlineStream>,
    opened: std::time::Instant,
    is_loopback: bool,
    shared: &Arc<Mutex<Shared>>,
    sender: &mpsc::UnboundedSender<(Incoming, oneshot::Sender<Outgoing>)>,
    release: &dyn Fn(),
) -> Outgoing {
    let route = thock_bridge::parse_route(&head.method, &head.url);
    let client = match route {
        Route::NotFound => return Outgoing::error(404, "nothing here"),
        Route::McpNotPost => return Outgoing::error(405, "POST one JSON-RPC request to /mcp"),
        Route::Pair => None,
        _ => {
            let token = thock_bridge::bearer_token(
                head.headers
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str())),
            );
            let hash = token.map(thock_bridge::sha256_hex);
            let known = shared.lock().ok().and_then(|shared| {
                shared
                    .clients
                    .iter()
                    .find(|client| {
                        hash.as_deref().is_some_and(|hash| {
                            thock_bridge::constant_time_eq(hash, &client.token_sha256)
                        })
                    })
                    .map(|client| client.name.clone())
            });
            match known {
                Some(name) => Some(name),
                None => return Outgoing::error(401, "unknown client; pair again from the desk"),
            }
        }
    };
    let limit = if client.is_some() {
        release();
        reader.get_mut().set_deadline(opened + CONNECTION_DEADLINE);
        BODY_LIMIT
    } else {
        reader
            .get_mut()
            .set_deadline(std::time::Instant::now() + PAIR_BODY_DEADLINE);
        PAIR_BODY_LIMIT
    };
    if head.content_length > limit {
        return Outgoing::error(413, "that is more than the desk takes in one request");
    }
    let body = match thock_bridge::read_body(reader, head.content_length) {
        Ok(body) => body,
        Err(status) => return Outgoing::error(status, "the request's body didn't arrive in time"),
    };
    let harness = head.header(thock_bridge::HARNESS_HEADER).unwrap_or("agent");
    let host: String = head
        .header("host")
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '_' | '[' | ']'))
        .take(120)
        .collect();
    let incoming = Incoming {
        route,
        client,
        is_loopback,
        harness: thock_bridge::sanitize_harness(harness),
        host,
        body,
    };
    let (reply_sender, reply_receiver) = oneshot::channel();
    if sender.unbounded_send((incoming, reply_sender)).is_err() {
        return Outgoing::error(503, "the desk is closing");
    }
    match futures::executor::block_on(reply_receiver) {
        Ok(outgoing) => outgoing,
        Err(_) => Outgoing::error(503, "the desk is closing"),
    }
}

/// What the foreground needs per request, read in one entity update.
struct RequestContext {
    fs: Arc<dyn Fs>,
    vault: Vault,
    config: BridgeConfig,
    shared: Arc<Mutex<Shared>>,
    indexes: Indexes,
    seen: Rc<RefCell<SeenCalls>>,
    checkpoints: Rc<std::cell::Cell<usize>>,
    project: Entity<Project>,
    serving_since: String,
    now: Arc<dyn Fn() -> DateTime<Local>>,
}

/// The restore point every bridge write that changes a file takes first,
/// like the hosted agent's `append`.
fn take_checkpoint(context: &RequestContext, cx: &mut AsyncApp) {
    context.checkpoints.set(context.checkpoints.get() + 1);
    let project = context.project.clone();
    cx.update(|cx| history::checkpoint_before_ai_write(&project, cx));
}

async fn handle_incoming(
    service: Entity<BridgeService>,
    incoming: Incoming,
    cx: &mut AsyncApp,
) -> Outgoing {
    let context = service.update(cx, |service, cx| {
        service.vault.clone().map(|vault| RequestContext {
            fs: service.fs(cx),
            vault,
            config: service.config.clone(),
            shared: service.shared.clone(),
            indexes: service.indexes.clone(),
            seen: service.seen.clone(),
            checkpoints: service.checkpoints.clone(),
            project: service.project.clone(),
            serving_since: service.serving_since.clone(),
            now: service.now.clone(),
        })
    });
    let Some(context) = context else {
        return Outgoing::error(503, "the vault is closed");
    };
    let outgoing = match incoming.route {
        Route::Pair => handle_pair(&context, &incoming, &service, cx).await,
        Route::Health => Outgoing::json(
            200,
            serde_json::to_string(&thock_bridge::HealthResponse {
                vault: vault_name(&context.vault),
                desk: desk_name(),
                version: APP_VERSION.to_string(),
                serving_since: context.serving_since.clone(),
            })
            .unwrap_or_default(),
        ),
        Route::Mcp => handle_mcp(&context, &incoming, cx).await,
        Route::McpNotPost => Outgoing::error(405, "POST one JSON-RPC request to /mcp"),
        Route::Skill => {
            let path = context.vault.root.join(thock_bridge::SKILL_PATH);
            match context.fs.load(&path).await {
                Ok(text) => Outgoing {
                    status: 200,
                    content_type: "text/markdown",
                    body: text.into_bytes(),
                },
                Err(_) => Outgoing::error(404, "the vault has no thock-memory skill"),
            }
        }
        Route::AgentFile { harness, path } => {
            handle_agent_file(
                &context,
                incoming.client.as_deref(),
                &harness,
                &path,
                &incoming.body,
                cx,
            )
            .await
        }
        Route::NotFound => Outgoing::error(404, "nothing here"),
    };
    if let Some(name) = incoming.client {
        let persist = touch_client(&context, &name, &incoming.harness);
        service.update(cx, |service, cx| {
            if persist {
                service.persist_clients_later(cx);
            }
            cx.notify();
        });
    }
    outgoing
}

/// Records when a paired machine last called; says whether the list is
/// worth persisting (once a minute per client).
fn touch_client(context: &RequestContext, name: &str, harness: &str) -> bool {
    let now = Utc::now();
    let Ok(mut shared) = context.shared.lock() else {
        return false;
    };
    let Some(client) = shared.clients.iter_mut().find(|client| client.name == name) else {
        return false;
    };
    let stale = chrono::DateTime::parse_from_rfc3339(&client.last_seen)
        .map(|seen| (now - seen.with_timezone(&Utc)).num_seconds() >= 60)
        .unwrap_or(true);
    let harness_changed = client.last_harness != harness;
    client.last_seen = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    client.last_harness = harness.to_string();
    stale || harness_changed
}

fn vault_name(vault: &Vault) -> String {
    vault
        .root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "vault".to_string())
}

async fn handle_pair(
    context: &RequestContext,
    incoming: &Incoming,
    service: &Entity<BridgeService>,
    cx: &mut AsyncApp,
) -> Outgoing {
    let Ok(request) = serde_json::from_slice::<PairRequest>(&incoming.body) else {
        return Outgoing::error(400, "pair needs {\"code\", \"name\"}");
    };
    let name = request.name.trim();
    let plain_host_name = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain_host_name {
        return Outgoing::error(400, "the client's name must be a plain host name");
    }
    let mut is_local = false;
    let accepted = match context.shared.lock() {
        Ok(mut shared) => match shared.pending.take() {
            Some(pending) if !pending.is_expired(Utc::now()) && pending.matches(&request.code) => {
                // Neither is enough: a tunnel ends at this computer's own
                // address, and the code can be typed on another one.
                is_local = incoming.is_loopback && pending.matches_local(&request.code);
                true
            }
            Some(pending) if pending.is_expired(Utc::now()) => false,
            Some(pending) => {
                // A wrong guess keeps the code alive; only a match or the
                // clock spends it.
                shared.pending = Some(pending);
                return Outgoing::error(403, "that is not the code on the desk");
            }
            None => false,
        },
        Err(_) => false,
    };
    if !accepted {
        return Outgoing::error(410, "that code was already used or has expired");
    }
    let token = thock_bridge::generate_token();
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let clients = match context.shared.lock() {
        Ok(mut shared) => {
            shared.clients.retain(|client| client.name != name);
            shared.clients.push(PairedClient {
                name: name.to_string(),
                token_sha256: thock_bridge::sha256_hex(&token),
                paired_at: now.clone(),
                last_seen: now,
                last_harness: String::new(),
                paired_via: incoming.host.clone(),
                local: is_local,
            });
            shared.clients.clone()
        }
        Err(_) => return Outgoing::error(500, "the desk couldn't record the pairing"),
    };
    drop(clients);
    let persisted = service
        .update(cx, |service, cx| service.persist_clients(cx))
        .await;
    if let Err(error) = persisted {
        log::error!("Thock: couldn't write {CLIENTS_PATH}: {error}");
        return Outgoing::error(500, "the desk couldn't record the pairing");
    }
    context
        .fs
        .remove_file(&context.vault.root.join(PENDING_PATH), Default::default())
        .await
        .log_err();
    service.update(cx, |_, cx| cx.notify());
    Outgoing::json(
        200,
        serde_json::to_string(&PairResponse {
            token,
            vault: vault_name(&context.vault),
            desk: desk_name(),
            vault_folder: if is_local {
                context.vault.root.to_string_lossy().into_owned()
            } else {
                String::new()
            },
        })
        .unwrap_or_default(),
    )
}

async fn handle_mcp(context: &RequestContext, incoming: &Incoming, cx: &mut AsyncApp) -> Outgoing {
    let body = String::from_utf8_lossy(&incoming.body);
    let request = match JsonRpcRequest::parse(&body) {
        Ok(request) => request,
        Err(error) => return Outgoing::json(400, error.to_json()),
    };
    if request.is_notification() {
        return Outgoing::empty(202);
    }
    let Some(client) = incoming.client.as_deref() else {
        return Outgoing::error(401, "unknown client; pair again from the desk");
    };
    // Asked for each call: the token of a client on this computer may be used
    // from another one.
    let is_local = incoming.is_loopback
        && context.shared.lock().is_ok_and(|shared| {
            let mut clients = shared.clients.iter();
            clients.any(|known| known.name == client && known.local)
        });
    let mut host = DeskHost {
        context,
        is_walled: !is_local,
        identity: ClientIdentity::new(&incoming.harness, client),
        cx: cx.clone(),
    };
    match thock_bridge::dispatch(&mut host, request, APP_VERSION).await {
        Some(response) => Outgoing::json(200, response.to_json()),
        None => Outgoing::empty(202),
    }
}

/// `PUT /v1/agents/{harness}/{path}`: a harness-owned whole file lands
/// under `memory/agents/{harness}/{client}/{path}` (§9.6).
async fn handle_agent_file(
    context: &RequestContext,
    client: Option<&str>,
    harness: &str,
    path: &str,
    body: &[u8],
    cx: &mut AsyncApp,
) -> Outgoing {
    let Some(client) = client else {
        return Outgoing::error(401, "unknown client; pair again from the desk");
    };
    if body.len() as u64 > thock_bridge::MIRROR_MAX_BYTES {
        return Outgoing::error(413, "mirrored files stay under 1 MiB");
    }
    if !thock_bridge::is_mirrored_path(path) {
        return Outgoing::error(
            400,
            "only .md, .txt and .json files at plain paths are mirrored",
        );
    }
    let harness = thock_bridge::sanitize_harness(harness);
    let relative = format!("{}/{harness}/{client}/{path}", thock_bridge::AGENTS_DIR);
    if thock_bridge::validate_vault_path(&relative).is_err() {
        return Outgoing::error(400, "that path can't live in the vault");
    }
    let absolute = context.vault.root.join(&relative);
    let Some(parent) = absolute.parent().map(Path::to_path_buf) else {
        return Outgoing::error(400, "that path can't live in the vault");
    };
    if !resolves_inside(&context.fs, &context.vault.root, &absolute).await {
        return Outgoing::error(400, "that path points outside the vault");
    }
    let Ok(text) = String::from_utf8(body.to_vec()) else {
        return Outgoing::error(400, "mirrored files must be UTF-8 text");
    };
    let forbidden = match context
        .fs
        .load(&context.vault.root.join(PROFILE_PATH))
        .await
    {
        Ok(profile) => thock_bridge::forbidden_topics(&profile),
        Err(_) => Vec::new(),
    };
    if let Some(reason) = thock_bridge::find_unkeepable(&text, &forbidden) {
        return Outgoing::error(422, &format!("{path}: {reason}; the vault doesn't keep it"));
    }
    // The same bytes again (a mirror pass re-sending an unchanged file)
    // change nothing: no checkpoint, no write, no file event.
    if context.fs.is_file(&absolute).await
        && context.fs.load(&absolute).await.ok().as_deref() == Some(text.as_str())
    {
        return Outgoing::empty(204);
    }
    take_checkpoint(context, cx);
    let written = async {
        context.fs.create_dir(&parent).await?;
        context.fs.atomic_write(absolute, text).await
    }
    .await;
    match written {
        Ok(()) => Outgoing::empty(204),
        Err(error) => {
            log::error!("Thock: couldn't mirror {relative}: {error:#}");
            Outgoing::error(500, "the desk couldn't write the file")
        }
    }
}

/// Whether `path`, once its deepest existing ancestor is canonicalised,
/// still sits under the vault root (§9.1): a symlink out of the vault is
/// refused whether the file exists yet or not.
async fn resolves_inside(fs: &Arc<dyn Fs>, root: &Path, path: &Path) -> bool {
    let canonical_root = fs
        .canonicalize(root)
        .await
        .unwrap_or_else(|_| root.to_path_buf());
    let mut probe = path.to_path_buf();
    loop {
        match fs.canonicalize(&probe).await {
            Ok(canonical) => return canonical.starts_with(&canonical_root),
            Err(_) => match probe.parent() {
                Some(parent) if parent.starts_with(root) && parent != root => {
                    probe = parent.to_path_buf()
                }
                _ => return true,
            },
        }
    }
}

/// Whether `path` resolves, through any link inside the vault, to a note
/// behind the health wall (V59 §10). A path that doesn't resolve is
/// missing anyway.
async fn resolves_behind_wall(fs: &Arc<dyn Fs>, root: &Path, path: &Path) -> bool {
    let canonical_root = fs
        .canonicalize(root)
        .await
        .unwrap_or_else(|_| root.to_path_buf());
    let Ok(canonical) = fs.canonicalize(path).await else {
        return false;
    };
    canonical
        .strip_prefix(&canonical_root)
        .ok()
        .and_then(Path::to_str)
        .is_some_and(|relative| thock_bridge::HealthWall::hides_path(&relative.replace('\\', "/")))
}

/// The tools over the project `Fs` (§11) and the tag index (V59 §5.4).
struct DeskHost<'a> {
    context: &'a RequestContext,
    /// Off only for an agent on this computer (V65 §9.7).
    is_walled: bool,
    identity: ClientIdentity,
    cx: AsyncApp,
}

impl DeskHost<'_> {
    fn root(&self) -> &Path {
        &self.context.vault.root
    }

    fn index(&self) -> &SharedIndex {
        if self.is_walled {
            &self.context.indexes.walled
        } else {
            &self.context.indexes.whole
        }
    }

    async fn forbidden_topics(&self) -> Vec<String> {
        let path = self.root().join(PROFILE_PATH);
        match self.context.fs.load(&path).await {
            Ok(profile) => thock_bridge::forbidden_topics(&profile),
            Err(_) => Vec::new(),
        }
    }

    async fn ensure_index(&self) -> Result<(), HostError> {
        if self
            .index()
            .read()
            .ok()
            .is_some_and(|index| index.is_some())
        {
            return Ok(());
        }
        let index = build_index(&self.context.fs, self.root(), self.is_walled).await?;
        if let Ok(mut slot) = self.index().write() {
            *slot = Some(index);
        }
        Ok(())
    }

    /// Runs a read over the index off the foreground thread, so a big vault
    /// never stalls the app for a query.
    async fn with_index<R: Send + 'static>(
        &self,
        read: impl FnOnce(&SearchIndex) -> R + Send + 'static,
    ) -> Option<R> {
        let index = self.index().clone();
        self.cx
            .background_spawn(async move {
                let guard = index.read().ok()?;
                guard.as_ref().map(read)
            })
            .await
    }

    /// The absolute path of a vault-relative note, refused when it leaves
    /// the vault (§9.1).
    async fn note_path(&self, relative: &str) -> Result<PathBuf, HostError> {
        thock_bridge::validate_vault_path(relative)
            .map_err(|error| HostError::Refused(error.to_string()))?;
        let absolute = self.root().join(relative.trim());
        if !resolves_inside(&self.context.fs, self.root(), &absolute).await {
            return Err(HostError::Refused(format!(
                "{relative} points outside the vault"
            )));
        }
        Ok(absolute)
    }

    async fn seen(&self, meta: &CallMeta) -> Option<WriteOutcome> {
        let id = meta.call_id.as_deref()?;
        self.load_seen().await;
        let seen = self.context.seen.borrow();
        seen.entries.get(id).map(|(_, outcome)| *outcome)
    }

    async fn load_seen(&self) {
        if self.context.seen.borrow().loaded {
            return;
        }
        let path = self.root().join(SEEN_PATH);
        let raw = self.context.fs.load(&path).await.unwrap_or_default();
        let cutoff = Utc::now() - chrono::Duration::hours(thock_bridge::SEEN_CALL_HOURS);
        let mut seen = self.context.seen.borrow_mut();
        seen.loaded = true;
        for line in raw.lines() {
            let Ok(entry) = serde_json::from_str::<SeenLine>(line) else {
                continue;
            };
            let Ok(at) = chrono::DateTime::parse_from_rfc3339(&entry.at) else {
                continue;
            };
            let at = at.with_timezone(&Utc);
            if at >= cutoff {
                seen.entries.insert(entry.id, (at, entry.outcome));
            }
        }
    }

    async fn record_seen(&self, meta: &CallMeta, outcome: WriteOutcome) {
        let Some(id) = meta.call_id.clone() else {
            return;
        };
        let now = Utc::now();
        let lines = {
            let mut seen = self.context.seen.borrow_mut();
            seen.entries.insert(id, (now, outcome));
            seen.entries
                .iter()
                .map(|(id, (at, outcome))| SeenLine {
                    id: id.clone(),
                    at: at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    outcome: *outcome,
                })
                .map(|line| serde_json::to_string(&line).unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n")
        };
        write_state_file(
            &self.context.fs,
            self.root(),
            SEEN_PATH,
            &format!("{lines}\n"),
        )
        .await
        .log_err();
    }

    /// The path with other computers editing the vault (V65 §8.4): a recorded
    /// change. `None` when there are none.
    async fn apply_as_owner(
        &mut self,
        absolute: &Path,
        write: &Write,
        seed: &Option<String>,
    ) -> Result<Option<WriteOutcome>, HostError> {
        let project = self.context.project.clone();
        // The caller waits for the answer, so a note being typed in gets a
        // few seconds and not the half minute sync gives it.
        let mut checks_left = 3;
        for _ in 0..5 {
            let mut outcome = Outcome::Noop;
            let edited = owner_sync::edit_file(
                &project,
                absolute,
                SmallEdit::As(write),
                |text| {
                    let applied = apply(text, write, seed.as_deref());
                    outcome = applied.outcome;
                    Some(applied.text)
                },
                &mut self.cx,
            )
            .await
            .map_err(HostError::from)?;
            match edited {
                FileEdit::NotShared => return Ok(None),
                FileEdit::Written => return Ok(Some(WriteOutcome::from_outcome(outcome))),
                FileEdit::Unchanged | FileEdit::Changed => return Ok(Some(WriteOutcome::Noop)),
                FileEdit::Unsaved => {}
            }
            let is_saved = save_after_pause(&project, absolute, &mut checks_left, &mut self.cx)
                .await
                .map_err(HostError::from)?;
            if !is_saved {
                break;
            }
        }
        Err(HostError::from(anyhow!(
            "the note is being typed in on the desk; try again in a moment"
        )))
    }

    /// Applies a sync-core write to a note through the `Fs`, after the
    /// history checkpoint every AI write takes.
    async fn apply_write(
        &mut self,
        write: &Write,
        seed: Option<String>,
    ) -> Result<WriteOutcome, HostError> {
        let absolute = self.root().join(&write.path);
        let existing = if self.context.fs.is_file(&absolute).await {
            Some(
                self.context
                    .fs
                    .load(&absolute)
                    .await
                    .map_err(HostError::from)?,
            )
        } else {
            None
        };
        let applied = apply(existing.as_deref(), write, seed.as_deref());
        if applied.outcome == Outcome::Noop || existing.as_deref() == Some(applied.text.as_str()) {
            return Ok(WriteOutcome::Noop);
        }
        take_checkpoint(self.context, &mut self.cx);
        if let Some(outcome) = self.apply_as_owner(&absolute, write, &seed).await? {
            return Ok(outcome);
        }
        if let Some(parent) = absolute.parent() {
            self.context
                .fs
                .create_dir(parent)
                .await
                .map_err(HostError::from)?;
        }
        self.context
            .fs
            .atomic_write(absolute, applied.text)
            .await
            .map_err(HostError::from)?;
        Ok(WriteOutcome::from_outcome(applied.outcome))
    }
}

impl ToolHost for DeskHost<'_> {
    fn is_walled(&self) -> bool {
        self.is_walled
    }

    async fn context(&mut self) -> Result<String, HostError> {
        let today = (self.context.now)().date_naive();
        let vault = self.context.vault.clone();
        let fs = self.context.fs.clone();
        let is_walled = self.is_walled;
        let base = self
            .cx
            .background_spawn(async move {
                if is_walled {
                    crate::hosted_agent::gather_bridge_vault_context(&fs, &vault, today).await
                } else {
                    crate::hosted_agent::gather_vault_context(&fs, Some(&vault), today).await
                }
            })
            .await
            .unwrap_or_default();
        let forbidden = self.forbidden_topics().await;
        Ok(crate::hosted_agent::bridge_context(
            &base,
            &self.identity,
            &forbidden,
            &self.context.config.today_heading,
            (!self.is_walled).then(|| self.root()),
        ))
    }

    async fn memory_index(&mut self) -> Result<String, HostError> {
        let lines = self.context.vault.config.memory.index_lines;
        Ok(
            crate::memory::read_index_capped(&self.context.fs, self.root(), lines)
                .await
                .map(|index| {
                    if self.is_walled {
                        thock_bridge::HealthWall::note(&index)
                    } else {
                        index
                    }
                })
                .unwrap_or_else(|| {
                    "Nothing yet: no session has learned anything about them.".into()
                }),
        )
    }

    async fn search(&mut self, query: &SearchQuery) -> Result<Vec<SearchHit>, HostError> {
        self.ensure_index().await?;
        let today = (self.context.now)().date_naive();
        let query = query.clone();
        Ok(self
            .with_index(move |index| index.search(&query, today))
            .await
            .unwrap_or_default())
    }

    async fn read(&mut self, target: &ReadTarget) -> Result<String, HostError> {
        let relative = match target {
            ReadTarget::Path(path) => path.trim().to_string(),
            ReadTarget::Link(link) => {
                self.ensure_index().await?;
                let wanted = link.clone();
                let resolution = self
                    .with_index(move |index| index.resolve_link(&wanted))
                    .await
                    .unwrap_or(thock_bridge::LinkResolution::Missing);
                match resolution {
                    thock_bridge::LinkResolution::Found(path) => path,
                    thock_bridge::LinkResolution::Ambiguous(paths) => {
                        return Err(HostError::Refused(format!(
                            "{link} names more than one note: {}",
                            paths.join(", ")
                        )));
                    }
                    thock_bridge::LinkResolution::Missing => {
                        return Err(HostError::Refused(format!(
                            "no note is titled or named {link}"
                        )));
                    }
                }
            }
        };
        let missing = || HostError::Refused(format!("{relative} is not in the vault"));
        // Behind the wall a note answers as a missing one would (V59 §10).
        if self.is_walled && thock_bridge::HealthWall::hides_path(&relative) {
            return Err(missing());
        }
        let absolute = self.note_path(&relative).await?;
        if !self.context.fs.is_file(&absolute).await
            || (self.is_walled
                && resolves_behind_wall(&self.context.fs, self.root(), &absolute).await)
        {
            return Err(missing());
        }
        let text = self
            .context
            .fs
            .load(&absolute)
            .await
            .map_err(HostError::from)?;
        if !self.is_walled {
            return Ok(text);
        }
        if thock_bridge::HealthWall::hides_note(&text) {
            return Err(missing());
        }
        Ok(thock_bridge::HealthWall::note(&text))
    }

    async fn recent(
        &mut self,
        days: u32,
        folder: Option<&str>,
    ) -> Result<Vec<RecentNote>, HostError> {
        self.ensure_index().await?;
        let today = (self.context.now)().date_naive();
        let folder = folder.map(str::to_string);
        Ok(self
            .with_index(move |index| index.recent(days, folder.as_deref(), today))
            .await
            .unwrap_or_default())
    }

    async fn remember(&mut self, fact: &str, meta: &CallMeta) -> Result<WriteOutcome, HostError> {
        if let Some(outcome) = self.seen(meta).await {
            return Ok(outcome);
        }
        let forbidden = self.forbidden_topics().await;
        let fact = thock_bridge::check_fact(fact, &forbidden)?;
        // A queued line keeps its day within the window; an older or future
        // date is not one the agent may label, so today's stands in (M1).
        let today = (self.context.now)().date_naive();
        let date = thock_bridge::accepted_call_date(meta.date, today).unwrap_or(today);
        let line = thock_bridge::inbox_line(date, &fact, &self.identity);
        let inbox = self.root().join(thock_bridge::INBOX_PATH);
        if let Ok(existing) = self.context.fs.load(&inbox).await
            && existing.lines().any(|existing_line| {
                thock_bridge::parse_inbox_line(existing_line)
                    .is_some_and(|parsed| parsed.fact.eq_ignore_ascii_case(&fact))
            })
        {
            return Err(HostError::Refused(
                "that line is already in the inbox".into(),
            ));
        }
        let write = thock_bridge::inbox_write(WRITE_CLIENT_ID, &line);
        let outcome = self.apply_write(&write, None).await?;
        self.record_seen(meta, outcome).await;
        Ok(outcome)
    }

    async fn note_today(
        &mut self,
        lines: &[String],
        meta: &CallMeta,
    ) -> Result<WriteOutcome, HostError> {
        if let Some(outcome) = self.seen(meta).await {
            return Ok(outcome);
        }
        let forbidden = self.forbidden_topics().await;
        let mut rendered = Vec::with_capacity(lines.len());
        for line in lines {
            let line = thock_bridge::check_fact(line, &forbidden)?;
            rendered.push(thock_bridge::today_line(&self.identity, &line));
        }
        let now = (self.context.now)();
        let today = now.date_naive();
        let date = match meta.date {
            None => today,
            Some(asked) => {
                thock_bridge::accepted_call_date(Some(asked), today).ok_or_else(|| {
                    HostError::Refused(format!(
                        "{asked} is outside the {} days the desk writes into; only a queued line \
                     keeps its day, and only that far back",
                        thock_bridge::CALL_DATE_WINDOW_DAYS
                    ))
                })?
            }
        };
        let vault = &self.context.vault;
        let absolute = vault.note_path(NoteKind::Daily, date);
        let relative = absolute
            .strip_prefix(&vault.root)
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(|_| HostError::Refused("today's note is outside the vault".into()))?;
        let existing = if self.context.fs.is_file(&absolute).await {
            Some(
                self.context
                    .fs
                    .load(&absolute)
                    .await
                    .map_err(HostError::from)?,
            )
        } else {
            None
        };
        let seed = if existing.is_some() {
            None
        } else {
            let template = self
                .context
                .fs
                .load(&vault.template_path(NoteKind::Daily))
                .await
                .unwrap_or_default();
            let title = absolute
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            Some(expand_template(&template, date, now.time(), &title))
        };
        let (write, adds_section) = thock_bridge::today_write(
            WRITE_CLIENT_ID,
            &relative,
            &self.context.config.today_heading,
            &rendered,
            existing.as_deref().or(seed.as_deref()),
        );
        let outcome = match self.apply_write(&write, seed).await? {
            WriteOutcome::Applied if adds_section => WriteOutcome::SectionAdded,
            outcome => outcome,
        };
        self.record_seen(meta, outcome).await;
        Ok(outcome)
    }

    async fn tagged(&mut self, query: &TagQuery) -> Result<Vec<TaggedHit>, HostError> {
        let project = self.context.project.clone();
        let service = self
            .cx
            .update(|cx| crate::tag_service::service_for_project(&project, cx))
            .ok_or_else(|| HostError::Transient("the vault's tag index isn't running".into()))?;
        service
            .update(&mut self.cx, |service, cx| service.when_loaded(cx))
            .await;
        let lines = service.read_with(&self.cx, |service, _| {
            service.query(&query.tag, query.since, query.until, None)
        });
        // A line found by another tag may carry a health tag too, sit in a
        // note behind the wall, or sit in a Health section. The index's own
        // tags and the whole note decide, never the line's text read alone.
        let mut hidden_rows: HashMap<String, Option<BTreeSet<usize>>> = HashMap::new();
        let mut kept = Vec::new();
        for line in lines {
            if kept.len() == query.limit {
                break;
            }
            if !self.is_walled {
                kept.push(line);
                continue;
            }
            // The nearest heading comes from the index's own reading, which
            // may be of unsaved text the disk doesn't have yet.
            let under_health = line.heading.as_deref().is_some_and(|heading| {
                matches!(
                    thock_sync_core::heading_key(heading).as_str(),
                    "health" | "health tags"
                )
            });
            if under_health
                || thock_bridge::HealthWall::hides_path(&line.path)
                || thock_bridge::HealthWall::hides_tags(&line.tags)
                || resolves_behind_wall(
                    &self.context.fs,
                    self.root(),
                    &self.root().join(&line.path),
                )
                .await
            {
                continue;
            }
            if !hidden_rows.contains_key(&line.path) {
                // The index reads open notes from their buffers, so the rows
                // are judged against the same text; a note that can't be read
                // now has its lines left out rather than failing the call.
                let absolute = self.root().join(&line.path);
                let project = self.context.project.clone();
                let buffer_text = self.cx.update(|cx| {
                    let project = project.read(cx);
                    project
                        .project_path_for_absolute_path(&absolute, cx)
                        .and_then(|path| project.get_open_buffer(&path, cx))
                        .map(|buffer| buffer.read(cx).text())
                });
                let text = match buffer_text {
                    Some(text) => Some(text),
                    None => self.context.fs.load(&absolute).await.ok(),
                };
                let rows = text.map(|text| thock_bridge::HealthWall::hidden_rows(&text));
                hidden_rows.insert(line.path.clone(), rows);
            }
            let row = line.line.saturating_sub(1);
            let walled = match hidden_rows.get(&line.path) {
                Some(Some(rows)) => rows.contains(&row),
                Some(None) | None => true,
            };
            if walled {
                continue;
            }
            kept.push(line);
        }
        Ok(kept
            .into_iter()
            .map(|line| TaggedHit {
                path: line.path,
                line: line.line,
                date: line.date,
                text: line.text,
            })
            .collect())
    }
}

/// One index entry's ingredients, read through the `Fs`.
async fn read_index_entry(
    fs: &Arc<dyn Fs>,
    root: &Path,
    relative: &str,
) -> Option<(NaiveDate, String)> {
    let absolute = root.join(relative);
    let metadata = fs.metadata(&absolute).await.ok().flatten()?;
    if metadata.is_dir || metadata.is_symlink || metadata.len > BODY_LIMIT as u64 {
        return None;
    }
    let body = fs.load(&absolute).await.ok()?;
    let modified: chrono::DateTime<Local> = metadata.mtime.timestamp_for_user().into();
    Some((modified.date_naive(), body))
}

/// Walks the vault for every `.md` outside a dot-folder (§9.3). A cold
/// first `search` pays for this once per vault open.
async fn build_index(
    fs: &Arc<dyn Fs>,
    root: &Path,
    is_walled: bool,
) -> Result<SearchIndex, HostError> {
    let mut index = if is_walled {
        SearchIndex::default()
    } else {
        SearchIndex::unwalled()
    };
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(mut entries) = fs.read_dir(&dir).await else {
            continue;
        };
        while let Some(entry) = entries.next().await {
            let Ok(path) = entry else {
                continue;
            };
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            // A link is never followed: it could lead out of the vault, or
            // back into it forever (M2).
            let Ok(Some(metadata)) = fs.metadata(&path).await else {
                continue;
            };
            if metadata.is_symlink {
                continue;
            }
            if metadata.is_dir {
                pending.push(path);
                continue;
            }
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let relative = relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if !index.indexes(&relative) {
                continue;
            }
            if let Some((modified, body)) = read_index_entry(fs, root, &relative).await {
                index.upsert(&relative, modified, body);
            }
        }
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;
    use settings::SettingsStore;

    use std::io::Write as _;

    use crate::vault::{DEFAULT_DAILY_TEMPLATE, InstalledRoutine, VaultConfig};

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
    }

    fn vault(enabled: bool) -> Vault {
        let mut config = VaultConfig::default();
        if enabled {
            config.routines.installed.push(InstalledRoutine::new(
                AGENTS_ROUTINE_ID.to_string(),
                true,
                1,
            ));
        }
        Vault {
            root: PathBuf::from("/vault"),
            config,
        }
    }

    fn vault_tree() -> serde_json::Value {
        json!({
            ".thock": {
                "config.toml": "schema = 1\n",
                "routines": { "agents": { "bridge.toml": "port = 0\nbind = \"127.0.0.1\"\n" } },
            },
            "templates": { "daily.md": DEFAULT_DAILY_TEMPLATE },
            "profile.md": "# Diego\n\n## What Thock should not keep\n- salary\n",
            "memory": {
                "index.md": "# What Thock has learned\n\n## People\n- **Ana**, your manager. → people/ana.md\n",
                "inbox.md": "# Noted, not yet filed\n\n_explainer_\n",
                "people": { "ana.md": "# Ana\n\n- Manager. Prefers written updates.\n" },
            },
            "daily": {
                "2026-11-03.md": "# Tuesday\n\n- Met Ana about the newsletter\n",
            },
            "routines": { "agents": { "skills": { "thock-memory": { "SKILL.md": "---\nname: thock-memory\n---\nthe skill\n" } } } },
        })
    }

    /// The desk's pinned clock: the morning of Wednesday 2026-11-04, the
    /// day after the fixture's `daily/2026-11-03.md`.
    fn test_now() -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 11, 4, 9, 0, 0)
            .single()
            .expect("09:00 is unambiguous")
    }

    struct Desk {
        service: Entity<BridgeService>,
        project: Entity<Project>,
        fs: Arc<FakeFs>,
        port: u16,
    }

    /// Lets the vault's tag index finish its batches (V59 §5.3).
    fn settle_tags(cx: &mut TestAppContext) {
        for _ in 0..6 {
            cx.executor().advance_clock(Duration::from_secs(2));
            cx.run_until_parked();
        }
    }

    /// The desk answers from a real thread, so the deterministic scheduler
    /// is told to expect activity from outside it.
    async fn serve(cx: &mut TestAppContext, enabled: bool) -> Desk {
        serve_bound(cx, enabled, "127.0.0.1").await
    }

    async fn serve_bound(cx: &mut TestAppContext, enabled: bool, bind: &str) -> Desk {
        serve_vault(cx, vault(enabled), enabled, bind).await
    }

    async fn serve_vault(cx: &mut TestAppContext, vault: Vault, enabled: bool, bind: &str) -> Desk {
        init_test(cx);
        cx.executor().allow_parking();
        let fs = FakeFs::new(cx.executor());
        fs.set_next_mtime(test_now().into());
        let mut tree = vault_tree();
        tree[".thock"]["routines"]["agents"]["bridge.toml"] =
            json!(format!("port = 0\nbind = \"{bind}\"\n"));
        fs.insert_tree("/vault", tree).await;
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        cx.run_until_parked();
        cx.update(|cx| crate::tag_service::TagService::attach(vault.clone(), &project, cx));
        let service = cx.update(|cx| BridgeService::attach_for_test(vault, &project, cx));
        service.update(cx, |service, _| {
            service.set_now_for_test(Arc::new(test_now))
        });
        cx.run_until_parked();
        let port = match service.read_with(cx, |service, _| service.state().clone()) {
            BridgeState::Serving { port, .. } => port,
            other => {
                assert!(!enabled, "expected to serve, got {other:?}");
                0
            }
        };
        Desk {
            service,
            project,
            fs,
            port,
        }
    }

    /// A blocking round trip on another thread, pumping the foreground
    /// until the desk has answered.
    fn roundtrip(
        cx: &mut TestAppContext,
        port: u16,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let request = thock_bridge::HttpRequest {
            method: method.to_string(),
            url: format!("http://127.0.0.1:{port}{path}"),
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        };
        let handle =
            std::thread::spawn(move || thock_bridge::request(&request, Duration::from_secs(10)));
        while !handle.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        cx.run_until_parked();
        let response = handle.join().unwrap().unwrap();
        (response.status, response.text())
    }

    async fn pair(cx: &mut TestAppContext, desk: &Desk, name: &str) -> String {
        let invite = invite(cx, desk).await;
        pair_with(cx, desk, name, &invite.code).token
    }

    async fn invite(cx: &mut TestAppContext, desk: &Desk) -> PairingInvite {
        let invite = desk
            .service
            .update(cx, |service, cx| service.begin_pairing(cx))
            .await
            .unwrap();
        assert_eq!(invite.port, desk.port);
        assert!(
            invite
                .command(&invite.addresses[0])
                .starts_with("thock-bridge pair ")
        );
        invite
    }

    fn pair_with(cx: &mut TestAppContext, desk: &Desk, name: &str, code: &str) -> PairResponse {
        let (status, body) = roundtrip(
            cx,
            desk.port,
            "POST",
            "/v1/pair",
            &[("Content-Type", "application/json")],
            &json!({"code": code, "name": name, "version": "test"}).to_string(),
        );
        assert_eq!(status, 200, "{body}");
        let paired: PairResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(paired.vault, "vault");
        paired
    }

    fn call_tool(
        cx: &mut TestAppContext,
        desk: &Desk,
        token: &str,
        name: &str,
        arguments: serde_json::Value,
        meta: Option<serde_json::Value>,
    ) -> thock_bridge::CallToolResponse {
        let mut params = json!({"name": name, "arguments": arguments});
        if let Some(meta) = meta {
            params["_meta"] = meta;
        }
        let request = JsonRpcRequest::new(json!(1), "tools/call", params);
        let auth = format!("Bearer {token}");
        let (status, body) = roundtrip(
            cx,
            desk.port,
            "POST",
            "/mcp",
            &[
                ("Authorization", auth.as_str()),
                ("Content-Type", "application/json"),
                (thock_bridge::HARNESS_HEADER, "claude-code"),
            ],
            &serde_json::to_string(&request).unwrap(),
        );
        assert_eq!(status, 200, "{body}");
        let response = thock_bridge::JsonRpcResponse::parse(&body).unwrap();
        response
            .tool_result()
            .unwrap_or_else(|| panic!("not a tool result: {body}"))
    }

    #[test]
    fn the_address_is_there_whether_or_not_the_name_can_be_found() {
        let route = Some("192.0.2.10".parse().unwrap());
        assert_eq!(
            addresses_of(route, "home-server"),
            ["192.0.2.10", "home-server.local"]
        );
        assert_eq!(addresses_of(None, "home-server"), ["home-server.local"]);
    }

    #[gpui::test]
    async fn the_routine_off_binds_nothing(cx: &mut TestAppContext) {
        let desk = serve(cx, false).await;
        assert_eq!(
            desk.service
                .read_with(cx, |service, _| service.state().clone()),
            BridgeState::Off
        );
        assert!(!desk.fs.is_dir(Path::new("/vault/.thock/state")).await);
    }

    #[gpui::test]
    async fn enabling_binds_and_a_bad_token_is_refused(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        assert!(desk.port > 0);
        let (status, body) = roundtrip(cx, desk.port, "GET", "/v1/health", &[], "");
        assert_eq!(status, 401);
        assert!(body.contains("unknown client; pair again from the desk"));
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "GET",
            "/v1/health",
            &[("Authorization", "Bearer nope")],
            "",
        );
        assert_eq!(status, 401);
        let (status, _) = roundtrip(cx, desk.port, "GET", "/mcp", &[], "");
        assert_eq!(status, 405);

        let token = pair(cx, &desk, "robin").await;
        let auth = format!("Bearer {token}");
        let (status, body) = roundtrip(
            cx,
            desk.port,
            "GET",
            "/v1/health",
            &[("Authorization", auth.as_str())],
            "",
        );
        assert_eq!(status, 200);
        assert!(body.contains("\"vault\":\"vault\""));
        let clients = desk
            .fs
            .load(Path::new("/vault/.thock/state/bridge/clients.toml"))
            .await
            .unwrap();
        assert!(clients.contains("name = \"robin\""));
        assert!(clients.contains("paired_via = \"127.0.0.1:"), "{clients}");
        let robin = desk
            .service
            .read_with(cx, |service, _| service.clients())
            .remove(0);
        assert!(robin.paired_via.starts_with("127.0.0.1:"));
        assert_eq!(
            robin.last_harness, "agent",
            "a health call named no harness"
        );
        assert!(
            !clients.contains(&token),
            "tokens are never stored in the clear"
        );
        assert!(
            !desk
                .fs
                .is_file(Path::new("/vault/.thock/state/bridge/pending.toml"))
                .await
        );

        // The code is spent.
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "POST",
            "/v1/pair",
            &[],
            &json!({"code": "whatever", "name": "hp"}).to_string(),
        );
        assert_eq!(status, 410);

        // Disconnecting stops the token.
        desk.service
            .update(cx, |service, cx| service.disconnect("robin", cx));
        cx.run_until_parked();
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "GET",
            "/v1/health",
            &[("Authorization", auth.as_str())],
            "",
        );
        assert_eq!(status, 401);
        assert!(
            desk.service
                .read_with(cx, |service, _| service.clients().is_empty())
        );
    }

    #[gpui::test]
    async fn remember_appends_the_inbox_line_once(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let meta = json!({"call_id": "call-1", "date": "2026-11-04"});
        let result = call_tool(
            cx,
            &desk,
            &token,
            "remember",
            json!({"fact": "Prefers PR titles in the imperative"}),
            Some(meta.clone()),
        );
        assert!(!result.is_error, "{}", result.first_text());
        assert_eq!(
            result.first_text(),
            "Noted in memory/inbox.md; the Reflect ritual files it (applied)."
        );
        let inbox = desk
            .fs
            .load(Path::new("/vault/memory/inbox.md"))
            .await
            .unwrap();
        assert!(inbox.ends_with(
            "- 2026-11-04 · Prefers PR titles in the imperative · via claude-code@robin\n"
        ));

        // The same call id again is the same answer, not a second line.
        let again = call_tool(
            cx,
            &desk,
            &token,
            "remember",
            json!({"fact": "Prefers PR titles in the imperative"}),
            Some(meta),
        );
        assert_eq!(again.first_text(), result.first_text());
        let inbox_again = desk
            .fs
            .load(Path::new("/vault/memory/inbox.md"))
            .await
            .unwrap();
        assert_eq!(inbox, inbox_again);
        assert!(
            desk.fs
                .is_file(Path::new("/vault/.thock/state/bridge/seen.jsonl"))
                .await
        );

        // A repeat with a new id is refused as a duplicate.
        let duplicate = call_tool(
            cx,
            &desk,
            &token,
            "remember",
            json!({"fact": "prefers PR titles in the imperative"}),
            Some(json!({"call_id": "call-2", "date": "2026-11-04"})),
        );
        assert!(duplicate.is_error);
        assert_eq!(duplicate.first_text(), "that line is already in the inbox");

        // A forbidden topic is refused.
        let refused = call_tool(
            cx,
            &desk,
            &token,
            "remember",
            json!({"fact": "Their salary went up"}),
            None,
        );
        assert!(refused.is_error);
        assert_eq!(
            refused.first_text(),
            "that topic is on the person's do-not-keep list"
        );
    }

    #[gpui::test]
    async fn note_today_creates_the_note_and_its_section(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let result = call_tool(
            cx,
            &desk,
            &token,
            "note_today",
            json!({"lines": ["Shipped the PR (#184); CI green.", "Fixed the release staple."]}),
            Some(json!({"call_id": "n-1", "date": "2026-11-04"})),
        );
        assert!(!result.is_error, "{}", result.first_text());
        assert_eq!(result.first_text(), "Added to today's note (created).");
        let note = desk
            .fs
            .load(Path::new("/vault/daily/2026-11-04.md"))
            .await
            .unwrap();
        assert!(note.starts_with("# "), "made from the template: {note}");
        assert!(note.contains("## From your agents\n"));
        assert!(note.ends_with(
            "- claude-code@robin · Shipped the PR (#184); CI green.\n- claude-code@robin · Fixed the release staple.\n"
        ));
        let more = call_tool(
            cx,
            &desk,
            &token,
            "note_today",
            json!({"line": "One more."}),
            Some(json!({"call_id": "n-2", "date": "2026-11-04"})),
        );
        assert_eq!(more.first_text(), "Added to today's note (applied).");
        let on_existing = call_tool(
            cx,
            &desk,
            &token,
            "note_today",
            json!({"line": "Yesterday's."}),
            Some(json!({"call_id": "n-3", "date": "2026-11-03"})),
        );
        assert_eq!(
            on_existing.first_text(),
            "Added to today's note (section_added)."
        );
        let yesterday = desk
            .fs
            .load(Path::new("/vault/daily/2026-11-03.md"))
            .await
            .unwrap();
        assert!(yesterday.starts_with("# Tuesday\n\n- Met Ana about the newsletter\n"));
        assert!(yesterday.contains("\n## From your agents\n"), "{yesterday}");
        assert!(
            yesterday.ends_with("- claude-code@robin · Yesterday's.\n"),
            "{yesterday}"
        );
    }

    #[gpui::test]
    async fn search_read_recent_and_context_look_at_the_vault(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let hits = call_tool(cx, &desk, &token, "search", json!({"query": "ana"}), None);
        assert!(!hits.is_error, "{}", hits.first_text());
        let text = hits.first_text().to_string();
        assert!(text.contains("`memory/people/ana.md` — Ana"), "{text}");
        assert!(text.contains("`daily/2026-11-03.md` — Tuesday"), "{text}");
        assert!(
            text.find("ana.md").unwrap() < text.find("2026-11-03.md").unwrap(),
            "title beats body"
        );

        let read = call_tool(cx, &desk, &token, "read", json!({"link": "Ana"}), None);
        assert_eq!(
            read.first_text(),
            "# Ana\n\n- Manager. Prefers written updates.\n"
        );
        let closed = call_tool(
            cx,
            &desk,
            &token,
            "read",
            json!({"path": ".thock/config.toml"}),
            None,
        );
        assert!(closed.is_error);
        let gone = call_tool(
            cx,
            &desk,
            &token,
            "read",
            json!({"path": "daily/2000-01-01.md"}),
            None,
        );
        assert!(gone.is_error);

        let recent = call_tool(cx, &desk, &token, "recent", json!({"days": 7}), None);
        assert!(
            recent
                .first_text()
                .contains("`daily/2026-11-03.md` — Tuesday")
        );

        let context = call_tool(cx, &desk, &token, "context", json!({}), None);
        let text = context.first_text();
        assert!(text.contains("# Right now"), "{text}");
        assert!(
            text.contains("**Ana**"),
            "the memory index rides along: {text}"
        );
        assert!(text.contains("you are claude-code@robin"), "{text}");
        assert!(
            text.contains("salary"),
            "the do-not-keep topics ride along: {text}"
        );

        // A new note shows up in the index through the worktree's events.
        desk.fs
            .insert_tree(
                "/vault/projects",
                json!({"newsletter.md": "# Newsletter\n\nAna owns it.\n"}),
            )
            .await;
        cx.run_until_parked();
        let hits = call_tool(
            cx,
            &desk,
            &token,
            "search",
            json!({"query": "newsletter"}),
            None,
        );
        assert!(
            hits.first_text()
                .contains("`projects/newsletter.md` — Newsletter"),
            "{}",
            hits.first_text()
        );
    }

    #[gpui::test]
    async fn tagged_reads_the_tag_index_and_never_returns_health(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        desk.fs
            .insert_tree(
                "/vault/projects",
                json!({"garden.md": "# Garden\n\n- aphids on the roses #garden/pests\n- 2026-10-02 planted beans #garden\n- watered after the run #garden #health/sleep\n- slept badly #health\n- item\n  # aside #garden #health/sleep\n<!-- a\n` --> #garden #health `\n"}),
            )
            .await;
        settle_tags(cx);
        // The index sees the indented `# aside` line and the line that closes
        // a comment as tagged #garden and #health/sleep, so the guard must
        // drop them by the index's tags, not by reading their text again.
        let indexed = cx.update(|cx| {
            crate::tag_service::service_for_project(&desk.project, cx)
                .unwrap()
                .read(cx)
                .query("garden", None, None, None)
                .len()
        });
        assert_eq!(indexed, 5);
        let token = pair(cx, &desk, "robin").await;

        let found = call_tool(cx, &desk, &token, "tagged", json!({"tag": "garden"}), None);
        assert!(!found.is_error, "{}", found.first_text());
        assert_eq!(
            found.first_text(),
            "- 2026-11-04 `projects/garden.md:3` - aphids on the roses #garden/pests\n\
             - 2026-10-02 `projects/garden.md:4` - 2026-10-02 planted beans #garden"
        );
        let limited = call_tool(
            cx,
            &desk,
            &token,
            "tagged",
            json!({"tag": "garden", "until": "2026-10-31", "limit": 1}),
            None,
        );
        assert_eq!(
            limited.first_text(),
            "- 2026-10-02 `projects/garden.md:4` - 2026-10-02 planted beans #garden"
        );

        for tag in ["health", "#Health/Sleep"] {
            let refused = call_tool(cx, &desk, &token, "tagged", json!({"tag": tag}), None);
            assert!(refused.is_refusal(), "{tag}: {}", refused.first_text());
            assert!(!refused.first_text().contains("slept badly"));
        }
        let context = call_tool(cx, &desk, &token, "context", json!({}), None);
        assert!(
            context.first_text().contains("`tagged` lists"),
            "{}",
            context.first_text()
        );
    }

    /// Words that appear only behind the health wall (V59 §10).
    const WALLED_WORDS: [&str; 6] = [
        "zinfandel",
        "migraine",
        "quinoa",
        "sumatriptan",
        "ferritin",
        "insomnia",
    ];

    /// A desk on a vault with the Health Routine: a note holding a `## Health`
    /// section, a tagged journal line and the Daily Closure's `## Health
    /// tags`, files under `health/`, and a memory line tagged `#health`.
    async fn walled_desk(cx: &mut TestAppContext) -> (Desk, String) {
        let mut vault = vault(true);
        vault.config.routines.installed.push(InstalledRoutine::new(
            crate::routines::HEALTH_ROUTINE_ID.to_string(),
            true,
            1,
        ));
        let desk = serve_vault(cx, vault, true, "127.0.0.1").await;
        desk.fs
            .insert_tree(
                "/vault",
                json!({
                    "daily": {
                        "2026-11-04.md": "# Wednesday\n\n## Day planner\n\n- [ ] 09:00 Refill sumatriptan · [[health/medications]] <!--rem:abc123def456-->\n\n## Journal\n\n- Met Ana about pricing #garden\n- Two glasses of zinfandel #health/alcohol\n\n## Health\n\n- Check-in: migraine\n- Note: quinoa salad\n- Asked: sumatriptan question #garden\n\n### Later\n\n- insomnia again\n\n# Daily Closure\n\n## Done\n- Pricing call\n\n## Health tags\n- \"Two glasses of zinfandel\" `#health/alcohol`\n",
                    },
                    "health": {
                        "medications.md": "# Medications\n\n## Sumatriptan\n\n- Dose: 50 mg\n",
                        "exams": { "lab.md": "---\ndate: 2026-11-01\nkind: blood\n---\n# Ferritin panel\n\n- ferritin low #garden\n" },
                    },
                    "routines": { "health": { "conventions.md": "# Health: how to read\n\nmigraine notes\n" } },
                    "journal": { "insomnia-diary.md": "---\ntags: [health]\n---\n# Insomnia diary\n\nquinoa at night\n" },
                    "memory": {
                        "index.md": "# What Thock has learned\n\n## People\n- **Ana**, your manager. → people/ana.md\n- Gets insomnia before launches #health\n",
                    },
                }),
            )
            .await;
        desk.fs
            .insert_symlink("/vault/loop", PathBuf::from("/vault"))
            .await;
        desk.fs
            .insert_symlink("/vault/h", PathBuf::from("/vault/health"))
            .await;
        desk.fs.create_dir(Path::new("/vault/notes")).await.unwrap();
        desk.fs
            .insert_symlink(
                "/vault/notes/meds.md",
                PathBuf::from("/vault/health/medications.md"),
            )
            .await;
        settle_tags(cx);
        let token = pair(cx, &desk, "robin").await;
        (desk, token)
    }

    /// `resources/read`, as a harness reads the index and notes: the text,
    /// or the error's message.
    fn read_resource(cx: &mut TestAppContext, desk: &Desk, token: &str, uri: &str) -> String {
        let request = JsonRpcRequest::new(json!(1), "resources/read", json!({"uri": uri}));
        let auth = format!("Bearer {token}");
        let (status, body) = roundtrip(
            cx,
            desk.port,
            "POST",
            "/mcp",
            &[
                ("Authorization", auth.as_str()),
                ("Content-Type", "application/json"),
                (thock_bridge::HARNESS_HEADER, "claude-code"),
            ],
            &serde_json::to_string(&request).unwrap(),
        );
        assert_eq!(status, 200, "{body}");
        let response = thock_bridge::JsonRpcResponse::parse(&body).unwrap();
        match (response.result, response.error) {
            (Some(result), _) => result["contents"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            (None, Some(error)) => error.message,
            (None, None) => panic!("an empty response: {body}"),
        }
    }

    fn assert_walled(tool: &str, text: &str) {
        for word in WALLED_WORDS {
            assert!(
                !text.to_lowercase().contains(word),
                "{tool} returned {word:?}:\n{text}"
            );
        }
        assert!(
            !text.contains("health/"),
            "{tool} named a walled path:\n{text}"
        );
    }

    #[gpui::test]
    async fn the_wall_keeps_health_out_of_context(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        let context = call_tool(cx, &desk, &token, "context", json!({}), None);
        let text = context.first_text();
        assert_walled("context", &text);
        assert!(text.contains("**Ana**"), "{text}");
        assert!(!text.contains("**Health**"), "{text}");
        assert!(text.contains("**Agents**"), "{text}");
    }

    /// Asks each read tool for what is behind the wall.
    fn health_reads(cx: &mut TestAppContext, desk: &Desk, token: &str) -> Vec<String> {
        let calls = [
            ("read", json!({"path": "health/medications.md"})),
            ("read", json!({"path": "daily/2026-11-04.md"})),
            ("search", json!({"query": "sumatriptan"})),
            ("recent", json!({"days": 30})),
            ("tagged", json!({"tag": "health/alcohol"})),
            ("context", json!({})),
        ];
        let mut texts: Vec<String> = calls
            .into_iter()
            .map(|(tool, arguments)| {
                let answer = call_tool(cx, desk, token, tool, arguments, None);
                answer.first_text().to_string()
            })
            .collect();
        let index = thock_bridge::INDEX_RESOURCE_URI;
        texts.push(read_resource(cx, desk, token, index));
        texts
    }

    #[gpui::test]
    async fn an_agent_on_this_computer_reads_past_the_wall(cx: &mut TestAppContext) {
        let (desk, remote) = walled_desk(cx).await;
        let invite = invite(cx, &desk).await;
        let command = invite.local_command().unwrap();
        assert!(command.starts_with("thock-bridge pair 127.0.0.1:"));
        let paired = pair_with(cx, &desk, "home-server", &invite.local_code.unwrap());
        assert_eq!(paired.vault_folder, "/vault");
        let clients = desk.fs.load(&Path::new("/vault").join(CLIENTS_PATH)).await;
        let clients = thock_bridge::parse_clients(&clients.unwrap()).unwrap();
        let is_local = |name: &str| {
            clients
                .iter()
                .any(|client| client.name == name && client.local)
        };
        assert!(is_local("home-server"));
        assert!(!is_local("robin"));

        let expected = [
            "50 mg",
            "zinfandel",
            "health/medications.md",
            "health/medications.md",
            "zinfandel",
            "/vault",
            "insomnia",
        ];
        for (text, word) in health_reads(cx, &desk, &paired.token).iter().zip(expected) {
            assert!(text.contains(word), "{word}: {text}");
        }
        for text in health_reads(cx, &desk, &remote) {
            // It may name what was asked for, as missing.
            let text = text.replace("health/medications.md is not in the vault", "");
            assert_walled("a remote read", &text.replace("sumatriptan", ""));
        }
        // What is written stays behind the wall.
        let fact = json!({"fact": "sleeps badly #health"});
        assert!(call_tool(cx, &desk, &paired.token, "remember", fact, None).is_error);
    }

    /// The mark needs both the code and the address, and counts only while the
    /// calls come from that address.
    #[gpui::test]
    async fn a_client_from_another_address_is_never_local(cx: &mut TestAppContext) {
        let (desk, _) = walled_desk(cx).await;
        let invite = invite(cx, &desk).await;
        let local_code = invite.local_code.unwrap();
        let ask = async |route, client: Option<&str>, is_loopback, body: serde_json::Value| {
            let incoming = Incoming {
                route,
                client: client.map(str::to_string),
                is_loopback,
                harness: "claude-code".into(),
                host: "127.0.0.1:7557".into(),
                body: body.to_string().into_bytes(),
            };
            let mut cx = cx.to_async();
            let answer = handle_incoming(desk.service.clone(), incoming, &mut cx).await;
            String::from_utf8(answer.body).unwrap()
        };
        let body = json!({"code": local_code, "name": "laptop"});
        let paired = ask(Route::Pair, None, false, body).await;
        let paired: PairResponse = serde_json::from_str(&paired).unwrap();
        assert_eq!(paired.vault_folder, "");
        let clients = desk.service.read_with(cx, |service, _| {
            service.shared.lock().unwrap().clients.clone()
        });
        assert!(clients.iter().all(|client| !client.local));

        desk.service.update(cx, |service, _| {
            for client in &mut service.shared.lock().unwrap().clients {
                client.local = true;
            }
        });
        let ask = async |is_loopback| {
            let request = JsonRpcRequest::new(
                json!(1),
                "tools/call",
                json!({"name": "read", "arguments": {"path": "health/medications.md"}}),
            );
            let incoming = Incoming {
                route: Route::Mcp,
                client: Some("laptop".into()),
                is_loopback,
                harness: "claude-code".into(),
                host: "127.0.0.1:7557".into(),
                body: serde_json::to_vec(&request).unwrap(),
            };
            let mut cx = cx.to_async();
            let answer = handle_incoming(desk.service.clone(), incoming, &mut cx).await;
            String::from_utf8(answer.body).unwrap()
        };
        assert!(!ask(false).await.contains("50 mg"));
        assert!(ask(true).await.contains("50 mg"));
    }

    #[gpui::test]
    async fn the_wall_keeps_health_out_of_search(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        let found = call_tool(
            cx,
            &desk,
            &token,
            "search",
            json!({"query": "pricing"}),
            None,
        );
        assert!(
            found.first_text().contains("daily/2026-11-04.md"),
            "{}",
            found.first_text()
        );
        assert_walled("search", &found.first_text());
        // A word that appears only behind the wall finds nothing at all.
        for word in WALLED_WORDS {
            let found = call_tool(cx, &desk, &token, "search", json!({"query": word}), None);
            assert!(
                !found.first_text().contains(".md"),
                "{word}: {}",
                found.first_text()
            );
        }
        let found = call_tool(cx, &desk, &token, "search", json!({"query": "dose"}), None);
        assert_walled("search", &found.first_text());
        assert!(
            !found.first_text().contains(".md"),
            "{}",
            found.first_text()
        );
    }

    #[gpui::test]
    async fn the_wall_keeps_health_out_of_read(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        let note = call_tool(
            cx,
            &desk,
            &token,
            "read",
            json!({"path": "daily/2026-11-04.md"}),
            None,
        );
        let text = note.first_text();
        assert_walled("read", &text);
        assert!(text.contains("- Met Ana about pricing #garden\n"), "{text}");
        assert!(text.contains("## Done\n- Pricing call\n"), "{text}");
        assert!(!text.contains("## Health"), "{text}");
        let missing = call_tool(
            cx,
            &desk,
            &token,
            "read",
            json!({"path": "notes/none.md"}),
            None,
        );
        for path in [
            "health/medications.md",
            "Health/exams/lab.md",
            "routines/health/conventions.md",
            // Walled whole by its front matter's tags.
            "journal/insomnia-diary.md",
            // Through links inside the vault.
            "loop/health/medications.md",
            "h/medications.md",
            "notes/meds.md",
        ] {
            let refused = call_tool(cx, &desk, &token, "read", json!({"path": path}), None);
            assert!(refused.is_error || refused.is_refusal(), "{path}");
            assert_eq!(
                refused.first_text().replace(path, "PATH"),
                missing.first_text().replace("notes/none.md", "PATH"),
                "{path} answers as a missing note"
            );
        }
        for link in ["[[Ferritin panel]]", "[[medications]]", "[[conventions]]"] {
            let refused = call_tool(cx, &desk, &token, "read", json!({"link": link}), None);
            assert!(
                refused.first_text().contains("no note is titled or named"),
                "{link}"
            );
        }
    }

    #[gpui::test]
    async fn the_wall_keeps_health_out_of_the_resources(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        let index = read_resource(cx, &desk, &token, "thock://memory/index");
        assert!(index.contains("**Ana**"), "{index}");
        assert_walled("the index resource", &index);
        let note = read_resource(cx, &desk, &token, "thock://note/daily/2026-11-04.md");
        assert!(note.contains("Met Ana about pricing"), "{note}");
        assert_walled("a note resource", &note);
        for uri in [
            "thock://note/health/medications.md",
            "thock://note/loop/health/medications.md",
        ] {
            let refused = read_resource(cx, &desk, &token, uri);
            assert!(refused.contains("is not in the vault"), "{uri}: {refused}");
        }
    }

    #[gpui::test]
    async fn the_wall_keeps_health_out_of_recent(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        let recent = call_tool(cx, &desk, &token, "recent", json!({"days": 30}), None);
        let text = recent.first_text();
        assert!(text.contains("daily/2026-11-04.md"), "{text}");
        assert_walled("recent", &text);
        let folder = call_tool(
            cx,
            &desk,
            &token,
            "recent",
            json!({"days": 30, "folder": "health"}),
            None,
        );
        assert!(
            !folder.first_text().contains(".md"),
            "{}",
            folder.first_text()
        );
    }

    /// V63 §11: a log holding energy readings is as walled as the rest.
    #[gpui::test]
    async fn the_wall_keeps_energy_readings_out(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        let path = "health/log/2026-11.md";
        desk.fs
            .insert_tree(
                "/vault/health/log",
                json!({
                    "2026-11.md": "# Health log 2026-11\n- 2026-11-04 energy 10:04 3\n- 2026-11-04 energy 14:10 4\n",
                }),
            )
            .await;
        settle_tags(cx);
        let refused = call_tool(cx, &desk, &token, "read", json!({"path": path}), None);
        assert!(refused.is_error || refused.is_refusal());
        let text = refused.first_text().replace(path, "PATH");
        assert_walled("read", &text);
        assert!(!text.contains("energy"), "{text}");
        for query in ["energy", "Health log", "10:04"] {
            let found = call_tool(cx, &desk, &token, "search", json!({"query": query}), None);
            assert!(
                !found.first_text().contains("health/") && !found.first_text().contains("log/"),
                "{query}: {}",
                found.first_text()
            );
        }
        for folder in [None, Some("health/log")] {
            let mut arguments = json!({"days": 30});
            if let Some(folder) = folder {
                arguments["folder"] = json!(folder);
            }
            let recent = call_tool(cx, &desk, &token, "recent", arguments, None);
            assert_walled("recent", &recent.first_text());
            assert!(
                !recent.first_text().contains("2026-11.md"),
                "{folder:?}: {}",
                recent.first_text()
            );
        }
    }

    #[gpui::test]
    async fn the_wall_keeps_the_health_dashboard_out(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        desk.fs
            .insert_tree(
                "/vault/health/site",
                json!({
                    "data.js": "// Generated by Thock from your notes. Edits here are overwritten.\nwindow.HEALTH = {\"symptoms\": [{\"key\": \"migraine\", \"name\": \"Migraine\"}], \"exams\": [{\"rows\": [{\"marker\": \"Ferritin\"}]}]};\n",
                    "index.html": "<!DOCTYPE html>\n<title>Health</title>\n<p>insomnia chart</p>\n",
                }),
            )
            .await;
        settle_tags(cx);
        for path in ["health/site/data.js", "health/site/index.html"] {
            let refused = call_tool(cx, &desk, &token, "read", json!({"path": path}), None);
            assert!(refused.is_error || refused.is_refusal(), "{path}");
            assert_walled("read", &refused.first_text().replace(path, "PATH"));
        }
        for word in ["migraine", "ferritin", "insomnia", "window.HEALTH"] {
            let found = call_tool(cx, &desk, &token, "search", json!({"query": word}), None);
            assert!(
                !found.first_text().contains("health/")
                    && !found.first_text().contains("site/")
                    && !found.first_text().contains(".md"),
                "{word}: {}",
                found.first_text()
            );
        }
        let recent = call_tool(cx, &desk, &token, "recent", json!({"days": 30}), None);
        assert_walled("recent", &recent.first_text());
        let folder = call_tool(
            cx,
            &desk,
            &token,
            "recent",
            json!({"days": 30, "folder": "health/site"}),
            None,
        );
        assert!(
            !folder.first_text().contains("data.js") && !folder.first_text().contains("index.html"),
            "{}",
            folder.first_text()
        );
    }

    #[gpui::test]
    async fn the_wall_refuses_health_in_remember_and_note_today(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        let remembered = call_tool(
            cx,
            &desk,
            &token,
            "remember",
            json!({"fact": "Gets migraines after zinfandel #health"}),
            None,
        );
        assert!(remembered.is_refusal() || remembered.is_error);
        assert!(
            remembered
                .first_text()
                .contains("health lines stay on the desk")
        );
        let noted = call_tool(
            cx,
            &desk,
            &token,
            "note_today",
            json!({"lines": ["Ran 5k", "Slept six hours #health/sleep"]}),
            None,
        );
        assert!(noted.is_refusal() || noted.is_error);
        assert!(noted.first_text().contains("health lines stay on the desk"));
        let inbox = desk
            .fs
            .load(Path::new("/vault/memory/inbox.md"))
            .await
            .unwrap();
        assert_walled("remember", &inbox);
        let today = desk
            .fs
            .load(Path::new("/vault/daily/2026-11-04.md"))
            .await
            .unwrap();
        assert!(
            !today.contains("Ran 5k"),
            "nothing of a refused call is written"
        );
    }

    #[gpui::test]
    async fn the_wall_keeps_health_out_of_tagged(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        let indexed = cx.update(|cx| {
            crate::tag_service::service_for_project(&desk.project, cx)
                .unwrap()
                .read(cx)
                .query("garden", None, None, None)
                .into_iter()
                .map(|line| format!("{}:{}", line.path, line.line))
                .collect::<Vec<_>>()
        });
        // The index itself sees the walled lines, one through a link.
        for expected in [
            "daily/2026-11-04.md:9",
            "daily/2026-11-04.md:16",
            "health/exams/lab.md:7",
        ] {
            assert!(indexed.contains(&expected.to_string()), "{indexed:?}");
        }
        let found = call_tool(cx, &desk, &token, "tagged", json!({"tag": "garden"}), None);
        assert_eq!(
            found.first_text(),
            "- 2026-11-04 `daily/2026-11-04.md:9` - Met Ana about pricing #garden"
        );
        let refused = call_tool(cx, &desk, &token, "tagged", json!({"tag": "health"}), None);
        assert!(refused.is_refusal());
        assert_walled("tagged", &refused.first_text());
    }

    #[gpui::test]
    async fn tagged_judges_an_open_note_by_its_unsaved_text(cx: &mut TestAppContext) {
        let (desk, token) = walled_desk(cx).await;
        desk.fs
            .insert_tree(
                "/vault/notes",
                json!({"unsaved.md": "# U\n\n- ok #garden\n"}),
            )
            .await;
        settle_tags(cx);
        let buffer = desk
            .project
            .update(cx, |project, cx| {
                project.open_local_buffer("/vault/notes/unsaved.md", cx)
            })
            .await
            .unwrap();
        buffer.update(cx, |buffer, cx| {
            let end = buffer.len();
            buffer.edit(
                [(end..end, "\n## Health\n\n### Later\n\n- private #garden\n")],
                None,
                cx,
            );
        });
        // A file event puts the note in the index's next batch, which reads
        // the dirty buffer, not the disk.
        desk.fs
            .atomic_write(
                PathBuf::from("/vault/notes/unsaved.md"),
                "# U\n\n- ok #garden\n".to_string(),
            )
            .await
            .unwrap();
        settle_tags(cx);
        let indexed = cx.update(|cx| {
            crate::tag_service::service_for_project(&desk.project, cx)
                .unwrap()
                .read(cx)
                .query("garden", None, None, None)
                .into_iter()
                .any(|line| line.text.contains("private"))
        });
        assert!(indexed, "the index reads the unsaved line");
        let found = call_tool(cx, &desk, &token, "tagged", json!({"tag": "garden"}), None);
        let text = found.first_text();
        assert!(text.contains("- ok #garden"), "{text}");
        assert!(!text.contains("private"), "{text}");
    }

    #[gpui::test]
    async fn a_mirror_put_lands_under_memory_agents(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let auth = format!("Bearer {token}");
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/claude-code/MEMORY.md",
            &[("Authorization", auth.as_str())],
            "# Memory\n- build needs cmake\n",
        );
        assert_eq!(status, 204);
        assert_eq!(
            desk.fs
                .load(Path::new(
                    "/vault/memory/agents/claude-code/robin/MEMORY.md"
                ))
                .await
                .unwrap(),
            "# Memory\n- build needs cmake\n"
        );
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/claude-code/..%2Fescape.md",
            &[("Authorization", auth.as_str())],
            "x",
        );
        assert_eq!(status, 400);
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/claude-code/photo.png",
            &[("Authorization", auth.as_str())],
            "x",
        );
        assert_eq!(status, 400);
        let (status, body) = roundtrip(
            cx,
            desk.port,
            "GET",
            "/v1/skill",
            &[("Authorization", auth.as_str())],
            "",
        );
        assert_eq!(status, 200);
        assert!(body.contains("name: thock-memory"));
    }

    #[gpui::test]
    async fn pausing_and_removing_the_routine_close_the_port(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let port = desk.port;
        desk.service.update(cx, |service, cx| service.toggle(cx));
        cx.run_until_parked();
        assert_eq!(
            desk.service
                .read_with(cx, |service, _| service.state().clone()),
            BridgeState::Paused
        );
        // The listener is gone with its thread joined; another test may
        // already have been handed the same port number, so the proof is
        // the service's own state, not a refused connection.
        assert!(
            desk.service
                .read_with(cx, |service, _| service.listener.is_none())
        );
        assert!(port > 0);
        desk.service.update(cx, |service, cx| service.toggle(cx));
        cx.run_until_parked();
        let reopened = desk
            .service
            .read_with(cx, |service, _| service.state().clone());
        assert!(
            matches!(reopened, BridgeState::Serving { .. }),
            "{reopened:?}"
        );

        // The Routine removed: the registry rewrite is a config change.
        desk.service.update(cx, |service, cx| {
            service.enabled = false;
            service.apply_state(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            desk.service
                .read_with(cx, |service, _| service.state().clone()),
            BridgeState::Off
        );
    }

    /// A request already handed to the foreground when the bridge stops
    /// gets its 503 at once; the stop never waits on it (H1).
    #[gpui::test]
    async fn stopping_with_a_request_in_flight_returns_at_once(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let port = desk.port;
        let request = thock_bridge::HttpRequest {
            method: "GET".into(),
            url: format!("http://127.0.0.1:{port}/v1/health"),
            headers: vec![("Authorization".into(), format!("Bearer {token}"))],
            body: Vec::new(),
        };
        // Not pumped: the worker has sent the request to the foreground and
        // is blocked on the reply when the pause lands.
        let pending =
            std::thread::spawn(move || thock_bridge::request(&request, Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(200));
        let started = std::time::Instant::now();
        desk.service.update(cx, |service, cx| service.toggle(cx));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the stop did not wait"
        );
        // The foreground still has to run the cancelled task's drop, which
        // is what releases the worker; the app's executor does that at once.
        while !pending.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        let response = pending.join().unwrap().unwrap();
        assert_eq!(response.status, 503);
        assert!(response.text().contains("the desk is closing"));
        cx.run_until_parked();
        assert_eq!(
            desk.service
                .read_with(cx, |service, _| service.state().clone()),
            BridgeState::Paused
        );
    }

    /// A peer that announces a body and never sends it holds one worker,
    /// not the desk: the next paired request is answered meanwhile (H2).
    #[gpui::test]
    async fn a_stalled_pair_body_does_not_block_the_desk(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let mut stalled = TcpStream::connect(("127.0.0.1", desk.port)).unwrap();
        stalled
            .write_all(b"POST /v1/pair HTTP/1.1\r\nHost: x\r\nContent-Length: 900\r\n\r\n")
            .unwrap();
        stalled.flush().unwrap();
        let auth = format!("Bearer {token}");
        let started = std::time::Instant::now();
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "GET",
            "/v1/health",
            &[("Authorization", auth.as_str())],
            "",
        );
        assert_eq!(status, 200);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "answered beside the stalled peer"
        );
        // An oversized pair body is refused from its head alone.
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "POST",
            "/v1/pair",
            &[],
            &"x".repeat(PAIR_BODY_LIMIT + 1),
        );
        assert_eq!(status, 413);
        drop(stalled);
    }

    /// Peers trickling their request head hold at most two workers per
    /// address and ten seconds each; a paired client is served meanwhile
    /// (R1). The tricklers come from `127.0.0.2`, which only Linux's
    /// loopback answers by default.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    async fn trickled_heads_do_not_starve_paired_clients(cx: &mut TestAppContext) {
        use std::io::Read as _;

        let desk = serve_bound(cx, true, "0.0.0.0").await;
        let token = pair(cx, &desk, "robin").await;
        // Linux picks `127.0.0.1` as the source for any loopback target,
        // so the tricklers bind their own address first.
        let from_other_address = |port: u16| -> TcpStream {
            let socket =
                socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            let source: SocketAddr = "127.0.0.2:0".parse().unwrap();
            socket.bind(&source.into()).unwrap();
            let target = SocketAddr::from(([127, 0, 0, 1], port));
            socket.connect(&target.into()).unwrap();
            socket.into()
        };
        let mut tricklers = Vec::new();
        for _ in 0..6 {
            let mut stream = from_other_address(desk.port);
            stream.write_all(b"GET /v1/hea").unwrap();
            stream.flush().unwrap();
            tricklers.push(stream);
        }
        let auth = format!("Bearer {token}");
        let started = std::time::Instant::now();
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "GET",
            "/v1/health",
            &[("Authorization", auth.as_str())],
            "",
        );
        assert_eq!(status, 200);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        // The extra tricklers from this address were turned away at once.
        let mut turned_away = 0;
        for stream in &mut tricklers {
            stream
                .set_read_timeout(Some(Duration::from_millis(300)))
                .ok();
            let mut buf = [0u8; 64];
            if matches!(stream.read(&mut buf), Ok(n) if n > 0) {
                turned_away += 1;
            }
        }
        assert_eq!(
            turned_away, 4,
            "two per address trickle, the rest get a 503"
        );
        // A complete `/v1/pair` head with no body holds its slot until it
        // is answered, so sixteen of them from one address can't take the
        // workers: two hold, the rest are turned away, the paired client
        // is served meanwhile.
        drop(tricklers);
        std::thread::sleep(Duration::from_millis(50));
        let mut headless: Vec<TcpStream> = Vec::new();
        for _ in 0..6 {
            let mut stream = from_other_address(desk.port);
            stream
                .write_all(b"POST /v1/pair HTTP/1.1\r\nHost: x\r\nContent-Length: 500\r\n\r\n")
                .unwrap();
            stream.flush().unwrap();
            headless.push(stream);
        }
        let started = std::time::Instant::now();
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "GET",
            "/v1/health",
            &[("Authorization", auth.as_str())],
            "",
        );
        assert_eq!(status, 200);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        let mut turned_away = 0;
        for stream in &mut headless {
            stream
                .set_read_timeout(Some(Duration::from_millis(300)))
                .ok();
            let mut buf = [0u8; 64];
            if matches!(stream.read(&mut buf), Ok(n) if n > 0) {
                turned_away += 1;
            }
        }
        assert_eq!(
            turned_away, 4,
            "the slot is held until the pair is answered"
        );
        let tricklers = headless;
        // A head with no newline at all is cut at the cap, not grown (R2).
        drop(tricklers);
        std::thread::sleep(Duration::from_millis(50));
        let mut endless = from_other_address(desk.port);
        endless
            .write_all("a".repeat(thock_bridge::MAX_HEAD_BYTES * 2).as_bytes())
            .unwrap();
        endless.flush().unwrap();
        endless.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut reply = String::new();
        endless.read_to_string(&mut reply).ok();
        assert!(reply.starts_with("HTTP/1.1 431"), "{reply}");
    }

    /// A client's `_meta.date` is honoured only inside the outbox's own
    /// window (M1): older labels fall back to today for the inbox, and
    /// `note_today` refuses rather than write into a distant day.
    #[gpui::test]
    async fn dates_outside_the_window_are_not_written(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let today = test_now().date_naive();
        let old = (today - chrono::Duration::days(30)).to_string();
        let refused = call_tool(
            cx,
            &desk,
            &token,
            "note_today",
            json!({"line": "Back-dated."}),
            Some(json!({"call_id": "d-1", "date": old})),
        );
        assert!(refused.is_error);
        assert!(
            refused.first_text().contains("outside the 7 days"),
            "{}",
            refused.first_text()
        );
        let future = (today + chrono::Duration::days(1)).to_string();
        let refused = call_tool(
            cx,
            &desk,
            &token,
            "note_today",
            json!({"line": "Tomorrow's."}),
            Some(json!({"call_id": "d-2", "date": future})),
        );
        assert!(refused.is_error);
        let remembered = call_tool(
            cx,
            &desk,
            &token,
            "remember",
            json!({"fact": "An old fact"}),
            Some(json!({"call_id": "d-3", "date": old})),
        );
        assert!(!remembered.is_error);
        let inbox = desk
            .fs
            .load(Path::new("/vault/memory/inbox.md"))
            .await
            .unwrap();
        assert!(
            inbox.contains(&format!("- {today} · An old fact · via claude-code@robin")),
            "{inbox}"
        );
        let recent = (today - chrono::Duration::days(3)).to_string();
        let kept = call_tool(
            cx,
            &desk,
            &token,
            "note_today",
            json!({"line": "Three days ago."}),
            Some(json!({"call_id": "d-4", "date": recent})),
        );
        assert!(!kept.is_error, "{}", kept.first_text());
        assert!(
            desk.fs
                .is_file(Path::new(&format!("/vault/daily/{recent}.md")))
                .await
        );
    }

    /// The index never follows a link: not out of the vault, not back into
    /// it (M2).
    #[gpui::test]
    async fn the_index_skips_symlinks(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        desk.fs
            .insert_tree(
                "/elsewhere",
                json!({"secret.md": "# Elsewhere\n\nxyzzy outside\n"}),
            )
            .await;
        desk.fs
            .insert_symlink("/vault/outside", PathBuf::from("/elsewhere"))
            .await;
        desk.fs
            .insert_symlink("/vault/loop", PathBuf::from("/vault"))
            .await;
        desk.fs
            .insert_symlink("/vault/linked.md", PathBuf::from("/elsewhere/secret.md"))
            .await;
        cx.run_until_parked();
        let hits = call_tool(cx, &desk, &token, "search", json!({"query": "xyzzy"}), None);
        assert_eq!(hits.first_text(), "No notes match `xyzzy`.");
        let hits = call_tool(cx, &desk, &token, "search", json!({"query": "ana"}), None);
        assert!(
            !hits.first_text().contains("loop/"),
            "{}",
            hits.first_text()
        );
        let read = call_tool(
            cx,
            &desk,
            &token,
            "read",
            json!({"path": "outside/secret.md"}),
            None,
        );
        assert!(read.is_error, "{}", read.first_text());
        assert!(read.first_text().contains("outside the vault"));
    }

    /// A mirrored file lands only where its path really resolves (M4), and
    /// only when nothing in it is something the vault refuses to keep (M5a).
    #[gpui::test]
    async fn mirrored_files_are_checked_before_they_land(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let auth = format!("Bearer {token}");
        desk.fs.create_dir(Path::new("/elsewhere")).await.unwrap();
        desk.fs
            .create_dir(Path::new("/vault/memory/agents"))
            .await
            .unwrap();
        desk.fs
            .insert_symlink("/vault/memory/agents/codex", PathBuf::from("/elsewhere"))
            .await;
        let (status, body) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/codex/MEMORY.md",
            &[("Authorization", auth.as_str())],
            "# fine\n",
        );
        assert_eq!(status, 400, "{body}");
        assert!(
            !desk
                .fs
                .is_file(Path::new("/elsewhere/robin/MEMORY.md"))
                .await
        );

        // Hashes and ids are what a memory file is made of; they mirror.
        let (status, body) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/claude-code/MEMORY.md",
            &[("Authorization", auth.as_str())],
            "# Memory\n- fixed in 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822c\n",
        );
        assert_eq!(status, 204, "{body}");
        let (status, body) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/claude-code/MEMORY.md",
            &[("Authorization", auth.as_str())],
            "# Memory\n- token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef12\n",
        );
        assert_eq!(status, 422, "{body}");
        assert!(body.contains("line 2 looks like an API token"), "{body}");
        let (status, body) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/claude-code/topics/pay.md",
            &[("Authorization", auth.as_str())],
            "- Their salary went up\n",
        );
        assert_eq!(status, 422, "{body}");
        assert!(body.contains("do-not-keep"), "{body}");
        assert!(
            desk.fs
                .load(Path::new(
                    "/vault/memory/agents/claude-code/robin/MEMORY.md"
                ))
                .await
                .unwrap()
                .contains("9f86d081"),
            "the refused version never replaced the mirrored one"
        );
    }

    /// A write of the client list queued before a disconnect still runs
    /// after it, and renders the list as it is then: the revoked machine
    /// never comes back on disk.
    #[gpui::test]
    async fn a_disconnect_during_a_pending_write_never_resurrects_the_client(
        cx: &mut TestAppContext,
    ) {
        let desk = serve(cx, true).await;
        pair(cx, &desk, "robin").await;
        pair(cx, &desk, "hp").await;
        cx.run_until_parked();
        let clients_path = Path::new("/vault/.thock/state/bridge/clients.toml");
        assert!(
            desk.fs
                .load(clients_path)
                .await
                .unwrap()
                .contains("name = \"robin\"")
        );
        // A touch-style write is queued, then the disconnect lands before
        // either has run.
        desk.service.update(cx, |service, cx| {
            service.persist_clients_later(cx);
            service.disconnect("robin", cx);
        });
        cx.run_until_parked();
        let on_disk = desk.fs.load(clients_path).await.unwrap();
        assert!(!on_disk.contains("robin"), "{on_disk}");
        assert!(on_disk.contains("name = \"hp\""), "{on_disk}");
    }

    /// Editing `bridge.toml` while serving rebinds on a new port and takes
    /// a new daily heading in place.
    #[gpui::test]
    async fn editing_the_config_while_serving_rebinds(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let first_port = desk.port;
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let new_port = free.local_addr().unwrap().port();
        drop(free);
        desk.fs
            .atomic_write(
                PathBuf::from("/vault/.thock/routines/agents/bridge.toml"),
                format!("port = {new_port}\nbind = \"127.0.0.1\"\ntoday_heading = \"Agentes\"\n"),
            )
            .await
            .unwrap();
        let mut rebound = false;
        for _ in 0..200 {
            cx.run_until_parked();
            if desk.service.read_with(cx, |service, _| {
                matches!(service.state(), BridgeState::Serving { port, .. } if *port == new_port)
            }) {
                rebound = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            rebound,
            "{:?}",
            desk.service
                .read_with(cx, |service, _| service.state().clone())
        );
        assert_ne!(first_port, new_port);
        assert_eq!(
            desk.service
                .read_with(cx, |service, _| service.config.today_heading.clone()),
            "Agentes"
        );
        // A heading-only edit changes nothing about the port.
        desk.fs
            .atomic_write(
                PathBuf::from("/vault/.thock/routines/agents/bridge.toml"),
                format!(
                    "port = {new_port}\nbind = \"127.0.0.1\"\ntoday_heading = \"Agents said\"\n"
                ),
            )
            .await
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            desk.service
                .read_with(cx, |service, _| service.config.today_heading.clone()),
            "Agents said"
        );
        assert!(desk.service.read_with(cx, |service, _| {
            matches!(service.state(), BridgeState::Serving { port, .. } if *port == new_port)
        }));
    }

    /// A mirrored file takes a restore point before it changes, and the
    /// same bytes again change nothing: no checkpoint, no file event.
    #[gpui::test]
    async fn mirrored_files_checkpoint_once_and_skip_unchanged_bytes(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let auth = format!("Bearer {token}");
        let project = desk
            .service
            .read_with(cx, |service, _| service.project.clone());
        let events: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update({
            let events = events.clone();
            move |cx| {
                cx.subscribe(&project, move |_, event, _| {
                    if let project::Event::WorktreeUpdatedEntries(_, changes) = event {
                        for (path, _, _) in changes.iter() {
                            events.borrow_mut().push(path.as_unix_str().to_string());
                        }
                    }
                })
            }
        });
        let counter = desk
            .service
            .read_with(cx, |service, _| service.checkpoints.clone());
        let checkpoints = || counter.get();
        assert_eq!(checkpoints(), 0);
        let (status, _) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/claude-code/MEMORY.md",
            &[("Authorization", auth.as_str())],
            "# Memory\n- one\n",
        );
        assert_eq!(status, 204);
        cx.run_until_parked();
        assert_eq!(
            checkpoints(),
            1,
            "a changed file took a restore point first"
        );
        let mirrored = "memory/agents/claude-code/robin/MEMORY.md";
        let writes = |events: &Rc<RefCell<Vec<String>>>| {
            events
                .borrow()
                .iter()
                .filter(|path| *path == mirrored)
                .count()
        };
        assert!(writes(&events) >= 1);
        let before = writes(&events);

        let (status, _) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/claude-code/MEMORY.md",
            &[("Authorization", auth.as_str())],
            "# Memory\n- one\n",
        );
        assert_eq!(status, 204);
        cx.run_until_parked();
        assert_eq!(checkpoints(), 1, "the same bytes took no restore point");
        assert_eq!(writes(&events), before, "and fired no file event");

        let (status, _) = roundtrip(
            cx,
            desk.port,
            "PUT",
            "/v1/agents/claude-code/MEMORY.md",
            &[("Authorization", auth.as_str())],
            "# Memory\n- two\n",
        );
        assert_eq!(status, 204);
        cx.run_until_parked();
        assert_eq!(checkpoints(), 2);
        assert!(writes(&events) > before);
    }

    /// The desk's write goes through the `Fs`, so the worktree sees it
    /// like any edit (§14).
    #[gpui::test]
    async fn remember_fires_a_file_event(cx: &mut TestAppContext) {
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "robin").await;
        let project = desk
            .service
            .read_with(cx, |service, _| service.project.clone());
        let seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update({
            let seen = seen.clone();
            move |cx| {
                cx.subscribe(&project, move |_, event, _| {
                    if let project::Event::WorktreeUpdatedEntries(_, changes) = event {
                        for (path, _, _) in changes.iter() {
                            seen.borrow_mut().push(path.as_unix_str().to_string());
                        }
                    }
                })
            }
        });
        let result = call_tool(
            cx,
            &desk,
            &token,
            "remember",
            json!({"fact": "Likes short PR titles"}),
            Some(json!({"call_id": "e-1"})),
        );
        assert!(!result.is_error, "{}", result.first_text());
        cx.run_until_parked();
        assert!(
            seen.borrow().iter().any(|path| path == "memory/inbox.md"),
            "events: {:?}",
            seen.borrow()
        );
    }

    /// The lines the skill tells an agent to write by hand, when the tools
    /// are absent, parse with the same functions the desk writes them with
    /// (V55 §14).
    #[test]
    fn the_skill_prescribes_the_lines_the_desk_writes() {
        let skill = include_str!("../assets/routines/agents/skills/thock-memory/SKILL.md");
        let snippet = |prefix: &str| -> String {
            skill
                .lines()
                .map(str::trim)
                .find(|line| line.starts_with(prefix))
                .unwrap_or_else(|| panic!("the skill no longer shows {prefix:?}"))
                .trim_end_matches('.')
                .trim_matches('`')
                .replace("YYYY-MM-DD", "2026-11-04")
                .replace("<harness>@<machine>", "claude-code@robin")
                .replace("the fact", "Prefers short PR titles")
                .replace("what you did", "Shipped the PR.")
        };
        let inbox = thock_bridge::parse_inbox_line(&snippet("`- YYYY-MM-DD ·")).unwrap();
        assert_eq!(inbox.fact, "Prefers short PR titles");
        assert_eq!(
            inbox.via,
            Some(thock_bridge::ClientIdentity::new("claude-code", "robin"))
        );
        assert_eq!(
            thock_bridge::inbox_line(inbox.date, &inbox.fact, &inbox.via.unwrap()),
            snippet("`- YYYY-MM-DD ·")
        );
        let (identity, text) =
            thock_bridge::parse_today_line(&snippet("`- <harness>@<machine> ·")).unwrap();
        assert_eq!(identity.label(), "claude-code@robin");
        assert_eq!(text, "Shipped the PR.");
        assert!(skill.contains("## From your agents"));
        assert!(skill.starts_with("---\nname: thock-memory\n"));
        let description = skill
            .lines()
            .find_map(|line| line.strip_prefix("description: "))
            .unwrap();
        assert!(description.len() <= 60, "{description}");

        // The core files learned about the bridge (V55 §10).
        let agents_md = include_str!("../assets/AGENTS.md");
        assert!(agents_md.contains(
            "Pages under
   `memory/agents/` belong to the agent named in their path"
        ));
        let reflect = include_str!("../assets/skills/reflect.md");
        assert!(reflect.contains("← agents/<harness>/<host>/<file>"));
        assert!(reflect.contains("`· via <harness>@<host>`"));
        let system = include_str!("../assets/hosted-agent/SYSTEM.md");
        assert!(system.contains("## From your agents"));
        let wrap_today = include_str!("../assets/routines/timeline/skills/wrap-today.md");
        assert!(wrap_today.contains("`## From your agents`"));
    }

    #[gpui::test]
    async fn a_port_in_use_is_a_visible_failure(cx: &mut TestAppContext) {
        init_test(cx);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let fs = FakeFs::new(cx.executor());
        let mut tree = vault_tree();
        tree[".thock"]["routines"]["agents"]["bridge.toml"] =
            json!(format!("port = {port}\nbind = \"127.0.0.1\"\n"));
        fs.insert_tree("/vault", tree).await;
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        cx.run_until_parked();
        let service = cx.update(|cx| BridgeService::attach_for_test(vault(true), &project, cx));
        cx.run_until_parked();
        let state = service.read_with(cx, |service, _| service.state().clone());
        assert_eq!(
            state,
            BridgeState::Failed {
                port,
                error: format!("port {port} is in use")
            }
        );
        assert!(state.label(0).starts_with("Not serving: port"));
        drop(listener);
        assert_eq!(
            BridgeState::Serving {
                address: "palloma.local".into(),
                port: 7557
            }
            .label(2),
            "Serving on palloma.local:7557 · 2 agents"
        );
    }

    #[gpui::test]
    async fn only_the_owner_serves_agents(cx: &mut TestAppContext) {
        use crate::vault_role::tests::{all_roles, become_editor, vault_as};
        for role in all_roles() {
            let files = [
                (
                    ".thock/config.toml",
                    "schema = 1\n[[routines.installed]]\nid = \"agents\"\nenabled = true\n",
                ),
                (
                    ".thock/routines/agents/bridge.toml",
                    "port = 0\nbind = \"127.0.0.1\"\n",
                ),
            ];
            let vault = vault_as(&role, &files, cx).await;
            let service = cx.new(|cx| BridgeService::new(vault.project.clone(), cx));
            cx.run_until_parked();
            let elsewhere = BridgeState::RunsElsewhere {
                owner: "home-server".to_string(),
            };
            service.read_with(cx, |service, _| {
                assert!(service.is_enabled());
                let is_copy = matches!(role, crate::vault_role::VaultRole::Editor { .. });
                assert_eq!(service.listener.is_none(), is_copy, "{role:?}");
                assert_eq!(*service.state() == elsewhere, is_copy, "{role:?}");
            });
            become_editor(&vault, cx).await;
            service.update(cx, |service, cx| service.toggle(cx));
            service.update(cx, |service, cx| service.toggle(cx));
            cx.run_until_parked();
            service.read_with(cx, |service, _| {
                assert!(service.listener.is_none());
                assert_eq!(*service.state(), elsewhere);
                assert_eq!(service.state().label(0), "Runs on home-server");
            });
        }
    }

    /// An agent's line and a computer's older edit of the same note are both
    /// kept in it, because the line is recorded as a small write.
    #[gpui::test]
    async fn an_agents_line_is_added_again_to_a_computers_edit(cx: &mut TestAppContext) {
        const NOTE: &str = "daily/2026-11-04.md";
        let desk = serve(cx, true).await;
        let token = pair(cx, &desk, "work-laptop").await;
        desk.fs
            .insert_file(
                "/vault/daily/2026-11-04.md",
                b"# Wednesday\n\nfirst\n".to_vec(),
            )
            .await;
        cx.run_until_parked();
        crate::owner_sync::tests::init_test(cx);
        let home =
            crate::owner_sync::tests::Home::over(cx, desk.fs.clone(), desk.project.clone()).await;
        let laptop = home.connect(cx).await;
        let before = home.text(NOTE).await.unwrap();
        let response = call_tool(
            cx,
            &desk,
            &token,
            "note_today",
            json!({"line": "Shipped the parser"}),
            None,
        );
        assert!(!response.is_error, "{response:?}");
        let with_line = home.text(NOTE).await.unwrap();
        assert!(with_line.contains("Shipped the parser"));

        let edited = before.replace("first\n", "first\nsecond\n");
        let result = laptop.put(cx, "1", NOTE, Some(&before), &edited).await;
        assert_eq!(result.outcome, thock_sync_core::ChangeOutcome::Applied);
        let both = home.text(NOTE).await.unwrap();
        assert!(both.contains("first\nsecond\n"), "{both}");
        assert_eq!(both.matches("Shipped the parser").count(), 1, "{both}");
    }
}
