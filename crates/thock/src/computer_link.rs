//! The connection between a vault's owner and a computer that edits a copy of
//! it (spec `thock/specs/v65-vault-owner.md` §7): the link that pairs them,
//! TLS with a pinned key, the messages, the transfer of files, and finding
//! the owner again.
//!
//! This module moves messages and content and decides nothing about a vault.
//! Paths in messages are strings from another computer: they are handed to
//! the [`LinkHandler`] as they came and are never joined onto a folder here.
//! Received content is written under its hash in `.thock/sync/partial/`.
//!
//! Everything here runs on the background executor. The owner's listener is in
//! `computer_service.rs`.

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use async_tungstenite::tungstenite::{Message as Frame, protocol::WebSocketConfig};
use async_tungstenite::{WebSocketReceiver, WebSocketStream};
use fs::{Fs, RemoveOptions};
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, Either, Shared, select};
use futures::task::AtomicWaker;
use futures::{AsyncRead, AsyncWrite, FutureExt as _, Sink, SinkExt as _, StreamExt as _, ready};
use gpui::{BackgroundExecutor, Task};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, ServerConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use smol::Async;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write as _};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime};
use thock_sync_core::{ChangeOutcome, ChangeResult, DeleteChange, PutChange, Row, content_hash};
use util::ResultExt as _;

/// The port an owner listens on unless its `computers.toml` says otherwise.
pub const DEFAULT_PORT: u16 = 7558;
/// The address a computer listens on unless its `computers.toml` says
/// otherwise: every network it is on, of which [`may_call`] leaves some out.
pub const DEFAULT_BIND: &str = "0.0.0.0";
/// The version of the messages. Fields can be added without raising it.
pub const PROTOCOL: u32 = 1;
/// Where the received part of a file is kept (§6.1), inside the vault.
pub const PARTIAL_FOLDER: &str = ".thock/sync/partial";
/// The most file content one frame carries.
pub const CONTENT_FRAME: usize = 256 * 1024;
/// Files above this wait in the line for large files.
pub const LARGE_FILE: u64 = 1024 * 1024;

/// Room for the longest path with every byte escaped, and little else.
const MAX_HEADER: usize = 32 * 1024;
/// The two bytes in front of a header that hold its length.
const HEADER_LENGTH: usize = 2;
/// How many names and addresses of an owner are kept, offered and dialled.
pub const MAX_ADDRESSES: usize = 16;
pub(crate) const MAX_LINK_LENGTH: usize = 8 * 1024;
const MAX_NAME_CHARS: usize = 64;
const MAX_ID_LENGTH: usize = 128;

const PING_EVERY: Duration = Duration::from_secs(20);
const SILENCE_LIMIT: Duration = Duration::from_secs(60);
const CONNECT_DEADLINE: Duration = Duration::from_secs(10);
/// How long a proven owner may take to answer the first message. It may have
/// to wait for its app to come out of something else.
const ANSWER_DEADLINE: Duration = Duration::from_secs(30);
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(60);
/// A connection that held this long was a good one, so the pause starts over.
const STEADY_AFTER: Duration = Duration::from_secs(10);

/// What a peer may send before it has proven itself: inside the encryption,
/// and on the wire, where the handshake counts too.
const UNPROVEN_BYTES: usize = 1024;
const UNPROVEN_WIRE_BYTES: usize = 8 * 1024;

/// Received content is written in steps of this much, because each write waits
/// for the disk. Losing power loses at most this much of a transfer, and all
/// transfers of a connection together hold no more than this in memory.
const WRITE_STEP: usize = 4 * 1024 * 1024;
const PARTIAL_DAYS: u64 = 7;
/// What interrupted transfers may keep on the disk, per vault.
const PARTIAL_BYTES: u64 = 10_000_000_000;

/// What the unanswered requests of a peer may take: their size, and about what
/// this side keeps for each. One that sends every changed file of a large vault
/// at once stays far below it.
const MAX_ASKED: usize = 256 * 1024 * 1024;
const ASKED_OVERHEAD: usize = 1024;

/// How many addresses of an owner are dialled at once. Its names come from the
/// other side, and each can have many.
const MAX_SOCKETS: usize = 32;
/// The kernel's send buffer. What is in it can no longer be overtaken, so a
/// buffer of many frames would keep a note waiting behind a video.
const SEND_BUFFER: usize = CONTENT_FRAME;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// --- secrets ---

/// A device secret or a one-time code. Its text is never printed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Secret(…)")
    }
}

impl Secret {
    /// A new device secret: 32 random bytes.
    pub fn new_device_secret() -> Self {
        Self(hex::encode(rand::random::<[u8; 32]>()))
    }

    /// A new one-time code: 16 random bytes.
    pub fn new_code() -> Self {
        Self(hex::encode(rand::random::<[u8; 16]>()))
    }

    /// A secret read back from where it was kept.
    pub fn from_text(text: String) -> Self {
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// What the owner keeps in place of the secret.
    pub fn sha256(&self) -> String {
        content_hash(self.0.as_bytes())
    }
}

/// Compares two strings in a time that does not depend on where they differ.
pub(crate) fn constant_time_eq(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && std::hint::black_box(
            left.bytes()
                .zip(right.bytes())
                .fold(0, |difference, (left, right)| difference | (left ^ right)),
        ) == 0
}

pub(crate) fn is_lower_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// A hash from another computer becomes a file name in `partial/`, so nothing
/// but a hash may pass.
fn is_hash(text: &str) -> bool {
    is_lower_hex(text, 64)
}

// --- the link a person carries ---

/// What the link `thock://computer?…` says (§7.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerInvite {
    /// The owner's name.
    pub name: String,
    pub port: u16,
    pub addresses: Vec<String>,
    /// The SHA-256 of the owner's public key.
    pub fingerprint: String,
    pub code: Secret,
}

impl ComputerInvite {
    pub fn to_link(&self) -> String {
        let mut link = format!(
            "thock://computer?v=1&name={}&port={}",
            urlencoding::encode(&self.name),
            self.port
        );
        for address in &self.addresses {
            link.push_str("&a=");
            link.push_str(&urlencoding::encode(address));
        }
        link.push_str(&format!(
            "&fp={}&code={}",
            self.fingerprint,
            self.code.as_str()
        ));
        link
    }

    /// Reads a link someone pasted. Every field is checked, because the text
    /// can come from anywhere.
    pub fn parse(text: &str) -> Result<Self> {
        const NOT_A_LINK: &str = "This isn't a link from Connect a computer in Thock.";
        const DAMAGED: &str = "Part of this link is missing or changed. Copy it again.";

        let text = text.trim();
        ensure!(text.len() <= MAX_LINK_LENGTH, NOT_A_LINK);
        let query = text.strip_prefix("thock://computer?").context(NOT_A_LINK)?;

        let mut version = None;
        let mut name = None;
        let mut port = None;
        let mut fingerprint = None;
        let mut code = None;
        let mut addresses = Vec::new();
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').context(DAMAGED)?;
            let value = urlencoding::decode(value)
                .map_err(|_| anyhow!(DAMAGED))?
                .into_owned();
            let field = match key {
                "v" => &mut version,
                "name" => &mut name,
                "port" => &mut port,
                "fp" => &mut fingerprint,
                "code" => &mut code,
                "a" => {
                    ensure!(is_address(&value), DAMAGED);
                    ensure!(addresses.len() < MAX_ADDRESSES, DAMAGED);
                    addresses.push(value);
                    continue;
                }
                _ => continue,
            };
            ensure!(field.is_none(), DAMAGED);
            *field = Some(value);
        }

        ensure!(
            version.context(DAMAGED)? == "1",
            "This link is from a newer Thock. Update Thock on this computer, then paste it again."
        );
        let name = name.context(DAMAGED)?;
        ensure!(is_computer_name(&name), DAMAGED);
        let port = port
            .context(DAMAGED)?
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .context(DAMAGED)?;
        let fingerprint = fingerprint.context(DAMAGED)?;
        ensure!(is_hash(&fingerprint), DAMAGED);
        let code = code.context(DAMAGED)?;
        ensure!(is_lower_hex(&code, 32), DAMAGED);
        ensure!(!addresses.is_empty(), DAMAGED);
        Ok(Self {
            name,
            port,
            addresses,
            fingerprint,
            code: Secret(code),
        })
    }
}

fn is_computer_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_NAME_CHARS
        && !name.chars().any(char::is_control)
}

/// Whether `text` can be the name or address of a computer: an IP address or
/// a host name, without a port.
pub fn is_address(text: &str) -> bool {
    text.parse::<IpAddr>().is_ok()
        || (text.len() <= 253
            && text.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            }))
}

// --- messages ---

/// Every message (§7.4). A message is the JSON header of one frame; `row` and
/// `content` can have file content after the header.
///
/// To add a message, add a variant and an arm in `receive_message`, which
/// passes it on as a [`LinkEvent`] if it is not about moving content. A Thock
/// that does not know the message ignores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    // The first message of a connection, and its answers.
    Hello(Hello),
    Pair {
        protocol: u32,
        code: Secret,
        name: String,
    },
    Welcome(Welcome),
    Paired {
        secret: Secret,
        vault_id: String,
        /// The name the owner lists this computer under.
        name: String,
    },
    Refused(Refusal),
    /// The first message of an owner that calls a computer waiting to be handed
    /// a vault (§11.1). That computer answers `kept` the first time and `hello`
    /// from then on, and the connection goes on as if it had called.
    Calling(Calling),
    /// The answer to `hello` of a computer that gave the vault away: where it
    /// is now. The caller answers `kept`.
    Moved(Moved),
    /// What the message before told is written down.
    Kept,
    /// Moving the vault from one computer to the other, over an open
    /// connection.
    Handover(HandoverMessage),

    // What the owner tells.
    Row(RowMessage),
    CaughtUp {
        number: u64,
    },
    Result(ChangeResult),
    /// What the computer may use the Thock Agent with (§7.8). Sent again until
    /// it answers `have_agent_credential`.
    AgentCredential {
        id: String,
        credential: Secret,
    },
    /// It may no longer use the Thock Agent.
    AgentCredentialEnded,

    // What an editing computer asks for.
    Put(PutMessage),
    Delete(DeleteChange),
    Get {
        /// Names this transfer in the messages below. Made by the asker.
        id: String,
        path: String,
        hash: String,
        from: u64,
    },
    /// It has brought its files and the owner's back in step after the owner's
    /// record had not gone on from where it was (§8.7).
    Reconciled {
        /// How many second versions that made.
        second_versions: u64,
    },
    /// It gives up its copy. The owner forgets it, which ends the connection.
    ForgetMe,
    /// It keeps the agent credential `id`, so the owner no longer has to.
    HaveAgentCredential {
        id: String,
    },
    /// The owner's last word after `forget_me`: it no longer lists the computer.
    Forgotten,

    // Content, either way. `id` is that of the `put` or the `get`.
    /// The receiver holds the first `offset` bytes and wants the rest.
    SendFrom {
        id: String,
        offset: u64,
    },
    /// The bytes after the header belong at `from` of a file of `size` bytes.
    Content {
        id: String,
        from: u64,
        size: u64,
    },
    /// The sender no longer has the content it announced.
    ContentGone {
        id: String,
    },
    /// The receiver does not want the rest.
    StopContent {
        id: String,
    },

    Ping,
    Pong,

    /// A message of a newer Thock.
    #[serde(other)]
    Unknown,
}

/// Who an editing computer is and how far it has the owner's changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub secret: Secret,
    pub vault_id: String,
    pub epoch: u64,
    pub have_through: u64,
    /// The check value of change `have_through`; empty when the computer has
    /// no place to continue from.
    pub check: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub epoch: u64,
    pub name: String,
    pub addresses: Vec<String>,
    /// The owner's latest change number.
    pub head: u64,
    pub continues: bool,
}

/// An owner calls a computer that waits for its vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Calling {
    pub protocol: u32,
    /// The code of the link, until it was used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Secret>,
    /// What each of the two knows the other by from the first call on.
    pub secret: Secret,
    pub vault_id: String,
    /// The name the owner lists the computer under.
    pub name: String,
    /// The owner's own name.
    pub owner: String,
}

/// Where a vault went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    /// The new owner's.
    pub epoch: u64,
    pub owner: OwnerContact,
}

/// The messages of §11.1. The owner asks, sends its secrets one by one and then
/// the offer, whose files the other computer gets like any other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum HandoverMessage {
    /// Whether the computer can take the vault now.
    Ask,
    Standing(TakerStanding),
    /// Something of the owner's keychain that belongs to the offer `id`.
    Secret {
        id: String,
        /// The name it is kept under on both computers.
        url: String,
        username: String,
        secret: Secret,
    },
    Offer(Offer),
    /// The computer does not take the offer `id` and has kept nothing of it.
    /// Without a sentence it may be offered again.
    Declined {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sentence: Option<String>,
    },
    /// The computer owns the vault.
    Accepted {
        id: String,
        owner: OwnerContact,
    },
    /// The former owner's history, as a list of files to get (§11.1 stage 6).
    History {
        hash: String,
        size: u64,
    },
    /// The new owner has all of it.
    HistoryKept,
    #[serde(other)]
    Unknown,
}

/// How a computer stands that a vault may be moved to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakerStanding {
    /// Where the others will find it as their owner.
    pub owner: OwnerContact,
    /// Changes made there that the present owner doesn't have.
    pub waiting: usize,
    /// Files of the present owner that are not there yet.
    pub missing: usize,
    /// It has a connection to Thock Plus of its own, which one that came with
    /// the vault would replace.
    pub has_plus: bool,
    /// Why it can't take the vault, when waiting doesn't help.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// The owner's part, on offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub id: String,
    /// The new owner's.
    pub epoch: u64,
    /// The key by which the former owner will know the new one. A computer
    /// that has another one now can't take the offer.
    pub fingerprint: String,
    pub files: Vec<OfferedFile>,
    /// How many `secret`s went before this.
    pub secrets: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferedFile {
    pub name: String,
    pub hash: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{sentence}")]
pub struct Refusal {
    pub code: RefusalCode,
    pub sentence: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    /// The two computers speak different versions of the messages.
    Protocol,
    /// The one-time code is wrong, used or too old.
    WrongCode,
    /// The owner does not know this secret.
    UnknownComputer,
    /// The owner's vault is not the one this computer has a copy of.
    OtherVault,
    /// The owner cannot answer at the moment.
    NotReady,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowMessage {
    #[serde(flatten)]
    pub row: Row,
    /// The file's size, 0 for a deleted one.
    #[serde(default)]
    pub size: u64,
    /// The check value of the row's change number.
    pub check: String,
    /// The file's content follows the header.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub content: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutMessage {
    #[serde(flatten)]
    pub change: PutChange,
    pub size: u64,
}

/// The parts of a first message that every version has.
#[derive(Debug, Deserialize)]
struct FirstMessage {
    protocol: Option<u32>,
    secret: Option<Secret>,
    code: Option<Secret>,
}

fn encode_frame(message: &Message, content: &[u8]) -> Result<Vec<u8>> {
    let header = serde_json::to_vec(message)?;
    ensure!(header.len() <= MAX_HEADER, "a message is too long to send");
    ensure!(
        content.len() <= CONTENT_FRAME,
        "too much content for a frame"
    );
    let mut frame = Vec::with_capacity(HEADER_LENGTH + header.len() + content.len());
    frame.extend_from_slice(&(header.len() as u16).to_be_bytes());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(content);
    Ok(frame)
}

fn split_frame(frame: &[u8]) -> Result<(&[u8], &[u8])> {
    let (length, rest) = frame
        .split_first_chunk::<HEADER_LENGTH>()
        .context("a frame without a header")?;
    let length = u16::from_be_bytes(*length) as usize;
    ensure!(length <= MAX_HEADER, "a header is too long");
    let (header, content) = rest
        .split_at_checked(length)
        .context("a frame shorter than its header")?;
    ensure!(
        content.len() <= CONTENT_FRAME,
        "a frame with too much content"
    );
    Ok((header, content))
}

fn decode_frame(frame: &[u8]) -> Result<(Message, &[u8])> {
    let (header, content) = split_frame(frame)?;
    let message: Message = serde_json::from_slice(header).context("a header can't be read")?;
    let may_have_content = matches!(message, Message::Content { .. } | Message::Unknown)
        || matches!(&message, Message::Row(row) if row.content);
    ensure!(
        content.is_empty() || may_have_content,
        "content after a message that has none"
    );
    Ok((message, content))
}

// --- the owner's identity, and TLS ---

/// The key an owner is known by, and a certificate for it. Only the key is
/// kept: the certificate carries it through the handshake and says nothing.
pub struct Identity {
    key: PrivatePkcs8KeyDer<'static>,
    certificate: CertificateDer<'static>,
    fingerprint: String,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        Self::from_key(rcgen::KeyPair::generate()?)
    }

    /// The identity [`Self::to_secret`] was made from.
    pub fn from_secret(secret: &str) -> Result<Self> {
        let der = hex::decode(secret.trim()).context("this computer's stored key is damaged")?;
        let key = rcgen::KeyPair::try_from(der).context("this computer's stored key is damaged")?;
        Self::from_key(key)
    }

    /// The private key as text, for the keychain.
    pub fn to_secret(&self) -> String {
        hex::encode(self.key.secret_pkcs8_der())
    }

    fn from_key(key: rcgen::KeyPair) -> Result<Self> {
        let certificate = rcgen::CertificateParams::new(vec!["thock".to_string()])?
            .self_signed(&key)?
            .der()
            .clone();
        let fingerprint = key_fingerprint(&certificate)?;
        Ok(Self {
            key: PrivatePkcs8KeyDer::from(key.serialize_der()),
            certificate,
            fingerprint,
        })
    }

    /// The SHA-256 of the public key, in hex.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(crate) fn server_config(&self) -> Result<Arc<ServerConfig>> {
        let mut config = ServerConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(vec![self.certificate.clone()], self.key.clone_key().into())?;
        config.send_tls13_tickets = 0;
        Ok(Arc::new(config))
    }
}

/// The library `rustls` uses elsewhere in the app, named here because more
/// than one is compiled in.
fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn key_fingerprint(certificate: &CertificateDer<'_>) -> Result<String, rustls::Error> {
    let certificate = rustls::server::ParsedCertificate::try_from(certificate)?;
    Ok(content_hash(&certificate.subject_public_key_info()))
}

/// Accepts the one owner whose key has the pinned fingerprint. The name, the
/// dates and the issuer of its certificate are not looked at. That the other
/// side holds the key, and has not only copied the certificate, is what the
/// handshake's signature proves, so it is checked as for any server.
#[derive(Debug)]
struct PinnedKey {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedKey {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if constant_time_eq(&key_fingerprint(certificate)?, &self.fingerprint) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _certificate: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("only TLS 1.3 is used".to_string()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn client_config(fingerprint: &str) -> Result<Arc<ClientConfig>> {
    let provider = crypto_provider();
    let mut config = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedKey {
            fingerprint: fingerprint.to_string(),
            provider,
        }))
        .with_no_client_auth();
    // A resumed session would skip the check of the key.
    config.resumption = rustls::client::Resumption::disabled();
    // The name would be readable on the wire.
    config.enable_sni = false;
    Ok(Arc::new(config))
}

/// How much a peer may still send before it has proven itself.
#[derive(Default)]
struct Allowance {
    proven: AtomicBool,
    plain: AtomicUsize,
    wire: AtomicUsize,
}

impl Allowance {
    fn count(&self, counter: &AtomicUsize, bytes: usize, limit: usize) -> io::Result<()> {
        if !self.proven.load(Ordering::Relaxed)
            && counter.fetch_add(bytes, Ordering::Relaxed) + bytes > limit
        {
            return Err(io::Error::other("too much was sent before a valid secret"));
        }
        Ok(())
    }
}

/// `rustls` over an asynchronous socket.
struct TlsStream {
    socket: Async<TcpStream>,
    tls: rustls::Connection,
    allowance: Arc<Allowance>,
}

/// Lets `rustls` read and write the socket as if it could not wait.
struct Unwaiting<'a, 'b> {
    socket: &'a mut Async<TcpStream>,
    cx: &'a mut std::task::Context<'b>,
}

fn unwaiting<T>(poll: Poll<io::Result<T>>) -> io::Result<T> {
    match poll {
        Poll::Ready(result) => result,
        Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
    }
}

impl io::Read for Unwaiting<'_, '_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        unwaiting(Pin::new(&mut *self.socket).poll_read(self.cx, buffer))
    }
}

impl io::Write for Unwaiting<'_, '_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        unwaiting(Pin::new(&mut *self.socket).poll_write(self.cx, buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl TlsStream {
    async fn handshake(
        socket: Async<TcpStream>,
        tls: rustls::Connection,
        allowance: Arc<Allowance>,
    ) -> io::Result<Self> {
        let mut this = Self {
            socket,
            tls,
            allowance,
        };
        std::future::poll_fn(|cx| {
            loop {
                let flushed = this.poll_write_packets(cx)?.is_ready();
                if this.tls.is_handshaking() {
                    if let Err(error) = ready!(this.poll_read_packets(cx)) {
                        // The other side is told why, if it still listens.
                        if let Poll::Ready(Err(error)) = this.poll_write_packets(cx) {
                            log::debug!("Thock: couldn't say why a call was ended: {error}");
                        }
                        return Poll::Ready(Err(error));
                    }
                } else if flushed {
                    return Poll::Ready(Ok(()));
                } else {
                    return Poll::Pending;
                }
            }
        })
        .await?;
        Ok(this)
    }

    fn poll_read_packets(&mut self, cx: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        let read = self.tls.read_tls(&mut Unwaiting {
            socket: &mut self.socket,
            cx,
        });
        match read {
            Ok(0) if self.tls.is_handshaking() => {
                return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
            }
            Ok(bytes) => self
                .allowance
                .count(&self.allowance.wire, bytes, UNPROVEN_WIRE_BYTES)?,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
            Err(error) => return Poll::Ready(Err(error)),
        }
        self.tls
            .process_new_packets()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Poll::Ready(Ok(()))
    }

    fn poll_write_packets(&mut self, cx: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        while self.tls.wants_write() {
            let written = self.tls.write_tls(&mut Unwaiting {
                socket: &mut self.socket,
                cx,
            });
            match written {
                Ok(0) => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncRead for TlsStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        loop {
            match this.tls.reader().read(buffer) {
                Ok(bytes) => {
                    this.allowance
                        .count(&this.allowance.plain, bytes, UNPROVEN_BYTES)?;
                    return Poll::Ready(Ok(bytes));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Poll::Ready(Err(error)),
            }
            ready!(this.poll_read_packets(cx))?;
        }
    }
}

impl AsyncWrite for TlsStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        ready!(this.poll_write_packets(cx))?;
        let taken = this.tls.writer().write(buffer)?;
        // What does not fit in the socket now goes out with the next call.
        if let Poll::Ready(Err(error)) = this.poll_write_packets(cx) {
            return Poll::Ready(Err(error));
        }
        Poll::Ready(Ok(taken))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().poll_write_packets(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.tls.send_close_notify();
        ready!(this.poll_write_packets(cx))?;
        Poll::Ready(this.socket.get_ref().shutdown(std::net::Shutdown::Write))
    }
}

// --- a connection before it carries files ---

/// An encrypted connection whose first messages are still being exchanged.
pub(crate) struct Channel {
    socket: WebSocketStream<TlsStream>,
    allowance: Arc<Allowance>,
}

fn frame_limits() -> WebSocketConfig {
    let most = HEADER_LENGTH + MAX_HEADER + CONTENT_FRAME;
    WebSocketConfig::default()
        .max_message_size(Some(most))
        .max_frame_size(Some(most))
}

fn prepare_socket(socket: &TcpStream) {
    socket.set_nodelay(true).log_err();
    socket2::SockRef::from(socket)
        .set_send_buffer_size(SEND_BUFFER)
        .log_err();
}

/// What a first message holds, before its version is known to be this one's.
pub(crate) struct FirstFrame {
    frame: Vec<u8>,
    pub protocol: Option<u32>,
    pub secret: Option<Secret>,
    pub code: Option<Secret>,
}

impl FirstFrame {
    pub fn message(&self) -> Result<Message> {
        Ok(decode_frame(&self.frame)?.0)
    }
}

impl Channel {
    /// The owner's end. Until [`Self::proven`] is called the other side can
    /// send only a few hundred bytes; the caller bounds the time.
    pub async fn accept(socket: Async<TcpStream>, config: Arc<ServerConfig>) -> Result<Self> {
        prepare_socket(socket.get_ref());
        let allowance = Arc::new(Allowance::default());
        let tls = rustls::ServerConnection::new(config)?;
        let stream = TlsStream::handshake(socket, tls.into(), allowance.clone()).await?;
        let socket =
            async_tungstenite::accept_async_with_config(stream, Some(frame_limits())).await?;
        Ok(Self { socket, allowance })
    }

    /// Lifts the limits on a peer that has shown a valid secret or code.
    pub fn proven(&self) {
        self.allowance.proven.store(true, Ordering::Relaxed);
    }

    async fn open(stream: TlsStream) -> Result<Self> {
        let allowance = stream.allowance.clone();
        let (socket, _) = async_tungstenite::client_async_with_config(
            "ws://thock/",
            stream,
            Some(frame_limits()),
        )
        .await?;
        Ok(Self { socket, allowance })
    }

    pub async fn send(&mut self, message: &Message) -> Result<()> {
        let frame = encode_frame(message, &[])?;
        self.socket.send(Frame::binary(frame)).await?;
        Ok(())
    }

    pub async fn receive_first(&mut self) -> Result<FirstFrame> {
        let frame = self.receive_frame().await?;
        let first: FirstMessage =
            serde_json::from_slice(split_frame(&frame)?.0).context("a header can't be read")?;
        Ok(FirstFrame {
            protocol: first.protocol,
            secret: first.secret,
            code: first.code,
            frame,
        })
    }

    pub async fn receive(&mut self) -> Result<Message> {
        Ok(decode_frame(&self.receive_frame().await?)?.0)
    }

    async fn receive_frame(&mut self) -> Result<Vec<u8>> {
        match self.socket.next().await.context("the connection ended")?? {
            Frame::Binary(bytes) => Ok(bytes.into()),
            _ => bail!("a frame of an unknown kind"),
        }
    }

    /// Sends a last message and ends the connection.
    pub async fn refuse(mut self, refusal: Refusal) -> Result<()> {
        self.send(&Message::Refused(refusal)).await?;
        self.finish().await
    }

    /// Ends the connection after what was sent.
    pub async fn finish(mut self) -> Result<()> {
        self.socket.close(None).await?;
        Ok(())
    }
}

// --- content being received ---

/// Why content did not arrive.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransferError {
    /// The connection ended. What arrived is kept, and asking again on the
    /// next connection goes on from there.
    #[error("the connection ended")]
    Disconnected,
    /// The other computer no longer has this content.
    #[error("the file changed on the other computer")]
    Gone,
    /// The sentence says how much room is missing, and where.
    #[error("{0}")]
    NoRoom(String),
    /// What arrived was not what was announced, or could not be written.
    #[error("{0}")]
    Failed(String),
}

type FreeSpace = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// The folder where content is put together (§6.1), by hash. One is shared by
/// every connection of a vault on this computer.
#[derive(Clone)]
pub struct PartialStore {
    fs: Arc<dyn Fs>,
    folder: Arc<Path>,
    /// What this computer is called in a sentence about its disk.
    computer: Arc<str>,
    in_use: FilesInUse,
    free_space: FreeSpace,
    most_kept: u64,
}

type FilesInUse = Arc<Mutex<HashSet<PathBuf>>>;

/// The files in use of every folder that has a [`PartialStore`]. A vault can
/// have one for the computers that call it and one for its owner, and neither
/// may delete what the other is writing. The file system is part of the key,
/// because tests have many with the same folders.
fn files_in_use(fs: &Arc<dyn Fs>, folder: &Path) -> FilesInUse {
    type Folders = HashMap<(usize, PathBuf), Weak<Mutex<HashSet<PathBuf>>>>;
    static FOLDERS: LazyLock<Mutex<Folders>> = LazyLock::new(Mutex::default);

    let mut folders = lock(&FOLDERS);
    folders.retain(|_, in_use| in_use.strong_count() > 0);
    let key = (Arc::as_ptr(fs).addr(), folder.to_path_buf());
    if let Some(in_use) = folders.get(&key).and_then(Weak::upgrade) {
        return in_use;
    }
    let in_use = FilesInUse::default();
    folders.insert(key, Arc::downgrade(&in_use));
    in_use
}

/// Keeps a file in `partial/` for one transfer.
#[derive(Debug)]
struct InUse {
    path: PathBuf,
    in_use: FilesInUse,
}

impl Drop for InUse {
    fn drop(&mut self) {
        lock(&self.in_use).remove(&self.path);
    }
}

/// Content that arrived whole and has the hash it was asked for by. Move the
/// file away or [`discard`](Self::discard) it: left alone it stays on the disk
/// for a week.
#[derive(Debug)]
pub struct ReceivedFile {
    file: InUse,
    size: u64,
}

impl ReceivedFile {
    pub fn path(&self) -> &Path {
        &self.file.path
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Removes the file, if it is still where it was received.
    pub async fn discard(self, fs: &Arc<dyn Fs>) {
        remove_file(fs, &self.file.path).await;
    }
}

async fn remove_file(fs: &Arc<dyn Fs>, path: &Path) {
    let options = RemoveOptions {
        recursive: false,
        ignore_if_not_exists: true,
    };
    fs.remove_file(path, options).await.log_err();
}

/// A file being put together.
struct Partial {
    store: PartialStore,
    file: InUse,
    hash: String,
    hasher: Sha256,
    /// How much is there, the bytes in `waiting` included.
    held: u64,
    waiting: Unwritten,
}

/// Received bytes on their way to the disk, counted in the total of their
/// connection.
#[derive(Default)]
struct Unwritten {
    bytes: Vec<u8>,
    total: Arc<AtomicUsize>,
}

impl Unwritten {
    fn add(&mut self, content: &[u8]) {
        self.bytes.extend_from_slice(content);
        self.total.fetch_add(content.len(), Ordering::Relaxed);
    }

    fn take(&mut self) -> Vec<u8> {
        self.total.fetch_sub(self.bytes.len(), Ordering::Relaxed);
        std::mem::take(&mut self.bytes)
    }
}

impl Drop for Unwritten {
    fn drop(&mut self) {
        self.take();
    }
}

impl PartialStore {
    /// `computer` is this computer's name as a sentence should have it.
    pub fn new(fs: Arc<dyn Fs>, vault_root: &Path, computer: &str) -> Self {
        let free_space: FreeSpace = if fs.is_fake() {
            Arc::new(|_| None)
        } else {
            Arc::new(free_space)
        };
        let folder: Arc<Path> = vault_root.join(PARTIAL_FOLDER).into();
        Self {
            in_use: files_in_use(&fs, &folder),
            fs,
            folder,
            computer: computer.into(),
            free_space,
            most_kept: PARTIAL_BYTES,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_free_space(&mut self, free_space: FreeSpace) {
        self.free_space = free_space;
    }

    pub fn fs(&self) -> &Arc<dyn Fs> {
        &self.fs
    }

    /// The files there, with when they were last added to and their size.
    async fn kept(&self) -> Result<Vec<(SystemTime, u64, PathBuf)>> {
        let mut kept = Vec::new();
        if !self.fs.is_dir(&self.folder).await {
            return Ok(kept);
        }
        let mut entries = self.fs.read_dir(&self.folder).await?;
        while let Some(path) = entries.next().await {
            let path = path?;
            if let Some(metadata) = self.fs.metadata(&path).await?
                && !metadata.is_dir
            {
                kept.push((metadata.mtime.timestamp_for_user(), metadata.len, path));
            }
        }
        Ok(kept)
    }

    /// Whether it was deleted, which it is not while a transfer has it.
    async fn delete_unused(&self, path: PathBuf) -> bool {
        // Claimed meanwhile, so that no transfer takes it up.
        if !lock(&self.in_use).insert(path.clone()) {
            return false;
        }
        let file = InUse {
            path,
            in_use: self.in_use.clone(),
        };
        remove_file(&self.fs, &file.path).await;
        true
    }

    /// Deletes what no transfer has added to for seven days.
    pub async fn delete_old(&self, now: SystemTime) -> Result<()> {
        let oldest = now
            .checked_sub(Duration::from_secs(PARTIAL_DAYS * 24 * 60 * 60))
            .context("the clock is wrong")?;
        for (modified, _, path) in self.kept().await? {
            if modified < oldest {
                self.delete_unused(path).await;
            }
        }
        Ok(())
    }

    /// Deletes the oldest files until the rest is within the limit. Those in use
    /// stay, and of the others the newest large one, or a file above the limit
    /// could never arrive over a connection that breaks.
    async fn delete_above_limit(&self) -> Result<()> {
        let mut kept = self.kept().await?;
        let mut total: u64 = kept.iter().map(|(_, size, _)| size).sum();
        if total <= self.most_kept {
            return Ok(());
        }
        kept.sort();
        let newest_large = {
            let in_use = lock(&self.in_use);
            kept.iter()
                .rposition(|(_, size, path)| *size > LARGE_FILE && !in_use.contains(path))
        };
        for (index, (_, size, path)) in kept.into_iter().enumerate() {
            if total <= self.most_kept {
                break;
            }
            if Some(index) != newest_large && self.delete_unused(path).await {
                total -= size;
            }
        }
        Ok(())
    }

    /// Two computers may send the same new file at the same moment. Only the
    /// first gets the name another connection can go on from.
    fn claim(&self, hash: &str) -> (InUse, bool) {
        let mut in_use = lock(&self.in_use);
        let mut path = self.folder.join(hash);
        let mut others = 0;
        while !in_use.insert(path.clone()) {
            others += 1;
            path = self.folder.join(format!("{hash}-{others}"));
        }
        let file = InUse {
            path,
            in_use: self.in_use.clone(),
        };
        (file, others == 0)
    }

    async fn begin(&self, hash: &str) -> Result<Partial, TransferError> {
        if !is_hash(hash) {
            return Err(TransferError::Failed("this is not a hash".to_string()));
        }
        let (file, first) = self.claim(hash);
        self.delete_above_limit().await.log_err();
        let mut partial = Partial {
            store: self.clone(),
            file,
            hash: hash.to_string(),
            hasher: Sha256::new(),
            held: 0,
            waiting: Unwritten::default(),
        };
        if first {
            partial.read_held().await.map_err(failed)?;
        } else {
            remove_file(&self.fs, &partial.file.path).await;
        }
        Ok(partial)
    }

    fn check_room(&self, missing: u64) -> Result<(), TransferError> {
        match (self.free_space)(&self.folder) {
            Some(free) if free < missing => Err(TransferError::NoRoom(format!(
                "{} has {} free, and this file needs {}.",
                self.computer,
                size_text(free),
                size_text(missing)
            ))),
            _ => Ok(()),
        }
    }
}

fn failed(error: anyhow::Error) -> TransferError {
    TransferError::Failed(format!("{error:#}"))
}

/// The room left for this user on the disk that holds `folder`, which may not
/// exist yet. `None` when the system does not say.
fn free_space(folder: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let existing = folder.ancestors().find(|folder| folder.exists())?;
        let disk = rustix::fs::statvfs(existing).log_err()?;
        Some(disk.f_bavail.saturating_mul(disk.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = folder;
        None
    }
}

fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    let mut size = bytes as f64 / 1000.;
    let mut unit = 0;
    while size >= 1000. && unit + 1 < UNITS.len() {
        size /= 1000.;
        unit += 1;
    }
    let unit = UNITS.get(unit).copied().unwrap_or_default();
    if size < 10. {
        format!("{size:.1} {unit}")
    } else {
        format!("{size:.0} {unit}")
    }
}

impl Partial {
    /// Takes up what an earlier transfer of the same content left.
    async fn read_held(&mut self) -> Result<()> {
        let fs = &self.store.fs;
        if !fs.is_file(&self.file.path).await {
            return Ok(());
        }
        let mut reader = fs.open_sync(&self.file.path).await?;
        let mut buffer = vec![0; CONTENT_FRAME];
        loop {
            let bytes = read_full(&mut reader, &mut buffer)?;
            self.hasher.update(buffer.get(..bytes).unwrap_or_default());
            self.held += bytes as u64;
            if bytes < buffer.len() {
                return Ok(());
            }
            smol::future::yield_now().await;
        }
    }

    async fn start_over(&mut self) {
        remove_file(&self.store.fs, &self.file.path).await;
        self.hasher = Sha256::new();
        self.held = 0;
        self.waiting.take();
    }

    async fn add(&mut self, content: &[u8]) -> Result<()> {
        self.hasher.update(content);
        self.held += content.len() as u64;
        self.waiting.add(content);
        if self.waiting.total.load(Ordering::Relaxed) >= WRITE_STEP {
            self.write_waiting().await?;
        }
        Ok(())
    }

    async fn write_waiting(&mut self) -> Result<()> {
        let waiting = self.waiting.take();
        if !waiting.is_empty() {
            self.store
                .fs
                .append_durably(&self.file.path, &waiting)
                .await
                .context("writing a received file")?;
        }
        Ok(())
    }

    /// The file, once every byte is here and the whole has the right hash.
    async fn finish(mut self) -> Result<ReceivedFile, TransferError> {
        self.write_waiting().await.map_err(failed)?;
        let fs = &self.store.fs;
        if self.held == 0 {
            fs.append_durably(&self.file.path, &[])
                .await
                .map_err(failed)?;
        }
        // The hash is of what arrived. The file can hold something else when a
        // write of an earlier connection ended late, or it was deleted.
        let on_disk = fs.metadata(&self.file.path).await.map_err(failed)?;
        let is_whole = on_disk.is_some_and(|file| !file.is_dir && file.len == self.held);
        if !is_whole || hex::encode(std::mem::take(&mut self.hasher).finalize()) != self.hash {
            remove_file(fs, &self.file.path).await;
            return Err(TransferError::Failed(
                "a file arrived damaged and will be asked for again".to_string(),
            ));
        }
        Ok(ReceivedFile {
            file: self.file,
            size: self.held,
        })
    }
}

/// Fills `buffer` as far as the file goes.
fn read_full(reader: &mut dyn Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while let Some(rest) = buffer.get_mut(filled..)
        && !rest.is_empty()
    {
        match reader.read(rest) {
            Ok(0) => break,
            Ok(bytes) => filled += bytes,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// A transfer this computer waits for.
struct Incoming {
    partial: Partial,
    /// Unknown until the first frame when the row that named the file is gone.
    size: Option<u64>,
    /// The content of a `put`, whose size its sender announced itself.
    is_put: bool,
    done: oneshot::Sender<Result<ReceivedFile, TransferError>>,
}

// --- content being sent ---

type Reader = Box<dyn Read + Send + Sync>;
type OpenReader = Box<dyn FnOnce() -> BoxFuture<'static, Result<Reader>> + Send>;

/// Content the other computer asked for.
struct Wanted {
    id: String,
    hash: String,
    size: u64,
    from: u64,
    /// The content of a `put`, whose sender must hear when it is gone.
    is_put: bool,
    /// Set for a `get`.
    _asked: Option<Asked>,
}

/// Content waiting for its turn. The file is opened only then.
struct Outgoing {
    wanted: Wanted,
    open: OpenReader,
}

struct OpenOutgoing {
    wanted: Wanted,
    reader: Reader,
    hasher: Sha256,
    position: u64,
}

enum Step {
    /// Part of what the receiver already holds was read. It is not sent, but
    /// without it the hash of the whole could not be checked.
    Skipped,
    Frame {
        frame: Vec<u8>,
        last: bool,
    },
    /// The file is no longer what was announced. The last frame is never sent
    /// then, so the receiver cannot take the file for whole.
    Gone,
}

impl OpenOutgoing {
    async fn open(outgoing: Outgoing) -> Result<Self, Wanted> {
        let Outgoing { wanted, open } = outgoing;
        if wanted.from > wanted.size {
            return Err(wanted);
        }
        match open().await {
            Ok(reader) => Ok(Self {
                wanted,
                reader,
                hasher: Sha256::new(),
                position: 0,
            }),
            Err(error) => {
                log::warn!("Thock: a file another computer waits for can't be read: {error:#}");
                Err(wanted)
            }
        }
    }

    fn step(&mut self) -> Result<Step> {
        let Wanted { id, size, from, .. } = &self.wanted;
        let skipping = self.position < *from;
        let end = if skipping { *from } else { *size };
        let length = (end - self.position).min(CONTENT_FRAME as u64) as usize;
        let mut content = vec![0; length];
        if read_full(&mut self.reader, &mut content)? < length {
            return Ok(Step::Gone);
        }
        self.hasher.update(&content);
        let start = self.position;
        self.position += length as u64;
        if skipping {
            return Ok(Step::Skipped);
        }
        let last = self.position == *size;
        if last && hex::encode(self.hasher.clone().finalize()) != self.wanted.hash {
            return Ok(Step::Gone);
        }
        let header = Message::Content {
            id: id.clone(),
            from: start,
            size: *size,
        };
        Ok(Step::Frame {
            frame: encode_frame(&header, &content)?,
            last,
        })
    }
}

/// What a request of the peer takes here, until it is answered and the answer
/// is on its way.
///
/// It waits in the lines of its connection, so it must not hold on to that.
struct Asked {
    total: Arc<AtomicUsize>,
    size: usize,
}

impl Asked {
    /// Fails when the peer asks for more than it hears the answers of.
    fn new(link: &Link, frame_length: usize) -> Result<Self> {
        let asked = Self {
            total: link.0.asked.clone(),
            size: ASKED_OVERHEAD + frame_length,
        };
        let before = asked.total.fetch_add(asked.size, Ordering::Relaxed);
        ensure!(before + asked.size <= MAX_ASKED, "too much was asked for");
        Ok(asked)
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.total.fetch_sub(self.size, Ordering::Relaxed);
    }
}

enum Waiting {
    Message(Message),
    Answer(Message, Asked),
    /// Its content is read when its turn comes, and left out if the file has
    /// changed by then.
    Row(RowMessage, PathBuf),
    Content(Outgoing),
}

/// The two lines of §7.5.
#[derive(Default)]
struct Lines {
    small: VecDeque<Waiting>,
    large: VecDeque<Outgoing>,
    /// Transfers the receiver gave up while they were being sent.
    stopped: HashSet<String>,
    closing: bool,
}

struct PendingPut {
    file: PathBuf,
    hash: String,
    size: u64,
}

struct LinkState {
    executor: BackgroundExecutor,
    store: PartialStore,
    lines: Mutex<Lines>,
    lines_changed: AtomicWaker,
    /// What all [`Asked`] of the connection take.
    asked: Arc<AtomicUsize>,
    /// What all [`Unwritten`] of the connection hold.
    unwritten: Arc<AtomicUsize>,
    /// Changes sent whose content the owner may still ask for.
    puts: Mutex<HashMap<String, PendingPut>>,
    /// `None` once the connection has ended.
    incoming: Mutex<Option<HashMap<String, Incoming>>>,
    last_sent: Mutex<Instant>,
    last_heard: Mutex<Instant>,
    aborted: AtomicBool,
    abort: AtomicWaker,
    over: AtomicBool,
    ended: Shared<oneshot::Receiver<()>>,
}

/// Marks a connection as ended when it is dropped, however that happens.
struct Ending {
    state: Arc<LinkState>,
    _ended: oneshot::Sender<()>,
}

impl Drop for Ending {
    fn drop(&mut self) {
        self.state.over.store(true, Ordering::SeqCst);
        // Nothing may wait for content that can no longer come.
        drop(lock(&self.state.incoming).take());
        let unsent = std::mem::take(&mut *lock(&self.state.lines));
        drop(unsent);
    }
}

/// One open connection to another computer, after both have proven
/// themselves. Clones are the same connection. What is sent after it has
/// ended is dropped, as if it had been lost on the way.
#[derive(Clone)]
pub struct Link(Arc<LinkState>);

/// What the owner answers a `put` with after reading its header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutAnswer {
    /// The header was enough.
    Result(ChangeResult),
    /// The content is needed to decide or to write.
    SendContent,
}

/// What the other computer says without waiting for an answer.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkEvent {
    Row {
        row: Row,
        size: u64,
        check: String,
        /// The file's content, already checked against the row's hash. When
        /// it is missing and wanted, [`Link::fetch`] it.
        content: Option<Vec<u8>>,
    },
    CaughtUp {
        number: u64,
    },
    Result(ChangeResult),
    /// The owner asked for the content of this `put` and the file no longer
    /// has it (`EditingComputer::content_gone`). No result will come.
    ContentGone {
        id: String,
    },
    /// The editing computer has finished reconciling (§8.7).
    Reconciled {
        second_versions: u64,
    },
    /// The owner lets this computer use the Thock Agent. The credential has not
    /// been checked.
    AgentCredential {
        id: String,
        credential: Secret,
    },
    AgentCredentialEnded,
    /// The editing computer keeps the agent credential it was sent.
    HaveAgentCredential {
        id: String,
    },
    Handover(HandoverMessage),
}

/// The layer above a connection: what a vault does with what arrives. An owner
/// implements all but `event`, which an editing computer needs; during a
/// handover one connection uses both.
///
/// Methods are called in the order messages arrived. The futures they return
/// run at the same time as each other and always to their end, even when the
/// connection is lost, so a change is never left half done.
pub trait LinkHandler: Send + Sync + 'static {
    /// The other computer wants the content `hash`, last seen at `path`, which
    /// is not checked. Returns the file that has it, or nothing when no file
    /// has it any more.
    fn open_content(&self, _path: String, _hash: String) -> BoxFuture<'static, Option<PathBuf>> {
        futures::future::ready(None).boxed()
    }

    /// Whether the header of a `put`, whose content has the given size, is
    /// enough to answer it. The path is not checked yet, here and below.
    fn put(&self, change: PutChange, _size: u64) -> BoxFuture<'static, PutAnswer> {
        futures::future::ready(PutAnswer::Result(not_the_owner(change.id))).boxed()
    }

    /// The content of a `put` has arrived in a file, whole and checked. Move
    /// the file into place; what is left of it afterwards is removed.
    fn put_content(&self, change: PutChange, _file: PathBuf) -> BoxFuture<'static, ChangeResult> {
        futures::future::ready(not_the_owner(change.id)).boxed()
    }

    fn delete(&self, change: DeleteChange) -> BoxFuture<'static, ChangeResult> {
        futures::future::ready(not_the_owner(change.id)).boxed()
    }

    /// The other computer gives up its copy and asks to be forgotten.
    fn forget_me(&self) -> BoxFuture<'static, ()> {
        futures::future::ready(()).boxed()
    }

    /// Must return at once: nothing else arrives until it does.
    fn event(&self, _event: LinkEvent) {}
}

fn not_the_owner(id: String) -> ChangeResult {
    transport_result(
        id,
        ChangeOutcome::Refused,
        Some("This computer doesn't own the vault.".to_string()),
    )
}

/// A result the owner's record has no part in. Its `number` is 0, which an
/// editing computer does not look at for these two outcomes.
fn transport_result(id: String, outcome: ChangeOutcome, sentence: Option<String>) -> ChangeResult {
    ChangeResult {
        id,
        outcome,
        second_version: None,
        number: 0,
        sentence,
        row: None,
    }
}

impl Link {
    fn new(store: PartialStore, executor: BackgroundExecutor) -> (Self, Ending) {
        let (ended_sender, ended) = oneshot::channel();
        let now = executor.now();
        let state = LinkState {
            executor,
            store,
            lines: Mutex::default(),
            lines_changed: AtomicWaker::new(),
            asked: Arc::default(),
            unwritten: Arc::default(),
            puts: Mutex::default(),
            incoming: Mutex::new(Some(HashMap::new())),
            last_sent: Mutex::new(now),
            last_heard: Mutex::new(now),
            aborted: AtomicBool::new(false),
            abort: AtomicWaker::new(),
            over: AtomicBool::new(false),
            ended: ended.shared(),
        };
        let state = Arc::new(state);
        let ending = Ending {
            state: state.clone(),
            _ended: ended_sender,
        };
        (Self(state), ending)
    }

    /// Changes what waits to be sent, unless the connection is over: nothing
    /// would take it from the lines again.
    fn change_lines(&self, change: impl FnOnce(&mut Lines)) {
        let mut lines = lock(&self.0.lines);
        if self.0.over.load(Ordering::SeqCst) {
            return;
        }
        change(&mut lines);
        drop(lines);
        self.0.lines_changed.wake();
    }

    fn wait(&self, waiting: Waiting) {
        self.change_lines(|lines| lines.small.push_back(waiting));
    }

    fn wait_for_content(&self, outgoing: Outgoing) {
        if outgoing.wanted.size > LARGE_FILE {
            self.change_lines(|lines| lines.large.push_back(outgoing));
        } else {
            self.wait(Waiting::Content(outgoing));
        }
    }

    /// Sends a message after those already waiting.
    pub fn send(&self, message: Message) {
        self.wait(Waiting::Message(message));
    }

    /// Sends the answer to something that was asked for.
    fn answer(&self, message: Message, asked: Asked) {
        self.wait(Waiting::Answer(message, asked));
    }

    /// Sends a message before everything that waits, which is dropped, and ends
    /// the connection.
    pub(crate) fn send_last(&self, message: Message) {
        self.change_lines(|lines| {
            *lines = Lines {
                small: VecDeque::from([Waiting::Message(message)]),
                closing: true,
                ..Lines::default()
            };
        });
    }

    /// Tells an editing computer what a file now is. With `file`, a file of up
    /// to 256 KB travels along. Leave it out while the computer catches up: it
    /// holds every row until `caught_up` and then asks for what it wants.
    pub fn send_row(&self, row: Row, size: u64, check: String, file: Option<PathBuf>) {
        let message = RowMessage {
            row,
            size,
            check,
            content: false,
        };
        match file {
            Some(file) if size <= CONTENT_FRAME as u64 && message.row.hash.is_some() => {
                self.wait(Waiting::Row(message, file))
            }
            _ => self.send(Message::Row(message)),
        }
    }

    /// Sends a change. `file` is read if the owner asks for its content.
    pub fn put(&self, change: PutChange, size: u64, file: PathBuf) {
        lock(&self.0.puts).insert(
            change.id.clone(),
            PendingPut {
                file,
                hash: change.content_hash.clone(),
                size,
            },
        );
        self.send(Message::Put(PutMessage { change, size }));
    }

    pub fn delete(&self, change: DeleteChange) {
        self.send(Message::Delete(change));
    }

    /// Asks for the content `hash`, going on from what an earlier connection
    /// brought. Give the size when it is known, so that a file too big for the
    /// disk is refused before it is asked for.
    pub fn fetch(
        &self,
        path: String,
        hash: String,
        size: Option<u64>,
    ) -> impl Future<Output = Result<ReceivedFile, TransferError>> + Send + 'static {
        let link = self.clone();
        async move {
            let id = hex::encode(rand::random::<[u8; 16]>());
            link.receive(id.clone(), &hash.clone(), size, false, |from| {
                (size != Some(from)).then_some(Message::Get {
                    id,
                    path,
                    hash,
                    from,
                })
            })
            .await
        }
    }

    /// Ends the connection once every waiting message is sent. Large files
    /// still waiting are not.
    pub fn close(&self) {
        lock(&self.0.lines).closing = true;
        self.0.lines_changed.wake();
    }

    /// Ends the connection now.
    pub fn abort(&self) {
        self.0.aborted.store(true, Ordering::SeqCst);
        self.0.abort.wake();
    }

    /// Resolves when the connection has ended and what it brought is saved.
    pub fn ended(&self) -> impl Future<Output = ()> + Send + 'static {
        self.0.ended.clone().map(drop)
    }

    pub(crate) fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Whether both computers can still talk, as far as this one knows.
    pub fn is_open(&self) -> bool {
        !self.0.over.load(Ordering::SeqCst) && !self.0.aborted.load(Ordering::SeqCst)
    }

    async fn receive(
        &self,
        id: String,
        hash: &str,
        size: Option<u64>,
        is_put: bool,
        ask: impl FnOnce(u64) -> Option<Message>,
    ) -> Result<ReceivedFile, TransferError> {
        let mut partial = self.0.store.begin(hash).await?;
        partial.waiting.total = self.0.unwritten.clone();
        if let Some(size) = size {
            if partial.held > size {
                partial.start_over().await;
            }
            if partial.held == size {
                if let Some(message) = ask(size) {
                    self.send(message);
                }
                return partial.finish().await;
            }
            self.0.store.check_room(size - partial.held)?;
        }
        let held = partial.held;
        let (done, arrived) = oneshot::channel();
        match lock(&self.0.incoming).as_mut() {
            Some(incoming) => {
                if incoming.contains_key(&id) {
                    return Err(TransferError::Failed("a change was sent twice".into()));
                }
                incoming.insert(
                    id,
                    Incoming {
                        partial,
                        size,
                        is_put,
                        done,
                    },
                );
            }
            None => return Err(TransferError::Disconnected),
        }
        if let Some(message) = ask(held) {
            self.send(message);
        }
        arrived.await.unwrap_or(Err(TransferError::Disconnected))
    }
}

// --- a connection at work ---

/// Serves an open connection until it ends.
async fn run_link(channel: Channel, link: Link, handler: Arc<dyn LinkHandler>, ending: Ending) {
    let (sender, receiver) = channel.socket.split();
    let result = {
        let work = futures::future::try_join4(
            read_frames(receiver, &link, &handler),
            write_frames(&link.0, sender, &handler),
            watch_silence(&link.0),
            keep_alive(&link),
        )
        .boxed();
        let aborted = std::future::poll_fn(|cx| {
            link.0.abort.register(cx.waker());
            if link.0.aborted.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        });
        match select(work, aborted).await {
            Either::Left((result, _)) => result.map(drop),
            Either::Right(_) => Ok(()),
        }
    };
    if let Err(error) = result {
        log::debug!("Thock: a connection to another computer ended: {error:#}");
    }
    // What arrived is written down before anyone can connect again and ask
    // where to go on from.
    let incoming = lock(&link.0.incoming).take().unwrap_or_default();
    for (_, mut transfer) in incoming {
        transfer.partial.write_waiting().await.log_err();
    }
    drop(ending);
}

/// Ends a connection on which nothing has arrived for a minute.
async fn watch_silence(state: &LinkState) -> Result<()> {
    loop {
        let heard = *lock(&state.last_heard);
        let silence = state.executor.now().saturating_duration_since(heard);
        match SILENCE_LIMIT.checked_sub(silence) {
            Some(rest) if !rest.is_zero() => state.executor.timer(rest).await,
            _ => bail!("nothing was heard for {} seconds", SILENCE_LIMIT.as_secs()),
        }
    }
}

async fn keep_alive(link: &Link) -> Result<()> {
    let state = &link.0;
    loop {
        let sent = *lock(&state.last_sent);
        let idle = state.executor.now().saturating_duration_since(sent);
        match PING_EVERY.checked_sub(idle) {
            Some(rest) if !rest.is_zero() => state.executor.timer(rest).await,
            _ => {
                *lock(&state.last_sent) = state.executor.now();
                link.send(Message::Ping);
            }
        }
    }
}

/// Sends what waits, small before large: whatever is in the small line goes
/// out before the next frame of a large file.
async fn write_frames<S>(
    state: &LinkState,
    mut socket: S,
    handler: &Arc<dyn LinkHandler>,
) -> Result<()>
where
    S: Sink<Frame> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    let mut large: Option<OpenOutgoing> = None;
    let mut next_large_frame = None;
    loop {
        if let Some(waiting) = next_small(state) {
            write_small(state, &mut socket, waiting, handler).await?;
            continue;
        }
        if let Some((frame, last)) = next_large_frame.take() {
            write_frame(state, &mut socket, frame).await?;
            if last {
                large = None;
            }
            continue;
        }
        if lock(&state.lines).closing {
            in_time(state, socket.close()).await?;
            bail!("this computer ended the connection");
        }
        if large
            .as_ref()
            .is_some_and(|content| was_stopped(state, &content.wanted.id))
        {
            large = None;
        }
        if let Some(content) = &mut large {
            match content.step().log_err().unwrap_or(Step::Gone) {
                Step::Skipped => {}
                Step::Frame { frame, last } => next_large_frame = Some((frame, last)),
                Step::Gone => {
                    content_gone(state, &mut socket, &content.wanted, handler).await?;
                    large = None;
                }
            }
            // Reading a long file must not keep the thread from the rest.
            smol::future::yield_now().await;
            continue;
        }
        let next = {
            let mut lines = lock(&state.lines);
            let next = lines.large.pop_front();
            if let Some(next) = &next {
                // Said about an earlier transfer with the same id.
                lines.stopped.remove(&next.wanted.id);
            }
            next
        };
        if let Some(next) = next {
            match OpenOutgoing::open(next).await {
                Ok(content) => large = Some(content),
                Err(wanted) => content_gone(state, &mut socket, &wanted, handler).await?,
            }
            continue;
        }
        std::future::poll_fn(|cx| {
            state.lines_changed.register(cx.waker());
            let lines = lock(&state.lines);
            if lines.small.is_empty() && lines.large.is_empty() && !lines.closing {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await;
    }
}

fn next_small(state: &LinkState) -> Option<Waiting> {
    lock(&state.lines).small.pop_front()
}

fn was_stopped(state: &LinkState, id: &str) -> bool {
    lock(&state.lines).stopped.remove(id)
}

async fn write_small<S>(
    state: &LinkState,
    socket: &mut S,
    waiting: Waiting,
    handler: &Arc<dyn LinkHandler>,
) -> Result<()>
where
    S: Sink<Frame> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    match waiting {
        Waiting::Message(message) => write_frame(state, socket, encode_frame(&message, &[])?).await,
        Waiting::Answer(message, _asked) => {
            write_frame(state, socket, encode_frame(&message, &[])?).await
        }
        Waiting::Row(mut row, file) => {
            let content = read_small(&state.store.fs, &file, row.size)
                .await
                .filter(|content| Some(content_hash(content)) == row.row.hash);
            row.content = content.is_some();
            let content = content.unwrap_or_default();
            write_frame(state, socket, encode_frame(&Message::Row(row), &content)?).await
        }
        Waiting::Content(outgoing) => {
            let mut content = match OpenOutgoing::open(outgoing).await {
                Ok(content) => content,
                Err(wanted) => return content_gone(state, socket, &wanted, handler).await,
            };
            loop {
                match content.step().log_err().unwrap_or(Step::Gone) {
                    Step::Skipped => {}
                    Step::Frame { frame, last } => {
                        write_frame(state, socket, frame).await?;
                        if last {
                            return Ok(());
                        }
                    }
                    Step::Gone => {
                        return content_gone(state, socket, &content.wanted, handler).await;
                    }
                }
            }
        }
    }
}

/// A file of `size` bytes, or `None` when it cannot be read or has grown.
async fn read_small(fs: &Arc<dyn Fs>, file: &Path, size: u64) -> Option<Vec<u8>> {
    let reader = fs.open_sync(file).await.log_err()?;
    let mut content = Vec::new();
    reader.take(size + 1).read_to_end(&mut content).log_err()?;
    (content.len() as u64 == size).then_some(content)
}

async fn content_gone<S>(
    state: &LinkState,
    socket: &mut S,
    wanted: &Wanted,
    handler: &Arc<dyn LinkHandler>,
) -> Result<()>
where
    S: Sink<Frame> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    let message = Message::ContentGone {
        id: wanted.id.clone(),
    };
    write_frame(state, socket, encode_frame(&message, &[])?).await?;
    if wanted.is_put {
        lock(&state.puts).remove(&wanted.id);
        handler.event(LinkEvent::ContentGone {
            id: wanted.id.clone(),
        });
    }
    Ok(())
}

async fn write_frame<S>(state: &LinkState, socket: &mut S, frame: Vec<u8>) -> Result<()>
where
    S: Sink<Frame> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    in_time(state, socket.send(Frame::binary(frame))).await?;
    *lock(&state.last_sent) = state.executor.now();
    Ok(())
}

/// Fails when the other computer doesn't take what is sent to it. What it sends
/// itself says nothing about that.
async fn in_time<E>(state: &LinkState, sending: impl Future<Output = Result<(), E>>) -> Result<()>
where
    E: std::error::Error + Send + Sync + 'static,
{
    match select(std::pin::pin!(sending), state.executor.timer(SILENCE_LIMIT)).await {
        Either::Left((sent, _)) => Ok(sent?),
        Either::Right(_) => bail!("nothing was taken for {} seconds", SILENCE_LIMIT.as_secs()),
    }
}

async fn read_frames(
    mut socket: WebSocketReceiver<TlsStream>,
    link: &Link,
    handler: &Arc<dyn LinkHandler>,
) -> Result<()> {
    while let Some(frame) = socket.next().await {
        *lock(&link.0.last_heard) = link.0.executor.now();
        match frame? {
            Frame::Binary(frame) => {
                let (message, content) = decode_frame(&frame)?;
                receive_message(link, handler, message, content, frame.len()).await?;
            }
            Frame::Close(_) => break,
            _ => bail!("a frame of an unknown kind"),
        }
    }
    bail!("the other computer ended the connection")
}

/// Acts on one message. An error ends the connection: it means the other side
/// does not follow the rules, and nothing it says next can be relied on.
async fn receive_message(
    link: &Link,
    handler: &Arc<dyn LinkHandler>,
    message: Message,
    content: &[u8],
    frame_length: usize,
) -> Result<()> {
    let state = &link.0;
    match message {
        Message::Ping => link.answer(Message::Pong, Asked::new(link, frame_length)?),
        Message::Pong => {}

        Message::Row(row) => {
            ensure!(
                row.row.hash.as_deref().is_none_or(is_hash),
                "a row without a proper hash"
            );
            if row.content {
                ensure!(
                    row.row.hash == Some(content_hash(content)),
                    "a row whose content is not what it says"
                );
            }
            handler.event(LinkEvent::Row {
                row: row.row,
                size: row.size,
                check: row.check,
                content: row.content.then(|| content.to_vec()),
            });
        }
        Message::CaughtUp { number } => handler.event(LinkEvent::CaughtUp { number }),
        Message::Result(result) => {
            lock(&state.puts).remove(&result.id);
            handler.event(LinkEvent::Result(result));
        }

        Message::Put(PutMessage { change, size }) => {
            ensure!(change.id.len() <= MAX_ID_LENGTH, "a change with a long id");
            ensure!(
                is_hash(&change.content_hash) && change.base_hash.as_deref().is_none_or(is_hash),
                "a change without proper hashes"
            );
            let asked = Asked::new(link, frame_length)?;
            let answer = handler.put(change.clone(), size);
            let task = answer_put(link.clone(), handler.clone(), change, size, answer, asked);
            state.executor.spawn(task).detach();
        }
        Message::Delete(change) => {
            ensure!(change.id.len() <= MAX_ID_LENGTH, "a change with a long id");
            ensure!(is_hash(&change.base_hash), "a change without proper hashes");
            let asked = Asked::new(link, frame_length)?;
            let result = handler.delete(change);
            let link = link.clone();
            state
                .executor
                .spawn(async move { link.answer(Message::Result(result.await), asked) })
                .detach();
        }
        Message::Get {
            id,
            path,
            hash,
            from,
        } => {
            ensure!(id.len() <= MAX_ID_LENGTH, "a request with a long id");
            ensure!(is_hash(&hash), "a request without a proper hash");
            let asked = Asked::new(link, frame_length)?;
            let file = handler.open_content(path, hash.clone());
            let link = link.clone();
            state
                .executor
                .spawn(async move {
                    match file_size(&link.0.store.fs, file.await).await {
                        Some((file, size)) => link.wait_for_content(outgoing_file(
                            &link.0.store.fs,
                            file,
                            Wanted {
                                id,
                                hash,
                                size,
                                from,
                                is_put: false,
                                _asked: Some(asked),
                            },
                        )),
                        None => link.answer(Message::ContentGone { id }, asked),
                    }
                })
                .detach();
        }

        Message::Reconciled { second_versions } => {
            handler.event(LinkEvent::Reconciled { second_versions })
        }
        Message::ForgetMe => {
            let asked = Asked::new(link, frame_length)?;
            let forgetting = handler.forget_me();
            state
                .executor
                .spawn(async move {
                    forgetting.await;
                    drop(asked);
                })
                .detach()
        }
        Message::Forgotten => {}

        Message::AgentCredential { id, credential } => {
            handler.event(LinkEvent::AgentCredential { id, credential })
        }
        Message::AgentCredentialEnded => handler.event(LinkEvent::AgentCredentialEnded),
        Message::HaveAgentCredential { id } => handler.event(LinkEvent::HaveAgentCredential { id }),
        Message::Handover(message) => {
            let hashes: Vec<&String> = match &message {
                HandoverMessage::Offer(offer) => {
                    offer.files.iter().map(|file| &file.hash).collect()
                }
                HandoverMessage::History { hash, .. } => vec![hash],
                _ => Vec::new(),
            };
            ensure!(
                hashes.into_iter().all(|hash| is_hash(hash)),
                "an offer without proper hashes"
            );
            handler.event(LinkEvent::Handover(message))
        }

        Message::SendFrom { id, offset } => {
            // Unknown when the result overtook it, which leaves nothing to do.
            if let Some(put) = lock(&state.puts).remove(&id) {
                ensure!(offset <= put.size, "content was asked for past its end");
                if offset < put.size {
                    link.wait_for_content(outgoing_file(
                        &state.store.fs,
                        put.file,
                        Wanted {
                            id,
                            hash: put.hash,
                            size: put.size,
                            from: offset,
                            is_put: true,
                            _asked: None,
                        },
                    ));
                }
            }
        }
        Message::Content { id, from, size } => {
            receive_content(link, id, from, size, content).await?
        }
        Message::ContentGone { id } => {
            let transfer = take_incoming(state, &id);
            if let Some(mut transfer) = transfer {
                transfer.partial.start_over().await;
                transfer.done.send(Err(TransferError::Gone)).ok();
            }
        }
        Message::StopContent { id } => {
            let mut lines = lock(&state.lines);
            let waiting = lines.large.len();
            lines.large.retain(|outgoing| outgoing.wanted.id != id);
            if lines.large.len() == waiting {
                // Only the transfer under way is looked for by id, and there
                // is one, so older ids have no use.
                lines.stopped.clear();
                lines.stopped.insert(id);
            }
        }

        Message::Hello(_)
        | Message::Pair { .. }
        | Message::Welcome(_)
        | Message::Paired { .. }
        | Message::Calling(_)
        | Message::Moved(_)
        | Message::Kept
        | Message::Refused(_) => bail!("a first message in the middle of a connection"),
        Message::Unknown => log::debug!("Thock: ignored a message of a newer Thock"),
    }
    Ok(())
}

async fn file_size(fs: &Arc<dyn Fs>, file: Option<PathBuf>) -> Option<(PathBuf, u64)> {
    let file = file?;
    let metadata = fs.metadata(&file).await.log_err()??;
    (!metadata.is_dir && !metadata.is_fifo).then_some((file, metadata.len))
}

fn outgoing_file(fs: &Arc<dyn Fs>, file: PathBuf, wanted: Wanted) -> Outgoing {
    let fs = fs.clone();
    Outgoing {
        wanted,
        open: Box::new(move || async move { fs.open_sync(&file).await }.boxed()),
    }
}

async fn answer_put(
    link: Link,
    handler: Arc<dyn LinkHandler>,
    change: PutChange,
    size: u64,
    answer: BoxFuture<'static, PutAnswer>,
    asked: Asked,
) {
    let id = change.id.clone();
    let result = match answer.await {
        PutAnswer::Result(result) => result,
        PutAnswer::SendContent => {
            let hash = change.content_hash.clone();
            let received = link
                .receive(id.clone(), &hash, Some(size), true, |offset| {
                    Some(Message::SendFrom {
                        id: id.clone(),
                        offset,
                    })
                })
                .await;
            match received {
                Ok(file) => {
                    let result = handler.put_content(change, file.path().to_path_buf()).await;
                    file.discard(&link.0.store.fs).await;
                    result
                }
                // The sender gives the change up, or sends it again when it
                // is back.
                Err(TransferError::Gone | TransferError::Disconnected) => return,
                Err(TransferError::NoRoom(sentence)) => {
                    transport_result(id, ChangeOutcome::Refused, Some(sentence))
                }
                Err(TransferError::Failed(error)) => {
                    log::warn!("Thock: a change from another computer wasn't received: {error}");
                    transport_result(id, ChangeOutcome::Busy, None)
                }
            }
        }
    };
    link.answer(Message::Result(result), asked);
}

fn take_incoming(state: &LinkState, id: &str) -> Option<Incoming> {
    lock(&state.incoming).as_mut()?.remove(id)
}

async fn receive_content(
    link: &Link,
    id: String,
    from: u64,
    size: u64,
    content: &[u8],
) -> Result<()> {
    let state = &link.0;
    let Some(mut transfer) = take_incoming(state, &id) else {
        // Given up here while this was on its way.
        return Ok(());
    };
    if transfer.done.is_canceled() {
        transfer.partial.write_waiting().await.log_err();
        link.send(Message::StopContent { id });
        return Ok(());
    }
    ensure!(from == transfer.partial.held, "content out of order");
    match transfer.size {
        Some(expected) if size != expected => {
            ensure!(!transfer.is_put, "content of another size");
            // The file has grown or shrunk there since this was asked for.
            transfer.partial.start_over().await;
            transfer.done.send(Err(TransferError::Gone)).ok();
            link.send(Message::StopContent { id });
            return Ok(());
        }
        Some(_) => {}
        None => {
            let missing = size.saturating_sub(from);
            if let Err(error) = state.store.check_room(missing) {
                transfer.done.send(Err(error)).ok();
                link.send(Message::StopContent { id });
                return Ok(());
            }
            transfer.size = Some(size);
        }
    }
    let end = from + content.len() as u64;
    ensure!(end <= size, "content past its end");
    ensure!(
        !content.is_empty() || end == size,
        "a frame without content"
    );
    if let Err(error) = transfer.partial.add(content).await {
        transfer.done.send(Err(failed(error))).ok();
        link.send(Message::StopContent { id });
        return Ok(());
    }
    if end == size {
        let Incoming { partial, done, .. } = transfer;
        done.send(partial.finish().await).ok();
    } else if let Some(incoming) = lock(&state.incoming).as_mut() {
        incoming.insert(id, transfer);
    }
    Ok(())
}

// --- the editing computer's end ---

/// Where an owner can be found and how it is recognised (§7.3). Kept by an
/// editing computer with its state, and by an owner for a computer it calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerContact {
    pub name: String,
    /// The SHA-256 of the owner's public key.
    pub fingerprint: String,
    pub port: u16,
    /// What the link said, and later what the owner last said.
    pub addresses: Vec<String>,
    /// What the person added on this computer.
    #[serde(default)]
    pub added: Vec<String>,
}

impl OwnerContact {
    /// Whether another computer said something that can be called.
    pub(crate) fn is_usable(&self) -> bool {
        is_computer_name(&self.name)
            && is_hash(&self.fingerprint)
            && self.port != 0
            && !self.all_addresses().is_empty()
    }

    fn all_addresses(&self) -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        for address in self.added.iter().chain(&self.addresses) {
            if is_address(address) && !all.contains(address) && all.len() < MAX_ADDRESSES {
                all.push(address.clone());
            }
        }
        all
    }

    /// Takes the owner's present name and addresses. The address that worked
    /// just now is kept even when the owner does not know it by that name.
    fn update(&mut self, welcome: &Welcome, worked: &str) {
        if is_computer_name(&welcome.name) {
            self.name = welcome.name.clone();
        }
        let mut addresses: Vec<String> = welcome
            .addresses
            .iter()
            .filter(|address| is_address(address))
            .take(MAX_ADDRESSES - 1)
            .cloned()
            .collect();
        if !addresses.iter().any(|address| address == worked)
            && !self.added.iter().any(|address| address == worked)
        {
            addresses.insert(0, worked.to_string());
        }
        self.addresses = addresses;
    }
}

impl From<&ComputerInvite> for OwnerContact {
    fn from(invite: &ComputerInvite) -> Self {
        Self {
            name: invite.name.clone(),
            fingerprint: invite.fingerprint.clone(),
            port: invite.port,
            addresses: invite.addresses.clone(),
            added: Vec::new(),
        }
    }
}

/// Why there is no connection to the owner.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("{0} was not found. Is it on, and on the same network?")]
    NotFound(String),
    /// Its addresses are known, but at this port none of them let this computer
    /// in: it is off or away, Thock isn't open there, or a firewall is in the
    /// way. Those can't be told apart from here.
    #[error(
        "{owner} doesn't answer on port {port}. Is Thock open there, is it on the same network, \
         and does its firewall let this computer in?"
    )]
    NoAnswer { owner: String, port: u16 },
    /// Something answered at the owner's address without the owner's key.
    #[error("The computer at this address isn't {0}.")]
    NotTheOwner(String),
    #[error("{}", .0.sentence)]
    Refused(Refusal),
    #[error("the connection was lost: {0}")]
    Lost(String),
}

fn lost(error: anyhow::Error) -> LinkError {
    LinkError::Lost(format!("{error:#}"))
}

pub(crate) async fn before<T>(
    deadline: Duration,
    executor: &BackgroundExecutor,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    match select(std::pin::pin!(future), executor.timer(deadline)).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => bail!("no answer for {} seconds", deadline.as_secs()),
    }
}

/// Tries every address at once and keeps the first that proves the owner's
/// key. Returns the address with the connection.
async fn dial(
    contact: &OwnerContact,
    executor: &BackgroundExecutor,
) -> Result<(TlsStream, String), LinkError> {
    let config = client_config(&contact.fingerprint).map_err(lost)?;
    let sockets_left = AtomicUsize::new(MAX_SOCKETS);
    let sockets_left = &sockets_left;
    let attempts: Vec<_> = contact
        .all_addresses()
        .into_iter()
        .map(|address| {
            let config = config.clone();
            async move {
                let is_resolved = AtomicBool::new(false);
                before(CONNECT_DEADLINE, executor, async {
                    let mut sockets = smol::net::resolve((address.as_str(), contact.port)).await?;
                    is_resolved.store(!sockets.is_empty(), Ordering::Relaxed);
                    sockets.retain(|_| {
                        sockets_left
                            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                                left.checked_sub(1)
                            })
                            .is_ok()
                    });
                    let stream = dial_sockets(sockets, config).await?;
                    Ok((stream, address.clone()))
                })
                .await
                .map_err(|error| (error, is_resolved.load(Ordering::Relaxed)))
            }
            .boxed()
        })
        .collect();
    let mut attempts = futures::stream::FuturesUnordered::from_iter(attempts);
    let mut other_key = false;
    let mut no_answer = false;
    while let Some(attempt) = attempts.next().await {
        match attempt {
            Ok(found) => return Ok(found),
            Err((error, is_resolved)) => {
                other_key |= is_other_key(&error);
                no_answer |= is_resolved && !is_offline(&error);
                log::debug!("Thock: an address of the vault's owner didn't answer: {error:#}");
            }
        }
    }
    Err(if other_key {
        LinkError::NotTheOwner(contact.name.clone())
    } else if no_answer {
        LinkError::NoAnswer {
            owner: contact.name.clone(),
            port: contact.port,
        }
    } else {
        LinkError::NotFound(contact.name.clone())
    })
}

/// Whether nothing could be sent, because this computer is on no network that
/// leads there.
fn is_offline(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::NetworkUnreachable)
}

fn is_other_key(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .and_then(|error| error.get_ref())
        .and_then(|error| error.downcast_ref::<rustls::Error>())
        .is_some_and(|error| {
            *error
                == rustls::Error::InvalidCertificate(
                    CertificateError::ApplicationVerificationFailure,
                )
        })
}

/// Tries the addresses of one name at once: a network can swallow what is sent
/// to one of them without a word.
async fn dial_sockets(addresses: Vec<SocketAddr>, config: Arc<ClientConfig>) -> Result<TlsStream> {
    let mut attempts: futures::stream::FuturesUnordered<_> = addresses
        .into_iter()
        .map(|address| dial_socket(address, config.clone()))
        .collect();
    let mut failure = anyhow!("the name has no address");
    while let Some(attempt) = attempts.next().await {
        match attempt {
            Ok(stream) => return Ok(stream),
            // That something else answered says more than that nothing did.
            Err(error) if !is_other_key(&failure) => failure = error,
            Err(_) => {}
        }
    }
    Err(failure)
}

async fn dial_socket(address: SocketAddr, config: Arc<ClientConfig>) -> Result<TlsStream> {
    let socket = Async::<TcpStream>::connect(address).await?;
    prepare_socket(socket.get_ref());
    // The name is only a placeholder: it is neither sent nor checked.
    let tls = rustls::ClientConnection::new(config, ServerName::try_from("thock")?)?;
    let allowance = Arc::new(Allowance::default());
    allowance.proven.store(true, Ordering::Relaxed);
    Ok(TlsStream::handshake(socket, tls.into(), allowance).await?)
}

/// Sends the first message to the owner and returns its answer.
pub(crate) async fn introduce(
    contact: &OwnerContact,
    first: &Message,
    executor: &BackgroundExecutor,
) -> Result<(Channel, Message, String), LinkError> {
    let (stream, address) = dial(contact, executor).await?;
    let (channel, answer) = before(ANSWER_DEADLINE, executor, async {
        let mut channel = Channel::open(stream).await?;
        channel.send(first).await?;
        let answer = channel.receive().await?;
        Ok((channel, answer))
    })
    .await
    .map_err(lost)?;
    match answer {
        Message::Refused(refusal) => Err(LinkError::Refused(refusal)),
        answer => Ok((channel, answer, address)),
    }
}

/// What a computer has after it was let in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paired {
    pub contact: OwnerContact,
    /// Goes into this computer's keychain.
    pub secret: Secret,
    pub vault_id: String,
    /// The name the owner lists this computer under.
    pub name: String,
}

/// Uses a link: proves to its owner that the person let this computer in, and
/// brings back the secret it is known by from then on.
pub async fn pair_with_owner(
    invite: &ComputerInvite,
    own_name: &str,
    executor: &BackgroundExecutor,
) -> Result<Paired, LinkError> {
    let contact = OwnerContact::from(invite);
    let first = Message::Pair {
        protocol: PROTOCOL,
        code: invite.code.clone(),
        name: own_name.to_string(),
    };
    match introduce(&contact, &first, executor).await? {
        (
            _,
            Message::Paired {
                secret,
                vault_id,
                name,
            },
            _,
        ) => Ok(Paired {
            contact,
            secret,
            vault_id,
            name,
        }),
        _ => Err(LinkError::Lost("an unexpected answer".to_string())),
    }
}

/// How long an owner may take to forget a computer that asked for it.
const FORGET_DEADLINE: Duration = Duration::from_secs(10);

/// Tells the owner to forget this computer, over a connection of its own. Only
/// `Ok` means that it has.
pub async fn ask_to_be_forgotten(
    contact: &OwnerContact,
    secret: &Secret,
    vault_id: String,
    executor: &BackgroundExecutor,
) -> Result<(), LinkError> {
    let hello = Message::Hello(Hello {
        protocol: PROTOCOL,
        secret: secret.clone(),
        vault_id,
        epoch: 0,
        have_through: 0,
        check: String::new(),
    });
    let (mut channel, _, _) = match introduce(contact, &hello, executor).await {
        // It was forgotten before.
        Err(LinkError::Refused(refusal)) if refusal.code == RefusalCode::UnknownComputer => {
            return Ok(());
        }
        introduced => introduced?,
    };
    before(FORGET_DEADLINE, executor, async {
        channel.send(&Message::ForgetMe).await?;
        // The owner sends its rows until it has read this. A connection that
        // ends without its word may only have broken.
        while channel.receive().await? != Message::Forgotten {}
        Ok(())
    })
    .await
    .map_err(lost)
}

/// Where an editing computer stands, for its `hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    pub vault_id: String,
    /// The last epoch it saw.
    pub epoch: u64,
    pub position: thock_sync_core::Position,
}

/// The layer above [`follow_owner`]: the editing computer's state.
pub trait EditorSide: Send + Sync + 'static {
    /// Read again before every connection.
    fn standing(&self) -> BoxFuture<'static, Result<Standing>>;

    /// The owner let this computer in. Nothing has been sent or received yet.
    fn connected(&self, welcome: Welcome, link: Link) -> Arc<dyn LinkHandler>;

    /// There is no connection; the next try is after `next_try` at the latest.
    fn not_connected(&self, error: LinkError, next_try: Duration);

    /// The owner's name or addresses are to be kept as they are now.
    fn contact_changed(&self, contact: OwnerContact);

    /// The owner gave the vault to another computer, which is followed from now
    /// on. Resolves once that is written down.
    fn moved(&self, _moved: Moved) -> BoxFuture<'static, Result<()>> {
        futures::future::ready(Err(anyhow!("this computer can't follow the vault"))).boxed()
    }
}

/// Keeps this computer connected to its owner for as long as it exists.
pub struct Follow {
    contact: Arc<Mutex<OwnerContact>>,
    side: Arc<dyn EditorSide>,
    /// Holds one nudge. A clone would have room for one of its own.
    nudge: Mutex<mpsc::Sender<()>>,
    _task: Task<()>,
}

impl Follow {
    /// Tries at once instead of after the pause: the app was opened, the
    /// network changed, a file was saved. Does nothing while connected.
    pub fn nudge(&self) {
        // Full means one is waiting already.
        lock(&self.nudge).try_send(()).ok();
    }

    /// `thock::AddOwnerAddress` on an editing computer.
    pub fn add_address(&self, address: String) {
        let contact = {
            let mut contact = lock(&self.contact);
            if !contact.added.contains(&address) {
                contact.added.insert(0, address);
                contact.added.truncate(MAX_ADDRESSES);
            }
            contact.clone()
        };
        self.side.contact_changed(contact);
        self.nudge();
    }
}

pub fn follow_owner(
    contact: OwnerContact,
    secret: Secret,
    store: PartialStore,
    side: Arc<dyn EditorSide>,
    executor: BackgroundExecutor,
) -> Follow {
    let contact = Arc::new(Mutex::new(contact));
    let (nudge, nudged) = mpsc::channel(0);
    let task = executor.spawn(keep_following(
        contact.clone(),
        secret,
        store,
        side.clone(),
        executor.clone(),
        nudged,
    ));
    Follow {
        contact,
        side,
        nudge: Mutex::new(nudge),
        _task: task,
    }
}

fn next_pause(pause: Duration) -> Duration {
    (pause * 2).min(LONGEST_PAUSE)
}

async fn keep_following(
    contact: Arc<Mutex<OwnerContact>>,
    secret: Secret,
    store: PartialStore,
    side: Arc<dyn EditorSide>,
    executor: BackgroundExecutor,
    mut nudged: mpsc::Receiver<()>,
) {
    store.delete_old(SystemTime::now()).await.log_err();
    let mut pause = FIRST_PAUSE;
    loop {
        let error = match follow_once(&contact, &secret, &store, &side, &executor).await {
            Ok(held) => {
                if held >= STEADY_AFTER {
                    pause = FIRST_PAUSE;
                }
                // Asked for while there was a connection.
                while nudged.try_recv().is_ok() {}
                LinkError::Lost("the connection ended".to_string())
            }
            Err(error) => error,
        };
        if matches!(&error, LinkError::Refused(refusal) if refusal.code != RefusalCode::NotReady) {
            // The answer stays the same until a person does something.
            pause = LONGEST_PAUSE;
        }
        side.not_connected(error, pause);
        match select(executor.timer(pause), nudged.next()).await {
            Either::Right((None, _)) => return,
            _ => pause = next_pause(pause),
        }
    }
}

/// One connection, from dialling to its end. Returns how long it held.
async fn follow_once(
    contact: &Mutex<OwnerContact>,
    secret: &Secret,
    store: &PartialStore,
    side: &Arc<dyn EditorSide>,
    executor: &BackgroundExecutor,
) -> Result<Duration, LinkError> {
    let standing = side.standing().await.map_err(lost)?;
    let epoch = standing.epoch;
    let current = lock(contact).clone();
    let hello = hello(secret, standing);
    let (mut channel, answer, address) = introduce(&current, &hello, executor).await?;
    let welcome = match answer {
        Message::Welcome(welcome) => welcome,
        // Only whoever holds the pinned key gets this far.
        Message::Moved(moved) if moved.epoch > epoch && moved.owner.is_usable() => {
            side.moved(moved.clone()).await.map_err(lost)?;
            *lock(contact) = moved.owner;
            // Until it hears this, the former owner says it again.
            channel.send(&Message::Kept).await.map_err(lost)?;
            channel.finish().await.map_err(lost)?;
            return Ok(Duration::ZERO);
        }
        _ => return Err(LinkError::Lost("an unexpected answer".to_string())),
    };
    let changed = {
        let mut contact = lock(contact);
        contact.update(&welcome, &address);
        (*contact != current).then(|| contact.clone())
    };
    if let Some(changed) = changed {
        side.contact_changed(changed);
    }
    let started = executor.now();
    let (link, ending) = Link::new(store.clone(), executor.clone());
    let handler = side.connected(welcome, link.clone());
    run_link(channel, link, handler, ending).await;
    Ok(executor.now().saturating_duration_since(started))
}

/// Whether a computer that listens on `bind` answers a call from `address`.
/// Unless the person chose an address to listen on, only what comes from a home
/// or private network, or from this computer, is answered.
pub(crate) fn may_call(bind: &str, address: IpAddr) -> bool {
    bind != DEFAULT_BIND
        || match address.to_canonical() {
            IpAddr::V4(address) => {
                // Carrier networks use 100.64.0.0/10, and so do private ones
                // over the internet.
                let is_shared = matches!(address.octets(), [100, 64..=127, _, _]);
                address.is_loopback()
                    || address.is_private()
                    || address.is_link_local()
                    || is_shared
            }
            IpAddr::V6(address) => {
                address.is_loopback()
                    || address.is_unique_local()
                    || address.is_unicast_link_local()
            }
        }
}

/// [`may_call`] for a caller, with a line in the log for one that is dropped.
pub(crate) fn is_caller_near(bind: &str, address: IpAddr) -> bool {
    let is_near = may_call(bind, address);
    if !is_near {
        log::info!(
            "Thock: dropped a call from {address}, which is not on a private network. If it is \
             yours, set `bind` in computers.toml to this computer's own address on its network"
        );
    }
    is_near
}

/// The calls that are answered at the same time.
const CALLERS: usize = 8;
/// How long a caller has to say who it is.
const CALL_DEADLINE: Duration = Duration::from_secs(5);

/// Keeps this computer connected to an owner that calls it (§11.1), for as long
/// as the result exists. Only a caller with `secret` is answered.
pub(crate) fn wait_for_owner(
    contact: OwnerContact,
    secret: Secret,
    listener: Async<TcpListener>,
    bind: String,
    identity: &Identity,
    store: PartialStore,
    side: Arc<dyn EditorSide>,
    executor: BackgroundExecutor,
) -> Result<Follow> {
    let contact = Arc::new(Mutex::new(contact));
    let (nudge, _) = mpsc::channel(0);
    let tls = identity.server_config()?;
    let task = executor.spawn({
        let (contact, side, executor) = (contact.clone(), side.clone(), executor.clone());
        async move {
            let open: Mutex<Option<Link>> = Mutex::default();
            let mut calls = futures::stream::FuturesUnordered::new();
            loop {
                let accepted = {
                    let mut accept = std::pin::pin!(listener.accept().fuse());
                    futures::select! {
                        accepted = accept => accepted,
                        ended = calls.select_next_some() => {
                            if let Err(error) = ended {
                                log::debug!("Thock: a call from the vault's owner ended: {error:#}");
                            }
                            continue;
                        }
                    }
                };
                match accepted {
                    Ok((_, caller)) if !is_caller_near(&bind, caller.ip()) => {}
                    Ok((socket, _)) if calls.len() < CALLERS => calls.push(answer_owner(
                        socket, tls.clone(), &contact, &secret, &store, &side, &open, &executor,
                    )),
                    Ok(_) => {}
                    Err(error) => {
                        log::warn!("Thock: couldn't take a call from the vault's owner: {error}");
                        // Out of file handles, most likely.
                        executor.timer(Duration::from_secs(1)).await;
                    }
                }
            }
        }
    });
    Ok(Follow {
        contact,
        side,
        nudge: Mutex::new(nudge),
        _task: task,
    })
}

/// Accepts a call and reads who it is from.
pub(crate) async fn accept_call(
    socket: Async<TcpStream>,
    tls: Arc<ServerConfig>,
    executor: &BackgroundExecutor,
) -> Result<(Channel, FirstFrame)> {
    before(CALL_DEADLINE, executor, async {
        let mut channel = Channel::accept(socket, tls).await?;
        let first = channel.receive_first().await?;
        Ok((channel, first))
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn answer_owner(
    socket: Async<TcpStream>,
    tls: Arc<ServerConfig>,
    contact: &Mutex<OwnerContact>,
    secret: &Secret,
    store: &PartialStore,
    side: &Arc<dyn EditorSide>,
    open: &Mutex<Option<Link>>,
    executor: &BackgroundExecutor,
) -> Result<()> {
    let (mut channel, first) = accept_call(socket, tls, executor).await?;
    let is_owner = first
        .secret
        .as_ref()
        .is_some_and(|given| constant_time_eq(given.as_str(), secret.as_str()));
    if !is_owner {
        return channel
            .refuse(Refusal {
                code: RefusalCode::UnknownComputer,
                sentence: "This computer doesn't wait for a vault from there.".to_string(),
            })
            .await;
    }
    channel.proven();
    let Message::Calling(calling) = first.message()? else {
        bail!("a secret in the wrong message");
    };
    let standing = side.standing().await?;
    ensure!(
        calling.vault_id == standing.vault_id,
        "the owner called about another vault"
    );
    let renamed = {
        let mut contact = lock(contact);
        let is_renamed = is_computer_name(&calling.owner) && contact.name != calling.owner;
        is_renamed.then(|| {
            contact.name = calling.owner;
            contact.clone()
        })
    };
    if let Some(renamed) = renamed {
        side.contact_changed(renamed);
    }
    let welcome = before(ANSWER_DEADLINE, executor, async {
        channel.send(&hello(secret, standing)).await?;
        match channel.receive().await? {
            Message::Welcome(welcome) => Ok(welcome),
            _ => bail!("an unexpected answer"),
        }
    })
    .await?;
    // The owner calls again when it has lost the connection, which this side
    // may not have noticed yet.
    let earlier = lock(open).take();
    if let Some(earlier) = earlier {
        earlier.abort();
        earlier.ended().await;
    }
    let (link, ending) = Link::new(store.clone(), executor.clone());
    *lock(open) = Some(link.clone());
    let handler = side.connected(welcome, link.clone());
    run_link(channel, link, handler, ending).await;
    Ok(())
}

fn hello(secret: &Secret, standing: Standing) -> Message {
    Message::Hello(Hello {
        protocol: PROTOCOL,
        secret: secret.clone(),
        vault_id: standing.vault_id,
        epoch: standing.epoch,
        have_through: standing.position.number,
        check: standing.position.check,
    })
}

/// The owner's end of a connection whose `hello` was accepted. `connected` is
/// given the link after `welcome` is on its way, so that rows follow it.
pub(crate) async fn serve_link(
    channel: Channel,
    welcome: Welcome,
    store: PartialStore,
    executor: BackgroundExecutor,
    connected: impl FnOnce(Link) -> Arc<dyn LinkHandler>,
) {
    let (link, ending) = Link::new(store, executor);
    link.send(Message::Welcome(welcome));
    let handler = connected(link.clone());
    run_link(channel, link, handler, ending).await;
}

#[cfg(test)]
pub(crate) mod tests;
