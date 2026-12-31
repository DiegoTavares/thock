//! Both computers for real: an owner on `/vault` and an editing computer on
//! `/copy`, each with its own `FakeFs` and project, connected over a loopback
//! socket that these tests can cut.

use super::*;
use crate::computer_link::tests::{FAST, pass, wait_at, wait_until};
use crate::computer_service::tests::TestKeychain;
use crate::computer_service::{ListenerState, service_for_project};
use crate::owner_sync::tests::{Home, hash, write as write_home};
use fs::FakeFs;
use gpui::TestAppContext;
use language::Buffer;
use serde_json::json;
use std::cell::RefCell;
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use thock_sync_core::is_second_version_path;

pub(crate) const LAPTOP: &str = "work-laptop";
const NOTE: &str = "daily/2026-12-30.md";

// --- the wire between them ---

const NO_LIMIT: u64 = u64::MAX;

#[derive(Default)]
struct CableState {
    /// The owner's port; nothing gets through without it.
    owner: Mutex<Option<u16>>,
    streams: Mutex<Vec<TcpStream>>,
    /// What has gone to the owner and come back from it.
    carried: [AtomicU64; 2],
    /// The bytes each way before the connection is cut, once.
    limits: [AtomicU64; 2],
    is_gone: AtomicBool,
}

/// A port that leads to the owner until it is cut.
pub(crate) struct Cable {
    pub port: u16,
    state: Arc<CableState>,
}

impl Cable {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(CableState::default());
        for limit in &state.limits {
            limit.store(NO_LIMIT, Ordering::SeqCst);
        }
        std::thread::spawn({
            let state = state.clone();
            move || {
                for caller in listener.incoming() {
                    if state.is_gone.load(Ordering::SeqCst) {
                        return;
                    }
                    let owner = *lock(&state.owner);
                    let (Ok(caller), Some(owner)) = (caller, owner) else {
                        continue;
                    };
                    let Ok(owner) = TcpStream::connect(("127.0.0.1", owner)) else {
                        continue;
                    };
                    for stream in [&caller, &owner] {
                        stream.set_nodelay(true).unwrap();
                        lock(&state.streams).push(stream.try_clone().unwrap());
                    }
                    let back = (owner.try_clone().unwrap(), caller.try_clone().unwrap());
                    for (way, (from, to)) in [(caller, owner), back].into_iter().enumerate() {
                        let state = state.clone();
                        std::thread::spawn(move || state.carry(way, from, to));
                    }
                }
            }
        });
        Self { port, state }
    }

    pub fn lead_to(&self, home: &Home, cx: &TestAppContext) {
        let port = cx.read(|cx| {
            let service = service_for_project(&home.project, cx).unwrap();
            match service.read(cx).listener_state() {
                ListenerState::Open { port } => *port,
                state => panic!("the owner doesn't listen: {state:?}"),
            }
        });
        *lock(&self.state.owner) = Some(port);
    }

    /// The owner is out of reach until [`Self::lead_to`].
    pub fn cut(&self) {
        *lock(&self.state.owner) = None;
        self.state.drop_all();
    }

    fn carried(&self) -> [u64; 2] {
        [0, 1].map(|way| self.state.carried[way].load(Ordering::SeqCst))
    }

    /// Cuts the connection after this many more bytes one way, once.
    fn cut_after(&self, way: usize, bytes: u64) {
        self.state.limits[way].store(bytes, Ordering::SeqCst);
    }

    fn was_cut(&self, way: usize) -> bool {
        self.state.limits[way].load(Ordering::SeqCst) == NO_LIMIT
    }
}

impl Drop for Cable {
    fn drop(&mut self) {
        self.state.is_gone.store(true, Ordering::SeqCst);
        self.cut();
        // The listener notices on its next caller.
        TcpStream::connect(("127.0.0.1", self.port)).ok();
    }
}

impl CableState {
    fn drop_all(&self) {
        for stream in lock(&self.streams).drain(..) {
            // It may have been closed already.
            stream.shutdown(Shutdown::Both).ok();
        }
    }

    fn carry(&self, way: usize, mut from: TcpStream, mut to: TcpStream) {
        let mut buffer = [0; 16 * 1024];
        while let Ok(count) = from.read(&mut buffer) {
            let limit = self.limits[way].load(Ordering::SeqCst);
            let allowed = usize::try_from(limit).unwrap_or(usize::MAX).min(count);
            if count == 0 || to.write_all(&buffer[..allowed]).is_err() {
                break;
            }
            self.carried[way].fetch_add(allowed as u64, Ordering::SeqCst);
            if limit == NO_LIMIT {
                continue;
            }
            if allowed < count || allowed as u64 == limit {
                self.limits[way].store(NO_LIMIT, Ordering::SeqCst);
                self.drop_all();
                return;
            }
            self.limits[way].store(limit - allowed as u64, Ordering::SeqCst);
        }
        from.shutdown(Shutdown::Both).ok();
        to.shutdown(Shutdown::Both).ok();
    }
}

// --- the editing computer ---

pub(crate) struct Copy {
    pub fs: Arc<FakeFs>,
    pub root: PathBuf,
    pub project: Entity<Project>,
    pub editor: Entity<EditorSync>,
    /// Every notice shown.
    said: Rc<RefCell<Vec<String>>>,
}

pub(crate) async fn new_invite(home: &Home, cx: &mut TestAppContext) -> ComputerInvite {
    let service = cx
        .read(|cx| service_for_project(&home.project, cx))
        .unwrap();
    service
        .update(cx, |service, cx| service.begin_link(cx))
        .await
        .unwrap()
}

/// An empty folder of its own computer.
pub(crate) async fn empty_folder(cx: &mut TestAppContext, root: &str) -> Arc<FakeFs> {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(root, json!({})).await;
    fs
}

pub(crate) async fn join_folder(
    cx: &mut TestAppContext,
    home: &Home,
    cable: &Cable,
    fs: &Arc<FakeFs>,
    root: &str,
    name: &str,
) -> Result<Joined> {
    let mut invite = new_invite(home, cx).await;
    cable.lead_to(home, cx);
    invite.port = cable.port;
    let (fs, root, name) = (fs.clone(), PathBuf::from(root), name.to_string());
    cx.update(|cx| join(invite, root, name, fs, cx)).await
}

impl Copy {
    /// Joins an empty folder and waits until everything is here.
    pub async fn join(cx: &mut TestAppContext, home: &Home, cable: &Cable) -> Self {
        Self::join_as(cx, home, cable, "/copy", LAPTOP).await
    }

    pub async fn join_as(
        cx: &mut TestAppContext,
        home: &Home,
        cable: &Cable,
        root: &str,
        name: &str,
    ) -> Self {
        let fs = empty_folder(cx, root).await;
        let joined = join_folder(cx, home, cable, &fs, root, name).await.unwrap();
        assert_eq!(joined.owner, "home-server");
        let copy = Self::open(cx, fs, root, name).await;
        copy.in_step(cx, home).await;
        copy
    }

    /// Opens the app on the folder.
    pub async fn open(cx: &mut TestAppContext, fs: Arc<FakeFs>, root: &str, name: &str) -> Self {
        let project = Project::test(fs.clone(), [Path::new(root)], cx).await;
        Self::over(cx, fs, project, root, name).await
    }

    /// Opens the copy that is in an open project.
    pub async fn over(
        cx: &mut TestAppContext,
        fs: Arc<FakeFs>,
        project: Entity<Project>,
        root: &str,
        name: &str,
    ) -> Self {
        let root = PathBuf::from(root);
        cx.update(|cx| vault_role::attach(&project, cx));
        cx.update(|cx| vault_role::reload(&project, cx)).await;
        let service =
            cx.update(|cx| ComputerService::attach_for_test_as(name, &root, &project, cx));
        cx.update(|cx| attach(&project, &service, cx));
        wait_until(cx, "the copy is opened", || {
            cx.read(|cx| for_project(&project, cx)).is_some()
        })
        .await;
        let editor = cx.read(|cx| for_project(&project, cx)).unwrap();
        let said = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let said = said.clone();
            cx.subscribe(&editor, move |_, event: &ManualSyncFinished, _| {
                said.borrow_mut().push(event.message.to_string())
            })
            .detach();
        });
        Self {
            fs,
            root,
            project,
            editor,
            said,
        }
    }

    /// Ends the app, with nothing of it left running.
    pub async fn quit(self, cx: &mut TestAppContext) -> Arc<FakeFs> {
        let Self {
            fs,
            project,
            editor,
            ..
        } = self;
        let id = project.entity_id();
        let weak = editor.downgrade();
        drop((project, editor));
        cx.update(|cx| {
            detach(id, cx);
            crate::computer_service::close_for_test(id, cx);
            vault_role::detach_for_test(id, cx);
        });
        cx.run_until_parked();
        weak.assert_released();
        fs
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    pub async fn write(&self, path: &str, text: &str) {
        let path = self.path(path);
        self.fs.create_dir(path.parent().unwrap()).await.unwrap();
        self.fs.write(&path, text.as_bytes()).await.unwrap();
    }

    pub async fn delete(&self, path: &str) {
        let options = RemoveOptions::default();
        self.fs
            .remove_file(&self.path(path), options)
            .await
            .unwrap();
    }

    pub fn text(&self, path: &str) -> Option<String> {
        let bytes = self.fs.read_file_sync(self.path(path)).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Every file that travels.
    pub fn files(&self) -> BTreeMap<String, String> {
        files_of(&self.fs, &self.root)
    }

    pub fn status(&self, cx: &TestAppContext) -> CopyStatus {
        self.editor
            .read_with(cx, |editor, _| editor.status(Utc::now()))
    }

    fn said(&self) -> Vec<String> {
        self.said.borrow().clone()
    }

    fn base(&self, cx: &TestAppContext, path: &str) -> Option<String> {
        self.editor.read_with(cx, |editor, _| {
            let state = editor.state.computer.paths().get(path)?;
            state.base().map(str::to_string)
        })
    }

    /// Waits until both have the same files and nothing is on its way.
    pub async fn in_step(&self, cx: &TestAppContext, home: &Home) {
        // The next call can be half a minute away.
        wait_at(FAST, cx, "both computers are in step", || {
            self.is_in_step(cx, home)
        });
    }

    fn is_in_step(&self, cx: &TestAppContext, home: &Home) -> bool {
        let status = self.status(cx);
        let is_calm = status.is_connected && status.waiting == 0 && status.arriving == 0;
        let is_reconciling = self
            .editor
            .read_with(cx, |editor, _| editor.state.computer.is_reconciling());
        is_calm && !is_reconciling && self.files() == files_of(&home.fs, Path::new("/vault"))
    }

    async fn open_note(&self, cx: &mut TestAppContext, path: &str) -> Entity<Buffer> {
        let path = self.path(path);
        self.project
            .update(cx, |project, cx| project.open_local_buffer(path, cx))
            .await
            .unwrap()
    }
}

fn files_of(fs: &Arc<FakeFs>, root: &Path) -> BTreeMap<String, String> {
    fs.files()
        .into_iter()
        .filter_map(|path| {
            let inside = path.strip_prefix(root).ok()?.to_str()?.to_string();
            let bytes = fs.read_file_sync(&path).ok()?;
            travels(&inside).then(|| (inside, String::from_utf8_lossy(&bytes).into_owned()))
        })
        .collect()
}

fn type_at_end(buffer: &Entity<Buffer>, text: &str, cx: &mut TestAppContext) {
    buffer.update(cx, |buffer, cx| {
        let end = buffer.len();
        buffer.edit([(end..end, text)], None, cx);
    });
}

async fn save(copy: &Copy, buffer: &Entity<Buffer>, cx: &mut TestAppContext) {
    copy.project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
}

fn second_versions(files: &BTreeMap<String, String>) -> Vec<(&str, &str)> {
    files
        .iter()
        .filter(|(path, _)| is_second_version_path(path))
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect()
}

// --- what goes across ---

#[gpui::test]
async fn joining_an_empty_folder_brings_the_whole_vault(cx: &mut TestAppContext) {
    let large = "a long line of a large file\n".repeat(50_000);
    let home = Home::new(
        cx,
        &[
            (".thock/config.toml", "schema = 1\n"),
            (NOTE, "today\n"),
            ("scan.pdf", &large),
        ],
    )
    .await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    assert_eq!(copy.files(), home_files(&home));
    assert_eq!(copy.text("scan.pdf").as_deref(), Some(large.as_str()));
    let role = cx.read(|cx| vault_role::vault_role(&copy.project, cx));
    assert_eq!(role, Some(crate::vault_role::tests::editor()));
    let state = copy.text(STATE_FILE).unwrap();
    assert!(state.contains(r#""role":"editor""#));
}

#[gpui::test]
async fn a_new_copy_becomes_a_vault_once_its_notes_are_here(cx: &mut TestAppContext) {
    // Too long to come along with its row.
    let long = "a line of a long note\n".repeat(40_000);
    let files = [
        (".thock/config.toml", "schema = 1\n"),
        (NOTE, "today\n"),
        ("long.md", &long),
        ("scan.pdf", "%PDF"),
    ];
    let home = Home::new(cx, &files).await;
    let cable = Cable::new();
    let fs = empty_folder(cx, "/copy").await;
    join_folder(cx, &home, &cable, &fs, "/copy", LAPTOP)
        .await
        .unwrap();
    let project = Project::test(fs.clone(), [Path::new("/copy")], cx).await;
    let looked = Rc::new(RefCell::new(0));
    cx.update(|cx| {
        let looked = looked.clone();
        cx.subscribe(&project, move |_, event, _| {
            if matches!(event, project::Event::WorktreeAdded(_)) {
                *looked.borrow_mut() += 1;
            }
        })
        .detach();
    });
    let copy = Copy::over(cx, fs, project, "/copy", LAPTOP).await;
    wait_until(cx, "the settings are here", || {
        let files = copy.files();
        if !files.contains_key(".thock/config.toml") {
            return false;
        }
        assert!(files.contains_key(NOTE) && files.contains_key("long.md"));
        true
    })
    .await;
    copy.in_step(cx, &home).await;
    assert_eq!(*looked.borrow(), 1);
}

#[gpui::test]
async fn notes_come_first_and_the_smallest_first(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let order = copy.editor.update(cx, |editor, _| {
        for (path, size) in [
            ("scan.pdf", 1),
            ("large.md", 5_000_000),
            ("small.md", 300_000),
            (".thock/config.toml", 1),
            ("medium.md", 400_000),
            ("film.mov", 9_000_000),
        ] {
            editor
                .sizes
                .insert(path.to_string(), (path.to_string(), size));
            editor.want(path.to_string(), path.to_string());
        }
        let mut order = Vec::new();
        while let Some((path, _)) = editor.next_wanted() {
            editor.wanted.remove(&path);
            order.push(path);
        }
        order
    });
    assert_eq!(
        order,
        [
            "small.md",
            "medium.md",
            "large.md",
            ".thock/config.toml",
            "scan.pdf",
            "film.mov"
        ]
    );
}

#[gpui::test]
async fn a_large_file_goes_on_where_it_was_cut(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let large = "a line of a large file\n".repeat(150_000);
    let [_, before] = cable.carried();
    cable.cut_after(1, large.len() as u64 * 3 / 4);
    write_home(&home.fs, "large.txt", &large).await;
    wait_until(cx, "it is here", || copy.files().len() == 2).await;
    copy.in_step(cx, &home).await;
    assert!(cable.was_cut(1));
    let [_, after] = cable.carried();
    let carried = (after - before) as f64 / large.len() as f64;
    assert!(carried < 1.5, "carried {carried} times its size");
    assert!(
        copy.fs
            .files()
            .iter()
            .all(|path| { !path.starts_with(Path::new("/copy").join(PARTIAL_FOLDER)) })
    );
}

/// A note the owner is typing in: its own rule waits thirty seconds, says
/// `busy`, and the change is sent again.
#[gpui::test]
async fn a_change_the_owner_was_too_busy_for_arrives_later(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let note = home.open(cx, NOTE).await;
    type_at_end(&note, "typing", cx);
    copy.write(NOTE, "from the laptop\n").await;
    for _ in 0..45 {
        pass(cx, Duration::from_secs(1)).await;
        type_at_end(&note, ".", cx);
    }
    assert_eq!(home.notes().len(), 1);
    assert_eq!(copy.status(cx).waiting, 1);
    wait_until(cx, "both texts are on the owner", || {
        cx.executor().advance_clock(Duration::from_millis(500));
        home.notes().len() == 2
    })
    .await;
    copy.in_step(cx, &home).await;
    let files = copy.files();
    assert!(files[NOTE].starts_with("one\ntyping"));
    assert_eq!(second_versions(&files)[0].1, "from the laptop\n");
}

fn home_files(home: &Home) -> BTreeMap<String, String> {
    files_of(&home.fs, Path::new("/vault"))
}

#[gpui::test]
async fn an_edit_a_new_file_a_rename_and_a_delete_reach_the_owner(cx: &mut TestAppContext) {
    let files = [
        (NOTE, "one\n"),
        ("old name.md", "same\n"),
        ("gone.md", "x\n"),
    ];
    let home = Home::new(cx, &files).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;

    copy.write(NOTE, "one\ntwo\n").await;
    copy.write("notes/new.md", "new\n").await;
    copy.fs
        .rename(
            &copy.path("old name.md"),
            &copy.path("new name.md"),
            fs::RenameOptions::default(),
        )
        .await
        .unwrap();
    copy.delete("gone.md").await;
    let expected: BTreeMap<String, String> = [
        (NOTE, "one\ntwo\n"),
        ("notes/new.md", "new\n"),
        ("new name.md", "same\n"),
    ]
    .map(|(path, text)| (path.to_string(), text.to_string()))
    .into();
    wait_until(cx, "everything is on the owner", || {
        home.notes() == expected
    })
    .await;
    copy.in_step(cx, &home).await;
    assert!(copy.said().is_empty());
}

#[gpui::test]
async fn an_owners_edit_a_new_file_and_a_delete_reach_the_copy(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n"), ("gone.md", "x\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    write_home(&home.fs, NOTE, "one\nfrom the owner\n").await;
    write_home(&home.fs, "folder/new.md", "new\n").await;
    home.fs
        .remove_file(Path::new("/vault/gone.md"), RemoveOptions::default())
        .await
        .unwrap();
    wait_until(cx, "the copy has all of it", || {
        copy.files().len() == 2
            && copy.text(NOTE).as_deref() == Some("one\nfrom the owner\n")
            && copy.text("folder/new.md").as_deref() == Some("new\n")
    })
    .await;
    copy.in_step(cx, &home).await;
}

/// How long the app's own pauses take, by the clock they go by.
async fn time_until(cx: &TestAppContext, what: &str, done: impl FnMut() -> bool) -> Duration {
    let (real, simulated) = (Instant::now(), cx.executor().now());
    wait_until(cx, what, done).await;
    // What a slow machine adds says nothing about the app.
    assert!(real.elapsed() < Duration::from_secs(10), "{what}");
    cx.executor().now() - simulated
}

#[gpui::test]
async fn a_saved_note_of_10_kb_is_on_the_other_side_within_a_second(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let text = "0123456789abcde\n".repeat(640);
    copy.write(NOTE, &text).await;
    let there = time_until(cx, "the note arrives", || {
        home.notes().get(NOTE) == Some(&text)
    })
    .await;
    assert!(there < Duration::from_secs(1), "{there:?}");

    copy.in_step(cx, &home).await;
    let text = text.replace('a', "b");
    write_home(&home.fs, NOTE, &text).await;
    let back = time_until(cx, "the note arrives", || {
        copy.text(NOTE).as_ref() == Some(&text)
    })
    .await;
    assert!(back < Duration::from_secs(1), "{back:?}");
}

#[gpui::test]
async fn edits_made_out_of_reach_are_sent_once_with_the_newest_content(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let head = home.head(cx);
    cable.cut();
    wait_until(cx, "it is noticed", || !copy.status(cx).is_connected).await;
    for text in ["two\n", "three\n", "four\n"] {
        copy.write(NOTE, text).await;
        pass(cx, Duration::from_secs(2)).await;
    }
    let status = copy.status(cx);
    assert_eq!((status.waiting, status.is_looking), (1, false));
    assert_eq!(status.silent_port, Some(cable.port));
    assert!(status.oldest_waiting.is_some() && status.last_connected.is_some());
    assert_eq!(home.text(NOTE).await.as_deref(), Some("one\n"));

    cable.lead_to(&home, cx);
    copy.in_step(cx, &home).await;
    assert_eq!(home.text(NOTE).await.as_deref(), Some("four\n"));
    assert_eq!(home.head(cx), head + 1);
    assert_eq!(home.notes().len(), 1);
}

#[gpui::test]
async fn an_edit_made_with_the_app_closed_is_found_on_open(cx: &mut TestAppContext) {
    let files = [(NOTE, "one\n"), ("gone.md", "x\n"), ("stays.md", "y\n")];
    let home = Home::new(cx, &files).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let fs = copy.quit(cx).await;
    fs.write(Path::new("/copy").join(NOTE).as_path(), b"two\n")
        .await
        .unwrap();
    fs.remove_file(Path::new("/copy/gone.md"), RemoveOptions::default())
        .await
        .unwrap();
    write_home(&home.fs, "stays.md", "changed on the owner\n").await;
    let copy = Copy::open(cx, fs, "/copy", LAPTOP).await;
    wait_until(cx, "the owner has it", || {
        home.notes().get(NOTE).map(String::as_str) == Some("two\n")
            && !home.notes().contains_key("gone.md")
    })
    .await;
    copy.in_step(cx, &home).await;
    assert_eq!(
        copy.text("stays.md").as_deref(),
        Some("changed on the owner\n")
    );
    assert_eq!(home.notes().len(), 2);
}

// --- both edit one note ---

#[gpui::test]
async fn both_texts_of_one_note_exist_on_both_afterwards(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    cable.cut();
    wait_until(cx, "it is noticed", || !copy.status(cx).is_connected).await;
    copy.write(NOTE, "from the laptop\n").await;
    write_home(&home.fs, NOTE, "from the owner\n").await;
    pass(cx, Duration::from_secs(1)).await;
    cable.lead_to(&home, cx);
    wait_until(cx, "a second version is made", || home.notes().len() == 2).await;
    copy.in_step(cx, &home).await;

    let files = copy.files();
    assert_eq!(files[NOTE], "from the owner\n");
    let seconds = second_versions(&files);
    assert_eq!(seconds.len(), 1);
    let (path, text) = seconds[0];
    assert_eq!(text, "from the laptop\n");
    assert!(path.starts_with("daily/2026-12-30 (second version, work-laptop, "));
    assert_eq!(
        copy.said(),
        ["home-server also changed 2026-12-30; your version is beside it"]
    );
}

#[gpui::test]
async fn many_saves_with_no_other_editor_make_no_second_version(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let mut text = String::new();
    for line in 0..60u64 {
        text.push_str(&format!("line {line}\n"));
        copy.write(NOTE, &text).await;
        pass(cx, Duration::from_millis(line * 37 % 400)).await;
    }
    copy.in_step(cx, &home).await;
    assert_eq!(home.notes(), BTreeMap::from([(NOTE.to_string(), text)]));
    assert!(copy.said().is_empty());
}

#[gpui::test]
async fn after_a_collision_more_saves_leave_one_second_version(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let note = copy.open_note(cx, NOTE).await;
    // The person is typing all along, so the owner's row waits.
    type_at_end(&note, "typed", cx);
    write_home(&home.fs, NOTE, "from the owner\n").await;
    pass(cx, Duration::from_secs(2)).await;
    assert_eq!(copy.text(NOTE).as_deref(), Some("one\n"));
    save(&copy, &note, cx).await;
    type_at_end(&note, ".", cx);
    wait_until(cx, "a second version is made", || home.notes().len() == 2).await;
    for _ in 0..3 {
        save(&copy, &note, cx).await;
        type_at_end(&note, ".", cx);
        pass(cx, Duration::from_secs(1)).await;
    }
    let typed = "one\ntyped....";
    save(&copy, &note, cx).await;
    copy.in_step(cx, &home).await;
    let files = copy.files();
    assert_eq!(files[NOTE], "from the owner\n");
    let texts: Vec<&str> = second_versions(&files)
        .iter()
        .map(|(_, text)| *text)
        .collect();
    assert_eq!(texts, [typed]);
    // The editor shows the owner's text, as saved.
    note.read_with(cx, |note, _| {
        assert_eq!(note.text(), "from the owner\n");
        assert!(!note.is_dirty());
    });
    assert_eq!(copy.said().len(), 1, "{:?}", copy.said());
}

#[gpui::test]
async fn unsaved_text_is_left_alone_and_both_texts_exist_after_the_save(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n"), ("other.md", "a\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let note = copy.open_note(cx, NOTE).await;
    type_at_end(&note, "unsaved", cx);
    write_home(&home.fs, NOTE, "from the owner\n").await;
    write_home(&home.fs, "other.md", "b\n").await;
    wait_until(cx, "the other note arrives", || {
        copy.text("other.md").as_deref() == Some("b\n")
    })
    .await;
    // Through several comparisons, and well past the owner's typing pause.
    pass(cx, 3 * COMPARE_EVERY).await;
    assert_eq!(copy.text(NOTE).as_deref(), Some("one\n"));
    note.read_with(cx, |note, _| {
        assert_eq!(note.text(), "one\nunsaved");
        assert!(note.is_dirty() && !note.has_conflict());
    });
    save(&copy, &note, cx).await;
    wait_until(cx, "a second version is made", || home.notes().len() == 3).await;
    copy.in_step(cx, &home).await;
    let files = copy.files();
    assert_eq!(files[NOTE], "from the owner\n");
    assert_eq!(second_versions(&files)[0].1, "one\nunsaved");
}

// --- refusals and lost connections ---

/// Were it sent, it would be refused, listed for good, and in the way of making
/// this computer the owner.
#[gpui::test]
async fn the_agents_servers_state_changed_here_becomes_the_owners_again(cx: &mut TestAppContext) {
    const CLIENTS: &str = ".thock/state/bridge/clients.toml";
    let home = Home::new(cx, &[(NOTE, "one\n"), (CLIENTS, "the owner's\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    assert_eq!(copy.text(CLIENTS).as_deref(), Some("the owner's\n"));
    let head = home.head(cx);
    copy.write(CLIENTS, "planted\n").await;
    wait_until(cx, "the owner's is back", || {
        copy.text(CLIENTS).as_deref() == Some("the owner's\n")
    })
    .await;
    copy.delete(CLIENTS).await;
    wait_until(cx, "it is back again", || copy.text(CLIENTS).is_some()).await;
    copy.in_step(cx, &home).await;
    assert_eq!(home.head(cx), head);
    let status = copy.status(cx);
    assert!(status.refused.is_empty() && status.waiting == 0);

    write_home(&home.fs, CLIENTS, "newer\n").await;
    wait_until(cx, "the owner's change arrives", || {
        copy.text(CLIENTS).as_deref() == Some("newer\n")
    })
    .await;
}

#[gpui::test]
async fn a_refused_change_keeps_the_file_and_its_base_and_is_listed(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n"), ("taken", "a file\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let base = copy.base(cx, NOTE);
    assert_eq!(base, Some(hash("one\n")));
    // A link in its place on the owner leads out of the vault.
    home.fs
        .remove_dir(
            Path::new("/vault/daily"),
            RemoveOptions {
                recursive: true,
                ignore_if_not_exists: false,
            },
        )
        .await
        .unwrap();
    home.fs.insert_tree("/elsewhere", json!({})).await;
    cable.cut();
    wait_until(cx, "it is noticed", || !copy.status(cx).is_connected).await;
    home.fs
        .insert_symlink("/vault/daily", PathBuf::from("/elsewhere"))
        .await;
    copy.write(NOTE, "two\n").await;
    pass(cx, Duration::from_secs(1)).await;
    cable.lead_to(&home, cx);
    wait_until(cx, "it is refused", || !copy.status(cx).refused.is_empty()).await;
    let status = copy.status(cx);
    assert_eq!(status.refused[0].0, NOTE);
    assert!(!status.refused[0].1.is_empty());
    assert_eq!(copy.text(NOTE).as_deref(), Some("two\n"));
    assert_eq!(copy.base(cx, NOTE), base);
    // Not sent again until it changes.
    let [sent, _] = cable.carried();
    pass(cx, 2 * COMPARE_EVERY).await;
    let status = copy.status(cx);
    assert_eq!((status.refused.len(), status.waiting), (1, 0));
    let [sent_later, _] = cable.carried();
    assert!(sent_later - sent < 4000, "{}", sent_later - sent);
    assert_eq!(copy.text(NOTE).as_deref(), Some("two\n"));
    assert!(!home.fs.is_file(Path::new("/elsewhere/2026-12-30.md")).await);
}

/// Changes a note on the copy while the owner changes it too, with the
/// connection cut after `cut` bytes one way. Returns what both have in the end
/// and what went over the connection.
async fn put_with_a_cut(
    cx: &mut TestAppContext,
    text: &str,
    cut: Option<(usize, u64)>,
) -> (BTreeMap<String, String>, [u64; 2]) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    pass(cx, Duration::from_secs(2)).await;
    let before = cable.carried();
    if let Some((way, bytes)) = cut {
        cable.cut_after(way, bytes);
    }
    copy.write(NOTE, text).await;
    let mut speed = 1;
    if let Some((way, bytes)) = cut {
        wait_until(cx, &format!("it is cut after {bytes}"), || {
            cable.was_cut(way)
        })
        .await;
        // From here on it mostly waits for the next call.
        speed = FAST;
    }
    wait_at(speed, cx, "the owner has it", || {
        home.notes().get(NOTE).map(String::as_str) == Some(text)
    });
    wait_at(speed, cx, "both computers are in step", || {
        copy.is_in_step(cx, &home)
    });
    let after = cable.carried();
    let files = copy.files();
    assert_eq!(files, home_files(&home));
    copy.quit(cx).await;
    home.quit(cx);
    (files, [after[0] - before[0], after[1] - before[1]])
}

#[gpui::test]
async fn a_connection_cut_at_any_point_of_a_put_changes_nothing(cx: &mut TestAppContext) {
    cut_everywhere(cx, "short\n").await;
}

/// One that doesn't fit in a message.
#[gpui::test]
async fn a_connection_cut_at_any_point_of_a_put_in_pieces_changes_nothing(cx: &mut TestAppContext) {
    cut_everywhere(cx, &"a longer text\n".repeat(50_000)).await;
}

async fn cut_everywhere(cx: &mut TestAppContext, text: &str) {
    let (undisturbed, carried) = put_with_a_cut(cx, text, None).await;
    assert_eq!(undisturbed.len(), 1);
    for (way, total) in carried.into_iter().enumerate() {
        const CUTS: u64 = 7;
        for cut in 0..CUTS {
            let bytes = (total * cut / CUTS).max(1);
            let (files, _) = put_with_a_cut(cx, text, Some((way, bytes))).await;
            assert_eq!(files.len(), 1, "cut after {bytes} of {total} bytes");
            assert!(files == undisturbed);
        }
    }
}

// --- folders that already hold something ---

#[gpui::test]
async fn joining_again_keeps_the_folders_edits(cx: &mut TestAppContext) {
    let files = [(NOTE, "one\n"), ("both.md", "one\n"), ("same.md", "s\n")];
    let home = Home::new(cx, &files).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let fs = copy.quit(cx).await;
    let secrets = secrets(cx);
    for (path, text) in [
        (NOTE, "mine\n"),
        ("both.md", "mine too\n"),
        ("new.md", "n\n"),
    ] {
        fs.write(&Path::new("/copy").join(path), text.as_bytes())
            .await
            .unwrap();
    }
    write_home(&home.fs, "both.md", "the owner's\n").await;
    join_folder(cx, &home, &cable, &fs, "/copy", LAPTOP)
        .await
        .unwrap();
    // Nothing in it was touched yet.
    assert_eq!(files_of(&fs, Path::new("/copy"))[NOTE], "mine\n");
    assert_ne!(self::secrets(cx), secrets);
    assert_eq!(self::secrets(cx).len(), 1);
    let copy = Copy::open(cx, fs, "/copy", LAPTOP).await;
    wait_until(cx, "all of it is on the owner", || home.notes().len() == 5).await;
    copy.in_step(cx, &home).await;
    let files = copy.files();
    assert_eq!(files[NOTE], "mine\n");
    assert_eq!(files["both.md"], "the owner's\n");
    assert_eq!(files["new.md"], "n\n");
    let seconds = second_versions(&files);
    assert_eq!(seconds.len(), 1);
    assert_eq!(seconds[0].1, "mine too\n");
}

/// The keychain entries of the copies' device secrets.
fn secrets(cx: &TestAppContext) -> Vec<String> {
    let entries = cx.read(|cx| cx.global::<TestKeychain>().0.entries());
    entries
        .into_iter()
        .filter(|entry| entry.starts_with(KEYCHAIN_PREFIX))
        .collect()
}

#[gpui::test]
async fn a_folder_with_something_else_in_it_is_refused(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let other_state = |vault_id: &str| {
        let contact = json!({
            "name": "home-server", "fingerprint": "", "port": 1, "addresses": []
        });
        json!({
            "schema": 1, "role": "editor", "owner_name": "home-server", "vault_id": vault_id,
            "epoch": 1, "name": LAPTOP, "contact": contact, "secret_entry": "x",
        })
        .to_string()
    };
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/somewhere",
        json!({
            "photos": { "a.jpg": "" },
            "vault": { ".thock": { "config.toml": "schema = 1\n" }, "inside": {} },
            "other": { ".thock": { "sync": { "state.json": other_state("another") } } },
            "file": "",
        }),
    )
    .await;
    fs.insert_symlink("/somewhere/link", PathBuf::from("/somewhere/photos"))
        .await;
    let before = fs.files_with_contents(Path::new("/"));
    for folder in ["photos", "vault", "vault/inside", "other", "file", "link"] {
        let folder = format!("/somewhere/{folder}");
        let refused = join_folder(cx, &home, &cable, &fs, &folder, LAPTOP).await;
        assert!(refused.is_err(), "{folder}");
    }
    join_folder(cx, &home, &cable, &fs, "relative", LAPTOP)
        .await
        .unwrap_err();
    assert_eq!(fs.files_with_contents(Path::new("/")), before);
    assert_eq!(secrets(cx), Vec::<String>::new());
    // The one it did pair with, to compare the vaults, was forgotten again.
    let service = cx
        .read(|cx| service_for_project(&home.project, cx))
        .unwrap();
    wait_until(cx, "no computer is listed", || {
        service.read_with(cx, |service, _| service.computers().is_empty())
    })
    .await;
}

// --- restored from a backup ---

type Backup = Vec<(PathBuf, Vec<u8>)>;

async fn put_back(fs: &Arc<FakeFs>, root: &str, backup: &Backup) {
    let options = RemoveOptions {
        recursive: true,
        ignore_if_not_exists: false,
    };
    fs.remove_dir(Path::new(root), options).await.unwrap();
    for (path, bytes) in backup {
        fs.create_dir(path.parent().unwrap()).await.unwrap();
        fs.write(path, bytes).await.unwrap();
    }
}

async fn an_owner_restored(cx: &mut TestAppContext, with_index: bool) {
    const NEWER: [&str; 3] = ["a, newer\n", "b, newer\n", "d, new\n"];
    let files = [("a.md", "a\n"), ("b.md", "b\n"), ("c.md", "c\n")];
    let home = Home::new(cx, &files).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    pass(cx, Duration::from_secs(10)).await;
    let mut backup = home.fs.files_with_contents(Path::new("/vault"));
    let index = Path::new("/vault/.thock/sync/index.json");
    assert!(backup.iter().any(|(path, _)| path == index));
    if !with_index {
        backup.retain(|(path, _)| path != index);
    }

    copy.write("a.md", NEWER[0]).await;
    write_home(&home.fs, "b.md", NEWER[1]).await;
    copy.write("d.md", NEWER[2]).await;
    wait_until(cx, "the newer texts are on both", || {
        home.notes().len() == 4 && copy.text("b.md").as_deref() == Some(NEWER[1])
    })
    .await;
    copy.in_step(cx, &home).await;

    cable.cut();
    let fs = home.fs.clone();
    home.quit(cx);
    put_back(&fs, "/vault", &backup).await;
    let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
    let home = Home::over(cx, fs, project).await;
    // Enough changes for the owner's numbers to pass what the copy has seen.
    write_home(&home.fs, "a.md", "after the restore\n").await;
    for number in 0..30 {
        write_home(&home.fs, &format!("later/{number}.md"), "later\n").await;
    }
    let position = copy
        .editor
        .read_with(cx, |editor, _| editor.state.computer.position().number);
    wait_until(cx, "the owner is ahead", || home.head(cx) > position + 20).await;

    cable.lead_to(&home, cx);
    wait_until(cx, "both computers are in step", || {
        // Older text only ever comes here once the newer is safe.
        let safe: Vec<String> = home.notes().into_values().collect();
        let here = copy.files();
        for (path, newer) in [("a.md", NEWER[0]), ("b.md", NEWER[1]), ("d.md", NEWER[2])] {
            assert!(
                here.get(path).map(String::as_str) == Some(newer)
                    || safe.iter().any(|text| text == newer),
                "{path}: {here:?}"
            );
        }
        copy.is_in_step(cx, &home)
    })
    .await;

    let files = copy.files();
    assert_eq!(files["a.md"], "after the restore\n");
    assert_eq!(files["b.md"], "b\n");
    assert_eq!(files["d.md"], NEWER[2]);
    let mut seconds: Vec<&str> = second_versions(&files)
        .into_iter()
        .map(|(_, text)| text)
        .collect();
    seconds.sort();
    assert_eq!(seconds, NEWER[..2]);

    // Both say so, once.
    let restored = copy.status(cx).restored.unwrap();
    assert_eq!(restored.second_versions, 2);
    let sentence = restored.on_a_copy("home-server");
    assert!(sentence.contains("restored or rebuilt") && sentence.contains('2'));
    assert_eq!(copy.said(), [sentence]);
    wait_until(cx, "the owner knows", || {
        home.owner
            .read_with(cx, |owner, _| owner.restored(Utc::now()))
            .is_some_and(|restored| restored.second_versions == 2)
    })
    .await;
}

#[gpui::test]
async fn an_owner_restored_from_a_backup_loses_nothing_newer(cx: &mut TestAppContext) {
    an_owner_restored(cx, true).await;
}

#[gpui::test]
async fn an_owner_whose_record_was_lost_too_loses_nothing_newer(cx: &mut TestAppContext) {
    an_owner_restored(cx, false).await;
}

#[gpui::test]
async fn a_restored_editing_computer_just_catches_up(cx: &mut TestAppContext) {
    let files = [(NOTE, "one\n"), ("b.md", "b\n"), ("gone.md", "x\n")];
    let home = Home::new(cx, &files).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    pass(cx, Duration::from_secs(3)).await;
    let backup = copy.fs.files_with_contents(Path::new("/copy"));
    copy.write(NOTE, "two\n").await;
    copy.write("new.md", "n\n").await;
    copy.delete("gone.md").await;
    write_home(&home.fs, "b.md", "bb\n").await;
    wait_until(cx, "everything went across", || {
        home.notes().len() == 3 && copy.text("b.md").as_deref() == Some("bb\n")
    })
    .await;
    copy.in_step(cx, &home).await;
    let expected = home.notes();
    let fs = copy.quit(cx).await;
    put_back(&fs, "/copy", &backup).await;
    let copy = Copy::open(cx, fs, "/copy", LAPTOP).await;
    copy.in_step(cx, &home).await;
    assert_eq!(home.notes(), expected);
    assert_eq!(copy.files(), expected);
    assert!(copy.said().is_empty());
    assert_eq!(copy.status(cx).restored, None);
}

// --- giving the copy up ---

fn listed(home: &Home, cx: &TestAppContext) -> usize {
    cx.read(|cx| {
        let service = service_for_project(&home.project, cx).unwrap();
        service.read(cx).computers().len()
    })
}

async fn only_here(copy: &Copy, cx: &mut TestAppContext) -> Vec<String> {
    copy.editor
        .update(cx, |editor, cx| editor.only_here(cx))
        .await
        .unwrap()
}

async fn remove(copy: &Copy, confirmed: Vec<String>, cx: &mut TestAppContext) -> Result<Removed> {
    cx.update(|cx| EditorSync::remove(&copy.editor, confirmed, cx))
        .await
}

#[gpui::test]
async fn a_removed_copy_leaves_nothing_and_is_forgotten(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n"), ("a/b/c.pdf", "%PDF")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    copy.write(".thock/history/HEAD", "ref").await;
    assert_eq!((listed(&home, cx), secrets(cx).len()), (1, 1));
    assert_eq!(only_here(&copy, cx).await, Vec::<String>::new());
    let removed = remove(&copy, Vec::new(), cx).await.unwrap();
    assert_eq!(
        removed,
        Removed {
            owner: "home-server".to_string(),
            is_forgotten: true,
            is_agent_ended: true,
        }
    );
    pass(cx, Duration::from_secs(5)).await;
    assert!(copy.fs.files().is_empty());
    assert!(!copy.fs.is_dir(Path::new("/copy")).await);
    assert_eq!(secrets(cx), Vec::<String>::new());
    assert_eq!(listed(&home, cx), 0);
    assert_eq!(home.notes().len(), 2);
    assert!(cx.read(|cx| copy.project.read(cx).visible_worktrees(cx).next().is_none()));
}

/// On a real disk, in a folder of the test's own.
#[gpui::test]
async fn links_in_a_removed_copy_are_not_followed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let copy = folder.path().join("copy");
    let outside = folder.path().join("outside");
    std::fs::create_dir_all(copy.join(".thock/sync/partial")).unwrap();
    std::fs::create_dir_all(copy.join("daily")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    for file in [
        copy.join(STATE_FILE),
        copy.join(".thock/sync/partial/x"),
        copy.join("daily/a.md"),
        outside.join("keep.md"),
    ] {
        std::fs::write(file, "text").unwrap();
    }
    for link in ["link", "daily/link", ".thock/link", ".thock/sync/link"] {
        std::os::unix::fs::symlink(&outside, copy.join(link)).unwrap();
    }
    std::os::unix::fs::symlink(outside.join("keep.md"), copy.join("file link.md")).unwrap();
    std::os::unix::fs::symlink("/nowhere/at/all", copy.join("broken")).unwrap();
    let fs: Arc<dyn Fs> = fs::RealFs::new(None, cx.executor());
    delete_copy(&fs, &copy, &cx.executor()).await.unwrap();
    assert!(!copy.exists());
    assert_eq!(
        std::fs::read_to_string(outside.join("keep.md")).unwrap(),
        "text"
    );
}

#[gpui::test]
async fn a_copy_with_waiting_changes_is_removed_only_when_they_are_named(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n"), ("b.md", "b\n"), ("c.md", "c\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let unsaved = copy.open_note(cx, "c.md").await;
    cable.cut();
    wait_until(cx, "it is noticed", || !copy.status(cx).is_connected).await;
    copy.write(NOTE, "two\n").await;
    copy.delete("b.md").await;
    type_at_end(&unsaved, "unsaved", cx);
    let named = only_here(&copy, cx).await;
    assert_eq!(named, ["b.md", "c.md", NOTE]);
    let error = remove(&copy, named[..2].to_vec(), cx).await.unwrap_err();
    assert!(error.to_string().contains(NOTE), "{error}");
    assert_eq!(copy.text(NOTE).as_deref(), Some("two\n"));
    assert_eq!(secrets(cx).len(), 1);

    // It is still kept in step.
    cable.lead_to(&home, cx);
    wait_until(cx, "the change arrives after all", || {
        home.notes().get(NOTE).map(String::as_str) == Some("two\n")
    })
    .await;
    cable.cut();
    wait_until(cx, "it is noticed", || !copy.status(cx).is_connected).await;
    let named = only_here(&copy, cx).await;
    assert_eq!(named, ["c.md"]);
    let removed = remove(&copy, named, cx).await.unwrap();
    assert!(!removed.is_forgotten);
    assert!(copy.fs.files().is_empty());
    assert_eq!(secrets(cx), Vec::<String>::new());
}

/// Another program can save something at any moment. The folder then stays, and
/// what keeps it in step has to stay with it.
#[gpui::test]
async fn a_change_at_the_last_moment_keeps_the_copy_whole(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    pass(cx, Duration::from_secs(3)).await;
    cable.cut();
    wait_until(cx, "it is noticed", || !copy.status(cx).is_connected).await;
    let is_reached = Rc::new(std::cell::Cell::new(false));
    cx.update(|cx| {
        cx.set_global(crate::handover::HaltAt {
            point: Point::Forgotten,
            is_reached: is_reached.clone(),
            goes_on: false,
        })
    });
    let removed = cx.update(|cx| EditorSync::remove(&copy.editor, Vec::new(), cx));
    wait_until(cx, "the owner was not told", || is_reached.get()).await;
    copy.write(NOTE, "two\n").await;
    cx.update(|cx| cx.global_mut::<crate::handover::HaltAt>().goes_on = true);
    let error = removed.await.unwrap_err();
    assert!(error.to_string().contains(NOTE), "{error}");
    assert_eq!(copy.text(NOTE).as_deref(), Some("two\n"));
    assert_eq!(secrets(cx).len(), 1);

    let fs = copy.quit(cx).await;
    let copy = Copy::open(cx, fs, "/copy", LAPTOP).await;
    cable.lead_to(&home, cx);
    copy.in_step(cx, &home).await;
    assert_eq!(home.text(NOTE).await.as_deref(), Some("two\n"));
}

#[gpui::test]
async fn a_folder_that_no_longer_says_it_is_a_copy_is_never_deleted(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    pass(cx, Duration::from_secs(3)).await;
    let state = copy.text(STATE_FILE).unwrap();
    let other_vault = state.replace(r#""vault_id":""#, r#""vault_id":"x"#);
    assert_ne!(state, other_vault);
    for state in ["{\"schema\":1}", "", &other_vault] {
        copy.write(STATE_FILE, state).await;
        remove(&copy, Vec::new(), cx).await.unwrap_err();
        assert_eq!(copy.text(NOTE).as_deref(), Some("one\n"));
        assert_eq!(secrets(cx).len(), 1);
    }
    let fs: Arc<dyn Fs> = copy.fs.clone();
    copy.fs
        .insert_symlink("/link", PathBuf::from("/copy"))
        .await;
    copy.write(STATE_FILE, &state).await;
    let vault_id = CopyState::parse(&state).unwrap().vault_id;
    check_is_removable(&fs, Path::new("/copy"), &vault_id)
        .await
        .unwrap();
    // What never goes to another computer is named before it is lost.
    copy.fs.insert_tree("/elsewhere", json!({})).await;
    copy.fs
        .insert_symlink("/copy/link", PathBuf::from("/elsewhere"))
        .await;
    assert_eq!(only_here(&copy, cx).await, ["link"]);
    for root in ["/link", "/", "/nowhere"] {
        check_is_removable(&fs, Path::new(root), &vault_id)
            .await
            .unwrap_err();
    }
}

#[gpui::test]
async fn a_copy_kept_as_its_own_vault_stops_dialling(cx: &mut TestAppContext) {
    const CLIENTS: &str = crate::bridge_service::CLIENTS_PATH;
    let an_agent = "[[client]]\nname = \"build-box\"\ntoken_sha256 = \"0\"\npaired_at = \"\"\n";
    let local = format!("{an_agent}local = true\n");
    let home = Home::new(cx, &[(NOTE, "one\n"), (CLIENTS, &local)]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let vault_id = copy
        .editor
        .read_with(cx, |editor, _| editor.state.vault_id.clone());
    copy.write(".thock/caf\u{e9}/x.md", "mine\n").await;
    assert_eq!(only_here(&copy, cx).await, [".thock/caf\u{e9}"]);
    cable.cut();
    copy.write(NOTE, "two\n").await;
    cx.update(|cx| EditorSync::keep_as_own(&copy.editor, cx))
        .await
        .unwrap();
    assert_eq!(
        cx.read(|cx| vault_role::vault_role(&copy.project, cx)),
        Some(vault_role::VaultRole::Solo)
    );
    assert!(cx.read(|cx| for_project(&copy.project, cx)).is_none());
    assert_eq!(secrets(cx), Vec::<String>::new());
    assert_eq!(copy.text(vault_role::COPY_FILE), None);
    let fs: Arc<dyn Fs> = copy.fs.clone();
    assert_eq!(
        recorded_vault_id(&fs, Path::new("/copy")).await.unwrap(),
        Some(vault_id)
    );
    // After a power cut the log says whose vault this is, not only the role.
    let record = Path::new("/copy").join(crate::owner_sync::CHANGES_FILE);
    assert!(copy.fs.synced_paths().contains(&record));

    cable.lead_to(&home, cx);
    let before = cable.carried();
    write_home(&home.fs, NOTE, "from the owner\n").await;
    pass(cx, Duration::from_secs(600)).await;
    assert_eq!(cable.carried(), before);
    assert_eq!(copy.text(NOTE).as_deref(), Some("two\n"));
    let state = copy.text(STATE_FILE).unwrap();
    assert!(!crate::vault_role::is_a_copy(&state));
    // The agent was on the lost owner's computer, not on this one.
    let clients = thock_bridge::parse_clients(&copy.text(CLIENTS).unwrap()).unwrap();
    assert!(clients.len() == 1 && !clients[0].local);
}

/// As when the app starts at login, before the keychain is unlocked.
/// Its `state.json` says whose copy it is, but not enough to follow anyone.
#[gpui::test]
async fn a_copy_whose_record_cannot_be_read_says_so(cx: &mut TestAppContext) {
    crate::owner_sync::tests::init_test(cx);
    let fs = empty_folder(cx, "/copy").await;
    let state = crate::vault_role::tests::EDITOR_STATE;
    fs.insert_tree("/copy/.thock/sync", json!({ "state.json": state }))
        .await;
    let project = Project::test(fs, [Path::new("/copy")], cx).await;
    cx.update(|cx| vault_role::attach(&project, cx));
    cx.update(|cx| vault_role::reload(&project, cx)).await;
    let service = cx
        .update(|cx| ComputerService::attach_for_test_as(LAPTOP, Path::new("/copy"), &project, cx));
    cx.update(|cx| attach(&project, &service, cx));
    wait_until(cx, "the problem is said", || {
        cx.read(|cx| problem_of_project(&project, cx))
            .is_some_and(|problem| problem == "The record of this copy can't be read")
    })
    .await;
}

#[gpui::test]
async fn a_copy_follows_once_its_key_can_be_read(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let fs = copy.quit(cx).await;
    let keychain = cx.read(|cx| cx.global::<TestKeychain>().0.clone());
    keychain.lock(true);
    let copy = Copy::open(cx, fs, "/copy", LAPTOP).await;
    wait_until(cx, "it says so", || copy.status(cx).problem.is_some()).await;
    copy.write(NOTE, "two\n").await;
    keychain.lock(false);
    pass(cx, READ_KEY_AGAIN).await;
    copy.in_step(cx, &home).await;
    assert_eq!(copy.status(cx).problem, None);
    assert_eq!(home.text(NOTE).await.as_deref(), Some("two\n"));
}

/// Two windows that open together wait for the same answers.
#[gpui::test]
async fn every_window_on_a_copy_is_attached(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let fs = Copy::join(cx, &home, &cable).await.quit(cx).await;
    let mut windows = Vec::new();
    for _ in 0..2 {
        let project = Project::test(fs.clone(), [Path::new("/copy")], cx).await;
        cx.update(|cx| vault_role::attach(&project, cx));
        cx.update(|cx| vault_role::reload(&project, cx)).await;
        windows.push(project);
    }
    cx.update(|cx| {
        for project in &windows {
            let root = Path::new("/copy");
            let service = ComputerService::attach_for_test_as(LAPTOP, root, project, cx);
            attach(project, &service, cx);
        }
    });
    let copy_in = |window: &Entity<Project>, cx: &TestAppContext| {
        cx.read(|cx| for_project(window, cx))
            .map(|copy| copy.entity_id())
    };
    wait_until(cx, "both have the copy", || {
        windows.iter().all(|window| copy_in(window, cx).is_some())
    })
    .await;
    assert_eq!(copy_in(&windows[0], cx), copy_in(&windows[1], cx));

    // What is typed in either keeps the file as it is.
    let editor = cx.read(|cx| for_project(&windows[0], cx)).unwrap();
    wait_until(cx, "it follows", || {
        editor.read_with(cx, |editor, _| editor.settled_link().is_some())
    })
    .await;
    let path = Path::new("/copy").join(NOTE);
    let buffer = windows[1]
        .update(cx, |project, cx| project.open_local_buffer(&path, cx))
        .await
        .unwrap();
    type_at_end(&buffer, "unsaved", cx);
    write_home(&home.fs, NOTE, "one\nfrom the owner\n").await;
    wait_until(cx, "the owner's note waits", || {
        editor.read_with(cx, |editor, _| {
            let paths = editor.state.computer.paths();
            paths.get(NOTE).is_some_and(|state| state.aside().is_some())
        })
    })
    .await;
    pass(cx, Duration::from_secs(2)).await;
    assert_eq!(fs.load(&path).await.unwrap(), "one\n");
}

/// Where the disk ignores case, checking how each file is spelled by listing
/// its folder would list a folder of daily notes once for each of them.
#[gpui::test]
async fn each_folder_is_listed_once_in_a_pass(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    for number in 0..50 {
        copy.write(&format!("daily/{number}.md"), "text\n").await;
    }
    copy.in_step(cx, &home).await;
    copy.fs.set_case_sensitive(false);
    let eyes = copy.editor.read_with(cx, |editor, _| editor.eyes.clone());
    let before = copy.fs.read_dir_call_count();
    let whole = eyes.look_at_all(Vec::new(), true).await.unwrap();
    assert!(whole.files.len() > 50);
    let listed = copy.fs.read_dir_call_count() - before;
    assert!(listed < 10, "{listed}");
}

/// What a power failure cuts short says neither that this is a copy nor of
/// what.
#[gpui::test]
async fn the_record_of_a_copy_is_written_durably(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let written = |copy: &Copy| {
        let state = Path::new("/copy").join(STATE_FILE);
        let synced = copy.fs.synced_paths();
        synced.iter().filter(|path| **path == state).count()
    };
    let before = written(&copy);
    assert!(before > 0);
    let synced = copy.fs.synced_paths();
    let first = |file: &str| {
        let path = Path::new("/copy").join(file);
        synced.iter().position(|synced| *synced == path)
    };
    let mark = first(vault_role::COPY_FILE).expect("the mark is on the disk");
    assert!(Some(mark) < first(STATE_FILE));
    // It is this computer's alone.
    assert!(!thock_sync_core::travels(vault_role::COPY_FILE));
    assert_eq!(home.text(vault_role::COPY_FILE).await, None);
    copy.write(NOTE, "two\n").await;
    copy.in_step(cx, &home).await;
    pass(cx, Duration::from_secs(3)).await;
    assert!(written(&copy) > before);
}

/// The base that comes of a sent change must not get ahead of its note, which
/// an editor or an agent saves without flushing it.
#[gpui::test]
async fn a_note_saved_here_is_on_the_disk_before_it_is_recorded_as_sent(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n"), ("b.md", "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let state = Path::new("/copy").join(STATE_FILE);
    for (path, text) in [(NOTE, Some("two\n")), ("b.md", None)] {
        pass(cx, Duration::from_secs(3)).await;
        let before = copy.fs.synced_paths().len();
        match text {
            Some(text) => copy.write(path, text).await,
            None => copy.delete(path).await,
        }
        wait_until(cx, "it is on the owner", || {
            home.notes().get(path).map(String::as_str) == text
        })
        .await;
        let synced = copy.fs.synced_paths().split_off(before);
        assert_eq!(synced[..2], [Path::new("/copy").join(path), state.clone()]);
    }
}

/// Its change goes out again after a new connection, and was flushed when it
/// went out first.
#[gpui::test]
async fn a_file_that_became_unreadable_does_not_stop_the_others(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n"), ("b.md", "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    pass(cx, Duration::from_secs(2)).await;
    // Enough for the change to leave, and not for an answer or a new connection.
    *lock(&cable.state.owner) = None;
    cable.cut_after(1, 1);
    copy.write(NOTE, "two\n").await;
    wait_until(cx, "it is sent and unanswered", || {
        cable.was_cut(1) && !copy.status(cx).is_connected
    })
    .await;
    copy.editor.read_with(cx, |editor, _| {
        let state = &editor.state.computer.paths()[NOTE];
        assert!(state.sent().is_some());
    });
    // Nothing can be decided about a link, nor can it be flushed here.
    copy.fs.insert_file("/elsewhere", b"other\n".to_vec()).await;
    copy.delete(NOTE).await;
    copy.fs
        .insert_symlink(copy.path(NOTE), PathBuf::from("/elsewhere"))
        .await;
    copy.fs.set_syncable(copy.path(NOTE), false);
    cable.lead_to(&home, cx);
    copy.write("b.md", "two\n").await;
    // It calls again within a minute.
    pass(cx, 2 * COMPARE_EVERY).await;
    assert!(copy.status(cx).is_connected);
    assert_eq!(home.notes()["b.md"], "two\n");
}

/// The row of the new version came while the old one was still on its way.
#[gpui::test]
async fn a_file_that_changed_on_its_way_here_is_asked_for_again_at_once(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    let path = "video.mp4".to_string();
    let old = hash("the old version");
    copy.editor.update(cx, |editor, _| {
        editor.fetching.insert(path.clone(), old.clone())
    });
    // Too long to come with its row.
    let new = "a frame\n".repeat(50_000);
    write_home(&home.fs, &path, &new).await;
    let newest = |cx: &TestAppContext| {
        copy.editor
            .read_with(cx, |editor, _| editor.sizes.get(&path).cloned())
    };
    wait_until(cx, "the row is here", || {
        newest(cx).is_some_and(|(newest, _)| newest == hash(&new))
    })
    .await;
    cx.run_until_parked();
    assert_eq!(copy.text(&path), None);
    copy.editor.update(cx, |editor, _| {
        let fetched = Event::Fetched {
            connection: editor.connection.as_ref().unwrap().number,
            path: path.clone(),
            hash: old,
            result: Err(TransferError::Gone),
        };
        editor.eyes.events.unbounded_send(fetched).unwrap();
    });
    // The clock of this test goes no faster than the real one, so no comparison
    // is due meanwhile.
    let before = cx.executor().now();
    copy.in_step(cx, &home).await;
    assert!(cx.executor().now() - before < COMPARE_EVERY / 2);
    assert_eq!(copy.text(&path), Some(new));
}

// --- the network ---

#[test]
fn another_network_and_a_sleep_are_noticed() {
    let start = SystemTime::UNIX_EPOCH;
    let home = Some("192.0.2.10".parse().unwrap());
    let away = Some("192.0.2.200".parse().unwrap());
    let mut network = Network {
        route: home,
        at: start,
    };
    let at = |ticks: u32| start + NETWORK_EVERY * ticks;
    assert!(!network.has_changed(home, at(1)));
    assert!(network.has_changed(away, at(2)));
    assert!(!network.has_changed(away, at(3)));
    // Nothing to call from.
    assert!(!network.has_changed(None, at(4)));
    assert!(network.has_changed(away, at(5)));
    assert!(network.has_changed(away, at(50)));
}
