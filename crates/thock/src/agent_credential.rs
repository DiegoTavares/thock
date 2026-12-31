//! Agent credentials (spec `thock/specs/v65-vault-owner.md` §7.8): what lets
//! one more computer of the person's use the Thock Agent on their Thock Plus
//! allowance, and nothing else. Here is how they are made and ended on the
//! server and where they are kept. Who gets one is the owner's business, in
//! `computer_service/agent_access.rs`.
//!
//! None of them may reach a log, an error or a file in the vault.

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use fs::Fs;
use futures::FutureExt as _;
use gpui::{App, AsyncApp, BackgroundExecutor, BorrowAppContext as _, Global};
use http_client::{HttpClient, http};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use util::ResultExt as _;

use crate::computer_link::{Secret, is_lower_hex};
use crate::owner_sync::recorded_vault_id;
use crate::plus::{self, PlusError};
use crate::vault_role;
use crate::vault_secrets::{self, KeptSecret};
use crate::vault_sync::STATE_FILE;

const PREFIX: &str = "tpa_";
/// Not the name the Thock Plus credential is kept under: on an editing
/// computer that one stays empty, so that an older Thock there finds no Thock
/// Plus connection to publish with.
const KEYCHAIN_PREFIX: &str = "https://plus.thethock.com/agent-credential/";
const KEYCHAIN_USERNAME: &str = "thock-agent";
/// How long the server has for one answer.
const ANSWER_TIME: Duration = Duration::from_secs(30);

/// Whether `text` has the shape of an agent credential. Anything else, a Thock
/// Plus credential above all, is neither kept nor sent as one.
pub(crate) fn is_agent_credential(text: &str) -> bool {
    text.strip_prefix(PREFIX)
        .is_some_and(|random| is_lower_hex(random, 64))
}

/// Whether `text` has the shape of an agent credential's id. Nothing else may
/// become part of an address.
pub(crate) fn is_id(text: &str) -> bool {
    is_lower_hex(text, 16)
}

// --- the server ---

/// One that was just made. The server says the credential this once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Made {
    pub id: String,
    pub credential: Secret,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Listed {
    pub id: String,
    pub name: String,
}

pub(crate) struct PlusServer {
    http: Arc<dyn HttpClient>,
    base_url: String,
    executor: BackgroundExecutor,
}

impl PlusServer {
    pub async fn new(cx: &AsyncApp) -> Self {
        let http = cx.update(|cx| cx.http_client());
        let executor = cx.background_executor().clone();
        // It reads the settings file.
        let base_url = executor.spawn(async { plus::backend_url() }).await;
        Self {
            http,
            base_url,
            executor,
        }
    }

    async fn ask(
        &self,
        method: http::Method,
        path: &str,
        credential: &str,
        body: Option<String>,
    ) -> Result<String> {
        let url = format!("{}/v1/agent-credentials{path}", self.base_url);
        let answer = plus::send_json(&self.http, method, &url, Some(credential), body);
        let (status, text) = futures::select_biased! {
            answer = answer.fuse() => answer.context("Thock Plus can't be reached")?,
            _ = self.executor.timer(ANSWER_TIME).fuse() => bail!("Thock Plus took too long"),
        };
        if !status.is_success() {
            return Err(plus::classify_failure(status, &text));
        }
        Ok(text)
    }

    /// Makes one for the computer `name`, with the Thock Plus credential.
    pub async fn create(&self, plus_credential: &str, name: &str) -> Result<Made> {
        #[derive(Deserialize)]
        struct Answer {
            id: String,
            credential: Secret,
        }
        let body = serde_json::json!({ "name": name }).to_string();
        let text = self
            .ask(http::Method::POST, "", plus_credential, Some(body))
            .await?;
        // The parser's own error could quote the answer, which has the
        // credential in it.
        let answer: Answer = serde_json::from_str(&text)
            .map_err(|_| anyhow!("Thock Plus gave an answer that can't be read"))?;
        ensure!(
            is_id(&answer.id) && is_agent_credential(answer.credential.as_str()),
            "Thock Plus gave something that isn't an agent credential"
        );
        Ok(Made {
            id: answer.id,
            credential: answer.credential,
        })
    }

    pub async fn list(&self, plus_credential: &str) -> Result<Vec<Listed>> {
        #[derive(Deserialize)]
        struct Answer {
            agent_credentials: Vec<Listed>,
        }
        let text = self
            .ask(http::Method::GET, "", plus_credential, None)
            .await?;
        let answer: Answer =
            serde_json::from_str(&text).context("reading the list of agent credentials")?;
        Ok(answer.agent_credentials)
    }

    /// Ends the one with this id. It is also ended when the server doesn't know
    /// it, or has turned the whole account off.
    pub async fn end(&self, plus_credential: &str, id: &str) -> Result<()> {
        if !is_id(id) {
            // Someone typed it into the file. The server never gave it.
            return Ok(());
        }
        let ended = self
            .ask(
                http::Method::DELETE,
                &format!("/{id}"),
                plus_credential,
                None,
            )
            .await;
        match ended {
            Ok(_) => Ok(()),
            Err(error) => match error.downcast_ref::<PlusError>() {
                Some(PlusError::Revoked(_) | PlusError::Rejected { status: 404, .. }) => Ok(()),
                _ => Err(error),
            },
        }
    }

    /// Ends a credential with itself, which needs neither the owner nor Thock
    /// Plus. One the server refuses was already ended.
    pub async fn end_itself(&self, credential: &Secret) -> Result<()> {
        let ended = self
            .ask(http::Method::DELETE, "/me", credential.as_str(), None)
            .await;
        match ended {
            Ok(_) => Ok(()),
            Err(error) => match error.downcast_ref::<PlusError>() {
                Some(error) if error.invalidates_credential() => Ok(()),
                _ => Err(error),
            },
        }
    }

    /// Ends every credential of `name` whose id is not in `known`: one that was
    /// made and whose answer never arrived. Returns the ids of those left.
    pub async fn end_unknown(
        &self,
        plus_credential: &str,
        name: &str,
        is_known: impl Fn(&str) -> bool,
    ) -> Result<Vec<String>> {
        let mut left = Vec::new();
        for listed in self.list(plus_credential).await? {
            if listed.name != name.trim() {
                continue;
            }
            if is_known(&listed.id) {
                left.push(listed.id);
            } else {
                self.end(plus_credential, &listed.id).await?;
            }
        }
        Ok(left)
    }
}

// --- where they are kept ---

/// This computer's own, for one vault. Copies of different vaults can follow
/// different owners, and one of them being given up must leave the others'.
fn own_url(vault_id: &str) -> String {
    let hash = hex::encode(Sha256::digest(vault_id));
    format!("{KEYCHAIN_PREFIX}{hash}")
}

/// One the owner made for another computer and has not handed over yet.
fn waiting_url(id: &str) -> String {
    format!("{KEYCHAIN_PREFIX}waiting/{id}")
}

async fn read(url: &str, cx: &AsyncApp) -> Result<Option<Secret>> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let Some((_, credential)) = provider.read_credentials(url, cx).await? else {
        return Ok(None);
    };
    let credential = String::from_utf8(credential).ok();
    Ok(credential
        .filter(|credential| is_agent_credential(credential))
        .map(Secret::from_text))
}

async fn write(url: &str, credential: &Secret, cx: &AsyncApp) -> Result<()> {
    ensure!(
        is_agent_credential(credential.as_str()),
        "what arrived isn't an agent credential"
    );
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    provider
        .write_credentials(url, KEYCHAIN_USERNAME, credential.as_str().as_bytes(), cx)
        .await
}

async fn delete(url: &str, cx: &AsyncApp) -> Result<()> {
    vault_secrets::delete(url, cx).await
}

/// The credential this computer uses for the vault, if it was given one.
pub(crate) async fn read_own(vault_id: &str, cx: &AsyncApp) -> Result<Option<Secret>> {
    read(&own_url(vault_id), cx).await
}

/// Refuses what doesn't have the shape of an agent credential.
pub(crate) async fn write_own(vault_id: &str, credential: &Secret, cx: &AsyncApp) -> Result<()> {
    write(&own_url(vault_id), credential, cx).await
}

pub(crate) async fn delete_own(vault_id: &str, cx: &AsyncApp) -> Result<()> {
    delete(&own_url(vault_id), cx).await
}

/// Deletes this computer's credential if it still is `dead`, which the server
/// no longer takes. Another may have arrived since.
pub(crate) async fn delete_own_if(vault_id: &str, dead: &Secret, cx: &AsyncApp) -> Result<()> {
    if read_own(vault_id, cx).await?.as_ref() == Some(dead) {
        delete_own(vault_id, cx).await?;
    }
    Ok(())
}

pub(crate) async fn read_waiting(id: &str, cx: &AsyncApp) -> Result<Option<Secret>> {
    read(&waiting_url(id), cx).await
}

pub(crate) async fn write_waiting(made: &Made, cx: &AsyncApp) -> Result<()> {
    write(&waiting_url(&made.id), &made.credential, cx).await
}

pub(crate) async fn delete_waiting(id: &str, cx: &AsyncApp) -> Result<()> {
    delete(&waiting_url(id), cx).await
}

pub(crate) fn kept_own(vault_id: &str) -> KeptSecret {
    KeptSecret::new(
        "this computer's credential for the Thock Agent",
        own_url(vault_id),
    )
}

pub(crate) fn kept_waiting(id: &str) -> KeptSecret {
    KeptSecret::new(
        "a Thock Agent credential for another computer",
        waiting_url(id),
    )
}

// --- this computer's own ---

/// The vault that `state.json`, with the text `state`, is a copy of.
pub(crate) fn copied_vault_id(state: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Id {
        vault_id: String,
    }
    if !vault_role::is_a_copy(state) {
        return None;
    }
    serde_json::from_str::<Id>(state).ok().map(|id| id.vault_id)
}

/// The id of the vault in `root`, whether it is a copy or this computer's own.
pub(crate) async fn vault_id(fs: &Arc<dyn Fs>, root: &Path) -> Result<Option<String>> {
    let state = root.join(STATE_FILE);
    if fs.is_file(&state).await {
        let state = fs.load(&state).await?;
        if vault_role::is_a_copy(&state) {
            return Ok(copied_vault_id(&state));
        }
    }
    recorded_vault_id(fs, root).await
}

/// Gives up this computer's credential: ends it on the server and deletes it.
/// Returns whether it is ended, which it is when there was none. Deleting it
/// doesn't wait for the server.
pub(crate) async fn give_up(vault_id: &str, cx: &mut AsyncApp) -> bool {
    let is_ended = match read_own(vault_id, cx).await {
        Ok(None) => return true,
        Ok(Some(credential)) => {
            let server = PlusServer::new(cx).await;
            server.end_itself(&credential).await.log_err().is_some()
        }
        Err(error) => {
            log::error!("Thock: couldn't read this computer's agent credential: {error:#}");
            false
        }
    };
    delete_own(vault_id, cx).await.log_err();
    cx.update(changed);
    is_ended
}

/// Makes an agent credential for this computer, which still has the Thock Plus
/// one, and keeps it where an editing computer keeps its own. For the owner
/// that hands its vault over and keeps using the Thock Agent (§11.1). Returns
/// the id, which the new owner needs to end it.
pub async fn make_for_this_computer(
    vault_id: &str,
    name: &str,
    cx: &mut AsyncApp,
) -> Result<String> {
    let plus_credential = plus::read_credential(cx)
        .await?
        .context("Thock Plus isn't connected")?;
    let server = PlusServer::new(cx).await;
    let before = server.end_unknown(&plus_credential, name, |_| true).await?;
    let made = match server.create(&plus_credential, name).await {
        Ok(made) => made,
        Err(error) => {
            // It may have been made all the same.
            server
                .end_unknown(&plus_credential, name, |id| {
                    before.iter().any(|known| known == id)
                })
                .await
                .log_err();
            return Err(error);
        }
    };
    if let Err(error) = write_own(vault_id, &made.credential, cx).await {
        server.end(&plus_credential, &made.id).await.log_err();
        return Err(error.context("keeping this computer's agent credential"));
    }
    cx.update(changed);
    Ok(made.id)
}

/// Counts the changes of this computer's own credentials, for whoever shows
/// what they are good for.
#[derive(Default)]
pub struct AgentCredentialEpoch(u64);

impl Global for AgentCredentialEpoch {}

pub(crate) fn changed(cx: &mut App) {
    cx.update_default_global::<AgentCredentialEpoch, _>(|epoch, _| epoch.0 += 1);
}

#[cfg(test)]
pub(crate) mod tests;
