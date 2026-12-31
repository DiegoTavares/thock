//! The owner's side against a simulated editing computer that is connected
//! over a real loopback socket, with both computers' files on `FakeFs`.

use super::*;
use crate::computer_link::tests::{FollowingStandIn, Told, next_link, stay_idle, wait_until};
use crate::computer_link::{
    Follow, LinkEvent, PARTIAL_FOLDER, Paired, PartialStore, Secret, Welcome, follow_owner,
    pair_with_owner,
};
use crate::computer_service::tests::{MemoryKeychain, TestKeychain, switch};
use crate::sync_write::{APPLIED_LOG_FILE, TYPING_PAUSE};
use fs::FakeFs;
use gpui::TestAppContext;
use language::Buffer;
use serde_json::json;
use settings::SettingsStore;
use thock_sync_core::{Position, apply, check_value, is_second_version_path};
use zed_credentials_provider::ZedCredentialsProvider;

const LAPTOP: &str = "work-laptop";
const NOTE: &str = "daily/2026-12-30.md";

pub(crate) fn hash(text: &str) -> String {
    content_hash(text.as_bytes())
}

fn made_at() -> DateTime<Utc> {
    "2026-12-30T14:05:00Z".parse().unwrap()
}

fn second_version(path: &str) -> String {
    second_version_names(path, LAPTOP, made_at())
        .next()
        .unwrap()
}

pub(crate) fn init_test(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
        }
        let keychain = Arc::new(MemoryKeychain::default());
        cx.set_global(ZedCredentialsProvider(keychain.clone()));
        cx.set_global(TestKeychain(keychain));
        switch(true, cx);
    });
}

/// What `computers.toml` says in these tests: any free loopback port.
pub(crate) const LOOPBACK: &str = "port = 0\nbind = \"127.0.0.1\"\n";

/// An owner on `/vault`.
pub(crate) struct Home {
    pub fs: Arc<FakeFs>,
    pub project: Entity<Project>,
    pub owner: Entity<OwnerSync>,
    pub invite: crate::computer_link::ComputerInvite,
}

impl Home {
    pub async fn new(cx: &mut TestAppContext, files: &[(&str, &str)]) -> Self {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/vault", json!({ ".thock": {} })).await;
        for (path, text) in files {
            write(&fs, path, text).await;
        }
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        Self::over(cx, fs, project).await
    }

    /// Makes the vault of an open project one that other computers edit.
    pub async fn over(cx: &mut TestAppContext, fs: Arc<FakeFs>, project: Entity<Project>) -> Self {
        if read(&fs, ".thock/sync/computers.toml").is_none() {
            write(&fs, ".thock/sync/computers.toml", LOOPBACK).await;
        }
        let service =
            cx.update(|cx| ComputerService::attach_for_test(Path::new("/vault"), &project, cx));
        cx.update(|cx| attach(&project, &service, cx));
        let invite = service
            .update(cx, |service, cx| service.begin_link(cx))
            .await
            .unwrap();
        wait_until(cx, "the owner's side is there", || {
            cx.read(|cx| for_project(&project, cx)).is_some()
        })
        .await;
        let owner = cx.read(|cx| for_project(&project, cx)).unwrap();
        wait_until(cx, "the record is read", || {
            owner.read_with(cx, |owner, _| owner.core.shared().is_ready)
        })
        .await;
        Self {
            fs,
            project,
            owner,
            invite,
        }
    }

    pub async fn connect(&self, cx: &mut TestAppContext) -> Laptop {
        let paired = pair_with_owner(&self.invite, LAPTOP, &cx.executor())
            .await
            .unwrap();
        assert_eq!(paired.name, LAPTOP);
        Laptop::follow(
            cx,
            &self.fs,
            &paired,
            Standing {
                vault_id: paired.vault_id.clone(),
                epoch: 1,
                position: Position::default(),
            },
        )
        .await
    }

    /// Ends the app, with nothing left running.
    pub fn quit(self, cx: &mut TestAppContext) {
        drop(self);
        cx.update(|cx| {
            crate::computer_service::close_all_for_test(cx);
            cx.set_global(GlobalOwners::default());
        });
        cx.run_until_parked();
    }

    /// The number of the last change.
    pub fn head(&self, cx: &TestAppContext) -> u64 {
        self.index(cx).head
    }

    pub async fn text(&self, path: &str) -> Option<String> {
        read(&self.fs, path)
    }

    /// Every note of the vault, without the app's own files.
    pub fn notes(&self) -> BTreeMap<String, String> {
        notes(&self.fs)
    }

    async fn applied(&self) -> AppliedLog {
        let fs: Arc<dyn Fs> = self.fs.clone();
        crate::sync_write::load_applied_log(&fs, Path::new("/vault"))
            .await
            .unwrap()
    }

    fn failure(&self, cx: &TestAppContext) -> Option<String> {
        self.owner.read_with(cx, |owner, _| owner.failure())
    }

    fn index(&self, cx: &TestAppContext) -> Index {
        self.owner
            .read_with(cx, |owner, _| owner.core.shared().index.clone())
    }

    /// One of the owner's jobs edits a file.
    pub async fn job(&self, cx: &mut TestAppContext, path: &str, section: &str, after: &str) {
        let edit = cx.update(|cx| {
            let project = self.project.clone();
            let (path, section, after) = (
                Path::new("/vault").join(path),
                section.to_string(),
                after.to_string(),
            );
            cx.spawn(async move |cx| {
                let small = SmallEdit::InSection(vec![&section]);
                edit_file(&project, &path, small, |_| Some(after.clone()), cx).await
            })
        });
        assert_eq!(edit.await.unwrap(), FileEdit::Written);
    }

    pub async fn open(&self, cx: &mut TestAppContext, path: &str) -> Entity<Buffer> {
        let path = Path::new("/vault").join(path);
        self.project
            .update(cx, |project, cx| project.open_local_buffer(path, cx))
            .await
            .unwrap()
    }
}

pub(crate) async fn write(fs: &Arc<FakeFs>, path: &str, text: &str) {
    let path = Path::new("/vault").join(path);
    fs.create_dir(path.parent().unwrap()).await.unwrap();
    fs.write(&path, text.as_bytes()).await.unwrap();
}

fn read(fs: &Arc<FakeFs>, path: &str) -> Option<String> {
    let bytes = fs.read_file_sync(Path::new("/vault").join(path)).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn notes(fs: &Arc<FakeFs>) -> BTreeMap<String, String> {
    fs.files()
        .into_iter()
        .filter_map(|path| Some(path.strip_prefix("/vault").ok()?.to_str()?.to_string()))
        .filter(|path| !path.starts_with(".thock/"))
        .map(|path| {
            let text = read(fs, &path).unwrap();
            (path, text)
        })
        .collect()
}

/// What an editing computer was told, in order.
#[derive(Debug, Clone)]
enum Heard {
    Row(Row, String),
    CaughtUp,
    /// The result, and every note of the owner at the moment it arrived.
    Result(ChangeResult, BTreeMap<String, String>),
}

struct Ear {
    fs: Arc<FakeFs>,
    heard: Arc<Mutex<Vec<Heard>>>,
}

impl LinkHandler for Ear {
    fn event(&self, event: LinkEvent) {
        let heard = match event {
            LinkEvent::Row { row, check, .. } => Heard::Row(row, check),
            LinkEvent::CaughtUp { .. } => Heard::CaughtUp,
            LinkEvent::Result(result) => Heard::Result(result, notes(&self.fs)),
            LinkEvent::ContentGone { id } => panic!("the content of {id} is gone"),
            LinkEvent::Reconciled { .. }
            | LinkEvent::AgentCredential { .. }
            | LinkEvent::AgentCredentialEnded
            | LinkEvent::HaveAgentCredential { .. }
            | LinkEvent::Handover(_) => return,
        };
        self.heard.lock().unwrap().push(heard);
    }
}

/// An editing computer that keeps nothing but what it was told.
pub(crate) struct Laptop {
    fs: Arc<FakeFs>,
    pub link: Link,
    welcome: Welcome,
    heard: Arc<Mutex<Vec<Heard>>>,
    /// The hash of what each unanswered change carried.
    sent: Mutex<BTreeMap<String, String>>,
    secret: Secret,
    contact: crate::computer_link::OwnerContact,
    vault_id: String,
    _told: mpsc::UnboundedReceiver<Told>,
    _follow: Follow,
}

impl Laptop {
    pub(crate) async fn follow(
        cx: &TestAppContext,
        fs: &Arc<FakeFs>,
        paired: &Paired,
        standing: Standing,
    ) -> Self {
        Self::call(
            cx,
            fs,
            paired.contact.clone(),
            paired.secret.clone(),
            standing,
        )
        .await
    }

    async fn call(
        cx: &TestAppContext,
        fs: &Arc<FakeFs>,
        contact: crate::computer_link::OwnerContact,
        secret: Secret,
        standing: Standing,
    ) -> Self {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let ear = Ear {
            fs: fs.clone(),
            heard: heard.clone(),
        };
        let vault_id = standing.vault_id.clone();
        let (side, mut told) = FollowingStandIn::new(standing, Arc::new(ear));
        let follow = follow_owner(
            contact.clone(),
            secret.clone(),
            PartialStore::new(fs.clone(), Path::new("/copy"), "This computer"),
            side,
            cx.executor(),
        );
        let (welcome, link) = next_link(&mut told).await;
        let laptop = Self {
            fs: fs.clone(),
            link,
            welcome,
            heard,
            sent: Mutex::default(),
            secret,
            contact,
            vault_id,
            _told: told,
            _follow: follow,
        };
        wait_until(cx, "the laptop has caught up", || {
            laptop
                .heard()
                .iter()
                .any(|heard| matches!(heard, Heard::CaughtUp))
        })
        .await;
        laptop
    }

    /// Ends the connection and calls again from `position`.
    async fn call_again(self, cx: &TestAppContext, position: Position) -> Self {
        let Self {
            fs,
            contact,
            secret,
            vault_id,
            link,
            _follow,
            ..
        } = self;
        drop(_follow);
        link.abort();
        link.ended().await;
        let standing = Standing {
            vault_id,
            epoch: 1,
            position,
        };
        Self::call(cx, &fs, contact, secret, standing).await
    }

    fn heard(&self) -> Vec<Heard> {
        self.heard.lock().unwrap().clone()
    }

    fn rows(&self) -> Vec<Row> {
        self.heard()
            .into_iter()
            .filter_map(|heard| match heard {
                Heard::Row(row, _) => Some(row),
                _ => None,
            })
            .collect()
    }

    fn position(&self) -> Position {
        self.heard()
            .into_iter()
            .rev()
            .find_map(|heard| match heard {
                Heard::Row(row, check) => Some(Position {
                    number: row.number,
                    check,
                }),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub async fn send(&self, id: &str, path: &str, base: Option<&str>, text: &str) {
        self.send_bytes(id, path, base, text.as_bytes()).await;
    }

    pub async fn send_bytes(&self, id: &str, path: &str, base: Option<&str>, content: &[u8]) {
        let file = Path::new("/outbox").join(id);
        self.fs.create_dir(Path::new("/outbox")).await.unwrap();
        self.fs.write(&file, content).await.unwrap();
        let change = PutChange {
            id: id.to_string(),
            path: path.to_string(),
            base_hash: base.map(hash),
            content_hash: content_hash(content),
            made_at: made_at(),
        };
        self.ask_again(id);
        self.sent
            .lock()
            .unwrap()
            .insert(id.to_string(), change.content_hash.clone());
        self.link.put(change, content.len() as u64, file);
    }

    /// Forgets the answers to `id` so far.
    fn ask_again(&self, id: &str) {
        self.heard
            .lock()
            .unwrap()
            .retain(|heard| !matches!(heard, Heard::Result(result, _) if result.id == id));
    }

    fn answer(&self, id: &str) -> Option<(ChangeResult, BTreeMap<String, String>)> {
        self.heard().into_iter().find_map(|heard| match heard {
            Heard::Result(result, notes) if result.id == id => Some((result, notes)),
            _ => None,
        })
    }

    /// Waits for the answer. What arrived for the change is gone by then,
    /// whatever became of it.
    pub async fn result(&self, cx: &TestAppContext, id: &str) -> ChangeResult {
        wait_until(cx, "the change is answered", || self.answer(id).is_some()).await;
        self.sent.lock().unwrap().remove(id);
        let waiting: Vec<String> = self.sent.lock().unwrap().values().cloned().collect();
        let left: Vec<PathBuf> = self
            .fs
            .files()
            .into_iter()
            .filter(|path| path.starts_with("/vault"))
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                let is_received = path.starts_with(Path::new("/vault").join(PARTIAL_FOLDER))
                    && !waiting.iter().any(|hash| *name == **hash);
                is_received || name.starts_with(".tmp")
            })
            .collect();
        assert!(left.is_empty(), "{left:?} is left of {id}");
        self.answer(id).unwrap().0
    }

    /// Sends the file and waits for the answer. What the owner had at that
    /// moment must be what it has now, and the rows must have come first.
    pub async fn put(
        &self,
        cx: &TestAppContext,
        id: &str,
        path: &str,
        base: Option<&str>,
        text: &str,
    ) -> ChangeResult {
        self.send(id, path, base, text).await;
        self.check_answer(cx, id, path).await
    }

    async fn check_answer(&self, cx: &TestAppContext, id: &str, path: &str) -> ChangeResult {
        let result = self.result(cx, id).await;
        let (_, at_answer) = self.answer(id).unwrap();
        assert_eq!(at_answer, notes(&self.fs), "answered before it was done");
        let known: BTreeMap<String, Row> = self
            .heard()
            .into_iter()
            .take_while(|heard| !matches!(heard, Heard::Result(result, _) if result.id == id))
            .filter_map(|heard| match heard {
                Heard::Row(row, _) => Some((row.path.clone(), row)),
                _ => None,
            })
            .collect();
        for touched in [Some(path), result.second_version.as_deref()]
            .into_iter()
            .flatten()
        {
            assert_eq!(
                known.get(touched).and_then(|row| row.hash.clone()),
                at_answer.get(touched).map(|text| hash(text)),
                "the row of {touched} came before the answer"
            );
        }
        let number = known.get(path).map_or(0, |row| row.number);
        if !matches!(result.outcome, ChangeOutcome::Refused | ChangeOutcome::Busy) {
            assert_eq!(result.number, number);
        }
        result
    }

    async fn delete(&self, cx: &TestAppContext, id: &str, path: &str, base: &str) -> ChangeResult {
        self.link.delete(DeleteChange {
            id: id.to_string(),
            path: path.to_string(),
            base_hash: hash(base),
        });
        self.check_answer(cx, id, path).await
    }
}

const PLANNER: &str = "# Day\n\n## Planner\n\n- [ ] 09:00 Walk\n\n## Notes\n\nfirst\n";

fn with_meeting(note: &str) -> String {
    note.replace("Walk\n", "Walk\n- [ ] 10:00 Standup\n")
}

fn with_thought(note: &str) -> String {
    note.replace("first\n", "first\nsecond\n")
}

// --- the rules of §8.2, end to end ---

#[gpui::test]
async fn the_same_content_changes_nothing(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    let head = home.index(cx).head;
    let result = laptop.put(cx, "1", "a.md", Some("older\n"), "one\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Noop);
    assert_eq!(home.index(cx).head, head);
    assert!(home.applied().await.records().is_empty());
}

#[gpui::test]
async fn a_put_from_the_current_content_applies(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    let result = laptop.put(cx, "1", "a.md", Some("one\n"), "two\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    let result = laptop.put(cx, "2", "new/b.md", None, "b\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    let notes = home.notes();
    assert_eq!(notes["a.md"], "two\n");
    assert_eq!(notes["new/b.md"], "b\n");
    assert_eq!(notes.len(), 2);
    assert_eq!(home.applied().await.records().len(), 2);
}

#[gpui::test]
async fn a_put_over_a_changed_note_is_kept_beside_it(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let laptop = home.connect(cx).await;
    write(&home.fs, NOTE, "by hand\n").await;
    let result = laptop.put(cx, "1", NOTE, Some("one\n"), "laptop\n").await;
    assert_eq!(result.outcome, ChangeOutcome::KeptBoth);
    let second = second_version(NOTE);
    assert_eq!(result.second_version.as_deref(), Some(second.as_str()));
    assert!(is_second_version_path(&second));
    assert_eq!(home.text(NOTE).await.as_deref(), Some("by hand\n"));
    assert_eq!(home.text(&second).await.as_deref(), Some("laptop\n"));

    // Rule 5: the laptop goes on from its own text, in the same file.
    let result = laptop
        .put(cx, "2", NOTE, Some("laptop\n"), "laptop again\n")
        .await;
    assert_eq!(result.outcome, ChangeOutcome::KeptBoth);
    assert_eq!(result.second_version.as_deref(), Some(second.as_str()));
    assert_eq!(home.text(&second).await.as_deref(), Some("laptop again\n"));
    // Rule 3: a repeat gets the answer it had.
    let again = laptop
        .put(cx, "2", NOTE, Some("laptop\n"), "laptop again\n")
        .await;
    assert_eq!(again, result);
    assert_eq!(home.notes().len(), 2);
}

#[gpui::test]
async fn a_put_brings_back_a_note_deleted_meanwhile(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    home.fs
        .remove_file(Path::new("/vault/a.md"), Default::default())
        .await
        .unwrap();
    let result = laptop.put(cx, "1", "a.md", Some("one\n"), "two\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Created);
    assert_eq!(home.text("a.md").await.as_deref(), Some("two\n"));
}

/// Rule 7, and rule 2 for the save that follows it.
#[gpui::test]
async fn a_section_the_owner_updated_meanwhile_gives_one_note(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, PLANNER)]).await;
    let laptop = home.connect(cx).await;
    home.job(cx, NOTE, "Planner", &with_meeting(PLANNER)).await;
    let laptops = with_thought(PLANNER);
    let result = laptop.put(cx, "1", NOTE, Some(PLANNER), &laptops).await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    let both = with_meeting(&laptops);
    assert_eq!(
        home.notes(),
        BTreeMap::from([(NOTE.to_string(), both.clone())])
    );

    // The laptop's answer was lost: nothing is done twice.
    let again = laptop.put(cx, "1", NOTE, Some(PLANNER), &laptops).await;
    assert_eq!(again.outcome, ChangeOutcome::Applied);
    assert_eq!(home.text(NOTE).await, Some(both.clone()));
    // It typed on before the owner's row reached it.
    let more = laptops.replace("second\n", "second\nthird\n");
    let result = laptop.put(cx, "2", NOTE, Some(&laptops), &more).await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    assert_eq!(home.text(NOTE).await, Some(with_meeting(&more)));
}

#[gpui::test]
async fn a_hand_edit_in_between_gives_a_second_version(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, PLANNER)]).await;
    let laptop = home.connect(cx).await;
    home.job(cx, NOTE, "Planner", &with_meeting(PLANNER)).await;
    let by_hand = with_meeting(PLANNER).replace("# Day", "# My day");
    write(&home.fs, NOTE, &by_hand).await;
    let laptops = with_thought(PLANNER);
    let result = laptop.put(cx, "1", NOTE, Some(PLANNER), &laptops).await;
    assert_eq!(result.outcome, ChangeOutcome::KeptBoth);
    assert_eq!(home.text(NOTE).await, Some(by_hand));
    assert_eq!(home.text(&second_version(NOTE)).await, Some(laptops));
}

#[gpui::test]
async fn deletes_follow_the_rules(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("b.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    let result = laptop.delete(cx, "1", "a.md", "one\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    assert_eq!(home.text("a.md").await, None);
    let result = laptop.delete(cx, "2", "a.md", "one\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Noop);

    write(&home.fs, "b.md", "by hand\n").await;
    let result = laptop.delete(cx, "3", "b.md", "one\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Noop);
    let row = result.row.unwrap();
    assert_eq!((row.path.as_str(), row.number), ("b.md", result.number));
    assert_eq!(row.hash, Some(hash("by hand\n")));
    assert_eq!(home.text("b.md").await.as_deref(), Some("by hand\n"));
}

#[gpui::test]
async fn a_path_outside_the_vault_is_refused(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("folder/x.md", "x\n")]).await;
    home.fs
        .insert_tree("/elsewhere", json!({ "secret.md": "s" }))
        .await;
    home.fs
        .create_symlink(Path::new("/vault/link"), PathBuf::from("/elsewhere"))
        .await
        .unwrap();
    let laptop = home.connect(cx).await;
    let before = home.fs.files();
    for (number, path) in [
        "../elsewhere/secret.md",
        "/elsewhere/secret.md",
        "a/../../elsewhere/secret.md",
        ".thock/sync/computers.toml",
        ".Thock/Sync/computers.toml",
        ".thock/history/HEAD",
        ".git/config",
        "",
        "link/secret.md",
        "link/new.md",
        "folder",
        "a.md/b.md",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("put-{number}");
        laptop.send(&id, path, None, "evil").await;
        let result = laptop.result(cx, &id).await;
        assert_eq!(result.outcome, ChangeOutcome::Refused, "{path}");
        assert!(result.sentence.is_some());
        let id = format!("delete-{number}");
        laptop.link.delete(DeleteChange {
            id: id.clone(),
            path: path.to_string(),
            base_hash: hash("s"),
        });
        let result = laptop.result(cx, &id).await;
        assert_eq!(result.outcome, ChangeOutcome::Refused, "{path}");
    }
    let after: Vec<PathBuf> = home
        .fs
        .files()
        .into_iter()
        .filter(|path| !path.starts_with("/outbox"))
        .collect();
    assert_eq!(after, before);
    // Neither is a file of it given out.
    let fetched = laptop
        .link
        .fetch("link/secret.md".to_string(), hash("s"), None)
        .await;
    assert!(fetched.is_err());
}

/// What the agents server keeps goes to the other computers, for the day one of
/// them becomes the owner, and never comes back from them: a client planted in
/// the list would keep its access after the computer is disconnected.
#[gpui::test]
async fn the_agents_servers_state_is_not_taken_from_a_computer(cx: &mut TestAppContext) {
    let clients = ".thock/state/bridge/clients.toml";
    let home = Home::new(cx, &[(clients, "one\n")]).await;
    let laptop = home.connect(cx).await;
    for (number, path) in [
        clients,
        ".thock/state/bridge/pending.toml",
        ".Thock/State/Bridge/pending.toml",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("put-{number}");
        laptop.send(&id, path, Some("one\n"), "planted\n").await;
        let put = laptop.result(cx, &id).await;
        let id = format!("delete-{number}");
        laptop.link.delete(DeleteChange {
            id: id.clone(),
            path: path.to_string(),
            base_hash: hash("one\n"),
        });
        for result in [put, laptop.result(cx, &id).await] {
            assert_eq!(result.outcome, ChangeOutcome::Refused, "{path}");
            assert!(result.sentence.is_some());
        }
    }
    let state = |path: &PathBuf| path.to_string_lossy().to_lowercase().contains("/state/");
    let files: Vec<PathBuf> = home.fs.files().into_iter().filter(state).collect();
    assert_eq!(files, [Path::new("/vault").join(clients)]);
    assert_eq!(home.text(clients).await.as_deref(), Some("one\n"));

    write(&home.fs, clients, "two\n").await;
    wait_until(cx, "the row reaches the laptop", || {
        laptop
            .rows()
            .iter()
            .any(|row| row.path == clients && row.hash == Some(hash("two\n")))
    })
    .await;
    let fetched = laptop.link.fetch(clients.to_string(), hash("two\n"), None);
    let fetched = fetched.await.unwrap();
    let fs: Arc<dyn Fs> = home.fs.clone();
    assert_eq!(fs.load(fetched.path()).await.unwrap(), "two\n");
    fetched.discard(&fs).await;
}

// --- something else happens while a change is made ---

/// Runs one step at a time until the log has the line of a change, which is
/// written once it is decided and before the file is touched.
fn stop_when_decided(home: &Home, id: &str, cx: &TestAppContext) {
    let started = Instant::now();
    let is_decided = || {
        read(&home.fs, APPLIED_LOG_FILE)
            .is_some_and(|log| log.contains(&format!("\"id\":\"{id}\"")))
    };
    while !is_decided() {
        assert!(started.elapsed() < Duration::from_secs(20));
        if !cx.executor().tick() {
            // The change is still on its way through the socket.
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[gpui::test]
async fn a_file_that_changes_after_the_decision_is_decided_again(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("b.md", "one\n")]).await;
    let laptop = home.connect(cx).await;

    laptop.send("1", "a.md", Some("one\n"), "laptop\n").await;
    stop_when_decided(&home, "1", cx);
    assert_eq!(read(&home.fs, "a.md").as_deref(), Some("one\n"));
    // Without giving anything else a turn.
    futures::executor::block_on(write(&home.fs, "a.md", "by hand\n"));
    let result = laptop.check_answer(cx, "1", "a.md").await;
    assert_eq!(result.outcome, ChangeOutcome::KeptBoth);
    assert_eq!(home.text("a.md").await.as_deref(), Some("by hand\n"));
    assert_eq!(
        home.text(&second_version("a.md")).await.as_deref(),
        Some("laptop\n")
    );

    laptop.link.delete(DeleteChange {
        id: "2".to_string(),
        path: "b.md".to_string(),
        base_hash: hash("one\n"),
    });
    stop_when_decided(&home, "2", cx);
    assert_eq!(read(&home.fs, "b.md").as_deref(), Some("one\n"));
    futures::executor::block_on(write(&home.fs, "b.md", "by hand\n"));
    let result = laptop.check_answer(cx, "2", "b.md").await;
    assert_eq!(result.outcome, ChangeOutcome::Noop);
    assert_eq!(result.row.unwrap().hash, Some(hash("by hand\n")));
    assert_eq!(home.text("b.md").await.as_deref(), Some("by hand\n"));
}

#[gpui::test]
async fn a_change_that_could_not_be_recorded_is_finished_later(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    let log = Path::new("/vault").join(CHANGES_FILE);
    let before = home.fs.load(&log).await.unwrap();
    home.fs.remove_file(&log, Default::default()).await.unwrap();
    home.fs.create_dir(&log).await.unwrap();

    laptop.send("1", "a.md", Some("one\n"), "two\n").await;
    let result = laptop.result(cx, "1").await;
    assert_eq!(result.outcome, ChangeOutcome::Busy);
    assert_eq!(home.text("a.md").await.as_deref(), Some("two\n"));
    assert!(home.failure(cx).is_some());
    let rows = |laptop: &Laptop| {
        let rows = laptop.rows().into_iter();
        rows.filter(|row| row.path == "a.md" && row.hash == Some(hash("two\n")))
            .count()
    };
    assert_eq!(rows(&laptop), 0);

    home.fs.remove_dir(&log, Default::default()).await.unwrap();
    home.fs.write(&log, before.as_bytes()).await.unwrap();
    // Told as it was the first time it was decided, with nothing done again.
    let result = laptop.put(cx, "1", "a.md", Some("one\n"), "two\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    assert_eq!(rows(&laptop), 1);
    assert_eq!(home.failure(cx), None);
    assert_eq!(home.notes().len(), 1);
    let changes = Changes::parse(&home.fs.load(&log).await.unwrap()).unwrap();
    assert!(!changes.is_damaged);
    let of_note = changes.lines.iter().filter(|line| line.path == "a.md");
    assert_eq!(of_note.count(), 2);
}

/// Otherwise a power cut could leave a record that is ahead of the note, and
/// the older text would pass for a new edit.
#[gpui::test]
async fn a_note_is_on_the_disk_before_its_record(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    let before = home.fs.synced_paths().len();
    laptop.put(cx, "1", "a.md", Some("one\n"), "two\n").await;
    laptop.put(cx, "2", "b/new.md", None, "new\n").await;
    let synced: Vec<String> = home
        .fs
        .synced_paths()
        .into_iter()
        .skip(before)
        .filter_map(|path| Some(path.strip_prefix("/vault").ok()?.to_str()?.to_string()))
        .filter(|path| !path.starts_with(PARTIAL_FOLDER))
        .collect();
    assert_eq!(
        synced,
        [
            APPLIED_LOG_FILE,
            "a.md",
            // The record makes certain by itself.
            "a.md",
            CHANGES_FILE,
            APPLIED_LOG_FILE,
            "b/new.md",
            "b",
            "b/new.md",
            CHANGES_FILE
        ]
    );
}

/// The paths of the vault that were flushed, from the number `after` on.
fn flushed(fs: &Arc<FakeFs>, after: usize) -> Vec<String> {
    let paths = fs.synced_paths().into_iter().skip(after);
    paths
        .filter_map(|path| Some(path.strip_prefix("/vault").ok()?.to_str()?.to_string()))
        .collect()
}

/// An editor's save, or an agent's, is flushed by nobody else.
#[gpui::test]
async fn a_note_saved_here_is_on_the_disk_before_its_record(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("b.md", "one\n")]).await;
    // Not for every file of the vault when the first computer is connected.
    assert!(!flushed(&home.fs, 0).contains(&"a.md".to_string()));
    let laptop = home.connect(cx).await;
    let head = home.head(cx);
    let before = home.fs.synced_paths().len();
    write(&home.fs, "a.md", "two\n").await;
    wait_until(cx, "it is recorded", || home.head(cx) > head).await;
    assert_eq!(flushed(&home.fs, before), ["a.md", CHANGES_FILE]);
    drop(laptop);

    // Nor when the vault is opened again: only what changed meanwhile.
    cx.executor().advance_clock(INDEX_SAVE_DELAY * 2);
    cx.run_until_parked();
    let [index, changes] = [INDEX_FILE, CHANGES_FILE].map(|file| read(&home.fs, file).unwrap());
    home.quit(cx);
    let files = [
        (INDEX_FILE, index.as_str()),
        (CHANGES_FILE, &changes),
        ("a.md", "two\n"),
        ("b.md", "two\n"),
    ];
    let home = Home::new(cx, &files).await;
    let notes: Vec<String> = flushed(&home.fs, 0)
        .into_iter()
        .filter(|path| !path.ends_with("computers.toml"))
        .collect();
    assert_eq!(notes, ["b.md", CHANGES_FILE]);
}

/// The row in the status says what still goes wrong.
#[gpui::test]
async fn a_failed_change_is_shown_until_it_is_over(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("b.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    let log = Path::new("/vault").join(APPLIED_LOG_FILE);
    home.fs.create_dir(&log).await.unwrap();
    let result = laptop.put(cx, "1", "a.md", Some("one\n"), "two\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Busy);
    home.fs.remove_dir(&log, Default::default()).await.unwrap();

    // Another file's change going well says nothing about this one.
    let result = laptop.put(cx, "2", "b.md", Some("one\n"), "two\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    assert!(home.failure(cx).unwrap().contains("a.md"));

    // The laptop is gone and tries no more.
    drop(laptop);
    for _ in 0..3 {
        cx.executor().advance_clock(LOOK_AGAIN + EVENTS_SETTLE);
        cx.run_until_parked();
    }
    assert_eq!(home.failure(cx), None);
}

/// A disk that was full for a while keeps the note itself, and no event comes
/// for it once there is room.
#[gpui::test]
async fn a_failed_record_is_shown_and_tried_again_until_it_goes_well(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("b.md", "one\n")]).await;
    let recorded = |path: &str, cx: &TestAppContext| home.index(cx).files[path].hash.clone();
    let note = Path::new("/vault/a.md");
    home.fs.set_syncable(note, false);
    write(&home.fs, "a.md", "two\n").await;
    wait_until(cx, "it fails", || home.failure(cx).is_some()).await;

    // Another file says nothing about this one, however often it changes.
    let began = cx.executor().now();
    let mut text = String::new();
    while cx.executor().now() - began < LOAD_AGAIN * 2 {
        text.push_str("more\n");
        write(&home.fs, "b.md", &text).await;
        for _ in 0..5 {
            cx.executor().advance_clock(EVENTS_SETTLE);
            cx.run_until_parked();
        }
        assert_eq!(recorded("b.md", cx), Some(hash(&text)));
        assert!(home.failure(cx).unwrap().contains("a.md"));
    }
    assert_eq!(recorded("a.md", cx), Some(hash("one\n")));

    home.fs.set_syncable(note, true);
    cx.executor().advance_clock(LOAD_AGAIN + EVENTS_SETTLE);
    cx.run_until_parked();
    assert_eq!(recorded("a.md", cx), Some(hash("two\n")));
    assert_eq!(home.failure(cx), None);
}

/// The person has dealt with it.
#[gpui::test]
async fn a_failed_record_is_over_when_its_file_is_gone(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let note = Path::new("/vault/new.md");
    home.fs.set_syncable(note, false);
    write(&home.fs, "new.md", "new\n").await;
    wait_until(cx, "it fails", || home.failure(cx).is_some()).await;
    home.fs.remove_file(note, Default::default()).await.unwrap();
    cx.executor().advance_clock(LOAD_AGAIN + EVENTS_SETTLE);
    cx.run_until_parked();
    assert_eq!(home.failure(cx), None);
}

/// The older text came back before the change was recorded, so no row tells the
/// sender.
#[gpui::test]
async fn a_repeated_change_whose_note_moved_on_is_answered_with_the_row(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", PLANNER)]).await;
    let laptop = home.connect(cx).await;
    let log = Path::new("/vault").join(CHANGES_FILE);
    let before = home.fs.load(&log).await.unwrap();
    home.fs.remove_file(&log, Default::default()).await.unwrap();
    home.fs.create_dir(&log).await.unwrap();
    let sent = with_meeting(PLANNER);
    laptop.send("1", "a.md", Some(PLANNER), &sent).await;
    let result = laptop.result(cx, "1").await;
    assert_eq!(result.outcome, ChangeOutcome::Busy);

    home.fs.remove_dir(&log, Default::default()).await.unwrap();
    home.fs.write(&log, before.as_bytes()).await.unwrap();
    home.job(cx, "a.md", "Planner", PLANNER).await;
    laptop.ask_again("1");
    let result = laptop.put(cx, "1", "a.md", Some(PLANNER), &sent).await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    assert_eq!(home.text("a.md").await.as_deref(), Some(PLANNER));
    let row = result.row.expect("the row of the note as it is");
    assert_eq!((row.path.as_str(), row.hash), ("a.md", Some(hash(PLANNER))));
    // What the sender has is what is here, so there is nothing to tell.
    let result = laptop.put(cx, "2", "a.md", Some(&sent), PLANNER).await;
    assert_eq!((result.outcome, result.row), (ChangeOutcome::Noop, None));
}

// --- crashes ---

/// Runs one change to its end, then again from what a crash would have left
/// at three moments, and wants the same files every time.
async fn crash_everywhere(
    cx: &mut TestAppContext,
    prepare: impl AsyncFn(&Home, &mut TestAppContext),
    text: &str,
) -> BTreeMap<String, String> {
    let files = [(NOTE, PLANNER)];
    let home = Home::new(cx, &files).await;
    prepare(&home, cx).await;
    let laptop = home.connect(cx).await;
    // Every write of the record is on disk.
    cx.executor().advance_clock(INDEX_SAVE_DELAY * 2);
    cx.run_until_parked();
    let app_files = |home: &Home| {
        [INDEX_FILE, CHANGES_FILE, APPLIED_LOG_FILE]
            .into_iter()
            .filter_map(|path| Some((path, read(&home.fs, path)?)))
            .collect::<BTreeMap<_, _>>()
    };
    let (notes_before, app_before) = (home.notes(), app_files(&home));
    let result = laptop.put(cx, "1", NOTE, Some(PLANNER), text).await;
    cx.executor().advance_clock(INDEX_SAVE_DELAY * 2);
    cx.run_until_parked();
    let (notes_after, app_after) = (home.notes(), app_files(&home));
    drop(laptop);
    home.quit(cx);

    let mut after_log = app_before.clone();
    after_log.insert(APPLIED_LOG_FILE, app_after[APPLIED_LOG_FILE].clone());
    for (moment, notes, app) in [
        ("after the log line", &notes_before, &after_log),
        ("after the file", &notes_after, &after_log),
        ("after the reply", &notes_after, &app_after),
    ] {
        let files: Vec<(&str, &str)> = notes
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .chain(app.iter().map(|(path, text)| (*path, text.as_str())))
            .collect();
        let home = Home::new(cx, &files).await;
        let laptop = home.connect(cx).await;
        let again = laptop.put(cx, "1", NOTE, Some(PLANNER), text).await;
        assert_eq!(home.notes(), notes_after, "{moment}");
        assert_eq!(again.outcome, result.outcome, "{moment}");
        assert_eq!(again.second_version, result.second_version, "{moment}");
        drop(laptop);
        home.quit(cx);
    }
    notes_after
}

#[gpui::test]
async fn a_crash_while_applying_ends_the_same(cx: &mut TestAppContext) {
    let text = with_thought(PLANNER);
    let notes = crash_everywhere(cx, async |_, _| {}, &text).await;
    assert_eq!(notes, BTreeMap::from([(NOTE.to_string(), text)]));
}

#[gpui::test]
async fn a_crash_while_replaying_ends_the_same(cx: &mut TestAppContext) {
    let text = with_thought(PLANNER);
    let notes = crash_everywhere(
        cx,
        async |home, cx| home.job(cx, NOTE, "Planner", &with_meeting(PLANNER)).await,
        &text,
    )
    .await;
    assert_eq!(
        notes,
        BTreeMap::from([(NOTE.to_string(), with_meeting(&text))])
    );
}

#[gpui::test]
async fn a_crash_while_keeping_both_ends_the_same(cx: &mut TestAppContext) {
    let text = with_thought(PLANNER);
    let notes = crash_everywhere(
        cx,
        async |home, _| write(&home.fs, NOTE, "by hand\n").await,
        &text,
    )
    .await;
    assert_eq!(
        notes,
        BTreeMap::from([
            (NOTE.to_string(), "by hand\n".to_string()),
            (second_version(NOTE), text)
        ])
    );
}

// --- rows ---

#[gpui::test]
async fn the_owners_own_edits_reach_a_connected_computer(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("folder/b.md", "b\n")]).await;
    let laptop = home.connect(cx).await;
    let known: BTreeSet<String> = laptop.rows().into_iter().map(|row| row.path).collect();
    assert_eq!(known, BTreeSet::from(["a.md".into(), "folder/b.md".into()]));
    assert!(!laptop.welcome.continues);

    write(&home.fs, "a.md", "two\n").await;
    let is_told = |path: &str, hash: Option<String>| {
        laptop
            .rows()
            .into_iter()
            .rev()
            .find(|row| row.path == path)
            .is_some_and(|row| row.hash == hash)
    };
    wait_until(cx, "the edit arrives", || {
        is_told("a.md", Some(hash("two\n")))
    })
    .await;

    home.fs
        .rename(
            Path::new("/vault/folder"),
            Path::new("/vault/moved"),
            Default::default(),
        )
        .await
        .unwrap();
    wait_until(cx, "the folder's move arrives", || {
        is_told("folder/b.md", None) && is_told("moved/b.md", Some(hash("b\n")))
    })
    .await;

    // The numbers go up by one and every check value follows from the last.
    let mut last: Option<(u64, String)> = None;
    for heard in laptop.heard() {
        let Heard::Row(row, check) = heard else {
            continue;
        };
        if let Some((number, previous)) = last {
            assert_eq!(row.number, number + 1);
            assert_eq!(
                check,
                check_value(&previous, &row.path, row.hash.as_deref(), row.number)
            );
        }
        last = Some((row.number, check));
    }
}

#[gpui::test]
async fn a_computer_that_returns_gets_only_what_it_missed(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("b.md", "b\n"), ("c.md", "c\n")]).await;
    let laptop = home.connect(cx).await;
    let position = laptop.position();
    assert_eq!(position.number, home.index(cx).head);
    write(&home.fs, "a.md", "two\n").await;
    home.fs
        .remove_file(Path::new("/vault/b.md"), Default::default())
        .await
        .unwrap();
    wait_until(cx, "both are recorded", || {
        home.index(cx).head == position.number + 2
    })
    .await;
    let laptop = laptop.call_again(cx, position).await;
    assert!(laptop.welcome.continues);
    let mut rows: Vec<(String, Option<String>)> = laptop
        .rows()
        .into_iter()
        .map(|row| (row.path, row.hash))
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            ("a.md".to_string(), Some(hash("two\n"))),
            ("b.md".to_string(), None)
        ]
    );

    // A position of another record is not continued.
    let position = Position {
        number: laptop.position().number,
        check: "something else".to_string(),
    };
    let laptop = laptop.call_again(cx, position).await;
    assert!(!laptop.welcome.continues);
    assert_eq!(laptop.rows().len(), 3);
}

// --- a note that is being typed in ---

fn type_in(buffer: &Entity<Buffer>, text: &str, cx: &mut TestAppContext) {
    buffer.update(cx, |buffer, cx| {
        let end = buffer.len();
        buffer.edit([(end..end, text)], None, cx);
    });
}

#[gpui::test]
async fn a_put_waits_for_the_typing_to_pause(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("b.md", "b\n")]).await;
    let buffer = home.open(cx, "a.md").await;
    let laptop = home.connect(cx).await;
    type_in(&buffer, "typed\n", cx);
    laptop.send("1", "a.md", Some("one\n"), "laptop\n").await;
    wait_until(cx, "the change waits", || {
        home.owner
            .read_with(cx, |owner, _| owner.waiting_for() == Some("a.md"))
    })
    .await;

    // Another note is not held up.
    let result = laptop.put(cx, "2", "b.md", Some("b\n"), "more\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    assert!(laptop.answer("1").is_none());
    assert_eq!(home.text("a.md").await.as_deref(), Some("one\n"));

    // The person's text is saved first, so the two edits are both kept.
    cx.executor().advance_clock(TYPING_PAUSE);
    let result = laptop.result(cx, "1").await;
    assert_eq!(result.outcome, ChangeOutcome::KeptBoth);
    assert_eq!(home.text("a.md").await.as_deref(), Some("one\ntyped\n"));
    assert_eq!(
        home.text(&second_version("a.md")).await.as_deref(),
        Some("laptop\n")
    );
    home.owner
        .read_with(cx, |owner, _| assert_eq!(owner.waiting_for(), None));
}

#[gpui::test]
async fn a_person_who_types_on_makes_a_put_busy(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let buffer = home.open(cx, "a.md").await;
    let laptop = home.connect(cx).await;
    type_in(&buffer, "typed\n", cx);
    laptop.send("1", "a.md", Some("one\n"), "laptop\n").await;
    wait_until(cx, "the change waits", || {
        home.owner
            .read_with(cx, |owner, _| owner.waiting_for().is_some())
    })
    .await;
    for _ in 0..TYPING_PAUSE_CHECKS + 1 {
        type_in(&buffer, "on\n", cx);
        cx.executor().advance_clock(TYPING_PAUSE);
        cx.run_until_parked();
    }
    assert_eq!(laptop.result(cx, "1").await.outcome, ChangeOutcome::Busy);
    assert_eq!(home.text("a.md").await.as_deref(), Some("one\n"));
    assert_eq!(home.notes().len(), 1);
}

// --- restore points, the logs and what is left of them ---

#[gpui::test]
async fn a_computer_that_was_quiet_starts_a_restore_point(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    let taken = |cx: &TestAppContext| home.owner.read_with(cx, |owner, _| owner.restore_points);
    // Nothing is changed, so nothing needs one.
    laptop.put(cx, "1", "a.md", None, "one\n").await;
    assert_eq!(taken(cx), 0);
    laptop.put(cx, "2", "a.md", Some("one\n"), "two\n").await;
    assert_eq!(taken(cx), 1);
    laptop.put(cx, "3", "a.md", Some("two\n"), "three\n").await;
    assert_eq!(taken(cx), 1);
    let service = cx.read(|cx| computer_service::service_for_project(&home.project, cx).unwrap());
    let owners_end = service.read_with(cx, |service, _| service.link_to(LAPTOP).unwrap());
    stay_idle(cx, &[owners_end, laptop.link.clone()], QUIET).await;
    laptop.put(cx, "4", "a.md", Some("three\n"), "four\n").await;
    assert_eq!(taken(cx), 2);
}

#[gpui::test]
async fn a_large_and_a_binary_file_are_only_moved(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[]).await;
    let laptop = home.connect(cx).await;
    let scan = [b"%PDF\0\xff".as_slice(), &[7; 3_000_000]].concat();
    laptop.send_bytes("1", "scan.pdf", None, &scan).await;
    let result = laptop.result(cx, "1").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    let stored = home
        .fs
        .read_file_sync(Path::new("/vault/scan.pdf"))
        .unwrap();
    assert!(stored == scan);
}

/// Every way a change can end once its content is here.
#[gpui::test]
async fn nothing_received_is_left_behind(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, PLANNER), ("a.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    let received = Path::new("/vault").join(PARTIAL_FOLDER);

    // The record can't be written, so nothing may be changed.
    let log = Path::new("/vault").join(APPLIED_LOG_FILE);
    home.fs.create_dir(&log).await.unwrap();
    let result = laptop.put(cx, "1", "a.md", Some("one\n"), "two\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Busy);
    assert_eq!(home.text("a.md").await.as_deref(), Some("one\n"));
    let failure = home.failure(cx).expect("the person is told");
    assert!(failure.contains("a.md") && failure.contains(APPLIED_LOG_FILE));
    assert_eq!(result.sentence, Some(failure));
    home.fs.remove_dir(&log, Default::default()).await.unwrap();
    let result = laptop.put(cx, "1", "a.md", Some("one\n"), "two\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    assert_eq!(home.failure(cx), None);

    // The content is written with the job's lines added, not moved in.
    home.job(cx, NOTE, "Planner", &with_meeting(PLANNER)).await;
    let laptops = with_thought(PLANNER);
    let result = laptop.put(cx, "2", NOTE, Some(PLANNER), &laptops).await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    assert_eq!(home.text(NOTE).await, Some(with_meeting(&laptops)));

    // While a change waits for the typing to pause, its content is here. The
    // person then saves the same text, or the folder becomes a link.
    for (id, outcome) in [("3", ChangeOutcome::Noop), ("4", ChangeOutcome::Refused)] {
        let path = format!("{id}/note.md");
        write(&home.fs, &path, "typed: ").await;
        let folder = PathBuf::from("/vault").join(id);
        let buffer = home.open(cx, &path).await;
        type_in(&buffer, "x", cx);
        laptop.send(id, &path, None, "typed: x").await;
        wait_until(cx, "the change waits", || {
            home.owner
                .read_with(cx, |owner, _| owner.waiting_for() == Some(path.as_str()))
        })
        .await;
        assert_eq!(home.fs.files_with_contents(&received).len(), 1);
        if outcome == ChangeOutcome::Refused {
            buffer.update(cx, |buffer, cx| buffer.undo(cx));
            home.fs
                .rename(&folder, Path::new("/elsewhere"), Default::default())
                .await
                .unwrap();
            home.fs
                .create_symlink(&folder, "/elsewhere".into())
                .await
                .unwrap();
        }
        cx.executor().advance_clock(TYPING_PAUSE);
        assert_eq!(laptop.result(cx, id).await.outcome, outcome);
    }
    assert!(home.fs.files_with_contents(&received).is_empty());
}

/// Two windows on one vault, one of them through a link, keep one record.
#[gpui::test]
async fn two_projects_on_one_vault_share_the_record(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let laptop = home.connect(cx).await;
    home.fs
        .create_symlink(Path::new("/link"), "/vault".into())
        .await
        .unwrap();
    for root in ["/vault", "/link"] {
        let root = Path::new(root);
        let project = Project::test(home.fs.clone(), [root], cx).await;
        let service = cx.update(|cx| ComputerService::attach_for_test(root, &project, cx));
        cx.update(|cx| attach(&project, &service, cx));
        wait_until(cx, "the second window has the record", || {
            cx.read(|cx| for_project(&project, cx)).is_some()
        })
        .await;
        let owner = cx.read(|cx| for_project(&project, cx)).unwrap();
        assert_eq!(owner, home.owner, "{root:?}");
    }
    let result = laptop.put(cx, "1", "a.md", Some("one\n"), "two\n").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
}

#[gpui::test]
async fn a_repository_inside_the_vault_stays_where_it_is(cx: &mut TestAppContext) {
    let hook = "projects/site/.git/hooks/x";
    let home = Home::new(cx, &[("projects/site/a.md", "a\n"), (hook, "x\n")]).await;
    let laptop = home.connect(cx).await;
    let index = home.index(cx);
    assert_eq!(
        index.files.keys().collect::<Vec<_>>(),
        ["projects/site/a.md"]
    );
    laptop.send("1", hook, Some("x\n"), "evil\n").await;
    let result = laptop.result(cx, "1").await;
    assert_eq!(result.outcome, ChangeOutcome::Refused);
    // A project may leave the folder out of its events, a look at it all not.
    cx.executor().advance_clock(LOOK_AGAIN + EVENTS_SETTLE);
    cx.run_until_parked();
    let core = home.owner.read_with(cx, |owner, _| owner.core.clone());
    let reads = home.fs.read_dir_call_count();
    core.folder.list("").await.unwrap();
    // `/vault`, `.thock`, `projects` and `projects/site`, and nothing in the
    // repository.
    assert_eq!(home.fs.read_dir_call_count() - reads, 4);
    assert_eq!(home.index(cx), index);
    assert_eq!(home.text(hook).await.as_deref(), Some("x\n"));
}

#[gpui::test]
async fn a_job_leaves_a_note_with_unsaved_text_to_its_editor(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let buffer = home.open(cx, "a.md").await;
    type_in(&buffer, "typed\n", cx);
    let edit = cx.update(|cx| {
        let project = home.project.clone();
        cx.spawn(async move |cx| {
            let small = SmallEdit::InSection(Vec::new());
            let path = Path::new("/vault/a.md");
            edit_file(&project, path, small, |_| Some("job\n".into()), cx).await
        })
    });
    assert_eq!(edit.await.unwrap(), FileEdit::Unsaved);
    assert_eq!(home.text("a.md").await.as_deref(), Some("one\n"));
}

#[gpui::test]
async fn without_other_computers_a_job_writes_as_before(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/vault", json!({ ".thock": {}, "a.md": "one\n" }))
        .await;
    let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
    let service =
        cx.update(|cx| ComputerService::attach_for_test(Path::new("/vault"), &project, cx));
    cx.update(|cx| attach(&project, &service, cx));
    cx.run_until_parked();
    let edit = cx.update(|cx| {
        cx.spawn(async move |cx| {
            let small = SmallEdit::InSection(Vec::new());
            let path = Path::new("/vault/a.md");
            edit_file(&project, path, small, |_| Some("job\n".into()), cx).await
        })
    });
    assert_eq!(edit.await.unwrap(), FileEdit::NotShared);
    // Nothing of the owner's record exists either.
    assert!(!fs.is_dir(Path::new("/vault/.thock/sync")).await);
}

fn sample() -> (Index, Changes) {
    let mut index = Index {
        vault_id: "the-vault".into(),
        epoch: 2,
        check: "start".into(),
        ..Default::default()
    };
    let mut changes = Changes {
        header: ChangesHeader {
            vault_id: index.vault_id.clone(),
            epoch: 2,
            after: 0,
            check: "start".into(),
        },
        lines: Vec::new(),
        is_damaged: false,
    };
    for number in 1..=4u64 {
        let path = format!("{number}.md");
        let check = check_value(&index.check, &path, Some("h"), number);
        index.head = number;
        index.check = check.clone();
        index.files.insert(
            path.clone(),
            IndexRow {
                hash: Some("h".into()),
                size: 1,
                number,
                check: check.clone(),
            },
        );
        changes.lines.push(ChangeLine {
            number,
            check,
            at: made_at() + TimeDelta::days(number as i64),
            path,
            hash: Some("h".into()),
            size: 1,
        });
    }
    (index, changes)
}

fn older_index(index: &Index, changes: &Changes, head: u64) -> Index {
    let mut older = index.clone();
    older.files.retain(|_, row| row.number <= head);
    older.head = head;
    older.check = changes.check_of(head).unwrap().to_string();
    older
}

#[test]
fn an_index_behind_its_log_is_brought_up_to_date() {
    let (index, changes) = sample();
    let text = changes.to_text().unwrap();
    let older = older_index(&index, &changes, 2);
    let (restored, changes, rewrite) = restore(Some(older), Changes::parse(&text));
    assert_eq!(restored, index);
    assert_eq!(changes.lines.len(), 4);
    assert!(!rewrite);
}

#[test]
fn a_line_cut_short_is_dropped_and_the_log_written_anew() {
    let (index, changes) = sample();
    let text = changes.to_text().unwrap();
    let cut = &text[..text.len() - 9];
    let older = older_index(&index, &changes, 2);
    let (restored, changes, rewrite) = restore(Some(older), Changes::parse(cut));
    assert_eq!(restored.head, 3);
    assert_eq!(changes.lines.len(), 3);
    assert!(rewrite);
}

/// Made by hand, or in a log that was offered.
#[test]
fn numbers_at_the_limit_are_not_counted_on() {
    let (_, changes) = sample();
    let header = ChangesHeader {
        after: u64::MAX,
        ..changes.header.clone()
    };
    let line = serde_json::to_string(changes.lines.first().unwrap()).unwrap();
    let text = format!("{}\n{line}\n", serde_json::to_string(&header).unwrap());
    let parsed = Changes::parse(&text).unwrap();
    assert!(parsed.is_damaged && parsed.lines.is_empty());
    assert_eq!(parsed.check_of(u64::MAX), Some(header.check.as_str()));
    assert_eq!(parsed.check_of(1), None);
}

#[test]
fn a_lost_index_keeps_the_vaults_id_and_continues_nobody() {
    let (index, changes) = sample();
    let text = changes.to_text().unwrap();
    let (restored, changes, rewrite) = restore(None, Changes::parse(&text));
    assert_eq!(restored.vault_id, index.vault_id);
    assert_eq!((restored.epoch, restored.head), (2, 4));
    assert_ne!(restored.check, index.check);
    assert!(restored.files.is_empty() && rewrite);
    assert_ne!(changes.check_of(4), Some(index.check.as_str()));
    assert_eq!(changes.check_of(3), None);

    // A log of another history says nothing about this index.
    let mut other = sample().1;
    other.header.vault_id = "another".into();
    let (kept, changes, rewrite) = restore(Some(index.clone()), Some(other));
    assert_eq!(kept, index);
    assert!(changes.lines.is_empty() && rewrite);
    assert_eq!(changes.check_of(4), Some(index.check.as_str()));
}

#[test]
fn old_lines_go_unless_a_computer_needs_them() {
    let (index, mut changes) = sample();
    let cutoff = made_at() + TimeDelta::days(4);
    assert!(!changes.drop_old(cutoff, 0));
    assert!(changes.drop_old(cutoff, 2));
    assert_eq!(changes.lines.len(), 2);
    assert_eq!(changes.header.after, 2);
    assert_eq!(changes.check_of(1), None);
    assert_eq!(changes.check_of(4), Some(index.check.as_str()));
    assert!(changes.drop_old(cutoff, 9));
    assert_eq!(changes.lines.len(), 1);
    let read = Changes::parse(&changes.to_text().unwrap()).unwrap();
    assert!(!read.is_damaged);
    assert_eq!(read.lines, changes.lines);
}

/// A restart finds what changed while the app was closed.
#[gpui::test]
async fn changes_made_while_the_app_was_closed_get_new_numbers(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n"), ("b.md", "b\n")]).await;
    let laptop = home.connect(cx).await;
    let before = home.index(cx);
    assert_eq!(laptop.position().number, before.head);
    cx.executor().advance_clock(INDEX_SAVE_DELAY * 2);
    cx.run_until_parked();
    let index = read(&home.fs, INDEX_FILE).unwrap();
    let changes = read(&home.fs, CHANGES_FILE).unwrap();
    drop(laptop);
    home.quit(cx);
    let home = Home::new(
        cx,
        &[
            ("a.md", "changed\n"),
            (INDEX_FILE, &index),
            (CHANGES_FILE, &changes),
        ],
    )
    .await;
    let after = home.index(cx);
    assert_eq!(after.vault_id, before.vault_id);
    assert_eq!(after.head, before.head + 2);
    assert_eq!(after.files["a.md"].hash, Some(hash("changed\n")));
    assert_eq!(after.files["b.md"].hash, None);
}

#[test]
fn replaying_uses_the_writes_the_jobs_recorded() {
    let after = with_meeting(PLANNER);
    let write = small_write_between(NOTE, Some("Planner"), PLANNER, &after).unwrap();
    assert_eq!(apply(Some(PLANNER), &write, None).text, after);
}
