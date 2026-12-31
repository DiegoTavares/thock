//! The connection over real loopback sockets, so parking is allowed: the
//! reactor that reports a socket as ready runs on a thread of its own. Clocks
//! are the test executor's. Files are on `FakeFs`, because the module reads and
//! writes only through `Fs`; one test repeats the resuming on a real disk.

use super::*;
use chrono::TimeZone as _;
use fs::{FakeFs, RealFs};
use gpui::TestAppContext;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use std::cell::RefCell;
use std::net::TcpListener;
use std::rc::Rc;

/// SHA-256 of 300 MB (300 × 2^20) of zeros.
const ZEROS_300_MB: u64 = 300 * 1024 * 1024;
const ZEROS_300_MB_HASH: &str = "17a88af83717f68b8bd97873ffcf022c8aed703416fe9b08e0fa9e3287692bf0";

fn invite() -> ComputerInvite {
    ComputerInvite {
        name: "home server & co".to_string(),
        port: 7558,
        addresses: vec![
            "home-server.local".to_string(),
            "192.0.2.10".to_string(),
            "2001:db8::1".to_string(),
        ],
        fingerprint: "ab".repeat(32),
        code: Secret("0123456789abcdef".repeat(2)),
    }
}

#[test]
fn a_link_reads_back_as_it_was_written() {
    let link = invite().to_link();
    assert!(
        link.starts_with("thock://computer?v=1&name=home%20server%20%26%20co&port=7558&a="),
        "{link}"
    );
    assert_eq!(ComputerInvite::parse(&link).unwrap(), invite());
    assert_eq!(
        ComputerInvite::parse(&format!("  {link}\n")).unwrap(),
        invite()
    );
    assert_eq!(
        ComputerInvite::parse(&format!("{link}&later=field")).unwrap(),
        invite()
    );
}

#[test]
fn hostile_links_are_refused() {
    let link = invite().to_link();
    let changed = [
        ("thock://", "https://"),
        ("thock://computer", "thock://pair"),
        ("v=1", "v=2"),
        ("v=1&", ""),
        ("port=7558", "port=0"),
        ("port=7558", "port=70000"),
        ("port=7558", "port=-1"),
        ("port=7558", "port=7558&port=7559"),
        ("name=home", "name=%0Ahome"),
        ("name=home", "name=%ff"),
        ("name=home%20server%20%26%20co", "name="),
        ("a=192.0.2.10", "a=192.0.2.10%2F..%2Fx"),
        ("a=192.0.2.10", "a=user%40192.0.2.10"),
        ("a=192.0.2.10", "a=192.0.2.10%3A22"),
        ("a=192.0.2.10", "a="),
        ("fp=ab", "fp=zz"),
        ("fp=ab", "fp="),
        ("fp=ab", "fp=AB"),
        ("code=01", "code="),
        ("code=01", "code=..%2F01"),
        ("&code=", "&other="),
    ];
    for (from, to) in changed {
        let hostile = link.replacen(from, to, 1);
        assert_ne!(hostile, link);
        assert!(ComputerInvite::parse(&hostile).is_err(), "{hostile}");
    }
    assert!(ComputerInvite::parse("").is_err());
    assert!(ComputerInvite::parse("thock://computer?").is_err());

    let mut without_addresses = invite();
    without_addresses.addresses.clear();
    assert!(ComputerInvite::parse(&without_addresses.to_link()).is_err());
    let mut too_many = invite();
    too_many.addresses = vec!["192.0.2.1".to_string(); MAX_ADDRESSES + 1];
    assert!(ComputerInvite::parse(&too_many.to_link()).is_err());
    let mut long_name = invite();
    long_name.name = "n".repeat(MAX_NAME_CHARS + 1);
    assert!(ComputerInvite::parse(&long_name.to_link()).is_err());
    assert!(ComputerInvite::parse(&format!("{link}&x={}", "y".repeat(MAX_LINK_LENGTH))).is_err());
}

#[test]
fn secrets_are_not_printed() {
    let hello = hello("the-vault", 1, "");
    let Message::Hello(content) = &hello else {
        panic!("not a hello");
    };
    assert!(!format!("{hello:?}").contains(content.secret.as_str()));
    let (first, second) = (Secret::new_device_secret(), Secret::new_device_secret());
    assert_ne!(first, second);
    assert_eq!(first.as_str().len(), 64);
    assert!(constant_time_eq(&first.sha256(), &first.sha256()));
    assert!(!constant_time_eq(&first.sha256(), &second.sha256()));
    assert!(!constant_time_eq("ab", "abc"));
}

#[test]
fn messages_have_the_fields_of_the_spec() {
    let put = Message::Put(PutMessage {
        change: put_change("daily/a.md", b"text", None),
        size: 4,
    });
    let row = Message::Row(RowMessage {
        row: Row {
            path: "daily/a.md".to_string(),
            hash: None,
            number: 7,
        },
        size: 0,
        check: "c".to_string(),
        content: false,
    });
    let result = Message::Result(transport_result("1".to_string(), ChangeOutcome::Busy, None));
    let json = |message: &Message| serde_json::to_value(message).unwrap();
    assert_eq!(
        json(&put),
        serde_json::json!({
            "type": "put", "id": "change-daily/a.md", "path": "daily/a.md", "base_hash": null,
            "content_hash": content_hash(b"text"), "made_at": "2026-12-30T10:00:00Z", "size": 4,
        })
    );
    assert_eq!(
        json(&row),
        serde_json::json!({
            "type": "row", "path": "daily/a.md", "hash": null, "number": 7, "size": 0,
            "check": "c",
        })
    );
    assert_eq!(
        json(&result),
        serde_json::json!({ "type": "result", "id": "1", "outcome": "busy", "number": 0 })
    );
    assert_eq!(json(&Message::Ping), serde_json::json!({ "type": "ping" }));
    for message in [put, row, result, Message::Ping, hello("v", 3, "check")] {
        let frame = encode_frame(&message, &[]).unwrap();
        assert_eq!(decode_frame(&frame).unwrap().0, message);
    }
}

#[test]
fn unknown_fields_and_messages_are_let_through() {
    let frame = |header: &str| {
        let mut frame = (header.len() as u16).to_be_bytes().to_vec();
        frame.extend_from_slice(header.as_bytes());
        frame
    };
    assert_eq!(
        decode_frame(&frame(r#"{"type":"caught_up","number":3,"later":[1]}"#))
            .unwrap()
            .0,
        Message::CaughtUp { number: 3 }
    );
    assert_eq!(
        decode_frame(&frame(r#"{"type":"later","number":3}"#))
            .unwrap()
            .0,
        Message::Unknown
    );
}

#[test]
fn damaged_frames_are_refused() {
    let message = Message::Content {
        id: "1".to_string(),
        from: 0,
        size: 3,
    };
    let whole = encode_frame(&message, b"abc").unwrap();
    let header = whole.len() - 3;
    for length in 0..header {
        assert!(decode_frame(&whole[..length]).is_err(), "{length}");
    }
    let mut lying = whole.clone();
    lying[0] = 0xff;
    assert!(decode_frame(&lying).is_err());
    // Any single byte changed gives an error or a message, and no panic.
    for index in 0..whole.len() {
        for byte in [0, b'"', b'{', 0x80, 0xff] {
            let mut damaged = whole.clone();
            damaged[index] = byte;
            decode_frame(&damaged).ok();
        }
    }

    let mut too_much = encode_frame(&message, &[]).unwrap();
    too_much.resize(too_much.len() + CONTENT_FRAME + 1, 0);
    assert!(decode_frame(&too_much).is_err());
    let mut unexpected = encode_frame(&Message::Ping, &[]).unwrap();
    unexpected.push(1);
    assert!(decode_frame(&unexpected).is_err());
    let long = Message::ContentGone {
        id: "x".repeat(MAX_HEADER),
    };
    assert!(encode_frame(&long, &[]).is_err());
}

#[test]
fn the_pause_grows_from_a_second_to_a_minute() {
    let mut pause = FIRST_PAUSE;
    let mut seconds = Vec::new();
    for _ in 0..8 {
        seconds.push(pause.as_secs());
        pause = next_pause(pause);
    }
    assert_eq!(seconds, [1, 2, 4, 8, 16, 32, 60, 60]);
}

#[test]
fn an_owners_addresses_are_replaced_but_not_the_added_ones() {
    let mut contact = OwnerContact::from(&invite());
    contact.added = vec!["vpn.example".to_string()];
    let welcome = Welcome {
        epoch: 1,
        name: "new-name".to_string(),
        addresses: vec!["192.0.2.20".to_string(), "not an address".to_string()],
        head: 0,
        continues: true,
    };
    contact.update(&welcome, "192.0.2.10");
    assert_eq!(contact.name, "new-name");
    assert_eq!(
        contact.all_addresses(),
        ["vpn.example", "192.0.2.10", "192.0.2.20"]
    );
    contact.update(&welcome, "vpn.example");
    assert_eq!(contact.all_addresses(), ["vpn.example", "192.0.2.20"]);
}

#[test]
fn sizes_are_written_for_people() {
    assert_eq!(size_text(0), "0.0 KB");
    assert_eq!(size_text(300_000_000), "300 MB");
    assert_eq!(size_text(2_100_000_000), "2.1 GB");
}

// --- the two ends of a connection ---

fn hello(vault_id: &str, have_through: u64, check: &str) -> Message {
    Message::Hello(Hello {
        protocol: PROTOCOL,
        secret: Secret::new_device_secret(),
        vault_id: vault_id.to_string(),
        epoch: 1,
        have_through,
        check: check.to_string(),
    })
}

fn put_change(path: &str, content: &[u8], base: Option<&[u8]>) -> PutChange {
    PutChange {
        id: format!("change-{path}"),
        path: path.to_string(),
        base_hash: base.map(content_hash),
        content_hash: content_hash(content),
        made_at: chrono::Utc
            .with_ymd_and_hms(2026, 12, 30, 10, 0, 0)
            .unwrap(),
    }
}

/// Content that does not repeat, so that a piece in the wrong place shows.
fn pattern(length: usize) -> Vec<u8> {
    let mut state = 1u32;
    (0..length)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) as u8
        })
        .collect()
}

/// A stand-in for both layers above: it has files to give, takes any change
/// and tells the test what arrived.
struct StandIn {
    fs: Arc<dyn Fs>,
    /// By hash. The path that is asked for is written down and not used.
    files: Mutex<HashMap<String, PathBuf>>,
    folder: PathBuf,
    arrived: mpsc::UnboundedSender<Arrived>,
}

#[derive(Debug, PartialEq)]
enum Arrived {
    Event(LinkEvent),
    Get(String),
    Put(PutChange, Vec<u8>),
    Delete(DeleteChange),
}

impl StandIn {
    fn new(
        fs: &Arc<dyn Fs>,
        folder: &str,
        files: &[(&str, &[u8])],
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<Arrived>) {
        let (arrived, receiver) = mpsc::unbounded();
        let folder = PathBuf::from(folder);
        let files = files
            .iter()
            .map(|(name, content)| (content_hash(content), folder.join(name)))
            .collect();
        let stand_in = Self {
            fs: fs.clone(),
            files: Mutex::new(files),
            folder,
            arrived,
        };
        (Arc::new(stand_in), receiver)
    }
}

impl LinkHandler for StandIn {
    fn open_content(&self, path: String, hash: String) -> BoxFuture<'static, Option<PathBuf>> {
        self.arrived.unbounded_send(Arrived::Get(path)).ok();
        let file = lock(&self.files).get(&hash).cloned();
        async move { file }.boxed()
    }

    fn put(&self, _: PutChange, _: u64) -> BoxFuture<'static, PutAnswer> {
        async { PutAnswer::SendContent }.boxed()
    }

    fn put_content(&self, change: PutChange, file: PathBuf) -> BoxFuture<'static, ChangeResult> {
        let fs = self.fs.clone();
        let arrived = self.arrived.clone();
        assert!(file.starts_with(&self.folder));
        async move {
            let content = fs.load_bytes(&file).await.unwrap();
            let id = change.id.clone();
            arrived.unbounded_send(Arrived::Put(change, content)).ok();
            ChangeResult {
                number: 1,
                ..transport_result(id, ChangeOutcome::Applied, None)
            }
        }
        .boxed()
    }

    fn delete(&self, change: DeleteChange) -> BoxFuture<'static, ChangeResult> {
        let result = transport_result(change.id.clone(), ChangeOutcome::Noop, None);
        self.arrived.unbounded_send(Arrived::Delete(change)).ok();
        async move { result }.boxed()
    }

    fn event(&self, event: LinkEvent) {
        self.arrived.unbounded_send(Arrived::Event(event)).ok();
    }
}

fn allow_sockets(cx: &mut TestAppContext) -> Arc<FakeFs> {
    cx.executor().allow_parking();
    FakeFs::new(cx.executor())
}

/// Passes bytes between a new port and `target`, and gives up on a connection
/// after `limits` of its bytes in one direction. The last limit holds for every
/// later connection.
struct Wire {
    port: u16,
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
    counts: Arc<Mutex<Vec<[usize; 2]>>>,
}

const TO_TARGET: usize = 0;
const FROM_TARGET: usize = 1;

impl Wire {
    fn to(target: u16, limits: Vec<[usize; 2]>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let wire = Self {
            port,
            seen: Arc::default(),
            counts: Arc::default(),
        };
        let seen = wire.seen.clone();
        let counts = wire.counts.clone();
        std::thread::spawn(move || {
            for (index, caller) in listener.incoming().enumerate() {
                let Ok(caller) = caller else { return };
                let Ok(target) = TcpStream::connect(("127.0.0.1", target)) else {
                    continue;
                };
                let limits = limits
                    .get(index)
                    .or(limits.last())
                    .copied()
                    .unwrap_or([usize::MAX; 2]);
                lock(&counts).push([0; 2]);
                for (direction, from, to) in [
                    (TO_TARGET, &caller, &target),
                    (FROM_TARGET, &target, &caller),
                ] {
                    let (mut from, mut to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
                    let (seen, counts) = (seen.clone(), counts.clone());
                    let mut left = limits[direction];
                    std::thread::spawn(move || {
                        let mut buffer = [0; 16 * 1024];
                        while left > 0 {
                            let most = left.min(buffer.len());
                            let Ok(bytes @ 1..) = from.read(&mut buffer[..most]) else {
                                break;
                            };
                            if to.write_all(&buffer[..bytes]).is_err() {
                                break;
                            }
                            left -= bytes;
                            lock(&seen).push(buffer[..bytes].to_vec());
                            lock(&counts)[index][direction] += bytes;
                        }
                        from.shutdown(std::net::Shutdown::Both).ok();
                        to.shutdown(std::net::Shutdown::Both).ok();
                    });
                }
            }
        });
        wire
    }
}

/// An owner on a port of its own, which lets everyone in. Gives the link of
/// every connection.
fn serve(
    cx: &TestAppContext,
    identity: &Identity,
    store: PartialStore,
    handler: Arc<dyn LinkHandler>,
) -> (u16, mpsc::UnboundedReceiver<Link>, Task<()>) {
    let config = identity.server_config().unwrap();
    let listener = Async::new(TcpListener::bind("127.0.0.1:0").unwrap()).unwrap();
    let port = listener.get_ref().local_addr().unwrap().port();
    let (links, link) = mpsc::unbounded();
    let executor = cx.executor();
    let task = executor.clone().spawn(async move {
        let mut connections = Vec::new();
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let (config, store, handler) = (config.clone(), store.clone(), handler.clone());
            let (links, for_link) = (links.clone(), executor.clone());
            connections.push(executor.spawn(async move {
                let Ok(mut channel) = Channel::accept(socket, config).await else {
                    return;
                };
                if channel.receive_first().await.is_err() {
                    return;
                }
                channel.proven();
                let welcome = Welcome {
                    epoch: 1,
                    name: "home-server".to_string(),
                    addresses: vec!["127.0.0.1".to_string()],
                    head: 0,
                    continues: true,
                };
                serve_link(channel, welcome, store, for_link, |link| {
                    links.unbounded_send(link).ok();
                    handler
                })
                .await;
            }));
        }
    });
    (port, link, task)
}

fn contact(identity: &Identity, port: u16) -> OwnerContact {
    OwnerContact {
        name: "home-server".to_string(),
        fingerprint: identity.fingerprint().to_string(),
        port,
        addresses: vec!["127.0.0.1".to_string()],
        added: Vec::new(),
    }
}

/// An editing computer's side for [`follow_owner`].
pub(crate) struct FollowingStandIn {
    pub standing: Mutex<Standing>,
    /// How often it was asked, which is once for each dial and before it.
    dials: AtomicUsize,
    handler: Arc<dyn LinkHandler>,
    told: mpsc::UnboundedSender<Told>,
}

pub(crate) enum Told {
    Connected(Welcome, Link),
    NotConnected(LinkError, Duration),
    Contact(OwnerContact),
    Moved(Moved),
}

impl FollowingStandIn {
    pub fn new(
        standing: Standing,
        handler: Arc<dyn LinkHandler>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<Told>) {
        let (told, receiver) = mpsc::unbounded();
        let stand_in = Self {
            standing: Mutex::new(standing),
            dials: AtomicUsize::new(0),
            handler,
            told,
        };
        (Arc::new(stand_in), receiver)
    }
}

impl EditorSide for FollowingStandIn {
    fn standing(&self) -> BoxFuture<'static, Result<Standing>> {
        self.dials.fetch_add(1, Ordering::Relaxed);
        let standing = lock(&self.standing).clone();
        async move { Ok(standing) }.boxed()
    }

    fn connected(&self, welcome: Welcome, link: Link) -> Arc<dyn LinkHandler> {
        self.told
            .unbounded_send(Told::Connected(welcome, link))
            .ok();
        self.handler.clone()
    }

    fn not_connected(&self, error: LinkError, next_try: Duration) {
        self.told
            .unbounded_send(Told::NotConnected(error, next_try))
            .ok();
    }

    fn contact_changed(&self, contact: OwnerContact) {
        self.told.unbounded_send(Told::Contact(contact)).ok();
    }

    fn moved(&self, moved: Moved) -> BoxFuture<'static, Result<()>> {
        self.told.unbounded_send(Told::Moved(moved)).ok();
        futures::future::ready(Ok(())).boxed()
    }
}

pub(crate) async fn next_link(told: &mut mpsc::UnboundedReceiver<Told>) -> (Welcome, Link) {
    loop {
        if let Told::Connected(welcome, link) = told.next().await.unwrap() {
            return (welcome, link);
        }
    }
}

pub(crate) async fn next_failure(
    told: &mut mpsc::UnboundedReceiver<Told>,
) -> (LinkError, Duration) {
    loop {
        if let Told::NotConnected(error, next_try) = told.next().await.unwrap() {
            return (error, next_try);
        }
    }
}

pub(crate) fn standing(vault_id: &str) -> Standing {
    Standing {
        vault_id: vault_id.to_string(),
        epoch: 1,
        position: Default::default(),
    }
}

/// An owner and an editing computer, connected.
struct Pair {
    owner: Link,
    editor: Link,
    from_owner: mpsc::UnboundedReceiver<Arrived>,
    from_editor: mpsc::UnboundedReceiver<Arrived>,
    owner_side: Arc<StandIn>,
    owner_store: PartialStore,
    editor_store: PartialStore,
    identity: Identity,
    port: u16,
    _follow: Follow,
    _serving: Task<()>,
}

async fn connect(cx: &TestAppContext, fs: &Arc<FakeFs>, files: &[(&str, &[u8])]) -> Pair {
    let fs: Arc<dyn Fs> = fs.clone();
    fs.create_dir(Path::new("/owner")).await.unwrap();
    for (name, content) in files {
        fs.write(&Path::new("/owner").join(name), content)
            .await
            .unwrap();
    }
    let owner_store = PartialStore::new(fs.clone(), Path::new("/owner"), "home-server");
    let editor_store = PartialStore::new(fs.clone(), Path::new("/copy"), "This computer");
    let identity = Identity::generate().unwrap();
    let (owner_side, from_editor) = StandIn::new(&fs, "/owner", files);
    let (editor_side, from_owner) = StandIn::new(&fs, "/copy", &[]);
    let (port, mut links, serving) = serve(cx, &identity, owner_store.clone(), owner_side.clone());
    let (side, mut told) = FollowingStandIn::new(standing("the-vault"), editor_side);
    let follow = follow_owner(
        contact(&identity, port),
        Secret::new_device_secret(),
        editor_store.clone(),
        side,
        cx.executor(),
    );
    let (_, editor) = next_link(&mut told).await;
    Pair {
        owner: links.next().await.unwrap(),
        editor,
        from_owner,
        from_editor,
        owner_side,
        owner_store,
        editor_store,
        identity,
        port,
        _follow: follow,
        _serving: serving,
    }
}

async fn files_in(fs: &Arc<FakeFs>, folder: &str) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs
        .files()
        .into_iter()
        .filter(|path| path.starts_with(folder))
        .collect();
    files.sort();
    files
}

// --- the owner's key ---

#[gpui::test]
async fn an_identity_is_the_same_after_it_was_kept(_: &mut TestAppContext) {
    let identity = Identity::generate().unwrap();
    let again = Identity::from_secret(&identity.to_secret()).unwrap();
    assert_eq!(identity.fingerprint(), again.fingerprint());
    assert_ne!(
        identity.fingerprint(),
        Identity::generate().unwrap().fingerprint()
    );
    assert!(Identity::from_secret("not a key").is_err());
}

#[gpui::test]
async fn another_key_is_refused_whatever_its_certificate_says(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let pair = connect(cx, &fs, &[]).await;
    let executor = cx.executor();

    // Both certificates name the same thing, only the keys differ.
    let expected = Identity::generate().unwrap();
    let error = dial(&contact(&expected, pair.port), &executor)
        .await
        .err()
        .unwrap();
    assert_eq!(error, LinkError::NotTheOwner("home-server".to_string()));

    dial(&contact(&pair.identity, pair.port), &executor)
        .await
        .map(drop)
        .unwrap();
}

/// Serves with a certificate and a key that do not belong together, which
/// `rustls` lets a resolver do.
#[derive(Debug)]
struct CopiedCertificate(Arc<CertifiedKey>);

impl ResolvesServerCert for CopiedCertificate {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

#[gpui::test]
async fn a_copied_certificate_without_its_key_is_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let owner = Identity::generate().unwrap();
    let impostor = Identity::generate().unwrap();
    let serve_with = |key: &Identity| {
        let key = rustls::crypto::aws_lc_rs::sign::any_supported_type(&key.key.clone_key().into())
            .unwrap();
        let certified = CertifiedKey::new(vec![owner.certificate.clone()], key);
        let config = ServerConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(CopiedCertificate(Arc::new(certified))));
        let listener = Async::new(TcpListener::bind("127.0.0.1:0").unwrap()).unwrap();
        let port = listener.get_ref().local_addr().unwrap().port();
        let task = cx.executor().spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            Channel::accept(socket, Arc::new(config)).await.map(drop)
        });
        (port, task)
    };
    let address = |port| SocketAddr::from(([127, 0, 0, 1], port));

    let (port, _serving) = serve_with(&impostor);
    let error = dial_socket(address(port), client_config(owner.fingerprint()).unwrap())
        .await
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("BadSignature"), "{error:#}");

    // The same server with the right key is accepted, so it was the signature.
    let (port, _serving) = serve_with(&owner);
    dial_socket(address(port), client_config(owner.fingerprint()).unwrap())
        .await
        .map(drop)
        .unwrap();
}

#[gpui::test]
async fn nothing_can_be_read_on_the_wire(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let text = b"Dear diary, the content of this note is private.";
    let Pair {
        identity,
        port,
        owner_side,
        mut from_editor,
        _serving,
        ..
    } = connect(cx, &fs, &[("diary.md", text)]).await;
    let wire = Wire::to(port, vec![[usize::MAX; 2]]);
    let dyn_fs: Arc<dyn Fs> = fs.clone();
    let (editor_side, _from_owner) = StandIn::new(&dyn_fs, "/second", &[]);
    let (side, mut told) = FollowingStandIn::new(standing("the-vault-id"), editor_side);
    let secret = Secret::new_device_secret();
    let _follow = follow_owner(
        contact(&identity, wire.port),
        secret.clone(),
        PartialStore::new(dyn_fs.clone(), Path::new("/second"), "This computer"),
        side,
        cx.executor(),
    );
    let (_, link) = next_link(&mut told).await;

    let received = link
        .fetch("private/diary.md".to_string(), content_hash(text), None)
        .await
        .unwrap();
    assert_eq!(fs.load_bytes(received.path()).await.unwrap(), text);
    fs.write(Path::new("/second/answer.md"), text)
        .await
        .unwrap();
    let change = put_change("private/answer.md", text, None);
    link.put(
        change.clone(),
        text.len() as u64,
        "/second/answer.md".into(),
    );
    assert_eq!(
        from_editor.next().await,
        Some(Arrived::Get("private/diary.md".to_string()))
    );
    assert_eq!(
        from_editor.next().await,
        Some(Arrived::Put(change, text.to_vec()))
    );
    drop(owner_side);

    let seen = lock(&wire.seen).concat();
    assert!(seen.len() > 1000, "the session was recorded");
    let file_hash = content_hash(text);
    for readable in [
        "diary",
        "private",
        "content_hash",
        "protocol",
        "hello",
        "the-vault-id",
        "home-server",
        "websocket",
        "thock",
        secret.as_str(),
        &file_hash,
    ] {
        assert!(
            !seen
                .windows(readable.len())
                .any(|window| window.eq_ignore_ascii_case(readable.as_bytes())),
            "{readable} is readable on the wire"
        );
    }
}

// --- content ---

#[gpui::test]
async fn small_content_rides_along_and_large_content_is_fetched(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let large = pattern(CONTENT_FRAME + 1);
    let mut pair = connect(
        cx,
        &fs,
        &[
            ("a.md", b"small"),
            ("b.bin", &large),
            ("changed.md", b"now"),
        ],
    )
    .await;
    let row = |path: &str, content: &[u8], number| Row {
        path: path.to_string(),
        hash: Some(content_hash(content)),
        number,
    };
    let send = |row: Row, size: usize, file: &str| {
        pair.owner
            .send_row(row, size as u64, "check".into(), Some(file.into()))
    };
    send(row("a.md", b"small", 1), 5, "/owner/a.md");
    send(row("b.bin", &large, 2), large.len(), "/owner/b.bin");
    send(row("changed.md", b"old", 3), 3, "/owner/changed.md");
    pair.owner.send(Message::CaughtUp { number: 3 });

    let mut rows = Vec::new();
    while let Some(Arrived::Event(LinkEvent::Row {
        row,
        size,
        check,
        content,
    })) = pair.from_owner.next().await
    {
        assert_eq!(check, "check");
        rows.push((row.path, size, content));
    }
    assert_eq!(
        rows,
        [
            ("a.md".to_string(), 5, Some(b"small".to_vec())),
            ("b.bin".to_string(), large.len() as u64, None),
            // The file no longer has the content the row names.
            ("changed.md".to_string(), 3, None),
        ]
    );

    let received = pair
        .editor
        .fetch("b.bin".to_string(), content_hash(&large), None)
        .await
        .unwrap();
    assert_eq!(received.size(), large.len() as u64);
    assert_eq!(fs.load_bytes(received.path()).await.unwrap(), large);
    received.discard(pair.editor_store.fs()).await;
    assert!(files_in(&fs, "/copy").await.is_empty());
}

#[gpui::test]
async fn a_change_is_sent_and_answered(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let mut pair = connect(cx, &fs, &[]).await;
    for content in [&b"text"[..], b"", &pattern(LARGE_FILE as usize + 10)] {
        fs.write(Path::new("/copy/a.md"), content).await.unwrap();
        let change = put_change("a.md", content, None);
        pair.editor
            .put(change.clone(), content.len() as u64, "/copy/a.md".into());
        let arrived = pair.from_editor.next().await;
        assert!(arrived == Some(Arrived::Put(change, content.to_vec())));
        let Some(Arrived::Event(LinkEvent::Result(result))) = pair.from_owner.next().await else {
            panic!("no result");
        };
        assert_eq!(result.outcome, ChangeOutcome::Applied);
        // What the layer above leaves in `partial/` is removed.
        assert!(files_in(&fs, "/owner").await.is_empty());
    }

    let change = DeleteChange {
        id: "1".to_string(),
        path: "a.md".to_string(),
        base_hash: content_hash(b""),
    };
    pair.editor.delete(change.clone());
    assert_eq!(pair.from_editor.next().await, Some(Arrived::Delete(change)));
}

/// Keeps the order of the frames and none of their content.
struct Recorder {
    sent: Arc<Mutex<Vec<(Message, usize)>>>,
    after_each: Box<dyn FnMut(&Message) + Send>,
}

impl Sink<Frame> for Recorder {
    type Error = io::Error;

    fn poll_ready(self: Pin<&mut Self>, _: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, frame: Frame) -> io::Result<()> {
        let this = self.get_mut();
        let frame = frame.into_data();
        let (message, content) = decode_frame(&frame).unwrap();
        (this.after_each)(&message);
        lock(&this.sent).push((message, content.len()));
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn outgoing(
    id: &str,
    hash: &str,
    size: u64,
    reader: impl Read + Send + Sync + 'static,
) -> Outgoing {
    Outgoing {
        wanted: Wanted {
            id: id.to_string(),
            hash: hash.to_string(),
            size,
            from: 0,
            is_put: true,
            _asked: None,
        },
        open: Box::new(move || async move { Ok(Box::new(reader) as Reader) }.boxed()),
    }
}

/// Writes what waits on a link that has no other end, until it is closed.
async fn record(
    cx: &TestAppContext,
    link: &Link,
    after_each: impl FnMut(&Message) + Send + 'static,
) -> (Vec<(Message, usize)>, Vec<Arrived>) {
    let fs: Arc<dyn Fs> = link.0.store.fs.clone();
    let (handler, mut arrived) = StandIn::new(&fs, "/owner", &[]);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let recorder = Recorder {
        sent: sent.clone(),
        after_each: Box::new(after_each),
    };
    let state = link.0.clone();
    cx.executor()
        .spawn(async move {
            let handler: Arc<dyn LinkHandler> = handler;
            write_frames(&state, recorder, &handler).await.unwrap_err();
        })
        .await;
    let sent = std::mem::take(&mut *lock(&sent));
    let mut events = Vec::new();
    while let Ok(event) = arrived.try_recv() {
        events.push(event);
    }
    (sent, events)
}

/// A link without another end. It is over when the second value is dropped.
fn unconnected(cx: &TestAppContext) -> (Link, Ending) {
    let fs: Arc<dyn Fs> = FakeFs::new(cx.executor());
    let store = PartialStore::new(fs, Path::new("/copy"), "This computer");
    Link::new(store, cx.executor())
}

#[gpui::test]
async fn a_small_message_waits_for_one_frame_of_a_large_file(cx: &mut TestAppContext) {
    let (link, _ending) = unconnected(cx);
    let frames = (ZEROS_300_MB as usize).div_ceil(CONTENT_FRAME);
    let zeros = io::repeat(0).take(ZEROS_300_MB);
    link.wait_for_content(outgoing("video", ZEROS_300_MB_HASH, ZEROS_300_MB, zeros));
    // A second large file waits for the first.
    link.wait_for_content(outgoing(
        "second",
        "never opened",
        ZEROS_300_MB,
        io::empty(),
    ));

    let every = 100;
    let sender = link.clone();
    let mut large_frames = 0;
    let (sent, _) = record(cx, &link, move |message| {
        if !matches!(message, Message::Content { .. }) {
            return;
        }
        large_frames += 1;
        if large_frames == frames {
            sender.close();
        } else if large_frames % every == 0 {
            // Said while this frame of the large file is being sent.
            sender.send(Message::CaughtUp {
                number: large_frames as u64,
            });
        }
    })
    .await;

    let mut content = 0;
    let mut small = 0;
    let mut position = 0;
    for (message, length) in &sent {
        match message {
            Message::Content { id, from, size } => {
                assert_eq!((id.as_str(), *size), ("video", ZEROS_300_MB));
                assert_eq!(*from, position);
                assert!(*length <= CONTENT_FRAME);
                position += *length as u64;
                content += 1;
            }
            Message::CaughtUp { number } => {
                assert_eq!(
                    *number, content as u64,
                    "sent right after the frame under way"
                );
                small += 1;
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(position, ZEROS_300_MB, "and the file arrived whole");
    assert_eq!(small, (frames - 1) / every);
}

#[gpui::test]
async fn a_file_that_changes_while_it_is_sent_is_never_finished(cx: &mut TestAppContext) {
    let announced = pattern(3 * CONTENT_FRAME);
    let mut changed = announced.clone();
    changed[2 * CONTENT_FRAME] ^= 1;
    let hash = content_hash(&announced);
    let size = announced.len() as u64;
    let shorter = announced[..CONTENT_FRAME + 5].to_vec();
    let mut longer = announced.clone();
    longer.push(1);

    for (content, whole_frames, is_gone) in [
        (changed, 2, true),
        (shorter, 1, true),
        // What was announced is still all there.
        (longer, 3, false),
    ] {
        let (link, _ending) = unconnected(cx);
        link.wait_for_content(outgoing("1", &hash, size, io::Cursor::new(content)));
        // In the line for small files, which is emptied before the end.
        assert!(size <= LARGE_FILE);
        link.close();
        let (sent, events) = record(cx, &link, |_| {}).await;
        let contents = sent
            .iter()
            .filter(|(message, _)| matches!(message, Message::Content { .. }))
            .count();
        assert_eq!(contents, whole_frames);
        let gone = Message::ContentGone {
            id: "1".to_string(),
        };
        assert_eq!(sent.iter().any(|(message, _)| *message == gone), is_gone);
        let event = Arrived::Event(LinkEvent::ContentGone {
            id: "1".to_string(),
        });
        assert_eq!(events.contains(&event), is_gone);
    }
}

#[gpui::test]
async fn content_that_is_gone_leaves_nothing_behind(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let old = pattern(LARGE_FILE as usize * 2);
    let mut pair = connect(cx, &fs, &[("video.mp4", &old)]).await;
    let mut new = old.clone();
    let last = new.len() - 1;
    new[last] ^= 1;
    fs.write(Path::new("/owner/video.mp4"), &new).await.unwrap();

    let result = pair
        .editor
        .fetch(
            "video.mp4".to_string(),
            content_hash(&old),
            Some(old.len() as u64),
        )
        .await;
    assert_eq!(result.unwrap_err(), TransferError::Gone);
    assert!(files_in(&fs, "/copy").await.is_empty());

    // The same for a change: the owner forgets it and the sender is told.
    fs.write(Path::new("/copy/a.md"), b"later").await.unwrap();
    let change = put_change("a.md", b"first", None);
    pair.editor.put(change.clone(), 5, "/copy/a.md".into());
    assert_eq!(
        pair.from_owner.next().await,
        Some(Arrived::Event(LinkEvent::ContentGone { id: change.id }))
    );
    // Nothing is asked of the owner's layer above, and the link still works.
    pair.editor
        .fetch("video.mp4".to_string(), content_hash(b"x"), None)
        .await
        .unwrap_err();
    assert_eq!(
        pair.from_editor.next().await,
        Some(Arrived::Get("video.mp4".to_string()))
    );
    assert_eq!(
        pair.from_editor.next().await,
        Some(Arrived::Get("video.mp4".to_string()))
    );
    assert_eq!(
        files_in(&fs, "/owner").await,
        [PathBuf::from("/owner/video.mp4")]
    );
}

#[gpui::test]
async fn a_file_that_grows_or_shrinks_is_gone_and_the_link_stays(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let old = pattern(LARGE_FILE as usize * 2);
    let mut longer = old.clone();
    longer.extend_from_slice(b"recorded since");
    let shorter = &old[..LARGE_FILE as usize + 5];
    let pair = connect(cx, &fs, &[("video.mp4", &old)]).await;
    let fetch = || {
        pair.editor.fetch(
            "video.mp4".to_string(),
            content_hash(&old),
            Some(old.len() as u64),
        )
    };
    let file = Path::new("/owner/video.mp4");
    let held = Path::new("/copy")
        .join(PARTIAL_FOLDER)
        .join(content_hash(&old));
    for now in [&longer[..], shorter, b""] {
        for kept in [0, CONTENT_FRAME] {
            fs.write(file, now).await.unwrap();
            fs.create_dir(held.parent().unwrap()).await.unwrap();
            fs.write(&held, &old[..kept]).await.unwrap();
            assert_eq!(fetch().await.unwrap_err(), TransferError::Gone);
            assert!(files_in(&fs, "/copy").await.is_empty());
        }
    }
    fs.write(file, &old).await.unwrap();
    assert_eq!(fetch().await.unwrap().size(), old.len() as u64);
    assert!(pair.editor.is_open());
}

#[gpui::test]
async fn a_file_that_differs_from_what_arrived_is_never_handed_on(cx: &mut TestAppContext) {
    let (link, _ending) = unconnected(cx);
    let store = &link.0.store;
    let content = pattern(3_000);
    let hash = content_hash(&content);
    let path = store.folder.join(&hash);
    let begun = async || {
        let mut partial = store.begin(&hash).await.unwrap();
        partial.add(&content[..1_000]).await.unwrap();
        partial.write_waiting().await.unwrap();
        partial
    };

    // What an earlier connection was still writing.
    let mut partial = begun().await;
    store.fs.append_durably(&path, b"late").await.unwrap();
    partial.add(&content[1_000..]).await.unwrap();
    assert!(matches!(
        partial.finish().await,
        Err(TransferError::Failed(_))
    ));
    assert!(!store.fs.is_file(&path).await);

    // Its beginning is missing, or all of it.
    for rest in [&content[1_000..], b""] {
        let mut partial = begun().await;
        remove_file(&store.fs, &path).await;
        partial.hasher.update(&content[1_000 + rest.len()..]);
        partial.held = (content.len() - rest.len()) as u64;
        partial.add(rest).await.unwrap();
        assert!(matches!(
            partial.finish().await,
            Err(TransferError::Failed(_))
        ));
        assert!(!store.fs.is_file(&path).await);
    }

    let mut partial = begun().await;
    partial.add(&content[1_000..]).await.unwrap();
    assert_eq!(partial.finish().await.unwrap().size(), 3_000);
}

/// Both directions, cut after ever more bytes and connected again, until the
/// content is there.
#[gpui::test]
async fn a_transfer_cut_anywhere_goes_on_and_ends_right(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let content = pattern(LARGE_FILE as usize + 123_456);
    let hash = content_hash(&content);
    let size = content.len() as u64;
    let Pair {
        identity,
        port,
        mut from_editor,
        _serving,
        ..
    } = connect(cx, &fs, &[("video.mp4", &content)]).await;
    let dyn_fs: Arc<dyn Fs> = fs.clone();

    // What one frame of content takes on the wire, roughly: the points around
    // its multiples fall before, on and after the ends of frames.
    let frame = CONTENT_FRAME + 1_300;
    let mut cuts = vec![0, 1, 700, 1_500, 3_000];
    for whole in 1..=4 {
        for offset in [0, 1_000, CONTENT_FRAME / 2] {
            cuts.push(whole * frame + offset);
        }
    }
    cuts.retain(|cut| *cut < size as usize);
    cuts.push(size as usize - 1);
    for (run, cut) in cuts.into_iter().enumerate() {
        for direction in [FROM_TARGET, TO_TARGET] {
            let mut limits = [usize::MAX; 2];
            limits[direction] = cut;
            let wire = Wire::to(port, vec![limits, [usize::MAX; 2]]);
            let folder = format!("/copy-{run}-{direction}");
            let file = Path::new(&folder).join("video.mp4");
            let store = PartialStore::new(dyn_fs.clone(), Path::new(&folder), "This computer");
            let (editor_side, mut from_owner) = StandIn::new(&dyn_fs, &folder, &[]);
            let (side, mut told) = FollowingStandIn::new(standing("the-vault"), editor_side);
            let follow = follow_owner(
                contact(&identity, wire.port),
                Secret::new_device_secret(),
                store,
                side,
                cx.executor(),
            );
            follow.nudge();

            if direction == FROM_TARGET {
                let received = loop {
                    let (_, link) = next_link(&mut told).await;
                    let path = "video.mp4".to_string();
                    match link.fetch(path, hash.clone(), Some(size)).await {
                        Ok(received) => break received,
                        Err(error) => {
                            assert_eq!(error, TransferError::Disconnected, "cut at {cut}");
                            follow.nudge();
                        }
                    }
                };
                assert!(fs.load_bytes(received.path()).await.unwrap() == content);
            } else {
                fs.write(&file, &content).await.unwrap();
                let change = put_change(&format!("{run}.mp4"), &content, None);
                loop {
                    let (_, link) = next_link(&mut told).await;
                    link.put(change.clone(), size, file.clone());
                    let ended = link.ended();
                    match select(from_owner.next(), std::pin::pin!(ended)).await {
                        Either::Left((Some(Arrived::Event(LinkEvent::Result(result))), _)) => {
                            assert_eq!(result.outcome, ChangeOutcome::Applied);
                            break;
                        }
                        Either::Left((other, _)) => panic!("{other:?}"),
                        Either::Right(_) => follow.nudge(),
                    }
                }
                loop {
                    match from_editor.next().await.unwrap() {
                        Arrived::Put(arrived, bytes) => {
                            assert_eq!(arrived, change);
                            assert!(bytes == content, "cut at {cut}");
                            break;
                        }
                        Arrived::Get(_) => {}
                        other => panic!("{other:?}"),
                    }
                }
            }

            // The second connection carried only what was missing.
            let counts = lock(&wire.counts).clone();
            let whole_frames = cut.saturating_sub(5_000) / frame;
            if whole_frames > 0 {
                let most = size as usize - (whole_frames - 1) * CONTENT_FRAME + 20_000;
                let again = counts[1][direction];
                assert!(again < most, "cut at {cut}: {again} bytes were sent again");
            }
        }
    }
}

#[gpui::test]
async fn a_transfer_goes_on_from_every_length_that_was_kept(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let content = pattern(CONTENT_FRAME * 2 + 10);
    let hash = content_hash(&content);
    let size = content.len();
    let pair = connect(cx, &fs, &[("a.bin", &content)]).await;
    let partial = Path::new("/copy").join(PARTIAL_FOLDER).join(&hash);
    let fetch = || {
        let fetched = pair
            .editor
            .fetch("a.bin".to_string(), hash.clone(), Some(size as u64));
        async {
            let received = fetched.await?;
            let bytes = fs.load_bytes(received.path()).await.unwrap();
            received.discard(pair.editor_store.fs()).await;
            Ok::<_, TransferError>(bytes)
        }
    };
    for kept in [
        0,
        1,
        CONTENT_FRAME - 1,
        CONTENT_FRAME,
        CONTENT_FRAME + 1,
        size - 1,
        size,
    ] {
        fs.create_dir(partial.parent().unwrap()).await.unwrap();
        fs.write(&partial, &content[..kept]).await.unwrap();
        assert!(fetch().await.unwrap() == content, "{kept} bytes were kept");
    }
    // Longer than the file ever was: not a part of it.
    let mut too_long = content.clone();
    too_long.push(0);
    fs.write(&partial, &too_long).await.unwrap();
    assert!(fetch().await.unwrap() == content);

    // A damaged part is noticed at the end, and thrown away.
    fs.write(&partial, b"something else").await.unwrap();
    assert!(matches!(fetch().await, Err(TransferError::Failed(_))));
    assert!(fetch().await.unwrap() == content);
}

#[gpui::test]
async fn two_transfers_of_the_same_content_do_not_share_a_file(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let content = pattern(CONTENT_FRAME + 1);
    let pair = connect(cx, &fs, &[("a.bin", &content)]).await;
    let fetch = || {
        pair.editor
            .fetch("a.bin".to_string(), content_hash(&content), None)
    };
    let (first, second) = futures::join!(fetch(), fetch());
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_ne!(first.path(), second.path());
    for received in [first, second] {
        assert!(fs.load_bytes(received.path()).await.unwrap() == content);
    }
}

#[gpui::test]
async fn a_file_that_does_not_fit_is_refused(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let content = pattern(5_000);
    let mut pair = connect(cx, &fs, &[("a.bin", &content)]).await;
    // The stores of the pair have room, so two links of their own are made.
    let executor = cx.executor();
    let mut full_editor = pair.editor_store.clone();
    full_editor.set_free_space(Arc::new(|_| Some(4_000)));
    let mut full_owner = pair.owner_store.clone();
    full_owner.set_free_space(Arc::new(|_| Some(4_000)));
    let (port, _links, _serving) = serve(cx, &pair.identity, full_owner, pair.owner_side.clone());
    let dyn_fs: Arc<dyn Fs> = fs.clone();
    let (editor_side, mut from_owner) = StandIn::new(&dyn_fs, "/copy", &[]);
    let (side, mut told) = FollowingStandIn::new(standing("the-vault"), editor_side);
    let _follow = follow_owner(
        contact(&pair.identity, port),
        Secret::new_device_secret(),
        full_editor,
        side,
        executor,
    );
    let (_, link) = next_link(&mut told).await;

    for size in [Some(5_000), None] {
        let error = link
            .fetch("a.bin".to_string(), content_hash(&content), size)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "This computer has 4.0 KB free, and this file needs 5.0 KB."
        );
    }
    assert!(files_in(&fs, "/copy").await.is_empty());

    fs.write(Path::new("/copy/a.bin"), &content).await.unwrap();
    link.put(
        put_change("a.bin", &content, None),
        5_000,
        "/copy/a.bin".into(),
    );
    let Some(Arrived::Event(LinkEvent::Result(result))) = from_owner.next().await else {
        panic!("no result");
    };
    assert_eq!(result.outcome, ChangeOutcome::Refused);
    assert_eq!(
        result.sentence.as_deref(),
        Some("home-server has 4.0 KB free, and this file needs 5.0 KB.")
    );
    // Only the `get` of unknown size reached the layer above.
    assert_eq!(
        pair.from_editor.next().await,
        Some(Arrived::Get("a.bin".to_string()))
    );
    assert!(pair.from_editor.try_recv().is_err());
}

#[gpui::test]
async fn old_parts_are_deleted_and_real_disks_have_a_size(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let fs: Arc<dyn Fs> = RealFs::new(None, cx.executor());
    let store = PartialStore::new(fs.clone(), folder.path(), "This computer");
    assert!((store.free_space)(&store.folder).unwrap() > 0);

    let content = pattern(WRITE_STEP + CONTENT_FRAME);
    let hash = content_hash(&content);
    let mut partial = store.begin(&hash).await.unwrap();
    for piece in content[..WRITE_STEP].chunks(CONTENT_FRAME) {
        partial.add(piece).await.unwrap();
    }
    assert!(partial.waiting.bytes.is_empty(), "a full step is written");
    drop(partial);

    let mut partial = store.begin(&hash).await.unwrap();
    assert_eq!(partial.held, WRITE_STEP as u64);
    partial.add(&content[WRITE_STEP..]).await.unwrap();
    let received = partial.finish().await.unwrap();
    assert!(std::fs::read(received.path()).unwrap() == content);

    let day = Duration::from_secs(24 * 60 * 60);
    let now = SystemTime::now();
    let path = received.path().to_path_buf();
    store.delete_old(now + day * 8).await.unwrap();
    assert!(path.exists(), "it is in use");
    drop(received);
    store.delete_old(now + day * 6).await.unwrap();
    assert!(path.exists());
    store.delete_old(now + day * 8).await.unwrap();
    assert!(!path.exists());
}

#[gpui::test]
async fn the_oldest_parts_go_when_there_are_too_many(cx: &mut TestAppContext) {
    let fs: Arc<dyn Fs> = FakeFs::new(cx.executor());
    let mut store = PartialStore::new(fs.clone(), Path::new("/vault"), "This computer");
    store.most_kept = 5 * LARGE_FILE;
    // The vault's other store, whose transfers count as well.
    let other = PartialStore::new(fs.clone(), Path::new("/vault"), "This computer");
    let hashes: Vec<String> = (0..6).map(|index| content_hash(&[index])).collect();
    let names = async || {
        let kept = other.kept().await.unwrap();
        let kept: HashSet<PathBuf> = kept.into_iter().map(|(_, _, path)| path).collect();
        let is_kept = |hash: &String| kept.contains(&other.folder.join(hash));
        hashes.iter().map(is_kept).collect::<Vec<_>>()
    };
    let interrupt = async |hash: &str, size: u64| {
        let mut partial = store.begin(hash).await.unwrap();
        partial.add(&vec![0; size as usize]).await.unwrap();
        partial.write_waiting().await.unwrap();
    };

    let mut in_use = other.begin(&hashes[0]).await.unwrap();
    in_use.add(&vec![0; LARGE_FILE as usize]).await.unwrap();
    in_use.write_waiting().await.unwrap();
    interrupt(&hashes[1], LARGE_FILE).await;
    interrupt(&hashes[2], LARGE_FILE).await;
    interrupt(&hashes[3], 2 * LARGE_FILE).await;
    interrupt(&hashes[4], LARGE_FILE).await;
    // The limit is looked at when the next one begins.
    assert_eq!(names().await, [true, true, true, true, true, false]);
    let next = store.begin(&hashes[5]).await.unwrap();
    assert_eq!(names().await, [true, false, true, true, true, false]);
    drop(next);

    // The newest large one stays, whatever it takes: it is gone on with.
    store.most_kept = 0;
    let next = store.begin(&hashes[5]).await.unwrap();
    assert_eq!(names().await, [true, false, false, true, false, false]);
    drop(next);
    drop(in_use);
    assert_eq!(store.begin(&hashes[3]).await.unwrap().held, 2 * LARGE_FILE);
}

/// A smaller large file is asked for first, so it is the newest part when the
/// connection breaks again.
#[gpui::test]
async fn going_on_with_one_large_file_leaves_the_part_of_another(cx: &mut TestAppContext) {
    let fs: Arc<dyn Fs> = FakeFs::new(cx.executor());
    let mut store = PartialStore::new(fs, Path::new("/copy"), "This computer");
    store.most_kept = 4 * LARGE_FILE;
    let [large, smaller] = [b"large", b"small"].map(|content| content_hash(content));
    for (hash, size) in [(&large, 5 * LARGE_FILE), (&smaller, 2 * LARGE_FILE)] {
        let mut partial = store.begin(hash).await.unwrap();
        partial.add(&vec![0; size as usize]).await.unwrap();
        partial.write_waiting().await.unwrap();
    }
    let going_on = store.begin(&smaller).await.unwrap();
    assert_eq!(going_on.held, 2 * LARGE_FILE);
    assert_eq!(store.begin(&large).await.unwrap().held, 5 * LARGE_FILE);
}

#[gpui::test]
async fn a_name_that_is_not_a_hash_never_becomes_a_file(cx: &mut TestAppContext) {
    let (link, _ending) = unconnected(cx);
    for name in ["", "../../notes.md", "/etc/passwd", &"A".repeat(64)] {
        let error = link.0.store.begin(name).await.err().unwrap();
        assert!(matches!(error, TransferError::Failed(_)));
    }
}

// --- when things go wrong ---

/// A connection whose other end the test plays by hand.
async fn raw(cx: &TestAppContext, pair: &Pair) -> Channel {
    let (mut channel, answer, _) = introduce(
        &contact(&pair.identity, pair.port),
        &hello("the-vault", 0, ""),
        &cx.executor(),
    )
    .await
    .unwrap();
    assert!(matches!(answer, Message::Welcome(_)));
    channel.send(&Message::Ping).await.unwrap();
    assert_eq!(channel.receive().await.unwrap(), Message::Pong);
    channel
}

#[gpui::test]
async fn a_peer_that_breaks_the_rules_is_cut_off(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let content = pattern(100);
    let mut pair = connect(cx, &fs, &[("a.md", &content)]).await;
    let hash = content_hash(&content);
    let put = |id: &str, hash: &str| {
        Message::Put(PutMessage {
            change: PutChange {
                id: id.to_string(),
                content_hash: hash.to_string(),
                ..put_change("a.md", &content, None)
            },
            size: 100,
        })
    };
    let frame = |message: &Message, content: &[u8]| encode_frame(message, content).unwrap();
    let row = |content: bool| {
        Message::Row(RowMessage {
            row: Row {
                path: "a.md".to_string(),
                hash: Some(hash.clone()),
                number: 1,
            },
            size: 100,
            check: String::new(),
            content,
        })
    };
    let content_of = |id: &str, from, size| Message::Content {
        id: id.to_string(),
        from,
        size,
    };
    let sequences: Vec<Vec<Vec<u8>>> = vec![
        vec![vec![]],
        vec![vec![0xff, 0xff]],
        vec![vec![0, 9, b'{']],
        vec![b"\0\x05hello".to_vec()],
        vec![frame(&hello("the-vault", 0, ""), &[])],
        vec![frame(&put("1", "../../a.md"), &[])],
        vec![frame(&put(&"1".repeat(MAX_ID_LENGTH + 1), &hash), &[])],
        vec![frame(&row(true), b"not what the hash says")],
        vec![frame(&row(true), &[])],
        // Content that does not follow on, is of another size or never ends.
        vec![
            frame(&put("1", &hash), &[]),
            frame(&content_of("1", 50, 100), &content[50..]),
        ],
        vec![
            frame(&put("1", &hash), &[]),
            frame(&content_of("1", 0, 200), &content),
        ],
        vec![
            frame(&put("1", &hash), &[]),
            frame(&content_of("1", 0, 100), &pattern(101)),
        ],
        vec![
            frame(&put("1", &hash), &[]),
            frame(&content_of("1", 0, 100), &[]),
        ],
    ];
    for (index, sequence) in sequences.into_iter().enumerate() {
        let mut channel = raw(cx, &pair).await;
        for frame in sequence {
            channel.socket.send(Frame::binary(frame)).await.unwrap();
            // Wait for the answer to a `put`, so that its content is expected.
            if index >= 9 {
                channel.receive().await.ok();
            }
        }
        while channel.receive().await.is_ok() {}
    }

    // Frames above the limit, and of another kind.
    let mut channel = raw(cx, &pair).await;
    let huge = vec![0; MAX_HEADER + CONTENT_FRAME + 100];
    channel.socket.send(Frame::binary(huge)).await.ok();
    while channel.receive().await.is_ok() {}
    let mut channel = raw(cx, &pair).await;
    channel.socket.send(Frame::text("hello")).await.unwrap();
    while channel.receive().await.is_ok() {}

    // None of it harmed another connection or wrote a file.
    assert!(pair.editor.is_open());
    pair.editor.send(Message::Ping);
    assert_eq!(
        files_in(&fs, "/owner").await,
        [PathBuf::from("/owner/a.md")]
    );
    assert!(pair.from_editor.try_recv().is_err());
}

#[gpui::test]
async fn a_path_is_handed_on_as_it_came(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let mut pair = connect(cx, &fs, &[]).await;
    fs.write(Path::new("/copy/a.md"), b"text").await.unwrap();
    for path in ["../outside.md", "/etc/passwd", "a/../../b", "", "a\0b"] {
        let error = pair
            .editor
            .fetch(path.to_string(), content_hash(b"x"), None)
            .await
            .unwrap_err();
        assert_eq!(error, TransferError::Gone);
        assert_eq!(
            pair.from_editor.next().await,
            Some(Arrived::Get(path.to_string()))
        );
        let change = put_change(path, b"text", None);
        pair.editor.put(change.clone(), 4, "/copy/a.md".into());
        assert_eq!(
            pair.from_editor.next().await,
            Some(Arrived::Put(change, b"text".to_vec()))
        );
        // By the time of the answer, what was received is removed.
        assert!(matches!(
            pair.from_owner.next().await,
            Some(Arrived::Event(LinkEvent::Result(_)))
        ));
    }
    assert_eq!(files_in(&fs, "/").await, [PathBuf::from("/copy/a.md")]);
}

/// How much faster than the real one the clock goes where a test only waits for
/// time to go by. What a call over a socket takes fits well into its deadline.
pub(crate) const FAST: u32 = 20;

/// Gives the sockets a moment of real time, and returns how far the clock is to
/// go for it. A timer of the executor would take up to 100 ms, and a sleep can
/// take many times what was asked for, on macOS above all.
pub(crate) fn real_moment(speed: u32) -> Duration {
    let started = Instant::now();
    std::thread::sleep(Duration::from_millis(2));
    started.elapsed().min(Duration::from_millis(10)) * speed
}

/// Lets sockets and tasks work until `done`.
pub(crate) async fn wait_until(cx: &TestAppContext, what: &str, done: impl FnMut() -> bool) {
    wait_at(1, cx, what, done);
}

/// [`wait_until`], with the clock going `speed` times as fast as the real one.
pub(crate) fn wait_at(speed: u32, cx: &TestAppContext, what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "waited too long: {what}"
        );
        cx.executor().advance_clock(real_moment(speed));
    }
}

/// Lets time go by, with everything that is due in it. A long time takes about
/// a second and a half.
pub(crate) async fn pass(cx: &TestAppContext, time: Duration) {
    let speed = FAST.max((time.as_secs_f32() / 1.5) as u32);
    let until = cx.executor().now() + time;
    while cx.executor().now() < until {
        cx.executor().advance_clock(real_moment(speed));
    }
}

/// Lets at least `time` go by on connections that nothing is sent over. In one
/// step, their pings would get no real time to arrive in and they would end.
pub(crate) async fn stay_idle(cx: &TestAppContext, links: &[Link], time: Duration) {
    let until = cx.executor().now() + time;
    while cx.executor().now() < until {
        let before = cx.executor().now();
        cx.executor().advance_clock(PING_EVERY);
        wait_until(cx, "both sides hear a ping or its answer", || {
            links.iter().all(|link| *lock(&link.0.last_heard) > before)
        })
        .await;
    }
}

#[gpui::test]
async fn pings_keep_an_idle_connection(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let pair = connect(cx, &fs, &[]).await;
    let links = [pair.owner.clone(), pair.editor.clone()];
    stay_idle(cx, &links, PING_EVERY * 10).await;
    assert!(links.iter().all(Link::is_open));
}

#[gpui::test]
async fn a_minute_of_silence_ends_a_connection(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let mut pair = connect(cx, &fs, &[]).await;
    let (port, mut links, _serving) = serve(
        cx,
        &pair.identity,
        pair.owner_store.clone(),
        pair.owner_side.clone(),
    );
    pair.port = port;
    // This end answers nothing after its first messages.
    let _channel = raw(cx, &pair).await;
    let link = links.next().await.unwrap();
    let heard = *lock(&link.0.last_heard);
    let passed = cx.executor().now() - heard;
    cx.executor()
        .advance_clock(SILENCE_LIMIT - passed - Duration::from_secs(5));
    assert!(link.is_open());
    cx.executor().advance_clock(Duration::from_secs(6));
    link.ended().await;
    assert!(!link.is_open());
}

#[gpui::test]
async fn one_computer_that_stops_reading_does_not_hold_up_another(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let large = pattern(20 * 1024 * 1024);
    let pair = connect(cx, &fs, &[("video.mp4", &large), ("a.md", b"text")]).await;
    let mut stuck = raw(cx, &pair).await;
    let ask = Message::Get {
        id: "1".to_string(),
        path: "video.mp4".to_string(),
        hash: content_hash(&large),
        from: 0,
    };
    stuck.send(&ask).await.unwrap();
    // The transfer to it is under way, and it reads no more.
    assert!(matches!(
        decode_frame(&stuck.receive_frame().await.unwrap())
            .unwrap()
            .0,
        Message::Content { .. }
    ));
    let received = pair
        .editor
        .fetch("a.md".to_string(), content_hash(b"text"), None)
        .await
        .unwrap();
    assert_eq!(received.size(), 4);
}

/// Pings keep the other side from hearing silence, though nothing it sends is
/// read.
#[gpui::test]
async fn a_computer_that_talks_and_never_reads_is_cut_off(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let large = pattern(20 * 1024 * 1024);
    let mut pair = connect(cx, &fs, &[("video.mp4", &large)]).await;
    let (port, mut links, _serving) = serve(
        cx,
        &pair.identity,
        pair.owner_store.clone(),
        pair.owner_side.clone(),
    );
    pair.port = port;
    let mut stuck = raw(cx, &pair).await;
    let link = links.next().await.unwrap();
    let ask = Message::Get {
        id: "1".to_string(),
        path: "video.mp4".to_string(),
        hash: content_hash(&large),
        from: 0,
    };
    stuck.send(&ask).await.unwrap();
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_secs(10));
        stuck.send(&Message::Ping).await.unwrap();
        let now = cx.executor().now();
        wait_until(cx, "the ping is heard", || *lock(&link.0.last_heard) >= now).await;
    }
    assert!(link.is_open());
    for _ in 0..8 {
        cx.executor().advance_clock(Duration::from_secs(10));
        if !link.is_open() {
            break;
        }
        stuck.send(&Message::Ping).await.ok();
        let now = cx.executor().now();
        wait_until(cx, "the ping is heard", || {
            *lock(&link.0.last_heard) >= now || !link.is_open()
        })
        .await;
    }
    assert!(!link.is_open());
}

#[gpui::test]
async fn only_so_much_can_be_asked_for_at_once(cx: &mut TestAppContext) {
    let (link, _ending) = unconnected(cx);
    let fs: Arc<dyn Fs> = link.0.store.fs.clone();
    let (handler, _arrived) = StandIn::new(&fs, "/copy", &[]);
    let handler: Arc<dyn LinkHandler> = handler;
    let ping = async || receive_message(&link, &handler, Message::Ping, &[], 20).await;

    let others = Asked::new(&link, MAX_ASKED - 3 * ASKED_OVERHEAD - 40).unwrap();
    // What is sent without being asked for doesn't count.
    for number in 0..1_000 {
        link.send(Message::CaughtUp { number });
    }
    ping().await.unwrap();
    ping().await.unwrap();
    for message in [
        Message::Ping,
        Message::Delete(DeleteChange {
            id: "1".to_string(),
            path: "a.md".to_string(),
            base_hash: content_hash(b""),
        }),
        Message::Get {
            id: "2".to_string(),
            path: "a.md".to_string(),
            hash: content_hash(b""),
            from: 0,
        },
        Message::Put(PutMessage {
            change: put_change("a.md", b"", None),
            size: 0,
        }),
    ] {
        receive_message(&link, &handler, message, &[], 20)
            .await
            .unwrap_err();
    }
    drop(others);
    ping().await.unwrap();
    // An answer that was sent no longer counts.
    link.close();
    record(cx, &link, |_| {}).await;
    assert_eq!(link.0.asked.load(Ordering::Relaxed), 0);
}

/// Otherwise a computer could fill the memory by asking for much, hanging up
/// and calling again.
#[gpui::test]
async fn nothing_of_a_connection_is_left_when_it_is_over(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let large = pattern(20 * 1024 * 1024);
    let mut pair = connect(cx, &fs, &[("video.mp4", &large)]).await;
    let (port, mut links, _serving) = serve(
        cx,
        &pair.identity,
        pair.owner_store.clone(),
        pair.owner_side.clone(),
    );
    pair.port = port;
    for _ in 0..3 {
        let mut peer = raw(cx, &pair).await;
        let link = links.next().await.unwrap();
        // It reads nothing, so what it asks for stays in the lines.
        for id in ["1", "2", "3"] {
            let ask = Message::Get {
                id: id.to_string(),
                path: "video.mp4".to_string(),
                hash: content_hash(&large),
                from: 0,
            };
            peer.send(&ask).await.unwrap();
        }
        wait_until(cx, "two wait for the first", || {
            lock(&link.0.lines).large.len() == 2
        })
        .await;
        let asked = Asked::new(&link, 20).unwrap();
        drop(peer);
        link.ended().await;
        assert!(lock(&link.0.lines).large.is_empty());
        // The answer to a change that was still being made.
        link.answer(Message::Pong, asked);
        assert!(lock(&link.0.lines).small.is_empty());
        assert_eq!(link.0.asked.load(Ordering::Relaxed), 0);
        let state = Arc::downgrade(&link.0);
        drop(link);
        wait_until(cx, "it is freed", || state.upgrade().is_none()).await;
    }
}

#[gpui::test]
async fn many_transfers_at_once_hold_little_in_memory(cx: &mut TestAppContext) {
    let (link, _ending) = unconnected(cx);
    let size = 3 * CONTENT_FRAME;
    let contents: Vec<Vec<u8>> = (0..20)
        .map(|index| {
            let mut content = pattern(size);
            content[0] = index;
            content
        })
        .collect();
    let transfers: Vec<_> = contents
        .iter()
        .enumerate()
        .map(|(id, content)| {
            let (link, hash) = (link.clone(), content_hash(content));
            cx.executor().spawn(async move {
                link.receive(id.to_string(), &hash, Some(size as u64), true, |_| None)
                    .await
            })
        })
        .collect();
    cx.run_until_parked();
    let mut most = 0;
    for from in (0..size).step_by(CONTENT_FRAME) {
        for (id, content) in contents.iter().enumerate() {
            let piece = &content[from..from + CONTENT_FRAME];
            receive_content(&link, id.to_string(), from as u64, size as u64, piece)
                .await
                .unwrap();
            most = most.max(link.0.unwritten.load(Ordering::Relaxed));
        }
    }
    assert!((1..WRITE_STEP).contains(&most), "{most}");
    for (transfer, content) in transfers.into_iter().zip(&contents) {
        let received = transfer.await.unwrap();
        let fs = &link.0.store.fs;
        assert!(fs.load_bytes(received.path()).await.unwrap() == *content);
    }
    assert_eq!(link.0.unwritten.load(Ordering::Relaxed), 0);
}

#[gpui::test]
async fn a_stop_for_an_earlier_transfer_does_not_stop_the_next(cx: &mut TestAppContext) {
    let (link, _ending) = unconnected(cx);
    let fs: Arc<dyn Fs> = link.0.store.fs.clone();
    let (handler, _arrived) = StandIn::new(&fs, "/copy", &[]);
    let handler: Arc<dyn LinkHandler> = handler;
    let content = pattern(LARGE_FILE as usize + 10);
    let size = content.len() as u64;
    let hash = content_hash(&content);
    // It crossed the last frame of the first try.
    let stop = Message::StopContent {
        id: "1".to_string(),
    };
    receive_message(&link, &handler, stop, &[], 20)
        .await
        .unwrap();
    link.wait_for_content(outgoing("1", &hash, size, io::Cursor::new(content)));
    // Has the link end also when the transfer is dropped.
    link.wait_for_content(outgoing("2", &hash, size, io::empty()));
    let sender = link.clone();
    let (sent, _) = record(cx, &link, move |message| {
        if matches!(message, Message::ContentGone { .. }) {
            sender.close();
        }
    })
    .await;
    let arrived: usize = sent.iter().map(|(_, length)| length).sum();
    assert_eq!(arrived as u64, size);
}

/// Takes calls and never says a word.
fn silent_listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}

#[gpui::test]
async fn an_address_that_says_nothing_does_not_hold_up_the_others(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let pair = connect(cx, &fs, &[]).await;
    let (_silent, silent) = silent_listener();
    let owner = SocketAddr::from(([127, 0, 0, 1], pair.port));
    let config = client_config(pair.identity.fingerprint()).unwrap();
    let executor = cx.executor();
    let dialled = before(
        CONNECT_DEADLINE,
        &executor,
        dial_sockets(vec![silent, owner], config.clone()),
    );
    let mut dialled = std::pin::pin!(dialled.fuse());
    let mut is_done = false;
    for _ in 0..2_000 {
        futures::select_biased! {
            stream = dialled => {
                stream.map(drop).unwrap();
                is_done = true;
                break;
            }
            _ = cx.executor().timer(Duration::from_millis(2)).fuse() => {}
        }
    }
    assert!(is_done);
    assert!(dial_sockets(Vec::new(), config).await.is_err());
}

#[gpui::test]
async fn nudges_while_a_dial_fails_make_one_more(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let dyn_fs: Arc<dyn Fs> = fs.clone();
    let (listener, address) = silent_listener();
    listener.set_nonblocking(true).unwrap();
    let mut calls = Vec::new();
    let mut count = || {
        while let Ok((call, _)) = listener.accept() {
            calls.push(call);
        }
        calls.len()
    };
    let (handler, _arrived) = StandIn::new(&dyn_fs, "/copy", &[]);
    let (side, mut told) = FollowingStandIn::new(standing("the-vault"), handler);
    let follow = follow_owner(
        contact(&Identity::generate().unwrap(), address.port()),
        Secret::new_device_secret(),
        PartialStore::new(dyn_fs, Path::new("/copy"), "This computer"),
        side.clone(),
        cx.executor(),
    );
    let dials = || side.dials.load(Ordering::Relaxed);
    // Goes to the moment the dial gives up, and not past the pause after it,
    // however long the test has waited for the call.
    let mut give_up = || {
        for _ in 0..1_000 {
            cx.run_until_parked();
            if let Ok(Told::NotConnected(_, pause)) = told.try_recv() {
                return pause;
            }
            cx.executor().advance_clock(CONNECT_DEADLINE / 200);
        }
        panic!("the dial doesn't give up");
    };
    wait_until(cx, "it calls", || count() == 1).await;
    for _ in 0..10 {
        follow.nudge();
    }
    assert_eq!(give_up(), FIRST_PAUSE);
    cx.run_until_parked();
    assert_eq!(dials(), 2, "it calls again without a pause");
    wait_until(cx, "the call arrives", || count() == 2).await;
    let pause = give_up();
    cx.run_until_parked();
    assert_eq!(dials(), 2, "and then waits");
    assert_eq!(count(), 2);
    cx.executor().advance_clock(pause);
    wait_until(cx, "the pause is over", || count() == 3).await;
    assert_eq!(dials(), 3);
}

#[gpui::test]
async fn only_the_owners_word_means_forgotten(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let identity = Identity::generate().unwrap();
    let config = identity.server_config().unwrap();
    for says_so in [false, true] {
        let listener = Async::new(TcpListener::bind("127.0.0.1:0").unwrap()).unwrap();
        let port = listener.get_ref().local_addr().unwrap().port();
        let config = config.clone();
        let _serving = cx.executor().spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut channel = Channel::accept(socket, config).await.unwrap();
            channel.receive_first().await.unwrap();
            channel.proven();
            let welcome = Welcome {
                epoch: 1,
                name: "home-server".to_string(),
                addresses: Vec::new(),
                head: 0,
                continues: true,
            };
            channel.send(&Message::Welcome(welcome)).await.unwrap();
            assert_eq!(channel.receive().await.unwrap(), Message::ForgetMe);
            channel
                .send(&Message::CaughtUp { number: 0 })
                .await
                .unwrap();
            if says_so {
                channel.send(&Message::Forgotten).await.unwrap();
            }
        });
        let forgotten = ask_to_be_forgotten(
            &contact(&identity, port),
            &Secret::new_device_secret(),
            "the-vault".to_string(),
            &cx.executor(),
        )
        .await;
        assert_eq!(forgotten.is_ok(), says_so, "{forgotten:?}");
    }
}

#[test]
fn only_private_networks_may_call_unless_an_address_was_chosen() {
    for (address, is_private) in [
        ("127.0.0.1", true),
        ("10.0.0.1", true),
        ("172.15.255.255", false),
        ("172.16.0.1", true),
        ("172.31.255.255", true),
        ("172.32.0.1", false),
        ("192.168.1.1", true),
        ("192.169.0.1", false),
        ("169.254.10.1", true),
        ("100.63.255.255", false),
        ("100.64.0.1", true),
        ("100.127.255.255", true),
        ("100.128.0.1", false),
        ("192.0.2.10", false),
        ("198.51.100.1", false),
        ("0.0.0.0", false),
        ("::1", true),
        ("fc00::1", true),
        ("fdff::1", true),
        ("fe80::1", true),
        ("febf::1", true),
        ("fec0::1", false),
        ("2001:db8::1", false),
        // IPv4 as a listener on IPv6 sees it.
        ("::ffff:192.168.1.1", true),
        ("::ffff:192.0.2.10", false),
    ] {
        let address: IpAddr = address.parse().unwrap();
        assert_eq!(may_call(DEFAULT_BIND, address), is_private, "{address}");
        for chosen in ["::", "192.0.2.1"] {
            assert!(may_call(chosen, address), "{address}");
        }
    }
}

fn no_answer(port: u16) -> LinkError {
    LinkError::NoAnswer {
        owner: "home-server".to_string(),
        port,
    }
}

/// A firewall that drops calls looks like this one: nothing ever comes back.
#[gpui::test]
async fn an_owner_that_stays_silent_is_told_from_one_that_is_not_found(cx: &mut TestAppContext) {
    allow_sockets(cx);
    let identity = Identity::generate().unwrap();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let result = Rc::new(RefCell::new(None));
    let executor = cx.executor();
    let _dialling = cx.foreground_executor().spawn({
        let (result, contact) = (result.clone(), contact(&identity, port));
        async move { *result.borrow_mut() = Some(dial(&contact, &executor).await.map(drop)) }
    });
    wait_at(FAST, cx, "the call is given up", || {
        result.borrow().is_some()
    });
    assert_eq!(result.take(), Some(Err(no_answer(port))));

    let nowhere = OwnerContact {
        addresses: Vec::new(),
        ..contact(&identity, port)
    };
    let error = dial(&nowhere, &cx.executor()).await.map(drop);
    let not_found = LinkError::NotFound("home-server".to_string());
    assert_eq!(error, Err(not_found));
}

#[gpui::test]
async fn nobody_answering_is_tried_again_after_a_growing_pause(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let dyn_fs: Arc<dyn Fs> = fs.clone();
    let identity = Identity::generate().unwrap();
    // Nothing listens there, and no other test is given it. One that is taken
    // without listening refuses a call on Linux, but lets it hang on macOS.
    let port = 1;
    let (handler, _arrived) = StandIn::new(&dyn_fs, "/copy", &[]);
    let (side, mut told) = FollowingStandIn::new(standing("the-vault"), handler);
    let follow = follow_owner(
        contact(&identity, port),
        Secret::new_device_secret(),
        PartialStore::new(dyn_fs, Path::new("/copy"), "This computer"),
        side,
        cx.executor(),
    );
    for expected in [1, 2, 4, 8, 16, 32, 60, 60] {
        let (error, pause) = next_failure(&mut told).await;
        assert_eq!(error, no_answer(port));
        assert_eq!(pause, Duration::from_secs(expected));
        cx.executor().advance_clock(pause);
    }
    // A nudge does not wait for the pause.
    next_failure(&mut told).await;
    let before = cx.executor().now();
    follow.nudge();
    next_failure(&mut told).await;
    assert!(cx.executor().now() - before < Duration::from_secs(30));

    follow.add_address("vpn.example".to_string());
    let Some(Told::Contact(contact)) = told.next().await else {
        panic!("the address was not kept");
    };
    assert_eq!(contact.added, ["vpn.example"]);
}

/// The whole of 127.0.0.0/8 is this computer on Linux only, and all addresses
/// of an owner share one port.
#[cfg(target_os = "linux")]
#[gpui::test]
async fn an_address_that_stops_answering_is_replaced_by_another(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let pair = connect(cx, &fs, &[]).await;
    let dyn_fs: Arc<dyn Fs> = fs.clone();

    // The owner answers on 127.0.0.1, and through this on 127.0.0.2.
    let detour = TcpListener::bind(("127.0.0.2", pair.port)).unwrap();
    let owner = pair.port;
    let detour_socket = detour.try_clone().unwrap();
    let passing = std::thread::spawn(move || {
        let (mut caller, _) = detour_socket.accept().unwrap();
        let mut target = TcpStream::connect(("127.0.0.1", owner)).unwrap();
        let ends = [caller.try_clone().unwrap(), target.try_clone().unwrap()];
        let (mut back_from, mut back_to) =
            (target.try_clone().unwrap(), caller.try_clone().unwrap());
        std::thread::spawn(move || io::copy(&mut caller, &mut target).ok());
        std::thread::spawn(move || io::copy(&mut back_from, &mut back_to).ok());
        ends
    });

    let mut contact = contact(&pair.identity, pair.port);
    contact.addresses = vec!["127.0.0.2".to_string()];
    let (handler, _arrived) = StandIn::new(&dyn_fs, "/second", &[]);
    let (side, mut told) = FollowingStandIn::new(standing("the-vault"), handler);
    let follow = follow_owner(
        contact,
        Secret::new_device_secret(),
        PartialStore::new(dyn_fs, Path::new("/second"), "This computer"),
        side,
        cx.executor(),
    );
    let Some(Told::Contact(contact)) = told.next().await else {
        panic!("the owner's addresses were not taken");
    };
    assert_eq!(contact.addresses, ["127.0.0.2", "127.0.0.1"]);
    let (_, link) = next_link(&mut told).await;

    drop(detour);
    for end in passing.join().unwrap() {
        end.shutdown(std::net::Shutdown::Both).unwrap();
    }
    link.ended().await;
    follow.nudge();
    let (_, link) = next_link(&mut told).await;
    assert!(link.is_open());
}

/// Answers every call with `moved`.
fn send_away(cx: &TestAppContext, identity: &Identity, moved: Moved) -> (u16, Task<()>) {
    let config = identity.server_config().unwrap();
    let listener = Async::new(TcpListener::bind("127.0.0.1:0").unwrap()).unwrap();
    let port = listener.get_ref().local_addr().unwrap().port();
    let task = cx.executor().spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let Ok(mut channel) = Channel::accept(socket, config.clone()).await else {
                continue;
            };
            if channel.receive_first().await.is_ok() {
                channel.proven();
                channel.send(&Message::Moved(moved.clone())).await.ok();
                channel.receive().await.ok();
            }
        }
    });
    (port, task)
}

#[gpui::test]
async fn only_the_pinned_owner_says_where_the_vault_went(cx: &mut TestAppContext) {
    let fs = allow_sockets(cx);
    let pair = connect(cx, &fs, &[]).await;
    let dyn_fs: Arc<dyn Fs> = fs.clone();
    let former = Identity::generate().unwrap();
    // Says so to whoever calls, at the address of the owner that is pinned.
    let moved = |epoch| Moved {
        epoch,
        owner: contact(&pair.identity, pair.port),
    };
    let stranger = Identity::generate().unwrap();
    for (answers, epoch, is_believed) in [
        (&stranger, 2, false),
        // A former owner of long ago, or one that was restored.
        (&former, 1, false),
        (&former, 2, true),
    ] {
        let (port, _task) = send_away(cx, answers, moved(epoch));
        let (handler, _arrived) = StandIn::new(&dyn_fs, "/third", &[]);
        let (side, mut told) = FollowingStandIn::new(standing("the-vault"), handler);
        let _follow = follow_owner(
            contact(&former, port),
            Secret::new_device_secret(),
            PartialStore::new(dyn_fs.clone(), Path::new("/third"), "This computer"),
            side,
            cx.executor(),
        );
        if is_believed {
            let Some(Told::Moved(heard)) = told.next().await else {
                panic!("the pinned owner wasn't believed");
            };
            assert_eq!(heard, moved(epoch));
            next_link(&mut told).await;
        } else {
            for _ in 0..3 {
                match told.next().await.unwrap() {
                    Told::NotConnected(_, pause) => cx.executor().advance_clock(pause),
                    _ => panic!("it was believed"),
                }
            }
        }
    }
}
