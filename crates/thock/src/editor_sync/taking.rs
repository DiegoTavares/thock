//! The new owner's side of a handover (spec
//! `thock/specs/v65-vault-owner.md` §11.1 stage 4).
//!
//! Nothing changes until [`TAKING_FILE`] is written, after everything it needs
//! is on disk and in the keychain. From then on [`finish`] can be done again
//! from the start, whenever it was cut short, until `state.json` makes this
//! computer the owner. After that what was offered is only to be tidied away:
//! the owner's record has moved on from it.

use super::*;
use crate::bridge_service;
use crate::computer_link::{OfferedFile, TakerStanding};
use crate::computer_service::{COMPUTERS_FILE, ComputersConfig};
use crate::handover::{self, OFFER_FILE, Point, passes};
use crate::owner_sync::{CHANGES_FILE, INDEX_FILE, OfferedIndex};
use crate::plus::{self, PlusError};
use crate::sync_write::APPLIED_LOG_FILE;
use crate::vault_sync::{self, LocalState};

pub(crate) const TAKING_FILE: &str = ".thock/sync/taking.json";
const TAKING_FOLDER: &str = ".thock/sync/taking";
const KEYCHAIN_PREFIX: &str = "https://thethock.com/handover/";
/// More than an owner has: its own few, and one for each computer it calls.
const MAX_SECRETS: usize = 64;
/// The record of a vault of a million files.
const MAX_OFFERED_FILE: u64 = 512 * 1024 * 1024;
const ANSWER_TIME: Duration = Duration::from_secs(30);
/// A Mac may ask for a password each time.
const ASK_KEYCHAIN_AGAIN: Duration = Duration::from_secs(60);
/// How often both credentials must be refused before that is believed. The
/// first try can still be on its way to the server when the second is made.
const REFUSALS: usize = 3;
/// How often the server is asked about the offered credential before the offer
/// is declined.
const ASK_TRIES: usize = 3;

/// Something of the former owner's keychain.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct OfferedSecret {
    id: String,
    url: String,
    username: String,
    secret: Secret,
}

/// What is kept in the keychain, in one entry, from accepting an offer until
/// this computer is the owner.
#[derive(Serialize, Deserialize)]
struct Pending {
    secrets: Vec<OfferedSecret>,
    /// The Plus credential that takes the place of the offered one.
    next_credential: Option<Secret>,
}

impl Pending {
    fn current_credential(&self) -> Option<&Secret> {
        let plus = plus::kept_secret().url;
        let mut secrets = self.secrets.iter();
        secrets
            .find(|offered| offered.url == plus)
            .map(|offered| &offered.secret)
    }
}

/// [`TAKING_FILE`].
#[derive(Clone, Serialize, Deserialize)]
struct Taking {
    /// The offer's.
    id: String,
    vault_id: String,
    /// This computer's key to the former owner, of no use afterwards.
    secret_entry: String,
    owner: OwnerContact,
}

impl Taking {
    async fn load(fs: &Arc<dyn Fs>, root: &Path) -> Result<Option<Self>> {
        let path = root.join(TAKING_FILE);
        if !fs.is_file(&path).await {
            return Ok(None);
        }
        let taking = serde_json::from_str(&fs.load(&path).await?)
            .with_context(|| format!("reading {TAKING_FILE}"))?;
        Ok(Some(taking))
    }

    async fn keep_pending(&self, pending: &Pending, cx: &AsyncApp) -> Result<()> {
        let pending = serde_json::to_vec(pending)?;
        write_and_check(&pending_url(&self.vault_id), "thock-handover", &pending, cx).await
    }

    async fn pending(&self, cx: &AsyncApp) -> Result<Option<Pending>> {
        read_pending(&self.vault_id, cx).await
    }

    /// Forgets the offer. [`TAKING_FILE`] goes first: without it nothing is
    /// taken up again, and the next offer of this vault finds and replaces what
    /// is left when this is cut short.
    async fn clear(&self, fs: &Arc<dyn Fs>, root: &Path, cx: &AsyncApp) -> Result<()> {
        remove_file(fs, &root.join(TAKING_FILE)).await?;
        delete_pending(&self.vault_id, cx).await.log_err();
        remove_folder(fs, &root.join(TAKING_FOLDER)).await.log_err();
        Ok(())
    }
}

/// Named by the vault, so that a later offer of it finds the credential that an
/// earlier try may have made the account's, even when [`TAKING_FILE`] is lost.
fn pending_url(vault_id: &str) -> String {
    format!(
        "{KEYCHAIN_PREFIX}{}",
        thock_sync_core::content_hash(vault_id.as_bytes())
    )
}

/// Deletes what a taking of the vault left in the keychain.
pub(super) async fn delete_pending(vault_id: &str, cx: &AsyncApp) -> Result<()> {
    vault_secrets::delete(&pending_url(vault_id), cx).await
}

/// Forgets a taking that was finished but not tidied up, before this computer
/// gives the vault away again: a copy with that record would take the vault once
/// more. What it left in the keychain goes with [`finish_stepping_down`].
pub(crate) async fn forget_finished(fs: &Arc<dyn Fs>, root: &Path, cx: &AsyncApp) -> Result<()> {
    let path = root.join(TAKING_FILE);
    if let Some(taking) = Taking::load(fs, root).await.log_err().flatten() {
        delete_secret(&taking.secret_entry, cx).await.log_err();
    }
    if fs.is_file(&path).await {
        remove_file(fs, &path).await?;
        fs.sync_to_disk(&path).await?;
    }
    remove_folder(fs, &root.join(TAKING_FOLDER)).await
}

async fn read_pending(vault_id: &str, cx: &AsyncApp) -> Result<Option<Pending>> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let url = pending_url(vault_id);
    let Some((_, pending)) = provider.read_credentials(&url, cx).await? else {
        return Ok(None);
    };
    // The parser's own error could quote a secret.
    let pending = serde_json::from_slice(&pending)
        .map_err(|_| anyhow::anyhow!("the owner's keys can't be read"))?;
    Ok(Some(pending))
}

/// Writes a secret that may soon exist nowhere else, and makes certain that it
/// can be read again.
async fn write_and_check(url: &str, username: &str, secret: &[u8], cx: &AsyncApp) -> Result<()> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    provider
        .write_credentials(url, username, secret, cx)
        .await
        .context("keeping the owner's keys")?;
    let kept = provider
        .read_credentials(url, cx)
        .await
        .context("reading the owner's keys again")?;
    ensure!(
        kept.is_some_and(|(_, kept)| kept == secret),
        "the keychain didn't keep the owner's keys"
    );
    Ok(())
}

/// The secret in the keychain that belongs to the vault in `root` while it is
/// being taken.
pub(crate) fn kept_secret(taking: &str) -> Result<KeptSecret> {
    let taking: Taking = serde_json::from_str(taking)?;
    Ok(KeptSecret::new(
        "the keys of the vault that is moving here",
        pending_url(&taking.vault_id),
    ))
}

pub(crate) async fn remove_file(fs: &Arc<dyn Fs>, path: &Path) -> Result<()> {
    let options = RemoveOptions {
        recursive: false,
        ignore_if_not_exists: true,
    };
    fs.remove_file(path, options).await
}

pub(crate) async fn remove_folder(fs: &Arc<dyn Fs>, path: &Path) -> Result<()> {
    let options = RemoveOptions {
        recursive: true,
        ignore_if_not_exists: true,
    };
    fs.remove_dir(path, options).await
}

impl EditorSync {
    /// What the owner says about moving the vault here.
    pub(super) fn heard_of_handover(&mut self, message: HandoverMessage, cx: &mut Context<Self>) {
        match message {
            HandoverMessage::Ask => self.tell_standing(cx),
            HandoverMessage::Secret {
                id,
                url,
                username,
                secret,
            } => {
                self.offered_secrets.retain(|offered| offered.id == id);
                if self.offered_secrets.len() < MAX_SECRETS && handover::is_movable(&url) {
                    self.offered_secrets.push(OfferedSecret {
                        id,
                        url,
                        username,
                        secret,
                    });
                }
            }
            HandoverMessage::Offer(offer) => self.offer = Some(offer),
            HandoverMessage::HistoryKept => {
                // Fails only when the vault was closed.
                self.eyes.events.unbounded_send(Event::HistorySent).ok();
            }
            _ => {}
        }
    }

    /// The files of the owner that are not here as the owner has them.
    fn missing(&self) -> usize {
        let computer = &self.state.computer;
        if self.open_link().is_none() || computer.is_reconciling() {
            return computer.paths().len().max(1);
        }
        let mut paths = computer.paths().values();
        let waiting = paths.by_ref().filter(|state| state.aside().is_some());
        waiting.count().max(self.wanted.len() + self.fetching.len())
    }

    fn tell_standing(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.connection.as_ref().map(|open| open.link.clone()) else {
            return;
        };
        let (waiting, missing) = (self.state.waiting.len(), self.missing());
        let not_placed: Vec<&String> = self.not_placed.keys().collect();
        let not_placed = (!not_placed.is_empty()).then(|| {
            format!(
                "It can't keep these files of the vault: {}.",
                list_of(&not_placed)
            )
        });
        let mut projects = self.projects().into_iter();
        let service =
            projects.find_map(|project| computer_service::service_for_project(&project, cx));
        let Some(service) = service else {
            return;
        };
        let contact = service.update(cx, |service, cx| service.own_contact(cx));
        let vault_id = self.state.vault_id.clone();
        cx.spawn(async move |_, cx| {
            let (owner, problem) = match contact.await {
                Ok(owner) => (owner, not_placed),
                Err(error) => {
                    log::warn!("Thock: other computers couldn't call here: {error:#}");
                    let owner = OwnerContact {
                        name: String::new(),
                        fingerprint: String::new(),
                        port: 0,
                        addresses: Vec::new(),
                        added: Vec::new(),
                    };
                    let sentence = format!("Other computers couldn't reach it: {error:#}.");
                    (owner, Some(sentence))
                }
            };
            let has_plus = async {
                let earlier = read_pending(&vault_id, cx).await?;
                has_own_plus(earlier.as_ref(), cx).await
            };
            let (has_plus, problem) = match has_plus.await {
                Ok(has_plus) => (has_plus, problem),
                Err(error) => {
                    log::warn!("Thock: the keychain couldn't be read: {error:#}");
                    let sentence = "Its keychain can't be read now. Unlock it there first.";
                    (false, problem.or_else(|| Some(sentence.to_string())))
                }
            };
            link.send(Message::Handover(HandoverMessage::Standing(
                TakerStanding {
                    owner,
                    waiting,
                    missing,
                    has_plus,
                    problem,
                },
            )));
        })
        .detach();
    }
}

/// Whether this computer is connected to Plus itself. An offer that brings a
/// credential would write over the only copy of its own. The one that an
/// `earlier` try to take this vault put there is not its own.
///
/// A vault key without a credential opens nothing, so it doesn't count.
async fn has_own_plus(earlier: Option<&Pending>, cx: &AsyncApp) -> Result<bool> {
    let Some(stored) = plus::read_credential(cx).await? else {
        return Ok(false);
    };
    let of_earlier = earlier.and_then(|earlier| earlier.next_credential.as_ref());
    Ok(of_earlier.is_none_or(|credential| credential.as_str() != stored))
}

/// Takes the vault that is offered, if this computer has every file as the
/// offer says. Returns whether it did, after which the loop must end: the copy
/// is no more.
///
/// It runs in the loop, so no change of the owner's is taken and nothing is
/// sent in the meantime.
pub(super) async fn take(this: &Loop, offer: Offer, cx: &mut AsyncApp) -> Result<bool> {
    let Some(link) = this
        .this
        .read_with(cx, |this, _| this.open_link().cloned())?
    else {
        return Ok(false);
    };
    let decline = |sentence| {
        link.send(Message::Handover(HandoverMessage::Declined {
            id: offer.id.clone(),
            sentence,
        }))
    };
    let (taking, pending) = match prepare(this, &offer, &link, cx).await {
        Ok(Some(prepared)) => prepared,
        Ok(None) => {
            decline(None);
            return Ok(false);
        }
        Err(error) => {
            log::warn!("Thock: this vault wasn't taken over: {error:#}");
            decline(Some(format!("{error:#}")));
            return Ok(false);
        }
    };
    let (folder, saver) = this.this.update(cx, |this, _| {
        this.is_stopping = true;
        (this.this_folder(), this.saver.clone())
    })?;
    saver.close().await;
    let this = this.this.clone();
    cx.spawn(async move |cx| {
        let (fs, root) = folder;
        let is_taken = finish(&fs, &root, &taking, &pending, cx).await;
        let answer = if is_taken {
            HandoverMessage::Accepted {
                id: taking.id.clone(),
                owner: taking.owner.clone(),
            }
        } else {
            HandoverMessage::Declined {
                id: taking.id.clone(),
                sentence: Some(PLUS_REFUSED.to_string()),
            }
        };
        link.send(Message::Handover(answer));
        link.close();
        // If this doesn't arrive, the former owner finds out when it calls.
        select_biased! {
            _ = link.ended().fuse() => {}
            _ = cx.background_executor().timer(STOP_DEADLINE).fuse() => link.abort(),
        }
        // It may hold the port that the listener needs now.
        this.update(cx, |this, _| this.follow = None).ok();
        if is_taken {
            tidy(&fs, &root, cx).await;
        }
        let folder = real_folder(&fs, &root).await;
        begin_again(&folder, cx).await;
    })
    .detach();
    Ok(true)
}

/// What a person can do about a taking that can't be finished. The credential
/// that it may have made the account's is found by the next offer.
pub(super) const WAY_OUT: &str = "Close Thock on the computer the vault is moving to and delete .thock/sync/taking.json from \
     the vault's folder there. It is a copy again then";
const NOT_FINISHED: &str = "This vault is moving here. That isn't finished yet and is tried again";
const OTHER_PLUS: &str = "This vault is moving here, but this computer is connected to Thock Plus \
                          for another vault. Disconnect it there, and the move goes on";
const PLUS_REFUSED: &str = "Thock Plus didn't accept the connection this vault has. Connect Thock \
                            Plus again first.";

impl EditorSync {
    pub(super) fn this_folder(&self) -> (Arc<dyn Fs>, PathBuf) {
        let folder = &self.eyes.folder;
        (folder.fs.clone(), folder.root.clone())
    }
}

/// Gets and checks everything that is offered and writes it down. `None` when a
/// file here is not what the offer says, which following the owner a little
/// longer mends.
async fn prepare(
    this: &Loop,
    offer: &Offer,
    link: &Link,
    cx: &mut AsyncApp,
) -> Result<Option<(Taking, Pending)>> {
    let (state, secrets, project) = this.this.update(cx, |this, _| {
        (
            this.state.clone(),
            std::mem::take(&mut this.offered_secrets),
            this.projects().into_iter().next(),
        )
    })?;
    ensure!(
        !offer.id.is_empty()
            && offer.id.len() <= 100
            && offer
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "the offer can't be read"
    );
    let secrets: Vec<OfferedSecret> = secrets
        .into_iter()
        .filter(|secret| secret.id == offer.id)
        .collect();
    ensure!(
        secrets.len() == offer.secrets,
        "not everything that was offered arrived"
    );
    let mut pending = Pending {
        secrets,
        next_credential: None,
    };
    let fs = this.eyes.folder.fs.clone();
    let root = this.eyes.folder.root.clone();
    let brings_plus = pending.current_credential().is_some();
    let key = vault_sync::kept_secret().url;
    ensure!(
        brings_plus || !pending.secrets.iter().any(|secret| secret.url == key),
        "The offer has the vault's key without its Thock Plus connection."
    );
    let earlier = read_pending(&state.vault_id, cx).await?;
    // An earlier try may have replaced the credential that is offered. What
    // replaced it must not be written over because it can't be read now.
    ensure!(
        earlier.is_some() || !fs.is_file(&root.join(TAKING_FILE)).await,
        "{}",
        keys_unreadable()
    );
    // The try whose credential goes on. One that is accepted was not replaced:
    // what an earlier try left is then of an account that was given up, because
    // connecting Thock Plus again makes another one.
    let mut replaced = earlier.as_ref();
    if let Some(offered) = pending.current_credential().cloned() {
        if is_accepted(&offered, cx).await? {
            replaced = None;
        } else {
            // Nothing is written: there may be one that can't be read now.
            ensure!(
                replaced.is_some_and(|earlier| earlier.next_credential.is_some()),
                PLUS_REFUSED
            );
        }
    } else if let Some(earlier) = replaced {
        // The former owner may have found out that its own no longer works, and
        // deleted it.
        pending.secrets.extend(plus_of_earlier(earlier, cx).await?);
    }
    let brings_plus = pending.current_credential().is_some();
    ensure!(
        !brings_plus || !has_own_plus(replaced, cx).await?,
        "This computer is connected to Thock Plus for another vault."
    );
    let mut files = HashMap::new();
    for file in &offer.files {
        files.insert(file.name.as_str(), fetch(&fs, link, file).await?);
    }
    let text = |name: &str| -> Result<String> {
        let content = files
            .get(name)
            .with_context(|| format!("the offer has no {name}"))?;
        Ok(String::from_utf8(content.clone())?)
    };
    let index = OfferedIndex::parse(&text(handover::INDEX)?)?;
    ensure!(
        index.vault_id == state.vault_id && index.epoch == offer.epoch && offer.epoch > state.epoch,
        "the offer is about another vault"
    );
    index.check_log(&text(handover::CHANGES)?)?;
    let owner_state = match files.contains_key(handover::PLUS_STATE) {
        true => serde_json::to_string_pretty(&serde_json::from_str::<LocalState>(&text(
            handover::PLUS_STATE,
        )?)?)?,
        false => "{\"schema\":1}\n".to_string(),
    };

    // Where the others find this computer is its own; whom it knows is not.
    let service = project
        .and_then(|project| cx.update(|cx| computer_service::service_for_project(&project, cx)))
        .context("the vault was closed")?;
    let owner = service
        .update(cx, |service, cx| service.own_contact(cx))
        .await?;
    if owner.fingerprint != offer.fingerprint {
        // The former owner would never find this computer again.
        return Ok(None);
    }
    let own = service
        .read_with(cx, |service, _| service.config())
        .context("the vault was closed")?;
    let offered = ComputersConfig::parse(&text(handover::COMPUTERS)?)?;
    let config = ComputersConfig {
        computers: offered.computers,
        ending_agent_credentials: offered.ending_agent_credentials,
        ..own
    };

    if !is_in_step(this, &state, &index, cx).await? {
        return Ok(None);
    }

    let taking = Taking {
        id: offer.id.clone(),
        vault_id: state.vault_id,
        secret_entry: state.secret_entry,
        owner,
    };
    let next_credential = brings_plus.then(|| {
        replaced
            .and_then(|earlier| earlier.next_credential.clone())
            .unwrap_or_else(|| Secret::from_text(plus::new_credential()))
    });
    let pending = Pending {
        next_credential,
        ..pending
    };
    let kept = async {
        let folder = root.join(TAKING_FOLDER);
        remove_folder(&fs, &folder).await?;
        fs.create_dir(&folder).await?;
        let mut contents = vec![
            (
                handover::COMPUTERS,
                toml::to_string_pretty(&config)?.into_bytes(),
            ),
            (handover::OWNER_STATE, owner_state.into_bytes()),
        ];
        for name in [handover::INDEX, handover::CHANGES, handover::APPLIED] {
            let content = files.remove(name);
            contents.push((
                name,
                content.with_context(|| format!("the offer has no {name}"))?,
            ));
        }
        for (name, content) in contents {
            write_durably(&fs, &folder.join(name), &content).await?;
        }
        taking.keep_pending(&pending, cx).await?;
        passes(Point::PendingKept, cx).await;
        fs.atomic_write_durably(root.join(TAKING_FILE), serde_json::to_string(&taking)?)
            .await
    };
    if let Err(error) = kept.await {
        // Nothing of this may be taken up later: the former owner goes on.
        while let Err(error) = forget_try(&taking, earlier.is_some(), &fs, &root, cx).await {
            log::error!("Thock: {error:#}");
            cx.background_executor().timer(TRY_AGAIN).await;
        }
        return Err(error.context("The vault couldn't be written down here"));
    }
    Ok(Some((taking, pending)))
}

/// Whether the account still has the credential that is `offered`. An answer
/// that got lost is no reason to end the move.
async fn is_accepted(offered: &Secret, cx: &mut AsyncApp) -> Result<bool> {
    for _ in 1..ASK_TRIES {
        match handover::is_accepted(offered.as_str(), cx).await {
            Ok(is_accepted) => return Ok(is_accepted),
            Err(error) => log::warn!("Thock: {error:#}"),
        }
        cx.background_executor().timer(TRY_AGAIN).await;
    }
    handover::is_accepted(offered.as_str(), cx).await
}

/// The credential that an `earlier` try put in the place of the owner's, with the
/// vault key, if it is the account's now.
async fn plus_of_earlier(earlier: &Pending, cx: &mut AsyncApp) -> Result<Vec<OfferedSecret>> {
    let Some(credential) = &earlier.next_credential else {
        return Ok(Vec::new());
    };
    // Replacing it with itself changes nothing.
    let is_taken = rotate(credential, credential, cx)
        .await
        .context("Thock Plus can't be asked now")?;
    if !is_taken {
        return Ok(Vec::new());
    }
    let (plus, key) = (plus::kept_secret().url, vault_sync::kept_secret().url);
    let secrets = earlier.secrets.iter().cloned();
    let secrets = secrets.filter_map(|mut offered| {
        if offered.url == plus {
            offered.secret = credential.clone();
        }
        (offered.url == plus || offered.url == key).then_some(offered)
    });
    Ok(secrets.collect())
}

/// Forgets a try before anything came of it, but for the credential that an
/// earlier one left.
async fn forget_try(
    taking: &Taking,
    keeps_credential: bool,
    fs: &Arc<dyn Fs>,
    root: &Path,
    cx: &AsyncApp,
) -> Result<()> {
    if keeps_credential {
        return remove_file(fs, &root.join(TAKING_FILE)).await;
    }
    taking.clear(fs, root, cx).await
}

/// Replaces the file at `path` in one step, and returns once a power cut can't
/// undo it.
async fn write_durably(fs: &Arc<dyn Fs>, path: &Path, content: &[u8]) -> Result<()> {
    match std::str::from_utf8(content) {
        Ok(text) => {
            fs.atomic_write_durably(path.to_path_buf(), text.to_string())
                .await
        }
        Err(_) => bail!("{} isn't text", path.display()),
    }
}

async fn fetch(fs: &Arc<dyn Fs>, link: &Link, file: &OfferedFile) -> Result<Vec<u8>> {
    ensure!(
        handover::OFFERED.contains(&file.name.as_str()) && file.size <= MAX_OFFERED_FILE,
        "the offer has a file this Thock doesn't know"
    );
    let received = link
        .fetch(file.name.clone(), file.hash.clone(), Some(file.size))
        .await?;
    let content = fs.load_bytes(received.path()).await;
    received.discard(fs).await;
    content
}

/// Whether this computer holds what `index` says. A file that was changed here
/// on top of that counts: it is a change of the new owner's then.
async fn is_in_step(
    this: &Loop,
    state: &CopyState,
    index: &OfferedIndex,
    cx: &mut AsyncApp,
) -> Result<bool> {
    // Every file is read again.
    lock(&this.eyes.seen).clear();
    let known = index
        .files
        .iter()
        .filter(|(_, hash)| hash.is_some())
        .map(|(path, _)| path.clone())
        .collect();
    let eyes = this.eyes.clone();
    let whole = cx
        .background_spawn(async move { eyes.look_at_all(known, true).await })
        .await?;
    let paths = state.computer.paths();
    let missing = LocalFile::default();
    let all: BTreeSet<&String> = index.files.keys().chain(whole.files.keys()).collect();
    let different = all.into_iter().find(|path| {
        let local = whole.files.get(*path).unwrap_or(&missing);
        let offered = index.files.get(*path).cloned().flatten();
        let base = paths.get(*path).and_then(|state| state.base());
        local.unreadable || (local.hash != offered && base != offered.as_deref())
    });
    if let Some(path) = different {
        // Following the owner any longer doesn't mend this one.
        ensure!(
            !whole.files.get(path).is_some_and(|local| local.unreadable),
            "{path} can't be read there."
        );
        log::info!("Thock: {path} isn't here yet as the owner has it");
    }
    Ok(different.is_none())
}

/// Whether `state.json` already says that this computer is the owner. One that
/// isn't there says nothing.
async fn has_the_role(fs: &Arc<dyn Fs>, root: &Path) -> Result<bool> {
    Ok(fs.is_file(&root.join(STATE_FILE)).await && !vault_role::is_copy_on_disk(fs, root).await?)
}

/// What keeps this computer from being the owner until the person does
/// something.
#[derive(Debug)]
struct Blocked(String);

impl std::fmt::Display for Blocked {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Blocked {}

fn keys_unreadable() -> String {
    format!(
        "The keys of the vault that is moving can't be read. Open it the way it was opened \
         before, or allow Thock to use the keychain. If they are lost for good: {WAY_OUT}"
    )
}

/// Makes this computer the owner from what was written down. It can be done
/// again from the start at any moment, and does nothing once it is. Returns
/// `false`, with everything of the offer forgotten, when the Plus server takes
/// neither credential.
async fn finish(
    fs: &Arc<dyn Fs>,
    root: &Path,
    taking: &Taking,
    pending: &Pending,
    cx: &mut AsyncApp,
) -> bool {
    let mut pause = TRY_AGAIN;
    loop {
        match try_finish(fs, root, pending, cx).await {
            Ok(true) => return true,
            Ok(false) => match taking.clear(fs, root, cx).await {
                Ok(()) => return false,
                // The offer stands for as long as it could still be taken up
                // at the next start.
                Err(error) => log::error!("Thock: {error:#}"),
            },
            Err(error) => {
                log::warn!("Thock: this computer can't own the vault yet: {error:#}");
                let problem = match error.downcast_ref::<Blocked>() {
                    Some(blocked) => blocked.0.clone(),
                    None => NOT_FINISHED.to_string(),
                };
                show_problem(fs, root, problem, cx).await;
            }
        }
        cx.background_executor().timer(pause).await;
        pause = (pause * 2).min(ASK_KEYCHAIN_AGAIN);
    }
}

/// Says why this computer is neither a copy nor the owner yet.
async fn show_problem(fs: &Arc<dyn Fs>, root: &Path, problem: String, cx: &mut AsyncApp) {
    let folder = real_folder(fs, root).await;
    let editor = cx.update(|cx| open_copy(&folder, cx));
    if let Some(editor) = editor {
        editor.update(cx, |editor, cx| {
            editor.problem = Some(problem.into());
            editor.is_moving_here = true;
            cx.notify();
        });
        return;
    }
    // The copy is not open yet at the start.
    let projects = projects_in(&folder, cx).await;
    cx.update(|cx| {
        cx.default_global::<GlobalCopies>()
            .by_vault
            .insert(folder, Open::Moving(problem.into()));
        for project in projects {
            if let Some(service) = computer_service::service_for_project(&project, cx) {
                service.update(cx, |_, cx| cx.notify());
            }
        }
    });
}

async fn try_finish(
    fs: &Arc<dyn Fs>,
    root: &Path,
    pending: &Pending,
    cx: &mut AsyncApp,
) -> Result<bool> {
    if has_the_role(fs, root).await? {
        return Ok(true);
    }
    passes(Point::TakingWritten, cx).await;
    let folder = root.join(TAKING_FOLDER);
    // `state.json` comes last: it says who the owner is.
    let files = [
        (handover::INDEX, INDEX_FILE),
        (handover::CHANGES, CHANGES_FILE),
        (handover::APPLIED, APPLIED_LOG_FILE),
        (handover::COMPUTERS, COMPUTERS_FILE),
        (handover::OWNER_STATE, STATE_FILE),
    ];
    // The former owner's credential must not be replaced by a computer that
    // can't become the owner.
    for (name, _) in files {
        if !fs.is_file(&folder.join(name)).await {
            log::error!("Thock: {TAKING_FOLDER}/{name} is missing");
            bail!(Blocked(format!(
                "Something of the vault that is moving is missing on this computer. {WAY_OUT}, \
                 and the vault can be moved again"
            )));
        }
    }
    ensure_no_other_plus(pending, cx).await?;
    if let (Some(current), Some(next)) = (pending.current_credential(), &pending.next_credential)
        && !rotate(current, next, cx).await?
    {
        return Ok(false);
    }
    passes(Point::Rotated, cx).await;
    // Asking the server took a while.
    ensure_no_other_plus(pending, cx).await?;
    let plus = plus::kept_secret().url;
    for offered in &pending.secrets {
        let secret = match &pending.next_credential {
            Some(next) if offered.url == plus => next,
            _ => &offered.secret,
        };
        write_and_check(
            &offered.url,
            &offered.username,
            secret.as_str().as_bytes(),
            cx,
        )
        .await?;
    }
    passes(Point::KeysKept, cx).await;
    // An offer from when this computer was the owner before would be taken up
    // again.
    remove_file(fs, &root.join(OFFER_FILE)).await?;
    remove_folder(fs, &root.join(handover::OFFER_FOLDER)).await?;
    bridge_service::forget_local_agents(fs, root).await?;
    for (name, file) in files {
        let content = fs.load_bytes(&folder.join(name)).await?;
        write_durably(fs, &root.join(file), &content).await?;
    }
    vault_role::unmark_as_copy(fs, root).await.log_err();
    passes(Point::RoleTaken, cx).await;
    Ok(true)
}

/// Fails when this computer was connected to Plus for another vault since the
/// offer was accepted: that connection would be written over.
async fn ensure_no_other_plus(pending: &Pending, cx: &AsyncApp) -> Result<()> {
    if pending.next_credential.is_some() && has_own_plus(Some(pending), cx).await? {
        bail!(Blocked(OTHER_PLUS.to_string()));
    }
    Ok(())
}

/// Whether `next` is now the account's credential in place of `current`.
async fn rotate(current: &Secret, next: &Secret, cx: &mut AsyncApp) -> Result<bool> {
    let http = cx.update(|cx| cx.http_client());
    let base_url = cx.background_spawn(async { plus::backend_url() }).await;
    for _ in 0..REFUSALS {
        // The new one first: after a lost answer it is the one that works.
        for credential in [next, current] {
            let rotated =
                plus::rotate_credential(&http, &base_url, credential.as_str(), next.as_str());
            let rotated = select_biased! {
                rotated = rotated.fuse() => rotated,
                _ = cx.background_executor().timer(ANSWER_TIME).fuse() => {
                    bail!("Thock Plus took too long")
                }
            };
            match rotated {
                Ok(()) => return Ok(true),
                Err(error) => match error.downcast_ref::<PlusError>() {
                    Some(PlusError::Unauthorized(_)) => {}
                    Some(PlusError::Revoked(_)) => return Ok(false),
                    Some(PlusError::Rejected {
                        status: 404 | 409, ..
                    }) => return Ok(false),
                    _ => return Err(error),
                },
            }
        }
    }
    Ok(false)
}

/// Goes on with what was cut short, before anything is done with the copy.
/// Returns whether this computer owns the vault now.
pub(crate) async fn resume(fs: &Arc<dyn Fs>, root: &Path, cx: &mut AsyncApp) -> bool {
    let taking = match Taking::load(fs, root).await {
        Ok(Some(taking)) => taking,
        Ok(None) => {
            let state = vault_role::state_text(fs, root).await.log_err().flatten();
            let state = state.unwrap_or_default();
            if vault_role::is_a_copy(&state) {
                finish_stepping_down(fs, root, cx).await.log_err();
            } else {
                tidy_mark(fs, root).await.log_err();
            }
            return false;
        }
        Err(error) => {
            // Written in one step, so somebody else has changed it. Without it
            // nothing here says that this computer may be the owner.
            log::error!("Thock: {error:#}");
            return false;
        }
    };
    loop {
        match has_the_role(fs, root).await {
            Ok(false) => break,
            Ok(true) => {
                tidy(fs, root, cx).await;
                return true;
            }
            Err(error) => {
                log::warn!("Thock: {STATE_FILE} couldn't be read: {error:#}");
                cx.background_executor().timer(TRY_AGAIN).await;
            }
        }
    }
    let pending = loop {
        passes(Point::KeysAsked, cx).await;
        match taking.pending(cx).await {
            Ok(Some(pending)) => break pending,
            // A refused prompt looks the same, and the account's credential may
            // be nowhere else.
            Ok(None) => {
                log::error!("Thock: the keychain has no keys of the vault that is moving here");
            }
            Err(error) => log::warn!("Thock: the keychain couldn't be read: {error:#}"),
        }
        show_problem(fs, root, keys_unreadable(), cx).await;
        cx.background_executor().timer(ASK_KEYCHAIN_AGAIN).await;
    };
    let is_taken = finish(fs, root, &taking, &pending, cx).await;
    if is_taken {
        tidy(fs, root, cx).await;
    }
    is_taken
}

/// Deletes the owner's part of the keychain from a former owner (§11.1 stage 5),
/// if that is still to be done. What can't be deleted now is tried at the next
/// start.
pub(crate) async fn finish_stepping_down(
    fs: &Arc<dyn Fs>,
    root: &Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    let mut state = CopyState::load(fs, root).await?;
    let Some(former) = state.former.as_mut().filter(|former| former.has_secrets) else {
        return Ok(());
    };
    // What the new owner didn't get is nowhere else.
    for url in &former.secrets {
        vault_secrets::delete(url, cx).await?;
    }
    // Left when this computer took the vault itself.
    delete_pending(&state.vault_id, cx).await?;
    let list = root.join(COMPUTERS_FILE);
    if fs.is_file(&list).await {
        let mut config = ComputersConfig::parse(&fs.load(&list).await?)?;
        let new_owner = handover::offered_to(fs, root).await.log_err().flatten();
        for computer in &mut config.computers {
            // The new owner makes another one for a computer that has none yet.
            if let Some(id) = &computer.agent_credential_id {
                agent_credential::delete_waiting(id, cx).await?;
            }
            if let Some(called) = &computer.call {
                called.delete_secret(cx).await?;
            }
        }
        let forget = move |config: &mut ComputersConfig| {
            // The new owner calls those that wait to be called, and is not one
            // to be told where the vault is.
            config.computers.retain(|computer| {
                computer.call.is_none() && new_owner.as_ref() != Some(&computer.name)
            });
            config.ending_agent_credentials.clear();
            // Nobody calls here any more.
            if config.computers.is_empty() {
                config.identity = None;
            }
        };
        let identity = config.identity.clone();
        forget(&mut config);
        // The windows with the vault have the list too, and one that writes
        // down when a computer last called would bring the old one back.
        for project in projects_in(&real_folder(fs, root).await, cx).await {
            let service = cx.update(|cx| computer_service::service_for_project(&project, cx));
            if let Some(service) = service {
                let forgotten =
                    service.update(cx, |service, cx| service.change_config(forget.clone(), cx));
                forgotten.await.log_err();
            }
        }
        if config.identity.is_none()
            && let Some(entry) = identity
        {
            computer_service::delete_identity(&entry, cx).await?;
        }
        fs.atomic_write_durably(list, toml::to_string_pretty(&config)?)
            .await?;
    }
    remove_file(fs, &root.join(OFFER_FILE)).await?;
    former.has_secrets = false;
    fs.atomic_write_durably(root.join(STATE_FILE), serde_json::to_string(&state)?)
        .await?;
    // Whoever reads the entitlement looks for the agent credential now.
    cx.update(agent_credential::changed);
    Ok(())
}

/// Removes the mark of a copy from a vault of this computer's own, if that was
/// cut short. One that is on offer may be stepping down just now.
async fn tidy_mark(fs: &Arc<dyn Fs>, root: &Path) -> Result<()> {
    if has_the_role(fs, root).await? && !fs.is_file(&root.join(OFFER_FILE)).await {
        vault_role::unmark_as_copy(fs, root).await?;
    }
    Ok(())
}

/// Removes what is left of a taking once this computer is the owner.
pub(crate) async fn tidy(fs: &Arc<dyn Fs>, root: &Path, cx: &AsyncApp) {
    passes(Point::Untidied, cx).await;
    let tidied = async {
        if !has_the_role(fs, root).await? {
            return Ok(());
        }
        tidy_mark(fs, root).await?;
        // Moving away again: what follows would end the agent credential that
        // was made for that. The record goes when this computer steps down.
        if fs.is_file(&root.join(OFFER_FILE)).await {
            return Ok(());
        }
        let Some(taking) = Taking::load(fs, root).await? else {
            return Ok(());
        };
        delete_secret(&taking.secret_entry, cx).await?;
        if plus::read_credential(cx).await?.is_some() {
            // The owner's Thock Agent uses the Plus credential.
            agent_credential::delete_own(&taking.vault_id, cx).await?;
            cx.update(agent_credential::changed);
        }
        taking.clear(fs, root, cx).await
    };
    tidied
        .await
        .context("tidying up after the vault moved here")
        .log_err();
}
