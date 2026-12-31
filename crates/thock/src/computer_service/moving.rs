//! What moving a vault to another computer (spec
//! `thock/specs/v65-vault-owner.md` §11.1) needs of the list of computers and
//! the listener: calling a computer that waits to be handed the vault, and
//! telling the others where the vault went.

use super::*;

const KEYCHAIN_PREFIX: &str = "https://thethock.com/computer-called/";
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(10);
/// How often the first call is made again when its answer got lost.
const FIRST_CALLS: usize = 10;
/// How long a former owner waits to hear that a computer wrote down where the
/// vault is.
const KEPT_DEADLINE: Duration = Duration::from_secs(30);

/// Whether an entry of the keychain is the key to a computer that is called.
pub(crate) fn is_called_url(url: &str) -> bool {
    url.strip_prefix(KEYCHAIN_PREFIX)
        .is_some_and(|entry| !entry.is_empty() && entry.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A computer that this one calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Called {
    pub contact: OwnerContact,
    /// Which keychain entry holds what the two know each other by.
    pub secret_entry: String,
}

impl Called {
    fn url(&self) -> String {
        format!("{KEYCHAIN_PREFIX}{}", self.secret_entry)
    }

    pub(crate) fn kept_secret(&self) -> KeptSecret {
        KeptSecret::new("the key to a computer this vault moves to", self.url())
    }

    async fn read_secret(&self, cx: &AsyncApp) -> Result<Option<Secret>> {
        let provider = cx.update(|cx| zed_credentials_provider::global(cx));
        let stored = provider.read_credentials(&self.url(), cx).await?;
        stored
            .map(|(_, secret)| Ok(Secret::from_text(String::from_utf8(secret)?)))
            .transpose()
    }

    pub(crate) async fn delete_secret(&self, cx: &AsyncApp) -> Result<()> {
        vault_secrets::delete(&self.url(), cx).await
    }
}

impl Computers {
    pub(super) fn moved(&self) -> Option<Moved> {
        self.moved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn heard_of_moving(&self, secret_sha256: &str, message: HandoverMessage) {
        let name = {
            let state = self.state();
            let mut computers = state.config.computers.iter();
            computers
                .find(|computer| computer.secret_sha256 == secret_sha256)
                .map(|computer| computer.name.clone())
        };
        let movers = self.movers.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(name), Some(movers)) = (name, &*movers) {
            // Nobody listens once the vault is closed.
            movers.unbounded_send((name, message)).ok();
        }
    }

    /// The open connection to `computer`.
    fn link_to(&self, computer: &str) -> Option<Link> {
        let link = self.state().open.get(computer).cloned();
        link.filter(Link::is_open)
    }

    fn calling(
        &self,
        name: String,
        code: Option<Secret>,
        secret: &Secret,
        vault_id: String,
    ) -> Message {
        Message::Calling(Calling {
            protocol: PROTOCOL,
            code,
            secret: secret.clone(),
            vault_id,
            name,
            owner: self.name.clone(),
        })
    }
}

/// A former owner's answer to a computer it still lists.
pub(super) async fn tell_where(
    mut channel: Channel,
    secret: &Secret,
    moved: Moved,
    computers: Arc<Computers>,
) -> Result<()> {
    channel.send(&Message::Moved(moved)).await?;
    let answer = before(KEPT_DEADLINE, &computers.executor, channel.receive()).await?;
    ensure!(answer == Message::Kept, "an unexpected answer");
    let secret = secret.sha256();
    // Its agent credential belongs to the new owner's list now.
    computers
        .change(|config| {
            config
                .computers
                .retain(|computer| computer.secret_sha256 != secret)
        })
        .await?;
    channel.finish().await
}

/// Calls a computer again and again, and serves it like one that called.
async fn keep_calling(computers: Arc<Computers>, name: String, called: Called, secret: Secret) {
    let mut pause = FIRST_PAUSE;
    loop {
        let served = async {
            let owner = computers.owner().context("the vault is still being read")?;
            let vault_id = owner.record(0).await?.vault_id;
            let calling = computers.calling(name.clone(), None, &secret, vault_id);
            let (channel, answer, _) =
                introduce(&called.contact, &calling, &computers.executor).await?;
            let Message::Hello(hello) = answer else {
                bail!("an unexpected answer");
            };
            ensure!(
                hello.protocol == PROTOCOL
                    && constant_time_eq(hello.secret.as_str(), secret.as_str()),
                "an answer from someone else"
            );
            let port = computers.state().config.port;
            serve(channel, hello, name.clone(), port, computers.clone()).await
        };
        match served.await {
            Ok(()) => pause = FIRST_PAUSE,
            Err(error) => {
                log::debug!("Thock: {name} didn't take the call: {error:#}");
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
        }
        computers.executor.timer(pause).await;
    }
}

/// Binds the port `config` names. When another program has it, and nobody was
/// told of it yet, a free one.
fn bind(config: &ComputersConfig, may_choose: bool) -> Result<(TcpListener, u16)> {
    let address: IpAddr = config
        .bind
        .parse()
        .with_context(|| format!("{} is not an address to listen on", config.bind))?;
    let listener = match TcpListener::bind((address, config.port)) {
        Err(_) if may_choose => TcpListener::bind((address, 0)),
        bound => bound,
    }
    .with_context(|| format!("listening on port {}", config.port))?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

/// Where a computer that waits to be handed a vault listens, and what is
/// written down when it has one: the same as for any owner.
pub(super) fn waiting_config() -> ComputersConfig {
    ComputersConfig::default()
}

/// [`waiting_config`], except that tests stay on this computer.
fn waiting_config_here() -> ComputersConfig {
    let mut config = waiting_config();
    if cfg!(test) {
        config.bind = "127.0.0.1".to_string();
        config.port = 0;
    }
    config
}

/// What a computer that waits to be handed a vault answers calls with.
pub(crate) struct Answering {
    pub listener: Async<TcpListener>,
    /// The address it was told to listen on.
    pub bind: String,
    pub port: u16,
    pub identity: Identity,
}

impl Answering {
    /// For an empty folder: a new key, which is kept by [`Self::keep`] once the
    /// folder is to become a copy.
    pub fn new() -> Result<Self> {
        let config = waiting_config_here();
        let (listener, port) = bind(&config, true)?;
        Ok(Self {
            listener: Async::new(listener)?,
            bind: config.bind,
            port,
            identity: Identity::generate()?,
        })
    }

    /// Writes down the key and the port, by which the owner knows this computer
    /// from now on.
    pub async fn keep(
        &self,
        fs: &Arc<dyn Fs>,
        root: &std::path::Path,
        cx: &AsyncApp,
    ) -> Result<()> {
        let entry = keep_identity(&self.identity, cx).await?;
        let config = ComputersConfig {
            port: self.port,
            identity: Some(entry),
            ..waiting_config_here()
        };
        fs.atomic_write(root.join(COMPUTERS_FILE), toml::to_string_pretty(&config)?)
            .await
            .with_context(|| format!("writing {COMPUTERS_FILE}"))
    }

    /// What [`Self::keep`] wrote down for the vault in `root`.
    pub async fn again(fs: &Arc<dyn Fs>, root: &std::path::Path, cx: &AsyncApp) -> Result<Self> {
        let config = ComputersConfig::parse(&fs.load(&root.join(COMPUTERS_FILE)).await?)?;
        let entry = config
            .identity
            .clone()
            .context("this computer's key is missing")?;
        let identity = read_kept_identity(&entry, cx)
            .await?
            .context("this computer's key is missing")?;
        let (listener, port) = bind(&config, false)?;
        Ok(Self {
            listener: Async::new(listener)?,
            bind: config.bind,
            port,
            identity,
        })
    }
}

/// This computer's names and addresses as others may use them. Slow.
pub(crate) fn own_addresses(port: u16) -> Vec<String> {
    if cfg!(test) {
        return vec!["127.0.0.1".to_string()];
    }
    let mut addresses = desk_addresses(port);
    addresses.retain(|address| is_address(address));
    addresses.truncate(MAX_ADDRESSES);
    addresses
}

impl ComputerService {
    /// What computers say about moving the vault goes to `movers`.
    pub(crate) fn set_movers(
        &mut self,
        movers: Option<mpsc::UnboundedSender<(String, HandoverMessage)>>,
    ) {
        if let Some(computers) = &self.computers {
            *computers
                .movers
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = movers;
        }
    }

    pub(crate) fn link_to(&self, computer: &str) -> Option<Link> {
        self.computers.as_ref()?.link_to(computer)
    }

    pub(crate) fn config(&self) -> Option<ComputersConfig> {
        Some(self.computers.as_ref()?.state().config.clone())
    }

    /// Changes the list on disk and in force.
    pub(crate) fn change_config(
        &self,
        change: impl FnOnce(&mut ComputersConfig) + Send + 'static,
        cx: &App,
    ) -> Task<Result<()>> {
        let Some(computers) = self.computers.clone() else {
            return Task::ready(Err(anyhow::anyhow!("this workspace isn't a vault")));
        };
        cx.background_spawn(async move { computers.change(change).await })
    }

    /// Reads the list again after the file was replaced.
    pub(crate) fn reload_config(&mut self, cx: &App) -> Task<()> {
        // The key may be another one.
        self.identity = None;
        self.identity_task = None;
        let Some(computers) = self.computers.clone() else {
            return Task::ready(());
        };
        cx.background_spawn(async move { computers.load().await })
    }

    /// Set on a former owner: the computers still listed are told where the
    /// vault is, and nothing else.
    pub(crate) fn set_moved(&mut self, moved: Option<Moved>, cx: &mut Context<Self>) {
        let Some(computers) = &self.computers else {
            return;
        };
        let is_changed = {
            let mut current = computers
                .moved
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let is_changed = *current != moved;
            *current = moved;
            is_changed
        };
        if is_changed {
            self.refresh(cx);
        }
    }

    /// Whether this former owner has computers to tell where the vault is.
    pub(super) fn tells_others(&self, cx: &App) -> bool {
        is_switched_on(cx)
            && self.is_copy(cx)
            && !vault_role::is_viewer(&self.project, cx)
            && self.computers.as_ref().is_some_and(|computers| {
                computers.moved().is_some() && !computers.state().config.computers.is_empty()
            })
    }

    /// Where the others would find this computer as their owner, with its key
    /// and port settled.
    pub(crate) fn own_contact(&mut self, cx: &mut Context<Self>) -> Task<Result<OwnerContact>> {
        let Some(computers) = self.computers.clone() else {
            return Task::ready(Err(anyhow::anyhow!("this workspace isn't a vault")));
        };
        let listens_on = self.listener.as_ref().map(|listener| listener.port);
        cx.spawn(async move |this, cx| {
            let identity = Self::ensure_identity(&this, &computers, cx).await?;
            // While it waits for its owner's calls this computer listens too.
            let is_called = this.read_with(cx, |this, cx| {
                crate::editor_sync::for_project(&this.project, cx)
                    .is_some_and(|editor| editor.read(cx).is_called())
            })?;
            let config = computers.state().config.clone();
            let port = match listens_on {
                Some(port) => port,
                None if is_called => config.port,
                None => {
                    let (_, port) = bind(&config, true)?;
                    port
                }
            };
            if port != config.port {
                let computers = computers.clone();
                cx.background_spawn(
                    async move { computers.change(|config| config.port = port).await },
                )
                .await?;
            }
            let addresses = {
                let computers = computers.clone();
                cx.background_spawn(async move { computers.addresses(port).await })
                    .await
            };
            Ok(OwnerContact {
                name: computers.name.clone(),
                fingerprint: identity.fingerprint().to_string(),
                port,
                addresses,
                added: Vec::new(),
            })
        })
    }

    /// Uses the link of a computer that waits to be handed a vault: lists it as
    /// one that edits a copy and keeps calling it. Returns its name here. When
    /// the answer isn't waited for any more, the computer is not listed.
    pub(crate) fn call_waiting(
        &mut self,
        invite: ComputerInvite,
        cx: &mut Context<Self>,
    ) -> Task<Result<String>> {
        let Some(computers) = self.computers.clone() else {
            return Task::ready(Err(anyhow::anyhow!("this workspace isn't a vault")));
        };
        self.introductions += 1;
        let (mut answer, answered) = oneshot::channel();
        // By itself, so that it also cleans up when it is given up.
        cx.spawn(async move |this, cx| {
            let given_up = answer.cancellation();
            let introduced = Self::introduce_to(&this, &computers, invite, given_up, cx).await;
            this.update(cx, |this, cx| {
                let is_same_vault = this
                    .computers
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &computers));
                if is_same_vault {
                    this.introductions = this.introductions.saturating_sub(1);
                    this.refresh(cx);
                }
            })
            .ok();
            answer.send(introduced).ok();
        })
        .detach();
        cx.spawn(async move |_, _| answered.await.context("the vault was closed")?)
    }

    async fn introduce_to(
        this: &gpui::WeakEntity<Self>,
        computers: &Arc<Computers>,
        invite: ComputerInvite,
        given_up: impl Future<Output = ()>,
        cx: &mut AsyncApp,
    ) -> Result<String> {
        Self::ensure_identity(this, computers, cx).await?;
        let secret = Secret::new_device_secret();
        let called = Called {
            contact: OwnerContact::from(&invite),
            secret_entry: hex::encode(rand::random::<[u8; 16]>()),
        };
        let provider = cx.update(|cx| zed_credentials_provider::global(cx));
        provider
            .write_credentials(&called.url(), &invite.name, secret.as_str().as_bytes(), cx)
            .await
            .context("keeping the key to the other computer")?;
        let secret_sha256 = secret.sha256();
        let introduced = async {
            // Listed first: the owner's record is only kept, and the vault's id
            // only known, while there is another computer.
            let name = cx
                .background_spawn({
                    let (computers, called) = (computers.clone(), called.clone());
                    let (wanted, secret_sha256) = (invite.name.clone(), secret_sha256.clone());
                    async move {
                        computers
                            .change(|config| {
                                let name = unique_name(&wanted, &config.computers);
                                config.computers.push(ComputerEntry {
                                    name: name.clone(),
                                    secret_sha256,
                                    connected_at: timestamp(),
                                    call: Some(called),
                                    ..Default::default()
                                });
                                name
                            })
                            .await
                    }
                })
                .await?;
            let call = async {
                let vault_id = loop {
                    let record = match computers.owner() {
                        Some(owner) => owner.record(0).await.ok(),
                        None => None,
                    };
                    if let Some(record) = record {
                        break record.vault_id;
                    }
                    // A large vault takes a while to be read the first time.
                    cx.background_executor().timer(FIRST_PAUSE).await;
                    this.read_with(cx, |_, _| ())?;
                };
                let calling =
                    computers.calling(name.clone(), Some(invite.code.clone()), &secret, vault_id);
                let mut calls_left = FIRST_CALLS;
                let answer = loop {
                    calls_left -= 1;
                    match introduce(&called.contact, &calling, cx.background_executor()).await {
                        Err(crate::computer_link::LinkError::Lost(_)) if calls_left > 0 => {
                            cx.background_executor().timer(FIRST_PAUSE).await;
                        }
                        answer => break answer?.1,
                    }
                };
                // It has opened the vault already when an answer got lost before.
                ensure!(
                    matches!(answer, Message::Kept | Message::Hello(_)),
                    "an unexpected answer"
                );
                anyhow::Ok(name)
            };
            select_biased! {
                called = std::pin::pin!(call.fuse()) => called,
                _ = std::pin::pin!(given_up.fuse()) => bail!("the move was given up"),
            }
        }
        .await;
        if introduced.is_err() {
            let computers = computers.clone();
            cx.background_spawn(async move {
                computers
                    .change(|config| {
                        config.remove_computers(|computer| computer.secret_sha256 == secret_sha256)
                    })
                    .await
            })
            .await
            .log_err();
            called.delete_secret(cx).await.log_err();
        }
        introduced
    }

    /// Calls the computers that wait to be called, for as long as they are
    /// listed and this computer has the record.
    pub(super) fn call_computers(&mut self, computers: &Arc<Computers>, cx: &mut Context<Self>) {
        if !self.is_owner(cx) || self.introductions > 0 {
            self.callers.clear();
            return;
        }
        let called: HashMap<String, Called> = computers
            .state()
            .config
            .computers
            .iter()
            .filter_map(|computer| Some((computer.name.clone(), computer.call.clone()?)))
            .collect();
        self.callers.retain(|name, _| called.contains_key(name));
        for (name, called) in called {
            let computers = computers.clone();
            self.callers.entry(name.clone()).or_insert_with(|| {
                cx.spawn(async move |_, cx| {
                    let secret = loop {
                        match called.read_secret(cx).await {
                            Ok(Some(secret)) => break secret,
                            Ok(None) => {
                                log::error!("Thock: {name} can't be called: its key is missing");
                                return;
                            }
                            // The keychain may not be unlocked yet.
                            Err(error) => {
                                log::warn!("Thock: {name} can't be called yet: {error:#}")
                            }
                        }
                        cx.background_executor().timer(READ_RETRY).await;
                    };
                    cx.background_spawn(keep_calling(computers, name, called, secret))
                        .await
                })
            });
        }
    }

    /// Deletes the listener's key once every other computer knows where the
    /// vault is.
    pub(crate) fn forget_identity(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.identity = None;
        let Some(computers) = self.computers.clone() else {
            return Task::ready(Ok(()));
        };
        cx.spawn(async move |_, cx| {
            let Some(entry) = computers.state().config.identity.clone() else {
                return Ok(());
            };
            delete_identity(&entry, cx).await?;
            cx.background_spawn(
                async move { computers.change(|config| config.identity = None).await },
            )
            .await
        })
    }
}
