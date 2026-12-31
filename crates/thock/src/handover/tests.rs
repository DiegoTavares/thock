//! Two computers, each with an app, a keychain and a disk of its own, that hand
//! a vault over a loopback socket. A stub stands in for the Plus server.

use super::*;
use crate::agent_credential::tests::plus_credential;
use crate::bridge_service::{BridgeService, BridgeState, CLIENTS_PATH};
use crate::computer_link::tests::{FAST, real_moment};
use crate::computer_service::tests::TestKeychain;
use crate::computer_service::{COMPUTERS_FILE, ListenerState};
use crate::editor_sync::EditorSync;
use crate::owner_sync::tests::init_test;
use crate::vault_role::VaultRole;
use crate::vault_sync::tests::{KEY, StubServer, stub_http, write_json};
use fs::FakeFs;
use gpui::TestAppContext;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use thock_sync_core::travels;

const HOME: &str = "home-server";
const LAPTOP: &str = "work-laptop";
const NOTE: &str = "daily/2026-12-30.md";
const GOOGLE: &str = "https://thock.local/google";
const READWISE: &str = "https://readwise.io";

/// A computer that may be off.
struct Computer<'a> {
    cx: &'a mut TestAppContext,
    name: &'static str,
    fs: Arc<dyn Fs>,
    /// The same, unless it is the real one.
    fake: Option<Arc<FakeFs>>,
    root: PathBuf,
    app: Option<RunningApp>,
    _folder: tempfile::TempDir,
}

/// What runs on it.
struct RunningApp {
    project: Entity<Project>,
    service: Entity<ComputerService>,
    phone: Entity<VaultSyncService>,
}

type Server = Arc<Mutex<StubServer>>;

/// A port that stays free while its computer is off. The system gives those from
/// 32768 on to any socket that asks for none, and tests that run at the same
/// time in other processes take theirs from other numbers.
fn free_port() -> u16 {
    static TAKEN: AtomicU32 = AtomicU32::new(0);
    const PORTS_EACH: u32 = 8;
    std::iter::repeat_with(|| std::process::id() * PORTS_EACH + TAKEN.fetch_add(1, SeqCst))
        .map(|number| 10_000 + (number % 22_768) as u16)
        .take(100)
        .find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .expect("a port is free")
}

impl<'a> Computer<'a> {
    async fn new(cx: &'a mut TestAppContext, name: &'static str, server: &Server) -> Self {
        init_test(cx);
        cx.update(|cx| cx.set_http_client(stub_http(server.clone())));
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let fs = FakeFs::new(cx.executor());
        fs.create_dir(&root).await.unwrap();
        Self {
            cx,
            name,
            fs: fs.clone(),
            fake: Some(fs),
            root,
            app: None,
            _folder: folder,
        }
    }

    /// Keeps its files in a folder of the real disk.
    fn on_disk(mut self) -> Self {
        self.fs = fs::RealFs::new(None, self.cx.executor());
        self.fake = None;
        self
    }

    /// Makes the empty folder a vault with an owner's part in the keychain.
    async fn with_vault(self) -> Self {
        self.write(".thock/config.toml", "schema = 1\n").await;
        self.write(NOTE, "# Day\n\n## Capture\n\none\n").await;
        self.write("old.md", "old\n").await;
        self.listen_on_free_port().await;
        self
    }

    async fn with_plus(self, server: &Server) -> Self {
        server.lock().unwrap().agents.account = Some(content_hash(plus_credential().as_bytes()));
        server.lock().unwrap().phone_paired = true;
        for (url, secret) in [
            (plus::kept_secret().url, plus_credential()),
            (vault_sync::kept_secret().url, hex::encode(KEY)),
            (GOOGLE.to_string(), "a refresh token".to_string()),
            (READWISE.to_string(), "a token".to_string()),
        ] {
            self.keep(&url, &secret).await;
        }
        self
    }

    async fn listen_on_free_port(&self) {
        let list = format!("port = {}\nbind = \"127.0.0.1\"\n", free_port());
        self.write(COMPUTERS_FILE, &list).await;
    }

    async fn keep(&self, url: &str, secret: &str) {
        let provider = self.cx.read(|cx| zed_credentials_provider::global(cx));
        let cx = self.cx.to_async();
        provider
            .write_credentials(url, "", secret.as_bytes(), &cx)
            .await
            .unwrap();
    }

    async fn kept(&self, url: &str) -> Option<String> {
        let provider = self.cx.read(|cx| zed_credentials_provider::global(cx));
        let cx = self.cx.to_async();
        let kept = provider.read_credentials(url, &cx).await.unwrap();
        kept.map(|(_, secret)| String::from_utf8(secret).unwrap())
    }

    fn keychain(&self) -> Vec<String> {
        self.cx.read(|cx| cx.global::<TestKeychain>().0.entries())
    }

    async fn start(&mut self) {
        if self.fake.is_some() {
            // `Vault::detect` looks at the disk.
            std::fs::create_dir_all(self.root.join(".thock")).unwrap();
            std::fs::write(self.root.join(".thock/config.toml"), "schema = 1\n").unwrap();
        }
        self.app = Some(self.open_window().await);
    }

    /// One more window on the vault, of the same app.
    async fn open_window(&mut self) -> RunningApp {
        let cx = &mut *self.cx;
        let project = Project::test(self.fs.clone(), [self.root.as_path()], cx).await;
        cx.update(|cx| vault_role::attach(&project, cx));
        cx.update(|cx| vault_role::reload(&project, cx)).await;
        let service = cx
            .update(|cx| ComputerService::attach_for_test_as(self.name, &self.root, &project, cx));
        cx.update(|cx| {
            owner_sync::attach(&project, &service, cx);
            editor_sync::attach(&project, &service, cx);
            attach(&project, &service, cx);
        });
        let phone = crate::vault_sync::tests::attach_for_test(&project, cx);
        RunningApp {
            project,
            service,
            phone,
        }
    }

    fn close_window(&mut self, app: RunningApp) {
        let id = app.project.entity_id();
        drop(app);
        self.cx.update(|cx| {
            detach(id, cx);
            owner_sync::detach(id, cx);
            editor_sync::detach(id, cx);
            crate::vault_sync::tests::detach_for_test(id, cx);
            computer_service::close_for_test(id, cx);
            vault_role::detach_for_test(id, cx);
        });
    }

    /// Ends the app, with nothing of it left running.
    async fn quit(&mut self) {
        // What was halted holds on to it.
        if let Some(editor) = self.editor() {
            editor.read_with(self.cx, |editor, _| editor.hang_up_for_test());
        }
        let app = self.app.take().expect("it isn't running");
        let weak = app.project.downgrade();
        self.close_window(app);
        self.cx.update(|cx| {
            // A new process knows nothing.
            cx.set_global(SteppedDown::default());
            editor_sync::forget_all_for_test(cx);
            if cx.has_global::<HaltAt>() {
                cx.remove_global::<HaltAt>();
            }
        });
        self.cx.run_until_parked();
        for _ in 0..3 {
            // What a cancelled task held is let go in the next update.
            self.cx.update(|_| {});
            self.cx.run_until_parked();
        }
        weak.assert_released();
    }

    fn halt_at(&mut self, point: Point) -> Rc<Cell<bool>> {
        let is_reached = Rc::new(Cell::new(false));
        self.cx.update(|cx| {
            cx.set_global(HaltAt {
                point,
                is_reached: is_reached.clone(),
                goes_on: false,
            })
        });
        is_reached
    }

    /// Lets what was halted go on.
    fn let_go(&mut self) {
        self.cx
            .update(|cx| cx.global_mut::<HaltAt>().goes_on = true);
    }

    /// Reading `url` from the keychain finds nothing, as when a Mac's question
    /// is dismissed.
    fn hide(&self, url: &str) {
        self.cx.read(|cx| cx.global::<TestKeychain>().0.hide(url));
    }

    fn show(&self, url: &str) {
        self.cx.read(|cx| cx.global::<TestKeychain>().0.show(url));
    }

    /// What is kept of a vault that is being taken.
    fn pending_entry(&self) -> Option<String> {
        let mut entries = self.keychain().into_iter();
        entries.find(|entry| entry.contains("/handover/"))
    }

    fn has_history_paused(&self) -> bool {
        self.cx.read(|cx| history::is_paused(&self.root, cx))
    }

    fn app(&self) -> &RunningApp {
        self.app.as_ref().expect("it isn't running")
    }

    async fn write(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        self.fs.create_dir(path.parent().unwrap()).await.unwrap();
        self.fs.write(&path, text.as_bytes()).await.unwrap();
    }

    async fn add_line(&self, path: &str, line: &str) {
        let text = self.text(path).unwrap_or_default();
        self.write(path, &format!("{text}{line}\n")).await;
    }

    async fn delete(&self, path: &str) {
        self.fs
            .remove_file(&self.root.join(path), fs::RemoveOptions::default())
            .await
            .unwrap();
    }

    fn text(&self, path: &str) -> Option<String> {
        let path = self.root.join(path);
        let bytes = match &self.fake {
            Some(fake) => fake.read_file_sync(path).ok()?,
            None => std::fs::read(path).ok()?,
        };
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn files(&self) -> BTreeMap<String, String> {
        let files = match &self.fake {
            Some(fake) => fake.files(),
            None => walkdir(&self.root),
        };
        files
            .into_iter()
            .filter_map(|path| {
                let path = path.strip_prefix(&self.root).ok()?.to_str()?.to_string();
                let text = self.text(&path)?;
                travels(&path).then_some((path, text))
            })
            .collect()
    }

    fn role(&self) -> Option<VaultRole> {
        let project = &self.app().project;
        self.cx.read(|cx| vault_role::vault_role(project, cx))
    }

    fn does_the_jobs(&self) -> bool {
        let Some(RunningApp { project, .. }) = &self.app else {
            return false;
        };
        self.cx.read(|cx| vault_role::runs_here(project, cx))
    }

    fn is_copy_of(&self, owner: &str) -> bool {
        self.role()
            == Some(VaultRole::Editor {
                owner: owner.to_string().into(),
            })
    }

    fn editor(&self) -> Option<Entity<EditorSync>> {
        let project = &self.app().project;
        self.cx.read(|cx| editor_sync::for_project(project, cx))
    }

    /// An owner that was started again has read who edits its vault. The other
    /// computer doesn't show that: its old connection can look open for a while.
    fn lists(&self, name: &str) -> bool {
        let config = self
            .app()
            .service
            .read_with(self.cx, |service, _| service.config());
        config.is_some_and(|config| {
            config
                .computers
                .iter()
                .any(|computer| computer.name == name)
        })
    }

    fn is_settled(&self) -> bool {
        self.editor().is_some_and(|editor| {
            editor.read_with(self.cx, |editor, _| editor.settled_link().is_some())
        })
    }

    fn handover(&self) -> Entity<Handover> {
        let project = &self.app().project;
        self.cx.read(|cx| for_project(project, cx)).unwrap()
    }

    fn status(&self) -> Option<Status> {
        let handover = self.handover();
        handover.read_with(self.cx, |handover, _| handover.status().cloned())
    }

    fn failure(&self) -> Option<String> {
        match self.status() {
            Some(Status::Failed(sentence)) => Some(sentence.to_string()),
            _ => None,
        }
    }

    fn begin(&mut self, target: Target, keeps_agent: bool) -> Result<()> {
        let handover = self.handover();
        handover.update(self.cx, |handover, cx| {
            handover.begin(target, keeps_agent, cx)
        })
    }

    fn move_to(&mut self, name: &str) {
        self.begin(Target::Computer(name.to_string()), true)
            .unwrap();
    }

    async fn new_link(&mut self) -> ComputerInvite {
        let service = self.app().service.clone();
        let link = service.update(self.cx, |service, cx| service.begin_link(cx));
        link.await.unwrap()
    }

    async fn join(&mut self, owner: &mut Computer<'_>) {
        let invite = owner.new_link().await;
        let (fs, root) = (self.fs.clone(), self.root.clone());
        let name = self.name.to_string();
        self.cx
            .update(|cx| editor_sync::join(invite, root, name, fs, cx))
            .await
            .unwrap();
        self.listen_on_free_port().await;
        self.start().await;
    }

    /// The server its agents call.
    fn serve_agents(&mut self) -> Entity<BridgeService> {
        let project = self.app().project.clone();
        self.cx.new(|cx| BridgeService::new(project, cx))
    }
}

fn walkdir(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .flat_map(|entry| match entry.path() {
            path if path.is_dir() => walkdir(&path),
            path => vec![path],
        })
        .collect()
}

/// Waits for `done`, with the clock of both going faster than the real one.
async fn eventually(
    what: &str,
    computers: &[&Computer<'_>],
    mut done: impl FnMut(&[&Computer<'_>]) -> bool,
) {
    let started = std::time::Instant::now();
    let executor = computers[0].cx.executor();
    let began = executor.now();
    let mut rounds = 0;
    let round = Duration::from_millis(40);
    let mut due = Duration::ZERO;
    while !done(computers) {
        let owners = computers.iter().filter(|computer| computer.does_the_jobs());
        assert!(owners.count() <= 1, "two computers do the owner's jobs");
        rounds += 1;
        if started.elapsed() > Duration::from_secs(30) {
            eprintln!("{rounds} rounds, {:?} went by", executor.now() - began);
            for computer in computers.iter().filter(|computer| computer.app.is_some()) {
                let service = &computer.app().service;
                eprintln!(
                    "{:?}, {:?}, {}",
                    service.read_with(computer.cx, |service, _| service.listener_state().clone()),
                    computer.editor().map(|editor| {
                        editor.read_with(computer.cx, |editor, _| editor.status(chrono::Utc::now()))
                    }),
                    computer.text(COMPUTERS_FILE).unwrap_or_default(),
                );
                eprintln!(
                    "{}: {:?}, {:?}, {:?}, {:#?}",
                    computer.name,
                    computer
                        .app()
                        .phone
                        .read_with(computer.cx, |phone, _| phone.status().clone()),
                    computer.role(),
                    computer.status(),
                    computer.files()
                );
            }
            panic!("waited too long: {what}");
        }
        // What comes over the sockets takes real time.
        while due < round {
            due += real_moment(FAST);
        }
        due -= round;
        executor.advance_clock(round);
    }
}

/// An owner and a computer that edits a copy of its vault, in step.
async fn pair<'a>(
    home: &'a mut TestAppContext,
    laptop: &'a mut TestAppContext,
    server: &Server,
) -> (Computer<'a>, Computer<'a>) {
    let mut home = Computer::new(home, HOME, server)
        .await
        .with_vault()
        .await
        .with_plus(server)
        .await;
    home.start().await;
    let mut laptop = Computer::new(laptop, LAPTOP, server).await;
    laptop.join(&mut home).await;
    eventually("both are in step", &[&home, &laptop], |both| {
        both[1].is_settled() && both[0].files() == both[1].files()
    })
    .await;
    // Joining brings nothing of the owner's part, for any app that looks there.
    for url in own_urls() {
        assert_eq!(laptop.kept(&url).await, None, "{url}");
    }
    (home, laptop)
}

/// Waits until `new` owns the vault and the former owner follows it.
async fn moved(former: &Computer<'_>, new: &Computer<'_>) {
    eventually("the vault has moved", &[former, new], |both| {
        let [former, new] = both else { unreachable!() };
        former.is_copy_of(new.name)
            && new.does_the_jobs()
            && former.is_settled()
            && former.files() == new.files()
    })
    .await;
}

async fn some_time(computers: &[&Computer<'_>], rounds: usize) {
    let mut left = rounds;
    eventually("some time goes by", computers, |_| {
        left = left.saturating_sub(1);
        left == 0
    })
    .await;
}

/// The credential in the keychain is the one the server takes, and not the one
/// from before the move.
async fn has_the_new_credential(owner: &Computer<'_>, server: &Server) {
    let kept = owner.kept(&plus::kept_secret().url).await.unwrap();
    assert_ne!(kept, plus_credential());
    assert_eq!(
        server.lock().unwrap().agents.account,
        Some(content_hash(kept.as_bytes()))
    );
}

fn is_unrotated(server: &Server) -> bool {
    server.lock().unwrap().agents.account == Some(content_hash(plus_credential().as_bytes()))
}

fn phone_writes(server: &Server, id: &str, line: &str) {
    let write = write_json(id, NOTE, "Capture", line);
    server.lock().unwrap().queue_write(NOTE, id, &write);
}

// --- the whole of it ---

#[gpui::test]
async fn a_vault_moves_with_a_phone_writing_throughout(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    phone_writes(&server, "w1", "- before");
    home.move_to(LAPTOP);
    let mut count = 0;
    eventually("the vault has moved", &[&home, &laptop], |both| {
        count += 1;
        if count % 20 == 0 && count <= 100 {
            phone_writes(
                &server,
                &format!("during-{count}"),
                &format!("- during {count}"),
            );
        }
        both[0].is_copy_of(LAPTOP) && both[1].does_the_jobs() && count > 100
    })
    .await;
    phone_writes(&server, "w9", "- after");
    eventually("every line arrives", &[&home, &laptop], |both| {
        let text = both[1].text(NOTE).unwrap();
        let has_all = ["- before", "- during 20", "- during 100", "- after"]
            .iter()
            .all(|line| text.contains(line));
        has_all
            && both[0].text(NOTE) == both[1].text(NOTE)
            && server.lock().unwrap().plaintext(NOTE).as_ref() == Some(&text)
    })
    .await;
    let text = laptop.text(NOTE).unwrap();
    for line in ["- before", "- during 60", "- after"] {
        assert_eq!(text.matches(line).count(), 1, "{text}");
    }
    assert_eq!(home.status(), Some(Status::Moved { to: LAPTOP.into() }));
}

/// What each side does next can't be taken back, so a power cut must not lose
/// what it goes on from.
#[gpui::test]
async fn what_a_move_goes_on_from_is_on_the_disk(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    home.write(CLIENTS_PATH, &an_agent(true)).await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    let synced = |computer: &Computer<'_>, path: &str| {
        let path = computer.root.join(path);
        let paths = computer.fake.as_ref().unwrap().synced_paths();
        let found = paths.iter().position(|synced| *synced == path);
        found.unwrap_or_else(|| panic!("{} may be lost", path.display()))
    };
    let offer = synced(&home, OFFER_FILE);
    for name in OFFERED {
        assert!(synced(&home, &format!("{OFFER_FOLDER}/{name}")) < offer);
    }
    assert!(offer < synced(&home, STATE_FILE));
    let taking = synced(&laptop, taking::TAKING_FILE);
    for name in [INDEX, CHANGES, APPLIED, COMPUTERS, OWNER_STATE] {
        assert!(synced(&laptop, &format!(".thock/sync/taking/{name}")) < taking);
    }
    let record = synced(&laptop, crate::owner_sync::INDEX_FILE);
    // It was written before too, for as long as this was a copy.
    let paths = laptop.fake.as_ref().unwrap().synced_paths();
    let state = laptop.root.join(STATE_FILE);
    let role = paths.iter().skip(taking).position(|path| *path == state);
    let role = taking + role.expect("the role is on the disk");
    assert!(taking < record && record < role);
    // The role is what lets the agents' server start.
    // The mark of a copy comes before the role is given up, and is gone from the
    // disk after it is taken.
    assert!(offer < synced(&home, vault_role::COPY_FILE));
    assert!(synced(&home, vault_role::COPY_FILE) < synced(&home, STATE_FILE));
    let mark = laptop.root.join(vault_role::COPY_FILE);
    assert!(paths.iter().skip(role).any(|path| *path == mark));
    assert_eq!(laptop.text(vault_role::COPY_FILE), None);
    let clients = laptop.root.join(CLIENTS_PATH);
    let unmarked = paths.iter().skip(taking).position(|path| *path == clients);
    assert!(taking + unmarked.expect("the mark is gone from the disk") < role);
    assert_eq!(laptop.text(CLIENTS_PATH), Some(an_agent(false)));
}

// --- a stop after each stage ---

/// Ends the app on one of the two at `point`, changes notes on the former owner
/// before and after that, and starts it again.
async fn stopped_at(point: Point, home: &mut TestAppContext, laptop: &mut TestAppContext) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let is_on_laptop = matches!(
        point,
        Point::TakingWritten | Point::Rotated | Point::KeysKept | Point::RoleTaken
    );
    let is_offered = !matches!(point, Point::FilesSent | Point::Stopped);
    let is_reached = match is_on_laptop {
        true => laptop.halt_at(point),
        false => home.halt_at(point),
    };
    home.move_to(LAPTOP);
    eventually("the point is reached", &[&home, &laptop], |_| {
        is_reached.get()
    })
    .await;

    home.add_line(NOTE, "saved during the move").await;
    home.write("new.md", "made during the move\n").await;
    home.delete("old.md").await;
    eventually("some time goes by", &[&home, &laptop], {
        let mut rounds = 0;
        move |_| {
            rounds += 1;
            rounds > 30
        }
    })
    .await;
    match is_on_laptop {
        true => laptop.quit().await,
        false => home.quit().await,
    }
    home.add_line("later.md", "made while it was off").await;
    match is_on_laptop {
        true => laptop.start().await,
        false => home.start().await,
    }
    if !is_offered {
        eventually("both are in step", &[&home, &laptop], |both| {
            both[0].does_the_jobs()
                && both[0].lists(LAPTOP)
                && both[1].is_settled()
                && both[0].files() == both[1].files()
        })
        .await;
        assert!(laptop.is_copy_of(HOME));
        assert!(!home.keychain().is_empty());
        home.move_to(LAPTOP);
    }
    if point == Point::OfferWritten {
        // What was offered is not what is there any more, so it isn't taken.
        eventually("the offer is declined", &[&home, &laptop], |both| {
            both[0].failure().is_some()
        })
        .await;
        assert!(home.does_the_jobs() && laptop.is_copy_of(HOME));
        home.move_to(LAPTOP);
    }
    if point == Point::OfferSent {
        taken_or_moved_again(&mut home, &laptop).await;
    }
    moved(&home, &laptop).await;

    let files = laptop.files();
    assert!(files[NOTE].contains("saved during the move"), "{files:#?}");
    assert_eq!(files["new.md"], "made during the move\n");
    assert_eq!(files["later.md"], "made while it was off\n");
    assert!(!files.contains_key("old.md"), "{files:#?}");
    assert_eq!(files.len(), 4, "{files:#?}");
    assert_has_no_owners_part(&home).await;

    phone_writes(&server, "w1", "- after");
    eventually("the phone's line arrives", &[&home, &laptop], |both| {
        both.iter()
            .all(|computer| computer.text(NOTE).unwrap().contains("- after"))
    })
    .await;
}

/// After a stop, the offer that was sent is made again, and what was saved since
/// then goes to the other computer too. If that is there first, the offer is
/// about older files and is declined, and the person moves the vault again.
async fn taken_or_moved_again(home: &mut Computer<'_>, laptop: &Computer<'_>) {
    eventually("the offer is answered", &[home, laptop], |both| {
        both[0].failure().is_some() || both[0].is_copy_of(LAPTOP)
    })
    .await;
    if let Some(failure) = home.failure() {
        assert_eq!(
            failure,
            "work-laptop didn't have every file yet. Move the vault again."
        );
        assert!(home.does_the_jobs() && laptop.is_copy_of(HOME));
        home.move_to(LAPTOP);
    }
}

async fn assert_has_no_owners_part(computer: &Computer<'_>) {
    for url in own_urls() {
        assert_eq!(computer.kept(&url).await, None, "{url}");
    }
    let is_others = |entry: &String| {
        moving::is_called_url(entry) || entry.contains("waiting") || entry.contains("/handover/")
    };
    assert!(
        !computer.keychain().iter().any(is_others),
        "{:?}",
        computer.keychain()
    );
    for file in [OFFER_FILE, taking::TAKING_FILE] {
        assert_eq!(computer.text(file), None);
    }
}

macro_rules! stops {
    ($($name:ident: $point:ident,)*) => {
        $(#[gpui::test]
        async fn $name(home: &mut TestAppContext, laptop: &mut TestAppContext) {
            stopped_at(Point::$point, home, laptop).await;
        })*
    };
}

stops! {
    a_stop_after_the_files_ends_with_one_owner: FilesSent,
    a_stop_after_the_jobs_stopped_ends_with_one_owner: Stopped,
    a_stop_before_the_offer_is_sent_ends_with_one_owner: OfferWritten,
    a_stop_after_the_offer_is_sent_ends_with_one_owner: OfferSent,
    a_stop_before_stepping_down_ends_with_one_owner: Answered,
    a_stop_while_stepping_down_ends_with_one_owner: RoleGivenUp,
    a_stop_before_the_rotation_ends_with_one_owner: TakingWritten,
    a_stop_after_the_rotation_ends_with_one_owner: Rotated,
    a_stop_before_the_role_is_taken_ends_with_one_owner: KeysKept,
    a_stop_before_the_answer_ends_with_one_owner: RoleTaken,
}

#[gpui::test]
async fn a_lost_answer_to_the_rotation_does_no_harm(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let is_offered = home.halt_at(Point::OfferWritten);
    home.move_to(LAPTOP);
    eventually("it is offered", &[&home, &laptop], |_| is_offered.get()).await;
    // The first is to the question whether the offered one is accepted.
    server.lock().unwrap().agents.lost_rotations = 1;
    let is_written = laptop.halt_at(Point::TakingWritten);
    home.quit().await;
    home.start().await;
    eventually("it is written down", &[&home, &laptop], |_| {
        is_written.get()
    })
    .await;
    assert_eq!(server.lock().unwrap().agents.lost_rotations, 0);
    assert!(is_unrotated(&server));
    server.lock().unwrap().agents.lost_rotations = 1;
    laptop.let_go();
    moved(&home, &laptop).await;
    assert_eq!(server.lock().unwrap().agents.lost_rotations, 0);
    let kept = laptop.kept(&plus::kept_secret().url).await.unwrap();
    assert_eq!(
        server.lock().unwrap().agents.account,
        Some(content_hash(kept.as_bytes()))
    );
}

/// The new owner took the vault, its answer got lost, and the former owner was
/// worked on for a day before it could ask.
#[gpui::test]
async fn a_lost_answer_and_a_day_of_edits_lose_nothing(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
    tablet: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let mut third = Computer::new(tablet, "attic-pc", &server).await;
    third.join(&mut home).await;
    eventually("all are in step", &[&home, &laptop, &third], |all| {
        all[2].is_settled() && all[0].files() == all[2].files()
    })
    .await;

    let is_owner = laptop.halt_at(Point::RoleTaken);
    home.move_to(LAPTOP);
    eventually("the role is taken", &[&home, &laptop, &third], |_| {
        is_owner.get()
    })
    .await;
    laptop.quit().await;
    let published = server.lock().unwrap().plaintext(NOTE);

    home.add_line(NOTE, "a day on the former owner").await;
    home.write("new.md", "new\n").await;
    home.delete("old.md").await;
    third.write("third.md", "of a third computer\n").await;
    phone_writes(&server, "w1", "- of the phone");
    eventually("the third's change is there", &[&home, &third], |both| {
        both[0].text("third.md").is_some()
    })
    .await;
    eventually("a day goes by", &[&home, &third], {
        let mut rounds = 0;
        move |_| {
            rounds += 1;
            rounds > 2_000
        }
    })
    .await;
    assert!(!home.does_the_jobs());
    assert_eq!(server.lock().unwrap().plaintext(NOTE), published);
    assert!(!home.text(NOTE).unwrap().contains("- of the phone"));
    // Edited there too, before it hears of the others.
    laptop.write("laptop.md", "of the new owner\n").await;
    laptop.add_line(NOTE, "a line of the new owner").await;
    laptop.start().await;

    eventually(
        "all follow the new owner",
        &[&home, &laptop, &third],
        |all| {
            let [home, laptop, third] = all else {
                unreachable!()
            };
            laptop.does_the_jobs()
                && home.is_copy_of(LAPTOP)
                && third.is_copy_of(LAPTOP)
                && home.is_settled()
                && third.is_settled()
                && home.files() == laptop.files()
                && third.files() == laptop.files()
                && laptop
                    .files()
                    .values()
                    .any(|text| text.contains("- of the phone"))
        },
    )
    .await;
    let files = laptop.files();
    let everything = files.values().cloned().collect::<String>();
    for line in [
        "a day on the former owner",
        "a line of the new owner",
        "- of the phone",
    ] {
        assert!(everything.contains(line), "{line}: {files:#?}");
    }
    for path in ["new.md", "third.md", "laptop.md"] {
        assert!(files.contains_key(path), "{path}: {files:#?}");
    }
    assert!(!files.contains_key("old.md"));
    assert_has_no_owners_part(&home).await;
}

/// What was offered is only a beginning: once the new owner acts as one, its
/// record is never put back to it.
#[gpui::test]
async fn a_new_owner_that_is_not_tidied_keeps_its_record(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
    tablet: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let is_untidied = laptop.halt_at(Point::Untidied);
    home.move_to(LAPTOP);
    eventually("the role is taken", &[&home, &laptop], |_| {
        is_untidied.get()
    })
    .await;
    laptop.quit().await;

    // It owns the vault now, and what was offered is still there.
    laptop.halt_at(Point::Untidied);
    laptop.start().await;
    moved(&home, &laptop).await;
    home.add_line(NOTE, "of the former owner").await;
    let mut third = Computer::new(tablet, "attic-pc", &server).await;
    third.join(&mut laptop).await;
    third.write("third.md", "of a third computer\n").await;
    eventually("the changes are there", &[&home, &laptop, &third], |all| {
        let files = all[1].files();
        files.contains_key("third.md")
            && files[NOTE].contains("of the former owner")
            && all[0].files() == files
            && all[2].files() == files
            && all[2].is_settled()
    })
    .await;
    laptop
        .keep(GOOGLE, "a refresh token of the new owner")
        .await;
    let is_pending = |laptop: &Computer| {
        let mut entries = laptop.keychain().into_iter();
        entries.any(|entry| entry.contains("/handover/"))
    };
    assert!(laptop.text(taking::TAKING_FILE).is_some() && is_pending(&laptop));
    let files = [
        owner_sync::INDEX_FILE,
        owner_sync::CHANGES_FILE,
        COMPUTERS_FILE,
    ];
    let record = |laptop: &Computer| files.map(|file| laptop.text(file));
    let before = record(&laptop);
    laptop.quit().await;
    assert_eq!(record(&laptop), before);

    // Whoever comes upon it only tidies.
    let mut cx = laptop.cx.to_async();
    let is_owner = taking::resume(&laptop.fs, &laptop.root, &mut cx).await;
    assert!(is_owner);
    assert_eq!(record(&laptop), before);
    assert_eq!(laptop.text(taking::TAKING_FILE), None);
    assert!(!is_pending(&laptop));
    assert_eq!(
        laptop.kept(GOOGLE).await.as_deref(),
        Some("a refresh token of the new owner")
    );
    laptop.start().await;
    laptop.write("after.md", "after\n").await;
    eventually("all follow it", &[&home, &laptop, &third], |all| {
        let files = all[1].files();
        files.contains_key("after.md") && all[0].files() == files && all[2].files() == files
    })
    .await;
}

/// Two windows can wait for the same answer. The second must not put the bases
/// of the copy back to what was offered.
#[gpui::test]
async fn a_computer_steps_down_once(home: &mut TestAppContext, laptop: &mut TestAppContext) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let is_offered = laptop.halt_at(Point::TakingWritten);
    home.move_to(LAPTOP);
    eventually("it is offered", &[&home, &laptop], |_| is_offered.get()).await;
    let offer = read_offer(&home.fs, &home.root).await.unwrap().unwrap();
    let second = home.open_window().await;
    let project = second.project.clone();
    let in_second = home.cx.read(|cx| for_project(&project, cx)).unwrap();
    eventually("the second waits too", &[&home, &laptop], |both| {
        in_second.read_with(both[0].cx, |handover, _| handover.is_moving())
    })
    .await;
    laptop.quit().await;
    laptop.start().await;
    moved(&home, &laptop).await;
    eventually("the second knows", &[&home, &laptop], |both| {
        in_second.read_with(both[0].cx, |handover, _| {
            handover.status() == Some(&Status::Moved { to: LAPTOP.into() })
        })
    })
    .await;

    home.add_line(NOTE, "on the copy").await;
    laptop.write("laptop.md", "of the new owner\n").await;
    eventually("both are in step", &[&home, &laptop], |both| {
        let files = both[1].files();
        files[NOTE].contains("on the copy")
            && files.contains_key("laptop.md")
            && both[0].files() == files
    })
    .await;
    let bases = |home: &Computer| {
        let state = home.text(STATE_FILE).unwrap();
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        (state["computer"].clone(), state["former"].clone())
    };
    let latest = content_hash("of the new owner\n".as_bytes());
    eventually("that is written down", &[&home, &laptop], |both| {
        bases(both[0]).0.to_string().contains(&latest)
    })
    .await;
    let before = bases(&home);
    let vault = Vault {
        project,
        service: second.service.clone(),
        fs: home.fs.clone(),
        root: home.root.clone(),
    };
    let contact = offer.contact.clone();
    let mut cx = home.cx.to_async();
    step_down(&vault, &offer, &contact, &mut cx).await.unwrap();
    // The same when it isn't known any more that it did.
    home.cx.update(|cx| cx.set_global(SteppedDown::default()));
    step_down(&vault, &offer, &contact, &mut cx).await.unwrap();
    assert_eq!(bases(&home), before);
    moved(&home, &laptop).await;
}

// --- who may own what ---

#[gpui::test]
async fn the_former_owner_keeps_nothing_but_its_own_agent_credential(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    assert_has_no_owners_part(&home).await;
    let kept = |url: &str| {
        let url = url.to_string();
        let laptop = &laptop;
        async move { laptop.kept(&url).await }
    };
    assert_eq!(
        kept(&vault_sync::kept_secret().url).await,
        Some(hex::encode(KEY))
    );
    let credential = kept(&plus::kept_secret().url).await.unwrap();
    assert_ne!(credential, plus_credential());

    let state = home.text(STATE_FILE).unwrap();
    let vault_id = agent_credential::copied_vault_id(&state).unwrap();
    let own = agent_credential::read_own(&vault_id, &home.cx.to_async()).await;
    let own = own.unwrap().expect("no credential for the Thock Agent");
    let http = home.cx.read(|cx| cx.http_client());
    let entitlement = plus::fetch_entitlement(&http, "http://stub", own.as_str()).await;
    assert!(entitlement.is_ok(), "{entitlement:?}");
    let asked = server.lock().unwrap().agents.asked_with(&plus_credential());
    assert!(asked.contains(&"POST /v1/agent-credentials".to_string()));
    // The new owner lists it as this computer's.
    let list = laptop.text(COMPUTERS_FILE).unwrap();
    assert!(
        list.contains(HOME) && list.contains("agent_credential_id"),
        "{list}"
    );
}

#[gpui::test]
async fn a_former_owner_with_its_old_credential_publishes_nothing(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    drop(laptop);

    // As a backup of the time before would have it.
    home.quit().await;
    home.write(STATE_FILE, "{\"schema\":1}\n").await;
    home.write(COMPUTERS_FILE, "").await;
    home.keep(&plus::kept_secret().url, &plus_credential())
        .await;
    home.keep(&vault_sync::kept_secret().url, &hex::encode(KEY))
        .await;
    let before = server.lock().unwrap().plaintext(NOTE);
    home.add_line(NOTE, "from the past").await;
    phone_writes(&server, "w1", "- for the new owner");
    home.start().await;
    let phone = home.app().phone.clone();
    eventually("the server refuses it", &[&home], |home| {
        let phone = phone.read_with(home[0].cx, |phone, _| phone.status().clone());
        matches!(phone, vault_sync::PhoneSyncState::Failing { .. })
    })
    .await;
    assert_eq!(server.lock().unwrap().plaintext(NOTE), before);
    assert_eq!(server.lock().unwrap().unacknowledged(), 1);
    assert!(!home.text(NOTE).unwrap().contains("- for the new owner"));
}

#[gpui::test]
async fn an_older_server_refuses_the_move(home: &mut TestAppContext, laptop: &mut TestAppContext) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    server.lock().unwrap().agents.is_old = true;
    let before = (home.keychain(), home.files(), home.text(COMPUTERS_FILE));
    home.move_to(LAPTOP);
    eventually("the move is refused", &[&home, &laptop], |both| {
        both[0].failure().is_some()
    })
    .await;
    assert!(home.failure().unwrap().contains("can't move a vault yet"));
    assert_eq!(
        before,
        (home.keychain(), home.files(), home.text(COMPUTERS_FILE))
    );
    assert_eq!(home.text(OFFER_FILE), None);
    assert!(home.does_the_jobs() && laptop.is_copy_of(HOME));
}

#[gpui::test]
async fn one_move_at_a_time(home: &mut TestAppContext, laptop: &mut TestAppContext) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let is_offered = home.halt_at(Point::OfferWritten);
    let to = || Target::Computer(LAPTOP.to_string());
    // A copy can't be given away.
    let refused = laptop
        .begin(Target::Computer(HOME.into()), true)
        .unwrap_err();
    assert!(refused.to_string().contains(HOME), "{refused}");
    home.move_to(LAPTOP);
    assert!(home.begin(to(), true).is_err());
    eventually("it is offered", &[&home, &laptop], |_| is_offered.get()).await;
    assert!(home.begin(to(), true).is_err());
    // In another window of the same app neither.
    let second = home.open_window().await;
    let in_second = home.cx.read(|cx| for_project(&second.project, cx)).unwrap();
    let offer = home.text(OFFER_FILE);
    let vault = Vault {
        project: second.project.clone(),
        service: second.service.clone(),
        fs: home.fs.clone(),
        root: home.root.clone(),
    };
    let mut cx = home.cx.to_async();
    let refused = ensure_no_other_move(&in_second.downgrade(), &vault, &mut cx).await;
    assert!(refused.is_err());
    assert_eq!(home.text(OFFER_FILE), offer);
    drop((in_second, vault));
    home.close_window(second);
    // The offer is still open after a restart.
    home.quit().await;
    home.start().await;
    assert!(home.begin(to(), true).is_err());
    moved(&home, &laptop).await;
}

#[gpui::test]
async fn only_the_computer_it_was_offered_to_can_be_the_new_owner(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
    third: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let mut third = Computer::new(third, "attic-pc", &server).await;
    third.join(&mut home).await;
    let is_halted = laptop.halt_at(Point::TakingWritten);
    home.move_to(LAPTOP);
    eventually("it is offered", &[&home, &laptop, &third], |_| {
        is_halted.get()
    })
    .await;
    laptop.quit().await;

    // The third says that it knows of a later owner.
    third.quit().await;
    let mut state: serde_json::Value =
        serde_json::from_str(&third.text(STATE_FILE).unwrap()).unwrap();
    state["epoch"] = 50.into();
    third.write(STATE_FILE, &state.to_string()).await;
    third.start().await;
    eventually("some time goes by", &[&home, &third], {
        let mut rounds = 0;
        move |_| {
            rounds += 1;
            rounds > 500
        }
    })
    .await;
    assert_eq!(home.role(), Some(VaultRole::Owner));
    assert!(home.text(OFFER_FILE).is_some());
    laptop.start().await;
    moved(&home, &laptop).await;
}

#[gpui::test]
async fn a_vault_can_go_back(home: &mut TestAppContext, laptop: &mut TestAppContext) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    eventually("the history has moved", &[&home, &laptop], |both| {
        let service = &both[1].app().service;
        service.read_with(both[1].cx, |service, _| {
            histories_to_come(service).is_empty()
        })
    })
    .await;
    laptop.add_line(NOTE, "on the way back").await;
    laptop.move_to(HOME);
    moved(&laptop, &home).await;
}

/// Something may look at the vault between the end of the copy and the moment
/// its new role is known, as when its files are seen to have changed.
#[gpui::test]
async fn a_new_owner_is_not_taken_for_a_copy_without_a_record(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let was_looked_at = Rc::new(Cell::new(false));
    let (editor, service) = (laptop.editor().unwrap(), laptop.app().service.clone());
    laptop.cx.update(|cx| {
        let was_looked_at = was_looked_at.clone();
        cx.observe_release(&editor, move |_, cx| {
            was_looked_at.set(true);
            service.update(cx, |_, cx| cx.notify());
        })
        .detach();
    });
    drop(editor);

    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    assert!(was_looked_at.get());
    assert_eq!(problem_of(&laptop), None);
    assert_eq!(laptop.role(), Some(VaultRole::Owner));

    eventually("the history has moved", &[&home, &laptop], |both| {
        let service = &both[1].app().service;
        service.read_with(both[1].cx, |service, _| {
            histories_to_come(service).is_empty()
        })
    })
    .await;
    laptop.move_to(HOME);
    moved(&laptop, &home).await;
    home.add_line(NOTE, "after the way back").await;
    eventually("the laptop follows again", &[&home, &laptop], |both| {
        both[1].is_settled() && both[0].files() == both[1].files()
    })
    .await;
    assert_eq!(problem_of(&laptop), None);
}

/// The record of the taking can be left when tidying up fails. With it, this
/// computer would take the vault once more after giving it away.
async fn goes_back_untidied(
    keeps_pending: bool,
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    halted_at(Point::Untidied, &mut home, &mut laptop).await;
    let entry = laptop.pending_entry().unwrap();
    let pending = laptop.kept(&entry).await.unwrap();
    let mut left = vec![taking::TAKING_FILE.to_string()];
    left.extend(
        [INDEX, CHANGES, APPLIED, COMPUTERS, OWNER_STATE]
            .map(|name| format!(".thock/sync/taking/{name}")),
    );
    let left: Vec<_> = left
        .into_iter()
        .map(|path| {
            let text = laptop.text(&path).unwrap();
            (path, text)
        })
        .collect();
    laptop.let_go();
    moved(&home, &laptop).await;
    eventually("the history has moved", &[&home, &laptop], |both| {
        let service = &both[1].app().service;
        let has_moved = service.read_with(both[1].cx, |service, _| {
            histories_to_come(service).is_empty()
        });
        has_moved && both[1].text(taking::TAKING_FILE).is_none()
    })
    .await;
    for (path, text) in &left {
        laptop.write(path, text).await;
    }
    if keeps_pending {
        laptop.keep(&entry, &pending).await;
    }

    laptop.move_to(HOME);
    moved(&laptop, &home).await;
    assert_eq!(laptop.text(taking::TAKING_FILE), None);
    assert_eq!(laptop.text(".thock/sync/taking/index.json"), None);
    assert_has_no_owners_part(&laptop).await;
    laptop.quit().await;
    laptop.start().await;
    some_time(&[&home, &laptop], 500).await;
    moved(&laptop, &home).await;
    has_the_new_credential(&home, &server).await;
}

#[gpui::test]
async fn a_vault_that_goes_back_is_not_taken_again(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    goes_back_untidied(true, home, laptop).await;
}

#[gpui::test]
async fn a_vault_that_goes_back_is_not_waited_for(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    goes_back_untidied(false, home, laptop).await;
}

/// It must not take itself for the owner again.
#[gpui::test]
async fn a_former_owner_that_lost_its_record_does_nothing(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    assert_eq!(home.text(vault_role::COPY_FILE), None);
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    eventually("it is tidied", &[&home, &laptop], |both| {
        both[1].text(taking::TAKING_FILE).is_none()
    })
    .await;
    for (computer, role) in [(&mut home, None), (&mut laptop, Some(VaultRole::Solo))] {
        computer.quit().await;
        computer.write(STATE_FILE, "").await;
        // Whoever opens a copy waits for the record until it can be read.
        let project =
            Project::test(computer.fs.clone(), [computer.root.as_path()], computer.cx).await;
        computer.cx.update(|cx| vault_role::attach(&project, cx));
        crate::computer_service::tests::wait_until(computer.cx, "it is read", || {
            computer.cx.read(|cx| {
                vault_role::vault_role(&project, cx).is_some()
                    || vault_role::is_unreadable(&project, cx)
            })
        })
        .await;
        computer.cx.read(|cx| {
            // Without its list of computers, which isn't read here, an owner
            // looks like a vault of one computer.
            assert_eq!(vault_role::vault_role(&project, cx), role);
            assert_eq!(vault_role::is_unreadable(&project, cx), role.is_none());
            assert_eq!(vault_role::runs_here(&project, cx), role.is_some());
        });
    }
}

/// What was offered can't be offered again without them, and the offer can't be
/// taken back.
#[gpui::test]
async fn no_sign_in_is_removed_while_the_vault_moves(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let project = home.app().project.clone();
    let mut chat = crate::chat_panel::tests::Chat::over(&project, home.cx);
    eventually("Thock Plus is there", &[&home, &laptop], |_| {
        chat.key().is_some()
    })
    .await;
    let is_written = home.halt_at(Point::OfferWritten);
    home.move_to(LAPTOP);
    eventually("it is written down", &[&home, &laptop], |_| {
        is_written.get()
    })
    .await;
    let credential = plus::kept_secret().url;
    chat.disconnect();
    let why = home
        .cx
        .read(|cx| vault_role::why_sign_ins_stay(&project, cx));
    drop(project);
    assert_eq!(
        why.as_deref(),
        Some("This vault is moving to another computer")
    );
    assert!(!chat.is_disconnected() && chat.key().is_some());
    // The server ended the connection from elsewhere.
    chat.is_refused();
    some_time(&[&home, &laptop], 50).await;
    let mut cx = home.cx.to_async();
    plus::delete_credential(&cx).await.unwrap_err();
    crate::google_auth::delete_refresh_token(&cx)
        .await
        .unwrap_err();
    let http = home.cx.read(|cx| cx.http_client());
    crate::google_auth::revoke_grant(http, &mut cx)
        .await
        .unwrap_err();
    crate::google_auth::write_refresh_token("me", "another", &cx)
        .await
        .unwrap();
    for url in [&credential, GOOGLE, READWISE] {
        assert!(home.kept(url).await.is_some(), "{url}");
    }
    chat.close();
    home.let_go();
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
}

/// *Turn sync off* waits for the server for up to a minute, and the vault can
/// begin to move in that time.
async fn turned_off_until(is_moved: bool, home: &mut TestAppContext, laptop: &mut TestAppContext) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let key = vault_sync::kept_secret().url;
    let (answer, gate) = futures::channel::oneshot::channel();
    server.lock().unwrap().delete_gate = Some(gate);
    let phone = home.app().phone.clone();
    phone.update(home.cx, |phone, cx| phone.turn_off(cx));
    eventually("the server is asked", &[&home, &laptop], |_| {
        server.lock().unwrap().delete_gate.is_none()
    })
    .await;
    let is_written = home.halt_at(Point::OfferWritten);
    home.move_to(LAPTOP);
    eventually("it is written down", &[&home, &laptop], |_| {
        is_written.get()
    })
    .await;
    if is_moved {
        home.let_go();
        moved(&home, &laptop).await;
        // Not every keychain fails to delete what isn't there.
        home.keep(&key, "left over").await;
        answer.send(()).unwrap();
        // At once: the running copy would write its record again.
        home.cx.run_until_parked();
        let state = home.text(STATE_FILE).unwrap();
        assert!(vault_role::is_a_copy(&state), "{state}");
    } else {
        answer.send(()).unwrap();
        some_time(&[&home, &laptop], 50).await;
        assert!(home.kept(&key).await.is_some());
        home.let_go();
        moved(&home, &laptop).await;
    }
    assert_eq!(laptop.kept(&key).await, Some(hex::encode(KEY)));
}

#[gpui::test]
async fn turning_sync_off_does_not_delete_the_key_of_a_vault_that_moves(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    turned_off_until(false, home, laptop).await;
}

#[gpui::test]
async fn turning_sync_off_does_not_delete_the_record_of_a_copy(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    turned_off_until(true, home, laptop).await;
}

/// The same way out as for a record that is damaged anywhere else.
#[gpui::test]
async fn a_former_owner_whose_record_ends_inside_a_letter_can_join_again(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    home.quit().await;
    home.fs
        .write(
            &home.root.join(STATE_FILE),
            b"{\"schema\":1,\"files\":{\"caf\xc3",
        )
        .await
        .unwrap();
    home.join(&mut laptop).await;
    moved(&home, &laptop).await;
}

/// A Mac says the same for an entry it may not read as for one that isn't there.
#[gpui::test]
async fn a_secret_that_cannot_be_read_is_deleted_all_the_same(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let is_answered = home.halt_at(Point::Answered);
    home.move_to(LAPTOP);
    eventually("it is accepted", &[&home, &laptop], |_| is_answered.get()).await;
    let hidden = [plus::kept_secret().url, GOOGLE.to_string()];
    for url in &hidden {
        home.hide(url);
    }
    home.let_go();
    moved(&home, &laptop).await;
    eventually("it is done", &[&home, &laptop], |both| {
        both[0].text(OFFER_FILE).is_none()
    })
    .await;
    for url in &hidden {
        assert!(!home.keychain().contains(url), "{url}");
    }
}

/// A taking that was cut short before anything says so, and then the copy goes.
#[gpui::test]
async fn a_removed_copy_leaves_no_key_of_the_owners(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let is_reached = laptop.halt_at(Point::PendingKept);
    home.move_to(LAPTOP);
    eventually("the keys are there", &[&home, &laptop], |_| {
        is_reached.get()
    })
    .await;
    home.quit().await;
    laptop.quit().await;
    laptop.start().await;
    assert!(laptop.pending_entry().is_some());
    assert_eq!(laptop.text(taking::TAKING_FILE), None);
    eventually("the copy is open", &[&laptop], |laptop| {
        laptop[0].editor().is_some()
    })
    .await;
    let editor = laptop.editor().unwrap();
    laptop
        .cx
        .update(|cx| EditorSync::remove(&editor, Vec::new(), cx))
        .await
        .unwrap();
    let mut left = laptop.keychain().into_iter();
    // The key it would have listened with opens nothing.
    assert!(left.all(|entry| entry.contains("/computer-link/")));
}

// --- a taking that is cut short ---

/// Moves the vault until the laptop reaches `point`.
async fn halted_at(point: Point, home: &mut Computer<'_>, laptop: &mut Computer<'_>) {
    let is_reached = laptop.halt_at(point);
    home.move_to(LAPTOP);
    eventually("the point is reached", &[home, laptop], |_| {
        is_reached.get()
    })
    .await;
}

async fn not_given_up_at(point: Point, home: &mut TestAppContext, laptop: &mut TestAppContext) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let invite = home.new_link().await;
    halted_at(point, &mut home, &mut laptop).await;
    let editor = laptop.editor().unwrap();
    let state = laptop.text(STATE_FILE);
    let kept = laptop.cx.update(|cx| EditorSync::keep_as_own(&editor, cx));
    let removed = laptop
        .cx
        .update(|cx| EditorSync::remove(&editor, Vec::new(), cx));
    let joined = laptop.cx.update(|cx| {
        let (root, fs) = (laptop.root.clone(), laptop.fs.clone());
        editor_sync::join(invite, root, LAPTOP.to_string(), fs, cx)
    });
    let refused = [
        kept.await.unwrap_err(),
        removed.await.unwrap_err(),
        joined.await.unwrap_err(),
    ];
    for error in refused {
        let error = error.to_string();
        assert!(error.contains("moving to this computer"), "{error}");
    }
    drop(editor);
    assert_eq!(laptop.text(STATE_FILE), state);
    laptop.quit().await;
    laptop.start().await;
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
    assert_has_no_owners_part(&home).await;
}

#[gpui::test]
async fn a_vault_on_its_way_is_not_given_up_before_the_rotation(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    not_given_up_at(Point::TakingWritten, home, laptop).await;
}

#[gpui::test]
async fn a_vault_on_its_way_is_not_given_up_after_the_rotation(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    not_given_up_at(Point::Rotated, home, laptop).await;
}

#[gpui::test]
async fn nothing_is_rotated_for_a_computer_that_cannot_become_the_owner(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    halted_at(Point::TakingWritten, &mut home, &mut laptop).await;
    laptop.quit().await;
    laptop.delete(".thock/sync/taking/index.json").await;
    laptop.start().await;
    some_time(&[&home, &laptop], 500).await;
    assert!(is_unrotated(&server));
    let problem = problem_of(&laptop).unwrap();
    assert!(problem.contains(taking::TAKING_FILE), "{problem}");
    assert!(laptop.is_copy_of(HOME) && laptop.text(taking::TAKING_FILE).is_some());
    assert_eq!(
        home.kept(&plus::kept_secret().url).await,
        Some(plus_credential())
    );

    // What it says to do about it.
    stop_trying(Point::TakingWritten, &home, &mut laptop).await;
    laptop.quit().await;
    laptop.delete(taking::TAKING_FILE).await;
    laptop.start().await;
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
}

/// A taking that is tried again and again goes on in a test after its app has
/// ended, unless it is halted before that.
async fn stop_trying(point: Point, home: &Computer<'_>, laptop: &mut Computer<'_>) {
    let is_reached = laptop.halt_at(point);
    eventually("it is tried once more", &[home, laptop], |_| {
        is_reached.get()
    })
    .await;
}

/// Why the vault can't be this computer's, as the status row says it.
fn problem_of(computer: &Computer<'_>) -> Option<String> {
    let project = &computer.app().project;
    computer.cx.read(|cx| {
        let problem = editor_sync::problem_of_taking(project, cx);
        assert_eq!(problem, editor_sync::problem_of_project(project, cx));
        problem.map(|problem| problem.to_string())
    })
}

/// "Nothing there" is also what a keychain says whose question was dismissed.
#[gpui::test]
async fn keys_that_cannot_be_read_are_asked_for_again(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    halted_at(Point::Rotated, &mut home, &mut laptop).await;
    laptop.quit().await;
    let entry = laptop.pending_entry().unwrap();
    laptop.hide(&entry);
    laptop.start().await;
    some_time(&[&home, &laptop], 2_000).await;
    assert!(laptop.text(taking::TAKING_FILE).is_some());
    let problem = problem_of(&laptop);
    assert!(problem.is_some_and(|problem| problem.contains("allow Thock to use the keychain")));
    laptop.show(&entry);
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
}

/// A locked keyring says so with an error instead.
#[gpui::test]
async fn a_locked_keychain_is_said_and_asked_again(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    halted_at(Point::Rotated, &mut home, &mut laptop).await;
    laptop.quit().await;
    let keychain = laptop.cx.read(|cx| cx.global::<TestKeychain>().0.clone());
    keychain.lock(true);
    laptop.start().await;
    some_time(&[&home, &laptop], 500).await;
    let problem = problem_of(&laptop);
    assert!(problem.is_some_and(|problem| problem.contains("allow Thock to use the keychain")));
    keychain.lock(false);
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
}

/// The way out that the sentence names, once the entry is gone for good or a
/// person took it to be. Returns the entry's name.
async fn given_up_without_the_keys(
    are_lost: bool,
    home: &mut Computer<'_>,
    laptop: &mut Computer<'_>,
) -> String {
    halted_at(Point::Rotated, home, laptop).await;
    laptop.quit().await;
    let entry = laptop.pending_entry().unwrap();
    if are_lost {
        crate::vault_secrets::delete(&entry, &laptop.cx.to_async())
            .await
            .unwrap();
    } else {
        laptop.hide(&entry);
    }
    laptop.start().await;
    some_time(&[home, laptop], 500).await;
    let problem = problem_of(laptop).unwrap();
    assert!(problem.contains(taking::TAKING_FILE), "{problem}");

    stop_trying(Point::KeysAsked, home, laptop).await;
    laptop.quit().await;
    laptop.delete(taking::TAKING_FILE).await;
    laptop.start().await;
    // Nobody has the account's credential now, and the former owner hears it.
    eventually("the offer is declined", &[home, laptop], |both| {
        both[0].failure().is_some()
    })
    .await;
    let failure = home.failure().unwrap();
    assert!(failure.contains("Connect Thock Plus again"), "{failure}");
    eventually("it is a copy again", &[home, laptop], |both| {
        both[0].does_the_jobs() && both[1].is_copy_of(HOME) && both[1].is_settled()
    })
    .await;
    entry
}

/// Connects Thock Plus once more, which makes another account.
async fn connect_again(computer: &Computer<'_>, server: &Server) {
    let credential = "tpk_connected_again";
    server.lock().unwrap().agents.connect_again(credential);
    computer.keep(&plus::kept_secret().url, credential).await;
}

#[gpui::test]
async fn a_taking_whose_keys_are_lost_can_be_given_up(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    given_up_without_the_keys(true, &mut home, &mut laptop).await;
    assert_eq!(laptop.pending_entry(), None);

    connect_again(&home, &server).await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
}

/// The entry has the account's only credential.
#[gpui::test]
async fn keys_that_were_only_unreadable_survive_giving_the_taking_up(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let entry = given_up_without_the_keys(false, &mut home, &mut laptop).await;
    laptop.show(&entry);
    assert_eq!(
        next_credential(&laptop, &entry).await,
        server.lock().unwrap().agents.account
    );
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
}

/// The hash of the credential that is to take the offered one's place.
async fn next_credential(computer: &Computer<'_>, entry: &str) -> Option<String> {
    let kept = computer.kept(entry).await?;
    let kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
    Some(content_hash(kept["next_credential"].as_str()?.as_bytes()))
}

/// Connected for another vault while the taking was cut short.
#[gpui::test]
async fn a_connection_made_meanwhile_is_not_written_over(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    let credential = plus::kept_secret().url;
    halted_at(Point::TakingWritten, &mut home, &mut laptop).await;
    laptop.quit().await;
    laptop.keep(&credential, "tpk_other").await;
    laptop.start().await;
    some_time(&[&home, &laptop], 1_000).await;
    assert_eq!(laptop.kept(&credential).await.as_deref(), Some("tpk_other"));
    assert!(is_unrotated(&server) && laptop.is_copy_of(HOME));
    let problem = problem_of(&laptop).unwrap();
    assert!(
        problem.contains("connected to Thock Plus for another vault"),
        "{problem}"
    );

    plus::delete_credential(&laptop.cx.to_async())
        .await
        .unwrap();
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
}

/// The credential that took the old one's place is found by a later try.
async fn damaged_at(point: Point, home: &mut TestAppContext, laptop: &mut TestAppContext) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    halted_at(point, &mut home, &mut laptop).await;
    laptop.quit().await;
    laptop.write(taking::TAKING_FILE, "rubbish").await;
    laptop.start().await;
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
    eventually("it is tidied", &[&home, &laptop], |both| {
        both[1].text(taking::TAKING_FILE).is_none() && both[1].pending_entry().is_none()
    })
    .await;
    assert_has_no_owners_part(&home).await;
}

#[gpui::test]
async fn a_damaged_record_of_the_taking_loses_no_credential(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    damaged_at(Point::Rotated, home, laptop).await;
}

#[gpui::test]
async fn a_credential_of_an_earlier_try_is_not_the_computers_own(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    damaged_at(Point::KeysKept, home, laptop).await;
}

/// Leaves the account's credential in the keychain of the computer that didn't
/// take the vault.
async fn declined_after_the_rotation(
    home: &mut Computer<'_>,
    laptop: &mut Computer<'_>,
    server: &Server,
) {
    halted_at(Point::Rotated, home, laptop).await;
    laptop.quit().await;
    laptop.write(taking::TAKING_FILE, "rubbish").await;
    let entry = laptop.pending_entry().unwrap();
    laptop.hide(&entry);
    let account = server.lock().unwrap().agents.account.clone();
    laptop.start().await;
    eventually("the offer is declined", &[home, laptop], |both| {
        both[0].failure().is_some()
    })
    .await;
    assert!(home.failure().unwrap().contains("can't be read"));
    laptop.show(&entry);
    assert!(account.is_some());
    assert_eq!(next_credential(laptop, &entry).await, account);
    eventually("it is a copy again", &[home, laptop], |both| {
        both[0].does_the_jobs() && both[1].is_settled()
    })
    .await;
}

/// The former owner's is of no use any more. The next offer finds the new one.
async fn moved_after_a_decline(
    is_deleted: bool,
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    declined_after_the_rotation(&mut home, &mut laptop, &server).await;
    if is_deleted {
        plus::delete_credential(&home.cx.to_async()).await.unwrap();
    }
    home.add_line(NOTE, "before the second offer").await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
    assert_eq!(
        laptop.kept(&vault_sync::kept_secret().url).await,
        Some(hex::encode(KEY))
    );
    let list = laptop.text(COMPUTERS_FILE).unwrap();
    assert!(
        is_deleted || list.contains("may_use_agent = true"),
        "{list}"
    );
}

#[gpui::test]
async fn a_credential_that_cannot_be_read_is_not_written_over(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    moved_after_a_decline(false, home, laptop).await;
}

/// The one that an earlier try left still works, but for the account the person
/// gave up.
#[gpui::test]
async fn an_account_connected_after_the_rotation_is_the_one_that_moves(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    declined_after_the_rotation(&mut home, &mut laptop, &server).await;
    connect_again(&home, &server).await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
}

/// Nothing is written down for a server that can't say which credential works.
#[gpui::test]
async fn an_offer_that_the_server_cannot_be_asked_about_is_declined(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let is_written = home.halt_at(Point::OfferWritten);
    home.move_to(LAPTOP);
    eventually("it is written down", &[&home, &laptop], |_| {
        is_written.get()
    })
    .await;
    let before = laptop.keychain();
    server.lock().unwrap().agents.is_out_of_reach = true;
    home.let_go();
    eventually("the offer is declined", &[&home, &laptop], |both| {
        both[0].failure().is_some()
    })
    .await;
    let failure = home.failure().unwrap();
    assert!(failure.contains("can't be asked now"), "{failure}");
    assert_eq!(laptop.keychain(), before);
    assert_eq!(laptop.text(taking::TAKING_FILE), None);
    assert!(home.does_the_jobs() && laptop.is_copy_of(HOME));

    server.lock().unwrap().agents.is_out_of_reach = false;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
}

/// The chat deletes a credential that the server no longer knows.
#[gpui::test]
async fn a_credential_deleted_after_the_rotation_strands_nothing(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    moved_after_a_decline(true, home, laptop).await;
}

// --- keys that aren't where they should be ---

#[gpui::test]
async fn nothing_is_handed_over_without_the_keys(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let key = vault_sync::kept_secret().url;
    let is_written = home.halt_at(Point::OfferWritten);
    // This one is not offered, so it must stay.
    home.hide(GOOGLE);
    home.move_to(LAPTOP);
    eventually("it is written down", &[&home, &laptop], |_| {
        is_written.get()
    })
    .await;
    home.show(GOOGLE);
    home.hide(&key);
    home.let_go();
    some_time(&[&home, &laptop], 500).await;
    assert!(laptop.is_copy_of(HOME) && is_unrotated(&server));
    assert_eq!(laptop.text(taking::TAKING_FILE), None);
    assert!(matches!(
        home.status(),
        Some(Status::Moving { detail: Some(detail), .. }) if detail.contains("keys can't be read")
    ));
    home.show(&key);
    for url in own_urls() {
        let is_kept = home.kept(&url).await.is_some();
        assert_eq!(is_kept, !url.contains("calendar"), "{url}");
    }
    moved(&home, &laptop).await;
    assert_eq!(laptop.kept(&key).await, Some(hex::encode(KEY)));
    assert_eq!(home.kept(&key).await, None);
    assert_eq!(laptop.kept(GOOGLE).await, None);
    assert_eq!(home.kept(GOOGLE).await.as_deref(), Some("a refresh token"));
}

#[gpui::test]
async fn a_vault_stays_when_the_keys_of_its_phone_cannot_be_read(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    eventually("the phone has the note", &[&home, &laptop], |_| {
        server.lock().unwrap().plaintext(NOTE).is_some()
    })
    .await;
    for url in [plus::kept_secret().url, vault_sync::kept_secret().url] {
        home.hide(&url);
        home.move_to(LAPTOP);
        eventually("it is refused", &[&home, &laptop], |both| {
            both[0].failure().is_some()
        })
        .await;
        let failure = home.failure().unwrap();
        assert!(failure.contains("can't be read"), "{failure}");
        assert_eq!(home.text(OFFER_FILE), None);
        assert!(home.does_the_jobs() && laptop.is_copy_of(HOME));
        home.show(&url);
    }
}

#[gpui::test]
async fn a_service_without_the_keys_does_not_give_the_vault_away(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    eventually("the phone has its copy", &[&home, &laptop], |both| {
        let state = both[0].text(STATE_FILE).unwrap_or_default();
        state.contains(NOTE)
    })
    .await;
    home.quit().await;
    for url in [plus::kept_secret().url, vault_sync::kept_secret().url] {
        home.hide(&url);
    }
    home.cx.update(headless::pretend_for_test);
    home.start().await;
    eventually("it is open", &[&home, &laptop], |both| {
        both[0].does_the_jobs() && both[0].lists(LAPTOP) && both[1].is_settled()
    })
    .await;
    home.move_to(LAPTOP);
    eventually("it is refused", &[&home, &laptop], |both| {
        both[0].failure().is_some()
    })
    .await;
    let failure = home.failure().unwrap();
    assert!(failure.contains("thock service copy-keys"), "{failure}");
    assert_eq!(home.text(OFFER_FILE), None);
    assert!(home.does_the_jobs() && laptop.is_copy_of(HOME));
}

/// The key of a connection to Plus that was ended opens nothing, and that of
/// another vault must survive it.
#[gpui::test]
async fn a_vault_key_never_moves_without_plus(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let (credential, key) = (plus::kept_secret().url, vault_sync::kept_secret().url);
    home.quit().await;
    let mut cx = home.cx.to_async();
    crate::vault_secrets::delete(&credential, &mut cx)
        .await
        .unwrap();
    laptop.keep(&credential, "tpk_other").await;
    laptop.keep(&key, "the key of another vault").await;
    home.start().await;
    eventually("both are in step", &[&home, &laptop], |both| {
        both[0].does_the_jobs() && both[0].lists(LAPTOP) && both[1].is_settled()
    })
    .await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    assert_eq!(laptop.kept(&credential).await.as_deref(), Some("tpk_other"));
    assert_eq!(
        laptop.kept(&key).await.as_deref(),
        Some("the key of another vault")
    );
    assert_eq!(home.kept(&key).await, Some(hex::encode(KEY)));
}

/// It has no connection to Plus to lose, so there is nothing to disconnect.
#[gpui::test]
async fn a_left_over_vault_key_refuses_no_vault(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let key = vault_sync::kept_secret().url;
    laptop.keep(&key, "left over").await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    assert_eq!(laptop.kept(&key).await, Some(hex::encode(KEY)));
}

#[gpui::test]
async fn a_computer_with_its_own_plus_keeps_it(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let credential = plus::kept_secret().url;
    laptop.keep(&credential, "tpk_other").await;
    home.move_to(LAPTOP);
    eventually("it is refused", &[&home, &laptop], |both| {
        both[0].failure().is_some()
    })
    .await;
    let failure = home.failure().unwrap();
    assert!(failure.contains("connected to Thock Plus for another vault"));
    assert_eq!(home.text(OFFER_FILE), None);
    assert!(home.does_the_jobs() && laptop.is_copy_of(HOME));
    assert_eq!(laptop.kept(&credential).await.as_deref(), Some("tpk_other"));

    // Connected only after it was asked.
    crate::vault_secrets::delete(&credential, &laptop.cx.to_async())
        .await
        .unwrap();
    let is_written = home.halt_at(Point::OfferWritten);
    home.move_to(LAPTOP);
    eventually("it is written down", &[&home, &laptop], |_| {
        is_written.get()
    })
    .await;
    laptop.keep(&credential, "tpk_other").await;
    home.let_go();
    eventually("it is declined", &[&home, &laptop], |both| {
        both[0].failure().is_some()
    })
    .await;
    let failure = home.failure().unwrap();
    assert!(failure.contains("connected to Thock Plus for another vault"));
    assert!(home.does_the_jobs() && laptop.is_copy_of(HOME) && is_unrotated(&server));
    assert_eq!(laptop.kept(&credential).await.as_deref(), Some("tpk_other"));
}

/// After `thock service copy-keys` a computer has them twice.
#[gpui::test]
async fn the_copies_of_a_service_are_deleted_too(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    use crate::secrets_file::SecretsFile;
    use crate::vault_secrets::ServicesFile;

    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let folder = tempfile::tempdir().unwrap();
    let copied = async |computer: &Computer<'_>, name: &str| {
        let file = SecretsFile::new(&folder.path().join(name));
        for url in computer.keychain() {
            let secret = computer.kept(&url).await.unwrap();
            file.write(url, String::new(), secret.as_bytes()).unwrap();
        }
        computer
            .cx
            .to_async()
            .update(|cx| cx.set_global(ServicesFile(file.clone())));
        file
    };
    let at_home = copied(&home, HOME).await;
    let on_laptop = copied(&laptop, LAPTOP).await;
    // Signed in to by the service itself, so it exists nowhere else.
    at_home
        .write(READWISE.to_string(), String::new(), b"another token")
        .unwrap();
    let old_key = editor_sync::kept_secret(&laptop.text(STATE_FILE).unwrap()).unwrap();
    assert!(on_laptop.read(&old_key.url).unwrap().is_some());
    let entries = home.keychain();
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    eventually("the listener's key is gone", &[&home, &laptop], |both| {
        !both[0].keychain().iter().any(|url| entries.contains(url))
    })
    .await;
    for url in &entries {
        let left = at_home.read(url).unwrap().map(|(_, secret)| secret);
        let expected = (url == READWISE).then(|| b"another token".to_vec());
        assert_eq!(left, expected, "{url}");
    }
    eventually("the laptop's old key is gone", &[&home, &laptop], |_| {
        on_laptop.read(&old_key.url).unwrap().is_none()
    })
    .await;

    // A removed copy leaves nothing in either.
    eventually("the history is there", &[&home, &laptop], |both| {
        let editor = both[0].editor().unwrap();
        editor.read_with(both[0].cx, |editor, _| {
            editor.former().is_some_and(|former| !former.has_history)
        })
    })
    .await;
    let key = editor_sync::kept_secret(&home.text(STATE_FILE).unwrap()).unwrap();
    let secret = home.kept(&key.url).await.unwrap();
    at_home
        .write(key.url.clone(), String::new(), secret.as_bytes())
        .unwrap();
    let editor = home.editor().unwrap();
    let only_here = editor
        .update(home.cx, |editor, cx| editor.only_here(cx))
        .await
        .unwrap();
    let removed = home
        .cx
        .update(|cx| EditorSync::remove(&editor, only_here, cx));
    removed.await.unwrap();
    assert_eq!(home.kept(&key.url).await, None);
    assert_eq!(at_home.read(&key.url).unwrap(), None);
}

// --- the edges of a move ---

/// A computer that never answers, as its link describes it.
fn silent_computer() -> (std::net::TcpListener, ComputerInvite) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let identity = crate::computer_link::Identity::generate().unwrap();
    let invite = ComputerInvite {
        name: "attic-pc".to_string(),
        port: listener.local_addr().unwrap().port(),
        addresses: vec!["127.0.0.1".to_string()],
        fingerprint: identity.fingerprint().to_string(),
        code: Secret::new_code(),
    };
    (listener, invite)
}

#[gpui::test]
async fn giving_up_during_the_first_call_leaves_nothing(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let mut home = Computer::new(home, HOME, &server).await;
    home = home.with_vault().await.with_plus(&server).await;
    home.start().await;
    let mut laptop = Computer::new(laptop, LAPTOP, &server).await;
    let (link, received) = laptop.receive().await;
    home.halt_at(Point::FilesSent);
    let invite = ComputerInvite::parse(&link).unwrap();
    home.begin(Target::Waiting(invite), true).unwrap();
    received.await.unwrap();
    laptop.start().await;
    let is_called = |home: &Computer<'_>| {
        let service = &home.app().service;
        service.read_with(home.cx, |service, _| service.link_to(LAPTOP).is_some())
    };
    eventually("the laptop is called", &[&home, &laptop], |both| {
        is_called(both[0]) && both[1].is_settled()
    })
    .await;
    let handover = home.handover();
    handover.update(home.cx, |handover, cx| handover.cancel(cx));
    let names = |home: &Computer<'_>| -> Vec<String> {
        let service = &home.app().service;
        let computers = service.read_with(home.cx, |service, _| service.computers());
        computers
            .into_iter()
            .map(|computer| computer.name)
            .collect()
    };
    assert_eq!(names(&home), [LAPTOP]);
    home.let_go();
    let keychain = home.keychain();

    let (_silent, invite) = silent_computer();
    home.begin(Target::Waiting(invite), true).unwrap();
    eventually("the other is listed", &[&home, &laptop], |both| {
        names(both[0]).len() == 2
    })
    .await;
    some_time(&[&home, &laptop], 20).await;
    handover.update(home.cx, |handover, cx| handover.cancel(cx));
    drop(handover);
    // Long before the calls would have ended by themselves.
    some_time(&[&home, &laptop], 25).await;
    assert_eq!(names(&home), [LAPTOP]);
    eventually("all is as before", &[&home, &laptop], |both| {
        names(both[0]) == [LAPTOP] && both[0].keychain() == keychain && is_called(both[0])
    })
    .await;
    assert!(!home.text(COMPUTERS_FILE).unwrap().contains("attic-pc"));
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
}

#[gpui::test]
async fn no_window_does_the_jobs_during_a_move(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let second = home.open_window().await;
    let do_the_jobs = |home: &Computer<'_>, second: &RunningApp| {
        [&home.app().project, &second.project]
            .map(|project| home.cx.read(|cx| vault_role::runs_here(project, cx)))
    };
    assert_eq!(do_the_jobs(&home, &second), [true, true]);
    let is_stopped = home.halt_at(Point::Stopped);
    home.move_to(LAPTOP);
    eventually("the jobs stopped", &[&home, &laptop], |_| is_stopped.get()).await;
    assert_eq!(do_the_jobs(&home, &second), [false, false]);
    // One that is opened now does none either.
    let third = home.open_window().await;
    some_time(&[&home, &laptop], 100).await;
    assert_eq!(do_the_jobs(&home, &second), [false, false]);
    assert_eq!(do_the_jobs(&home, &third), [false, false]);
    home.close_window(third);

    // Given up, all is as before in both.
    let handover = home.handover();
    handover.update(home.cx, |handover, cx| handover.cancel(cx));
    drop(handover);
    assert_eq!(do_the_jobs(&home, &second), [true, true]);
    some_time(&[&home, &laptop], 100).await;
    assert_eq!(do_the_jobs(&home, &second), [true, true]);

    // The window that moves the vault is closed, and the other goes on.
    let is_written = home.halt_at(Point::OfferWritten);
    home.move_to(LAPTOP);
    eventually("it is written down", &[&home, &laptop], |_| {
        is_written.get()
    })
    .await;
    assert_eq!(do_the_jobs(&home, &second), [false, false]);
    let first = home.app.replace(second).unwrap();
    home.close_window(first);
    moved(&home, &laptop).await;
    has_the_new_credential(&laptop, &server).await;
    laptop.add_line(NOTE, "after").await;
    eventually("both are in step", &[&home, &laptop], |both| {
        both[0].text(NOTE).unwrap().contains("after")
    })
    .await;
}

#[gpui::test]
async fn a_window_that_is_closed_too_early_gives_the_move_up(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let second = home.open_window().await;
    let is_stopped = home.halt_at(Point::Stopped);
    home.move_to(LAPTOP);
    eventually("the jobs stopped", &[&home, &laptop], |_| is_stopped.get()).await;
    let first = home.app.replace(second).unwrap();
    home.close_window(first);
    assert!(!home.does_the_jobs());
    eventually(
        "the other goes on as the owner",
        &[&home, &laptop],
        |both| both[0].does_the_jobs(),
    )
    .await;
    assert!(laptop.is_copy_of(HOME));
}

#[gpui::test]
async fn a_file_that_cannot_be_read_ends_the_move_with_its_name(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    let is_written = home.halt_at(Point::OfferWritten);
    home.move_to(LAPTOP);
    eventually("it is written down", &[&home, &laptop], |_| {
        is_written.get()
    })
    .await;
    laptop.delete("old.md").await;
    let link = laptop.root.join("old.md");
    laptop
        .fs
        .create_symlink(&link, laptop.root.join(NOTE))
        .await
        .unwrap();
    home.let_go();
    eventually("the move ends", &[&home, &laptop], |both| {
        both[0].failure().is_some()
    })
    .await;
    let failure = home.failure().unwrap();
    assert!(failure.contains("old.md can't be read there"), "{failure}");
    assert!(home.does_the_jobs() && laptop.is_copy_of(HOME));
}

/// A pass that failed a minute ago says nothing about the one asked for now.
#[gpui::test]
async fn an_earlier_failure_of_the_phone_does_not_stop_the_move(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    server.lock().unwrap().unavailable = true;
    home.add_line(NOTE, "one more").await;
    let phone = home.app().phone.clone();
    eventually("the phone's sync fails", &[&home, &laptop], |both| {
        let status = phone.read_with(both[0].cx, |phone, _| phone.status().clone());
        matches!(status, vault_sync::PhoneSyncState::Failing { .. })
    })
    .await;
    drop(phone);
    server.lock().unwrap().unavailable = false;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    assert_eq!(home.failure(), None);
}

// --- one computer and a phone ---

#[gpui::test]
async fn one_computer_and_a_phone_notice_nothing(home: &mut TestAppContext) {
    let server = Server::default();
    let mut home = Computer::new(home, HOME, &server)
        .await
        .with_plus(&server)
        .await;
    home.write(".thock/config.toml", "schema = 1\n").await;
    home.write(NOTE, "# Day\n").await;
    // As shipped, not as another test left it.
    home.cx.update(|cx| {
        let settings = settings::SettingsStore::test(cx);
        cx.set_global(settings);
    });
    home.start().await;
    let keychain = home.keychain();
    eventually("the note is published", &[&home], |one| {
        one[0].text(vault_sync::STATE_FILE).is_some()
    })
    .await;
    home.add_line(NOTE, "one more").await;
    home.cx.run_until_parked();

    assert_eq!(home.role(), Some(VaultRole::Solo));
    let files = home.fake.as_ref().unwrap().files();
    let names: std::collections::BTreeSet<_> = files
        .iter()
        .filter_map(|path| path.strip_prefix(&home.root).ok()?.to_str())
        .collect();
    let expected = [".thock/config.toml", vault_sync::STATE_FILE, NOTE];
    assert_eq!(names, expected.into());
    assert!(!home.root.join(".thock/sync").exists(), "it is locked");
    assert_eq!(home.keychain(), keychain);
    home.app().service.read_with(home.cx, |service, _| {
        assert_eq!(*service.listener_state(), ListenerState::Closed);
    });
}

// --- agents ---

/// The list of an owner with one agent, of its own computer or not.
fn an_agent(is_local: bool) -> String {
    thock_bridge::render_clients(&[thock_bridge::PairedClient {
        name: "build-box".into(),
        token_sha256: thock_bridge::sha256_hex("a token"),
        paired_at: "2026-11-04T08:00:00Z".into(),
        last_seen: String::new(),
        last_harness: String::new(),
        paired_via: String::new(),
        local: is_local,
    }])
}

#[gpui::test]
async fn the_agents_follow_the_vault(home: &mut TestAppContext, laptop: &mut TestAppContext) {
    let server = Server::default();
    let mut home = Computer::new(home, HOME, &server)
        .await
        .on_disk()
        .with_vault()
        .await;
    let config = "schema = 1\n[[routines.installed]]\nid = \"agents\"\nenabled = true\n";
    home.write(".thock/config.toml", config).await;
    let agents = "port = 0\nbind = \"127.0.0.1\"\n";
    home.write(".thock/routines/agents/bridge.toml", agents)
        .await;
    home.write(CLIENTS_PATH, &an_agent(true)).await;
    home.write("health/medications.md", "50 mg\n").await;
    home.start().await;
    let mut laptop = Computer::new(laptop, LAPTOP, &server).await.on_disk();
    laptop.join(&mut home).await;
    eventually("the copy has the settings", &[&home, &laptop], |both| {
        both[1].is_settled() && both[1].text(CLIENTS_PATH).is_some()
    })
    .await;
    let at_home = home.serve_agents();
    let on_laptop = laptop.serve_agents();
    let port = |service: &Entity<BridgeService>, computer: &Computer| {
        service.read_with(computer.cx, |service, _| match service.state() {
            BridgeState::Serving { port, .. } => Some(*port),
            _ => None,
        })
    };
    eventually("the owner serves them", &[&home, &laptop], |both| {
        port(&at_home, both[0]).is_some()
    })
    .await;
    let old_port = port(&at_home, &home).unwrap();
    assert_eq!(port(&on_laptop, &laptop), None);
    let read_walled = |port: u16| {
        std::thread::spawn(move || {
            let call = thock_bridge::JsonRpcRequest::new(
                serde_json::json!(1),
                "tools/call",
                serde_json::json!({"name": "read", "arguments": {"path": "health/medications.md"}}),
            );
            let request = thock_bridge::HttpRequest {
                method: "POST".into(),
                url: format!("http://127.0.0.1:{port}/mcp"),
                headers: vec![("Authorization".into(), "Bearer a token".into())],
                body: serde_json::to_vec(&call).unwrap(),
            };
            let response = thock_bridge::request(&request, Duration::from_secs(10)).unwrap();
            (response.status, response.text())
        })
    };
    let answer = read_walled(old_port);
    eventually("it answers", &[&home, &laptop], |_| answer.is_finished()).await;
    let (status, text) = answer.join().unwrap();
    assert!(status == 200 && text.contains("50 mg"), "{status}: {text}");

    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    eventually("the new owner serves them", &[&home, &laptop], |both| {
        port(&at_home, both[0]).is_none() && port(&on_laptop, both[1]).is_some()
    })
    .await;
    at_home.read_with(home.cx, |service, _| {
        let owner = LAPTOP.to_string();
        assert_eq!(*service.state(), BridgeState::RunsElsewhere { owner });
    });
    let ask = |port: u16, token: &'static str| {
        std::thread::spawn(move || {
            let request = thock_bridge::HttpRequest {
                method: "GET".into(),
                url: format!("http://127.0.0.1:{port}/v1/health"),
                headers: vec![("Authorization".into(), format!("Bearer {token}"))],
                body: Vec::new(),
            };
            let response = thock_bridge::request(&request, Duration::from_secs(10));
            response.map(|response| response.status)
        })
    };
    let new_port = port(&on_laptop, &laptop).unwrap();
    for (token, expected) in [("a token", 200), ("another", 401)] {
        let answer = ask(new_port, token);
        eventually("it answers", &[&home, &laptop], |_| answer.is_finished()).await;
        assert_eq!(answer.join().unwrap(), Ok(expected));
    }
    // It isn't an agent on this computer, though it calls from this one.
    let answer = read_walled(new_port);
    eventually("it answers", &[&home, &laptop], |_| answer.is_finished()).await;
    let (status, text) = answer.join().unwrap();
    assert!(
        status == 200 && text.contains("is not in the vault") && !text.contains("50 mg"),
        "{status}: {text}"
    );
    let clients = thock_bridge::parse_clients(&laptop.text(CLIENTS_PATH).unwrap()).unwrap();
    assert!(clients.len() == 1 && !clients[0].local);
    let answer = ask(old_port, "a token");
    eventually("nobody answers", &[&home, &laptop], |_| {
        answer.is_finished()
    })
    .await;
    assert!(answer.join().unwrap().is_err());
}

// --- the history ---

/// What git says about the history in `folder` of the test's own vault.
#[allow(clippy::disallowed_methods)]
fn history(root: &Path, folder: &str, arguments: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(root.join(folder))
        .args(arguments)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn restore_points(root: &Path, folder: &str) -> Vec<String> {
    let points = history(root, folder, &["log", "--format=%H", "checkpoints"]);
    points.lines().map(str::to_string).collect()
}

#[gpui::test]
async fn the_history_comes_along(home: &mut TestAppContext, laptop: &mut TestAppContext) {
    const HISTORY: &str = ".thock/history";
    let server = Server::default();
    let mut home = Computer::new(home, HOME, &server)
        .await
        .on_disk()
        .with_vault()
        .await;
    home.start().await;
    let project = home.app().project.clone();
    home.cx.update(|cx| history::attach_for_test(&project, cx));
    drop(project);
    let mut laptop = Computer::new(laptop, LAPTOP, &server).await.on_disk();
    laptop.join(&mut home).await;
    let root = home.root.clone();
    eventually("the first restore point", &[&home, &laptop], |both| {
        root.join(HISTORY).join("refs/heads/checkpoints").exists()
            && both[1].is_settled()
            && both[0].files() == both[1].files()
    })
    .await;
    let project = laptop.app().project.clone();
    laptop
        .cx
        .update(|cx| history::attach_for_test(&project, cx));
    let laptop_root = laptop.root.clone();
    eventually("the laptop's own restore point", &[&home, &laptop], |_| {
        laptop_root
            .join(HISTORY)
            .join("refs/heads/checkpoints")
            .exists()
    })
    .await;
    let since_joining = restore_points(&laptop.root, HISTORY);
    let before = restore_points(&home.root, HISTORY).remove(0);
    home.write("old.md", "newer\n").await;

    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    eventually("the history has moved", &[&home, &laptop], |both| {
        let service = &both[1].app().service;
        let is_here = service.read_with(both[1].cx, |service, _| {
            histories_to_come(service).is_empty()
        });
        is_here
            && laptop_root.join(".thock/history-since-joining").exists()
            && !laptop_root.join(".thock/history-incoming").exists()
            && laptop_root.join(HISTORY).join("HEAD").exists()
    })
    .await;
    let handed = restore_points(&home.root, HISTORY);
    assert!(handed.contains(&before));
    laptop.write("after.md", "after\n").await;
    laptop
        .cx
        .update(|cx| history::checkpoint_before_ai_write(&project, cx));
    eventually("a restore point on top", &[&home, &laptop], |_| {
        let points = restore_points(&laptop_root, HISTORY);
        let files = history(
            &laptop_root,
            HISTORY,
            &["ls-tree", "--name-only", "checkpoints"],
        );
        points.len() > handed.len() && files.contains("after.md")
    })
    .await;
    // One history: those of the former owner, and the new ones on top.
    let points = restore_points(&laptop.root, HISTORY);
    assert!(points.ends_with(&handed), "{points:?} {handed:?}");
    // A note as it was before the move.
    let restored = history(
        &laptop.root,
        HISTORY,
        &["show", &format!("{before}:old.md")],
    );
    assert_eq!(restored, "old\n");
    let aside = restore_points(&laptop.root, ".thock/history-since-joining");
    assert!(
        aside.ends_with(&since_joining),
        "{aside:?} {since_joining:?}"
    );
    // The former owner goes on with its own.
    let project = home.app().project.clone();
    home.write("local.md", "local\n").await;
    home.cx
        .update(|cx| history::checkpoint_before_ai_write(&project, cx));
    eventually(
        "the former owner's restore point",
        &[&home, &laptop],
        |_| restore_points(&root, HISTORY).len() > handed.len(),
    )
    .await;
}

/// Gives the owner a history of a few files. No service adds to it.
async fn with_history(home: &Computer<'_>) {
    home.write(".thock/history/HEAD", "ref: refs/heads/checkpoints\n")
        .await;
    for name in ["aa/1", "bb/2", "cc/3"] {
        home.write(&format!(".thock/history/objects/{name}"), name)
            .await;
    }
}

fn has_the_history(laptop: &Computer<'_>) -> bool {
    let is_whole = ["aa/1", "bb/2", "cc/3"].iter().all(|name| {
        let object = laptop.text(&format!(".thock/history/objects/{name}"));
        object.as_deref() == Some(*name)
    });
    is_whole && laptop.text(".thock/history/HEAD").is_some() && !laptop.has_history_paused()
}

#[gpui::test]
async fn a_history_that_could_not_be_kept_is_fetched_again(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    const INCOMING: &str = ".thock/history-incoming";
    let server = Server::default();
    let (mut home, laptop) = pair(home, laptop, &server).await;
    with_history(&home).await;
    // Where a folder is needed.
    laptop.write(INCOMING, "in the way").await;
    home.move_to(LAPTOP);
    moved(&home, &laptop).await;
    some_time(&[&home, &laptop], 200).await;
    assert!(!has_the_history(&laptop));
    laptop.delete(INCOMING).await;
    let link = |home: &Computer<'_>| {
        let editor = home.editor().unwrap();
        editor.read_with(home.cx, |editor, _| editor.settled_link())
    };
    let before = link(&home).unwrap();
    eventually("the history arrives", &[&home, &laptop], |both| {
        has_the_history(both[1])
    })
    .await;
    assert!(before.is_open(), "it took another connection");
}

#[gpui::test]
async fn a_former_owner_keeps_restore_points_while_the_new_one_is_off(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    with_history(&home).await;
    let is_arriving = laptop.halt_at(Point::HistoryArriving);
    home.move_to(LAPTOP);
    eventually("the history arrives", &[&home, &laptop], |_| {
        is_arriving.get()
    })
    .await;
    assert!(home.has_history_paused());
    // It is nowhere else yet.
    let editor = home.editor().unwrap();
    let removed = home
        .cx
        .update(|cx| EditorSync::remove(&editor, vec!["later.md".into()], cx));
    let refused = removed.await.unwrap_err().to_string();
    assert!(
        refused.contains("history is still being sent to work-laptop"),
        "{refused}"
    );
    drop(editor);
    laptop.quit().await;
    eventually("the history goes on here", &[&home], |one| {
        !one[0].has_history_paused()
    })
    .await;
    home.write("later.md", "later\n").await;
    laptop.start().await;
    eventually("the history has arrived", &[&home, &laptop], |both| {
        has_the_history(both[1]) && !both[0].has_history_paused()
    })
    .await;
    moved(&home, &laptop).await;
}

/// The connection was lost just when everything had arrived.
#[gpui::test]
async fn a_history_that_is_offered_again_is_still_put_in_place(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let (mut home, mut laptop) = pair(home, laptop, &server).await;
    with_history(&home).await;
    let has_arrived = laptop.halt_at(Point::HistoryArrived);
    home.move_to(LAPTOP);
    eventually("the history has arrived", &[&home, &laptop], |_| {
        has_arrived.get()
    })
    .await;
    let handover = laptop.handover();
    handover.update(laptop.cx, |handover, cx| {
        let again = HandoverMessage::History {
            hash: content_hash(b"the list"),
            size: 8,
        };
        handover.heard(HOME.to_string(), again, cx);
    });
    drop(handover);
    some_time(&[&home, &laptop], 20).await;
    laptop.let_go();
    eventually("it is in place", &[&home, &laptop], |both| {
        has_the_history(both[1])
    })
    .await;
    assert_eq!(laptop.text(".thock/history/complete"), None);
}

// --- a computer that waits ---

impl Computer<'_> {
    /// Waits for a vault as `thock --headless --receive` does. Returns its link
    /// and what comes of it.
    async fn receive(&mut self) -> (String, Task<Result<editor_sync::Joined>>) {
        let (sender, link) = futures::channel::oneshot::channel();
        let (fs, root, name) = (self.fs.clone(), self.root.clone(), self.name.to_string());
        let received = self.cx.update(|cx| {
            cx.spawn(async move |cx| {
                let show = |link: &str| sender.send(link.to_string()).unwrap();
                crate::headless::receive(root, name, fs, show, cx).await
            })
        });
        (link.await.unwrap(), received)
    }
}

#[cfg(unix)]
#[gpui::test]
async fn a_vault_moves_from_a_terminal_to_a_waiting_computer(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    use crate::command_line::OwnerAction;
    use crate::owner_commands;

    let server = Server::default();
    let mut home = Computer::new(home, HOME, &server).await;
    home = home.with_vault().await.with_plus(&server).await;
    home.start().await;
    let mut laptop = Computer::new(laptop, LAPTOP, &server).await;
    let (link, received) = laptop.receive().await;

    let folder = tempfile::tempdir().unwrap();
    let sockets = folder.path().join("sockets");
    let project = home.app().project.clone();
    home.cx
        .update(|cx| owner_commands::serve(&sockets, folder.path(), &project, cx))
        .unwrap();
    let vault = folder.path().to_path_buf();
    let moving = smol::unblock(move || {
        let services = owner_commands::Services {
            secrets: crate::secrets_file::SecretsFile::new(&sockets),
            sockets,
        };
        let (mut output, mut notes) = (Vec::new(), Vec::new());
        let input = format!("{link}\n");
        let asked = owner_commands::ask(
            Some(vault),
            OwnerAction::MoveTo,
            &services,
            input.as_bytes(),
            &mut output,
            &mut notes,
        );
        asked.map(|()| String::from_utf8(output).unwrap())
    });
    let joined = received.await.unwrap();
    assert_eq!(joined.owner, HOME);
    laptop.start().await;
    moved(&home, &laptop).await;
    let printed = moving.await.unwrap();
    for stage in Stage::ALL {
        let title = stage.title("");
        let title = title.split("  ").next().unwrap().trim();
        assert!(printed.contains(title), "{title}: {printed}");
    }
    assert!(printed.contains("owns this vault now"), "{printed}");
    assert_has_no_owners_part(&home).await;
    phone_writes(&server, "w1", "- after");
    eventually("the phone's line arrives", &[&home, &laptop], |both| {
        both.iter()
            .all(|computer| computer.text(NOTE).unwrap().contains("- after"))
    })
    .await;
}

async fn stopped_while_called(
    point: Point,
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    let server = Server::default();
    let mut home = Computer::new(home, HOME, &server).await;
    home = home.with_vault().await.with_plus(&server).await;
    home.start().await;
    let mut laptop = Computer::new(laptop, LAPTOP, &server).await;
    let (link, received) = laptop.receive().await;
    let is_on_laptop = point == Point::RoleTaken;
    let is_reached = match is_on_laptop {
        true => laptop.halt_at(point),
        false => home.halt_at(point),
    };
    let invite = ComputerInvite::parse(&link).unwrap();
    home.begin(Target::Waiting(invite), true).unwrap();
    received.await.unwrap();
    laptop.start().await;
    eventually("the point is reached", &[&home, &laptop], |_| {
        is_reached.get()
    })
    .await;
    home.add_line(NOTE, "saved during the move").await;
    home.delete("old.md").await;
    let stopped = if is_on_laptop { &mut laptop } else { &mut home };
    stopped.quit().await;
    stopped.start().await;
    if point == Point::OfferSent {
        taken_or_moved_again(&mut home, &laptop).await;
    }
    moved(&home, &laptop).await;
    let files = laptop.files();
    assert!(files[NOTE].contains("saved during the move"));
    assert!(!files.contains_key("old.md"));
    assert_has_no_owners_part(&home).await;
}

#[gpui::test]
async fn an_owner_that_calls_goes_on_after_a_stop(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    stopped_while_called(Point::OfferSent, home, laptop).await;
}

#[gpui::test]
async fn an_owner_that_calls_finds_out_after_a_lost_answer(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    stopped_while_called(Point::RoleTaken, home, laptop).await;
}

// --- the files the app ships ---

impl Computer<'_> {
    /// Shows the vault in a window with the Routines panel, which keeps the
    /// files the app ships up to date.
    fn show_routines(&mut self) -> gpui::Entity<crate::RoutinesPanel> {
        use workspace::MultiWorkspace;

        let project = self.app().project.clone();
        self.cx
            .update(|cx| theme_settings::init(theme::LoadThemes::JustBase, cx));
        let window = self
            .cx
            .add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        window
            .update(self.cx, |multi_workspace, window, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    let panel = crate::RoutinesPanel::new(workspace, window, cx);
                    workspace.add_panel(panel.clone(), window, cx);
                    panel
                })
            })
            .unwrap()
    }
}

/// The files the app ships differ between two versions of it, and a new copy
/// gets its settings before most files that aren't notes.
#[gpui::test]
async fn a_new_copy_leaves_the_shipped_files_to_its_owner(
    home: &mut TestAppContext,
    laptop: &mut TestAppContext,
) {
    const GUIDE: &str = crate::getting_started::GUIDE_PATH;
    let shipped = [
        ".gemini/commands/wrap-today.toml",
        "routines/timeline/routine.toml",
        "weekly/site/index.html",
    ];
    let server = Server::default();
    let mut home = Computer::new(home, HOME, &server).await.on_disk();
    crate::vault::scaffold_vault(&home.root).unwrap();
    for path in shipped {
        let text = home.text(path).unwrap_or_else(|| panic!("no {path}"));
        home.write(path, &format!("{text}\n")).await;
    }
    // Its Thock is from before there was one.
    home.delete(GUIDE).await;
    // So many that their rows don't all arrive at once.
    for number in 0..300 {
        home.write(&format!("notes/{number}.md"), "a note\n").await;
    }
    home.listen_on_free_port().await;
    home.start().await;

    let mut laptop = Computer::new(laptop, LAPTOP, &server).await.on_disk();
    laptop.join(&mut home).await;
    let _panel = laptop.show_routines();
    eventually("both are in step", &[&home, &laptop], |both| {
        both[1].is_settled() && both[0].files() == both[1].files()
    })
    .await;
    some_time(&[&home, &laptop], 100).await;
    let files = home.files();
    assert_eq!(files, laptop.files());
    let second_versions = files
        .keys()
        .filter(|path| thock_sync_core::is_second_version_path(path));
    assert_eq!(second_versions.collect::<Vec<_>>(), Vec::<&String>::new());
    for path in shipped {
        assert!(files[path].ends_with("\n\n"), "{path} isn't the owner's");
    }
    assert!(!files.contains_key(GUIDE));
    // Links don't travel, and an agent here needs them as much as one there.
    let link = laptop.root.join("CLAUDE.md");
    assert_eq!(std::fs::read_link(link).unwrap(), Path::new("AGENTS.md"));

    home.move_to(LAPTOP);
    eventually(
        "the new owner brings what its Thock ships",
        &[&home, &laptop],
        |both| {
            both[1].does_the_jobs()
                && both[0].is_settled()
                && both[1].text(GUIDE).is_some()
                && both[0].files() == both[1].files()
        },
    )
    .await;
}
