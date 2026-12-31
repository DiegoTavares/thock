//! The owner's listener over real loopback sockets, on a port the system
//! picks, so parking is allowed. The vault is on `FakeFs` and the keychain is
//! a map in memory.

use super::*;
pub(crate) use crate::computer_link::tests::wait_until;
use crate::computer_link::tests::{FollowingStandIn, Told, next_failure, next_link, standing};
use crate::computer_link::{
    DEFAULT_PORT, Hello, LinkError, OwnerContact, Paired, follow_owner, introduce, pair_with_owner,
};
use credentials_provider::CredentialsProvider;
use fs::FakeFs;
use gpui::{BorrowAppContext as _, TestAppContext};
use serde_json::json;
use std::io::Read as _;
use std::path::Path;
use std::pin::Pin;
use thock_sync_core::check_value;
use zed_credentials_provider::ZedCredentialsProvider;

const OWN_NAME: &str = "work-laptop";
const VAULT_ID: &str = "the-vault";

/// Like a Mac's: deleting what isn't there is an error, and an entry whose
/// question was dismissed looks as if it weren't there.
#[derive(Default)]
pub(crate) struct MemoryKeychain(
    Mutex<HashMap<String, Vec<u8>>>,
    Mutex<std::collections::HashSet<String>>,
    Mutex<bool>,
);

impl MemoryKeychain {
    /// The names of what is kept in it.
    pub fn entries(&self) -> Vec<String> {
        let mut entries: Vec<String> = self.0.lock().unwrap().keys().cloned().collect();
        entries.sort();
        entries
    }

    /// From now on, reading `url` finds nothing.
    pub fn hide(&self, url: &str) {
        self.1.lock().unwrap().insert(url.to_string());
    }

    pub fn show(&self, url: &str) {
        self.1.lock().unwrap().remove(url);
    }

    /// Whether reading fails, as before the keychain is unlocked.
    pub fn lock(&self, is_locked: bool) {
        *self.2.lock().unwrap() = is_locked;
    }
}

/// The keychain of a test that wants to look into it.
pub(crate) struct TestKeychain(pub Arc<MemoryKeychain>);

impl gpui::Global for TestKeychain {}

impl CredentialsProvider for MemoryKeychain {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        let is_hidden = self.1.lock().unwrap().contains(url);
        let stored = self.0.lock().unwrap().get(url).cloned();
        let stored = stored.filter(|_| !is_hidden);
        let is_locked = *self.2.lock().unwrap();
        Box::pin(async move {
            ensure!(!is_locked, "the keychain is locked");
            Ok(stored.map(|secret| (String::new(), secret)))
        })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a str,
        password: &'a [u8],
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        self.0
            .lock()
            .unwrap()
            .insert(url.to_string(), password.to_vec());
        Box::pin(async { Ok(()) })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        let deleted = self.0.lock().unwrap().remove(url);
        Box::pin(async move { deleted.map(|_| ()).context("there is no such entry") })
    }
}

pub(crate) fn switch(on: bool, cx: &mut App) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            content
                .thock
                .get_or_insert_default()
                .vault_sync
                .get_or_insert_default()
                .computers = Some(on);
        });
    });
}

/// The owner's record in these tests: ten changes and their check values.
pub(crate) struct Record {
    checks: Vec<String>,
}

struct Quiet;
impl LinkHandler for Quiet {}

impl Record {
    pub(crate) fn new() -> Self {
        let mut checks = vec!["first".to_string()];
        for number in 1..=10 {
            let previous = checks.last().unwrap();
            checks.push(check_value(previous, "a.md", None, number));
        }
        Self { checks }
    }

    fn check(&self, number: u64) -> String {
        self.checks[number as usize].clone()
    }
}

impl OwnerSide for Record {
    fn record(&self, have_through: u64) -> BoxFuture<'static, Result<OwnerRecord>> {
        // The lines before the fourth were dropped with age.
        let check = (have_through >= 4)
            .then(|| self.checks.get(have_through as usize).cloned())
            .flatten();
        let head = self.checks.len() as u64 - 1;
        async move {
            Ok(OwnerRecord {
                vault_id: VAULT_ID.to_string(),
                epoch: 3,
                head,
                check,
            })
        }
        .boxed()
    }

    fn connected(&self, _: String, _: Standing, _: bool, link: Link) -> Arc<dyn LinkHandler> {
        link.send(Message::CaughtUp { number: 10 });
        Arc::new(Quiet)
    }
}

struct Owner {
    service: Entity<ComputerService>,
    fs: Arc<FakeFs>,
    keychain: Arc<MemoryKeychain>,
}

const LOOPBACK: &str = "port = 0\nbind = \"127.0.0.1\"\n";

async fn owner(cx: &mut TestAppContext, computers_file: &str) -> Owner {
    cx.executor().allow_parking();
    let keychain = Arc::new(MemoryKeychain::default());
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        cx.set_global(ZedCredentialsProvider(keychain.clone()));
        switch(true, cx);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/vault",
        json!({ ".thock": { "sync": { "computers.toml": computers_file } } }),
    )
    .await;
    let service = attach(cx, &fs).await;
    Owner {
        service,
        fs,
        keychain,
    }
}

/// The service of an app that has just opened the vault.
async fn attach(cx: &mut TestAppContext, fs: &Arc<FakeFs>) -> Entity<ComputerService> {
    let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
    let service =
        cx.update(|cx| ComputerService::attach_for_test(Path::new("/vault"), &project, cx));
    service.update(cx, |service, _| {
        service.set_owner_side(Some(Arc::new(Record::new())))
    });
    cx.run_until_parked();
    service
}

impl Owner {
    async fn link(&self, cx: &mut TestAppContext) -> ComputerInvite {
        self.service
            .update(cx, |service, cx| service.begin_link(cx))
            .await
            .unwrap()
    }

    fn state(&self, cx: &TestAppContext) -> ListenerState {
        self.service
            .read_with(cx, |service, _| service.listener_state().clone())
    }

    async fn wait_for_state(&self, cx: &TestAppContext, state: ListenerState) {
        wait_until(cx, "the listener changes", || self.state(cx) == state).await;
    }

    async fn pair(&self, cx: &mut TestAppContext) -> Paired {
        let invite = self.link(cx).await;
        pair_with_owner(&invite, OWN_NAME, &cx.executor())
            .await
            .unwrap()
    }

    fn computers(&self, cx: &TestAppContext) -> Vec<ComputerView> {
        self.service.read_with(cx, |service, _| service.computers())
    }

    async fn file(&self) -> String {
        self.fs
            .load(Path::new("/vault/.thock/sync/computers.toml"))
            .await
            .unwrap()
    }
}

/// What is said to `paired`'s owner first, with the parts a test changes.
fn hello(paired: &Paired) -> Hello {
    Hello {
        protocol: PROTOCOL,
        secret: paired.secret.clone(),
        vault_id: VAULT_ID.to_string(),
        epoch: 3,
        have_through: 0,
        check: String::new(),
    }
}

async fn say_hello(
    cx: &TestAppContext,
    contact: &OwnerContact,
    hello: Hello,
) -> Result<Welcome, LinkError> {
    match introduce(contact, &Message::Hello(hello), &cx.executor()).await? {
        (_, Message::Welcome(welcome), _) => Ok(welcome),
        (_, other, _) => panic!("{other:?}"),
    }
}

fn refused(error: LinkError) -> Refusal {
    match error {
        LinkError::Refused(refusal) => refusal,
        other => panic!("{other:?}"),
    }
}

/// Its address is known, but nobody there says anything.
fn no_answer(contact: &OwnerContact) -> LinkError {
    LinkError::NoAnswer {
        owner: "home-server".to_string(),
        port: contact.port,
    }
}

// --- when the listener is open ---

#[gpui::test]
async fn a_vault_with_no_second_computer_listens_on_nothing(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    assert_eq!(owner.state(cx), ListenerState::Closed);

    let invite = owner.link(cx).await;
    assert_eq!(owner.state(cx), ListenerState::Open { port: invite.port });
    TcpStream::connect(("127.0.0.1", invite.port)).unwrap();

    // Nobody uses the link.
    cx.executor()
        .advance_clock(LINK_LIFETIME - Duration::from_secs(10));
    assert_eq!(owner.state(cx), ListenerState::Open { port: invite.port });
    cx.executor().advance_clock(Duration::from_secs(11));
    owner.wait_for_state(cx, ListenerState::Closed).await;
    wait_until(cx, "the port closes", || {
        TcpStream::connect(("127.0.0.1", invite.port)).is_err()
    })
    .await;
}

#[gpui::test]
async fn the_listener_stays_open_while_a_computer_is_listed(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    assert_eq!(paired.name, OWN_NAME);
    assert_eq!(paired.vault_id, VAULT_ID);
    cx.executor().advance_clock(LINK_LIFETIME * 2);
    say_hello(cx, &paired.contact, hello(&paired))
        .await
        .unwrap();

    // Only the hash of the secret is kept, and the key is in the keychain.
    let file = owner.file().await;
    assert!(!file.contains(paired.secret.as_str()), "{file}");
    assert!(file.contains(&paired.secret.sha256()), "{file}");
    assert_eq!(owner.keychain.0.lock().unwrap().len(), 1);

    // The app is started again: same computer, same key, and no link.
    let service = attach(cx, &owner.fs).await;
    let restarted = Owner {
        service,
        fs: owner.fs.clone(),
        keychain: owner.keychain.clone(),
    };
    wait_until(cx, "the listener opens", || {
        matches!(restarted.state(cx), ListenerState::Open { .. })
    })
    .await;
    let ListenerState::Open { port } = restarted.state(cx) else {
        panic!("not open");
    };
    let mut contact = paired.contact.clone();
    contact.port = port;
    say_hello(cx, &contact, hello(&paired)).await.unwrap();

    restarted
        .service
        .update(cx, |service, cx| {
            service.forget_computer(OWN_NAME.to_string(), cx)
        })
        .await
        .unwrap();
    restarted.wait_for_state(cx, ListenerState::Closed).await;
    assert!(!restarted.file().await.contains(OWN_NAME));
}

#[gpui::test]
async fn forgetting_a_computer_cuts_it_off_at_once(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    // Another computer keeps the listener open.
    owner.pair(cx).await;
    let (side, mut told) = FollowingStandIn::new(standing(VAULT_ID), Arc::new(Quiet));
    let _follow = follow_owner(
        paired.contact.clone(),
        paired.secret.clone(),
        PartialStore::new(owner.fs.clone(), Path::new("/copy"), "This computer"),
        side,
        cx.executor(),
    );
    let (welcome, link) = next_link(&mut told).await;
    assert_eq!(welcome.name, "home-server");
    assert_eq!(welcome.addresses, ["127.0.0.1"]);
    assert_eq!((welcome.epoch, welcome.head), (3, 10));
    wait_until(cx, "the owner shows it as open", || {
        owner
            .computers(cx)
            .iter()
            .any(|computer| computer.is_open && !computer.last_called.is_empty())
    })
    .await;

    owner
        .service
        .update(cx, |service, cx| {
            service.forget_computer(OWN_NAME.to_string(), cx)
        })
        .await
        .unwrap();
    link.ended().await;
    next_failure(&mut told).await;
    let (error, next_try) = next_failure_soon(cx, &mut told).await;
    let refusal = refused(error);
    assert_eq!(refusal.code, RefusalCode::UnknownComputer);
    assert_eq!(
        refusal.sentence,
        "home-server doesn't know this computer any more. Connect it again from there."
    );
    assert_eq!(next_try, Duration::from_secs(60));
}

async fn next_failure_soon(
    cx: &TestAppContext,
    told: &mut mpsc::UnboundedReceiver<Told>,
) -> (LinkError, Duration) {
    cx.executor().advance_clock(Duration::from_secs(1));
    next_failure(told).await
}

#[gpui::test]
async fn a_computer_that_calls_again_replaces_its_old_connection(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    let hello = Message::Hello(hello(&paired));
    let (mut old, ..) = introduce(&paired.contact, &hello, &cx.executor())
        .await
        .unwrap();
    let (_new, ..) = introduce(&paired.contact, &hello, &cx.executor())
        .await
        .unwrap();
    while old.receive_first().await.is_ok() {}
    assert!(owner.computers(cx)[0].is_open);
}

#[gpui::test]
async fn the_switch_closes_the_listener(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    let hello = Message::Hello(hello(&paired));
    let (mut channel, ..) = introduce(&paired.contact, &hello, &cx.executor())
        .await
        .unwrap();
    cx.update(|cx| switch(false, cx));
    owner.wait_for_state(cx, ListenerState::Closed).await;
    while channel.receive_first().await.is_ok() {}

    let refused = owner
        .service
        .update(cx, |service, cx| service.begin_link(cx))
        .await;
    assert!(refused.is_err());
    assert_eq!(owner.state(cx), ListenerState::Closed);
    // The list is still there for when it is switched on again.
    assert_eq!(owner.computers(cx).len(), 1);
    cx.update(|cx| switch(true, cx));
    wait_until(cx, "the listener opens", || {
        matches!(owner.state(cx), ListenerState::Open { .. })
    })
    .await;
}

#[gpui::test]
async fn a_port_in_use_is_said_and_tried_again(cx: &mut TestAppContext) {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let owner = owner(cx, &format!("port = {port}\nbind = \"127.0.0.1\"\n")).await;
    let link = owner
        .service
        .update(cx, |service, cx| service.begin_link(cx));
    cx.executor().advance_clock(Duration::from_secs(3));
    assert_eq!(
        link.await.unwrap_err().to_string(),
        format!("port {port} is in use")
    );
    drop(taken);
    assert_eq!(owner.link(cx).await.port, port);
}

#[gpui::test]
async fn a_missing_key_is_said_and_not_made_again_while_others_know_it(cx: &mut TestAppContext) {
    let entry = ComputersConfig {
        port: 0,
        bind: "127.0.0.1".to_string(),
        identity: Some("lost".to_string()),
        computers: vec![ComputerEntry {
            name: OWN_NAME.to_string(),
            secret_sha256: Secret::new_device_secret().sha256(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let owner = owner(cx, &toml::to_string(&entry).unwrap()).await;
    wait_until(cx, "the key is looked for", || {
        matches!(owner.state(cx), ListenerState::Failed(_))
    })
    .await;
    let link = owner
        .service
        .update(cx, |service, cx| service.begin_link(cx));
    let error = link.await.unwrap_err().to_string();
    assert!(error.contains("this computer's key"), "{error}");
    assert!(error.contains("ran without a screen before"), "{error}");
    let identity = |cx: &TestAppContext| {
        let config = owner.service.read_with(cx, |service, _| service.config());
        config.unwrap().identity
    };
    assert_eq!(identity(cx).as_deref(), Some("lost"));
    assert!(owner.keychain.entries().is_empty());
    cx.update(crate::headless::pretend_for_test);
    let link = owner
        .service
        .update(cx, |service, cx| service.begin_link(cx));
    let error = link.await.unwrap_err().to_string();
    assert!(error.contains("thock service copy-keys"), "{error}");
    assert_eq!(identity(cx).as_deref(), Some("lost"));

    // With nobody left who knows it, another one does no harm.
    owner
        .service
        .update(cx, |service, cx| {
            service.forget_computer(OWN_NAME.to_string(), cx)
        })
        .await
        .unwrap();
    owner.link(cx).await;
    assert!(matches!(owner.state(cx), ListenerState::Open { .. }));
    assert_ne!(identity(cx).as_deref(), Some("lost"));
}

// --- proving ---

#[gpui::test]
async fn a_wrong_fingerprint_is_refused_and_costs_nothing(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let invite = owner.link(cx).await;
    let mut wrong = invite.clone();
    wrong.fingerprint = "0".repeat(64);
    for _ in 0..MAX_WRONG + 1 {
        let error = pair_with_owner(&wrong, OWN_NAME, &cx.executor())
            .await
            .unwrap_err();
        assert_eq!(error, LinkError::NotTheOwner("home-server".to_string()));
    }
    pair_with_owner(&invite, OWN_NAME, &cx.executor())
        .await
        .unwrap();
}

#[gpui::test]
async fn a_code_works_once(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let invite = owner.link(cx).await;
    let executor = cx.executor();
    let (first, second) = futures::join!(
        pair_with_owner(&invite, OWN_NAME, &executor),
        pair_with_owner(&invite, OWN_NAME, &executor),
    );
    assert_eq!(
        first.is_ok() as usize + second.is_ok() as usize,
        1,
        "{first:?} {second:?}"
    );
    let error = first.err().or(second.err()).unwrap();
    assert_eq!(refused(error).code, RefusalCode::WrongCode);
    let error = pair_with_owner(&invite, OWN_NAME, &executor)
        .await
        .unwrap_err();
    assert_eq!(refused(error), wrong_code());
    assert_eq!(owner.computers(cx).len(), 1);
}

#[gpui::test]
async fn a_code_is_good_for_ten_minutes(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    // Keeps the listener open after the link is too old.
    owner.pair(cx).await;
    let invite = owner.link(cx).await;
    cx.executor()
        .advance_clock(LINK_LIFETIME + Duration::from_secs(1));
    let error = pair_with_owner(&invite, OWN_NAME, &cx.executor())
        .await
        .unwrap_err();
    assert_eq!(
        refused(error).sentence,
        "This link was already used or is older than ten minutes. Make a new one."
    );
}

#[gpui::test]
async fn five_wrong_codes_shut_an_address_out_for_a_minute(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let invite = owner.link(cx).await;
    let mut wrong = invite.clone();
    wrong.code = Secret::new_code();
    let executor = cx.executor();

    // Four, and a right one in between, do not.
    for _ in 0..2 {
        for _ in 0..MAX_WRONG - 1 {
            let error = pair_with_owner(&wrong, OWN_NAME, &executor)
                .await
                .unwrap_err();
            assert_eq!(refused(error).code, RefusalCode::WrongCode);
        }
        let invite = owner.link(cx).await;
        pair_with_owner(&invite, OWN_NAME, &executor).await.unwrap();
    }

    let invite = owner.link(cx).await;
    for _ in 0..MAX_WRONG {
        pair_with_owner(&wrong, OWN_NAME, &executor)
            .await
            .unwrap_err();
    }
    let error = pair_with_owner(&invite, OWN_NAME, &executor)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        no_answer(&OwnerContact::from(&invite)),
        "even the right code is not heard"
    );
    cx.executor().advance_clock(SHUT_FOR);
    pair_with_owner(&invite, OWN_NAME, &executor).await.unwrap();
}

#[gpui::test]
async fn unknown_secrets_are_refused_and_shut_an_address_out(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    for _ in 0..MAX_WRONG {
        let unknown = Hello {
            secret: Secret::new_device_secret(),
            ..hello(&paired)
        };
        let error = say_hello(cx, &paired.contact, unknown).await.unwrap_err();
        assert_eq!(refused(error).code, RefusalCode::UnknownComputer);
    }
    let error = say_hello(cx, &paired.contact, hello(&paired))
        .await
        .unwrap_err();
    assert_eq!(error, no_answer(&paired.contact));
    cx.executor().advance_clock(SHUT_FOR);
    say_hello(cx, &paired.contact, hello(&paired))
        .await
        .unwrap();
}

#[gpui::test]
async fn a_computer_that_was_disconnected_keeps_hearing_why(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    // Another computer keeps the listener open.
    owner.pair(cx).await;
    owner
        .service
        .update(cx, |service, cx| {
            service.forget_computer(OWN_NAME.to_string(), cx)
        })
        .await
        .unwrap();
    for _ in 0..3 * MAX_WRONG {
        let error = say_hello(cx, &paired.contact, hello(&paired))
            .await
            .unwrap_err();
        assert_eq!(refused(error).code, RefusalCode::UnknownComputer);
    }
    owner.pair(cx).await;
}

#[gpui::test]
async fn the_last_computer_hears_that_it_is_forgotten(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    let vault_id = VAULT_ID.to_string();
    let executor = cx.executor();
    let forget = || {
        crate::computer_link::ask_to_be_forgotten(
            &paired.contact,
            &paired.secret,
            vault_id.clone(),
            &executor,
        )
    };
    forget().await.unwrap();
    assert!(!owner.file().await.contains(&paired.secret.sha256()));
    owner.wait_for_state(cx, ListenerState::Closed).await;
    // Nobody is there to say so. Another test may have taken the port since,
    // and then somebody is who isn't the owner.
    let error = forget().await.unwrap_err();
    let another = LinkError::NotTheOwner("home-server".to_string());
    assert!(
        error == no_answer(&paired.contact) || error == another,
        "{error:?}"
    );
}

/// It is no longer listed, so nobody could disconnect it any more.
#[gpui::test]
async fn a_computer_that_is_forgotten_can_not_stay_connected(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    let computers = owner
        .service
        .read_with(cx, |service, _| service.computers.clone().unwrap());
    let open = || computers.state().open.get(OWN_NAME).cloned();
    let call = async || {
        let hello = Message::Hello(hello(&paired));
        let (channel, answer, _) = introduce(&paired.contact, &hello, &cx.executor())
            .await
            .unwrap();
        assert!(matches!(answer, Message::Welcome(_)));
        channel
    };
    let mut channel = call().await;
    wait_until(cx, "it is connected", || open().is_some()).await;
    let link = open().unwrap();
    // More than the sockets hold, and it reads none of it, so the owner never
    // gets to end the connection.
    for number in 0..2_000 {
        let row = thock_sync_core::Row {
            path: "x".repeat(30_000),
            hash: None,
            number,
        };
        link.send_row(row, 0, String::new(), None);
    }
    channel.send(&Message::ForgetMe).await.unwrap();
    wait_until(cx, "it is off the list", || {
        computers.state().config.computers.is_empty()
    })
    .await;
    assert!(link.is_open());
    cx.executor().advance_clock(FAREWELL_DEADLINE);
    wait_until(cx, "it is cut off", || !link.is_open()).await;
    owner.wait_for_state(cx, ListenerState::Closed).await;

    // One that called again before it asked on the old connection.
    let paired = owner.pair(cx).await;
    let hello = Message::Hello(hello(&paired));
    let _channel = introduce(&paired.contact, &hello, &cx.executor())
        .await
        .unwrap();
    wait_until(cx, "it is connected again", || open().is_some()).await;
    let second = open().unwrap();
    let _leaving = Leaving::new(computers.clone(), &paired.secret.sha256(), &link);
    assert!(!second.is_open());
}

#[gpui::test]
async fn a_caller_that_proves_nothing_is_cut_off(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let invite = owner.link(cx).await;
    let computers = owner
        .service
        .read_with(cx, |service, _| service.computers.clone().unwrap());
    let unproven = || computers.state().unproven.values().sum::<usize>();
    let read_to_end = |mut socket: TcpStream| {
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut rest = Vec::new();
        match socket.read_to_end(&mut rest) {
            Ok(_) => {}
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset),
        }
    };

    // By time: it says nothing at all.
    let silent = TcpStream::connect(("127.0.0.1", invite.port)).unwrap();
    wait_until(cx, "the caller is counted", || unproven() == 1).await;
    cx.executor()
        .advance_clock(PROOF_DEADLINE - Duration::from_secs(1));
    assert_eq!(unproven(), 1);
    cx.executor().advance_clock(Duration::from_secs(2));
    wait_until(cx, "the silent caller is dropped", || unproven() == 0).await;
    read_to_end(silent);

    // By bytes, before the handshake is done: most of one large record.
    let mut flooding = TcpStream::connect(("127.0.0.1", invite.port)).unwrap();
    let mut record = vec![0x16, 3, 1, 0x3f, 0xff, 1, 0, 0x3f, 0xf0];
    record.resize(9 * 1024, 0);
    std::io::Write::write_all(&mut flooding, &record).unwrap();
    let before = cx.executor().now();
    wait_until(cx, "the flood is read", || {
        flooding.set_nonblocking(true).unwrap();
        match flooding.read(&mut [0; 1]) {
            Ok(0) => true,
            Ok(_) => false,
            Err(error) => error.kind() == std::io::ErrorKind::ConnectionReset,
        }
    })
    .await;
    assert!(cx.executor().now() - before < PROOF_DEADLINE);

    // By bytes inside the encryption: a first message that is too long, though
    // its code is right.
    let long = Message::Pair {
        protocol: PROTOCOL,
        code: invite.code.clone(),
        name: "x".repeat(2_000),
    };
    let error = introduce(&OwnerContact::from(&invite), &long, &cx.executor())
        .await
        .err()
        .unwrap();
    assert!(matches!(error, LinkError::Lost(_)), "{error:?}");
    pair_with_owner(&invite, OWN_NAME, &cx.executor())
        .await
        .unwrap();
}

#[gpui::test]
async fn callers_that_prove_nothing_are_limited_in_number(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let invite = owner.link(cx).await;
    let computers = owner
        .service
        .read_with(cx, |service, _| service.computers.clone().unwrap());
    let callers: Vec<_> = (0..MAX_UNPROVEN_PER_ADDRESS + 5)
        .map(|_| TcpStream::connect(("127.0.0.1", invite.port)).unwrap())
        .collect();
    wait_until(cx, "the callers are counted", || {
        computers.state().unproven.values().sum::<usize>() == MAX_UNPROVEN_PER_ADDRESS
    })
    .await;
    drop(callers);
    wait_until(cx, "the callers are gone", || {
        computers.state().unproven.is_empty()
    })
    .await;
    pair_with_owner(&invite, OWN_NAME, &cx.executor())
        .await
        .unwrap();
}

#[gpui::test]
async fn an_unknown_protocol_is_refused_with_the_computer_to_update(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    for (protocol, sentence) in [
        (
            PROTOCOL + 1,
            "home-server has an older Thock than work-laptop. Update Thock on home-server.",
        ),
        (
            0,
            "work-laptop has an older Thock than home-server. Update Thock on work-laptop.",
        ),
    ] {
        let hello = Hello {
            protocol,
            ..hello(&paired)
        };
        let refusal = refused(
            say_hello(cx, &paired.contact, hello.clone())
                .await
                .unwrap_err(),
        );
        assert_eq!(refusal.code, RefusalCode::Protocol);
        assert_eq!(refusal.sentence, sentence);

        // A caller without the secret learns nothing about versions.
        let unknown = Hello {
            secret: Secret::new_device_secret(),
            ..hello
        };
        let refusal = refused(say_hello(cx, &paired.contact, unknown).await.unwrap_err());
        assert_eq!(refusal.code, RefusalCode::UnknownComputer);
    }

    // The same for a link, which stays good for after the update.
    let invite = owner.link(cx).await;
    let newer = Message::Pair {
        protocol: PROTOCOL + 1,
        code: invite.code.clone(),
        name: OWN_NAME.to_string(),
    };
    let error = introduce(&OwnerContact::from(&invite), &newer, &cx.executor())
        .await
        .err()
        .unwrap();
    assert_eq!(refused(error).code, RefusalCode::Protocol);
    pair_with_owner(&invite, OWN_NAME, &cx.executor())
        .await
        .unwrap();
}

#[gpui::test]
async fn another_vault_and_an_owner_without_a_record_are_said(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    let other = Hello {
        vault_id: "another".to_string(),
        ..hello(&paired)
    };
    let error = say_hello(cx, &paired.contact, other).await.unwrap_err();
    assert_eq!(refused(error).code, RefusalCode::OtherVault);

    owner
        .service
        .update(cx, |service, _| service.set_owner_side(None));
    let error = say_hello(cx, &paired.contact, hello(&paired))
        .await
        .unwrap_err();
    assert_eq!(refused(error).code, RefusalCode::NotReady);
    let invite = owner.link(cx).await;
    let error = pair_with_owner(&invite, OWN_NAME, &cx.executor())
        .await
        .unwrap_err();
    assert_eq!(refused(error).code, RefusalCode::NotReady);
}

#[gpui::test]
async fn continues_only_from_a_place_the_owners_record_holds(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let paired = owner.pair(cx).await;
    let record = Record::new();
    for (have_through, check, expected) in [
        (10, record.check(10), true),
        (6, record.check(6), true),
        (6, record.check(7), false),
        (6, String::new(), false),
        // No longer in the log, never in the log, above the head.
        (2, record.check(2), false),
        (0, String::new(), false),
        (11, record.check(10), false),
    ] {
        let hello = Hello {
            have_through,
            check,
            ..hello(&paired)
        };
        let welcome = say_hello(cx, &paired.contact, hello).await.unwrap();
        assert_eq!(welcome.continues, expected, "{have_through}");
    }
}

// --- computers.toml ---

#[test]
fn a_list_survives_what_people_do_to_it() {
    let text = r#"
        port = 7600
        bind = 12
        addresses = ["vpn.example", "not an address", "192.0.2.4"]
        later = "field"

        [[computer]]
        name = "work-laptop"
        secret_sha256 = "aa"
        may_use_agent = true
        agent_credential_id = "7"

        [[computer]]
        name = "no secret"

        [[computer]]
        name = "work-laptop"
        secret_sha256 = "bb"
    "#;
    let config = ComputersConfig::parse(text).unwrap();
    assert_eq!((config.port, config.bind.as_str()), (7600, DEFAULT_BIND));
    assert_eq!(config.addresses, ["vpn.example", "192.0.2.4"]);
    assert_eq!(
        config.computers,
        [ComputerEntry {
            name: "work-laptop".to_string(),
            secret_sha256: "aa".to_string(),
            may_use_agent: true,
            agent_credential_id: Some("7".to_string()),
            ..Default::default()
        }]
    );
    let written = toml::to_string_pretty(&config).unwrap();
    assert_eq!(ComputersConfig::parse(&written).unwrap(), config);

    let empty = ComputersConfig::parse("").unwrap();
    assert_eq!(empty, ComputersConfig::default());
    assert_eq!(empty.port, DEFAULT_PORT);
    assert!(ComputersConfig::parse("port = = 3").is_err());
}

const GARBLED: &str = "port = 0\nbind = \"127.0.0.1\n[[comp";

/// The list was read before, so it is known what to write.
#[gpui::test]
async fn an_unreadable_list_is_kept_beside_the_new_one(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    owner.pair(cx).await;
    let file = Path::new("/vault/.thock/sync/computers.toml");
    owner.fs.write(file, GARBLED.as_bytes()).await.unwrap();
    let computers = owner
        .service
        .read_with(cx, |service, _| service.computers.clone().unwrap());
    computers.load().await;
    assert!(matches!(owner.state(cx), ListenerState::Open { .. }));
    owner
        .service
        .update(cx, |service, cx| {
            service.add_owner_address("vpn.example", cx)
        })
        .await
        .unwrap();
    let written = owner.file().await;
    assert!(written.contains("vpn.example"), "{written}");
    assert!(written.contains(OWN_NAME), "{written}");
    let kept = Path::new("/vault/.thock/sync/computers.toml.unreadable");
    assert_eq!(owner.fs.load(kept).await.unwrap(), GARBLED);
}

#[gpui::test]
async fn a_list_that_was_never_read_is_said_and_not_replaced(cx: &mut TestAppContext) {
    let owner = owner(cx, GARBLED).await;
    let reason = ".thock/sync/computers.toml can't be read. Correct it, or delete it to begin a \
                  new list of computers";
    let failed = ListenerState::Failed(reason.to_string());
    assert_eq!(owner.state(cx), failed);
    let add = |cx: &mut TestAppContext| {
        owner.service.update(cx, |service, cx| {
            service.add_owner_address("vpn.example", cx)
        })
    };
    assert_eq!(add(cx).await.unwrap_err().to_string(), reason);
    let link = owner
        .service
        .update(cx, |service, cx| service.begin_link(cx));
    assert_eq!(link.await.unwrap_err().to_string(), reason);
    assert_eq!(owner.file().await, GARBLED);
    assert!(owner.keychain.entries().is_empty());

    // Nobody told the app that it was corrected.
    let file = Path::new("/vault/.thock/sync/computers.toml");
    owner.fs.write(file, LOOPBACK.as_bytes()).await.unwrap();
    cx.executor().advance_clock(READ_RETRY);
    owner.wait_for_state(cx, ListenerState::Closed).await;
    add(cx).await.unwrap();
    owner.pair(cx).await;
}

#[gpui::test]
async fn a_locked_keychain_is_read_again(cx: &mut TestAppContext) {
    let first = owner(cx, LOOPBACK).await;
    first.pair(cx).await;
    // One of the computers waits to be called, here.
    let waiting = TcpListener::bind("127.0.0.1:0").unwrap();
    waiting.set_nonblocking(true).unwrap();
    let called = moving::Called {
        contact: OwnerContact {
            name: "new-server".to_string(),
            fingerprint: "0".repeat(64),
            port: waiting.local_addr().unwrap().port(),
            addresses: vec!["127.0.0.1".to_string()],
            added: Vec::new(),
        },
        secret_entry: "ab".to_string(),
    };
    let secret = Secret::new_device_secret();
    first.keychain.0.lock().unwrap().insert(
        "https://thethock.com/computer-called/ab".to_string(),
        secret.as_str().as_bytes().to_vec(),
    );
    first.keychain.lock(true);
    first
        .service
        .update(cx, |service, cx| {
            service.change_config(
                move |config| {
                    config.computers.push(ComputerEntry {
                        name: "new-server".to_string(),
                        secret_sha256: secret.sha256(),
                        call: Some(called),
                        ..Default::default()
                    })
                },
                cx,
            )
        })
        .await
        .unwrap();
    first
        .service
        .update(cx, |service, cx| service.open_vault(None, cx));

    let service = attach(cx, &first.fs).await;
    let again = Owner {
        service,
        fs: first.fs.clone(),
        keychain: first.keychain.clone(),
    };
    let failed = ListenerState::Failed("the keychain is locked".to_string());
    again.wait_for_state(cx, failed).await;
    first.keychain.lock(false);
    cx.run_until_parked();
    assert!(matches!(again.state(cx), ListenerState::Failed(_)));
    assert!(waiting.accept().is_err());
    cx.executor().advance_clock(READ_RETRY);
    wait_until(cx, "the listener opens", || {
        matches!(again.state(cx), ListenerState::Open { .. })
    })
    .await;
    wait_until(cx, "the computer is called", || waiting.accept().is_ok()).await;
}

#[test]
fn a_waiting_computer_listens_where_an_owner_does() {
    let waiting = moving::waiting_config();
    assert_eq!(
        (waiting.bind.as_str(), waiting.port),
        (DEFAULT_BIND, DEFAULT_PORT)
    );
    // Also after what it writes down was read again.
    let written = toml::to_string_pretty(&waiting).unwrap();
    let again = ComputersConfig::parse(&written).unwrap();
    assert_eq!(
        (again.bind.as_str(), again.port),
        (DEFAULT_BIND, DEFAULT_PORT)
    );
    let stranger = "192.0.2.10".parse().unwrap();
    assert!(!crate::computer_link::may_call(&again.bind, stranger));
}

#[gpui::test]
async fn old_parts_are_deleted_while_the_vault_stays_open(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    // Files on this file system are from 1970.
    let folder = Path::new("/vault").join(crate::computer_link::PARTIAL_FOLDER);
    let old = folder.join("0".repeat(64));
    owner.fs.create_dir(&folder).await.unwrap();
    owner.fs.write(&old, b"part").await.unwrap();
    cx.executor().advance_clock(CLEAN_EVERY / 2);
    assert!(owner.fs.is_file(&old).await);
    cx.executor().advance_clock(CLEAN_EVERY / 2);
    cx.run_until_parked();
    assert!(!owner.fs.is_file(&old).await);
}

#[gpui::test]
async fn names_are_reduced_and_unique(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    for (name, listed) in [
        ("work-laptop", "work-laptop"),
        ("Work-Laptop", "Work-Laptop 2"),
        ("../../etc\n\u{202e}x", "etcx"),
        ("", "computer"),
    ] {
        let invite = owner.link(cx).await;
        let paired = pair_with_owner(&invite, name, &cx.executor())
            .await
            .unwrap();
        assert_eq!(paired.name, listed);
    }
}

#[gpui::test]
async fn added_addresses_are_offered(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    let add = |address: &'static str, cx: &mut TestAppContext| {
        owner
            .service
            .update(cx, |service, cx| service.add_owner_address(address, cx))
    };
    add(" 192.0.2.7 ", cx).await.unwrap();
    for wrong in ["", "192.0.2.7:7558", "two words", "https://home.example"] {
        assert!(add(wrong, cx).await.is_err(), "{wrong}");
    }
    assert_eq!(owner.link(cx).await.addresses, ["192.0.2.7", "127.0.0.1"]);
}

/// Finding out whether the name can be found takes a Mac longer than anyone
/// should wait for a link, so nothing here does.
#[gpui::test]
async fn a_link_has_this_computers_own_name_and_address(cx: &mut TestAppContext) {
    let owner = owner(cx, LOOPBACK).await;
    owner.service.update(cx, |service, cx| {
        service.own_addresses = unchecked_desk_addresses;
        service.open_vault(None, cx);
        service.open_vault(Some("/vault".into()), cx);
    });
    let invite = owner.link(cx).await;
    assert_eq!(invite.addresses, unchecked_desk_addresses());
    let name = format!("{}.local", desk_name());
    assert!(invite.addresses.contains(&name), "{invite:?}");
}
