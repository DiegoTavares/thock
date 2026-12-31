//! Vault sync, the desk end (specs `v34-vault-sync.md` and
//! `v34-vault-sync-api.md`): uploads every allow-listed text file of the
//! vault to the Thock Plus backend as a blob encrypted with a key that exists
//! only on this machine and the paired phone, drains the phone's queued
//! writes, applies them with the shared rules and acks them. The backend sees
//! paths and ciphertext, never a note.
//!
//! Protocol types and the HTTP client live here beside the service so the
//! contract has one home in the desk; the application rules, hashing and the
//! envelope come from `thock_sync_core`, which the phone ships too.

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use base64::Engine as _;
use chrono::{DateTime, Local, TimeDelta, Utc};
use fs::{Fs, RemoveOptions};
use futures::channel::oneshot;
use futures::{AsyncReadExt as _, StreamExt as _};
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, EntityId, EventEmitter,
    Global, SharedString, Task, TaskExt as _,
};
use http_client::{AsyncBody, HttpClient, Request, http};
use project::Project;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thock_sync_core::{
    AppliedRecord, Context as SealContext, Operation, Outcome, SmallWriteRecord, Write, apply,
    content_hash, is_syncable_image_path, is_syncable_path,
};
use ui::IconName;
use util::ResultExt as _;
use workspace::Workspace;

use crate::calendar_service::{ManualSyncFinished, show_sync_toast};
use crate::history;
use crate::notes::{NoteKind, expand_template, parse_date};
use crate::owner_sync;
use crate::plus;
use crate::sync_write::{
    self, FileChange, FileChangeOutcome, TYPING_PAUSE_CHECKS, append_applied, change_file,
    drop_old_applied, save_after_pause,
};
use crate::vault::{VAULT_CONFIG_FILE, VAULT_MARKER_DIR, Vault, VaultStatus};
use crate::vault_role;

/// Where the desk records what the server has (`v34-vault-sync.md` §6.4).
pub const STATE_FILE: &str = ".thock/sync/state.json";
/// Plaintext files above this never leave the desk (contract §3.5).
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const KEYCHAIN_URL: &str = "https://plus.thethock.com/vault-key";
const UPLOAD_DEBOUNCE: Duration = Duration::from_secs(2);
const RETRY_FLOOR: Duration = Duration::from_secs(5);
const RETRY_CEILING: Duration = Duration::from_secs(2 * 60);
/// The HTTP client bounds only the connect; without these a connection that
/// went quiet (sleep, a changed network) would hold the worker for good.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const BLOB_TIMEOUT: Duration = Duration::from_secs(3 * 60);
/// Failed passes in a row before a background failure is announced: a
/// network that is briefly away on wake shouldn't raise a toast.
const FAILURES_BEFORE_WARNING: u32 = 3;
const POLL_INTERVAL: Duration = Duration::from_secs(60);
/// Directories the catch-up scan never enters: the history repository, the
/// caches and this service's own state.
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".thock/history",
    ".thock/history-incoming",
    ".thock/history-since-joining",
    ".thock/cache",
    ".thock/sync",
];

/// Where the phone may move a file to (V40 §6): the inbox archive only.
const PHONE_MOVE_DESTINATIONS: [&str; 1] = ["archives/inbox/"];

gpui::actions!(
    thock,
    [
        /// Shows a code to scan with Thock on your phone, so your notes are
        /// there too.
        ConnectPhone,
        /// Disconnects the phone that is paired with this vault. Your notes
        /// stay exactly as they are.
        DisconnectPhone,
        /// Stops keeping a copy of your notes for your phone and deletes that
        /// copy. Your notes on this computer are not affected.
        TurnVaultSyncOff,
        /// Checks for changes from your phone now and sends anything new.
        SyncVaultNow,
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        let project = workspace.project().clone();
        if !project.read(cx).is_local() {
            return;
        }
        let service = cx.new(|cx| VaultSyncService::new(project.clone(), cx));
        cx.subscribe(&service, |workspace, _, event: &ManualSyncFinished, cx| {
            show_sync_toast(workspace, event, cx);
        })
        .detach();
        let project_id = project.entity_id();
        cx.default_global::<GlobalVaultSyncServices>()
            .0
            .insert(project_id, service);
        cx.on_release(move |_, cx| {
            cx.default_global::<GlobalVaultSyncServices>()
                .0
                .remove(&project_id);
        })
        .detach();

        workspace.register_action(|workspace, _: &ConnectPhone, window, cx| {
            if vault_role::says_not_here(workspace, cx) {
                return;
            }
            let Some(service) = service_for_project(workspace.project(), cx) else {
                return;
            };
            if !service.read(cx).has_vault() {
                workspace.show_error(
                    "This workspace isn't a Thock vault, so there is nothing to send to a phone."
                        .to_string(),
                    cx,
                );
                return;
            }
            let service = service.downgrade();
            workspace.toggle_modal(window, cx, |window, cx| {
                crate::connect_phone::ConnectPhoneModal::new(service, window, cx)
            });
        });
        workspace.register_action(|workspace, _: &DisconnectPhone, _window, cx| {
            if vault_role::says_not_here(workspace, cx) {
                return;
            }
            if let Some(service) = service_for_project(workspace.project(), cx) {
                service.update(cx, |service, cx| service.disconnect_phone(cx));
            }
        });
        workspace.register_action(|workspace, _: &TurnVaultSyncOff, _window, cx| {
            if vault_role::says_not_here(workspace, cx) {
                return;
            }
            // The vault key is one of them.
            if vault_role::says_sign_ins_stay(workspace, cx) {
                return;
            }
            if let Some(service) = service_for_project(workspace.project(), cx) {
                service.update(cx, |service, cx| service.turn_off(cx));
            }
        });
        workspace.register_action(|workspace, _: &SyncVaultNow, _window, cx| {
            if vault_role::says_not_here(workspace, cx) {
                return;
            }
            if let Some(service) = service_for_project(workspace.project(), cx) {
                service.update(cx, |service, cx| service.sync_now(cx));
            }
        });
    })
    .detach();
}

#[derive(Default)]
struct GlobalVaultSyncServices(HashMap<EntityId, Entity<VaultSyncService>>);

impl Global for GlobalVaultSyncServices {}

/// This Thock has deleted the Plus credential itself. A keychain without one can
/// be believed from now on.
pub(crate) fn credential_was_deleted(cx: &mut App) {
    let services: Vec<_> = cx
        .try_global::<GlobalVaultSyncServices>()
        .into_iter()
        .flat_map(|services| services.0.values().cloned())
        .collect();
    for service in services {
        service.update(cx, |service, _| service.are_keys_deleted = true);
    }
}

/// The sync service for `project`, if one is running.
pub fn service_for_project(
    project: &Entity<Project>,
    cx: &App,
) -> Option<Entity<VaultSyncService>> {
    cx.try_global::<GlobalVaultSyncServices>()?
        .0
        .get(&project.entity_id())
        .cloned()
}

// --- protocol types (contract §6) ---

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct VaultInfo {
    #[serde(default)]
    pub vault_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub key_check: String,
    #[serde(default)]
    pub quota_bytes: u64,
    #[serde(default)]
    pub used_bytes: u64,
    #[serde(default)]
    pub file_count: u64,
    #[serde(default)]
    pub latest_version: u64,
    #[serde(default)]
    pub writes: WritesInfo,
    #[serde(default)]
    pub devices: Vec<DeviceInfo>,
    #[serde(default)]
    pub lapsed_at: Option<String>,
}

impl VaultInfo {
    pub fn phone(&self) -> Option<&DeviceInfo> {
        self.devices.iter().find(|device| device.role == "phone")
    }

    pub fn is_lapsed(&self) -> bool {
        self.status == "lapsed" || self.lapsed_at.is_some()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct WritesInfo {
    #[serde(default)]
    pub pending: u64,
    #[serde(default)]
    pub latest_seq: u64,
    #[serde(default)]
    pub acked_through_seq: u64,
    #[serde(default)]
    pub acked_at_version: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct DeviceInfo {
    pub device_id: String,
    pub role: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub paired_at: String,
    #[serde(default)]
    pub last_seen_at: String,
}

#[derive(Debug, Clone, Deserialize)]
struct UploadTicket {
    upload: UploadTarget,
}

#[derive(Debug, Clone, Deserialize)]
struct UploadTarget {
    url: String,
    #[serde(default = "default_put")]
    method: String,
    #[serde(default)]
    headers: HashMap<String, String>,
}

fn default_put() -> String {
    "PUT".to_string()
}

#[derive(Debug, Clone, Deserialize)]
struct Versioned {
    version: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct WriteRow {
    seq: u64,
    client_id: String,
    path: String,
    payload: String,
}

#[derive(Debug, Clone, Deserialize)]
struct WritesPage {
    #[serde(default)]
    writes: Vec<WriteRow>,
    #[serde(default)]
    has_more: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct Acked {
    through_seq: u64,
    #[serde(default)]
    at_version: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PairingCode {
    pub code: String,
    #[serde(default)]
    pub expires_at: String,
}

/// A refusal from the backend, carrying the contract's `code` so callers can
/// branch without parsing the sentence.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncError {
    pub status: u16,
    pub code: String,
    pub message: String,
    /// Set on `stale_version`: the version the server holds now.
    pub current_version: Option<u64>,
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SyncError {}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    current: Option<Versioned>,
}

fn sync_error(error: &anyhow::Error) -> Option<&SyncError> {
    error.downcast_ref::<SyncError>()
}

/// Why the service will never take this one file, when that is what `error`
/// says. Such a file is listed as not sent and the rest of the pass goes on;
/// failing the pass would hold every other note back behind it.
fn file_refusal(error: &anyhow::Error) -> Option<SharedString> {
    match sync_error(error)?.code.as_str() {
        "path_not_allowed" => Some("its name can't be sent".into()),
        "too_large" => Some("too large to send (over 2 MB)".into()),
        "quota_exceeded" => Some("your Thock Plus storage is full".into()),
        _ => None,
    }
}

// --- the HTTP client (contract §3, §6) ---

#[derive(Clone)]
pub struct SyncApi {
    http: Arc<dyn HttpClient>,
    base_url: String,
    credential: String,
    /// Times requests out when set.
    executor: Option<BackgroundExecutor>,
}

impl SyncApi {
    pub fn new(http: Arc<dyn HttpClient>, base_url: String, credential: String) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            credential,
            executor: None,
        }
    }

    /// Gives up on a request the service doesn't answer in time, so a stalled
    /// connection fails the pass and is retried instead of hanging it.
    pub fn with_timeouts(mut self, executor: BackgroundExecutor) -> Self {
        self.executor = Some(executor);
        self
    }

    async fn bounded<T>(
        &self,
        limit: Duration,
        request: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let Some(executor) = &self.executor else {
            return request.await;
        };
        match futures::future::select(std::pin::pin!(request), executor.timer(limit)).await {
            futures::future::Either::Left((result, _)) => result,
            futures::future::Either::Right(_) => bail!(
                "the Thock Plus service didn't answer within {} seconds",
                limit.as_secs()
            ),
        }
    }

    async fn send(
        &self,
        method: http::Method,
        route: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(http::StatusCode, String)> {
        let url = format!("{}{route}", self.base_url);
        let builder = Request::builder()
            .method(method.clone())
            .uri(&url)
            .header("Accept", "application/json")
            .header("Authorization", format!("Bearer {}", self.credential))
            .header(
                "Thock-Client",
                format!("desk/{}", env!("CARGO_PKG_VERSION")),
            );
        // A POST or DELETE without a body goes out as `{}` with an explicit
        // length: Google's front end answers 411 to a bodiless POST whose
        // length it cannot see.
        let request = if method == http::Method::GET {
            builder.body(AsyncBody::default())?
        } else {
            let bytes = body
                .map(|body| body.to_string())
                .unwrap_or_else(|| "{}".to_string())
                .into_bytes();
            builder
                .header("Content-Type", "application/json; charset=utf-8")
                .header("Content-Length", bytes.len().to_string())
                .body(AsyncBody::from(bytes))?
        };
        self.bounded(REQUEST_TIMEOUT, async {
            let mut response = self
                .http
                .send(request)
                .await
                .with_context(|| format!("reaching the Thock Plus service at {url}"))?;
            let mut text = String::new();
            response.body_mut().read_to_string(&mut text).await?;
            Ok((response.status(), text))
        })
        .await
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: http::Method,
        route: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        let (status, text) = self.send(method, route, body).await?;
        if !status.is_success() {
            return Err(anyhow!(classify(status, &text)));
        }
        if text.trim().is_empty() {
            return serde_json::from_str("null")
                .with_context(|| format!("{route} answered with an empty body"));
        }
        serde_json::from_str(&text).with_context(|| format!("reading the answer from {route}"))
    }

    async fn call_empty(
        &self,
        method: http::Method,
        route: &str,
        body: Option<serde_json::Value>,
    ) -> Result<()> {
        let (status, text) = self.send(method, route, body).await?;
        if !status.is_success() {
            return Err(anyhow!(classify(status, &text)));
        }
        Ok(())
    }

    pub async fn ensure_vault(&self, device_name: &str, key_check: &str) -> Result<VaultInfo> {
        self.call(
            http::Method::POST,
            "/v1/vault",
            Some(serde_json::json!({ "device_name": device_name, "key_check": key_check })),
        )
        .await
    }

    pub async fn vault(&self) -> Result<VaultInfo> {
        self.call(http::Method::GET, "/v1/vault", None).await
    }

    pub async fn delete_vault(&self) -> Result<()> {
        self.call_empty(http::Method::DELETE, "/v1/vault", None)
            .await
    }

    pub async fn reset_vault(&self, key_check: &str) -> Result<VaultInfo> {
        self.call(
            http::Method::POST,
            "/v1/vault/reset",
            Some(serde_json::json!({ "key_check": key_check })),
        )
        .await
    }

    pub async fn create_pairing(&self) -> Result<PairingCode> {
        self.call(http::Method::POST, "/v1/vault/pairings", None)
            .await
    }

    pub async fn revoke_device(&self, device_id: &str) -> Result<()> {
        self.call_empty(
            http::Method::POST,
            &format!("/v1/vault/devices/{}/revoke", encode_segment(device_id)),
            None,
        )
        .await
    }

    async fn begin_upload(
        &self,
        path: &str,
        expected_version: u64,
        blob_id: &str,
        size_bytes: usize,
        content_hash: &str,
    ) -> Result<UploadTicket> {
        self.call(
            http::Method::POST,
            &format!("/v1/vault/files/{}", encode_path(path)),
            Some(serde_json::json!({
                "expected_version": expected_version,
                "blob_id": blob_id,
                "size_bytes": size_bytes,
                "content_hash": content_hash,
            })),
        )
        .await
    }

    async fn commit(&self, path: &str, expected_version: u64, blob_id: &str) -> Result<u64> {
        let committed: Versioned = self
            .call(
                http::Method::POST,
                &format!("/v1/vault/files/{}/commit", encode_path(path)),
                Some(serde_json::json!({
                    "expected_version": expected_version,
                    "blob_id": blob_id,
                })),
            )
            .await?;
        Ok(committed.version)
    }

    async fn tombstone(&self, path: &str, expected_version: u64) -> Result<u64> {
        let versioned: Versioned = self
            .call(
                http::Method::DELETE,
                &format!("/v1/vault/files/{}", encode_path(path)),
                Some(serde_json::json!({ "expected_version": expected_version })),
            )
            .await?;
        Ok(versioned.version)
    }

    async fn writes_after(&self, after: u64) -> Result<WritesPage> {
        self.call(
            http::Method::GET,
            &format!("/v1/vault/writes?after={after}&limit=1000"),
            None,
        )
        .await
    }

    async fn ack(&self, through_seq: u64) -> Result<Acked> {
        self.call(
            http::Method::POST,
            "/v1/vault/writes/ack",
            Some(serde_json::json!({ "through_seq": through_seq })),
        )
        .await
    }

    async fn put_blob(&self, target: &UploadTarget, bytes: Vec<u8>) -> Result<()> {
        let method = http::Method::from_bytes(target.method.as_bytes())
            .context("the upload method the service named isn't one this app knows")?;
        let mut builder = Request::builder()
            .method(method)
            .uri(&target.url)
            .header("Content-Length", bytes.len().to_string());
        for (name, value) in &target.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let request = builder.body(AsyncBody::from(bytes))?;
        self.bounded(BLOB_TIMEOUT, async {
            let mut response = self
                .http
                .send(request)
                .await
                .context("sending a note to the Thock Plus service")?;
            if !response.status().is_success() {
                let mut text = String::new();
                response.body_mut().read_to_string(&mut text).await.ok();
                bail!(
                    "the upload was refused with status {}: {}",
                    response.status(),
                    text.trim()
                );
            }
            Ok(())
        })
        .await
    }
}

fn classify(status: http::StatusCode, body: &str) -> SyncError {
    let parsed: Option<ErrorBody> = serde_json::from_str(body).ok();
    let (message, code, current) = match parsed {
        Some(body) => (body.error, body.code, body.current.map(|c| c.version)),
        None => (String::new(), String::new(), None),
    };
    let message = if message.is_empty() {
        format!("The Thock Plus service answered with status {status}.")
    } else {
        message
    };
    let code = if code.is_empty() {
        match status {
            http::StatusCode::UNAUTHORIZED => "unauthorized".to_string(),
            http::StatusCode::FORBIDDEN => "revoked".to_string(),
            http::StatusCode::CONFLICT => "stale_version".to_string(),
            _ => format!("http_{}", status.as_u16()),
        }
    } else {
        code
    };
    SyncError {
        status: status.as_u16(),
        code,
        message,
        current_version: current,
    }
}

/// Percent-encodes one path segment (contract §4.1): unreserved characters
/// pass through, everything else is `%XX` per UTF-8 byte.
fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

// --- local state (`v34-vault-sync.md` §6.4) ---

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalState {
    #[serde(default = "default_schema")]
    pub schema: u32,
    /// The highest server version this desk has processed.
    #[serde(default)]
    pub cursor: u64,
    #[serde(default)]
    pub acked_through_seq: u64,
    #[serde(default)]
    pub files: BTreeMap<String, FileRecord>,
}

fn default_schema() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileRecord {
    pub version: u64,
    pub blob_id: String,
    /// Hex SHA-256 of the plaintext at upload time; what catch-up diffs
    /// against.
    pub plaintext_hash: String,
}

async fn load_state(fs: &Arc<dyn Fs>, root: &Path) -> LocalState {
    let path = root.join(STATE_FILE);
    match fs.load(&path).await {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
            log::warn!(
                "Thock: {} couldn't be read ({error}); rebuilding it from the vault",
                path.display()
            );
            LocalState::default()
        }),
        Err(_) => LocalState::default(),
    }
}

/// Whether the owner's record says that the vault has a copy for the phone.
pub(crate) async fn has_published(fs: &Arc<dyn Fs>, root: &Path) -> bool {
    !load_state(fs, root).await.files.is_empty()
}

async fn save_state(fs: &Arc<dyn Fs>, root: &Path, state: &LocalState) -> Result<()> {
    let path = root.join(STATE_FILE);
    if let Some(parent) = path.parent() {
        fs.create_dir(parent).await?;
    }
    // A pass that was running when this vault became a copy of another
    // computer's must not write over what says so.
    if vault_role::is_copy_on_disk(fs, root).await? {
        bail!("this vault is a copy of another computer's");
    }
    let text = serde_json::to_string_pretty(state)?;
    fs.atomic_write(path, text).await
}

fn plaintext_hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn new_blob_id() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

// --- the vault key ---

/// The pairing URL the QR encodes (contract §5.3).
pub fn pairing_url(code: &str, key: &[u8; 32], backend_url: &str) -> String {
    let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key);
    format!(
        "thock://pair?v=1&code={}&key={key}&backend={}",
        encode_segment(code),
        encode_segment(backend_url)
    )
}

pub(crate) fn kept_secret() -> crate::vault_secrets::KeptSecret {
    crate::vault_secrets::KeptSecret::new("the vault key, which your phone has too", KEYCHAIN_URL)
}

async fn read_vault_key(cx: &AsyncApp) -> Result<Option<[u8; 32]>> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let Some((_, stored)) = provider.read_credentials(KEYCHAIN_URL, cx).await? else {
        return Ok(None);
    };
    let text = String::from_utf8(stored).context("the stored vault key is not readable")?;
    let bytes = hex::decode(text.trim()).context("the stored vault key is not readable")?;
    let key: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow!("the stored vault key has the wrong length"))?;
    Ok(Some(key))
}

async fn write_vault_key(key: &[u8; 32], cx: &AsyncApp) -> Result<()> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    provider
        .write_credentials(
            KEYCHAIN_URL,
            &thock_sync_core::key_check(key),
            hex::encode(key).as_bytes(),
            cx,
        )
        .await
}

/// Refuses while a vault is being handed over, which it goes with.
async fn delete_vault_key(cx: &AsyncApp) -> Result<()> {
    vault_role::ensure_none_is_moving(cx)?;
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    provider.delete_credentials(KEYCHAIN_URL, cx).await
}

// --- the service ---

/// What the status row shows.
#[derive(Debug, Clone, PartialEq)]
pub enum PhoneSyncState {
    /// Not a vault, or no Thock Plus credential on this machine: no row.
    Hidden,
    /// Plus is connected but no phone was ever paired here.
    Off,
    Starting,
    /// A key exists but the server lists no phone device.
    PhoneNotConnected,
    Working,
    UpToDate {
        at: Instant,
    },
    /// The Plus entitlement lapsed; the server keeps the copy for a while.
    Paused,
    Failing {
        error: SharedString,
    },
    /// This vault is a copy, and `owner` is the computer that talks to the
    /// phone (V65 §9.1).
    RunsElsewhere {
        owner: SharedString,
    },
}

/// Everything a running sync needs, fixed for the session.
#[derive(Clone)]
struct Session {
    api: SyncApi,
    key: [u8; 32],
    key_check: String,
}

/// One pass of the worker: what it must look at.
#[derive(Default)]
struct Job {
    catch_up: bool,
    drain: bool,
    dirty: BTreeSet<String>,
    removed: BTreeSet<String>,
}

impl Job {
    fn is_empty(&self) -> bool {
        !self.catch_up && !self.drain && self.dirty.is_empty() && self.removed.is_empty()
    }

    /// Only checking the phone's queue, which happens every minute and
    /// shouldn't flash the status as busy.
    fn is_poll(&self) -> bool {
        self.drain && !self.catch_up && self.dirty.is_empty() && self.removed.is_empty()
    }
}

struct JobOutcome {
    state: LocalState,
    info: Option<VaultInfo>,
    applied: usize,
    uploaded: usize,
    skipped: Vec<SkippedFile>,
    held_back: Vec<String>,
    /// Phone writes that could not be read and were skipped, for a toast.
    refused: Vec<String>,
    /// The vault could not be read or written while applying a phone write;
    /// the batch stopped before it and is retried.
    blocked: Option<anyhow::Error>,
}

/// A pass that stopped early. The work goes back in the queue.
struct JobFailure {
    job: Job,
    error: anyhow::Error,
    /// The record after what the pass did publish, so a retry doesn't send
    /// those files again.
    progress: Option<LocalState>,
}

impl JobFailure {
    fn new(job: Job, error: anyhow::Error) -> Self {
        Self {
            job,
            error,
            progress: None,
        }
    }
}

/// Why a phone write was not applied.
enum ApplyFailure {
    /// The write itself is unreadable or not one the desk accepts. Retrying
    /// cannot help, so it is skipped and acked, and the user is told.
    Refused(anyhow::Error),
    /// The vault file could not be read or written. The write is not acked,
    /// so it is applied on a later pass instead of being lost.
    Vault(anyhow::Error),
    /// The write is from a newer Thock than this desk (a `kind` or `v` it
    /// doesn't know). It is held, with everything queued behind it, until
    /// the desk is updated; acking would throw the phone's change away.
    Unsupported(anyhow::Error),
    /// The file is open with text its writer has not finished. Not an error:
    /// the write and those after it stay queued for the next round.
    Waiting,
}

/// A file the desk is not sending, and why, for the status row.
#[derive(Debug, Clone, PartialEq)]
pub struct SkippedFile {
    pub path: String,
    pub reason: SharedString,
}

/// The pairing QR's ingredients, handed to the modal.
#[derive(Debug, Clone, PartialEq)]
pub struct PairingInvite {
    pub url: String,
    pub expires_at: String,
    pub started_at: Instant,
}

pub struct VaultSyncService {
    project: Entity<Project>,
    vault: Option<Vault>,
    session: Option<Session>,
    state: LocalState,
    status: PhoneSyncState,
    info: Option<VaultInfo>,
    skipped: Vec<SkippedFile>,
    held_back: Vec<String>,
    /// The note a phone write is held for, while its editor has unsaved text.
    waiting_for: Option<String>,
    /// What the session works with is not in the keychain any more.
    are_keys_deleted: bool,
    /// When this session last dropped old lines from the log of applied changes.
    applied_log_trimmed_at: Option<DateTime<Utc>>,
    pending: Job,
    worker_running: bool,
    retry_delay: Duration,
    /// Ends the wait before a retry early; set while the worker waits.
    retry_wake: Option<oneshot::Sender<()>>,
    failures_in_a_row: u32,
    /// Sync-wide announcements requested by `sync_now`.
    announce_next: bool,
    /// The keychain reads a reload starts; the newest wins.
    start_task: Option<Task<()>>,
    debounce_task: Option<Task<()>>,
    poll_task: Option<Task<()>>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl EventEmitter<ManualSyncFinished> for VaultSyncService {}

impl VaultSyncService {
    fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let project_subscription = cx.subscribe(&project, Self::handle_project_event);
        vault_role::observe(&project, cx, Self::reload);
        let mut this = Self {
            project,
            vault: None,
            session: None,
            state: LocalState::default(),
            status: PhoneSyncState::Hidden,
            info: None,
            skipped: Vec::new(),
            held_back: Vec::new(),
            waiting_for: None,
            are_keys_deleted: false,
            applied_log_trimmed_at: None,
            pending: Job::default(),
            worker_running: false,
            retry_delay: RETRY_FLOOR,
            retry_wake: None,
            failures_in_a_row: 0,
            announce_next: false,
            start_task: None,
            debounce_task: None,
            poll_task: None,
            _subscriptions: vec![project_subscription],
        };
        this.reload(cx);
        this
    }

    pub fn status(&self) -> &PhoneSyncState {
        &self.status
    }

    pub fn has_vault(&self) -> bool {
        self.vault.is_some()
    }

    /// The last vault summary the server gave, for the status row.
    pub fn info(&self) -> Option<&VaultInfo> {
        self.info.as_ref()
    }

    /// Files the desk is not sending (too large, not text).
    pub fn skipped(&self) -> &[SkippedFile] {
        &self.skipped
    }

    /// New `reference/` files held back because the vault is at its quota.
    pub fn held_back(&self) -> &[String] {
        &self.held_back
    }

    /// The path of the open note whose unsaved text the phone's next change
    /// is waiting for.
    pub fn waiting_for(&self) -> Option<&str> {
        self.waiting_for.as_deref()
    }

    fn set_waiting_for(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.waiting_for != path {
            self.waiting_for = path;
            cx.notify();
        }
    }

    /// Whether a paired phone is on record at the server.
    pub fn phone(&self) -> Option<&DeviceInfo> {
        self.info.as_ref().and_then(|info| info.phone())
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
                if changes
                    .iter()
                    .any(|(path, _, _)| path.as_unix_str() == vault_config)
                {
                    self.reload(cx);
                }
                if self.session.is_none() {
                    return;
                }
                let mut touched = false;
                for (path, _, change) in changes.iter() {
                    let path = path.as_unix_str();
                    if !is_syncable_path(path) {
                        continue;
                    }
                    touched = true;
                    match change {
                        project::PathChange::Removed => {
                            self.pending.dirty.remove(path);
                            self.pending.removed.insert(path.to_string());
                        }
                        _ => {
                            self.pending.removed.remove(path);
                            self.pending.dirty.insert(path.to_string());
                        }
                    }
                }
                if touched {
                    self.debounce(cx);
                }
            }
            _ => {}
        }
    }

    /// Re-resolves the vault, then the Plus credential and the vault key; a
    /// complete pair starts the session.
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
        let Some(vault) = vault else {
            self.vault = None;
            self.stop_session(PhoneSyncState::Hidden);
            cx.notify();
            return;
        };
        let changed_root =
            self.vault.as_ref().map(|v| v.root.as_path()) != Some(vault.root.as_path());
        self.vault = Some(vault);
        if let Some(not_here) = vault_role::not_here(&self.project, cx) {
            self.stop_session(match not_here.place() {
                Some(owner) => PhoneSyncState::RunsElsewhere { owner },
                None => PhoneSyncState::Starting,
            });
            cx.notify();
            return;
        }
        if changed_root || self.session.is_none() {
            self.stop_session(PhoneSyncState::Starting);
            self.start(cx);
        }
        cx.notify();
    }

    fn stop_session(&mut self, status: PhoneSyncState) {
        self.session = None;
        self.poll_task = None;
        self.debounce_task = None;
        self.start_task = None;
        self.retry_wake = None;
        self.failures_in_a_row = 0;
        self.waiting_for = None;
        self.applied_log_trimmed_at = None;
        self.pending = Job::default();
        self.status = status;
    }

    /// Reads the keychain for the Plus credential and the vault key.
    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(vault) = self.vault.clone() else {
            return;
        };
        if !vault_role::runs_here(&self.project, cx) {
            return;
        }
        let http = cx.http_client();
        let fs = self.project.read(cx).fs().clone();
        self.status = PhoneSyncState::Starting;
        self.start_task = Some(cx.spawn(async move |this, cx| {
            let credential = plus::read_credential(cx).await.ok().flatten();
            let key = read_vault_key(cx).await;
            let base_url = cx
                .background_spawn(async move { plus::backend_url() })
                .await;
            let state = load_state(&fs, &vault.root).await;
            this.update(cx, |service, cx| {
                service.state = state;
                let Some(credential) = credential else {
                    service.status = PhoneSyncState::Hidden;
                    cx.notify();
                    return;
                };
                match key {
                    Ok(Some(key)) => {
                        let api = SyncApi::new(http, base_url, credential)
                            .with_timeouts(cx.background_executor().clone());
                        service.start_session(api, key, cx);
                    }
                    Ok(None) => service.status = PhoneSyncState::Off,
                    Err(error) => {
                        log::warn!("Thock: couldn't read the vault key: {error:#}");
                        service.status = PhoneSyncState::Failing {
                            error: "the keychain couldn't be read".into(),
                        };
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn start_session(&mut self, api: SyncApi, key: [u8; 32], cx: &mut Context<Self>) {
        self.are_keys_deleted = false;
        self.session = Some(Session {
            api,
            key_check: thock_sync_core::key_check(&key),
            key,
        });
        self.status = PhoneSyncState::Working;
        self.retry_delay = RETRY_FLOOR;
        self.failures_in_a_row = 0;
        self.pending.catch_up = true;
        self.pending.drain = true;
        self.schedule_work(cx);
        self.start_polling(cx);
        cx.notify();
    }

    /// `thock::SyncVaultNow`: a full catch-up and drain, announced.
    fn sync_now(&mut self, cx: &mut Context<Self>) {
        if self.session.is_none() {
            self.start(cx);
            return;
        }
        self.announce_next = true;
        self.pending.catch_up = true;
        self.pending.drain = true;
        // Asking by hand doesn't wait out the pause after a failed pass.
        self.stop_waiting();
        self.schedule_work(cx);
    }

    /// Ends the pause after a failed pass.
    fn stop_waiting(&mut self) {
        self.retry_delay = RETRY_FLOOR;
        if let Some(wake) = self.retry_wake.take() {
            // The worker already moved on if nobody is listening.
            wake.send(()).ok();
        }
    }

    fn debounce(&mut self, cx: &mut Context<Self>) {
        self.debounce_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UPLOAD_DEBOUNCE).await;
            this.update(cx, |service, cx| {
                service.debounce_task = None;
                service.schedule_work(cx);
            })
            .ok();
        }));
    }

    /// Takes everything the phone has sent so far, for a handover. Fails with
    /// the reason when that doesn't work now.
    pub(crate) async fn drain_for_handover(
        service: &Entity<Self>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        service.update(cx, |service, cx| {
            // What failed before says nothing about now.
            let has_failed = matches!(service.status, PhoneSyncState::Failing { .. });
            if service.session.is_some() {
                service.pending.drain = true;
                if has_failed {
                    service.status = PhoneSyncState::Working;
                    service.stop_waiting();
                }
                service.schedule_work(cx);
            } else if has_failed {
                service.start(cx);
            }
        });
        loop {
            let state = service.read_with(cx, |service, _| {
                if let PhoneSyncState::Failing { error } = &service.status {
                    return Some(Err(anyhow!("{error}")));
                }
                let is_busy = service
                    .start_task
                    .as_ref()
                    .is_some_and(|_| matches!(service.status, PhoneSyncState::Starting))
                    || service.worker_running
                    || !service.pending.is_empty();
                (!is_busy).then_some(Ok(()))
            });
            if let Some(result) = state {
                return result;
            }
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
        }
    }

    /// Whether it works with a Plus credential and a vault key, which were in the
    /// keychain when it began to.
    pub(crate) fn has_keys(&self) -> bool {
        self.session.is_some() && !self.are_keys_deleted
    }

    /// Whether a pass is still at work, which one can be after the session was
    /// stopped.
    pub(crate) fn is_working(&self) -> bool {
        self.worker_running
    }

    /// Starts the worker unless one is running; the worker picks the pending
    /// job up itself, so flags set while it runs are not lost.
    fn schedule_work(&mut self, cx: &mut Context<Self>) {
        if self.worker_running || self.session.is_none() {
            return;
        }
        self.worker_running = true;
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some((job, announce, session, vault, fs, state, info, not_sent))) = this
                    .update(cx, |service, cx| {
                        if service.pending.is_empty() || service.session.is_none() {
                            service.worker_running = false;
                            cx.notify();
                            return None;
                        }
                        let job = std::mem::take(&mut service.pending);
                        // A poll already in flight must not answer for a
                        // `sync_now` that queued its own pass behind it.
                        let announce = !job.is_poll() && std::mem::take(&mut service.announce_next);
                        if !job.is_poll() {
                            service.status = PhoneSyncState::Working;
                            cx.notify();
                        }
                        Some((
                            job,
                            announce,
                            service.session.clone()?,
                            service.vault.clone()?,
                            service.project.read(cx).fs().clone(),
                            service.state.clone(),
                            service.info.clone(),
                            (service.skipped.clone(), service.held_back.clone()),
                        ))
                    })
                else {
                    break;
                };
                let outcome =
                    run_job(&this, job, session, vault, fs, state, info, not_sent, cx).await;
                let delay = this
                    .update(cx, |service, cx| service.finish_job(outcome, announce, cx))
                    .unwrap_or(None);
                if let Some(delay) = delay {
                    let (wake, woken) = oneshot::channel();
                    if this
                        .update(cx, |service, _| service.retry_wake = Some(wake))
                        .is_err()
                    {
                        break;
                    }
                    futures::future::select(cx.background_executor().timer(delay), woken).await;
                }
            }
        })
        .detach();
    }

    /// Folds a worker pass into the status; returns a delay to wait before
    /// the next pass when the pass failed.
    fn finish_job(
        &mut self,
        outcome: Result<JobOutcome, JobFailure>,
        announce: bool,
        cx: &mut Context<Self>,
    ) -> Option<Duration> {
        self.retry_wake = None;
        if !vault_role::runs_here(&self.project, cx) {
            // Another computer became the owner while the pass ran.
            return None;
        }
        let delay = match outcome {
            Ok(outcome) => {
                self.state = outcome.state;
                if outcome.info.is_some() {
                    self.info = outcome.info;
                }
                self.skipped = outcome.skipped;
                self.held_back = outcome.held_back;
                if outcome.blocked.is_none() {
                    self.retry_delay = RETRY_FLOOR;
                    self.failures_in_a_row = 0;
                }
                self.status = match &self.info {
                    Some(info) if info.is_lapsed() => PhoneSyncState::Paused,
                    Some(info) if info.phone().is_none() => PhoneSyncState::PhoneNotConnected,
                    _ => PhoneSyncState::UpToDate { at: Instant::now() },
                };
                if !outcome.refused.is_empty() {
                    // Shown even on a background pass: the phone has already
                    // let go of these, so this is the only trace of them.
                    let paths = outcome.refused.join(", ");
                    cx.emit(ManualSyncFinished {
                        message: format!(
                            "A change from your phone couldn't be read and was skipped: {paths}"
                        )
                        .into(),
                        icon: IconName::Warning,
                    });
                }
                if let Some(error) = outcome.blocked {
                    log::warn!("Thock: vault sync stopped at a phone write: {error:#}");
                    self.pending.drain = true;
                    self.status = PhoneSyncState::Failing {
                        error: format!("{error:#}").into(),
                    };
                    let news = self.failure_is_news();
                    if announce || news {
                        cx.emit(ManualSyncFinished {
                            message: format!("Phone sync stopped: {error:#}").into(),
                            icon: IconName::Warning,
                        });
                    }
                    let delay = self.retry_delay;
                    self.retry_delay = (self.retry_delay * 2).min(RETRY_CEILING);
                    cx.notify();
                    return Some(delay);
                }
                if announce {
                    let message = match (outcome.applied, outcome.uploaded) {
                        _ if let Some(path) = &self.waiting_for => format!(
                            "Phone synced. A change from your phone goes in once {path} is saved"
                        ),
                        (0, 0) => "Phone synced, nothing new".to_string(),
                        (applied, 0) => {
                            format!("Phone synced: {applied} change(s) from your phone")
                        }
                        (0, uploaded) => format!("Phone synced: {uploaded} note(s) sent"),
                        (applied, uploaded) => format!(
                            "Phone synced: {applied} change(s) from your phone, {uploaded} note(s) sent"
                        ),
                    };
                    cx.emit(ManualSyncFinished {
                        message: message.into(),
                        icon: IconName::Check,
                    });
                }
                None
            }
            Err(JobFailure {
                job,
                error,
                progress,
            }) => {
                if let Some(state) = progress {
                    self.state = state;
                }
                // Put the work back so the retry sees the same paths.
                self.pending.catch_up |= job.catch_up;
                self.pending.drain |= job.drain;
                self.pending.dirty.extend(job.dirty);
                self.pending.removed.extend(job.removed);
                let delay = self.retry_delay;
                self.retry_delay = (self.retry_delay * 2).min(RETRY_CEILING);
                match sync_error(&error).map(|e| e.code.as_str()) {
                    Some("plus_lapsed") => {
                        self.status = PhoneSyncState::Paused;
                        self.pending = Job::default();
                        None
                    }
                    Some("unauthorized") | Some("revoked") => {
                        log::warn!("Thock: the Plus credential no longer works: {error:#}");
                        self.stop_session(PhoneSyncState::Failing {
                            error: format!("{error:#}").into(),
                        });
                        cx.emit(ManualSyncFinished {
                            message: format!("Phone sync stopped: {error:#}").into(),
                            icon: IconName::Warning,
                        });
                        None
                    }
                    Some("vault_missing") => {
                        // The server copy is gone (lapse sweeper, or turned
                        // off elsewhere); pairing again starts over.
                        self.stop_session(PhoneSyncState::Off);
                        None
                    }
                    _ => {
                        log::warn!("Thock: vault sync failed: {error:#}");
                        self.status = PhoneSyncState::Failing {
                            error: format!("{error:#}").into(),
                        };
                        let news = self.failure_is_news();
                        if announce {
                            cx.emit(ManualSyncFinished {
                                message: format!("Phone sync failed: {error:#}").into(),
                                icon: IconName::Warning,
                            });
                        } else if news {
                            cx.emit(ManualSyncFinished {
                                message: format!(
                                    "Phone sync keeps failing and will keep trying: {error:#}"
                                )
                                .into(),
                                icon: IconName::Warning,
                            });
                        }
                        Some(delay)
                    }
                }
            }
        };
        cx.notify();
        delay
    }

    /// Counts a failed pass and says whether it is the one to announce: once
    /// per run of failures, after enough of them that it isn't a blip.
    fn failure_is_news(&mut self) -> bool {
        self.failures_in_a_row += 1;
        self.failures_in_a_row == FAILURES_BEFORE_WARNING
    }

    /// Drains the phone's queue every `POLL_INTERVAL`. The desk polls rather
    /// than hold the change feed: an open stream keeps the server's Cloud Run
    /// instance billed for its whole length.
    fn start_polling(&mut self, cx: &mut Context<Self>) {
        self.poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let polling = this.update(cx, |service, cx| {
                    if service.session.is_none() {
                        return false;
                    }
                    service.pending.drain = true;
                    service.schedule_work(cx);
                    true
                });
                if !matches!(polling, Ok(true)) {
                    return;
                }
            }
        }));
    }

    /// `thock::ConnectPhone`: makes sure a key and a server vault exist, then
    /// mints a pairing code. The modal renders the returned URL as a QR.
    pub fn begin_pairing(&mut self, cx: &mut Context<Self>) -> Task<Result<PairingInvite>> {
        let http = cx.http_client();
        let device_name = plus::device_label();
        let existing = self.session.clone();
        cx.spawn(async move |this, cx| {
            let base_url = cx
                .background_spawn(async move { plus::backend_url() })
                .await;
            let (api, key, key_check) = match existing {
                Some(session) => (session.api, session.key, session.key_check),
                None => {
                    let credential = plus::read_credential(cx).await?.ok_or_else(|| {
                        anyhow!("Connect Thock Plus first; your phone's copy lives there.")
                    })?;
                    let key = match read_vault_key(cx).await? {
                        Some(key) => key,
                        None => {
                            let key: [u8; 32] = rand::random();
                            write_vault_key(&key, cx).await?;
                            key
                        }
                    };
                    let key_check = thock_sync_core::key_check(&key);
                    (
                        SyncApi::new(http, base_url.clone(), credential)
                            .with_timeouts(cx.background_executor().clone()),
                        key,
                        key_check,
                    )
                }
            };
            let ensured = api.ensure_vault(&device_name, &key_check).await;
            match ensured {
                Ok(_) => {}
                Err(error) if sync_error(&error).is_some_and(|e| e.code == "key_mismatch") => {
                    // The server holds files under a key this machine lost;
                    // re-pairing rotates it (`v34-vault-sync.md` §7.1).
                    api.reset_vault(&key_check).await?;
                }
                Err(error) => return Err(error),
            }
            let pairing = api.create_pairing().await?;
            let url = pairing_url(&pairing.code, &key, &base_url);
            this.update(cx, |service, cx| {
                if service.session.is_none() {
                    service.start_session(api, key, cx);
                } else {
                    service.pending.catch_up = true;
                    service.schedule_work(cx);
                }
            })?;
            Ok(PairingInvite {
                url,
                expires_at: pairing.expires_at,
                started_at: Instant::now(),
            })
        })
    }

    /// Re-reads the vault summary (devices, quota); the pairing modal polls
    /// this to notice the phone arriving.
    pub fn refresh_info(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let fetched = cx
                .background_spawn(async move { session.api.vault().await })
                .await;
            this.update(cx, |service, cx| {
                match fetched {
                    Ok(info) => {
                        let was_unpaired = service.phone().is_none();
                        let paused = info.is_lapsed();
                        service.info = Some(info);
                        if paused {
                            service.status = PhoneSyncState::Paused;
                        } else if was_unpaired && service.phone().is_some() {
                            // A phone just paired: send everything it may be
                            // missing and pick up what it already wrote.
                            service.status = PhoneSyncState::Working;
                            service.pending.catch_up = true;
                            service.pending.drain = true;
                            service.schedule_work(cx);
                        } else if matches!(service.status, PhoneSyncState::PhoneNotConnected)
                            && service.phone().is_some()
                        {
                            service.status = PhoneSyncState::UpToDate { at: Instant::now() };
                        }
                    }
                    Err(error) => log::debug!("Thock: couldn't read the vault summary: {error:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// `thock::DisconnectPhone`: revokes the phone's credential at the
    /// server. The copy stays for the next pairing.
    fn disconnect_phone(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let Some(phone) = self.phone().cloned() else {
            cx.emit(ManualSyncFinished {
                message: "No phone is connected to this vault".into(),
                icon: IconName::Info,
            });
            return;
        };
        cx.spawn(async move |this, cx| {
            let revoked = cx
                .background_spawn(async move { session.api.revoke_device(&phone.device_id).await })
                .await;
            this.update(cx, |service, cx| {
                match revoked {
                    Ok(()) => {
                        if let Some(info) = &mut service.info {
                            info.devices.retain(|device| device.role != "phone");
                        }
                        service.status = PhoneSyncState::PhoneNotConnected;
                        cx.emit(ManualSyncFinished {
                            message: "Phone disconnected".into(),
                            icon: IconName::Check,
                        });
                    }
                    Err(error) => cx.emit(ManualSyncFinished {
                        message: format!("Couldn't disconnect the phone: {error:#}").into(),
                        icon: IconName::Warning,
                    }),
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    /// `thock::TurnVaultSyncOff`: deletes the server copy, forgets the key
    /// and this desk's record. Nothing in the vault changes.
    pub(crate) fn turn_off(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let Some(vault) = self.vault.clone() else {
            return;
        };
        let fs = self.project.read(cx).fs().clone();
        self.stop_session(PhoneSyncState::Off);
        self.info = None;
        self.state = LocalState::default();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result: Result<()> = async {
                session.api.delete_vault().await?;
                delete_vault_key(cx).await?;
                // The vault may have moved while the server was asked. The
                // file is the copy's then.
                ensure!(
                    !vault_role::is_copy_on_disk(&fs, &vault.root).await?,
                    "another computer owns this vault now"
                );
                let state_path = vault.root.join(STATE_FILE);
                if fs.is_file(&state_path).await {
                    fs.remove_file(&state_path, RemoveOptions::default())
                        .await?;
                }
                Ok(())
            }
            .await;
            this.update(cx, |_, cx| {
                let event = match result {
                    Ok(()) => ManualSyncFinished {
                        message: "The copy kept for your phone was deleted".into(),
                        icon: IconName::Check,
                    },
                    Err(error) => ManualSyncFinished {
                        message: format!("Couldn't turn phone sync off: {error:#}").into(),
                        icon: IconName::Warning,
                    },
                };
                cx.emit(event);
            })
        })
        .detach_and_log_err(cx);
    }

    #[cfg(test)]
    fn configure_for_test(
        &mut self,
        vault: Vault,
        api: SyncApi,
        key: [u8; 32],
        cx: &mut Context<Self>,
    ) {
        self.vault = Some(vault);
        self.start_task = None;
        self.session = Some(Session {
            api,
            key_check: thock_sync_core::key_check(&key),
            key,
        });
        self.status = PhoneSyncState::Working;
        self.pending.catch_up = true;
        self.pending.drain = true;
        self.schedule_work(cx);
        self.start_polling(cx);
    }
}

/// Makes `service` the one `service_for_project` answers with, as `init`
/// does for a window's project.
#[cfg(test)]
pub(crate) fn register_for_test(
    project: &Entity<Project>,
    service: Entity<VaultSyncService>,
    cx: &mut App,
) {
    cx.default_global::<GlobalVaultSyncServices>()
        .0
        .insert(project.entity_id(), service);
}

// --- the worker ---

#[allow(clippy::too_many_arguments)]
async fn run_job(
    this: &gpui::WeakEntity<VaultSyncService>,
    job: Job,
    session: Session,
    vault: Vault,
    fs: Arc<dyn Fs>,
    mut state: LocalState,
    info: Option<VaultInfo>,
    not_sent: (Vec<SkippedFile>, Vec<String>),
    cx: &mut AsyncApp,
) -> Result<JobOutcome, JobFailure> {
    let saved_state = state.clone();
    let mut dirty = job.dirty.clone();
    let mut removed = job.removed.clone();
    // Only a catch-up looks at every file, so any other pass keeps what the
    // last one listed as not sent, apart from the paths it handles itself.
    let (mut skipped, mut held_back) = if job.catch_up {
        (Vec::new(), Vec::new())
    } else {
        not_sent
    };

    // Catch up with what changed while Thock was closed (`v34` §10.2).
    if job.catch_up {
        let scan = {
            let fs = fs.clone();
            let root = vault.root.clone();
            let known = state.files.clone();
            let images_dir = vault.config.images.dir.clone();
            cx.background_spawn(async move { scan_vault(&fs, &root, &known, &images_dir).await })
        };
        match scan.await {
            Ok(result) => {
                dirty.extend(result.changed);
                removed.extend(result.removed);
                skipped = result.skipped;
            }
            Err(error) => return Err(JobFailure::new(job, error)),
        }
    }

    // Drain the phone's queue (`v34` §7.5 / contract §10.4).
    let mut applied = 0;
    let mut last_seq = None;
    let mut refused_writes = Vec::new();
    let mut blocked_write = None;
    if job.drain {
        let fetch = {
            let api = session.api.clone();
            let after = state.acked_through_seq;
            cx.background_spawn(async move { fetch_writes(&api, after).await })
        };
        let writes = match fetch.await {
            Ok(writes) => writes,
            Err(error) => return Err(JobFailure::new(job, error)),
        };
        if !writes.is_empty() {
            // One checkpoint per batch, so "undo what the phone did" is a
            // restore away.
            this.update(cx, |service, cx| {
                history::checkpoint_before_ai_write(&service.project, cx)
            })
            .ok();
            let batch = apply_writes(this, &fs, &vault, session.key, writes, cx).await;
            dirty.extend(batch.changed);
            removed.extend(batch.vacated);
            applied = batch.applied;
            last_seq = batch.last;
            refused_writes = batch.refused;
            blocked_write = batch.blocked;
        } else {
            this.update(cx, |service, cx| service.set_waiting_for(None, cx))
                .ok();
        }
    }

    skipped.retain(|file| !dirty.contains(&file.path) && !removed.contains(&file.path));
    held_back.retain(|path| !dirty.contains(path) && !removed.contains(path));

    // Upload what changed, tombstone what vanished.
    let upload = {
        let api = session.api.clone();
        let key = session.key;
        let fs = fs.clone();
        let root = vault.root.clone();
        let images_dir = vault.config.images.dir.clone();
        let quota = info
            .as_ref()
            .map(|info| (info.quota_bytes, info.used_bytes))
            .unwrap_or((0, 0));
        cx.background_spawn(async move {
            let mut uploaded = 0;
            let mut used = quota.1;
            let sent: Result<()> = async {
                for path in &dirty {
                    let abs = root.join(path);
                    let bytes = match fs.load_bytes(&abs).await {
                        Ok(bytes) => bytes,
                        // Changed and gone before we got to it: the Removed
                        // event will follow, or the next catch-up tombstones it.
                        Err(_) => continue,
                    };
                    if let Some(reason) =
                        unsendable_reason(&bytes, is_syncable_image_path(path, &images_dir))
                    {
                        skipped.push(SkippedFile {
                            path: path.clone(),
                            reason,
                        });
                        continue;
                    }
                    let hash = plaintext_hash(&bytes);
                    let record = state.files.get(path).cloned();
                    if record.as_ref().is_some_and(|r| r.plaintext_hash == hash) {
                        continue;
                    }
                    let is_new = record.is_none();
                    if is_new && quota.0 > 0 && path.starts_with("reference/") {
                        let envelope_size = bytes.len() as u64 + 32;
                        if used + envelope_size > quota.0 {
                            held_back.push(path.clone());
                            continue;
                        }
                    }
                    let expected = record.as_ref().map(|r| r.version).unwrap_or(0);
                    let record = match upload_file(&api, &key, path, expected, &bytes, hash).await {
                        Ok(record) => record,
                        Err(error) => match file_refusal(&error) {
                            Some(reason) => {
                                log::warn!("Thock: {path} was not sent: {error:#}");
                                skipped.push(SkippedFile {
                                    path: path.clone(),
                                    reason,
                                });
                                continue;
                            }
                            None => return Err(error),
                        },
                    };
                    used += bytes.len() as u64 + 32;
                    state.cursor = state.cursor.max(record.version);
                    state.files.insert(path.clone(), record);
                    uploaded += 1;
                }
                for path in &removed {
                    let Some(record) = state.files.get(path).cloned() else {
                        continue;
                    };
                    let mut attempt = api.tombstone(path, record.version).await;
                    if let Err(error) = &attempt
                        && let Some(e) = sync_error(error)
                        && e.code == "stale_version"
                    {
                        let current = e.current_version.unwrap_or(record.version);
                        attempt = api.tombstone(path, current).await;
                    }
                    let version = match attempt {
                        Ok(version) => version,
                        // The server never had the path, lost it, or would
                        // never have taken it: nothing there to delete.
                        Err(error)
                            if sync_error(&error).is_some_and(|e| e.code == "not_found")
                                || file_refusal(&error).is_some() =>
                        {
                            record.version
                        }
                        Err(error) => return Err(error),
                    };
                    state.cursor = state.cursor.max(version);
                    state.files.remove(path);
                }
                Ok(())
            }
            .await;
            (state, uploaded, skipped, held_back, sent)
        })
    };
    let (mut state, uploaded, skipped, held_back, sent) = upload.await;
    if let Err(error) = sent {
        let progress = keep_progress(&fs, &vault.root, state, &saved_state).await;
        return Err(JobFailure {
            job,
            error,
            progress,
        });
    }

    // Ack only after the snapshots carrying the writes' effects are up.
    let published = state.clone();
    // A pass that published and acked nothing (most minute polls, and the
    // echo of a file this desk just wrote) asks for the summary only when
    // the last one could be out of date in a way the status row shows;
    // every request counts against the service's free allowance.
    let quiet = !job.catch_up && last_seq.is_none() && state == saved_state;
    let known = info.filter(|info| quiet && !info.is_lapsed() && info.phone().is_some());
    let finish = {
        let api = session.api.clone();
        cx.background_spawn(async move {
            if let Some(seq) = last_seq {
                let acked = api.ack(seq).await?;
                state.acked_through_seq = acked.through_seq;
                state.cursor = state.cursor.max(acked.at_version);
            }
            let info = match known {
                Some(info) => info,
                None => api.vault().await?,
            };
            Ok::<_, anyhow::Error>((state, info))
        })
    };
    let (state, info) = match finish.await {
        Ok(result) => result,
        Err(error) => {
            let progress = keep_progress(&fs, &vault.root, published, &saved_state).await;
            return Err(JobFailure {
                job,
                error,
                progress,
            });
        }
    };
    // Most minute polls find nothing; don't touch the vault for them.
    if state != saved_state
        && let Err(error) = save_state(&fs, &vault.root, &state).await
    {
        return Err(JobFailure::new(job, error));
    }
    Ok(JobOutcome {
        state,
        info: Some(info),
        applied,
        uploaded,
        skipped,
        held_back,
        refused: refused_writes,
        blocked: blocked_write,
    })
}

/// Records what a pass published before it failed, so the retry starts
/// where the pass stopped instead of sending those notes again.
async fn keep_progress(
    fs: &Arc<dyn Fs>,
    root: &Path,
    state: LocalState,
    saved_state: &LocalState,
) -> Option<LocalState> {
    if &state == saved_state {
        return None;
    }
    match save_state(fs, root, &state).await {
        Ok(()) => Some(state),
        Err(error) => {
            log::warn!("Thock: couldn't record what was sent: {error:#}");
            None
        }
    }
}

struct ScanResult {
    changed: BTreeSet<String>,
    removed: BTreeSet<String>,
    skipped: Vec<SkippedFile>,
}

/// Hashes every allow-listed file against the local record. Mtime is not
/// trusted (`v34` §10.2).
async fn scan_vault(
    fs: &Arc<dyn Fs>,
    root: &Path,
    known: &BTreeMap<String, FileRecord>,
    images_dir: &str,
) -> Result<ScanResult> {
    let mut changed = BTreeSet::new();
    let mut skipped = Vec::new();
    let mut seen = BTreeSet::new();
    // A folder that can't be listed says nothing about its files, so they
    // are not tombstoned on the strength of it.
    let mut unlisted = Vec::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(dir) = directories.pop() {
        let mut entries = match fs.read_dir(&dir).await {
            Ok(entries) => entries,
            Err(error) => {
                log::warn!("Thock: couldn't list {}: {error:#}", dir.display());
                // The root, or a folder we can't name, covers everything.
                unlisted.push(match relative_path(root, &dir) {
                    Some(rel) if !rel.is_empty() => format!("{rel}/"),
                    _ => String::new(),
                });
                continue;
            }
        };
        while let Some(entry) = entries.next().await {
            let Ok(abs) = entry else {
                continue;
            };
            let Some(rel) = relative_path(root, &abs) else {
                continue;
            };
            let Some(metadata) = fs.metadata(&abs).await.ok().flatten() else {
                continue;
            };
            if metadata.is_dir {
                if !SKIPPED_DIRS.contains(&rel.as_str()) {
                    directories.push(abs);
                }
                continue;
            }
            let is_image = is_syncable_image_path(&rel, images_dir);
            if metadata.is_symlink || (!is_image && !is_syncable_path(&rel)) {
                continue;
            }
            // Still present, so never tombstoned: a file that grew too large
            // stays on the phone as it was, as "not synced" (`v34` §6.1).
            seen.insert(rel.clone());
            if metadata.len > MAX_FILE_BYTES {
                skipped.push(SkippedFile {
                    path: rel,
                    reason: "too large to send (over 2 MB)".into(),
                });
                continue;
            }
            let Ok(bytes) = fs.load_bytes(&abs).await else {
                continue;
            };
            if let Some(reason) = unsendable_reason(&bytes, is_image) {
                skipped.push(SkippedFile { path: rel, reason });
                continue;
            }
            let hash = plaintext_hash(&bytes);
            if known
                .get(&rel)
                .is_none_or(|record| record.plaintext_hash != hash)
            {
                changed.insert(rel);
            }
        }
    }
    let removed = known
        .keys()
        .filter(|path| !seen.contains(*path))
        .filter(|path| {
            !unlisted
                .iter()
                .any(|prefix| path.starts_with(prefix.as_str()))
        })
        .cloned()
        .collect();
    Ok(ScanResult {
        changed,
        removed,
        skipped,
    })
}

fn relative_path(root: &Path, abs: &Path) -> Option<String> {
    let rel = abs.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in rel.components() {
        parts.push(component.as_os_str().to_str()?.to_string());
    }
    Some(parts.join("/"))
}

/// Why a file stays on the desk: over the size limit, or not text where
/// text is expected. A picture in the images folder is bytes by nature
/// (V39 §6.1) and skips the second check.
fn unsendable_reason(bytes: &[u8], is_image: bool) -> Option<SharedString> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Some("too large to send (over 2 MB)".into());
    }
    if !is_image && std::str::from_utf8(bytes).is_err() {
        return Some("not a text file".into());
    }
    None
}

async fn fetch_writes(api: &SyncApi, after: u64) -> Result<Vec<WriteRow>> {
    let mut writes = Vec::new();
    let mut after = after;
    loop {
        let page = api.writes_after(after).await?;
        let Some(last) = page.writes.last().map(|row| row.seq) else {
            break;
        };
        after = last;
        writes.extend(page.writes);
        if !page.has_more {
            break;
        }
    }
    writes.sort_by_key(|row| row.seq);
    Ok(writes)
}

/// Encrypts and publishes one file; a `409` means this desk's record was
/// behind, and the content on disk wins (contract §6.3).
async fn upload_file(
    api: &SyncApi,
    key: &[u8; 32],
    path: &str,
    expected_version: u64,
    bytes: &[u8],
    hash: String,
) -> Result<FileRecord> {
    let mut expected = expected_version;
    for attempt in 0..2 {
        let blob_id = new_blob_id();
        let envelope = thock_sync_core::seal(
            key,
            SealContext::File {
                path: path.to_string(),
                blob_id: blob_id.clone(),
            },
            bytes,
        );
        let content_hash = thock_sync_core::content_hash(&envelope);
        let begun = api
            .begin_upload(path, expected, &blob_id, envelope.len(), &content_hash)
            .await;
        let ticket = match begun {
            Ok(ticket) => ticket,
            Err(error) => match sync_error(&error) {
                Some(e) if e.code == "stale_version" && attempt == 0 => {
                    expected = e.current_version.unwrap_or(expected);
                    continue;
                }
                _ => return Err(error),
            },
        };
        api.put_blob(&ticket.upload, envelope).await?;
        match api.commit(path, expected, &blob_id).await {
            Ok(version) => {
                return Ok(FileRecord {
                    version,
                    blob_id,
                    plaintext_hash: hash,
                });
            }
            Err(error) => match sync_error(&error) {
                Some(e) if e.code == "stale_version" && attempt == 0 => {
                    expected = e.current_version.unwrap_or(expected);
                    continue;
                }
                _ => return Err(error),
            },
        }
    }
    bail!("the Thock Plus service kept refusing the version of {path}")
}

/// What applying a batch of the phone's writes did.
#[derive(Default)]
struct AppliedBatch {
    changed: BTreeSet<String>,
    vacated: BTreeSet<String>,
    applied: usize,
    /// The last write handled. The ack covers only those, so a write that
    /// stopped the batch and those after it stay queued.
    last: Option<u64>,
    refused: Vec<String>,
    blocked: Option<anyhow::Error>,
}

/// Applies the phone's writes in the order they were queued, and stops at the
/// first one that has to wait.
async fn apply_writes(
    this: &gpui::WeakEntity<VaultSyncService>,
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    key: [u8; 32],
    writes: Vec<WriteRow>,
    cx: &mut AsyncApp,
) -> AppliedBatch {
    let mut batch = AppliedBatch::default();
    trim_applied_log(this, fs, vault, cx).await;
    let mut waiting_for = None;
    for row in writes {
        let (seq, path) = (row.seq, row.path.clone());
        match apply_write(this, fs, vault, key, row, cx).await {
            Ok(result) => {
                if let Some(path) = result.changed {
                    batch.changed.insert(path);
                    batch.applied += 1;
                }
                if let Some(path) = result.removed {
                    batch.vacated.insert(path);
                }
            }
            Err(ApplyFailure::Refused(error)) => {
                log::warn!("Thock: skipping write {seq} for {path}: {error:#}");
                batch.refused.push(path);
            }
            Err(ApplyFailure::Vault(error)) => {
                log::warn!("Thock: couldn't apply write {seq} to {path}: {error:#}");
                batch.blocked = Some(error.context(format!(
                    "a change from your phone to {path} couldn't be saved"
                )));
                break;
            }
            Err(ApplyFailure::Unsupported(error)) => {
                log::warn!(
                    "Thock: holding write {seq} for {path} until this desk is updated: {error:#}"
                );
                batch.blocked = Some(error.context(format!(
                    "a change from your phone to {path} needs a newer Thock on this desk. Update Thock to apply it"
                )));
                break;
            }
            Err(ApplyFailure::Waiting) => {
                waiting_for = Some(path);
                break;
            }
        }
        batch.last = Some(batch.last.map_or(seq, |last| last.max(seq)));
    }
    this.update(cx, |service, cx| service.set_waiting_for(waiting_for, cx))
        .ok();
    batch
}

/// Drops the log's old lines, at most once a day.
async fn trim_applied_log(
    this: &gpui::WeakEntity<VaultSyncService>,
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    cx: &mut AsyncApp,
) {
    let now = Utc::now();
    let is_due = this.update(cx, |service, cx| {
        // The owner's record keeps the log in memory and tidies it itself.
        if owner_sync::for_project(&service.project, cx).is_some() {
            return false;
        }
        let is_due = service
            .applied_log_trimmed_at
            .is_none_or(|at| now - at >= TimeDelta::days(1));
        if is_due {
            service.applied_log_trimmed_at = Some(now);
        }
        is_due
    });
    if matches!(is_due, Ok(true)) {
        let fs = fs.clone();
        let root = vault.root.clone();
        // An old line does no harm, so this doesn't stop the writes.
        cx.background_spawn(async move { drop_old_applied(&fs, &root, now).await })
            .await
            .log_err();
    }
}

/// What applying a write did on disk: the file to upload, and the path a
/// move left empty, to tombstone.
#[derive(Debug, Default)]
struct AppliedWrite {
    changed: Option<String>,
    removed: Option<String>,
}

/// What a write makes of the file it names, worked out from the file as it
/// was read and not yet carried out.
struct PlannedWrite {
    /// The hash of the content the plan starts from; `None` for no file.
    before: Option<String>,
    after: String,
    change: FileChange,
    result: AppliedWrite,
}

/// Applies one queued write, through the note's editor if it is open. A note
/// with unsaved text is saved once its writer pauses, and the write is then
/// applied to the saved text.
async fn apply_write(
    this: &gpui::WeakEntity<VaultSyncService>,
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    key: [u8; 32],
    row: WriteRow,
    cx: &mut AsyncApp,
) -> Result<AppliedWrite, ApplyFailure> {
    let images_dir = vault.config.images.dir.clone();
    let write = cx
        .background_spawn(async move { open_write(&key, &row, &images_dir) })
        .await?;
    let write = Arc::new(write);
    let abs = vault.root.join(&write.path);
    let project = this
        .read_with(cx, |service, _| service.project.clone())
        .map_err(ApplyFailure::Vault)?;
    let mut checks_left = TYPING_PAUSE_CHECKS;
    // Every turn but the first follows somebody else changing the file.
    for _ in 0..=TYPING_PAUSE_CHECKS {
        if cx.update(|cx| sync_write::has_unsaved_text(&project, &abs, cx)) {
            this.update(cx, |service, cx| {
                service.set_waiting_for(Some(write.path.clone()), cx)
            })
            .ok();
            if !save_after_pause(&project, &abs, &mut checks_left, cx)
                .await
                .map_err(ApplyFailure::Vault)?
            {
                return Err(ApplyFailure::Waiting);
            }
            this.update(cx, |service, cx| service.set_waiting_for(None, cx))
                .ok();
        }
        // Held until the file and its row are in place: with other computers
        // editing the vault, their changes and the phone's take turns.
        let mut turn = owner_sync::take_turn(&project, cx).await;
        let plan = {
            let fs = fs.clone();
            let vault = vault.clone();
            let write = write.clone();
            cx.background_spawn(async move { plan_write(&fs, &vault, &write).await })
        };
        let Some(plan) = plan.await? else {
            return Ok(AppliedWrite::default());
        };
        let record = AppliedRecord::SmallWrite(SmallWriteRecord {
            at: Utc::now(),
            path: write.path.clone(),
            before: plan.before.clone(),
            after: plan.after,
            write: (*write).clone(),
        });
        // Before the file: a line whose change never happened leads nowhere,
        // a change without its line could not be told from an edit by hand.
        match &mut turn {
            Some(turn) => turn.append(record).await,
            None => append_applied(fs, &vault.root, record).await,
        }
        .map_err(ApplyFailure::Vault)?;
        let outcome = change_file(&project, &abs, plan.before.as_deref(), plan.change, cx)
            .await
            .map_err(ApplyFailure::Vault)?;
        if outcome == FileChangeOutcome::Done {
            if let Some(turn) = &mut turn {
                let touched = [&plan.result.changed, &plan.result.removed];
                let touched = touched.into_iter().flatten().cloned().collect();
                turn.record(touched).await.log_err();
            }
            return Ok(plan.result);
        }
    }
    Err(ApplyFailure::Waiting)
}

/// What `write` does to the vault as it is now; `None` when that is nothing.
async fn plan_write(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    write: &Write,
) -> Result<Option<PlannedWrite>, ApplyFailure> {
    match &write.operation {
        Operation::PutFile {
            content_base64,
            content_hash,
        } => plan_put_file(fs, vault, write, content_base64, content_hash).await,
        Operation::MoveFile { to } => plan_move_file(fs, vault, write, to).await,
        _ => plan_text_write(fs, vault, write).await,
    }
}

/// A picture from the phone (V39 §6.3): decoded, checked against its hash,
/// and written only where nothing is. A file already there, whatever its
/// bytes, is left alone; pictures are immutable and a new one is a new name.
async fn plan_put_file(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    write: &Write,
    content_base64: &str,
    content_hash: &str,
) -> Result<Option<PlannedWrite>, ApplyFailure> {
    if !is_syncable_image_path(&write.path, &vault.config.images.dir) {
        return Err(ApplyFailure::Refused(anyhow!(
            "a picture can only land in the images folder"
        )));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(content_base64.trim())
        .context("the picture isn't valid base64")
        .map_err(ApplyFailure::Refused)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(ApplyFailure::Refused(anyhow!("the picture is over 2 MB")));
    }
    if plaintext_hash(&bytes) != content_hash {
        return Err(ApplyFailure::Refused(anyhow!(
            "the picture's bytes don't match its hash"
        )));
    }
    let abs = vault.root.join(&write.path);
    if fs.is_file(&abs).await {
        let existing = fs.load_bytes(&abs).await.map_err(ApplyFailure::Vault)?;
        if plaintext_hash(&existing) != content_hash {
            log::warn!(
                "Thock: {} is already there with other bytes; the phone's picture is not written",
                write.path
            );
        }
        return Ok(None);
    }
    Ok(Some(PlannedWrite {
        before: None,
        after: content_hash.to_string(),
        change: FileChange::Write(bytes),
        result: AppliedWrite {
            changed: Some(write.path.clone()),
            removed: None,
        },
    }))
}

/// A rename from the phone (V40 §6.1): into the inbox archive only, never
/// over a file that is there, never from one that is not. A source the desk
/// already filed is a no-op, so a move never resurrects a note.
async fn plan_move_file(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    write: &Write,
    to: &str,
) -> Result<Option<PlannedWrite>, ApplyFailure> {
    if !is_syncable_path(to)
        || !PHONE_MOVE_DESTINATIONS
            .iter()
            .any(|folder| to.starts_with(folder))
    {
        return Err(ApplyFailure::Refused(anyhow!(
            "the move's destination isn't one the phone may write"
        )));
    }
    let from = vault.root.join(&write.path);
    let destination = vault.root.join(to);
    if !fs.is_file(&from).await {
        return Ok(None);
    }
    if fs.is_file(&destination).await {
        log::warn!(
            "Thock: {to} is already there; {} stays where it is for the desk to file",
            write.path
        );
        return Ok(None);
    }
    let content = fs.load_bytes(&from).await.map_err(ApplyFailure::Vault)?;
    let hash = content_hash(&content);
    Ok(Some(PlannedWrite {
        before: Some(hash.clone()),
        after: hash,
        change: FileChange::MoveTo(destination),
        result: AppliedWrite {
            changed: Some(to.to_string()),
            removed: Some(write.path.clone()),
        },
    }))
}

fn open_write(key: &[u8; 32], row: &WriteRow, images_dir: &str) -> Result<Write, ApplyFailure> {
    let envelope = base64::engine::general_purpose::STANDARD
        .decode(row.payload.trim())
        .context("the write's payload isn't valid base64")
        .map_err(ApplyFailure::Refused)?;
    let plaintext = thock_sync_core::open(
        key,
        SealContext::Write {
            client_id: row.client_id.clone(),
        },
        &envelope,
    )
    .map_err(|error| ApplyFailure::Refused(anyhow!("the write couldn't be decrypted: {error}")))?;
    let json = std::str::from_utf8(&plaintext)
        .context("the write isn't UTF-8")
        .map_err(ApplyFailure::Refused)?;
    let write = thock_sync_core::parse_write(json).map_err(|error| {
        if error.needs_newer_reader() {
            ApplyFailure::Unsupported(anyhow!("{error}"))
        } else {
            ApplyFailure::Refused(anyhow!("the write isn't readable: {error}"))
        }
    })?;
    if write.path != row.path || write.client_id != row.client_id {
        return Err(ApplyFailure::Refused(anyhow!(
            "the write names a different path or id than its row"
        )));
    }
    if !is_syncable_path(&write.path) && !is_syncable_image_path(&write.path, images_dir) {
        return Err(ApplyFailure::Refused(anyhow!(
            "the write targets a path that doesn't sync"
        )));
    }
    Ok(write)
}

/// A change to the text of a note, by the rules the phone shares.
async fn plan_text_write(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    write: &Write,
) -> Result<Option<PlannedWrite>, ApplyFailure> {
    let abs = vault.root.join(&write.path);
    let existing = if fs.is_file(&abs).await {
        let bytes = fs.load_bytes(&abs).await.map_err(ApplyFailure::Vault)?;
        // The desk never sends a file that isn't UTF-8, so a phone write
        // against one can't be meaningful; waiting would block the queue.
        let text = String::from_utf8(bytes)
            .map_err(|_| ApplyFailure::Refused(anyhow!("{} isn't a text file", write.path)))?;
        Some(text)
    } else {
        None
    };
    let seed = if existing.is_none() && write.create_from_template() {
        template_seed(fs, vault, &write.path).await
    } else {
        None
    };
    let applied = apply(existing.as_deref(), write, seed.as_deref());
    if applied.outcome == Outcome::Noop || existing.as_deref() == Some(applied.text.as_str()) {
        return Ok(None);
    }
    Ok(Some(PlannedWrite {
        before: existing.map(|text| content_hash(text.as_bytes())),
        after: content_hash(applied.text.as_bytes()),
        change: FileChange::Write(applied.text.into_bytes()),
        result: AppliedWrite {
            changed: Some(write.path.clone()),
            removed: None,
        },
    }))
}

/// The expanded daily or weekly template for a note the phone asked to
/// create (`v34` §8.2 rule 1), the title line of a health log (V59 §11.3),
/// or `None` when `path` is none of them.
async fn template_seed(fs: &Arc<dyn Fs>, vault: &Vault, path: &str) -> Option<String> {
    if let Some(seed) = thock_sync_core::health_log_seed(path) {
        return Some(seed);
    }
    let abs = vault.root.join(path);
    let (kind, date) = note_kind_and_date(vault, &abs)?;
    let template = fs.load(&vault.template_path(kind)).await.ok()?;
    let title = abs.file_stem()?.to_str()?.to_string();
    Some(expand_template(
        &template,
        date,
        Local::now().time(),
        &title,
    ))
}

fn note_kind_and_date(vault: &Vault, abs: &Path) -> Option<(NoteKind, chrono::NaiveDate)> {
    if let Some(date) = vault.daily_note_date(abs) {
        return Some((NoteKind::Daily, date));
    }
    let weekly_dir = vault.root.join(&vault.config.weekly.dir);
    let relative = abs.strip_prefix(&weekly_dir).ok()?.to_str()?;
    let stem = relative.strip_suffix(".md")?;
    parse_date(stem, &vault.config.weekly.filename).map(|date| (NoteKind::Weekly, date))
}

/// What `Write` needs to expose for the desk; kept as a trait so a core
/// rename is one edit here.
trait WriteExt {
    fn create_from_template(&self) -> bool;
}

impl WriteExt for Write {
    fn create_from_template(&self) -> bool {
        matches!(
            &self.operation,
            Operation::Append {
                create_from_template: true,
                ..
            }
        )
    }
}

#[cfg(test)]
mod live_server;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use editor::Editor;
    use fs::FakeFs;
    use gpui::{Focusable as _, TestAppContext, VisualTestContext};
    use http_client::{FakeHttpClient, Response};
    use settings::SettingsStore;
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Mutex;
    use thock_sync_core::{Heading, Placement};

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
    }

    fn test_vault() -> Vault {
        Vault {
            root: PathBuf::from("/vault"),
            config: crate::vault::VaultConfig::default(),
        }
    }

    pub(crate) const KEY: [u8; 32] = [7u8; 32];

    #[derive(Default)]
    struct StubFile {
        version: u64,
        blob_id: String,
        deleted: bool,
    }

    /// An in-memory backend implementing contract §6 well enough for the
    /// desk's flows: versions from one counter, `409` on a stale expected
    /// version, blobs behind opaque URLs, a write queue and its ack.
    #[derive(Default)]
    pub(crate) struct StubServer {
        next_version: u64,
        files: BTreeMap<String, StubFile>,
        blobs: HashMap<String, Vec<u8>>,
        pending_uploads: HashMap<String, (String, u64)>,
        writes: Vec<(u64, String, String, String)>,
        acked_through: u64,
        acked_at_version: u64,
        requests: Vec<String>,
        pub(crate) phone_paired: bool,
        /// Answer every call as if the server copy were deleted.
        vault_gone: bool,
        /// Holds the next `GET /v1/vault/writes` until the sender fires.
        writes_gate: Option<futures::channel::oneshot::Receiver<()>>,
        /// Holds the answer to the next `DELETE /v1/vault` the same way.
        pub(crate) delete_gate: Option<futures::channel::oneshot::Receiver<()>>,
        /// Answer every call with a 503.
        pub(crate) unavailable: bool,
        /// Paths whose upload is always refused, with the status and code.
        refused: HashMap<String, (u16, &'static str)>,
        /// Paths whose next upload fails with a 503, once.
        fails_once: BTreeSet<String>,
        pub(crate) agents: crate::agent_credential::tests::StubAgents,
    }

    impl StubServer {
        pub(crate) fn queue_write(&mut self, path: &str, client_id: &str, write_json: &str) -> u64 {
            let envelope = thock_sync_core::seal(
                &KEY,
                SealContext::Write {
                    client_id: client_id.to_string(),
                },
                write_json.as_bytes(),
            );
            let seq = self.writes.len() as u64 + 1;
            self.writes.push((
                seq,
                client_id.to_string(),
                path.to_string(),
                base64::engine::general_purpose::STANDARD.encode(envelope),
            ));
            seq
        }

        pub(crate) fn plaintext(&self, path: &str) -> Option<String> {
            String::from_utf8(self.plaintext_bytes(path)?).ok()
        }

        /// How many of the phone's changes nobody has said to have applied.
        pub(crate) fn unacknowledged(&self) -> usize {
            let waiting = self.writes.iter().filter(|w| w.0 > self.acked_through);
            waiting.count()
        }

        fn plaintext_bytes(&self, path: &str) -> Option<Vec<u8>> {
            let file = self.files.get(path)?;
            let envelope = self.blobs.get(&file.blob_id)?;
            let bytes = thock_sync_core::open(
                &KEY,
                SealContext::File {
                    path: path.to_string(),
                    blob_id: file.blob_id.clone(),
                },
                envelope,
            )
            .ok()?;
            Some(bytes)
        }

        fn vault_json(&self) -> serde_json::Value {
            let mut devices =
                vec![serde_json::json!({"device_id": "d1", "role": "desk", "name": "desk"})];
            if self.phone_paired {
                devices
                    .push(serde_json::json!({"device_id": "p1", "role": "phone", "name": "phone"}));
            }
            serde_json::json!({
                "vault_id": "v1", "status": "active", "key_check": thock_sync_core::key_check(&KEY),
                "quota_bytes": 209715200, "used_bytes": 0, "file_count": self.files.len(),
                "latest_version": self.next_version,
                "writes": {"pending": self.writes.iter().filter(|w| w.0 > self.acked_through).count(),
                           "latest_seq": self.writes.len(), "acked_through_seq": self.acked_through,
                           "acked_at_version": self.acked_at_version},
                "devices": devices,
            })
        }

        fn handle(&mut self, method: &str, uri: &str, body: &[u8]) -> (u16, Vec<u8>) {
            self.requests.push(format!("{method} {uri}"));
            if self.vault_gone {
                let body = serde_json::json!({"error": "gone", "code": "vault_missing"});
                return (404, body.to_string().into_bytes());
            }
            if self.unavailable {
                let body = serde_json::json!({"error": "down", "code": "unavailable"});
                return (503, body.to_string().into_bytes());
            }
            let path_and_query = uri.trim_start_matches("http://stub");
            let (route, _query) = path_and_query
                .split_once('?')
                .unwrap_or((path_and_query, ""));
            let json = |value: serde_json::Value| (200u16, value.to_string().into_bytes());
            let error = |status: u16, code: &str, extra: serde_json::Value| {
                let mut body = serde_json::json!({"error": code, "code": code});
                if let (Some(obj), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
                    for (k, v) in extra {
                        obj.insert(k.clone(), v.clone());
                    }
                }
                (status, body.to_string().into_bytes())
            };
            let body_json: serde_json::Value =
                serde_json::from_slice(body).unwrap_or(serde_json::Value::Null);
            match (method, route) {
                ("GET", "/v1/vault") => json(self.vault_json()),
                ("DELETE", "/v1/vault") => (204, Vec::new()),
                ("GET", "/v1/vault/writes") => {
                    let writes: Vec<_> = self
                        .writes
                        .iter()
                        .filter(|w| w.0 > self.acked_through)
                        .map(|(seq, client_id, path, payload)| {
                            serde_json::json!({"seq": seq, "client_id": client_id, "path": path,
                                "base_version": 0, "payload": payload, "created_at": ""})
                        })
                        .collect();
                    json(serde_json::json!({"writes": writes, "has_more": false}))
                }
                ("POST", "/v1/vault/writes/ack") => {
                    let through = body_json["through_seq"].as_u64().unwrap_or(0);
                    self.acked_through = self.acked_through.max(through);
                    self.acked_at_version = self.next_version;
                    json(
                        serde_json::json!({"through_seq": self.acked_through, "at_version": self.acked_at_version}),
                    )
                }
                ("PUT", blob) if blob.starts_with("/blobs/") => {
                    let id = blob.trim_start_matches("/blobs/").to_string();
                    self.blobs.insert(id, body.to_vec());
                    (200, Vec::new())
                }
                (_, route) if route.starts_with("/v1/vault/files/") => {
                    let rest = route.trim_start_matches("/v1/vault/files/");
                    let (path, commit) = match rest.strip_suffix("/commit") {
                        Some(path) => (path, true),
                        None => (rest, false),
                    };
                    let path = path.replace("%20", " ");
                    if method == "POST" && !commit {
                        if let Some((status, code)) = self.refused.get(&path) {
                            return error(*status, code, serde_json::Value::Null);
                        }
                        if self.fails_once.remove(&path) {
                            return error(503, "unavailable", serde_json::Value::Null);
                        }
                    }
                    let expected = body_json["expected_version"].as_u64().unwrap_or(0);
                    let current = self.files.get(&path).map(|f| f.version).unwrap_or(0);
                    if expected != current {
                        return error(
                            409,
                            "stale_version",
                            serde_json::json!({"current": {"version": current}}),
                        );
                    }
                    match (method, commit) {
                        ("POST", false) => {
                            let blob_id = body_json["blob_id"].as_str().unwrap_or("").to_string();
                            let size = body_json["size_bytes"].as_u64().unwrap_or(0);
                            self.pending_uploads
                                .insert(blob_id.clone(), (path.clone(), size));
                            json(
                                serde_json::json!({"upload": {"url": format!("http://stub/blobs/{blob_id}"),
                                "method": "PUT", "headers": {"Content-Type": "application/octet-stream"}}}),
                            )
                        }
                        ("POST", true) => {
                            let blob_id = body_json["blob_id"].as_str().unwrap_or("").to_string();
                            let Some((_, size)) = self.pending_uploads.remove(&blob_id) else {
                                return error(422, "blob_missing", serde_json::Value::Null);
                            };
                            if self.blobs.get(&blob_id).map(|b| b.len() as u64) != Some(size) {
                                return error(422, "blob_missing", serde_json::Value::Null);
                            }
                            self.next_version += 1;
                            self.files.insert(
                                path,
                                StubFile {
                                    version: self.next_version,
                                    blob_id,
                                    deleted: false,
                                },
                            );
                            json(serde_json::json!({"version": self.next_version}))
                        }
                        ("DELETE", _) => {
                            let Some(file) = self.files.get_mut(&path) else {
                                return error(404, "not_found", serde_json::Value::Null);
                            };
                            self.next_version += 1;
                            file.version = self.next_version;
                            file.deleted = true;
                            file.blob_id.clear();
                            json(serde_json::json!({"version": self.next_version}))
                        }
                        _ => error(404, "not_found", serde_json::Value::Null),
                    }
                }
                _ => error(404, "not_found", serde_json::Value::Null),
            }
        }
    }

    pub(crate) fn stub_http(server: Arc<Mutex<StubServer>>) -> Arc<dyn HttpClient> {
        FakeHttpClient::create(move |mut request| {
            let server = server.clone();
            async move {
                let method = request.method().to_string();
                let uri = request.uri().to_string();
                let uri = uri.replace(crate::plus::DEFAULT_BACKEND_URL, "http://stub");
                let bearer = request.headers().get("Authorization");
                let bearer = bearer
                    .and_then(|bearer| bearer.to_str().ok()?.strip_prefix("Bearer "))
                    .unwrap_or_default()
                    .to_string();
                let mut body = Vec::new();
                request.body_mut().read_to_end(&mut body).await?;
                let route = uri.trim_start_matches("http://stub");
                let for_agents = server
                    .lock()
                    .unwrap()
                    .agents
                    .handle(&method, route, &bearer, &body);
                if let Some((status, answer)) = for_agents? {
                    return Ok(Response::builder()
                        .status(status)
                        .body(AsyncBody::from(answer.into_bytes()))
                        .unwrap());
                }
                if method == "GET" && uri.contains("/v1/vault/writes") {
                    let gate = server.lock().unwrap().writes_gate.take();
                    if let Some(gate) = gate {
                        gate.await.ok();
                    }
                }
                if method == "DELETE" && route == "/v1/vault" {
                    let gate = server.lock().unwrap().delete_gate.take();
                    if let Some(gate) = gate {
                        gate.await.ok();
                    }
                }
                let (status, bytes) = server.lock().unwrap().handle(&method, &uri, &body);
                Ok(Response::builder()
                    .status(status)
                    .body(AsyncBody::from(bytes))
                    .unwrap())
            }
        })
    }

    /// Vault sync of an open project, with what the keychain has.
    pub(crate) fn attach_for_test(
        project: &Entity<Project>,
        cx: &mut TestAppContext,
    ) -> Entity<VaultSyncService> {
        let service = cx.new(|cx| VaultSyncService::new(project.clone(), cx));
        cx.update(|cx| register_for_test(project, service.clone(), cx));
        service
    }

    pub(crate) fn detach_for_test(project_id: EntityId, cx: &mut App) {
        cx.default_global::<GlobalVaultSyncServices>()
            .0
            .remove(&project_id);
    }

    fn stub_api(server: Arc<Mutex<StubServer>>) -> SyncApi {
        let http = stub_http(server);
        SyncApi::new(http, "http://stub".to_string(), "tpk_test".to_string())
    }

    async fn start_service(
        fs: &Arc<FakeFs>,
        server: Arc<Mutex<StubServer>>,
        cx: &mut TestAppContext,
    ) -> Entity<VaultSyncService> {
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        cx.run_until_parked();
        let service = cx.new(|cx| VaultSyncService::new(project.clone(), cx));
        service.update(cx, |service, cx| {
            service.configure_for_test(test_vault(), stub_api(server), KEY, cx)
        });
        cx.run_until_parked();
        service
    }

    pub(crate) fn write_json(client_id: &str, path: &str, heading: &str, line: &str) -> String {
        let write = Write {
            v: 1,
            client_id: client_id.to_string(),
            path: path.to_string(),
            made_at: "2026-10-02T13:58:02Z".to_string(),
            device_id: "p1".to_string(),
            operation: Operation::Append {
                heading: Some(Heading {
                    text: heading.to_string(),
                    level: 2,
                    ordinal: 0,
                }),
                lines: vec![line.to_string()],
                placement: Placement::End,
                blank_line_before: false,
                create_from_template: false,
                after: None,
            },
        };
        write.to_json()
    }

    #[gpui::test]
    async fn catch_up_uploads_the_vault_and_skips_what_cannot_be_sent(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": "", "history": {"HEAD": "ref"}},
                "daily": {"2026-10-02.md": "# Today\n\n## Day planner\n- [ ] Walk\n"},
                "backlog.md": "## Soon\n- [ ] Call Ana\n",
                "photo.png": "not text",
                "notes.txt": "plain\n",
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        let service = start_service(&fs, server.clone(), cx).await;

        {
            let server = server.lock().unwrap();
            let mut paths: Vec<_> = server.files.keys().cloned().collect();
            paths.sort();
            assert_eq!(
                paths,
                vec![
                    ".thock/config.toml",
                    "backlog.md",
                    "daily/2026-10-02.md",
                    "notes.txt"
                ]
            );
            assert_eq!(
                server.plaintext("daily/2026-10-02.md").as_deref(),
                Some("# Today\n\n## Day planner\n- [ ] Walk\n")
            );
            assert!(!server.requests.iter().any(|r| r.contains("history")));
        }

        service.read_with(cx, |service, _| {
            assert!(matches!(
                service.status(),
                PhoneSyncState::PhoneNotConnected
            ));
            assert_eq!(service.state.files.len(), 4);
        });
        let state: LocalState = serde_json::from_str(
            &fs.load(Path::new("/vault/.thock/sync/state.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(state.files.len(), 4);
    }

    #[gpui::test]
    async fn drain_applies_writes_in_order_uploads_then_acks(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "daily": {"2026-10-02.md": "# Today\n\n## Day planner\n- [ ] Walk\n"},
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        {
            let mut server = server.lock().unwrap();
            server.phone_paired = true;
            server.queue_write(
                "daily/2026-10-02.md",
                "c1",
                &write_json(
                    "c1",
                    "daily/2026-10-02.md",
                    "Day planner",
                    "- [ ] Buy a card",
                ),
            );
            server.queue_write(
                "daily/2026-10-02.md",
                "c2",
                &write_json("c2", "daily/2026-10-02.md", "Day planner", "- [ ] Call Ana"),
            );
        }
        let service = start_service(&fs, server.clone(), cx).await;

        let note = fs
            .load(Path::new("/vault/daily/2026-10-02.md"))
            .await
            .unwrap();
        assert_eq!(
            note,
            "# Today\n\n## Day planner\n- [ ] Walk\n- [ ] Buy a card\n- [ ] Call Ana\n"
        );
        let server = server.lock().unwrap();
        assert_eq!(server.acked_through, 2);
        assert_eq!(
            server.plaintext("daily/2026-10-02.md").as_deref(),
            Some(note.as_str())
        );
        let ack_index = server
            .requests
            .iter()
            .position(|r| r.contains("/writes/ack"))
            .expect("acked");
        let last_commit = server
            .requests
            .iter()
            .rposition(|r| r.contains("/commit"))
            .expect("committed");
        assert!(last_commit < ack_index, "{:?}", server.requests);
        drop(server);
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::UpToDate { .. }));
            assert_eq!(service.state.acked_through_seq, 2);
        });
    }

    /// V59 §11.3: the phone's first health log line of a month creates the
    /// file with its title; the next lands below it.
    #[gpui::test]
    async fn a_health_log_write_creates_its_file_with_the_title(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/vault", serde_json::json!({".thock": {"config.toml": ""}}))
            .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        let log_path = "health/log/2026-12.md";
        let append = |id: &str, line: &str| {
            let write = thock_sync_core::Write::new(
                id,
                log_path,
                thock_sync_core::Operation::Append {
                    heading: None,
                    lines: vec![line.to_string()],
                    placement: Default::default(),
                    blank_line_before: false,
                    create_from_template: true,
                    after: None,
                },
            );
            server
                .lock()
                .unwrap()
                .queue_write(log_path, id, &write.to_json());
        };
        let sleep = "- 2026-12-11 sleep 23:10–06:45 asleep 6h52 <!--hk:sleep:2026-12-11-->";
        let vitals = "- 2026-12-11 vitals rhr 52 <!--hk:vitals:2026-12-11-->";
        append("c1", sleep);
        let service = start_service(&fs, server.clone(), cx).await;
        let path = Path::new("/vault/health/log/2026-12.md");
        let first = fs.load(path).await.unwrap();
        assert_eq!(first, format!("# Health log 2026-12\n{sleep}\n"));
        append("c2", vitals);
        service.update(cx, |service, cx| service.sync_now(cx));
        cx.run_until_parked();
        assert_eq!(
            fs.load(path).await.unwrap(),
            format!("# Health log 2026-12\n{sleep}\n{vitals}\n")
        );
    }

    /// V51 §5: a page the phone edited while the desk was closed is never
    /// judged before the session's first drain lands the edit.
    #[gpui::test]
    async fn todays_note_cleanup_waits_for_the_first_pass(cx: &mut TestAppContext) {
        use crate::notes::expand_template;
        use crate::today_note::TodayNoteService;
        use crate::vault::DEFAULT_DAILY_TEMPLATE;

        init_test(cx);
        cx.update(|cx| {
            cx.set_global(db::AppDatabase::test_new());
            crate::reminders::TestClock::install(
                chrono::NaiveDateTime::parse_from_str("2026-10-03 09:00:00", "%Y-%m-%d %H:%M:%S")
                    .unwrap(),
                cx,
            );
        });
        let yesterday = expand_template(
            DEFAULT_DAILY_TEMPLATE,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 2).unwrap(),
            chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            "2026-10-02",
        );
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "templates": {"daily.md": DEFAULT_DAILY_TEMPLATE},
                "daily": {"2026-10-02.md": yesterday.clone()},
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        let (release, gate) = futures::channel::oneshot::channel();
        {
            let mut server = server.lock().unwrap();
            server.phone_paired = true;
            server.writes_gate = Some(gate);
            server.queue_write(
                "daily/2026-10-02.md",
                "c1",
                &write_json("c1", "daily/2026-10-02.md", "Journal", "- Called Ana"),
            );
        }
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        cx.run_until_parked();
        let service = cx.new(|cx| VaultSyncService::new(project.clone(), cx));
        service.update(cx, |service, cx| {
            service.configure_for_test(test_vault(), stub_api(server.clone()), KEY, cx)
        });
        cx.update(|cx| register_for_test(&project, service.clone(), cx));
        cx.update(|cx| TodayNoteService::attach(test_vault(), &project, None, cx));
        cx.run_until_parked();

        // Today's page is there at once; yesterday's waits for the drain.
        assert!(fs.is_file(Path::new("/vault/daily/2026-10-03.md")).await);
        assert_eq!(
            fs.load(Path::new("/vault/daily/2026-10-02.md"))
                .await
                .unwrap(),
            yesterday
        );
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::Working));
        });

        release.send(()).unwrap();
        cx.run_until_parked();

        let note = fs
            .load(Path::new("/vault/daily/2026-10-02.md"))
            .await
            .unwrap();
        assert!(note.contains("- Called Ana"), "{note}");
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::UpToDate { .. }));
        });
    }

    #[gpui::test]
    async fn the_desk_polls_for_phone_writes_every_minute(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "daily": {"2026-10-02.md": "# Today\n\n## Day planner\n- [ ] Walk\n"},
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        server.lock().unwrap().phone_paired = true;
        let service = start_service(&fs, server.clone(), cx).await;

        server.lock().unwrap().queue_write(
            "daily/2026-10-02.md",
            "c1",
            &write_json(
                "c1",
                "daily/2026-10-02.md",
                "Day planner",
                "- [ ] Buy a card",
            ),
        );
        cx.run_until_parked();
        assert_eq!(server.lock().unwrap().acked_through, 0);

        cx.executor().advance_clock(POLL_INTERVAL);
        cx.run_until_parked();
        let note = fs
            .load(Path::new("/vault/daily/2026-10-02.md"))
            .await
            .unwrap();
        assert_eq!(
            note,
            "# Today\n\n## Day planner\n- [ ] Walk\n- [ ] Buy a card\n"
        );
        assert_eq!(server.lock().unwrap().acked_through, 1);

        // An empty poll asks again and leaves the vault alone.
        let state_file = Path::new("/vault").join(STATE_FILE);
        let saved = fs.metadata(&state_file).await.unwrap().unwrap().mtime;
        let asked = server.lock().unwrap().requests.len();
        cx.executor().advance_clock(POLL_INTERVAL);
        cx.run_until_parked();
        {
            let server = server.lock().unwrap();
            assert!(
                server.requests[asked..]
                    .iter()
                    .any(|r| r.contains("/v1/vault/writes"))
            );
            assert!(!server.requests.iter().any(|r| r.contains("/feed")));
            assert_eq!(
                server.requests[asked..],
                ["GET http://stub/v1/vault/writes?after=1&limit=1000"],
                "a poll that finds nothing is one request"
            );
        }
        assert_eq!(
            fs.metadata(&state_file).await.unwrap().unwrap().mtime,
            saved
        );
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::UpToDate { .. }));
        });
    }

    #[gpui::test]
    async fn a_poll_does_not_show_busy_and_polling_stops_with_the_session(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/vault", serde_json::json!({".thock": {"config.toml": ""}}))
            .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        server.lock().unwrap().phone_paired = true;
        let service = start_service(&fs, server.clone(), cx).await;

        let saw_working = Rc::new(Cell::new(false));
        let _observer = cx.update({
            let saw_working = saw_working.clone();
            |cx| {
                cx.observe(&service, move |service, cx| {
                    if matches!(service.read(cx).status(), PhoneSyncState::Working) {
                        saw_working.set(true);
                    }
                })
            }
        });
        cx.executor().advance_clock(POLL_INTERVAL);
        cx.run_until_parked();
        assert!(!saw_working.get());
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::UpToDate { .. }));
        });

        server.lock().unwrap().vault_gone = true;
        cx.executor().advance_clock(POLL_INTERVAL);
        cx.run_until_parked();
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::Off));
        });
        let asked = server.lock().unwrap().requests.len();
        cx.executor().advance_clock(POLL_INTERVAL * 3);
        cx.run_until_parked();
        assert_eq!(server.lock().unwrap().requests.len(), asked);
    }

    #[gpui::test]
    async fn sync_now_during_a_poll_announces_its_own_pass(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/vault", serde_json::json!({".thock": {"config.toml": ""}}))
            .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        server.lock().unwrap().phone_paired = true;
        let service = start_service(&fs, server.clone(), cx).await;

        let announced = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update({
            let announced = announced.clone();
            let server = server.clone();
            |cx| {
                cx.subscribe(&service, move |_, event: &ManualSyncFinished, _| {
                    let asked = server.lock().unwrap().requests.len();
                    announced.borrow_mut().push((event.message.clone(), asked));
                })
            }
        });
        let (open_gate, gate) = futures::channel::oneshot::channel();
        server.lock().unwrap().writes_gate = Some(gate);
        cx.executor().advance_clock(POLL_INTERVAL);
        cx.run_until_parked();
        let polled = server.lock().unwrap().requests.len();

        service.update(cx, |service, cx| service.sync_now(cx));
        open_gate.send(()).unwrap();
        cx.run_until_parked();

        let announced = announced.borrow();
        assert_eq!(announced.len(), 1, "{announced:?}");
        let (message, asked) = &announced[0];
        assert_eq!(message.as_ref(), "Phone synced, nothing new");
        // Both the poll and the catch-up asked for writes; only the latter speaks.
        let requests = &server.lock().unwrap().requests;
        let writes = requests[polled..]
            .iter()
            .filter(|r| r.contains("/v1/vault/writes"))
            .count();
        assert_eq!(writes, 2, "{requests:?}");
        assert_eq!(*asked, requests.len(), "{requests:?}");
    }

    #[gpui::test]
    async fn a_write_from_a_newer_phone_is_held_not_acked_and_garbage_is_skipped(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "backlog.md": "## Soon\n- [ ] Call Ana\n",
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        {
            let mut server = server.lock().unwrap();
            server.phone_paired = true;
            // Garbage is skipped and acked; a kind this desk doesn't know
            // stops the queue, so the append behind it waits too.
            server.queue_write("backlog.md", "g1", "not even json");
            server.queue_write(
                "backlog.md",
                "f1",
                r#"{"v":1,"client_id":"f1","kind":"swap_blocks","path":"backlog.md"}"#,
            );
            server.queue_write(
                "backlog.md",
                "a1",
                &write_json("a1", "backlog.md", "Soon", "- [ ] Buy a card"),
            );
        }
        let service = start_service(&fs, server.clone(), cx).await;

        let note = fs.load(Path::new("/vault/backlog.md")).await.unwrap();
        assert_eq!(note, "## Soon\n- [ ] Call Ana\n");
        {
            let server = server.lock().unwrap();
            assert_eq!(server.acked_through, 1, "{:?}", server.requests);
        }
        service.read_with(cx, |service, _| {
            match service.status() {
                PhoneSyncState::Failing { error } => {
                    assert!(error.contains("Update Thock"), "{error}");
                }
                other => panic!("expected a failing status, got {other:?}"),
            }
            assert_eq!(service.state.acked_through_seq, 1);
            assert!(service.pending.drain, "the held write is retried");
        });
    }

    const DAILY: &str = "daily/2026-10-02.md";
    const DAILY_ABS: &str = "/vault/daily/2026-10-02.md";

    /// A vault with a paired phone and today's note open in an editor.
    async fn service_with_open_note(
        cx: &mut TestAppContext,
    ) -> (
        Arc<FakeFs>,
        Arc<Mutex<StubServer>>,
        Entity<VaultSyncService>,
        Entity<Editor>,
        VisualTestContext,
    ) {
        init_test(cx);
        cx.update(|cx| {
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            editor::init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "daily": {"2026-10-02.md": "# Today\n\n## Day planner\n- [ ] Walk\n"},
                "backlog.md": "## Soon\n- [ ] Call Ana\n",
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer {
            phone_paired: true,
            ..StubServer::default()
        }));
        let service = start_service(&fs, server.clone(), cx).await;
        let project = service.read_with(cx, |service, _| service.project.clone());
        let buffer = project
            .update(cx, |project, cx| project.open_local_buffer(DAILY_ABS, cx))
            .await
            .unwrap();
        let window =
            cx.add_window(|window, cx| Editor::for_buffer(buffer, Some(project), window, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let editor = window.root(&mut cx).unwrap();
        editor.update_in(&mut cx, |editor, window, cx| {
            window.focus(&editor.focus_handle(cx), cx)
        });
        cx.run_until_parked();
        (fs, server, service, editor, cx)
    }

    fn sync_and_park(service: &Entity<VaultSyncService>, cx: &mut VisualTestContext) {
        service.update(cx, |service, cx| service.sync_now(cx));
        cx.run_until_parked();
    }

    fn advance(seconds: u64, cx: &mut VisualTestContext) {
        cx.executor().advance_clock(Duration::from_secs(seconds));
        cx.run_until_parked();
    }

    #[track_caller]
    fn assert_editor_saved(editor: &Entity<Editor>, text: &str, cx: &mut VisualTestContext) {
        editor.update(cx, |editor, cx| {
            assert_eq!(editor.text(cx), text);
            assert!(!editor.buffer().read(cx).read(cx).is_dirty());
            assert!(!editor.buffer().read(cx).read(cx).has_conflict());
        });
    }

    async fn applied_log(fs: &Arc<FakeFs>) -> thock_sync_core::AppliedLog {
        let fs: Arc<dyn Fs> = fs.clone();
        sync_write::load_applied_log(&fs, Path::new("/vault"))
            .await
            .unwrap()
    }

    #[gpui::test]
    async fn a_phone_write_waits_for_a_pause_and_lands_on_the_saved_text(cx: &mut TestAppContext) {
        let (fs, server, service, editor, mut cx) = service_with_open_note(cx).await;
        let cx = &mut cx;
        cx.simulate_input("Mine. ");
        server.lock().unwrap().queue_write(
            DAILY,
            "c1",
            &write_json("c1", DAILY, "Day planner", "- [ ] Buy a card"),
        );
        let before = fs.load(Path::new(DAILY_ABS)).await.unwrap();
        sync_and_park(&service, cx);
        advance(1, cx);
        assert_eq!(fs.load(Path::new(DAILY_ABS)).await.unwrap(), before);
        assert_eq!(server.lock().unwrap().acked_through, 0);
        service.read_with(cx, |service, _| {
            assert_eq!(service.waiting_for(), Some(DAILY));
        });

        advance(1, cx);
        let both = "Mine. # Today\n\n## Day planner\n- [ ] Walk\n- [ ] Buy a card\n";
        assert_eq!(fs.load(Path::new(DAILY_ABS)).await.unwrap(), both);
        assert_editor_saved(&editor, both, cx);
        assert_eq!(server.lock().unwrap().acked_through, 1);
        assert_eq!(
            server.lock().unwrap().plaintext(DAILY).as_deref(),
            Some(both)
        );
        service.read_with(cx, |service, _| assert_eq!(service.waiting_for(), None));
        advance(5, cx);
        assert_editor_saved(&editor, both, cx);

        // The recorded write starts from the text the person had saved.
        let saved = content_hash(format!("Mine. {before}").as_bytes());
        let log = applied_log(&fs).await;
        assert_eq!(
            log.chain(DAILY, Some(&saved), &content_hash(both.as_bytes()))
                .map(|writes| writes.len()),
            Some(1)
        );
    }

    #[gpui::test]
    async fn a_person_who_keeps_typing_holds_the_batch(cx: &mut TestAppContext) {
        let (fs, server, service, editor, mut cx) = service_with_open_note(cx).await;
        let cx = &mut cx;
        let before = fs.load(Path::new(DAILY_ABS)).await.unwrap();
        {
            let mut server = server.lock().unwrap();
            for (client_id, path, heading, line) in [
                ("c1", "backlog.md", "Soon", "- [ ] First"),
                ("c2", DAILY, "Day planner", "- [ ] Buy a card"),
                ("c3", "backlog.md", "Soon", "- [ ] Second"),
            ] {
                server.queue_write(path, client_id, &write_json(client_id, path, heading, line));
            }
        }
        cx.simulate_input("a");
        sync_and_park(&service, cx);
        let mut typed = "a".to_string();
        for _ in 0..TYPING_PAUSE_CHECKS {
            assert_eq!(server.lock().unwrap().acked_through, 0, "typed {typed}");
            cx.simulate_input("b");
            typed.push('b');
            advance(2, cx);
        }

        // Thirty seconds: the batch stops there, having done what came before.
        assert_eq!(server.lock().unwrap().acked_through, 1);
        assert_eq!(fs.load(Path::new(DAILY_ABS)).await.unwrap(), before);
        let backlog = Path::new("/vault/backlog.md");
        assert_eq!(
            fs.load(backlog).await.unwrap(),
            "## Soon\n- [ ] Call Ana\n- [ ] First\n"
        );
        editor.update(cx, |editor, cx| {
            assert_eq!(editor.text(cx), format!("{typed}{before}"));
            assert!(!editor.buffer().read(cx).read(cx).has_conflict());
        });
        service.read_with(cx, |service, _| {
            assert_eq!(service.waiting_for(), Some(DAILY));
            assert!(matches!(service.status(), PhoneSyncState::UpToDate { .. }));
            assert_eq!(service.failures_in_a_row, 0);
        });
        assert_eq!(applied_log(&fs).await.records().len(), 1);

        // A later round, once the keys have rested.
        advance(60, cx);
        advance(2, cx);
        assert_eq!(server.lock().unwrap().acked_through, 3);
        let both = format!("{typed}{before}- [ ] Buy a card\n");
        assert_eq!(fs.load(Path::new(DAILY_ABS)).await.unwrap(), both);
        assert_editor_saved(&editor, &both, cx);
        assert!(fs.load(backlog).await.unwrap().ends_with("- [ ] Second\n"));
        service.read_with(cx, |service, _| assert_eq!(service.waiting_for(), None));
    }

    #[gpui::test]
    async fn writes_to_a_saved_open_note_land_through_its_editor(cx: &mut TestAppContext) {
        let (fs, server, service, editor, mut cx) = service_with_open_note(cx).await;
        let cx = &mut cx;
        for (client_id, line) in [("c1", "- [ ] Buy a card"), ("c2", "- [ ] Call Rui")] {
            server.lock().unwrap().queue_write(
                DAILY,
                client_id,
                &write_json(client_id, DAILY, "Day planner", line),
            );
        }
        // No clock is moved: a note without unsaved text waits for nothing.
        sync_and_park(&service, cx);
        let text = fs.load(Path::new(DAILY_ABS)).await.unwrap();
        assert!(text.ends_with("- [ ] Walk\n- [ ] Buy a card\n- [ ] Call Rui\n"));
        assert_editor_saved(&editor, &text, cx);
        assert_eq!(server.lock().unwrap().acked_through, 2);
        advance(5, cx);
        assert_editor_saved(&editor, &text, cx);
    }

    #[gpui::test]
    async fn a_move_of_a_note_with_unsaved_text_keeps_the_text(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({".thock": {"config.toml": ""}, "inbox": {"a.md": "# A\n"}}),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer {
            phone_paired: true,
            ..StubServer::default()
        }));
        let service = start_service(&fs, server.clone(), cx).await;
        let project = service.read_with(cx, |service, _| service.project.clone());
        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer("/vault/inbox/a.md", cx)
            })
            .await
            .unwrap();
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "Mine. ")], None, cx));
        server.lock().unwrap().queue_write(
            "inbox/a.md",
            "m1",
            &move_file_json("m1", "inbox/a.md", "archives/inbox/a.md"),
        );
        service.update(cx, |service, cx| service.sync_now(cx));
        cx.run_until_parked();
        assert!(fs.is_file(Path::new("/vault/inbox/a.md")).await);

        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(!fs.is_file(Path::new("/vault/inbox/a.md")).await);
        assert_eq!(
            fs.load(Path::new("/vault/archives/inbox/a.md"))
                .await
                .unwrap(),
            "Mine. # A\n"
        );
        buffer.read_with(cx, |buffer, _| assert!(!buffer.is_dirty()));
        let hash = content_hash(b"Mine. # A\n");
        match applied_log(&fs).await.records() {
            [AppliedRecord::SmallWrite(record)] => {
                assert_eq!(record.path, "inbox/a.md");
                assert_eq!(record.before.as_deref(), Some(hash.as_str()));
                assert_eq!(record.after, hash);
                assert!(record.write.operation.is_file_level());
            }
            records => panic!("one line: {records:?}"),
        }
    }

    #[gpui::test(iterations = 10)]
    async fn the_log_line_is_on_disk_before_the_file_changes(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let before = "## Soon\n- [ ] Call Ana\n";
        fs.insert_tree(
            "/vault",
            serde_json::json!({".thock": {"config.toml": ""}, "backlog.md": before}),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer {
            phone_paired: true,
            ..StubServer::default()
        }));
        let service = start_service(&fs, server.clone(), cx).await;
        server.lock().unwrap().queue_write(
            "backlog.md",
            "c1",
            &write_json("c1", "backlog.md", "Soon", "- [ ] Buy a card"),
        );
        service.update(cx, |service, cx| service.sync_now(cx));
        let mut saw_line_alone = false;
        while cx.executor().tick() {
            let note = fs.read_file_sync("/vault/backlog.md").unwrap();
            let log = fs
                .read_file_sync(Path::new("/vault").join(sync_write::APPLIED_LOG_FILE))
                .unwrap_or_default();
            let (log, unreadable) =
                thock_sync_core::AppliedLog::parse(&String::from_utf8(log).unwrap());
            assert_eq!(unreadable, 0);
            if note == before.as_bytes() {
                saw_line_alone |= !log.records().is_empty();
            } else {
                assert!(
                    log.chain(
                        "backlog.md",
                        Some(&content_hash(before.as_bytes())),
                        &content_hash(&note)
                    )
                    .is_some()
                );
            }
        }
        assert!(saw_line_alone);
        assert_eq!(server.lock().unwrap().acked_through, 1);
    }

    #[gpui::test]
    async fn a_crash_between_the_log_and_the_file_runs_again_to_the_same_file(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let before = "## Soon\n- [ ] Call Ana\n";
        let write = write_json("c1", "backlog.md", "Soon", "- [ ] Buy a card");

        // What the crash left: the line, and the file as it was.
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({".thock": {"config.toml": ""}, "backlog.md": before}),
        )
        .await;
        let dyn_fs: Arc<dyn Fs> = fs.clone();
        let write_parsed = thock_sync_core::parse_write(&write).unwrap();
        let plan = plan_write(&dyn_fs, &test_vault(), &write_parsed)
            .await
            .unwrap_or_else(|_| panic!("the write is a good one"))
            .expect("the write changes the file");
        let expected_hash = plan.after.clone();
        append_applied(
            &dyn_fs,
            Path::new("/vault"),
            AppliedRecord::SmallWrite(SmallWriteRecord {
                at: Utc::now(),
                path: "backlog.md".into(),
                before: plan.before,
                after: plan.after,
                write: write_parsed,
            }),
        )
        .await
        .unwrap();

        let server = Arc::new(Mutex::new(StubServer {
            phone_paired: true,
            ..StubServer::default()
        }));
        server
            .lock()
            .unwrap()
            .queue_write("backlog.md", "c1", &write);
        start_service(&fs, server.clone(), cx).await;
        let after = fs.load(Path::new("/vault/backlog.md")).await.unwrap();
        assert_eq!(after, format!("{before}- [ ] Buy a card\n"));
        assert_eq!(content_hash(after.as_bytes()), expected_hash);
        assert_eq!(server.lock().unwrap().acked_through, 1);

        let log = applied_log(&fs).await;
        assert_eq!(log.records().len(), 2);
        let chain = log
            .chain(
                "backlog.md",
                Some(&content_hash(before.as_bytes())),
                &expected_hash,
            )
            .unwrap();
        assert_eq!(chain.len(), 1);
    }

    const PNG: [u8; 12] = [
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0xff,
    ];

    fn put_file_json(client_id: &str, path: &str, bytes: &[u8], hash: Option<&str>) -> String {
        Write::new(
            client_id,
            path,
            Operation::PutFile {
                content_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                content_hash: hash.map_or_else(|| plaintext_hash(bytes), str::to_string),
            },
        )
        .to_json()
    }

    fn move_file_json(client_id: &str, path: &str, to: &str) -> String {
        Write::new(client_id, path, Operation::MoveFile { to: to.to_string() }).to_json()
    }

    #[gpui::test]
    async fn a_picture_from_the_phone_lands_in_images_and_uploads_as_bytes(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "inbox": {"a.md": "# A\n"},
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        {
            let mut server = server.lock().unwrap();
            server.phone_paired = true;
            server.queue_write(
                "images/2026-10-10-0931-photo.png",
                "p1",
                &put_file_json("p1", "images/2026-10-10-0931-photo.png", &PNG, None),
            );
        }
        let service = start_service(&fs, server.clone(), cx).await;

        let on_disk = fs
            .load_bytes(Path::new("/vault/images/2026-10-10-0931-photo.png"))
            .await
            .unwrap();
        assert_eq!(on_disk, PNG);
        {
            let server = server.lock().unwrap();
            assert_eq!(server.acked_through, 1, "{:?}", server.requests);
            assert_eq!(
                server.plaintext_bytes("images/2026-10-10-0931-photo.png"),
                Some(PNG.to_vec()),
                "the picture is uploaded as a binary snapshot"
            );
        }
        service.read_with(cx, |service, _| {
            assert!(
                service
                    .state
                    .files
                    .contains_key("images/2026-10-10-0931-photo.png")
            );
            assert!(service.skipped.is_empty(), "{:?}", service.skipped);
        });
    }

    #[gpui::test]
    async fn a_picture_that_is_wrong_or_misplaced_changes_nothing_and_is_acked(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "images": {"taken.png": "already here"},
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        {
            let mut server = server.lock().unwrap();
            server.phone_paired = true;
            // Wrong hash, wrong folder, and a name already taken: none lands,
            // all three are acked so the queue moves on.
            server.queue_write(
                "images/bad.png",
                "p1",
                &put_file_json("p1", "images/bad.png", &PNG, Some("00")),
            );
            server.queue_write(
                "daily/stray.png",
                "p2",
                &put_file_json("p2", "daily/stray.png", &PNG, None),
            );
            server.queue_write(
                "images/taken.png",
                "p3",
                &put_file_json("p3", "images/taken.png", &PNG, None),
            );
        }
        start_service(&fs, server.clone(), cx).await;

        assert!(!fs.is_file(Path::new("/vault/images/bad.png")).await);
        assert!(!fs.is_file(Path::new("/vault/daily/stray.png")).await);
        assert_eq!(
            fs.load(Path::new("/vault/images/taken.png")).await.unwrap(),
            "already here"
        );
        let server = server.lock().unwrap();
        assert_eq!(server.acked_through, 3, "{:?}", server.requests);
        assert!(!server.files.contains_key("images/bad.png"));
        assert!(!server.files.contains_key("daily/stray.png"));
    }

    #[gpui::test]
    async fn a_move_from_the_phone_renames_the_note_and_tombstones_the_source(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "inbox": {"2026-10-10-0931-call-ana.md": "# Call Ana\n\nAbout rest.\n"},
            }),
        )
        .await;
        // The desk and the server both know the note before the phone moves
        // it, as they would after any earlier upload.
        let note_path = "inbox/2026-10-10-0931-call-ana.md";
        let mut known = LocalState::default();
        known.cursor = 1;
        known.files.insert(
            note_path.to_string(),
            FileRecord {
                version: 1,
                blob_id: "b1".to_string(),
                plaintext_hash: plaintext_hash(b"# Call Ana\n\nAbout rest.\n"),
            },
        );
        let server = Arc::new(Mutex::new(StubServer::default()));
        {
            let mut server = server.lock().unwrap();
            server.phone_paired = true;
            server.next_version = 1;
            server.files.insert(
                note_path.to_string(),
                StubFile {
                    version: 1,
                    blob_id: "b1".to_string(),
                    deleted: false,
                },
            );
            server.queue_write(
                note_path,
                "m1",
                &move_file_json(
                    "m1",
                    note_path,
                    "archives/inbox/2026-10-10-0931-call-ana.md",
                ),
            );
        }
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        cx.run_until_parked();
        let service = cx.new(|cx| VaultSyncService::new(project.clone(), cx));
        service.update(cx, |service, cx| {
            service.state = known;
            service.configure_for_test(test_vault(), stub_api(server.clone()), KEY, cx)
        });
        cx.run_until_parked();

        assert!(
            !fs.is_file(Path::new("/vault/inbox/2026-10-10-0931-call-ana.md"))
                .await
        );
        assert_eq!(
            fs.load(Path::new(
                "/vault/archives/inbox/2026-10-10-0931-call-ana.md"
            ))
            .await
            .unwrap(),
            "# Call Ana\n\nAbout rest.\n"
        );
        {
            let server = server.lock().unwrap();
            assert_eq!(server.acked_through, 1, "{:?}", server.requests);
            assert_eq!(
                server
                    .plaintext("archives/inbox/2026-10-10-0931-call-ana.md")
                    .as_deref(),
                Some("# Call Ana\n\nAbout rest.\n")
            );
            assert!(
                server
                    .files
                    .get("inbox/2026-10-10-0931-call-ana.md")
                    .is_some_and(|file| file.deleted),
                "the source is tombstoned: {:?}",
                server.requests
            );
        }
        service.read_with(cx, |service, _| {
            assert!(
                !service
                    .state
                    .files
                    .contains_key("inbox/2026-10-10-0931-call-ana.md")
            );
            assert!(
                service
                    .state
                    .files
                    .contains_key("archives/inbox/2026-10-10-0931-call-ana.md")
            );
        });
    }

    #[gpui::test]
    async fn a_move_that_cannot_land_changes_nothing_and_is_acked(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "inbox": {"a.md": "# A\n", "b.md": "# B\n"},
                "archives": {"inbox": {"b.md": "# Older B\n"}},
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        {
            let mut server = server.lock().unwrap();
            server.phone_paired = true;
            // Outside the archive, onto a file that is there, and from a
            // note the desk already filed.
            server.queue_write(
                "inbox/a.md",
                "m1",
                &move_file_json("m1", "inbox/a.md", "daily/a.md"),
            );
            server.queue_write(
                "inbox/b.md",
                "m2",
                &move_file_json("m2", "inbox/b.md", "archives/inbox/b.md"),
            );
            server.queue_write(
                "inbox/gone.md",
                "m3",
                &move_file_json("m3", "inbox/gone.md", "archives/inbox/gone.md"),
            );
        }
        start_service(&fs, server.clone(), cx).await;

        assert_eq!(
            fs.load(Path::new("/vault/inbox/a.md")).await.unwrap(),
            "# A\n"
        );
        assert!(!fs.is_file(Path::new("/vault/daily/a.md")).await);
        assert_eq!(
            fs.load(Path::new("/vault/inbox/b.md")).await.unwrap(),
            "# B\n"
        );
        assert_eq!(
            fs.load(Path::new("/vault/archives/inbox/b.md"))
                .await
                .unwrap(),
            "# Older B\n"
        );
        assert!(!fs.is_file(Path::new("/vault/archives/inbox/gone.md")).await);
        let server = server.lock().unwrap();
        assert_eq!(server.acked_through, 3, "{:?}", server.requests);
    }

    #[gpui::test]
    async fn pictures_sync_from_the_images_folder_only(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "backlog.md": "## Soon\n",
                "images": {},
                "daily": {},
            }),
        )
        .await;
        fs.write(Path::new("/vault/images/a.png"), &PNG)
            .await
            .unwrap();
        fs.write(Path::new("/vault/daily/b.png"), &PNG)
            .await
            .unwrap();
        fs.write(Path::new("/vault/images/notes.txt"), &PNG)
            .await
            .unwrap();
        let server = Arc::new(Mutex::new(StubServer::default()));
        let service = start_service(&fs, server.clone(), cx).await;

        {
            let server = server.lock().unwrap();
            assert_eq!(server.plaintext_bytes("images/a.png"), Some(PNG.to_vec()));
            assert!(
                !server.files.contains_key("daily/b.png"),
                "{:?}",
                server.requests
            );
            assert!(!server.files.contains_key("images/notes.txt"));
        }
        service.read_with(cx, |service, _| {
            // A text file that isn't text is still reported; a picture outside
            // the folder is simply not a sync file.
            assert_eq!(
                service
                    .skipped
                    .iter()
                    .map(|file| file.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["images/notes.txt"]
            );
        });
    }

    fn warnings(
        service: &Entity<VaultSyncService>,
        cx: &mut TestAppContext,
    ) -> Rc<RefCell<Vec<String>>> {
        let seen = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let seen = seen.clone();
            cx.subscribe(service, move |_, event: &ManualSyncFinished, _| {
                if event.icon == IconName::Warning {
                    seen.borrow_mut().push(event.message.to_string());
                }
            })
            .detach();
        });
        seen
    }

    #[gpui::test]
    async fn a_file_the_service_refuses_is_listed_and_the_rest_still_go(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "archive": {"odd.md": "refused\n", "big.md": "no room\n"},
                "daily": {"2026-10-02.md": "# Today\n"},
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        {
            let mut server = server.lock().unwrap();
            server.phone_paired = true;
            server
                .refused
                .insert("archive/odd.md".to_string(), (422, "path_not_allowed"));
            server
                .refused
                .insert("archive/big.md".to_string(), (507, "quota_exceeded"));
        }
        let service = start_service(&fs, server.clone(), cx).await;

        assert_eq!(
            server
                .lock()
                .unwrap()
                .plaintext("daily/2026-10-02.md")
                .as_deref(),
            Some("# Today\n"),
            "a note sorted after the refused ones still goes up"
        );
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::UpToDate { .. }));
            let skipped: Vec<_> = service
                .skipped()
                .iter()
                .map(|file| (file.path.as_str(), file.reason.to_string()))
                .collect();
            assert_eq!(
                skipped,
                [
                    (
                        "archive/big.md",
                        "your Thock Plus storage is full".to_string()
                    ),
                    ("archive/odd.md", "its name can't be sent".to_string()),
                ]
            );
        });

        // A poll looks at no file, so it must not empty the list.
        cx.executor().advance_clock(POLL_INTERVAL);
        cx.run_until_parked();
        service.read_with(cx, |service, _| assert_eq!(service.skipped().len(), 2));
    }

    #[gpui::test]
    async fn a_failed_pass_keeps_what_it_sent_and_sync_now_retries_at_once(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "a.md": "first\n",
                "b.md": "second\n",
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        {
            let mut server = server.lock().unwrap();
            server.phone_paired = true;
            server.fails_once.insert("b.md".to_string());
        }
        let service = start_service(&fs, server.clone(), cx).await;
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::Failing { .. }));
            assert!(service.state.files.contains_key("a.md"));
        });
        let recorded = load_state(&(fs.clone() as Arc<dyn Fs>), Path::new("/vault")).await;
        assert!(recorded.files.contains_key("a.md"));

        // No clock moves: asking by hand ends the wait before the retry.
        service.update(cx, |service, cx| service.sync_now(cx));
        cx.run_until_parked();
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::UpToDate { .. }));
        });
        let server = server.lock().unwrap();
        assert_eq!(server.plaintext("b.md").as_deref(), Some("second\n"));
        let sent_a = server
            .requests
            .iter()
            .filter(|request| request.contains("/v1/vault/files/a.md"))
            .count();
        assert_eq!(sent_a, 2, "a.md goes up once: {:?}", server.requests);
    }

    #[gpui::test]
    async fn a_run_of_failures_is_announced_once_and_retried_until_it_passes(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "a.md": "first\n",
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        server.lock().unwrap().phone_paired = true;
        let service = start_service(&fs, server.clone(), cx).await;
        let warnings = warnings(&service, cx);

        server.lock().unwrap().unavailable = true;
        fs.save(
            Path::new("/vault/a.md"),
            &"first\nsecond\n".into(),
            Default::default(),
        )
        .await
        .unwrap();
        cx.executor().advance_clock(UPLOAD_DEBOUNCE);
        cx.run_until_parked();
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::Failing { .. }));
        });
        assert!(warnings.borrow().is_empty(), "one failure is not news");

        let mut waited = Duration::ZERO;
        while waited < Duration::from_secs(20 * 60) {
            cx.executor().advance_clock(RETRY_CEILING);
            cx.run_until_parked();
            waited += RETRY_CEILING;
        }
        assert_eq!(
            warnings.borrow().len(),
            1,
            "announced once: {:?}",
            warnings.borrow()
        );

        // The pause between retries never outgrows the ceiling.
        server.lock().unwrap().unavailable = false;
        cx.executor().advance_clock(RETRY_CEILING);
        cx.run_until_parked();
        service.read_with(cx, |service, _| {
            assert!(matches!(service.status(), PhoneSyncState::UpToDate { .. }));
        });
        assert_eq!(
            server.lock().unwrap().plaintext("a.md").as_deref(),
            Some("first\nsecond\n")
        );
    }

    #[gpui::test]
    async fn a_request_the_service_never_answers_fails_instead_of_hanging(cx: &mut TestAppContext) {
        let http = FakeHttpClient::create(|_| async move {
            futures::future::pending::<()>().await;
            Ok(Response::builder()
                .status(200)
                .body(AsyncBody::default())
                .unwrap())
        });
        let api = SyncApi::new(http, "http://stub".to_string(), "tpk_test".to_string())
            .with_timeouts(cx.executor());
        let call = cx.executor().spawn(async move { api.vault().await });
        cx.run_until_parked();
        cx.executor().advance_clock(REQUEST_TIMEOUT);
        let error = call.await.unwrap_err();
        assert!(format!("{error:#}").contains("didn't answer"), "{error:#}");
    }

    #[gpui::test]
    async fn a_stale_version_is_retried_once_with_the_current_one(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "backlog.md": "## Soon\n- [ ] Call Ana\n",
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        {
            // The server already holds a version this desk never recorded.
            let mut server = server.lock().unwrap();
            server.next_version = 5;
            server.files.insert(
                "backlog.md".to_string(),
                StubFile {
                    version: 5,
                    blob_id: "old".to_string(),
                    deleted: false,
                },
            );
        }
        let _service = start_service(&fs, server.clone(), cx).await;
        let server = server.lock().unwrap();
        assert_eq!(
            server.plaintext("backlog.md").as_deref(),
            Some("## Soon\n- [ ] Call Ana\n")
        );
        let conflicts = server
            .requests
            .iter()
            .filter(|r| r.contains("/v1/vault/files/backlog.md"))
            .count();
        assert_eq!(
            conflicts, 3,
            "begin (409), begin, commit: {:?}",
            server.requests
        );
    }

    #[gpui::test]
    async fn deleting_a_path_the_server_never_had_drops_the_record(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        // The desk remembers a version the server has no row for.
        let state = LocalState {
            files: BTreeMap::from([(
                "gone.md".to_string(),
                FileRecord {
                    version: 7,
                    blob_id: "lost".to_string(),
                    plaintext_hash: "0".repeat(64),
                },
            )]),
            ..LocalState::default()
        };
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "backlog.md": "## Soon\n",
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        cx.run_until_parked();
        let service = cx.new(|cx| VaultSyncService::new(project.clone(), cx));
        service.update(cx, |service, cx| {
            service.state = state;
            service.configure_for_test(test_vault(), stub_api(server.clone()), KEY, cx)
        });
        cx.run_until_parked();

        let deletes = server
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|r| r.starts_with("DELETE ") && r.contains("/v1/vault/files/gone.md"))
            .count();
        assert_eq!(deletes, 2, "409, then 404 on the retry");
        assert_eq!(
            server.lock().unwrap().plaintext("backlog.md").as_deref(),
            Some("## Soon\n"),
            "the rest of the pass still syncs"
        );
        service.read_with(cx, |service, _| {
            assert!(!service.state.files.contains_key("gone.md"));
            assert!(service.state.files.contains_key("backlog.md"));
        });
    }

    #[gpui::test]
    async fn an_edit_is_uploaded_after_the_debounce_and_a_delete_is_a_tombstone(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            serde_json::json!({
                ".thock": {"config.toml": ""},
                "backlog.md": "## Soon\n",
                "notes.txt": "gone soon\n",
            }),
        )
        .await;
        let server = Arc::new(Mutex::new(StubServer::default()));
        let service = start_service(&fs, server.clone(), cx).await;

        fs.save(
            Path::new("/vault/backlog.md"),
            &"## Soon\n- [ ] New\n".into(),
            text::LineEnding::Unix,
        )
        .await
        .unwrap();
        fs.remove_file(Path::new("/vault/notes.txt"), RemoveOptions::default())
            .await
            .unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(UPLOAD_DEBOUNCE * 2);
        cx.run_until_parked();

        let server = server.lock().unwrap();
        assert_eq!(
            server.plaintext("backlog.md").as_deref(),
            Some("## Soon\n- [ ] New\n")
        );
        assert!(server.files.get("notes.txt").is_some_and(|f| f.deleted));
        drop(server);
        service.read_with(cx, |service, _| {
            assert!(!service.state.files.contains_key("notes.txt"));
        });
    }

    #[gpui::test]
    async fn bodiless_posts_carry_an_empty_json_body_with_a_length(cx: &mut TestAppContext) {
        init_test(cx);
        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
        let http = FakeHttpClient::create({
            let seen = seen.clone();
            move |mut request| {
                let seen = seen.clone();
                async move {
                    let method = request.method().to_string();
                    let length = request
                        .headers()
                        .get("Content-Length")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    let mut body = Vec::new();
                    request.body_mut().read_to_end(&mut body).await?;
                    seen.lock().unwrap().push((
                        method,
                        length,
                        String::from_utf8_lossy(&body).into_owned(),
                    ));
                    Ok(Response::builder()
                        .status(200)
                        .body(AsyncBody::from(
                            r#"{"code": "K7MP-4QZX", "expires_at": ""}"#.as_bytes().to_vec(),
                        ))
                        .unwrap())
                }
            }
        });
        let api = SyncApi::new(http, "http://stub".to_string(), "tpk_test".to_string());
        cx.executor()
            .spawn(async move { api.create_pairing().await })
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.as_slice(),
            &[("POST".to_string(), "2".to_string(), "{}".to_string())]
        );
    }

    #[test]
    fn paths_are_percent_encoded_per_segment() {
        assert_eq!(
            encode_path("daily/2026-10-02 notes.md"),
            "daily/2026-10-02%20notes.md"
        );
        assert_eq!(
            encode_path("reference/clips/café.md"),
            "reference/clips/caf%C3%A9.md"
        );
    }

    #[test]
    fn the_pairing_url_carries_code_key_and_backend() {
        let url = pairing_url("K7MP-4QZX", &KEY, "https://plus.thethock.com");
        assert!(url.starts_with("thock://pair?v=1&code=K7MP-4QZX&key="));
        assert!(url.ends_with("&backend=https%3A%2F%2Fplus.thethock.com"));
        let key = url.split("key=").nth(1).unwrap().split('&').next().unwrap();
        assert_eq!(key.len(), 43);
    }

    #[gpui::test]
    async fn only_the_owner_talks_to_the_phone(cx: &mut TestAppContext) {
        use crate::vault_role::tests::{all_roles, become_editor, vault_as};
        for role in all_roles() {
            let files = [(".thock/config.toml", "schema = 1\n"), ("a.md", "a\n")];
            let vault = vault_as(&role, &files, cx).await;
            let service = cx.new(|cx| VaultSyncService::new(vault.project.clone(), cx));
            cx.run_until_parked();
            let is_elsewhere = |cx: &TestAppContext| {
                service.read_with(cx, |service, _| {
                    let is_elsewhere = matches!(
                        service.status(),
                        PhoneSyncState::RunsElsewhere { owner } if owner == "home-server"
                    );
                    assert_eq!(service.session.is_none(), is_elsewhere, "{role:?}");
                    is_elsewhere
                })
            };
            assert_eq!(
                is_elsewhere(cx),
                matches!(role, crate::vault_role::VaultRole::Editor { .. })
            );
            become_editor(&vault, cx).await;
            assert!(is_elsewhere(cx));
            // Asking by hand changes nothing, and the file that says so stays.
            service.update(cx, |service, cx| service.sync_now(cx));
            cx.executor().advance_clock(Duration::from_secs(600));
            cx.run_until_parked();
            assert!(is_elsewhere(cx));
            let state = vault.fs.load(&vault.root.join(STATE_FILE)).await.unwrap();
            assert_eq!(state, crate::vault_role::tests::EDITOR_STATE);
        }
    }

    /// A vault that other computers edit too.
    async fn shared_service(
        files: serde_json::Value,
        server: &Arc<Mutex<StubServer>>,
        cx: &mut TestAppContext,
    ) -> (Entity<VaultSyncService>, crate::owner_sync::tests::Home) {
        crate::owner_sync::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/vault", files).await;
        let service = start_service(&fs, server.clone(), cx).await;
        let project = service.read_with(cx, |service, _| service.project.clone());
        let home = crate::owner_sync::tests::Home::over(cx, fs, project).await;
        (service, home)
    }

    #[gpui::test(iterations = 5)]
    async fn a_phone_batch_and_a_computers_change_both_land(cx: &mut TestAppContext) {
        const NOTE: &str = "daily/2026-10-02.md";
        const TEXT: &str = "# Today\n\n## Day planner\n- [ ] Walk\n\n## Notes\nfirst\n";
        let server = Arc::new(Mutex::new(StubServer {
            phone_paired: true,
            ..Default::default()
        }));
        let files = serde_json::json!({ ".thock": {}, "daily": { "2026-10-02.md": TEXT } });
        let (service, home) = shared_service(files, &server, cx).await;
        let laptop = home.connect(cx).await;
        for (id, line) in [("c1", "- [ ] Buy a card"), ("c2", "- [ ] Call Ana")] {
            let write = write_json(id, NOTE, "Day planner", line);
            server.lock().unwrap().queue_write(NOTE, id, &write);
        }
        service.update(cx, |service, cx| service.sync_now(cx));
        let laptops = TEXT.replace("first\n", "first\nsecond\n");
        laptop.send("1", NOTE, Some(TEXT), &laptops).await;
        let result = laptop.result(cx, "1").await;
        assert_eq!(result.outcome, thock_sync_core::ChangeOutcome::Applied);
        crate::computer_link::tests::wait_until(cx, "the phone's writes land", || {
            server.lock().unwrap().acked_through == 2
        })
        .await;
        let both = laptops.replace(
            "- [ ] Walk\n",
            "- [ ] Walk\n- [ ] Buy a card\n- [ ] Call Ana\n",
        );
        assert_eq!(home.text(NOTE).await, Some(both));
        assert_eq!(
            home.fs
                .files()
                .iter()
                .filter(|path| path.starts_with("/vault/daily"))
                .count(),
            1
        );
    }

    /// An editing computer, its owner and a phone, the first two for real.
    #[gpui::test]
    async fn an_editing_computers_changes_reach_the_owner_and_the_phone(cx: &mut TestAppContext) {
        use crate::computer_link::tests::wait_until;
        use crate::editor_sync::tests::{Cable, Copy};
        const NOTE: &str = "daily/2026-10-02.md";
        let server = Arc::new(Mutex::new(StubServer {
            phone_paired: true,
            ..Default::default()
        }));
        let files = serde_json::json!({
            ".thock": {},
            "daily": { "2026-10-02.md": "# Today\n\n## Notes\nfirst\n" },
            "old name.md": "same\n",
            "gone.md": "x\n",
        });
        let (service, home) = shared_service(files, &server, cx).await;
        let cable = Cable::new();
        let copy = Copy::join(cx, &home, &cable).await;
        wait_until(cx, "the vault is on the phone", || {
            server.lock().unwrap().files.len() == 3
        })
        .await;

        let edited = "# Today\n\n## Notes\nfirst\nsecond\n";
        copy.write(NOTE, edited).await;
        copy.write("new.md", "new\n").await;
        copy.write("scan.pdf", "%PDF").await;
        copy.write("new name.md", "same\n").await;
        copy.delete("old name.md").await;
        copy.delete("gone.md").await;
        let expected = ["daily/2026-10-02.md", "new name.md", "new.md"];
        wait_until(cx, "the owner has everything", || {
            let notes = home.notes();
            notes.len() == 4 && notes.get(NOTE).map(String::as_str) == Some(edited)
        })
        .await;
        wait_until(cx, "the phone has every text", || {
            let server = server.lock().unwrap();
            let files = server.files.iter().filter(|(_, file)| !file.deleted);
            files.map(|(path, _)| path).eq(expected.iter())
                && server.plaintext(NOTE).as_deref() == Some(edited)
        })
        .await;
        let server_text = |path: &str| server.lock().unwrap().plaintext(path);
        assert_eq!(server_text("new.md").as_deref(), Some("new\n"));
        assert_eq!(server_text("new name.md").as_deref(), Some("same\n"));

        // And back: what the phone writes ends up on the editing computer.
        let write = write_json("c1", NOTE, "Notes", "- from the phone");
        server.lock().unwrap().queue_write(NOTE, "c1", &write);
        service.update(cx, |service, cx| service.sync_now(cx));
        wait_until(cx, "the phone's line is on the copy", || {
            copy.text(NOTE)
                .is_some_and(|text| text.contains("- from the phone") && text.contains("second"))
        })
        .await;
        copy.in_step(cx, &home).await;
    }

    #[gpui::test]
    async fn what_a_computer_sends_does_not_change_what_is_published(cx: &mut TestAppContext) {
        let server = Arc::new(Mutex::new(StubServer {
            phone_paired: true,
            ..Default::default()
        }));
        let files = serde_json::json!({ ".thock": { "config.toml": "" }, "a.md": "one\n" });
        let (service, home) = shared_service(files, &server, cx).await;
        let laptop = home.connect(cx).await;
        let long = "a long note\n".repeat(5 * 1024 * 1024 / 12 + 1);
        laptop
            .send_bytes("1", "scan.pdf", None, b"%PDF\0\xff")
            .await;
        laptop.send("2", "long.md", None, &long).await;
        laptop.send("3", "a.md", Some("one\n"), "two\n").await;
        for id in ["1", "2", "3"] {
            laptop.result(cx, id).await;
        }
        assert!(home.fs.is_file(Path::new("/vault/scan.pdf")).await);
        assert_eq!(
            home.text("long.md").await.map(|text| text.len()),
            Some(long.len())
        );
        crate::computer_link::tests::wait_until(cx, "the note is published", || {
            server.lock().unwrap().plaintext("a.md").as_deref() == Some("two\n")
        })
        .await;
        service.update(cx, |service, cx| service.sync_now(cx));
        cx.executor().advance_clock(Duration::from_secs(120));
        cx.run_until_parked();
        let server = server.lock().unwrap();
        let published: Vec<&str> = server.files.keys().map(String::as_str).collect();
        assert_eq!(published, [".thock/config.toml", "a.md"]);
        assert!(
            !server
                .requests
                .iter()
                .any(|request| request.contains("scan.pdf") || request.contains("long.md")),
            "{:?}",
            server.requests
        );
    }
}
